//! 打洞状态机：把「经中继的连接」升级成「直连」。
//!
//! 两种打法，由两端的 NAT 映射行为决定（见 [`crate::stun`]）：
//!
//! ## 普通打洞（[`control::Mode::Basic`]）
//!
//! 两端都是锥形 NAT：各自往**对端的公网地址**发探测包，收到对方的回应就说明这条路双向可通。
//! 这是最常见的情况，几百毫秒就能打通。
//!
//! ## 池式打洞（[`control::Mode::Pool`]）
//!
//! 一端是对称 NAT（依赖映射），另一端是锥形：
//!
//! * 池那一侧给每个目的地分配的端口都不一样，对面根本猜不到它发包用的端口；
//! * 锚点发往「会合服务器看到的那个端口」的包，又会被池的 NAT 直接丢掉。
//!
//! 破法是「多开端口 + 大范围碰运气」：
//!
//! ```text
//!   池                           锚点（对外端口固定）
//!   ├─ 通道 1 ──探测 ─────────▶ ┬
//!   ├─ 通道 2 ──探测 ─────────▶ │  向池的公网 IP 喷 1024 个随机端口的探测，
//!   ├─ …                        │  其中一个恰好撞上某条通道的对外端口
//!   └─ 通道 128 ─探测 ────────▶ ┴
//!         ▲                      │
//!         └──── 命中的那条通道 ◀─┘  回应和之后的数据都走它
//! ```
//!
//! 池的每条通道都向锚点发过包，所以在池的 NAT 上各自留下了一条「放行锚点」的规则；
//! 锚点只要撞上其中任意一条通道的对外端口，那个包就能进来，双向就通了。
//! 128 条通道 × 1024 个端口，单轮命中率约 87%，重试一轮约 98%。
//!
//! ## 这个模块是纯状态机
//!
//! 协商、调度、命中判定都在这里，收发由外层驱动，所以能直接做单元测试
//! （见 `tests.rs`：用��个假 NAT 把两端对接起来，验证最难的那种组合能不能打通）。

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::control::{self, Msg};
use super::probe;
use crate::stun::MappingSample;

mod api;
pub(crate) mod budget;
mod negotiate;
mod ports;
mod schedule;
mod targets;

use budget::SharedBudget;
use negotiate::{Negotiation, Outcome};
use ports::Ports;
use schedule::{Mode as ScheduleMode, RoundOver, Schedule};
use targets::Targets;

pub use api::{Event, Stats, Step};

/// 调度周期：外层每隔这么久调一次 [`Punch::tick`]。
pub const TICK: Duration = Duration::from_millis(10);
/// 回应包的额度：从每轮的探测包预算里预留出来。
const ACK_RESERVE: u16 = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// 协商中（细节由 [`Negotiation`] 管）。
    Negotiating,
    /// 探测中。
    Probing,
    Done,
}

/// 打洞状态机。
pub struct Punch {
    is_dialer: bool,
    /// 构造时取的 NAT 采样快照（自己的）。
    samples: Vec<MappingSample>,
    /// 会合服务器眼里的自己的公网地址（没有 STUN 时的兜底目标）。
    my_public: Option<SocketAddr>,
    /// 会合服务器眼里的对端的公网地址（普通打洞的兜底目标）。
    peer_public: Option<SocketAddr>,
    /// 对端登记过的地址（普通打洞的额外目标）。
    peer_addrs: Vec<SocketAddr>,

    /// 协商状态机（`begin` 之后才有）。
    negotiation: Option<Negotiation>,
    /// 本机的共享预算（池式打洞按设备限流）。
    shared: Arc<SharedBudget>,
    /// 方案采用了没有（避免重复采用）。
    adopted: bool,
    /// 整个升级窗口的截止时刻。
    deadline: Instant,
    state: State,

