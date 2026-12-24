//! IPv6 先行探测的状态机。
//!
//! 两台设备都有公网 IPv6 时，直连那一段可以走 IPv6：各自从 IPv6 通道向对端的
//! IPv6 候选发探测包，收到回应就算这条路双向可通。
//!
//! 这个状态机只管「什么时候发、什么时候算命中」，收发由 [`crate::link::upgrade`]
//! 驱动 —— 和 [`crate::link::punch`] 一样，可以直接做单元测试。
//!
//! ## 为什么「只有收到回应才算命中」
//!
//! IPv4 打洞流程里「收到对方探测」也算命中（单向可达就够了，后面靠切换与验证兜底）。
//! 但 IPv6 先行阶段**不能**这样：IPv6 的单边可达很常见（一端有 IPv6、另一端没有，
//! 或者对端在蜂窝网后面），带着这种「命中」进 IPv4 阶段，就会切到一条死路径，
//! 白等 8 秒验证超时。
//!
//! 所以这里的规则是：**收到回应才算命中**。命中之后再多等
//! [`V6_HIT_GRACE`]，等对端也看到我们；等不到就作废，退回 IPv4 打洞。

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use super::board;
use super::probe;

/// IPv6 互探的窗口。
///
/// **不是 2 秒**：两端「就绪」的时间可能差 2 秒以上（先拨号的那端连上之前，
/// 后启动的那端还没链路，探测包发过去也没人收）。窗口太短会整个落空 ——
/// 对方的探测开始时 ours 早就停了。5 秒能覆盖这个时间差。
///
/// 窗口到了**只是不再探 IPv6**，不是「放弃直连」：IPv4 打洞是并行的，
/// 它照旧继续。
pub(crate) const V6_PHASE: Duration = Duration::from_secs(5);
/// 每隔多久发一轮探测。
pub(crate) const V6_PROBE_INTERVAL: Duration = Duration::from_millis(250);
/// 命中之后再多等多久：等对端也看到我们（对端可能要等它的下一个 tick）。
pub(crate) const V6_HIT_GRACE: Duration = Duration::from_secs(1);
/// 最多探几个目标（一台设备通常 1～3 个 IPv6 地址）。
pub(crate) const MAX_V6_TARGETS: usize = 4;

/// 从候选里挑出要探的 IPv6 目标。
///
/// 只留 IPv6、端口非 0 的地址，去重，最多 [`MAX_V6_TARGETS`] 个。
pub(crate) fn targets(candidates: &[SocketAddr]) -> Vec<SocketAddr> {
    let mut out: Vec<SocketAddr> = Vec::new();
    for addr in candidates {
        if !addr.is_ipv6() || addr.port() == 0 {
            continue;
        }
        if out.contains(addr) {
            continue;
        }
        out.push(*addr);
        if out.len() >= MAX_V6_TARGETS {
            break;
        }
    }
    out
}

/// 状态机要发的一步。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum V6Step {
    /// 往这个地址发这个包。
    Send { to: SocketAddr, bytes: Vec<u8> },
}

/// IPv6 互探的状态机。
pub(crate) struct V6Probe {
    /// 探测往来的共用实现（发探测、收探测、回确认、认命中）。
    channel: probe::Channel,
    /// 本端的轮次（两端从同一份握手材料算出来必然一致）。
    round: [u8; 16],
    /// 走哪条通道发。
    lane: usize,
    /// 要探的目标。
    targets: Vec<SocketAddr>,
    /// 下一次发探测的时刻。
    next_probe_at: Instant,
    /// 阶段结束的时刻（没命中时是 `until`；命中后延长到「命中 + V6_HIT_GRACE」）。
    deadline: Instant,
    /// 总的截止时刻（命中后的延长也不能超过它）。
    until: Instant,
    /// 已经发了多少个探测。
    sent: u32,
    /// 最近一次 `tick` 的时刻（收到包时用它当「现在」，免得再传一个参数）。
    last_now: Instant,
    /// 已经命中的对端地址（**只有收到回应才算**）。
    hit: Option<SocketAddr>,
    /// 收到对端探测的次数（诊断用：区分「一个包都没收到」与「收到了但没回应」）。
    probes_rx: u32,
    /// 收到对端回应（ACK）的次数（诊断用）。
    acks_rx: u32,
    /// 收到过**对端的探测**的来源地址。
    ///
    /// 这是「对端也在同一条路径上」的凭据：只有既收到了对端的探测、
    /// 自己的探测也拿到了回应（而且两者来自同一个地址），
    /// 才能确定这条路径是**双向**的。
    ///
    /// 为什么必须这样：单向可达时（本端探得到对端、对端探不到本端，
    /// 或者反过来），只凭「自己的探测拿到了回应」就切过去，
    /// 两端会选到**不同的地址族**（一方切 IPv6、另一方切 IPv4），
    /// 方向不对称 → 两边验证都超时 → 直连彻底坏掉（比不做 IPv6 更差）。
    peer_probed: Option<SocketAddr>,
}

