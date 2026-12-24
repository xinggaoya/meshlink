//! 探测调度：这一拍发多少包、往哪儿发、什么时候换一轮。
//!
//! 这里只管**节奏与配额**，不碰网络：
//!
//! * **令牌桶**：每秒补 `probe_pps` 个，最多攒 `burst_packets` 个；
//! * **回应优先**：对端在等它确认那条路是通的，回应先发；
//! * **排空阶段**：探测停了，但回应还要发完（`finish_reserve_ms`）；
//! * **换轮**：一轮打不通就换一批目标再试（`retry_rounds` 次）；
//! * **预算**：一轮最多发 `probe_packet_budget` 个探测包（回应另占 `ACK_RESERVE`）。
//!
//! 三种模式：
//!
//! * [`Mode::Basic`]：普通打洞，每 50 毫秒一个探测，轮流试对端的各个地址；
//! * [`Mode::Pool`]：池那一侧，轮着用每条通道发往锚点；
//! * [`Mode::Anchor`]：锚点那一侧，按端口升序喷池的公网 IP。

use std::collections::HashSet;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use super::control;
use super::ports::Ports;
use super::targets::Targets;
use super::ACK_RESERVE;

/// 普通打洞时，两次探测之间的间隔。
const BASIC_PROBE_INTERVAL: Duration = Duration::from_millis(50);

/// 打洞的三种模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// 普通打洞：两端都是锥形 NAT。
    Basic,
    /// 池式打洞的**池**那一侧（多开通道的那一端）。
    Pool,
    /// 池式打洞的**锚点**那一侧（只有一个对外端口的那一端）。
    Anchor,
}

/// 一轮结束时的处置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RoundOver {
    /// 这一轮没打通，换一批目标再试一轮。
    Retry,
    /// 重试额度用完了。
    Exhausted,
}

/// 一拍（一次 [`Schedule::tick`]）的调度结果。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tick {
    /// 这一拍最多能发多少个包（含回应）。
    pub burst: u32,
    /// 这一轮是不是结束了（以及怎么结束）。
    pub over: Option<RoundOver>,
}

/// 令牌桶：每秒补 `rate` 个，最多攒 `burst` 个。
pub(crate) struct TokenBucket {
    /// 现在有多少个令牌。
    tokens: f64,
    /// 每秒补多少。
    rate: f64,
    /// 最多攒多少。
    burst: f64,
    /// 上次补充的时刻。
    refilled_at: Instant,
}

impl TokenBucket {
    /// 新建一个令牌桶（开张就给满）。
    pub fn new(rate: u16, burst: u8) -> Self {
        Self {
            tokens: burst as f64,
            rate: rate as f64,
            burst: burst as f64,
            refilled_at: Instant::now(),
        }
    }

    /// 按流逝的时间补充令牌（不超过突发上限）。
    pub fn refill(&mut self, now: Instant) {
        let elapsed = now
            .saturating_duration_since(self.refilled_at)
            .as_secs_f64();
        self.refilled_at = now;
        self.tokens = (self.tokens + elapsed * self.rate).min(self.burst);
    }

    /// 还有令牌吗（不消耗）。
    pub fn available(&self) -> bool {
        self.tokens >= 1.0
    }

    /// 取一个令牌（没有就返回 `false`）。
    pub fn take(&mut self) -> bool {
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }

    /// 清空（换轮时重置）。
    pub fn reset(&mut self) {
        self.tokens = self.burst;
    }
}

/// 探测调度器。
pub(crate) struct Schedule {
    /// 模式。
    mode: Mode,
    /// 预算。
    budget: control::Budget,
    /// 单轮探测时长（毫秒）。
    duration_ms: u32,
    /// 整个升级窗口的截止时刻。
    deadline: Instant,
    /// 令牌桶。
    bucket: TokenBucket,
    /// 本轮已发探测数。
    probes: u16,
    /// 累计已发探测数。
    probes_total: u64,
    /// 还能重试几轮。
    attempts_left: u8,
    /// 第几轮尝试（从 1 数起）。
    attempt: u8,
    /// 本轮探测结束的时刻。
    phase_end: Instant,
    /// 收尾结束的时刻（探测停了，回应还要发完）。
    finish_at: Instant,
    /// 排空阶段（只发回应）。
    draining: bool,
    /// 普通打洞的下一次探测时刻。
    next_probe_at: Instant,
    /// 普通打洞目标的轮转位置。
    basic_cursor: usize,
    /// 池侧通道的轮转位置。
    lane_cursor: usize,
    /// 池侧「把通道轮了几遍」。
    rounds_done: u8,
    /// 池侧目标的轮转位置。
    target_cursor: usize,
    /// 锚点这一轮喷的端口。
    ports: Option<Ports>,
}

