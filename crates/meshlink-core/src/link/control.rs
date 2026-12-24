//! 升级控制流：连上之后，两端用它商量怎么打洞、确认路径切换成功。
//!
//! 它是 QUIC 连接上的一条双向流：可靠、有序、带 TLS 加密，并且只有通过房间密钥
//! 认证之后才会打开。所以这里的消息不需要再签名——能写进这条流的，就是对端本人。
//! 真正裸奔在公网上的是探测包（见 [`super::probe`]），那才需要 HMAC。
//!
//! 消息一览：
//!
//! ```text
//! Hello     我这边 NAT 的采样和预算（两端各发一次）
//! Prepare   拨号端定方案：谁当锚点、谁当池、预算多少、这轮编号是什么
//! Ready     接听端：资源准备好了
//! Start     拨号端：开始探测       Started 接听端：已开始
//! Cancel    结束这次打洞
//! Punched   我这边发现了一条直连路径
//! Verify / Verified / Confirmed   路径切换后的验证
//! Rollback   路径切换失败，已退回原路径
//! ```

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use rand::Rng;
use tokio::sync::mpsc;

use crate::stun::{self, MappingBehavior};

/// 单条消息的最大长度（要装得下一大块验证数据）。
const MAX_FRAME: usize = 64 * 1024;
/// 方案里给协商往返和收尾留的时间（毫秒）。
const PLAN_MARGIN_MS: u32 = 3_000;

/// 路径验证时发多大的数据块：十来个满载的 QUIC 包。
///
/// 握手包只有 1200 字节，小包能过不代表大包能过——路径 MTU 偏小的网络里两者表现不同。
/// 所以验证要用一块真正占满多个包的数据。
pub const VERIFY_FILL: usize = 12 * 1024;

const T_HELLO: u8 = 1;
const T_PREPARE: u8 = 2;
const T_READY: u8 = 3;
const T_START: u8 = 4;
const T_STARTED: u8 = 5;
const T_CANCEL: u8 = 6;
const T_SWITCHING: u8 = 7;
const T_VERIFY: u8 = 8;
const T_VERIFIED: u8 = 9;
const T_CONFIRMED: u8 = 10;
const T_ROLLBACK: u8 = 11;

/// Hello 里最多带几条采样。
const MAX_SAMPLES: usize = 8;

// ── 数据结构 ──────────────────────────────────────────────────────────────────

/// 一次 NAT 映射采样（报给对端时用的形态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// 问的是哪个目的地。
    pub server: SocketAddr,
    /// 它回答的映射地址。
    pub mapped: SocketAddr,
    /// 这条采样是多久之前取的。
    pub age_ms: u32,
}

/// 池式打洞的资源预算。两端各报一份，取合并后的那份执行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// 池一侧开多少条通道。
    pub pool_size: u16,
    /// 锚点一侧采多少个目标端口。
    pub target_port_count: u16,
    /// 每秒最多发多少个探测包。
    pub probe_pps: u16,
    /// 一次调度最多连发几个包。
    pub burst_packets: u8,
    /// 池一侧把所有通道轮几遍。
    pub pool_probe_rounds: u8,
    /// 一轮探测最长持续多久（毫秒）。
    pub round_duration_ms: u32,
    /// 探测停止后，留给回应和收尾的时间（毫秒）。
    pub finish_reserve_ms: u32,
    /// 一轮最多发多少个探测包。
    pub probe_packet_budget: u16,
    /// 第一轮没打穿时，最多再试几轮。
    pub retry_rounds: u8,
}

impl Budget {
    /// 默认预算（和 MiniRTC 的取值一致）。
    ///
    /// 128 条通道 × 1024 个端口：在 6 万多个可用端口里，单轮命中率约 87%，
    /// 加上一轮重试约 98%。
    pub const DEFAULT: Budget = Budget {
        pool_size: 128,
        target_port_count: 1024,
        probe_pps: 128,
        burst_packets: 8,
        pool_probe_rounds: 3,
        round_duration_ms: 10_000,
        finish_reserve_ms: 3_000,
        probe_packet_budget: 1_024,
        retry_rounds: 1,
    };

    /// 两端预算合并：逐项取小，只给收尾时间取大（给谁都留够）。
    pub fn merge(self, other: Budget) -> Budget {
        Budget {
            pool_size: self.pool_size.min(other.pool_size),
            target_port_count: self.target_port_count.min(other.target_port_count),
            probe_pps: self.probe_pps.min(other.probe_pps),
            burst_packets: self.burst_packets.min(other.burst_packets),
            pool_probe_rounds: self.pool_probe_rounds.min(other.pool_probe_rounds),
            round_duration_ms: self.round_duration_ms.min(other.round_duration_ms),
            finish_reserve_ms: self.finish_reserve_ms.max(other.finish_reserve_ms),
            probe_packet_budget: self.probe_packet_budget.min(other.probe_packet_budget),
            retry_rounds: self.retry_rounds.min(other.retry_rounds),
        }
    }