impl V6Probe {
    /// 新建一个状态机。
    pub(crate) fn new(
        keys: probe::Keys,
        sender: probe::Sender,
        lane: usize,
        targets: Vec<SocketAddr>,
        now: Instant,
        until: Instant,
    ) -> Self {
        Self {
            round: keys.v6_round,
            channel: probe::Channel::new(keys, sender),
            lane,
            targets,
            next_probe_at: now,
            deadline: until,
            until,
            sent: 0,
            last_now: now,
            hit: None,
            probes_rx: 0,
            acks_rx: 0,
            peer_probed: None,
        }
    }

    /// 走哪条通道发。
    #[allow(dead_code)] // 升级任务用它选通道（见 `crate::link::upgrade`）
    pub(crate) fn lane(&self) -> usize {
        self.lane
    }

    /// 已经命中的对端地址（没命中是 `None`）。
    ///
    /// **收到回应才算命中**：只收到对方的探测不算 —— 那只说明单向可达。
    pub(crate) fn hit(&self) -> Option<SocketAddr> {
        // **必须是双向的**：自己的探测拿到了回应（`hit`），
        // 而且对端的探测也到了（`peer_probed`）。
        //
        // 只有回应没有对端的探测 = 单向可达 → 不算命中。
        match (self.hit, self.peer_probed) {
            (Some(peer), Some(from)) if same_path(peer, from) => Some(peer),
            _ => None,
        }
    }

    /// 已经发了多少个探测。
    pub(crate) fn probes_sent(&self) -> u32 {
        self.sent
    }

    /// 收到了多少个对端的探测。
    pub(crate) fn probes_rx(&self) -> u32 {
        self.probes_rx
    }

    /// 收到了多少个对端的回应（ACK）。
    pub(crate) fn acks_rx(&self) -> u32 {
        self.acks_rx
    }

    /// 收到过对端探测的来源地址（没收到是 `None`）。
    pub(crate) fn peer_probed(&self) -> Option<SocketAddr> {
        self.peer_probed
    }

    /// 已经命中的对端地址（**不看双向条件**，只看「自己的探测拿到了回应」）。
    ///
    /// 诊断用：命中条件不满足时，要能分清是「地址对不上」还是「压根没收到回应」。
    pub(crate) fn acked_peer(&self) -> Option<SocketAddr> {
        self.hit
    }

    /// 推进一步。返回 `false` 表示这一阶段结束了。
    ///
    /// 到点了还没发就发一轮：给每个目标发一个探测。
    pub(crate) fn tick(&mut self, now: Instant, out: &mut Vec<V6Step>) -> bool {
        self.last_now = now;
        if now >= self.deadline {
            return false;
        }
        if now >= self.next_probe_at {
            for target in &self.targets {
                let probe = self.channel.make_probe(self.round, self.lane as u64);
                self.channel.record_sent(probe.nonce, *target);
                let bytes = self.channel.encode(&probe);
                out.push(V6Step::Send {
                    to: *target,
                    bytes: bytes.to_vec(),
                });
                self.sent += 1;
            }
            self.next_probe_at = now + V6_PROBE_INTERVAL;
        }
        true
    }