impl Schedule {
    /// 新建调度器（建好即进入第一轮）。
    pub fn new(
        mode: Mode,
        budget: control::Budget,
        duration_ms: u32,
        deadline: Instant,
        now: Instant,
        ports: Option<Ports>,
    ) -> Self {
        let mut schedule = Self {
            mode,
            budget,
            duration_ms,
            deadline,
            bucket: TokenBucket::new(budget.probe_pps, budget.burst_packets),
            probes: 0,
            probes_total: 0,
            attempts_left: budget.retry_rounds,
            attempt: 0,
            phase_end: now,
            finish_at: now,
            draining: false,
            next_probe_at: now,
            basic_cursor: 0,
            lane_cursor: 0,
            rounds_done: 0,
            target_cursor: 0,
            ports,
        };
        schedule.begin_round(now);
        schedule
    }

    /// 一轮最多发多少个探测包（回应另占 `ACK_RESERVE`）。
    pub fn limit(&self) -> u16 {
        self.budget.probe_packet_budget.saturating_sub(ACK_RESERVE)
    }

    /// 本轮已发探测数。
    pub fn probes(&self) -> u16 {
        self.probes
    }

    /// 累计已发探测数。
    pub fn probes_total(&self) -> u64 {
        self.probes_total
    }

    /// 是不是在排空阶段（只发回应）。
    pub fn draining(&self) -> bool {
        self.draining
    }

    /// 第几轮尝试（从 1 数起）。
    pub fn attempt(&self) -> u8 {
        self.attempt
    }

    /// 收尾结束的时刻（探测停了，回应还要发完）。
    pub fn finish_at(&self) -> Instant {
        self.finish_at
    }

    /// 还有令牌吗。
    pub fn token_available(&self) -> bool {
        self.bucket.available()
    }

    /// 取一个令牌。
    pub fn take_token(&mut self) -> bool {
        self.bucket.take()
    }

    /// 记一个已发出的探测。
    pub fn note_probe(&mut self) {
        self.probes += 1;
        self.probes_total += 1;
    }

    /// 开始一轮：重置游标与配额，定下这一轮的结束时刻。
    pub fn begin_round(&mut self, now: Instant) {
        self.basic_cursor = 0;
        self.lane_cursor = 0;
        self.rounds_done = 0;
        self.probes = 0;
        self.bucket.reset();
        self.next_probe_at = now;
        self.attempt += 1;
        if self.mode == Mode::Anchor {
            let limit = self.limit() as usize;
            let count = (self.budget.target_port_count as usize).min(limit).max(1);
            if let Some(ports) = self.ports.as_mut() {
                ports.begin_round(count);
                tracing::debug!("这一轮喷 {} 个端口", ports.current().len());
            }
        }
        let reserve = Duration::from_millis(self.budget.finish_reserve_ms as u64);
        let left = self.deadline.saturating_duration_since(now);
        let phase =
            Duration::from_millis(self.duration_ms as u64).min(left.saturating_sub(reserve));
        self.phase_end = now + phase;
        self.finish_at = (self.phase_end + reserve).min(self.deadline);
        self.draining = phase.is_zero();
        tracing::debug!(
            "第 {} 轮探测：探测 {:?}，收尾到 {:?}",
            self.attempt,
            self.phase_end.saturating_duration_since(now),
            self.finish_at.saturating_duration_since(now),
        );
    }

    /// 推进一拍：到点就换轮或结束，并补满令牌。
    pub fn tick(&mut self, now: Instant) -> Tick {
        let mut over = None;
        if now >= self.finish_at {
            if self.attempts_left > 0 {
                self.attempts_left -= 1;
                over = Some(RoundOver::Retry);
                self.begin_round(now);
            } else {
                over = Some(RoundOver::Exhausted);
            }
        }
        if now >= self.phase_end {
            self.draining = true;
        }
        self.bucket.refill(now);
        Tick {
            burst: self.budget.burst_packets as u32,
            over,
        }
    }

    /// 对端先进入了下一轮：本端跟着换轮（没有重试额度了返回 `false`）。
    pub fn peer_moved_on(&mut self, now: Instant) -> bool {
        if now < self.finish_at {
            return false;
        }
        if self.attempts_left == 0 {
            return false;
        }
        self.attempts_left -= 1;
        self.begin_round(now);
        true
    }

    /// 下一个探测目标（`(通道, 目标地址)`）。
    pub fn next_target(
        &mut self,
        now: Instant,
        lanes: &[usize],
        targets: &Targets,
        failed_lanes: &HashSet<usize>,
        punched_lanes: &[usize],
        failed_ports: &HashSet<u16>,
    ) -> Option<(usize, SocketAddr)> {
        match self.mode {
            Mode::Basic => self.next_basic_target(now, targets),
            Mode::Pool => self.next_pool_target(lanes, targets, failed_lanes, punched_lanes),
            Mode::Anchor => self.next_anchor_target(targets, failed_ports),
        }
    }

    /// 普通打洞：每 50 毫秒一个探测，轮流试对端的各个地址。
    fn next_basic_target(
        &mut self,
        now: Instant,
        targets: &Targets,
    ) -> Option<(usize, SocketAddr)> {
        if targets.basic.is_empty() || now < self.next_probe_at {
            return None;
        }
        self.next_probe_at = now + BASIC_PROBE_INTERVAL;
        if self.probes >= self.limit() {
            return None;
        }
        let idx = self.basic_cursor % targets.basic.len();
        self.basic_cursor += 1;
        Some((0, targets.basic[idx]))
    }