    /// 预算是不是在合法范围内。
    ///
    /// 对端报的预算要过这一关：它报一个 `pool_size = 65535`，
    /// 真去开这么多通道只会把本机的 socket 与带宽坑掉（最后被交换板上限拦住，
    /// 日志是一串失败）。越界就当这一轮不打。
    pub fn is_valid(self) -> bool {
        let b = self;
        (1..=128).contains(&b.pool_size)
            && (1..=1024).contains(&b.target_port_count)
            && (1..=200).contains(&b.probe_pps)
            && (1..=8).contains(&b.burst_packets)
            && (1..=3).contains(&b.pool_probe_rounds)
            && (1..=15_000).contains(&b.round_duration_ms)
            && (3_000..=15_000).contains(&b.finish_reserve_ms)
            && (1..=1024).contains(&b.probe_packet_budget)
            && b.retry_rounds <= 3
    }

    /// 越界的项夹回合法范围（本机自己配的预算用这个，不报错）。
    pub fn clamped(self) -> Budget {
        Budget {
            pool_size: self.pool_size.clamp(1, 128),
            target_port_count: self.target_port_count.clamp(1, 1024),
            probe_pps: self.probe_pps.clamp(1, 200),
            burst_packets: self.burst_packets.clamp(1, 8),
            pool_probe_rounds: self.pool_probe_rounds.clamp(1, 3),
            round_duration_ms: self.round_duration_ms.clamp(1, 15_000),
            finish_reserve_ms: self.finish_reserve_ms.clamp(3_000, 15_000),
            probe_packet_budget: self.probe_packet_budget.clamp(1, 1024),
            retry_rounds: self.retry_rounds.min(3),
        }
    }
}

/// 一端的 Hello：NAT 采样 + 预算 + 剩余时间。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub samples: Vec<Sample>,
    /// 会合服务器眼里的本端公网地址。
    ///
    /// STUN 不可用时（比如出网被限制），它就是普通打洞唯一的探测目标。
    pub public: Option<SocketAddr>,
    pub budget: Budget,
    /// 本端的升级窗口还剩多久（毫秒）。
    pub remaining_ms: u32,
}

/// 打洞方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 普通打洞：两端都是锥形 NAT，互相探测对方公网地址的那一个端口。
    ///
    /// 这也是最常见的情况：家用路由器、绝大多数企业网关都是锥形。
    Basic,
    /// 池式打洞：一端是���称 NAT（依赖映射），只能靠「多开端口 + 大范围碰运气」打通。
    ///
    /// 详见 [`super::punch`]。
    Pool,
}

/// 一轮打洞的方案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// 本轮探测的编号：探测包必须带上它，上一轮迟到的包才不会被误认。
    pub round: [u8; 16],
    /// 打洞方式。
    pub mode: Mode,
    /// 锚点是不是拨号端（只在池式打洞里有意义）。
    pub anchor_is_dialer: bool,
    /// 锚点的外部地址。池一侧的所有探测都发往这里。
    pub anchor_endpoint: SocketAddr,
    /// 池一侧的公网 IP。锚点往它的各个端口喷探测。
    pub pool_ip: IpAddr,
    pub budget: Budget,
    /// 本轮探测持续多久（毫秒）。
    pub duration_ms: u32,
}

impl Plan {
    /// 两端算出来的方案是否一致（不比较 `round`，它只由拨号端填写）。
    pub fn same_as(&self, other: &Plan) -> bool {
        self.mode == other.mode
            && self.anchor_is_dialer == other.anchor_is_dialer
            && self.anchor_endpoint == other.anchor_endpoint
            && self.pool_ip == other.pool_ip
            && self.budget == other.budget
            && self.duration_ms == other.duration_ms
    }
}

/// 控制流上的一条消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Hello(Hello),
    Prepare(Plan),
    Ready,
    Start,
    Started,
    Cancel(String),
    /// 「我这边已经找到一条直连路径，等你也切过来」。
    Switching,
    /// 切换之后发一大块数据，要求原样回执——确认这条新路径真的能传数据。
    Verify {
        nonce: u32,
        fill: Vec<u8>,
    },
    /// 回执。
    Verified {
        nonce: u32,
    },
    /// 路径确认可用。
    Confirmed {
        nonce: u32,
    },
    /// 直连没验证通过，已退回原来的路径。
    Rollback,
}

// ── 方案制定 ──────────────────────────────────────────────────────────────────

/// 由 Hello 里的采样得到完整的 NAT 分析结论（映射行为 + 端口模式）。
fn analysis(hello: &Hello, now: Instant) -> super::nat::Analysis {
    let samples: Vec<stun::MappingSample> = hello
        .samples
        .iter()
        .map(|s| stun::MappingSample {
            server: s.server,
            mapped: s.mapped,
            at: now - Duration::from_millis(s.age_ms as u64),
        })
        .collect();
    super::nat::analyze(&samples, now)
}

/// 由 Hello 里的采样判断一端的 NAT 映射行为。
pub fn behavior(hello: &Hello, now: Instant) -> MappingBehavior {
    analysis(hello, now).mapping
}