    /// 收到一个包。
    ///
    /// * 收到**探测**：回一个确认（排进 `out`），**不算命中**；
    /// * 收到**确认**：说明这条路双向可通 → 命中，阶段延长到「命中 + `V6_HIT_GRACE`」。
    ///
    /// 返回命中的对端地址（没命中是 `None`）。
    pub(crate) fn on_probe(
        &mut self,
        from: SocketAddr,
        buf: &[u8],
        out: &mut Vec<V6Step>,
    ) -> Option<SocketAddr> {
        match self.channel.on_packet(from, buf, self.round) {
            Some(probe::Outcome::Probe { to, echo }) => {
                // 对端也在这条路径上（它探得到我们）—— 记下来。
                // 只有「对端探测 + 自己的回应」凑齐了，才算双向命中。
                self.probes_rx += 1;
                tracing::debug!("IPv6：收到对端的探测，来自 {from}");
                if self.peer_probed.is_none() {
                    self.peer_probed = Some(from);
                }
                let bytes = self.channel.encode(&echo);
                out.push(V6Step::Send {
                    to,
                    bytes: bytes.to_vec(),
                });
                self.hit()
            }
            Some(probe::Outcome::Hit { peer }) => {
                self.acks_rx += 1;
                tracing::debug!("IPv6：收到对端的回应，来自 {peer}");
                if self.hit.is_none() {
                    self.hit = Some(peer);
                    // 多等一会儿：等对端也看到我们（对端可能要等它自己的下一个 tick）。
                    // 命中后只再多等一小会儿（等对端也看到我们），
                    // 但不超过总的截止时刻。
                    self.deadline = (self.last_now + V6_HIT_GRACE).min(self.until);
                }
                self.hit()
            }
            None => None,
        }
    }
}