    budget: control::Budget,
    /// 协商出来的单轮探测时长（毫秒）。
    duration_ms: u32,
    round: [u8; 16],
    mode: control::Mode,
    is_pool: bool,
    anchor: SocketAddr,
    pool_ip: IpAddr,

    lanes: Option<Vec<usize>>,

    /// 这一轮要探测的目标（普通打洞的目标、池侧的目标、对端已知的 IP、端口预测）。
    targets: Targets,
    /// 锚点这一轮喷的端口（开探测时交给调度器）。
    ports: Option<Ports>,
    /// 锚点的目标端口提示。`None` = 随机采样；`Some` = 按给定列表依次取（测试用）。
    pending_hints: Option<Vec<u16>>,
    /// 探测调度器（进入探测阶段后才有）。
    schedule: Option<Schedule>,

    punched: Vec<(usize, SocketAddr)>,
    /// 已经打通的通道（给调度器用：打通过的通道不再发探测）。
    punched_lanes: Vec<usize>,
    /// 收到了多少个对端的探测包（验签通过的）。
    probes_rx: u64,
    /// 收到了多少个对端的回应（验签通过的）。
    acks_rx: u64,
    failed_lanes: HashSet<usize>,
    failed_ports: HashSet<u16>,

    channel: probe::Channel,
}