/// 最晚开始时刻：再晚方案也定不成（探测时长 + 收尾时间 + 余量都要留够）。
///
/// 协商等对端时只等到这一刻：等更久没有意义（对端起得再晚也来不及打完一轮）。
pub fn latest_start(deadline: Instant, budget: Budget) -> Instant {
    let reserve = Duration::from_millis(budget.finish_reserve_ms as u64)
        + Duration::from_millis(PLAN_MARGIN_MS as u64);
    deadline.checked_sub(reserve).unwrap_or(deadline)
}

/// 制定打洞方案。
///
/// 依据两端的 NAT 映射行为，只有两种组合能打：
///
/// * 两端都是**稳定映射**（锥形）：普通打洞，双方互相探测对方的公网地址即可；
/// * 一端稳定、一端**依赖映射**（对称）：池式打洞，见 [`Mode::Pool`]。
///
/// 其它两种没救：
///
/// * 两端都依赖映射：双方的端口都在变，谁也找不到谁——只能走中继；
/// * 有一端还没测出来：等测完再说。
///
/// 两端用同样两个 Hello 各算一遍，结果必须一致，所以 `offer` 永远是拨号端的 Hello。
pub fn make_plan(offer: &Hello, answer: &Hello, now: Instant) -> Option<Plan> {
    let (dialer_analysis, listener_analysis) = (analysis(offer, now), analysis(answer, now));
    let (d, l) = (dialer_analysis.mapping, listener_analysis.mapping);
    let (mode, anchor_is_dialer) = match (d, l) {
        (MappingBehavior::Stable, MappingBehavior::Stable) => (Mode::Basic, true),
        (MappingBehavior::Stable, MappingBehavior::Dependent) => (Mode::Pool, true),
        (MappingBehavior::Dependent, MappingBehavior::Stable) => (Mode::Pool, false),
        // 两端都是对称 NAT：双方的端口都在变。
        // 严格说这条路很难走通——池发给锚点的包，锚点回包时的源端口又变了，
        // 池的 NAT 多半会把回包丢掉（端口相关过滤）。
        // 但如果过滤只是「地址相关」的话，池式打洞照样能成。
        // 反正已经在中继上了，试一把没成本。
        (MappingBehavior::Dependent, MappingBehavior::Dependent) => (Mode::Pool, true),
        // 有一端没测出来（STUN 被墙、采样还没好）：先按普通打洞试。
        // 普通打洞只需要「对端的公网地址」，这个从会合服务器就能拿到。
        _ => (Mode::Basic, true),
    };
    // 采样在装进 Hello 时已按**分配先后**去重排好（见 [`nat::Observed::seq`]），
    // 第一条是**最早分配**的那个目的地的当前映射；
    // 没有采样就退回会合服务器看到的公网地址
    let anchor = if anchor_is_dialer { offer } else { answer };
    let pool = if anchor_is_dialer { answer } else { offer };
    let anchor_endpoint = anchor.samples.first().map(|s| s.mapped).or(anchor.public)?;
    let pool_ip = pool
        .samples
        .first()
        .map(|s| s.mapped.ip())
        .or_else(|| pool.public.map(|p| p.ip()))?;

    // 方案记一条（两端各记一次）：现场排查「为什么只能中继」全靠它 ——
    // 是某一端没测出 NAT 行为（退化成了普通打洞），还是池式打洞本身没打通。
    //
    // 两端的 NAT 描述带上**端口模式**（线性 / 乱跳）：端口模式决定了预测靠不靠谱。
    let summary = describe_plan_with(
        mode,
        anchor_is_dialer,
        &super::nat::describe(&dialer_analysis),
        &super::nat::describe(&listener_analysis),
    );

    let budget = offer.budget.merge(answer.budget);
    // 合并后的预算也要合法：对端可能是旧版本（不校验预算），报一个越界的值过来。
    // 不合法就不打这一轮（真去开 65535 条通道只会把本机坑掉）。
    if !budget.is_valid() {
        tracing::info!("两端的打洞预算合并后不在合法范围内：{budget:?}，这一轮不打");
        return None;
    }
    let remaining = offer.remaining_ms.min(answer.remaining_ms);
    // 剩余时间不够跑完「一轮探测 + 收尾 + 余量」的，不启动（刚好相等也不行：那是 0 秒的探测）
    let Some(usable) = remaining
        .checked_sub(budget.finish_reserve_ms + PLAN_MARGIN_MS)
        .filter(|ms| *ms > 0)
    else {
        tracing::info!("{summary}；但剩余时间不够（{remaining} ms），这一轮不打");
        return None;
    };
    tracing::info!("{summary}");
    Some(Plan {
        round: [0; 16],
        mode,
        anchor_is_dialer,
        anchor_endpoint,
        pool_ip,
        budget,
        duration_ms: budget.round_duration_ms.min(usable),
    })
}

/// 方案的一句话描述：方式、两端的 NAT 行为、（池式）谁是锚点。
pub fn describe_plan(plan: &Plan, dialer: MappingBehavior, listener: MappingBehavior) -> String {
    describe_plan_with(
        plan.mode,
        plan.anchor_is_dialer,
        dialer.label(),
        listener.label(),
    )
}