    /// 池那一侧：轮着用每条通道发往锚点。
    fn next_pool_target(
        &mut self,
        lanes: &[usize],
        targets: &Targets,
        failed_lanes: &HashSet<usize>,
        punched_lanes: &[usize],
    ) -> Option<(usize, SocketAddr)> {
        loop {
            if self.lane_cursor >= lanes.len() {
                self.lane_cursor = 0;
                self.rounds_done += 1;
                if self.rounds_done >= self.budget.pool_probe_rounds {
                    return None;
                }
            }
            let lane = lanes[self.lane_cursor];
            self.lane_cursor += 1;
            if punched_lanes.contains(&lane) || failed_lanes.contains(&lane) {
                continue;
            }
            if targets.pool.is_empty() {
                return None;
            }
            let to = targets.pool[self.target_cursor % targets.pool.len()];
            self.target_cursor += 1;
            return Some((lane, to));
        }
    }

    /// 锚点那一侧：按端口升序喷池的公网 IP。
    fn next_anchor_target(
        &mut self,
        targets: &Targets,
        failed_ports: &HashSet<u16>,
    ) -> Option<(usize, SocketAddr)> {
        let port = self.ports.as_mut()?.next_port(failed_ports)?;
        Some((0, SocketAddr::new(targets.pool_ip, port)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget() -> control::Budget {
        control::Budget::DEFAULT
    }

    #[test]
    fn 令牌桶按速率补充_不超过突发() {
        let now = Instant::now();
        let mut bucket = TokenBucket::new(128, 8);
        for _ in 0..8 {
            assert!(bucket.take(), "突发额度内的令牌都能取");
        }
        assert!(!bucket.take(), "超出突发就没有了");
        // 过 100 毫秒：补 128 × 0.1 = 12.8 个，但最多攒 8 个
        bucket.refill(now + Duration::from_millis(100));
        for _ in 0..8 {
            assert!(bucket.take(), "补充后又能取满突发");
        }
        assert!(!bucket.take());
    }

    /// 一个池式调度器：3 秒一轮、收尾 3 秒、窗口 60 秒。
    fn pool_schedule(now: Instant, retry_rounds: u8) -> Schedule {
        let mut budget = budget();
        budget.round_duration_ms = 3_000;
        budget.retry_rounds = retry_rounds;
        Schedule::new(
            Mode::Pool,
            budget,
            budget.round_duration_ms,
            now + Duration::from_secs(60),
            now,
            None,
        )
    }

    #[test]
    fn 一轮到点换一轮_重试用完就结束() {
        let now = Instant::now();
        let mut schedule = pool_schedule(now, 1);
        // 第一轮：3 秒探测 + 3 秒收尾 = 6 秒
        let tick = schedule.tick(now + Duration::from_millis(3_500));
        assert!(tick.over.is_none(), "还没到换轮的时候");
        assert_eq!(schedule.attempt, 1);
        // 6 秒：换轮
        let tick = schedule.tick(now + Duration::from_secs(6));
        assert_eq!(tick.over, Some(RoundOver::Retry));
        assert_eq!(schedule.attempt, 2);
        // 再 6 秒：重试用完
        let tick = schedule.tick(now + Duration::from_secs(12));
        assert_eq!(tick.over, Some(RoundOver::Exhausted));
    }

    #[test]
    fn 排空阶段只发回应不发探测() {
        let now = Instant::now();
        let mut schedule = pool_schedule(now, 1);
        // 3.5 秒：探测已经停了（3 秒结束），进入收尾
        let tick = schedule.tick(now + Duration::from_millis(3_500));
        assert!(tick.burst > 0, "回应还有额度");
        assert!(schedule.draining(), "排空阶段");
        // 排空阶段不再给探测目标
        let targets = Targets::empty();
        assert!(
            schedule
                .next_target(now, &[0], &targets, &HashSet::new(), &[], &HashSet::new())
                .is_none(),
            "排空阶段只发回应"
        );
    }

    #[test]
    fn 普通打洞每_50_ms_最多一个探测() {
        let now = Instant::now();
        let mut schedule = Schedule::new(
            Mode::Basic,
            budget(),
            budget().round_duration_ms,
            now + Duration::from_secs(60),
            now,
            None,
        );
        let mut targets = Targets::empty();
        targets.basic = vec!["203.0.113.9:40000".parse().unwrap()];
        let lanes = [0usize];
        let failed_lanes = HashSet::new();
        let failed_ports = HashSet::new();
        let target = |schedule: &mut Schedule, now: Instant| {
            schedule.next_target(now, &lanes, &targets, &failed_lanes, &[], &failed_ports)
        };
        assert!(target(&mut schedule, now).is_some(), "第一个探测");
        assert!(target(&mut schedule, now).is_none(), "同一时刻不再发");
        assert!(
            target(&mut schedule, now + Duration::from_millis(50)).is_some(),
            "过了 50 毫秒又能发"
        );
    }
}