/// 两个地址算不算「同一条路」。
///
/// * IPv6：**同一个 /64 前缀**就算。
///   运营商的临时地址（privacy address）会换，但 /64 前缀不会换 ——
///   要求完整地址相等的话，对端换一次地址这条直连就废了。
///   （入站改写也是按 /64 兜底的，两边的口径一致。）
/// * IPv4：必须同一个 IP（NAT 的映射端口会变，出口 IP 不变）。
fn same_path(a: SocketAddr, b: SocketAddr) -> bool {
    match (a.ip(), b.ip()) {
        (IpAddr::V6(x), IpAddr::V6(y)) => board::v6_prefix64(x) == board::v6_prefix64(y),
        (x, y) => x == y,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> probe::Keys {
        probe::Keys {
            dialer: [1; 32],
            listener: [2; 32],
            generation: [3; 16],
            v6_round: [9; 16],
        }
    }
    fn a() -> SocketAddr {
        "[2001:db8::a]:5000".parse().unwrap()
    }
    fn b() -> SocketAddr {
        "[2001:db8::b]:5000".parse().unwrap()
    }

    /// 一对互相探对方的状态机。
    fn pair(now: Instant) -> (V6Probe, V6Probe) {
        let until = now + V6_PHASE;
        (
            V6Probe::new(keys(), probe::Sender::Dialer, 7, vec![b()], now, until),
            V6Probe::new(keys(), probe::Sender::Listener, 7, vec![a()], now, until),
        )
    }

    /// 推进一拍，返回这一拍要发的包。
    fn out_of(x: &mut V6Probe, now: Instant) -> Vec<V6Step> {
        let mut out = Vec::new();
        x.tick(now, &mut out);
        out
    }

    /// 把 `steps` 里的包投给 `to`；返回 (要发回去的包, 投这些包时产生的命中)。
    ///
    /// `from` 是**发送方**的地址（真实场景里来源地址是发送方的）——
    /// 不是目的地址：判据「对端的探测与我自己的回应来自同一个地址」靠的就是它。
    ///
    /// **命中的判据是 `on_probe` 的返回值**（升级任务就靠它判断），
    /// 所以这里把它收上来，不能只看 `hit()` 字段。
    fn deliver(
        to: &mut V6Probe,
        from: SocketAddr,
        steps: Vec<V6Step>,
    ) -> (Vec<V6Step>, Vec<SocketAddr>) {
        let mut reply = Vec::new();
        let mut hits = Vec::new();
        for step in steps {
            let V6Step::Send { bytes, .. } = step;
            if let Some(peer) = to.on_probe(from, &bytes, &mut reply) {
                hits.push(peer);
            }
        }
        (reply, hits)
    }

    #[test]
    fn 两端互探都能命中() {
        let now = Instant::now();
        let (mut x, mut y) = pair(now);
        let (sx, sy) = (out_of(&mut x, now), out_of(&mut y, now));
        let (ry, _) = deliver(&mut y, a(), sx);
        let (rx, _) = deliver(&mut x, b(), sy);
        let (_, x_hits) = deliver(&mut x, b(), ry);
        let (_, y_hits) = deliver(&mut y, a(), rx);
        assert_eq!(x_hits, vec![b()], "收到回应才算命中");
        assert_eq!(y_hits, vec![a()]);
        assert_eq!(x.hit(), Some(b()));
        assert_eq!(y.hit(), Some(a()));
    }

    #[test]
    fn 单边可达不算命中() {
        let now = Instant::now();
        let until = now + V6_PHASE;
        let (mut x, mut y) = (
            V6Probe::new(keys(), probe::Sender::Dialer, 7, vec![b()], now, until),
            V6Probe::new(keys(), probe::Sender::Listener, 7, vec![a()], now, until),
        );

        // 只把 **y 的探测**投给 x：x 看到了对端在探，但 x 自己的探测没有得到回应。
        let sy = out_of(&mut y, now);
        let (reply, hits) = deliver(&mut x, b(), sy);
        assert!(!reply.is_empty(), "x 回应了");
        assert!(
            hits.is_empty(),
            "只有对端的探测，没有自己探测的回应 → 单边，不算命中"
        );
        assert_eq!(x.hit(), None, "单边可达不算命中：两端会选到不同的地址族");

        // 反过来也一样：只收到回应（对方探到了我们）但没收到对方的探测。
        let mut z = V6Probe::new(keys(), probe::Sender::Dialer, 7, vec![b()], now, until);
        let sx = out_of(&mut x, now);
        let (_reply, hits) = deliver(&mut z, b(), sx);
        assert!(hits.is_empty());
        assert_eq!(z.hit(), None, "单边可达不算命中");
    }

    #[test]
    fn 只收到探测不算命中() {
        let now = Instant::now();
        let (mut x, mut y) = pair(now);

        // 只有 x 的包到得了 y；y 的探测和回包都到不了 x
        let sx = out_of(&mut x, now);
        out_of(&mut y, now);
        let (reply, hits) = deliver(&mut y, a(), sx);
        assert!(!reply.is_empty(), "y 收到了探测，也回应了");
        assert!(hits.is_empty(), "收到探测只回应，不算命中");
        assert_eq!(y.hit(), None, "收到探测只回应，不算命中");
        assert_eq!(x.hit(), None, "自己的探测没有得到回应，不算命中");
    }

    #[test]
    fn 轮次不一致的包不产生命中() {
        let now = Instant::now();
        let mut other = keys();
        other.v6_round = [8; 16];
        let until = now + V6_PHASE;
        let (mut x, mut y) = (
            V6Probe::new(keys(), probe::Sender::Dialer, 7, vec![b()], now, until),
            V6Probe::new(other, probe::Sender::Listener, 7, vec![a()], now, until),
        );
        let (sx, sy) = (out_of(&mut x, now), out_of(&mut y, now));
        let (ry, _) = deliver(&mut y, a(), sx);
        let (rx, _) = deliver(&mut x, b(), sy);
        deliver(&mut x, b(), ry);
        deliver(&mut y, a(), rx);
        assert_eq!((x.hit(), y.hit()), (None, None));
    }

    #[test]
    fn 到期就结束() {
        let now = Instant::now();
        let mut x = V6Probe::new(
            keys(),
            probe::Sender::Dialer,
            7,
            vec![a(), b()],
            now,
            now + V6_PHASE,
        );
        let mut out = Vec::new();
        let mut t = now;
        while x.tick(t, &mut out) {
            t += V6_PROBE_INTERVAL;
        }
        assert_eq!(t - now, V6_PHASE);
        let rounds = (V6_PHASE.as_millis() / V6_PROBE_INTERVAL.as_millis()) as u32;
        assert_eq!(x.probes_sent(), 2 * rounds, "2 个目标 × 每轮一次");
    }

    #[test]
    fn 签名不对的包不产生命中() {
        let now = Instant::now();
        let (mut x, mut y) = pair(now);
        let mut sx = out_of(&mut x, now);
        let last = sx.len() - 1;
        let V6Step::Send { bytes, .. } = &mut sx[last];
        bytes[70] ^= 0xff; // HMAC 区（最后 16 字节）改一位
        let (reply, hits) = deliver(&mut y, a(), sx);
        assert!(reply.is_empty(), "验不过就不回应");
        assert!(hits.is_empty(), "验不过就不算命中");
        assert_eq!(y.hit(), None);
    }

    #[test]
    fn 同一个_64_前缀的不同地址也算命中() {
        // 运营商的临时地址会换，但 /64 前缀不换 —— 不能要求完整地址相等。
        let now = Instant::now();
        let until = now + V6_PHASE;
        let x_target: SocketAddr = "[2001:db8:1::9]:5000".parse().unwrap();
        let y_probe_from: SocketAddr = "[2001:db8:1::1]:5000".parse().unwrap();
        let ack_from: SocketAddr = "[2001:db8:1::3]:5000".parse().unwrap();
        let mut x = V6Probe::new(keys(), probe::Sender::Dialer, 7, vec![x_target], now, until);
        let mut y = V6Probe::new(
            keys(),
            probe::Sender::Listener,
            7,
            vec!["[2001:db8:1::2]:5000".parse().unwrap()],
            now,
            until,
        );

        // x 的探测 → y 收到并回确认
        let sx = out_of(&mut x, now);
        let (ry, _) = deliver(&mut y, y_probe_from, sx);
        // y 的确认到了 x，但来源不是 x 探的那个地址（对端换了临时地址）
        deliver(&mut x, ack_from, ry);
        // y 的探测也到了 x（来源是另一个同 /64 的地址）
        let sy = out_of(&mut y, now);
        deliver(&mut x, y_probe_from, sy);

        assert_eq!(x.hit(), Some(ack_from), "同一个 /64 前缀就算同一条路");
    }

    #[test]
    fn 不同_64_前缀不算命中() {
        let now = Instant::now();
        let until = now + V6_PHASE;
        let x_target: SocketAddr = "[2001:db8:1::9]:5000".parse().unwrap();
        let mut x = V6Probe::new(keys(), probe::Sender::Dialer, 7, vec![x_target], now, until);
        let mut y = V6Probe::new(
            keys(),
            probe::Sender::Listener,
            7,
            vec!["[2001:db8:2::2]:5000".parse().unwrap()],
            now,
            until,
        );

        let sx = out_of(&mut x, now);
        let (ry, _) = deliver(&mut y, "[2001:db8:2::1]:5000".parse().unwrap(), sx);
        // 确认到了 x，但来自另一个 /64；对端的探测在 2001:db8:2::/64
        deliver(&mut x, "[2001:db8:3::3]:5000".parse().unwrap(), ry);
        let sy = out_of(&mut y, now);
        deliver(&mut x, "[2001:db8:2::1]:5000".parse().unwrap(), sy);

        assert_eq!(x.hit(), None, "不同 /64 前缀不是同一条路");
    }

    #[test]
    fn 候选里只取_ipv6_且最多四个() {
        let c: Vec<SocketAddr> = [
            "1.2.3.4:5",
            "[2001:db8::1]:0",
            "[2001:db8::1]:9",
            "[2001:db8::2]:9",
            "[2001:db8::3]:9",
            "[2001:db8::4]:9",
            "[2001:db8::5]:9",
        ]
        .iter()
        .map(|s| s.parse().unwrap())
        .collect();
        assert_eq!(targets(&c).len(), MAX_V6_TARGETS);
        assert!(!targets(&c).contains(&"[2001:db8::1]:0".parse().unwrap()));
    }
}