/// 方案的一句话描述（两端的 NAT 用给定的描述文字）。
fn describe_plan_with(mode: Mode, anchor_is_dialer: bool, dialer: &str, listener: &str) -> String {
    let mut text = format!(
        "打洞方案：{}（拨号端 NAT：{dialer}，接听端 NAT：{listener}",
        match mode {
            Mode::Basic => "普通打洞",
            Mode::Pool => "池式打洞",
        },
    );
    // 普通打洞没有锚点的概念，就不提了
    if mode == Mode::Pool {
        text.push_str(if anchor_is_dialer {
            "；锚点是拨号端"
        } else {
            "；锚点是接听端"
        });
    }
    text.push('）');
    text
}

/// 把采样整理成 Hello 里的形态：每个目的地只留最新的一条，**保持分配先后的顺序**。
///
/// 顺序不能倒：对端会把这个顺序当成「NAT 先后分配的顺序」来推端口步长，
/// 倒过来推出来的方向是反的（会落到已经用过的端口上）。
pub fn pack_samples(samples: &[stun::MappingSample], now: Instant) -> Vec<Sample> {
    let mut latest: Vec<stun::MappingSample> = Vec::new();
    for sample in samples.iter().copied() {
        if now.saturating_duration_since(sample.at) > stun::MAX_AGE {
            continue;
        }
        match latest.iter_mut().find(|s| s.server == sample.server) {
            Some(known) => {
                if sample.at > known.at {
                    *known = sample;
                }
            }
            None => latest.push(sample),
        }
    }
    latest
        .iter()
        .take(MAX_SAMPLES)
        .map(|s| Sample {
            server: s.server,
            mapped: s.mapped,
            age_ms: stun::age_ms(s.at, now),
        })
        .collect()
}

// ── 编解码 ────────────────────────────────────────────────────────────────────

/// 编码成一帧：`长度(4, 小端) | 类型(1) | 负载`。长度含类型字节。
pub fn encode(msg: &Msg) -> Vec<u8> {
    let mut body = Vec::with_capacity(96);
    let kind = match msg {
        Msg::Hello(hello) => {
            body.u16(hello.samples.len() as u16);
            for s in &hello.samples {
                body.addr(s.server);
                body.addr(s.mapped);
                body.u32(s.age_ms);
            }
            body.flag(hello.public.is_some());
            if let Some(public) = hello.public {
                body.addr(public);
            }
            body.budget(&hello.budget);
            body.u32(hello.remaining_ms);
            T_HELLO
        }
        Msg::Prepare(plan) => {
            body.raw(&plan.round);
            body.flag(plan.mode == Mode::Pool);
            body.flag(plan.anchor_is_dialer);
            body.addr(plan.anchor_endpoint);
            body.ip(plan.pool_ip);
            body.budget(&plan.budget);
            body.u32(plan.duration_ms);
            T_PREPARE
        }
        Msg::Ready => T_READY,
        Msg::Start => T_START,
        Msg::Started => T_STARTED,
        Msg::Cancel(reason) => {
            body.str(reason);
            T_CANCEL
        }
        Msg::Switching => T_SWITCHING,
        Msg::Verify { nonce, fill } => {
            body.u32(*nonce);
            body.blob(fill);
            T_VERIFY
        }
        Msg::Verified { nonce } => {
            body.u32(*nonce);
            T_VERIFIED
        }
        Msg::Confirmed { nonce } => {
            body.u32(*nonce);
            T_CONFIRMED
        }
        Msg::Rollback => T_ROLLBACK,
    };
    let mut frame = Vec::with_capacity(4 + 1 + body.len());
    frame.extend_from_slice(&((body.len() + 1) as u32).to_le_bytes());
    frame.push(kind);
    frame.extend_from_slice(&body);
    frame
}

/// 解码一帧。认不出来、或者有多余字节，都返回 `None`。
pub fn decode(frame: &[u8]) -> Option<Msg> {
    let mut buf = Dec {
        data: frame,
        pos: 0,
    };
    let msg = match buf.u8()? {
        T_HELLO => {
            let count = buf.u16()? as usize;
            if count > MAX_SAMPLES {
                return None;
            }
            let mut samples = Vec::with_capacity(count);
            for _ in 0..count {
                samples.push(Sample {
                    server: buf.addr()?,
                    mapped: buf.addr()?,
                    age_ms: buf.u32()?,
                });
            }
            let public = if buf.flag()? { Some(buf.addr()?) } else { None };
            Msg::Hello(Hello {
                samples,
                public,
                budget: buf.budget()?,
                remaining_ms: buf.u32()?,
            })
        }
        T_PREPARE => Msg::Prepare(Plan {
            round: buf.fixed()?,
            mode: if buf.flag()? { Mode::Pool } else { Mode::Basic },
            anchor_is_dialer: buf.flag()?,
            anchor_endpoint: buf.addr()?,
            pool_ip: buf.ip()?,
            budget: buf.budget()?,
            duration_ms: buf.u32()?,
        }),
        T_READY => Msg::Ready,
        T_START => Msg::Start,
        T_STARTED => Msg::Started,
        T_CANCEL => Msg::Cancel(buf.str()?.to_string()),
        T_SWITCHING => Msg::Switching,
        T_VERIFY => Msg::Verify {
            nonce: buf.u32()?,
            fill: buf.blob()?.to_vec(),
        },
        T_VERIFIED => Msg::Verified { nonce: buf.u32()? },
        T_CONFIRMED => Msg::Confirmed { nonce: buf.u32()? },
        T_ROLLBACK => Msg::Rollback,
        _ => return None,
    };
    if !buf.done() {
        return None;
    }
    Some(msg)
}