impl Punch {
    /// 新建一个还没开始的打洞。
    ///
    /// （`Punch` 只服务 `link::upgrade` —— crate 内部；共享预算的类型也在 crate 内部，
    /// 所以构造器不公开。）
    ///
    /// * `keys`：探测包的签名密钥，从已建立的 QUIC 连接导出；
    /// * `samples`：本端 NAT 的采样快照；
    /// * `my_public` / `peer_public`：会合服务器眼里的双方公网地址；
    /// * `peer_addrs`：对端登记过的其它地址（内网地址等）；
    /// * `deadline`：整个升级窗口的截止时刻。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        is_dialer: bool,
        keys: probe::Keys,
        budget: control::Budget,
        samples: Vec<MappingSample>,
        my_public: Option<SocketAddr>,
        peer_public: Option<SocketAddr>,
        peer_addrs: Vec<SocketAddr>,
        deadline: Instant,
        shared: Arc<SharedBudget>,
    ) -> Self {
        let sender = if is_dialer {
            probe::Sender::Dialer
        } else {
            probe::Sender::Listener
        };
        Self {
            is_dialer,
            samples,
            my_public,
            peer_public,
            peer_addrs,
            negotiation: None,
            adopted: false,
            shared,
            deadline,
            state: State::Done,
            budget,
            duration_ms: 0,
            round: [0; 16],
            mode: control::Mode::Basic,
            is_pool: false,
            anchor: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
            pool_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            lanes: None,
            targets: Targets::empty(),
            ports: None,
            pending_hints: None,
            schedule: None,
            punched: Vec::new(),
            punched_lanes: Vec::new(),
            probes_rx: 0,
            acks_rx: 0,
            failed_lanes: HashSet::new(),
            failed_ports: HashSet::new(),
            channel: probe::Channel::new(keys, sender),
        }
    }

    /// 本端是不是「池」那一侧。方案定下来之前是 `false`。
    pub fn is_pool(&self) -> bool {
        self.is_pool
    }

    /// 本端这次参与打洞的通道。
    pub fn lanes(&self) -> Vec<usize> {
        self.lanes.clone().unwrap_or_default()
    }

    /// 一共发出去多少个探测包。
    pub fn probes_sent(&self) -> u64 {
        self.schedule
            .as_ref()
            .map(|s| s.probes_total())
            .unwrap_or(0)
    }

    /// 这次打洞的收发统计。
    pub fn stats(&self) -> Stats {
        Stats {
            probes_sent: self.probes_sent(),
            probes_rx: self.probes_rx,
            acks_rx: self.acks_rx,
            hits: self.punched.len(),
            rounds: self.schedule.as_ref().map(|s| s.attempt()).unwrap_or(0),
            lanes: self.lanes.as_deref().map(|lanes| lanes.len()).unwrap_or(0),
        }
    }

    /// 已经结束了吗。
    pub fn is_done(&self) -> bool {
        self.state == State::Done
    }

    /// 正在探测吗（协商完成、双方都已开始）。
    pub fn is_probing(&self) -> bool {
        self.state == State::Probing
    }

    /// 当前这一轮的编号。
    pub fn round(&self) -> [u8; 16] {
        self.round
    }

    /// 本端发探测包时用的签名身份。
    pub fn sender(&self) -> probe::Sender {
        self.channel.sender()
    }

    /// 把一个探测包编码成可以发出去的字节。
    pub fn encode_probe(&self, packet: &probe::Probe) -> Vec<u8> {
        self.channel.encode(packet).to_vec()
    }

    /// 当前正在用的通道（打通了的那条）。
    pub fn active_lane(&self) -> Option<usize> {
        self.punched.first().map(|(lane, _)| *lane)
    }

    /// 指定锚点使用的目标端口（代替随机采样）。只给测试用：让「撞上」变成确定的事。
    pub fn set_port_hints(&mut self, ports: Vec<u16>) {
        self.pending_hints = Some(ports);
    }

    // ── 协商 ──────────────────────────────────────────────────────────────────

    /// 开始：发 Hello。
    pub fn begin(&mut self, now: Instant, out: &mut Vec<Step>) {
        let hello = control::Hello {
            samples: control::pack_samples(&self.samples, now),
            public: self.my_public,
            budget: self.budget,
            remaining_ms: remaining_ms(self.deadline, now),
        };
        let (negotiation, msg) = Negotiation::new(
            self.is_dialer,
            self.budget,
            self.deadline,
            now,
            hello,
            self.shared.clone(),
        );
        tracing::trace!("协商开始：阶段 {:?}", negotiation.phase());
        self.negotiation = Some(negotiation);
        self.state = State::Negotiating;
        out.push(Step::Send(msg));
    }

    /// 收到对端的一条控制消息。
    pub fn on_msg(&mut self, msg: Msg, now: Instant, out: &mut Vec<Step>, events: &mut Vec<Event>) {
        if self.state == State::Done {
            return;
        }
        let Some(negotiation) = self.negotiation.as_mut() else {
            return;
        };
        let outcome = negotiation.on_msg(msg, now, out);
        self.apply_outcome(outcome, now, events);
    }

    /// 按协商的结果往下走。
    fn apply_outcome(&mut self, outcome: Outcome, now: Instant, events: &mut Vec<Event>) {
        match outcome {
            Outcome::Pending => {}
            Outcome::Adopted => self.adopt_plan(),
            Outcome::Probing => {
                self.adopt_plan();
                self.start_probing(now);
            }
            Outcome::Finished { reason } => {
                self.state = State::Done;
                events.push(Event::Finished { reason });
            }
        }
    }

    /// 采用谈定的方案（只做一次）。
    fn adopt_plan(&mut self) {
        if self.adopted {
            return;
        }
        let plan = self.negotiation.as_ref().and_then(|n| n.plan()).cloned();
        let peer = self
            .negotiation
            .as_ref()
            .and_then(|n| n.peer_hello())
            .cloned();
        if let (Some(plan), Some(peer)) = (plan, peer) {
            self.adopt(&plan, &peer);
            self.adopted = true;
        }
    }

    /// 双方都就绪了：开始探测。
    fn start_probing(&mut self, now: Instant) {
        self.state = State::Probing;
        // 进入探测前清一次「我发出去过哪些探测」。
        // **换轮时不清**：换轮只是换一批目标，上一轮迟到的回应照样说明那条路是通的
        // （清了就把那一轮打通过的路径白打了）。表的大小由探测包预算兜着
        // （每轮最多几百条），不会无限涨。
        self.channel.clear_outstanding();
        let mode = match (self.mode, self.is_pool) {
            (control::Mode::Basic, _) => ScheduleMode::Basic,
            (control::Mode::Pool, true) => ScheduleMode::Pool,
            (control::Mode::Pool, false) => ScheduleMode::Anchor,
        };
        self.schedule = Some(Schedule::new(
            mode,
            self.budget,
            self.duration_ms,
            self.deadline,
            now,
            self.ports.take(),
        ));
        tracing::debug!(
            "打洞开始（{}）：{}",
            self.role_label(),
            if self.is_pool { "池" } else { "锚点" },
        );
    }

    /// 本端在这次打洞里的角色（给日志用）。
    pub fn role_label(&self) -> &'static str {
        match (self.mode, self.is_pool) {
            (control::Mode::Basic, _) => "普通",
            (control::Mode::Pool, true) => "池式·池",
            (control::Mode::Pool, false) => "池式·锚点",
        }
    }

    /// 采用方案：确定角色、地址、目标和预算。
    fn adopt(&mut self, plan: &control::Plan, peer_hello: &control::Hello) {
        self.round = plan.round;
        self.mode = plan.mode;
        self.is_pool = plan.mode == control::Mode::Pool && plan.anchor_is_dialer != self.is_dialer;
        self.anchor = plan.anchor_endpoint;
        self.pool_ip = plan.pool_ip;
        self.budget = plan.budget;
        self.duration_ms = plan.duration_ms;
        // 锚点只用主通道（0 号），不用开备用通道
        if !self.is_pool {
            self.lanes = Some(vec![0]);
        }

        // 目标：普通打洞的对端地址、池侧的目标、对端已知的 IP、端口预测。
        self.targets = Targets::build(
            plan,
            self.is_dialer,
            peer_hello,
            self.peer_public,
            &self.peer_addrs,
        );
        tracing::debug!(
            "池的探测目标：{} 个（预测 {} 个）；对端上报的采样：{:?}；对端公网：{:?}；对端候选：{:?}",
            self.targets.pool.len(),
            self.targets.predicted.len(),
            peer_hello
                .samples
                .iter()
                .map(|x| x.mapped)
                .collect::<Vec<_>>(),
            peer_hello.public,
            self.peer_addrs
        );

        // 锚点每一轮喷的端口：先试预测端口，再随机补。
        let mut ports = Ports::new(
            plan.pool_ip,
            self.targets.predicted.clone(),
            self.targets.skip_ports.clone(),
        );
        if let Some(hints) = self.pending_hints.take() {
            ports.set_hints(hints);
        }
        self.ports = Some(ports);
    }

    /// 外层把通道开好了。
    pub fn lanes_opened(&mut self, lanes: Vec<usize>, now: Instant, out: &mut Vec<Step>) {
        if self.state != State::Negotiating {
            return;
        }
        self.lanes = Some(lanes.clone());
        let Some(negotiation) = self.negotiation.as_mut() else {
            return;
        };
        let outcome = negotiation.lanes_opened(lanes, now, out);
        if outcome == Outcome::Probing {
            self.start_probing(now);
        }
    }

    // ── 探测 ──────────────────────────────────────────────────────────────────

    /// 推进一小步。外层每隔 [`TICK`] 调一次。
    pub fn tick(&mut self, now: Instant, out: &mut Vec<Step>, events: &mut Vec<Event>) {
        if self.state == State::Done {
            return;
        }
        if now >= self.deadline {
            self.finish("timeout", out, events);
            return;
        }
        match self.state {
            State::Negotiating => {
                let outcome = self
                    .negotiation
                    .as_mut()
                    .and_then(|negotiation| negotiation.tick(now, out));
                if let Some(outcome) = outcome {
                    self.apply_outcome(outcome, now, events);
                }
            }
            State::Probing => self.tick_probing(now, out, events),
            State::Done => {}
        }
    }

    fn tick_probing(&mut self, now: Instant, out: &mut Vec<Step>, events: &mut Vec<Event>) {
        let Some(schedule) = self.schedule.as_mut() else {
            return;
        };
        let tick = schedule.tick(now);
        match tick.over {
            Some(RoundOver::Exhausted) => {
                self.finish("exhausted", out, events);
                return;
            }
            Some(RoundOver::Retry) => {
                tracing::info!(
                    "这一轮没打通（已发探测 {} 个），换一批目标再试一轮",
                    schedule.probes_total()
                );
            }
            None => {}
        }

        // 回应优先：对端在等它确认那条路是通的。
        // 回应必须从收到探测的那条通道发回去：换了通道源端口就变了，对端 NAT 不认。
        let mut burst = tick.burst;
        while burst > 0 {
            let Some(schedule) = self.schedule.as_mut() else {
                break;
            };
            if !schedule.token_available() {
                break;
            }
            let Some((lane, to, packet)) = self.channel.pop_ack() else {
                break;
            };
            schedule.take_token();
            out.push(Step::SendProbe { lane, to, packet });
            burst -= 1;
        }
        if self.schedule.as_ref().is_some_and(|s| s.draining()) {
            return;
        }

        // 探测：普通打洞每 50 毫秒一个，池式按这一拍的额度来。
        self.tick_probes(now, out, burst);
    }

    /// 发探测：普通打洞每 50 毫秒最多一个（不用令牌桶，20 pps 足够）；
    /// 池式打洞按这一拍的额度来（池轮着用每条通道发往锚点，锚点往池的公网 IP 喷端口）。
    fn tick_probes(&mut self, now: Instant, out: &mut Vec<Step>, mut burst: u32) {
        let basic = self.mode == control::Mode::Basic;
        if basic {
            burst = 1;
        }
        let lanes = self.lanes.clone().unwrap_or_default();
        let failed_lanes = self.failed_lanes.clone();
        let failed_ports = self.failed_ports.clone();
        while burst > 0 {
            let Some(schedule) = self.schedule.as_mut() else {
                break;
            };
            if !basic && (!schedule.token_available() || schedule.probes() >= schedule.limit()) {
                break;
            }
            let Some((lane, to)) = schedule.next_target(
                now,
                &lanes,
                &self.targets,
                &failed_lanes,
                &self.punched_lanes,
                &failed_ports,
            ) else {
                break;
            };
            let packet = self.channel.make_probe(self.round, lane as u64);
            self.channel.record_sent(packet.nonce, to);
            schedule.note_probe();
            if !basic {
                schedule.take_token();
            }
            burst -= 1;
            out.push(Step::SendProbe { lane, to, packet });
        }
    }

    /// 收到一个探测报文。
    ///
    /// 它只会产出事件，不会直接发包：回应要先排队，等下一次 [`Self::tick`] 按速率发出去。
    pub fn on_probe(
        &mut self,
        lane: usize,
        from: SocketAddr,
        buf: &[u8],
        now: Instant,
        events: &mut Vec<Event>,
    ) {
        if self.state != State::Probing || now >= self.deadline {
            return;
        }
        // 对端可能已经开始了下一轮（两边开始探测的时刻本来就差一个来回）。
        // 这时不能以「我这轮已经结束」为由丢包，跟着换轮就是——两轮用的是同一个轮次编号。
        if let Some(schedule) = self.schedule.as_mut() {
            if !schedule.peer_moved_on(now) && now >= schedule.finish_at() {
                return;
            }
        }
        // 只有自己这次参与打洞的通道、且来自约定地址的包才算数
        if !self
            .lanes
            .as_deref()
            .is_some_and(|lanes| lanes.contains(&lane))
        {
            return;
        }
        if self.mode == control::Mode::Pool && !self.targets.peer_ips.is_empty() {
            // 池式打洞里对端的地址可能有好几个来源（公网映射、局域网候选），
            // 只要 IP 是已知的就算——身份由探测包的 HMAC 签名把关。
            if !self.targets.peer_ips.contains(&from.ip()) {
                return;
            }
        }
        // 验证失败过的路径彻底不理：不回应、不上报，也不再去碰它
        if self.is_failed(lane, from) {
            return;
        }

        match self.channel.on_packet(from, buf, self.round) {
            Some(probe::Outcome::Probe { to, echo }) => {
                self.probes_rx += 1;
                self.channel.queue_ack(lane, to, echo);
                self.punched(lane, from, events);
            }
            Some(probe::Outcome::Hit { peer }) => {
                self.acks_rx += 1;
                self.punched(lane, peer, events);
            }
            None => {}
        }
    }

    /// 这条路径是不是被外层判定过「走不通」。
    ///
    /// 池按通道记（每条通道一个对外端口）；锚点按对端端口记（它只有一条通道）。
    fn is_failed(&self, lane: usize, peer: SocketAddr) -> bool {
        if self.is_pool {
            self.failed_lanes.contains(&lane)
        } else {
            self.failed_ports.contains(&peer.port())
        }
    }

    /// 记下一条打通的路径并通知外层。
    fn punched(&mut self, lane: usize, peer: SocketAddr, events: &mut Vec<Event>) {
        if self.is_failed(lane, peer) || self.punched.iter().any(|(l, p)| *l == lane && *p == peer)
        {
            return;
        }
        self.punched.push((lane, peer));
        self.punched_lanes.push(lane);
        events.push(Event::Punched { lane, peer });
    }

    /// 外层验证过这条路径走不通：记住，之后不再理它。
    ///
    /// 这种情况是真实存在的：小探测包收得到，真正的大包数据却过不去（路径 MTU 太小之类）。
    pub fn mark_failed(&mut self, lane: usize, peer: SocketAddr) {
        self.punched.retain(|(l, p)| !(*l == lane && *p == peer));
        self.punched_lanes.retain(|l| *l != lane);
        if self.is_pool {
            self.failed_lanes.insert(lane);
        } else {
            self.failed_ports.insert(peer.port());
        }
    }

    /// 直连已经用上了，结束这次打洞。
    ///
    /// 这里**只发 Cancel**，不关通道：池式打洞里，锚点用的那条通道和池自己命中的
    /// 那条可能不是同一条（锚点用的是「它先收到探测的那条」，池用的是
    /// 「它收到回执的那条」）。关了锚点正在用的那条，锚点发来的包就全丢了，
    /// 表现是「路径切换成功、验证也过了，但过一会儿连接自己断掉」。
    /// 通道的回收交给链路层（`link::upgrade` 的 `reclaim_lanes`）：
    /// 它知道该保留哪两条（命中的那条 + 打洞用的第一条），其余的池式备用通道才关。
    /// 中继路径只走 0 号通道，多留这些 socket 不影响传输。
    pub fn stop(&mut self, out: &mut Vec<Step>) {
        if self.state == State::Done {
            return;
        }
        self.state = State::Done;
        if let Some(negotiation) = self.negotiation.as_mut() {
            negotiation.stop(out);
        }
    }

    /// 直连还没用上，但这次打洞要结束了。
    fn finish(&mut self, reason: &str, out: &mut Vec<Step>, events: &mut Vec<Event>) {
        self.state = State::Done;
        // 名额还回去：不然这个名额会被占满整个升级窗口，
        // 同设备上别的链路等不到名额，只能一直走中继。
        if let Some(negotiation) = self.negotiation.as_mut() {
            negotiation.release_lease();
        }
        out.push(Step::Send(Msg::Cancel(reason.to_string())));
        out.push(Step::CloseLanes);
        events.push(Event::Finished {
            reason: reason.to_string(),
        });
    }
}

fn remaining_ms(deadline: Instant, now: Instant) -> u32 {
    deadline
        .saturating_duration_since(now)
        .as_millis()
        .min(u32::MAX as u128) as u32
}

#[cfg(test)]
mod tests;