/// 往 `Vec<u8>` 里按固定格式追加字段。
trait Put {
    fn u8(&mut self, v: u8);
    fn u16(&mut self, v: u16);
    fn u32(&mut self, v: u32);
    fn flag(&mut self, v: bool);
    fn ip(&mut self, v: IpAddr);
    fn addr(&mut self, v: SocketAddr);
    fn raw(&mut self, v: &[u8]);
    fn blob(&mut self, v: &[u8]);
    fn str(&mut self, v: &str);
    fn budget(&mut self, v: &Budget);
}

impl Put for Vec<u8> {
    fn u8(&mut self, v: u8) {
        self.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.extend_from_slice(&v.to_le_bytes());
    }
    fn flag(&mut self, v: bool) {
        self.push(v as u8);
    }
    fn ip(&mut self, v: IpAddr) {
        match v {
            IpAddr::V4(v) => {
                self.push(4);
                self.extend_from_slice(&v.octets());
            }
            IpAddr::V6(v) => {
                self.push(6);
                self.extend_from_slice(&v.octets());
            }
        }
    }
    fn addr(&mut self, v: SocketAddr) {
        self.ip(v.ip());
        self.u16(v.port());
    }
    fn raw(&mut self, v: &[u8]) {
        self.extend_from_slice(v);
    }
    fn blob(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.extend_from_slice(v);
    }
    fn str(&mut self, v: &str) {
        self.u16(v.len() as u16);
        self.extend_from_slice(v.as_bytes());
    }
    fn budget(&mut self, v: &Budget) {
        self.u16(v.pool_size);
        self.u16(v.target_port_count);
        self.u16(v.probe_pps);
        self.u8(v.burst_packets);
        self.u8(v.pool_probe_rounds);
        self.u32(v.round_duration_ms);
        self.u32(v.finish_reserve_ms);
        self.u16(v.probe_packet_budget);
        self.u8(v.retry_rounds);
    }
}

/// 按固定格式从字节里读字段；越界或格式不对都返回 `None`。
struct Dec<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Dec<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let out = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(out)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn flag(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    fn fixed<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn ip(&mut self) -> Option<IpAddr> {
        match self.u8()? {
            4 => Some(IpAddr::V4(Ipv4Addr::from(self.fixed::<4>()?))),
            6 => Some(IpAddr::V6(Ipv6Addr::from(self.fixed::<16>()?))),
            _ => None,
        }
    }
    fn addr(&mut self) -> Option<SocketAddr> {
        Some(SocketAddr::new(self.ip()?, self.u16()?))
    }
    fn blob(&mut self) -> Option<&'a [u8]> {
        let len = self.u32()? as usize;
        if len > MAX_FRAME {
            return None;
        }
        self.take(len)
    }
    fn str(&mut self) -> Option<&'a str> {
        let len = self.u16()? as usize;
        std::str::from_utf8(self.take(len)?).ok()
    }
    fn budget(&mut self) -> Option<Budget> {
        Some(Budget {
            pool_size: self.u16()?,
            target_port_count: self.u16()?,
            probe_pps: self.u16()?,
            burst_packets: self.u8()?,
            pool_probe_rounds: self.u8()?,
            round_duration_ms: self.u32()?,
            finish_reserve_ms: self.u32()?,
            probe_packet_budget: self.u16()?,
            retry_rounds: self.u8()?,
        })
    }
    fn done(&self) -> bool {
        self.pos == self.data.len()
    }
}

// ── 控制流本体 ────────────────────────────────────────────────────────────────

/// 控制流的发送端，可以克隆给多个任务用。
#[derive(Debug, Clone)]
pub struct ControlTx {
    tx: mpsc::UnboundedSender<Msg>,
}

impl ControlTx {
    /// 发一条消息。连接断了返回 `false`。
    pub fn send(&self, msg: Msg) -> bool {
        self.tx.send(msg).is_ok()
    }
}

/// 一条已经打开的升级控制流。
pub struct Control {
    /// 往对端发。
    pub tx: ControlTx,
    /// 收对端的消息。
    pub rx: mpsc::UnboundedReceiver<Msg>,
}

/// 接管一条双向流作为升级控制流：一个任务只管写，一个任务只管读。
///
/// 两端都调它——谁开的流不影响，流的两个方向本来就是独立的。
pub fn open(send: quinn::SendStream, recv: quinn::RecvStream) -> Control {
    let (tx, mut cmd) = mpsc::unbounded_channel::<Msg>();
    let (event_tx, event_rx) = mpsc::unbounded_channel::<Msg>();

    tokio::spawn(async move {
        let mut send = send;
        while let Some(msg) = cmd.recv().await {
            if send.write_all(&encode(&msg)).await.is_err() {
                break;
            }
        }
        let _ = send.finish();
    });

    tokio::spawn(async move {
        let mut recv = recv;
        loop {
            // 帧头：长度 4 字节（含后面的类型字节）
            let mut head = [0u8; 4];
            if recv.read_exact(&mut head).await.is_err() {
                break;
            }
            let len = u32::from_le_bytes(head) as usize;
            if len == 0 || len > MAX_FRAME {
                tracing::warn!("升级控制流收到了长度异常的帧（{len} 字节），断开");
                break;
            }
            let mut frame = vec![0u8; len];
            if recv.read_exact(&mut frame).await.is_err() {
                break;
            }
            match decode(&frame) {
                Some(msg) => {
                    if event_tx.send(msg).is_err() {
                        break;
                    }
                }
                None => {
                    tracing::warn!("升级控制流收到了认不出的消息，断开");
                    break;
                }
            }
        }
    });

    Control {
        tx: ControlTx { tx },
        rx: event_rx,
    }
}

/// 造一对用内存通道连起来的控制流。
///
/// 网络层那一套要真的开 QUIC 流，测试里用不上；这里直接用通道对接，
/// 专门验证「消息怎么走」这一层逻辑。
#[cfg(test)]
pub fn test_pair() -> (Control, Control) {
    let (tx_a, rx_b) = mpsc::unbounded_channel();
    let (tx_b, rx_a) = mpsc::unbounded_channel();
    (
        Control {
            tx: ControlTx { tx: tx_a },
            rx: rx_a,
        },
        Control {
            tx: ControlTx { tx: tx_b },
            rx: rx_b,
        },
    )
}

/// 生成一个随机的轮次编号（不能全 0：全 0 表示「还没有轮次」）。
pub fn random_round() -> [u8; 16] {
    loop {
        let round: [u8; 16] = rand::thread_rng().gen();
        if round != [0; 16] {
            return round;
        }
    }
}

/// 生成一个随机的验证编号。
pub fn random_nonce() -> u32 {
    rand::thread_rng().gen()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个 Hello：`ports` 是各目的地看到的映射端口，`i` 用来区分目的地。
    fn hello(ports: &[u16], remaining_ms: u32) -> Hello {
        Hello {
            samples: ports
                .iter()
                .enumerate()
                .map(|(i, port)| Sample {
                    server: format!("1.1.1.{}:3478", i + 1).parse().unwrap(),
                    mapped: format!("9.9.9.9:{port}").parse().unwrap(),
                    age_ms: 500,
                })
                .collect(),
            public: Some("203.0.113.9:1000".parse().unwrap()),
            budget: Budget::DEFAULT,
            remaining_ms,
        }
    }

    /// 稳定映射：各目的地看到的端口相同。
    fn stable(remaining_ms: u32) -> Hello {
        hello(&[5000, 5000], remaining_ms)
    }

    /// 依赖映射：各目的地看到的端口不同。
    fn dependent(remaining_ms: u32) -> Hello {
        hello(&[5000, 5001], remaining_ms)
    }

    #[test]
    fn 预算合并取小_收尾时间取大() {
        let a = Budget::DEFAULT;
        let mut b = a;
        b.pool_size = 64;
        b.finish_reserve_ms = 4_000;
        let merged = a.merge(b);
        assert_eq!(merged.pool_size, 64);
        assert_eq!(merged.finish_reserve_ms, 4_000);
        assert_eq!(merged.target_port_count, a.target_port_count);
    }

    #[test]
    fn 合并后的预算非法就不打() {
        // 对端是旧版本（不校验预算），报了一个越界的值过来 → 合并后仍不合法 → 不打。
        let offer = Hello {
            samples: vec![],
            public: Some("203.0.113.5:40000".parse().unwrap()),
            budget: Budget {
                probe_pps: 0,
                ..Budget::DEFAULT
            },
            remaining_ms: 30_000,
        };
        assert!(
            make_plan(&offer, &stable(30_000), Instant::now()).is_none(),
            "合并后的预算非法就不该出方案"
        );
    }

    #[test]
    fn 预算有上下限() {
        assert!(Budget::DEFAULT.is_valid());
        for bad in [
            Budget {
                pool_size: 0,
                ..Budget::DEFAULT
            },
            Budget {
                pool_size: 129,
                ..Budget::DEFAULT
            },
            Budget {
                target_port_count: 1_025,
                ..Budget::DEFAULT
            },
            Budget {
                probe_pps: 201,
                ..Budget::DEFAULT
            },
            Budget {
                finish_reserve_ms: 2_999,
                ..Budget::DEFAULT
            },
            Budget {
                retry_rounds: 4,
                ..Budget::DEFAULT
            },
        ] {
            assert!(!bad.is_valid(), "{bad:?}");
        }
    }

    #[test]
    fn 越界的预算夹回范围() {
        let clamped = Budget {
            pool_size: 65_535,
            probe_pps: 0,
            retry_rounds: 9,
            ..Budget::DEFAULT
        }
        .clamped();
        assert_eq!(
            (clamped.pool_size, clamped.probe_pps, clamped.retry_rounds),
            (128, 1, 3)
        );
        assert_eq!(clamped.round_duration_ms, Budget::DEFAULT.round_duration_ms);
    }

    #[test]
    fn 两端都稳时用普通打洞() {
        let plan =
            make_plan(&stable(30_000), &stable(30_000), Instant::now()).expect("两端都稳应该能打");
        assert_eq!(plan.mode, Mode::Basic);
    }

    #[test]
    fn 拨号端稳定时拨号端当锚点() {
        let plan = make_plan(&stable(30_000), &dependent(30_000), Instant::now())
            .expect("一稳一倚应该能打");
        assert_eq!(plan.mode, Mode::Pool);
        assert!(plan.anchor_is_dialer);
        assert_eq!(plan.anchor_endpoint, "9.9.9.9:5000".parse().unwrap());
        assert_eq!(plan.pool_ip, "9.9.9.9".parse::<IpAddr>().unwrap());
        assert_eq!(plan.budget, Budget::DEFAULT);
    }

    #[test]
    fn 接听端稳定时接听端当锚点() {
        let plan = make_plan(&dependent(30_000), &stable(30_000), Instant::now())
            .expect("一倚一稳应该能打");
        assert_eq!(plan.mode, Mode::Pool);
        assert!(!plan.anchor_is_dialer);
        assert_eq!(plan.anchor_endpoint, "9.9.9.9:5000".parse().unwrap());
        assert_eq!(plan.pool_ip, "9.9.9.9".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn 两端都倚_也试池式打洞() {
        let now = Instant::now();
        let plan =
            make_plan(&dependent(30_000), &dependent(30_000), now).expect("两端都对称时也值得一试");
        assert_eq!(plan.mode, Mode::Pool);
        assert!(plan.anchor_is_dialer);
    }

    /// 方案的描述要能直接看出「为什么退化成了普通打洞」。
    ///
    /// 现场排查「只能中继」全靠这一句：是某一端没测出 NAT 行为，还是池式打洞本身没打通。
    #[test]
    fn 方案描述能看出两端_nat_和角色() {
        let now = Instant::now();
        let pool = make_plan(&stable(30_000), &dependent(30_000), now).unwrap();
        assert_eq!(
            describe_plan(&pool, MappingBehavior::Stable, MappingBehavior::Dependent),
            "打洞方案：池式打洞（拨号端 NAT：稳定映射（锥形），接听端 NAT：依赖映射（对称）；锚点是拨号端）"
        );

        let pool_other = make_plan(&dependent(30_000), &stable(30_000), now).unwrap();
        assert!(describe_plan(
            &pool_other,
            MappingBehavior::Dependent,
            MappingBehavior::Stable
        )
        .ends_with("锚点是接听端）"));

        let basic = make_plan(&stable(30_000), &hello(&[5000], 30_000), now).unwrap();
        assert_eq!(
            describe_plan(&basic, MappingBehavior::Stable, MappingBehavior::Unknown),
            "打洞方案：普通打洞（拨号端 NAT：稳定映射（锥形），接听端 NAT：未知）"
        );
    }

    #[test]
    fn 没测出来时退回普通打洞() {
        let now = Instant::now();
        let unknown = Hello {
            samples: vec![],
            public: Some("203.0.113.5:40000".parse().unwrap()),
            budget: Budget::DEFAULT,
            remaining_ms: 30_000,
        };
        let plan = make_plan(&unknown, &dependent(30_000), now).expect("没测出来也能打");
        assert_eq!(plan.mode, Mode::Basic);
        assert_eq!(plan.anchor_endpoint, "203.0.113.5:40000".parse().unwrap());
    }

    #[test]
    fn 两端都没测出来且没有公网地址_就打不了() {
        let now = Instant::now();
        let unknown = Hello {
            samples: vec![],
            public: None,
            budget: Budget::DEFAULT,
            remaining_ms: 30_000,
        };
        assert!(make_plan(&unknown, &unknown, now).is_none());
    }

    #[test]
    fn 采样过期等于没测出来_退回普通打洞() {
        let mut old = stable(30_000);
        for s in &mut old.samples {
            s.age_ms = 20_000;
        }
        // 采样过期 → 行为未知 → 退回普通打洞（用会合服务器给的公网地址）
        let plan = make_plan(&old, &dependent(30_000), Instant::now()).expect("应该退回普通打洞");
        assert_eq!(plan.mode, Mode::Basic);
    }

    #[test]
    fn 时间不够就不启动() {
        let now = Instant::now();
        // 剩 6 秒：刚好够不上「收尾 3 秒 + 余量 3 秒」
        assert!(make_plan(&stable(6_000), &dependent(30_000), now).is_none());
        assert!(
            make_plan(&stable(30_000), &dependent(6_000), now).is_none(),
            "以两端中剩得少的为准"
        );
        assert!(make_plan(&stable(6_001), &dependent(30_000), now).is_some());
    }

    #[test]
    fn 探测时长不超过剩余时间() {
        let now = Instant::now();
        let long = make_plan(&stable(30_000), &dependent(30_000), now).unwrap();
        assert_eq!(long.duration_ms, 10_000, "受 round_duration 上限约束");
        // 剩 12 秒 → 12 - 3（收尾）- 3（余量）= 6 秒
        let short = make_plan(&stable(12_000), &dependent(30_000), now).unwrap();
        assert_eq!(short.duration_ms, 6_000);
    }

    #[test]
    fn 两端各算一遍结果一致() {
        let (offer, answer) = (stable(20_000), dependent(13_000));
        let now = Instant::now();
        let mine = make_plan(&offer, &answer, now).unwrap();
        let theirs = make_plan(&offer, &answer, now).unwrap();
        assert!(mine.same_as(&theirs));
        let mut tampered = mine.clone();
        tampered.duration_ms += 1;
        assert!(!mine.same_as(&tampered));
        let mut tampered = mine.clone();
        tampered.mode = Mode::Basic;
        assert!(!mine.same_as(&tampered), "打洞方式不一样也算对不上");
    }

    fn sample_msgs() -> Vec<Msg> {
        let mut plan = make_plan(&stable(30_000), &dependent(30_000), Instant::now()).unwrap();
        plan.round = [9; 16];
        vec![
            Msg::Hello(stable(12_345)),
            Msg::Hello(Hello {
                samples: vec![],
                public: None,
                budget: Budget::DEFAULT,
                remaining_ms: 0,
            }),
            Msg::Prepare(plan),
            Msg::Ready,
            Msg::Start,
            Msg::Started,
            Msg::Cancel("direct".into()),
            Msg::Switching,
            Msg::Verify {
                nonce: 0xcafe,
                fill: vec![0x5a; VERIFY_FILL],
            },
            Msg::Verified { nonce: 1 },
            Msg::Confirmed { nonce: u32::MAX },
            Msg::Rollback,
        ]
    }

    #[test]
    fn 消息编解码往返() {
        for msg in sample_msgs() {
            let frame = encode(&msg);
            // 帧的前 4 字节是长度，decode 只认后面的「类型 + 负载」
            let back = decode(&frame[4..]).unwrap_or_else(|| panic!("{msg:?} 编码后解不回来"));
            assert_eq!(back, msg);
        }
    }

    #[test]
    fn 认不出的帧一律拒绝() {
        let mut frame = encode(&Msg::Ready);
        // 末尾多一个字节
        let mut extra = frame.clone();
        extra.push(0);
        assert_eq!(decode(&extra[4..]), None);
        // 类型不存在
        frame[4] = 0x7f;
        assert_eq!(decode(&frame[4..]), None);
        // 空帧
        assert_eq!(decode(&[]), None);
        // 布尔字段出现 0/1 以外的值
        let mut plan = encode(&Msg::Prepare(
            make_plan(&stable(30_000), &dependent(30_000), Instant::now()).unwrap(),
        ));
        let mode_flag = 4 + 1 + 16;
        plan[mode_flag] = 2;
        assert_eq!(decode(&plan[4..]), None);
    }

    #[test]
    fn ipv6_地址也能往返() {
        let msg = Msg::Prepare(Plan {
            round: [1; 16],
            mode: Mode::Pool,
            anchor_is_dialer: false,
            anchor_endpoint: "[2001:db8::1]:51234".parse().unwrap(),
            pool_ip: "2001:db8::2".parse::<IpAddr>().unwrap(),
            budget: Budget::DEFAULT,
            duration_ms: 7_000,
        });
        assert_eq!(decode(&encode(&msg)[4..]), Some(msg));
    }

    #[test]
    fn 采样打包_保持输入顺序_每个目的地留最新_过期剔除() {
        let now = Instant::now();
        let a: SocketAddr = "1.1.1.1:3478".parse().unwrap();
        let b: SocketAddr = "8.8.8.8:3478".parse().unwrap();
        let sample = |server, port, age| stun::MappingSample {
            server,
            mapped: format!("9.9.9.9:{port}").parse().unwrap(),
            at: now - Duration::from_millis(age),
        };
        let packed = pack_samples(
            &[
                sample(a, 100, 9_000),
                sample(a, 200, 1_000),
                sample(b, 200, 500),
                sample(b, 999, 40_000),
            ],
            now,
        );
        assert_eq!(packed.len(), 2, "每个目的地一条，过期的不要");
        assert_eq!(packed[0].server, a, "保持输入顺序（分配先后）");
        assert_eq!(packed[0].mapped.port(), 200, "同一目的地取最新");
        assert_eq!(packed[1].server, b);
    }
}
