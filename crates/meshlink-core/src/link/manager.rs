//! 多链路管理：**一个交换板、一个 QUIC 端点，每个对端一条链路**。
//!
//! 上一版（`node.rs`）是「一个 peer 一条链路」的模型：一个节点只能和一个对端组网，
//! 打洞、探测、改写全都挂在那一根线上。这一版把它拆成「一张网」：
//!
//! ```text
//!   Manager
//!   ├─ board      一个交换板（所有链路共用同一套 UDP 通道）
//!   ├─ endpoint   一个 QUIC 端点（所有链路的连接都挂在上面）
//!   ├─ members    房间成员表（会合服务器推下来的）
//!   └─ links      每个对端一条 Link
//!        ├─ 连接（QUIC）
//!        ├─ 升级任务（自己的打洞密钥、自己的通道、自己的探测队列）
//!        └─ 路径状态（当前走中继还是直连）
//! ```
//!
//! ## 谁拨号、谁接听
//!
//! **由节点 ID 决定**：ID 小的主动连，大的等着被连。
//! 两边各算各的，结果一定一致——不用协商，也不会两边都连。
//!
//! ## 中继端口：每对节点一个
//!
//! 中继是「一组端口」，会合服务器按**边着色**给房间里每一对节点分配一个端口，
//! 并在 `/P` 里下发（[`Member::relay_port`]）。
//!
//! **端口不能共用**：中继转发的包，源地址就是中继自己的地址，
//! 两对节点共用一个端口的话，QUIC 眼里的「对端地址」就撞了，
//! 交换板分不清哪个包是谁的。所以客户端只拿 `cfg.relay` 的 **IP**，
//! 端口一律用 `/P` 下发的那个（见 [`Link::relay_addr`]）。
//!
//! ## 探测包怎么分拣
//!
//! 一个交换板收所有链路的探测包。分拣规则（[`route_probe`]）三个条件都要满足：
//!
//! * 通道号是 0（主通道）或者这条链路自己开的备用通道；
//! * 来源 IP 在这条链路的对端 IP 集合里；
//! * 用这条链路的密钥能验签过（密钥是从这条链路的 QUIC 连接导出来的）。
//!
//! 三个条件缺一不可：签名是身份保证，通道和 IP 是范围保证。
//!
//! ## 停机
//!
//! 这一层的后台任务（会合、接听、探测分拣、维护、拨号、报到）都自持
//! `Arc<Manager>`：**不掐掉它们，那个 `Arc` 永远不归零**，旧链路层就会
//! 一直向会合服务器注册下去，房间里多出一个「幽灵成员」，对端连不上。
//!
//! [`Manager::shutdown`] 就是为此存在的：
//!
//! * 广播**停机信号**（`watch`）：等链路的人（[`Manager::wait_link`]）
//!   立刻返回错误，内部循环下一轮就退出；
//! * 掐掉本层派出去的**全部**后台任务；
//! * 关掉所有链路和 QUIC 端点；
//! * 向会合服务器**注销**。
//!
//! 停机是**幂等**的：调第二次不 panic、不重复做事。

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::auth;
use crate::error::{Error, Result};
use crate::link::board::{ProbeDatagram, Switchboard};
use crate::link::control;
use crate::link::nat;
use crate::link::probe;
use crate::link::punch;
use crate::link::sampler::{self, Sampler};
use crate::link::upgrade::{self, UpgradeCtx};
use crate::proto::{self, Ctrl, PeerFlags};
use crate::quic;
use crate::stun;

/// 注册到会合服务器的间隔。
const REGISTER_INTERVAL: Duration = Duration::from_millis(500);
/// 拨号失败后重试的间隔。
const DIAL_RETRY: Duration = Duration::from_secs(1);
/// 单次连接尝试的超时。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// 向中继报到的间隔（**链路还没建好时**）。
///
/// 两端都要报到，中继才把包互相转发；这一阶段直接影响「经中继建连」的起步延迟，
/// 所以要保持得比较快。
const RELAY_ANNOUNCE_INTERVAL: Duration = Duration::from_millis(500);
/// 向中继报到的间隔（**链路已经建好、只为保住中继会话时**）。
///
/// 中继会话 60 秒（服务端 `RELAY_TTL`）没包才回收，3 秒一次足够。
/// **为什么要比建连时慢**：这条循环是**常驻**的（直连确认之后也还在跑），
/// N 个对端就是 N × 2 pps 的常驻小包 —— 移动端是实打实的空口与耗电负担。
const RELAY_STEADY_INTERVAL: Duration = Duration::from_secs(3);
/// 成员多久没露面算离线（会合服务器 30 秒不推了）。
const MEMBER_TTL: Duration = Duration::from_secs(30);
/// 清扫成员表的间隔。
const MEMBER_SWEEP: Duration = Duration::from_secs(1);
/// 成员表变化后的去抖：连续几批推送只当成一次。
const MAINTAIN_DEBOUNCE: Duration = Duration::from_millis(200);
/// **链路信息**（延迟 / 流量）的刷新间隔。
///
/// 这些是「活的」数据（延迟在变、流量在涨），只在链路变化时发一次的话，
/// 界面上看到的永远是建连那一刻的值。
const LINK_INFO_REFRESH: Duration = Duration::from_secs(2);
/// 第一个成员错峰拨号的延迟上限。
const FIRST_DIAL_DELAY: Duration = Duration::from_secs(3);
/// 链路断了之后重拨的基准延迟。
const RECONNECT_DELAY: Duration = Duration::from_secs(1);
/// 接听端等成员表推送的宽限：连接的认证比 `/P` 推送早到时要给它一点时间。
const UNKNOWN_PEER_GRACE: Duration = Duration::from_secs(3);
/// 每条链路的探测包队列长度。
const PROBE_QUEUE: usize = 64;
/// 会合地址的条数上限。
///
/// `servers` 里每多一个地址，就多一份「每 500 ms 往那儿发一次房间号」的信任，
/// 所以条数必须有上限：不能让一条报文把它撑到几千条。
const MAX_SERVER_ADDRS: usize = 16;

/// 节点配置。
#[derive(Debug, Clone)]
pub struct ManagerConfig {
    /// 会合服务器地址（可以多个）。
    pub servers: Vec<SocketAddr>,
    /// UDP 中继地址。
    ///
    /// **只用它的 IP**：端口按会合服务器 `/P` 下发的「每对节点一个中继端口」来。
    pub relay: Option<SocketAddr>,
    /// 房间口令。
    pub room: String,
    /// **算好的房间号**（账号体系用）。
    ///
    /// 账号体系里房间号不再由口令派生，而是由服务端下发的 `room_key` 派生：
    /// `room_id = hex(HMAC-SHA256(hex_decode(room_key), "meshlink-room|" + account_id))`
    /// （见 [`crate::api::account::derive_room_id`]）。
    ///
    /// * `Some(id)` → 直接用它（**必须与服务端账号记录里存的 `room_id` 逐字节一致**，
    ///   否则两台设备进不了同一个房间）；
    /// * `None` → 老模式：按 [`auth::room_id`] 从 `room` 口令派生。
    pub room_id: Option<String>,
    /// **设备凭据**（账号体系用；空 = 没有凭据）。
    ///
    /// 设备凭据 —— **只留在本地**：会合报文里带的是拿它算出来的**证明**
    /// （协议 v5 的挑战应答，见 [`crate::auth::reg_proof`]）。
    /// 房间号只是 HMAC 派生的，拿到就能进房间；服务端要逐设备校验凭据，
    /// 否则同一账号的设备之间仍可冒名。
    pub credential: Vec<u8>,
    /// 本端节点 ID。
    pub id: String,
    /// 本端别名（用户起的名字，可能是中文；会合时 base64url 编���）。
    pub alias: String,
    /// 本地绑定地址。
    pub bind: SocketAddr,
    /// 打洞预算。
    pub budget: control::Budget,
    /// 后台升级的窗口时长。
    pub upgrade_window: Duration,
    /// 是否在后台尝试把链路从「中继」升级成「直连」。
    pub upgrade: bool,
    /// STUN 服务器列表。
    ///
    /// 每项是 `host:port`（`host` 可以是域名，端口没写按 3478）；
    /// 域名由采样器自己解析（见 [`crate::link::sampler`]）。
    pub stun: Vec<String>,
    /// 强制本端的 NAT 行为（调试用；`None` = 按实测）。
    pub nat_override: Option<stun::MappingBehavior>,
    /// IPv6 直连通道的绑定地址（`None` = 不开 IPv6 直连）。
    ///
    /// 传 `Some("[::]:0")` 就会多开一条**常驻**的 IPv6 通道
    /// （见 [`Switchboard::enable_ipv6`]），本机的公网 IPv6 地址作为候选上报，
    /// 升级任务会先做最多 2 秒的 IPv6 互探。
    pub bind_v6: Option<SocketAddr>,
    /// 强制上报的 IPv6 候选（调试 / 测试用；`None` = 按实际网卡收集）。
    pub v6_override: Option<V6Override>,
    /// **额外的候选地址**（平台自己收集的，追加到按网卡收集的那份后面）。
    ///
    /// ## 为什么需要它（2026-11-26 修的真 bug）
    ///
    /// 安卓 11+（Target SDK 35）的 SELinux **拦掉了 `if_addrs` 的 Netlink 调用**：
    /// `if_addrs::get_if_addrs()` 只能拿到 `127.0.0.1`。
    /// ⇒ 安卓端**丢失了全部局域网 IPv4 地址**，
    /// 于是「同一个 Wi-Fi 下的两台设备」也没法直连（只能绕公网打洞）。
    ///
    /// 安卓端改用 Kotlin 侧的 `NetworkInterface` 枚举拿到真实地址，
    /// 通过这个字段**追加**进来（按网卡收集的那份仍然保留，两边互补）。
    ///
    /// **只给 IP，不给端口**：端口是**本机主通道的端口**，
    /// 它在链路层起来之后才知道（所以这里给不了）。
    /// 链路层会在上报时把主通道的端口补上（见 `Rendezvous::register`）。
    ///
    /// **追加而不是替换**：桌面端的 `if_addrs` 是好的，没必要绕开它。
    pub extra_candidates: Vec<IpAddr>,
}

/// 强制上报的 IPv6 候选（调试 / 测试用）。
#[derive(Debug, Clone)]
pub enum V6Override {
    /// 只给地址：端口用 IPv6 通道的本地端口。
    Addresses(Vec<Ipv6Addr>),
    /// 地址连端口原样上报（**不需要 IPv6 通道**）——
    /// 用来模拟「报了 IPv6 候选、但探不到」的对端（比如旧客户端）。
    Endpoints(Vec<SocketAddr>),
}

/// 守护进程与安卓端默认的 IPv6 通道绑定地址。
///
/// `[::]:0` = 任意 IPv6 地址、随机端口。绑不上（机器没有 IPv6 协议栈）时
/// 只记一条 INFO，不影响启动。
pub const DEFAULT_BIND_V6: Option<SocketAddr> =
    Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0));

impl ManagerConfig {
    /// 会合房间号：口令的 HMAC 派生值，服务器只看得到它。
    ///
    /// 账号体系里 [`ManagerConfig::room_id`] 给了算好的房间号，就直接用它
    /// （**不再二次派生** —— 二次派生出来的房间号与服务端账号记录里的不是同一个）。
    pub fn room_id(&self) -> String {
        match &self.room_id {
            Some(id) => id.clone(),
            None => auth::room_id(self.room.as_bytes()),
        }
    }
}

/// 房间里另一个成员的信息（会合服务器 `/P` 推下来的）。
#[derive(Debug, Clone)]
pub struct Member {
    /// 对端节点 ID。
    pub id: String,
    /// 对端别名。
    pub alias: String,
    /// 对端的虚拟 IP。
    pub vip: Option<Ipv4Addr>,
    /// 会合服务器眼里的对端公网映射。
    pub public: Option<SocketAddr>,
    /// 对端自报的候选地址（内网地址等）。
    pub candidates: Vec<SocketAddr>,
    /// 对端的能力标志。
    pub flags: PeerFlags,
    /// 这一对节点该用的中继端口（`-` = 没有中继兜底）。
    pub relay_port: Option<u16>,
    /// 最后一次看见它是什么时候。
    pub last_seen: Instant,
}

/// 当前走的路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    /// 经中继。
    Relay,
    /// 直连。
    Direct,
}

impl PathKind {
    /// 日志用的名字。
    pub fn label(self) -> &'static str {
        match self {
            PathKind::Relay => "中继",
            PathKind::Direct => "直连",
        }
    }
}

/// 直连走的是哪一族的地址。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathVia {
    /// IPv4（0 号主通道或某条 IPv4 备用通道）。
    V4,
    /// IPv6（常驻的 IPv6 通道）。
    V6,
}

/// 当前路径的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathState {
    /// 走的是哪条路。
    pub kind: PathKind,
    /// 承载这条路的通道号。
    ///
    /// 直连用的可能不是 0 号通道——池式打洞命中的是某条备用通道。
    /// 关通道时必须把它留下，否则等于自己把连接掐了。
    pub lane: usize,
    /// 直连走的是哪一族的地址（中继路径一律 [`PathVia::V4`]）。
    pub via: PathVia,
}

impl PathState {
    /// 新建一个路径状态。
    pub fn new(kind: PathKind, lane: usize, via: PathVia) -> Self {
        Self { kind, lane, via }
    }

    /// 地址族标签：**只有直连才有**（`"ipv4"` / `"ipv6"`）。
    ///
    /// 中继路径没有「地址族」这回事 —— 走的是中继服务器，跟两族都无关。
    pub fn path_family(&self) -> Option<&'static str> {
        match self.kind {
            PathKind::Direct => Some(match self.via {
                PathVia::V4 => "ipv4",
                PathVia::V6 => "ipv6",
            }),
            _ => None,
        }
    }
}

/// 链路的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    /// 正在拨号（还没连上）。
    Dialing,
    /// 已经连上了。
    Connected,
    /// 断了。
    Closed,
}

/// 链路的对外信息。
#[derive(Debug, Clone)]
pub struct LinkInfo {
    /// 对端节点 ID。
    pub peer_id: String,
    /// 对端别名。
    pub peer_alias: String,
    /// 对端的虚拟 IP。
    pub vip: Option<Ipv4Addr>,
    /// 链路状态。
    pub state: LinkState,
    /// 当前路径。
    pub path: PathState,
    /// 本端是不是拨号端。
    pub is_dialer: bool,
    /// 往返延迟（毫秒）：QUIC 估的平滑 RTT。
    ///
    /// `None` = 还没有样本（刚建连、或对端没回过包）。
    pub rtt_ms: Option<u64>,
    /// 这条链路上累计发出的字节数（QUIC 的 UDP 层统计）。
    pub tx_bytes: u64,
    /// 这条链路上累计收到的字节数。
    pub rx_bytes: u64,
}

/// 会合层收包的统计。
///
/// **存在的意义是「看得见有人在乱发」**：会合层的 `/Y` `/P` 报文里带着
/// 公网映射、虚拟 IP、中继端口这些能直接改写链路行为的字段，
/// 所以只接受配置里的会合服务器发来的（见 [`Rendezvous::on_packet`]）。
/// 别人乱发时这些计数会涨，界面上就能看出「有人在冒充会合服务器」。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CtrlStats {
    /// 来源不是配置服务器的 `/Y`：已丢弃。
    pub dropped_you: u64,
    /// 来源不是配置服务器的 `/P`：已丢弃。
    pub dropped_peer: u64,
    /// `/Y` 里被白名单拒掉的额外会合端口个数。
    pub rejected_extra_ports: u64,
    /// 收到的 `/LK`（中继就绪）条数。
    pub relay_ready: u64,
    /// 来源不是配置的中继地址的 `/LK`：已丢弃。
    pub dropped_relay_ready: u64,
}

/// 会合报文被丢弃 / 被处理的计数（[`CtrlStats`] 是它的对外视图）。
///
/// 分开记是为了能看出「是谁在乱发」：伪造的 `/Y`（改本机公网映射 / 虚拟 IP）
/// 和伪造的 `/P`（注入别人的成员信息）是两种不同的攻击。
#[derive(Debug, Default)]
struct CtrlDrops {
    /// 来源不可信的 `/Y`。
    you: AtomicU64,
    /// 来源不可信的 `/P`。
    peer: AtomicU64,
    /// `/Y` 里被白名单拒掉的额外端口。
    extra: AtomicU64,
    /// 收到的 `/LK`。
    relay_ready: AtomicU64,
    /// 来源不可信的 `/LK`。
    relay_ready_bad: AtomicU64,
}

/// 会合报文的两类（分别计数、分别记日志）。
#[derive(Debug, Clone, Copy)]
enum CtrlKind {
    /// `/Y`：服务器告诉本端公网映射和虚拟 IP。
    You,
    /// `/P`：服务器告诉本端房间里另一个成员是谁、在哪。
    Peer,
}

impl CtrlKind {
    /// 日志里用的名字。
    fn label(self) -> &'static str {
        match self {
            CtrlKind::You => "/Y（公网映射回执）",
            CtrlKind::Peer => "/P（成员信息）",
        }
    }
}

/// 一条链路占用的备用通道（0 号主通道不算在内）。
///
/// 通道是**全板共享**的（一个交换板一套 UDP socket），所以每条链路要记住
/// 哪些通道是自己的：开通道、武装通道、关通道都只作用于自己那几个。
#[derive(Debug, Default)]
pub(super) struct Lanes {
    inner: Mutex<Vec<usize>>,
}

impl Lanes {
    /// 这条链路的备用通道号。
    pub(super) fn list(&self) -> Vec<usize> {
        self.inner.lock().unwrap().clone()
    }

    /// 记下新开的通道。
    pub(super) fn add(&self, lanes: &[usize]) {
        let mut guard = self.inner.lock().unwrap();
        for lane in lanes {
            if !guard.contains(lane) {
                guard.push(*lane);
            }
        }
    }

    /// 忘掉已经关掉的通道。
    pub(super) fn remove(&self, lanes: &[usize]) {
        let mut guard = self.inner.lock().unwrap();
        guard.retain(|lane| !lanes.contains(lane));
    }
}

/// 探测包验签器：[`Link`] 暴露它，[`route_probe`] 是纯函数。
#[derive(Clone)]
pub(crate) struct ProbeVerifier {
    /// 这条链路的探测密钥（从这条链路的 QUIC 连接导出）。
    pub keys: probe::Keys,
    /// 对端在探测报文里的身份：用它那把密钥验签。
    pub peer_sender: probe::Sender,
    /// 这条链路自己的备用通道（0 号主通道永远算它的）。
    pub lanes: Vec<usize>,
    /// 对端的 IP 集合。
    pub peer_ips: Vec<IpAddr>,
    /// 这条链路的 IPv6 通道号（没有 IPv6 通道就是 `None`）。
    ///
    /// IPv6 通道是**全板共用**的（不是每条链路一条），但探测分拣要能认出
    /// 「这个包是从 IPv6 通道来的、属于这条链路」。
    pub v6_lane: Option<usize>,
}

impl ProbeVerifier {
    /// 这个探测包是不是这条链路的。
    ///
    /// 三个条件都要满足：通道对、来源 IP 对、签名对。
    fn owns(&self, lane: usize, from: SocketAddr, data: &[u8]) -> bool {
        // 通道：0 号主通道、这条链路自己开的备用通道、或者这条链路的 IPv6 通道
        if lane != 0 && !self.lanes.contains(&lane) && Some(lane) != self.v6_lane {
            return false;
        }
        // 来源 IP：必须在这条链路的对端 IP 集合里。
        //
        // 对端 IP 集合是空的（会合服务器没给公网映射）时跳过这一维：
        // 签名已经是身份保证，总不能因为地址没登记就把包全丢了。
        if !self.peer_ips.is_empty() && !self.peer_ips.contains(&from.ip()) {
            return false;
        }
        // 签名：必须能用这条链路的密钥验过
        probe::decode(data, &self.keys, self.peer_sender).is_some()
    }
}

/// 探测包分拣：返回命中的链路下标。
///
/// 规则：通道号是 0 或属于该链路的通道；来源 IP 在该链路的对端 IP 集合里；
/// 用该链路的密钥能验签。三者任一不满足就不归属（`None`）。
pub(crate) fn route_probe(
    links: &[ProbeVerifier],
    lane: usize,
    from: SocketAddr,
    data: &[u8],
) -> Option<usize> {
    links.iter().position(|v| v.owns(lane, from, data))
}

/// 一条链路：对端的一个节点。
pub struct Link {
    /// 对端节点 ID。
    pub peer_id: String,
    /// 这条链路的 QUIC 连接。
    pub conn: quinn::Connection,
    /// 本端是不是拨号端。
    pub is_dialer: bool,
    /// QUIC 眼里的对端地址。
    ///
    /// 经中继建连时是中继的地址；切换到直连**之后也还是它**——
    /// 交换板在底下改写，QUIC 自己不知道对端换了地址。
    pub alias: SocketAddr,
    /// 对端别名。
    peer_alias: String,
    /// 对端的虚拟 IP。
    vip: Option<Ipv4Addr>,
    /// 这条链路自己的备用通道。
    lanes: Lanes,
    /// 这条链路的探测密钥。
    keys: probe::Keys,
    /// 对端的 IP 集合。
    peer_ips: Vec<IpAddr>,
    /// 探测包投递口（分拣任务往这里送）。
    probe_tx: mpsc::Sender<ProbeDatagram>,
    /// 路径变化的通知（收）。
    path_rx: watch::Receiver<PathState>,
    /// 这一对节点该用的中继端口。
    relay_port: Option<u16>,
    /// 切到直连之后记下的路径 `(通道, 对端的直连地址)`；没切过、或者已经退回中继，是 `None`。
    ///
    /// 只用来在链路断开时把交换板上的改道撤干净（见 [`Manager::release_link`]）：
    /// 升级任务在直连确认之后就退出了，连接没了之后没人替它收尾。
    switched: Mutex<Option<(usize, SocketAddr)>>,
    /// 这条链路是不是已经**作废**了（被新链路取代、被摘掉、或者整体停机）。
    ///
    /// 作废之后，升级任务就不再碰交换板：它的别名（通常是中继地址）会被新链路复用，
    /// 晚一步的「切直连 / 登记改写」会把新链路的东西一起弄坏。
    released: AtomicBool,
    /// 这条链路用的 IPv6 通道号（没有 IPv6 通道就是 `None`）。
    v6_lane: Option<usize>,
    /// IPv6 直连是不是已经生效（切过去之后为真；退回中继后清掉）。
    v6_active: AtomicBool,
    /// 当前路径是什么时候变过来的（建链时是「链路建立」那一刻）。
    ///
    /// **纯诊断**：断链日志里要能看出「这条路走了多久」——
    /// 「直连走了 3 秒就退回去」和「直连稳定跑了 8 小时」是两回事，
    /// 没有这个数就只能去翻分钟级的时间戳。
    path_since: Mutex<Instant>,
    /// 这次后台升级的结论（打洞结束原因 + 轮次）；还没结束就是 `None`。
    ///
    /// **纯诊断**：现场问「为什么只能中继」时，这条比任何探测计数都直接。
    punch: Mutex<Option<PunchSummary>>,
}

/// 一次后台升级的结论（给断链日志用）。
#[derive(Debug, Clone, Default)]
struct PunchSummary {
    /// 打洞结束的原因（`direct` / `exhausted` / `budget` / `negotiation-timeout` …）。
    reason: String,
    /// 跑了几轮。
    attempts: u32,
}

impl Link {
    /// 当前路径。
    pub fn path(&self) -> PathState {
        *self.path_rx.borrow()
    }

    /// 订阅路径变化。
    pub fn subscribe_path(&self) -> watch::Receiver<PathState> {
        self.path_rx.clone()
    }

    /// 这条链路自己的备用通道号（不含 0 号主通道）。
    pub fn lanes(&self) -> Vec<usize> {
        self.lanes.list()
    }

    /// 这条链路自己的通道集合（内部用）。
    pub(super) fn lanes_ref(&self) -> &Lanes {
        &self.lanes
    }

    /// 对端别名。
    pub fn peer_alias(&self) -> &str {
        &self.peer_alias
    }

    /// 对端的虚拟 IP。
    pub fn vip(&self) -> Option<Ipv4Addr> {
        self.vip
    }

    /// 切到直连（`Some`）/ 退回中继（`None`）时记下当前的直连路径。
    pub(super) fn set_switched(&self, switched: Option<(usize, SocketAddr)>) {
        *self.switched.lock().unwrap() = switched;
    }

    /// 当前切过去的直连路径（没切过、或者已经退回中继，是 `None`）。
    pub(super) fn switched(&self) -> Option<(usize, SocketAddr)> {
        *self.switched.lock().unwrap()
    }

    /// 把这条链路标成「作废」：升级任务看到它就不再碰交换板了。
    pub(super) fn mark_released(&self) {
        self.released.store(true, Ordering::SeqCst);
    }

    /// 这条链路是不是已经作废了。
    pub(super) fn is_released(&self) -> bool {
        self.released.load(Ordering::SeqCst)
    }

    /// 对端的 IP 集合。
    pub fn peer_ips(&self) -> &[IpAddr] {
        &self.peer_ips
    }

    /// 这条链路用的 IPv6 通道号。
    pub fn v6_lane(&self) -> Option<usize> {
        self.v6_lane
    }

    /// IPv6 直连是不是已经生效。
    pub fn v6_active(&self) -> bool {
        self.v6_active.load(Ordering::Relaxed)
    }

    /// 记下「IPv6 直连生效 / 不生效」。
    ///
    /// 生效时兜底规则要把 IPv6 通道算进去（直连之后包是从它进来的）；
    /// 退回中继时要清掉 —— 否则从 IPv6 通道进来的包会被改写成中继别名。
    #[allow(dead_code)] // 升级任务在切换 / 回退时调（见 `crate::link::upgrade`）
    pub(super) fn set_v6_active(&self, on: bool) {
        self.v6_active.store(on, Ordering::Relaxed);
    }

    /// 路径变了（中继 ⇄ 直连）：把「当前路径从什么时候开始」重置到此刻。
    ///
    /// **纯诊断**：只被路径变化的订阅任务调（`install_link` 里那个 watcher）。
    fn note_path_changed(&self) {
        if let Ok(mut slot) = self.path_since.lock() {
            *slot = Instant::now();
        }
    }

    /// 当前路径已经走了多久。
    fn path_uptime(&self) -> Duration {
        self.path_since
            .lock()
            .map(|since| since.elapsed())
            .unwrap_or_default()
    }

    /// 记下这次后台升级的结论（打洞结束原因 + 轮次）。
    ///
    /// **纯诊断**：断链日志把它们带出来，现场「为什么只能中继」不用再猜。
    pub(super) fn note_punch(&self, reason: &str, attempts: u32) {
        if let Ok(mut slot) = self.punch.lock() {
            *slot = Some(PunchSummary {
                reason: reason.to_string(),
                attempts,
            });
        }
    }

    /// 这次后台升级的结论（文字形式，给日志用）。
    fn punch_label(&self) -> String {
        match self.punch.lock().ok().and_then(|slot| slot.clone()) {
            Some(summary) => format!("{}（{} 轮）", summary.reason, summary.attempts),
            None => "未结束 / 未开始".to_string(),
        }
    }
    /// 这条链路的中继地址：会合服务器 `/P` 下发的端口 + 给定的 IP。
    ///
    /// **端口不用 `cfg.relay` 的**：服务端按「每对节点一个中继端口」分配，
    /// 端口号在 `/P` 里；`cfg.relay` 只提供 IP。
    pub(crate) fn relay_addr(&self, relay_ip: IpAddr) -> Option<SocketAddr> {
        let port = self.relay_port?;
        Some(SocketAddr::new(relay_ip, port))
    }

    /// 探测包验签器。
    pub(crate) fn verifier(&self) -> ProbeVerifier {
        ProbeVerifier {
            keys: self.keys.clone(),
            // 对端的身份：自己是拨号端时，对端就是接听端，反之亦然。
            peer_sender: if self.is_dialer {
                probe::Sender::Listener
            } else {
                probe::Sender::Dialer
            },
            lanes: self.lanes(),
            peer_ips: self.peer_ips.clone(),
            v6_lane: self.v6_lane,
        }
    }

    /// 对外的链路信息。
    fn info(&self) -> LinkInfo {
        // **延迟与流量**：QUIC 自己就在统计（路径 RTT + UDP 收发字节），
        // 直接读就行。
        let stats = self.conn.stats();
        LinkInfo {
            peer_id: self.peer_id.clone(),
            peer_alias: self.peer_alias.clone(),
            vip: self.vip,
            state: LinkState::Connected,
            path: self.path(),
            is_dialer: self.is_dialer,
            rtt_ms: Some(stats.path.rtt.as_millis() as u64),
            tx_bytes: stats.udp_tx.bytes,
            rx_bytes: stats.udp_rx.bytes,
        }
    }

    /// 兜底规则用的通道集合：本链路的通道 + 0 号主通道。
    pub(super) fn fallback_lanes(&self) -> Vec<usize> {
        fallback_lanes_of(&self.lanes(), self.v6_lane, self.v6_active())
    }
}

/// 兜底规则用的通道集合：本链路的通道 + 0 号主通道（+ IPv6 通道）。
///
/// IPv6 直连生效时要把 IPv6 通道算进去：直连之后包是从它进来的，
/// 窄兜底不认它的话，入站包就没被改写成中继别名，QUIC 直接丢掉。
pub fn fallback_lanes_of(lanes: &[usize], v6_lane: Option<usize>, v6_active: bool) -> Vec<usize> {
    let mut out = vec![0usize];
    out.extend(lanes.iter().copied());
    if v6_active {
        if let Some(v6) = v6_lane {
            if !out.contains(&v6) {
                out.push(v6);
            }
        }
    }
    out
}

/// 网格节点管理器：一台设备上的「一张网」。
pub struct Manager {
    /// 多通道交换板（所有链路共用）。
    board: Arc<Switchboard>,
    /// QUIC 端点（所有链路的连接都挂在上面）。
    endpoint: quinn::Endpoint,
    /// 配置。
    cfg: ManagerConfig,
    /// 会合房间号（口令的 HMAC 派生值）。
    room_id: String,

    /// 成员表（不含自己）：权威副本在这里，`members_rx` 是它的发布视图。
    members: Mutex<HashMap<String, Member>>,
    members_tx: watch::Sender<Vec<Member>>,
    members_rx: watch::Receiver<Vec<Member>>,
    /// 虚拟 IP → 对端节点 ID 的路由缓存（成员表变化时重建）。
    ///
    /// **为什么单独存一份**：IP 泵的 `route()` 是**每个出站包**都要查的热路径，
    /// 而 `members()` 每次都会把整张成员表（连同 `String`、`Vec<SocketAddr>`）
    /// 克隆一遍。1000 pps 下就是每秒上千次「整表分配」，安卓上直接表现为
    /// CPU 占用与 GC 抖动。这张表只在成员变化时重建，查一次只克隆一个 id。
    vip_routes: Mutex<HashMap<Ipv4Addr, String>>,
    /// 每个成员登记的兜底规则用的别名（成员 id → 别名）。
    ///
    /// 成员表一有变化就要重新登记：同一个 IP 被两个成员共用时，
    /// 两条规则都在 → 有歧义 → 放弃改写。
    /// 晚登记一条就会把另一条链路的包改错。
    fallback_aliases: Mutex<HashMap<String, SocketAddr>>,
    /// 会合服务器眼里的本方公网映射。
    public_rx: watch::Receiver<Option<SocketAddr>>,
    /// 上面那个值的发送端（会合任务用它写）。
    ///
    /// 发送端也留在管理器里：会合任务和测试用的是同一对通道，
    /// 这样测试可以直接驱动会合逻辑，不用真的连服务器。
    public_tx: watch::Sender<Option<SocketAddr>>,
    /// 分给本方的虚拟 IP。
    vip_rx: watch::Receiver<Option<Ipv4Addr>>,
    /// 上面那个值的发送端。
    vip_tx: watch::Sender<Option<Ipv4Addr>>,
    /// 会合地址看到的本方映射样本（NAT 画像）。
    profile_rx: watch::Receiver<Vec<nat::Observed>>,
    /// 上面那个值的发送端。
    profile_tx: watch::Sender<Vec<nat::Observed>>,

    /// 活着的链路。
    links: Mutex<HashMap<String, Arc<Link>>>,
    /// 刚断开的链路（留一条记录，界面上能看见「掉了」）。
    closed: Mutex<HashMap<String, LinkInfo>>,
    /// 链路信息的发布口。
    infos_tx: watch::Sender<Vec<LinkInfo>>,
    infos_rx: watch::Receiver<Vec<LinkInfo>>,
    /// STUN 采样器。
    sampler: Sampler,
    /// 共享预算：池式打洞按设备限流（每台设备一个名额池）。
    shared: Arc<punch::budget::SharedBudget>,
    /// 正在拨号的对端。
    dialing: Mutex<HashSet<String>>,
    /// 拨过的对端（用来区分「首次拨号」和「重拨」）。
    dialed: Mutex<HashSet<String>>,
    /// 第一个拨号的成员要随机错峰。
    first_dial_taken: AtomicBool,
    /// 拨号目标怎么算（**测试用**；`None` = 默认那套）。
    ///
    /// 默认是「中继 → 公网映射 → 候选地址」（见 [`dial_targets_of`]）。
    /// 做成可注入的：测试换上假的计算器，就能断言
    /// 「拨号循环每一轮用的都是**最新**的成员信息」，不用真的去连。
    dial_targets_override: Mutex<Option<DialTargets>>,
    /// **当前的注册证明**（协议 v5 的挑战应答）。
    ///
    /// 停机时要用它发注销（`/U5`）—— 注销也要证明，
    /// 否则别人拿受害者的节点 ID 就能把它踢出房间。
    /// 空 = 还没拿到挑战（没注册成功过，注销发了也会被服务端拒）。
    registration_proof: Mutex<Vec<u8>>,
    /// 会合报文被丢弃 / 被处理的计数。
    ctrl_drops: CtrlDrops,
    /// 被服务器拒绝注册的原因（`/RJ`）；重新注册成功后会清掉。
    ///
    /// **纯诊断**：界面据此提示「重新登录」，不用猜。
    rejection: Mutex<Option<String>>,
    /// 最近一次**成功注册**（收到 `/Y` 回执）的时刻。
    ///
    /// 用来回答「本机现在连上服务端了吗」—— 界面要能直接看到。
    last_registered: Mutex<Option<Instant>>,

    /// 停机标志（`true` = 正在停机 / 已停机）。
    ///
    /// 用 `watch` 而不是 `AtomicBool`：等链路的人要能被**唤醒**，
    /// 光看一个布尔值只能轮询。
    ///
    /// 存着的这个接收端**故意不 `borrow_and_update`**：它的版本号停在初始值上，
    /// 于是克隆出来的接收端一收到停机信号就会立刻返回（不用等下一次变化）。
    stop_tx: watch::Sender<bool>,
    stop_rx: watch::Receiver<bool>,
    /// 本层派出去的后台任务（会合、接听、探测分拣、维护、拨号、报到……）。
    ///
    /// 这些任务都自持 `Arc<Manager>`：**不掐掉它们，那个 `Arc` 永远不归零**，
    /// 旧链路层就会一直向会合服务器注册下去（房间里的幽灵成员）。
    tasks: Mutex<Vec<JoinHandle<()>>>,
    /// 已经停过机了（停机是幂等的）。
    stopped: AtomicBool,
}

impl Manager {
    /// 记下当前的注册证明（停机时发注销要用）。
    fn set_registration_proof(&self, proof: Vec<u8>) {
        *self.registration_proof.lock().unwrap() = proof;
    }

    /// 当前的注册证明（空 = 还没注册成功过）。
    fn registration_proof(&self) -> Vec<u8> {
        self.registration_proof.lock().unwrap().clone()
    }

    /// 起一张网：会合、建连、后台升级。
    pub async fn start(cfg: ManagerConfig) -> Result<Arc<Self>> {
        if cfg.servers.is_empty() {
            return Err(Error::Other("会合服务器地址不能为空".to_string()));
        }
        let (board, inbox) = Switchboard::bind(cfg.bind)?;
        let local = board.local_addr()?;
        tracing::info!("本地 UDP 端口 {local}");

        // IPv6 直连通道：本机有公网 IPv6 时多开一条（常驻、v6-only）。
        // 绑不上（没有 IPv6 协议栈、或者被策略挡住）只记 INFO，不影响启动。
        if let Some(bind_v6) = cfg.bind_v6 {
            match board.enable_ipv6(bind_v6) {
                Ok(lane) => {
                    let addr = board.v6_addr().unwrap_or(bind_v6);
                    tracing::info!("IPv6 通道已启用：通道 {lane}，本地 {addr}");
                }
                Err(e) => {
                    tracing::info!("IPv6 直连未启用：{e}");
                }
            }
        }

        // 端点既能主动连、也能被动接：角色是运行时定的（看节点 ID）。
        let mut endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            Some(quic::server_config()?),
            board.clone(),
            Arc::new(quinn::TokioRuntime),
        )?;
        endpoint.set_default_client_config(quic::client_config()?);

        // 后台采样：测本机 NAT 的映射行为
        let sampler = sampler::spawn(board.clone(), cfg.stun.clone(), inbox.stun);

        let (members_tx, members_rx) = watch::channel(Vec::new());
        let (public_tx, public_rx) = watch::channel(None);
        let (vip_tx, vip_rx) = watch::channel(None);
        let (profile_tx, profile_rx) = watch::channel(Vec::new());
        let (infos_tx, infos_rx) = watch::channel(Vec::new());
        let (stop_tx, stop_rx) = watch::channel(false);

        let room_id = cfg.room_id();
        // 握手密钥的摘要（排查用：两端必须一致）。
        tracing::info!(
            "链路层握手密钥：长度 {} 摘要 {}",
            cfg.room.len(),
            crate::auth::secret_digest(cfg.room.as_bytes())
        );
        let manager = Arc::new(Manager {
            board: board.clone(),
            endpoint,
            cfg,
            room_id: room_id.clone(),
            members: Mutex::new(HashMap::new()),
            members_tx,
            members_rx,
            vip_routes: Mutex::new(HashMap::new()),
            fallback_aliases: Mutex::new(HashMap::new()),
            public_rx,
            public_tx: public_tx.clone(),
            vip_rx,
            vip_tx: vip_tx.clone(),
            profile_rx,
            profile_tx: profile_tx.clone(),
            links: Mutex::new(HashMap::new()),
            closed: Mutex::new(HashMap::new()),
            infos_tx,
            infos_rx,
            sampler,
            shared: Arc::new(punch::budget::SharedBudget::new()),
            dialing: Mutex::new(HashSet::new()),
            dialed: Mutex::new(HashSet::new()),
            first_dial_taken: AtomicBool::new(false),
            dial_targets_override: Mutex::new(None),
            registration_proof: Mutex::new(Vec::new()),
            ctrl_drops: CtrlDrops::default(),
            rejection: Mutex::new(None),
            last_registered: Mutex::new(None),
            stop_tx,
            stop_rx,
            tasks: Mutex::new(Vec::new()),
            stopped: AtomicBool::new(false),
        });

        // 会合：注册、收成员表
        let rendezvous = Rendezvous {
            board,
            servers: manager.cfg.servers.clone(),
            room: room_id,
            id: manager.cfg.id.clone(),
            alias: manager.cfg.alias.clone(),
            credential: manager.cfg.credential.clone(),
            proof: Vec::new(),
            proof_at: None,
            proof_nonce: Vec::new(),
            mappings: Vec::new(),
            last_register: Instant::now() - REGISTER_INTERVAL,
            manager: manager.clone(),
            public_tx: manager.public_tx.clone(),
            vip_tx: manager.vip_tx.clone(),
            profile_tx: manager.profile_tx.clone(),
            stop: manager.stop_rx.clone(),
            last_candidates: Vec::new(),
        };
        manager.track_task(tokio::spawn(rendezvous.run(inbox.ctrl)));

        // 接听：等对端连上来
        manager.track_task(tokio::spawn(manager.clone().accept_loop()));
        // 探测包分拣：把探测包送给该收的那条链路
        manager.track_task(tokio::spawn(manager.clone().probe_dispatch(inbox.probe)));
        // 维护：成员表变了就拨号 / 断链
        manager.track_task(tokio::spawn(manager.clone().maintain_loop()));

        Ok(manager)
    }

    /// 交换板（所有链路共用）。
    pub fn board(&self) -> &Arc<Switchboard> {
        &self.board
    }

    /// 会合服务器眼里的本方公网映射。
    pub fn public(&self) -> Option<SocketAddr> {
        *self.public_rx.borrow()
    }

    /// 分给本方的虚拟 IP。
    pub fn vip(&self) -> Option<Ipv4Addr> {
        *self.vip_rx.borrow()
    }

    /// 本机的 **NAT 映射行为**（锥形 / 对称 / 未知）。
    ///
    /// 判据是「发往不同目的地时，外部映射地址变不变」：
    /// 不变 = 锥形（能打洞直连）；变 = 对称（两端都对称时只能走中继）。
    ///
    /// 诊断报告用它给结论（见 `crates/meshlink-daemon/src/doctor.rs`）。
    pub fn nat_behavior(&self) -> stun::MappingBehavior {
        let samples = nat::samples_of(&self.profile_rx.borrow());
        stun::classify(&samples, Instant::now(), stun::MAX_AGE)
    }

    /// 房间里的其它成员（不含自己，按 id 排序）。
    pub fn members(&self) -> Vec<Member> {
        self.members_rx.borrow().clone()
    }

    /// 虚拟 IP → 对端节点 ID（**热路径专用**：只克隆一个 id，不克隆整张表）。
    ///
    /// 路由缓存由 [`Manager::publish_members`] 在成员表变化时重建。
    pub fn peer_of_vip(&self, vip: Ipv4Addr) -> Option<String> {
        self.vip_routes.lock().unwrap().get(&vip).cloned()
    }

    /// 所有链路的信息。
    pub fn links(&self) -> Vec<LinkInfo> {
        self.infos_rx.borrow().clone()
    }

    /// 订阅链路信息的变化。
    pub fn subscribe(&self) -> watch::Receiver<Vec<LinkInfo>> {
        self.infos_rx.clone()
    }

    /// 等到和某个对端的链路建立起来。
    ///
    /// **停机之后立刻返回错误**：不会一直挂着。
    pub async fn wait_link(&self, peer_id: &str) -> Result<Arc<Link>> {
        let mut rx = self.infos_tx.subscribe();
        let mut stop = self.stop_rx.clone();
        loop {
            if let Some(link) = self.links.lock().unwrap().get(peer_id) {
                return Ok(link.clone());
            }
            // 停机了：不等了，直接报错
            if *stop.borrow() {
                return Err(Error::Other(format!(
                    "链路层已停机，等不到对端 {peer_id} 的链路"
                )));
            }
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return Err(Error::NoPeer(format!("等不到对端 {peer_id} 的链路")));
                    }
                }
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        return Err(Error::Other(format!(
                            "链路层已停机，等不到对端 {peer_id} 的链路"
                        )));
                    }
                }
            }
        }
    }

    /// 等到任意一条链路建立起来。
    ///
    /// **停机之后立刻返回错误**：不会一直挂着。
    pub async fn wait_any_link(&self) -> Result<Arc<Link>> {
        let mut rx = self.infos_tx.subscribe();
        let mut stop = self.stop_rx.clone();
        loop {
            if let Some(link) = self.links.lock().unwrap().values().next() {
                return Ok(link.clone());
            }
            // 停机了：不等了，直接报错
            if *stop.borrow() {
                return Err(Error::Other("链路层已停机，还没有链路".to_string()));
            }
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return Err(Error::NoPeer("还没有任何链路".to_string()));
                    }
                }
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        return Err(Error::Other("链路层已停机，还没有链路".to_string()));
                    }
                }
            }
        }
    }

    // ── 停机 ──────────────────────────────────────────────────────────────

    /// 停机：把这一层**彻底**停下来。
    ///
    /// 守护进程换房间 / 离开网络时调它。不调的话，旧链路层会一直注册下去，
    /// 房间里就多出一个「幽灵成员」，对端连不上。
    ///
    /// 做四件事：
    ///
    /// 1. 广播停机信号：等链路的人（[`wait_link`] / [`wait_any_link`]）**立刻**返回错误；
    /// 2. 掐掉本层派出去的**全部**后台任务（会合、接听、探测分拣、维护、拨号、报到）；
    /// 3. 关掉所有链路（QUIC 连接）和 QUIC 端点；
    /// 4. 向会合服务器注销（别在房间里留幽灵成员）。
    ///
    /// **幂等**：调第二次直接返回，不 panic、不重复做事。
    pub async fn shutdown(&self) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            tracing::debug!("链路层已经停过了，不重复停");
            return;
        }

        // 1) 广播停机：等待方立刻醒过来，内部循环下一轮就退出
        let _ = self.stop_tx.send(true);

        // 2) 掐掉全部后台任务。
        //    它们都自持 Arc<Manager>：不掐掉，那个 Arc 永远不归零。
        let handles: Vec<JoinHandle<()>> = self.tasks.lock().unwrap().drain(..).collect();
        for handle in &handles {
            handle.abort();
        }
        for handle in handles {
            let _ = handle.await;
        }

        // 3) 关掉所有链路（QUIC 连接），再关端点（接听进来的连接也一起关）
        let links: Vec<Arc<Link>> = self.links.lock().unwrap().values().cloned().collect();
        for link in &links {
            self.release_link(&link.peer_id, link);
            link.conn.close(0u32.into(), b"shutdown");
        }
        self.links.lock().unwrap().clear();
        self.closed.lock().unwrap().clear();
        self.publish_infos();
        self.endpoint.close(0u32.into(), b"shutdown");

        // 4) 向会合服务器注销：别在房间里留幽灵成员
        //    （**带证明**：注销也要挑战应答，否则别人拿节点 ID 就能踢人）
        let msg = proto::fmt_unreg_v5(&self.room_id, &self.cfg.id, &self.registration_proof());
        for server in &self.cfg.servers {
            self.board.try_send_to(0, *server, &msg);
        }

        tracing::info!("链路层已停机");
    }

    /// 是不是已经停机了。
    pub fn is_shutdown(&self) -> bool {
        *self.stop_rx.borrow()
    }

    /// 记一个本层派出去的后台任务（停机时统一掐掉）。
    ///
    /// 顺手把已经结束的旧句柄扔掉：句柄留着不占多少，但一直攒着会漏。
    fn track_task(&self, handle: JoinHandle<()>) {
        let mut tasks = self.tasks.lock().unwrap();
        tasks.retain(|h| !h.is_finished());
        tasks.push(handle);
    }

    /// 睡一会儿，或者被停机打断（停机了返回 `false`）。
    ///
    /// 内部循环的等待都要走这里：不然停机要等到睡醒才生效。
    async fn sleep_or_stop(&self, dur: Duration) -> bool {
        if self.is_shutdown() {
            return false;
        }
        let mut stop = self.stop_rx.clone();
        tokio::select! {
            _ = tokio::time::sleep(dur) => true,
            changed = stop.changed() => {
                // 停机了就别再等了
                !(changed.is_err() || *stop.borrow())
            }
        }
    }

    // ── 内部：成员表 ──────────────────────────────────────────────────────

    /// 某个成员还在不在。
    fn has_member(&self, peer_id: &str) -> bool {
        self.members.lock().unwrap().contains_key(peer_id)
    }

    /// 某个成员的信息。
    fn member(&self, peer_id: &str) -> Option<Member> {
        self.members.lock().unwrap().get(peer_id).cloned()
    }

    // ── 内部：会合报文的可信度 ────────────────────────────────────────────

    /// 会合层收包的统计（丢弃了多少来源不可信的报文）。
    pub fn ctrl_stats(&self) -> CtrlStats {
        CtrlStats {
            dropped_you: self.ctrl_drops.you.load(Ordering::Relaxed),
            dropped_peer: self.ctrl_drops.peer.load(Ordering::Relaxed),
            rejected_extra_ports: self.ctrl_drops.extra.load(Ordering::Relaxed),
            relay_ready: self.ctrl_drops.relay_ready.load(Ordering::Relaxed),
            dropped_relay_ready: self.ctrl_drops.relay_ready_bad.load(Ordering::Relaxed),
        }
    }

    /// 被服务器拒绝注册的原因（没有就是 `None`）。
    pub fn rejection(&self) -> Option<String> {
        self.rejection.lock().ok().and_then(|slot| slot.clone())
    }

    /// 最近一次成功注册到会合服务器的时刻（没成功过就是 `None`）。
    pub fn last_registered(&self) -> Option<Instant> {
        self.last_registered.lock().ok().and_then(|slot| *slot)
    }

    /// 本机现在**连上服务端了吗**。
    ///
    /// 判据：最近 `timeout` 内收到过注册回执（`/Y`）。
    /// 注册周期是 500 ms，所以几秒没回执就说明真的断了。
    pub fn server_connected(&self, timeout: Duration) -> bool {
        self.last_registered()
            .is_some_and(|at| at.elapsed() <= timeout)
    }

    /// 记一次「注册成功」。
    fn note_registered(&self) {
        if let Ok(mut slot) = self.last_registered.lock() {
            *slot = Some(Instant::now());
        }
        if let Ok(mut slot) = self.rejection.lock() {
            *slot = None;
        }
    }

    /// 记一次「来源不可信的会合报文」：计数 + 限流日志。
    ///
    /// 限流是为了不被刷屏：这种报文是可以被任何人随手发出来的。
    fn note_untrusted_ctrl(&self, kind: CtrlKind, from: SocketAddr) {
        let counter = match kind {
            CtrlKind::You => &self.ctrl_drops.you,
            CtrlKind::Peer => &self.ctrl_drops.peer,
        };
        let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
        if log_throttled(n) {
            tracing::warn!(
                "来源 {from} 不是配置的会合服务器，它的 {} 报文已丢弃",
                kind.label()
            );
        }
    }

    /// 记一次「`/Y` 里的额外会合端口被白名单拒掉」。
    fn note_rejected_extra(&self, count: u64) {
        let n = self.ctrl_drops.extra.fetch_add(count, Ordering::Relaxed) + count;
        if log_throttled(n) {
            tracing::warn!("会合报文里有 {count} 个额外的会合端口不在已知服务器地址组里，已忽略");
        }
    }

    /// 记一条「中继就绪」（`/LK`）。
    ///
    /// `trusted` = 来源是不是配置里的中继地址。
    fn note_relay_ready(&self, trusted: bool, from: SocketAddr) {
        if trusted {
            let n = self.ctrl_drops.relay_ready.fetch_add(1, Ordering::Relaxed) + 1;
            if log_throttled(n) {
                tracing::info!("中继就绪（{from}）");
            }
        } else {
            let n = self
                .ctrl_drops
                .relay_ready_bad
                .fetch_add(1, Ordering::Relaxed)
                + 1;
            if log_throttled(n) {
                tracing::warn!("来源 {from} 不是配置的中继地址，它的「中继就绪」报文已丢弃");
            }
        }
    }

    /// 收到一个成员（会合服务器的 `/P`）。
    fn upsert_member(&self, member: Member) {
        let id = member.id.clone();
        {
            let mut members = self.members.lock().unwrap();
            members.insert(id.clone(), member.clone());
        }
        self.publish_members();
        // **成员一露面就登记兜底规则**：
        // 同一个 IP 被两个成员共用时，两条规则都在 → 有歧义 → 放弃改写。
        // 晚登记一条就会把另一条链路的包改错（那是很难查的 bug）。
        self.register_fallback(&id, &member);
    }

    /// 清掉久没露面的成员。
    fn sweep_members(&self) {
        let now = Instant::now();
        let gone: Vec<String> = {
            let mut members = self.members.lock().unwrap();
            let gone: Vec<String> = members
                .iter()
                .filter(|(_, m)| now.duration_since(m.last_seen) >= MEMBER_TTL)
                .map(|(id, _)| id.clone())
                .collect();
            for id in &gone {
                members.remove(id);
            }
            gone
        };
        if gone.is_empty() {
            return;
        }
        for id in &gone {
            self.clear_fallback(id);
        }
        tracing::info!("成员表里有 {} 个成员超时下线", gone.len());
        self.publish_members();
    }

    /// 发布成员表（按 id 排序）。
    fn publish_members(&self) {
        let mut members: Vec<Member> = self.members.lock().unwrap().values().cloned().collect();
        members.sort_by(|a, b| a.id.cmp(&b.id));
        // 顺带重建虚拟 IP 路由缓存（IP 泵的每个出站包都查它，不能再整表克隆）。
        {
            let mut routes = self.vip_routes.lock().unwrap();
            routes.clear();
            for member in &members {
                if let Some(vip) = member.vip {
                    routes.insert(vip, member.id.clone());
                }
            }
        }
        let _ = self.members_tx.send(members);
    }

    /// 登记某个成员的兜底规则。
    ///
    /// 规则带着这个成员的别名、对端 IP 白名单和它自己的通道。
    /// 别名变了（链路建起来后从「预���的中继地址」换成「实际的对端地址」）就把旧的撤掉。
    fn register_fallback(&self, peer_id: &str, member: &Member) {
        let Some(alias) = self.expected_alias(member) else {
            return;
        };
        let ips = member_ips(member);
        let lanes = self
            .links
            .lock()
            .unwrap()
            .get(peer_id)
            .map(|link| link.fallback_lanes())
            .unwrap_or_else(|| vec![0]);
        let mut map = self.fallback_aliases.lock().unwrap();
        if let Some(old) = map.get(peer_id) {
            if *old != alias {
                self.board.clear_rewrite_fallback(*old);
            }
        }
        map.insert(peer_id.to_string(), alias);
        self.board.add_rewrite_fallback(alias, ips, lanes);
    }

    /// 撤掉某个成员的兜底规则。
    fn clear_fallback(&self, peer_id: &str) {
        let mut map = self.fallback_aliases.lock().unwrap();
        if let Some(alias) = map.remove(peer_id) {
            self.board.clear_rewrite_fallback(alias);
        }
    }

    /// 这个成员的兜底规则该用哪个别名。
    ///
    /// 链路已经建起来就用链路自己的别名（QUIC 认的那个对端地址）；
    /// 还没建链路就按「多半经中继」预登记一个。
    fn expected_alias(&self, member: &Member) -> Option<SocketAddr> {
        let from_link = {
            let links = self.links.lock().unwrap();
            links.get(&member.id).map(|link| link.alias)
        };
        from_link
            .or_else(|| self.relay_addr_of(member))
            .or(member.public)
    }

    /// 等某个成员出现在成员表里（连接受理端用：`/P` 推送可能比连接晚到）。
    async fn wait_member(&self, peer_id: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut rx = self.members_rx.clone();
        loop {
            if self.has_member(peer_id) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            let _ = tokio::time::timeout(Duration::from_millis(200), rx.changed()).await;
        }
    }

    /// 中继的 IP：`cfg.relay` 的 IP（端口按 `/P` 下发，不用这里的）。
    fn relay_ip(&self) -> Option<IpAddr> {
        self.cfg.relay.map(|addr| addr.ip())
    }

    /// 某一对节点的中继地址。
    ///
    /// 端口来自成员信息（会合服务器按「每对节点一个中继端口」下发），
    /// IP 用配置里的那个。
    fn relay_addr_of(&self, member: &Member) -> Option<SocketAddr> {
        let ip = self.relay_ip()?;
        // 链路已经建起来了的话，用链路自己那份端口（同一份数据，两处算出来必须一致）
        let from_link = {
            let links = self.links.lock().unwrap();
            links.get(&member.id).and_then(|link| link.relay_addr(ip))
        };
        if from_link.is_some() {
            return from_link;
        }
        let port = member.relay_port?;
        Some(SocketAddr::new(ip, port))
    }

    /// 某一对节点的中继键（两端算出来必须一致）。
    fn relay_key(&self, peer_id: &str) -> String {
        auth::relay_key(&self.room_id, &self.cfg.id, peer_id)
    }

    /// 有没有到这个对端的活链路。
    fn has_link(&self, peer_id: &str) -> bool {
        self.links.lock().unwrap().contains_key(peer_id)
    }

    // ── 内部：接听 ────────────────────────────────────────────────────────

    /// 接听循环：等对端连上来，顺便给「等着被连」的对端持续向中继报到。
    async fn accept_loop(self: Arc<Self>) {
        let mut ticker = tokio::time::interval(RELAY_ANNOUNCE_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut stop = self.stop_rx.clone();
        loop {
            tokio::select! {
                incoming = self.endpoint.accept() => {
                    let Some(incoming) = incoming else { break };
                    let me = self.clone();
                    let handle = tokio::spawn(async move { me.handle_incoming(incoming).await; });
                    self.track_task(handle);
                }
                _ = ticker.tick() => {
                    self.announce_listeners();
                }
                changed = stop.changed() => {
                    // 停机：别再接新连接了
                    if changed.is_err() || *stop.borrow() { break; }
                }
            }
        }
    }

    /// 「等着被连」的一侧：没有活链路时，每 500 ms 向中继报一次到。
    ///
    /// 中继要两端都报到了才把包互相转发，所以接听端也得持续报。
    fn announce_listeners(&self) {
        for member in self.members_rx.borrow().iter() {
            // 角色由 ID 定：ID 小的主动连，大的等着被连。
            // 所以「等着被连」的这一侧要替 ID 小的那些对端报到。
            if member.id >= self.cfg.id {
                continue;
            }
            if self.has_link(&member.id) {
                continue;
            }
            let Some(relay) = self.relay_addr_of(member) else {
                continue;
            };
            let msg = proto::fmt_relay_reg(&self.relay_key(&member.id), false);
            self.board.try_send_to(0, relay, &msg);
        }
    }

    /// 处理一条进来的连接。
    async fn handle_incoming(self: Arc<Self>, incoming: quinn::Incoming) {
        let connecting = match incoming.accept() {
            Ok(connecting) => connecting,
            Err(e) => {
                tracing::warn!("握手没开始成功：{e}");
                return;
            }
        };
        let conn = match connecting.await {
            Ok(conn) => conn,
            Err(e) => {
                tracing::warn!("握手失败，继续等下一个：{e}");
                return;
            }
        };
        // 房间密钥认证，顺便拿到对端的节点 ID
        let peer_id =
            match quic::authenticate(&conn, self.cfg.room.as_bytes(), false, &self.cfg.id).await {
                Ok(peer_id) => peer_id,
                Err(e) => {
                    tracing::warn!(
                        "房间密钥认证失败：{e}（本端密钥摘要 {}）",
                        crate::auth::secret_digest(self.cfg.room.as_bytes())
                    );
                    conn.close(0x50u32.into(), b"auth");
                    return;
                }
            };
        // 不在成员表里的对端不接：它不是这个房间的人
        if !self.wait_member(&peer_id, UNKNOWN_PEER_GRACE).await {
            tracing::warn!("对端 {peer_id} 不在成员表里，断开");
            conn.close(0x50u32.into(), b"unknown");
            return;
        }
        // 已经有链路了：关掉新来的这条，旧的留着
        if self.has_link(&peer_id) {
            tracing::info!("对端 {peer_id} 已经有链路了，关掉新连接");
            conn.close(0x51u32.into(), b"dup");
            return;
        }
        let Some(member) = self.member(&peer_id) else {
            conn.close(0x50u32.into(), b"unknown");
            return;
        };
        let kind = self.initial_path_kind(&member, conn.remote_address());
        self.install_link(peer_id, conn, false, member, kind).await;
    }

    /// 这条链路一开始走的是哪条路。
    ///
    /// 经中继建连就是中继；直接连上对端的公网地址就是直连。
    fn initial_path_kind(&self, member: &Member, remote: SocketAddr) -> PathKind {
        match self.relay_addr_of(member) {
            Some(relay) if relay == remote => PathKind::Relay,
            _ => PathKind::Direct,
        }
    }

    // ── 内部：拨号 ────────────────────────────────────────────────────────

    /// 拨号目标：先中继，再对端公网映射，最后候选地址。
    ///
    /// **每一轮都重新算**（见 [`Manager::dial_loop`]）：成员信息变了就得跟着变，
    /// 用启动拨号循环时的快照就再也连不上那个对端了。
    fn dial_targets(&self, member: &Member) -> Vec<SocketAddr> {
        // 测试可以换成假的：这样不用真的去连，也能断言「每一轮用的是最新成员信息」。
        let injected = self.dial_targets_override.lock().unwrap().clone();
        if let Some(f) = injected {
            return f(member);
        }
        dial_targets_of(self.relay_addr_of(member), member)
    }

    /// 换掉拨号目标的计算方式（**测试用**）。
    ///
    /// 注入一个假的计算器，就能在不真的去连的情况下断言
    /// 「拨号循环每一轮用的都是最新的成员信息」。
    #[cfg(test)]
    fn set_dial_targets(&self, f: Option<DialTargets>) {
        *self.dial_targets_override.lock().unwrap() = f;
    }

    /// 拨号循环：连上了就建链路，连不上就重试。
    ///
    /// **每一轮都重新取该对端的最新成员信息**（`self.member(peer_id)`）：
    /// 拨号循环启动时会把成员信息拷一份进来，用快照算拨号目标的话，
    /// 对端换了公网映射 / 中继端口 / 候选之后，这条链路就再也建不起来了
    /// （`reconcile` 看到「已经在拨号中」就不会再起一个新的拨号循环）。
    async fn dial_loop(self: Arc<Self>, peer_id: String) {
        // 错峰：第一个成员随机等 0–3 秒，免得所有人一起冲。
        let delay = if !self.first_dial_taken.swap(true, Ordering::Relaxed) {
            Duration::from_millis(rand::random::<u64>() % FIRST_DIAL_DELAY.as_millis() as u64)
        } else if self.dialed.lock().unwrap().contains(&peer_id) {
            // 重拨：1 秒 + 0–1 秒随机
            Duration::from_millis(RECONNECT_DELAY.as_millis() as u64 + rand::random::<u64>() % 1000)
        } else {
            Duration::ZERO
        };
        if !delay.is_zero() {
            // 停机了就别等了
            if !self.sleep_or_stop(delay).await {
                self.dialing.lock().unwrap().remove(&peer_id);
                return;
            }
        }
        self.dialed.lock().unwrap().insert(peer_id.clone());

        // 拨号期间持续向中继报到：中继要两端都报到了才转发
        let announce = tokio::spawn(self.clone().relay_announce_loop(peer_id.clone(), true));
        let announce_abort = announce.abort_handle();
        self.track_task(announce);

        loop {
            if self.is_shutdown() {
                tracing::info!("链路层在停机，停止拨号");
                break;
            }
            if !self.has_member(&peer_id) {
                tracing::info!("对端 {peer_id} 不在房间里了，停止拨号");
                break;
            }
            if self.has_link(&peer_id) {
                break;
            }
            // **这一轮用最新的成员信息**：对端换了地址 / 中继端口 / 候选，下一轮就能用上。
            let Some(member) = self.member(&peer_id) else {
                tracing::info!("对端 {peer_id} 不在成员表里了，停止拨号");
                break;
            };
            let relay = self.relay_addr_of(&member);
            let mut connected = false;
            for target in self.dial_targets(&member) {
                match tokio::time::timeout(CONNECT_TIMEOUT, quic::connect(&self.endpoint, target))
                    .await
                {
                    Ok(Ok(conn)) => {
                        match quic::authenticate(
                            &conn,
                            self.cfg.room.as_bytes(),
                            true,
                            &self.cfg.id,
                        )
                        .await
                        {
                            Ok(peer) if peer == peer_id => {
                                let kind = if Some(target) == relay {
                                    PathKind::Relay
                                } else {
                                    PathKind::Direct
                                };
                                self.install_link(
                                    peer_id.clone(),
                                    conn,
                                    true,
                                    member.clone(),
                                    kind,
                                )
                                .await;
                                connected = true;
                            }
                            Ok(peer) => {
                                tracing::warn!(
                                    "认证出来的对端 ID（{peer}）和预期（{peer_id}）不一样，断开"
                                );
                                conn.close(0x52u32.into(), b"peer");
                            }
                            Err(e) => {
                                tracing::warn!(
                                    "房间密钥认证失败：{e}（本端密钥摘要 {}）",
                                    crate::auth::secret_digest(self.cfg.room.as_bytes())
                                );
                                conn.close(0x50u32.into(), b"auth");
                            }
                        }
                        break;
                    }
                    Ok(Err(e)) => tracing::debug!("连 {target} 失败：{e}"),
                    Err(_) => tracing::debug!("连 {target} 超时"),
                }
            }
            if connected {
                break;
            }
            // 停机了就别再等了
            if !self.sleep_or_stop(DIAL_RETRY).await {
                break;
            }
        }

        announce_abort.abort();
        self.dialing.lock().unwrap().remove(&peer_id);
    }

    /// 拨号期间持续向中继报到。
    ///
    /// 链路还没建好时按 [`RELAY_ANNOUNCE_INTERVAL`]（快，影响建连延迟），
    /// 建好之后按 [`RELAY_STEADY_INTERVAL`]（慢，只为保住中继会话）。
    async fn relay_announce_loop(self: Arc<Self>, peer_id: String, dialer: bool) {
        let msg = proto::fmt_relay_reg(&self.relay_key(&peer_id), dialer);
        loop {
            if self.is_shutdown() {
                break;
            }
            if let Some(member) = self.member(&peer_id) {
                if let Some(relay) = self.relay_addr_of(&member) {
                    self.board.try_send_to(0, relay, &msg);
                }
            }
            // 链路已经建好 → 降频（中继会话 60 秒才回收，3 秒一次够用）。
            let interval = if self.has_link(&peer_id) {
                RELAY_STEADY_INTERVAL
            } else {
                RELAY_ANNOUNCE_INTERVAL
            };
            // 停机了就别再等了
            if !self.sleep_or_stop(interval).await {
                break;
            }
        }
    }

    // ── 内部：建链路 ──────────────────────────────────────────────────────

    /// 建一条链路：登记、开控制流、起升级任务、盯断开。
    async fn install_link(
        self: &Arc<Self>,
        peer_id: String,
        conn: quinn::Connection,
        is_dialer: bool,
        member: Member,
        kind: PathKind,
    ) {
        // 同一条对端已经有链路了（重连撞上了）：先把旧的收尾。
        //
        // 旧链路的改道必须撤掉：别名（通常是中继地址）会被新链路复用，
        // 残留的改道会把新链路发往中继的包劫走（2026-11-24 真机那个坑的同一个成因）。
        // 旧连接也要关掉：不然它继续占着一条 QUIC 连接和一堆备用通道。
        let old = self.links.lock().unwrap().remove(&peer_id);
        if let Some(old) = old {
            tracing::info!("对端 {peer_id} 已经有链路了，关掉旧链路");
            self.release_link(&peer_id, &old);
            old.conn.close(0x53u32.into(), b"replaced");
        }

        let alias = conn.remote_address();
        let keys = quic::probe_keys(&conn, is_dialer);
        let peer_ips = member_ips(&member);
        let (probe_tx, probe_rx) = mpsc::channel(PROBE_QUEUE);
        let (path_tx, path_rx) = watch::channel(PathState::new(kind, 0, PathVia::V4));

        // 升级控制流：拨号端开、接听端接
        let control = if self.cfg.upgrade {
            match self.open_control(&conn, is_dialer).await {
                Some(control) => Some(control),
                None => {
                    tracing::warn!("对端 {peer_id} 的升级控制流开不出来，断开");
                    conn.close(0u32.into(), b"ctl");
                    return;
                }
            }
        } else {
            tracing::info!("已关闭后台升级，连接保持当前路径");
            None
        };

        let link = Arc::new(Link {
            peer_id: peer_id.clone(),
            conn: conn.clone(),
            is_dialer,
            alias,
            peer_alias: member.alias.clone(),
            vip: member.vip,
            lanes: Lanes::default(),
            keys,
            peer_ips: peer_ips.clone(),
            probe_tx,
            path_rx,
            relay_port: member.relay_port,
            switched: Mutex::new(None),
            released: AtomicBool::new(false),
            v6_lane: self.board.v6_lane(),
            v6_active: AtomicBool::new(false),
            path_since: Mutex::new(Instant::now()),
            punch: Mutex::new(None),
        });

        {
            let mut links = self.links.lock().unwrap();
            links.insert(peer_id.clone(), link.clone());
        }
        self.closed.lock().unwrap().remove(&peer_id);
        self.publish_infos();
        // 兜底规则换成这条链路自己的别名和通道（成员露面时预登记过一份）
        self.register_fallback(&peer_id, &member);
        tracing::info!(
            "链路建立：对端 {peer_id}（{}），当前路径：{}",
            if member.alias.is_empty() {
                "无名"
            } else {
                member.alias.as_str()
            },
            kind.label()
        );

        // 后台升级：打洞 → 切换 → 验证
        if let Some(control) = control {
            let ctx = UpgradeCtx {
                link: link.clone(),
                board: self.board.clone(),
                control,
                budget: self.cfg.budget,
                upgrade_window: self.cfg.upgrade_window,
                nat_override: self.cfg.nat_override,
                servers: self.cfg.servers.clone(),
                peer: member.clone(),
                my_public: *self.public_rx.borrow(),
                profile_rx: self.profile_rx.clone(),
                sampler: self.sampler.clone(),
                shared: self.shared.clone(),
                probe_rx,
                path_tx,
            };
            let handle = tokio::spawn(upgrade::run(ctx));
            self.track_task(handle);
        }

        // 断开监视：连接没了就把这条链路摘掉
        let me = self.clone();
        let watched = link.clone();
        let handle = tokio::spawn(async move {
            watched.conn.closed().await;
            me.drop_link(&peer_id, &watched);
        });
        self.track_task(handle);

        // 路径变化（中继 → 直连）要重新发布：订阅者靠这个知道当前走的是哪条路
        let me = self.clone();
        let watched = link.clone();
        let handle = tokio::spawn(async move {
            let mut rx = watched.subscribe_path();
            while rx.changed().await.is_ok() {
                // 路径变了：记下「从什么时候开始」的（断链日志用）。
                watched.note_path_changed();
                me.publish_infos();
            }
        });
        self.track_task(handle);
    }

    /// 开升级控制流。
    async fn open_control(
        &self,
        conn: &quinn::Connection,
        is_dialer: bool,
    ) -> Option<control::Control> {
        let opened = if is_dialer {
            conn.open_bi().await.ok()
        } else {
            conn.accept_bi().await.ok()
        };
        let (send, recv) = opened?;
        Some(control::open(send, recv))
    }

    /// 链路没了：把它留在交换板上的东西**全部**撤掉（见 [`Switchboard::release`]）。
    ///
    /// 直连确认之后升级任务就退出了，此后这条链路的改道、入站改写、兜底规则、备用通道
    /// 都没人管，只能在这里收尾。不收的后果（2026-11-24 真机）：会合服务器把这条边用过的
    /// 中继端口收回、分给了另一条边，新链路发往这个中继地址的包被残留的改道转给了
    /// 早已不在的旧对端，握手永远完不成 —— 两台设备都「在线」却「未连接」。
    ///
    /// 只在**把链路从表里摘掉的那一刻**调用：同一个中继地址之后会被新链路用上，
    /// 晚一步再撤就会把新链路的改道一起撤掉。
    fn release_link(&self, peer_id: &str, link: &Link) {
        // **先标作废**：升级任务看到它就不再碰交换板了。
        // 顺序反了的话，它可能在「撤完」之后又登记一次改写 —— 那个别名已经被新链路复用了。
        link.mark_released();
        self.board
            .release(link.alias, link.switched(), &link.lanes());
        // 兜底规则回到「还没建链路」时的样子；对端已经不在房间里，就连登记一起撤掉
        match self.member(peer_id) {
            Some(member) => self.register_fallback(peer_id, &member),
            None => self.clear_fallback(peer_id),
        }
    }

    /// 链路断了：摘掉，记一条 Closed。
    fn drop_link(&self, peer_id: &str, link: &Arc<Link>) {
        let mut links = self.links.lock().unwrap();
        // 只摘自己那一条：重连建了新链路之后，旧任务的收尾不能把新的摘掉
        let same = links
            .get(peer_id)
            .is_some_and(|current| Arc::ptr_eq(current, link));
        if !same {
            return;
        }
        links.remove(peer_id);
        drop(links);
        self.release_link(peer_id, link);

        let mut info = link.info();
        info.state = LinkState::Closed;
        self.closed
            .lock()
            .unwrap()
            .insert(peer_id.to_string(), info);
        self.publish_infos();
        // **断开原因 + 收发统计**（纯诊断，不改行为）。
        //
        // 没有它们就只有一句「链路断开」，既看不出是谁断的（对端关的 / 超时 /
        // 本地关的 / 协议错），也看不出哪个方向先不通的：
        // 两端各每 10 秒保活，健康的链路收发应当接近；
        // 「发」远多于「收」= 对端发来的包到不了本机。
        let stats = link.conn.stats();
        let why = link
            .conn
            .close_reason()
            .map(|reason| reason.to_string())
            .unwrap_or_else(|| "没有关闭原因".to_string());
        tracing::info!(
            "链路断开：对端 {peer_id}（原因：{why}；当前路径：{}，已持续 {:.0} 秒；打洞：{}；\
             QUIC 累计 发 {} 包 / 收 {} 包 / 丢 {} 包）",
            link.path().kind.label(),
            link.path_uptime().as_secs_f64(),
            link.punch_label(),
            stats.udp_tx.datagrams,
            stats.udp_rx.datagrams,
            stats.path.lost_packets
        );
    }

    /// 发布链路信息。
    fn publish_infos(&self) {
        let mut infos: Vec<LinkInfo> = self
            .links
            .lock()
            .unwrap()
            .values()
            .map(|link| link.info())
            .collect();
        infos.extend(self.closed.lock().unwrap().values().cloned());
        infos.sort_by(|a, b| a.peer_id.cmp(&b.peer_id));
        let _ = self.infos_tx.send(infos);
    }

    // ── 内部：探测包分拣 ──────────────────────────────────────────────────

    /// 把探测包送给该收的那条链路。
    async fn probe_dispatch(self: Arc<Self>, mut probe_rx: mpsc::Receiver<ProbeDatagram>) {
        let mut stop = self.stop_rx.clone();
        loop {
            let packet = tokio::select! {
                packet = probe_rx.recv() => packet,
                changed = stop.changed() => {
                    // 停机：不收了
                    if changed.is_err() || *stop.borrow() { None } else { continue }
                }
            };
            let Some(packet) = packet else { break };
            let (verifiers, senders): (Vec<ProbeVerifier>, Vec<mpsc::Sender<ProbeDatagram>>) = {
                let links = self.links.lock().unwrap();
                (
                    links.values().map(|link| link.verifier()).collect(),
                    links.values().map(|link| link.probe_tx.clone()).collect(),
                )
            };
            if let Some(idx) = route_probe(&verifiers, packet.lane, packet.from, &packet.data) {
                let _ = senders[idx].try_send(packet);
            }
        }
    }

    // ── 内部：维护 ────────────────────────────────────────────────────────

    /// 维护循环：成员表变了就去对账（拨号、断链）。
    async fn maintain_loop(self: Arc<Self>) {
        let mut rx = self.members_rx.clone();
        let mut stop = self.stop_rx.clone();
        loop {
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() { break; }
                }
                changed = stop.changed() => {
                    // 停机：不再拨号，也不再对账
                    if changed.is_err() || *stop.borrow() { break; }
                }
            }
            // 去抖：200 毫秒里的连续变化合并成一次
            loop {
                match tokio::time::timeout(MAINTAIN_DEBOUNCE, rx.changed()).await {
                    Ok(Ok(())) => continue,
                    Ok(Err(_)) => return,
                    Err(_) => break,
                }
            }
            if self.is_shutdown() {
                break;
            }
            self.reconcile();
        }
    }

    /// 对账：给该连的连上，给掉线的断开。
    fn reconcile(self: &Arc<Self>) {
        let members = self.members_rx.borrow().clone();

        // 成员不见了：把它的链路关掉
        let gone: Vec<String> = self
            .links
            .lock()
            .unwrap()
            .keys()
            .filter(|id| !members.iter().any(|m| &m.id == *id))
            .cloned()
            .collect();
        for peer_id in gone {
            // 锁只在「摘掉」这一步拿着：下面的收尾会再去查链路表，攥着锁进去就死锁了
            let link = self.links.lock().unwrap().remove(&peer_id);
            let Some(link) = link else { continue };
            tracing::info!("对端 {peer_id} 离开了房间，断开链路");
            self.release_link(&peer_id, &link);
            link.conn.close(0u32.into(), b"left");
        }

        // 该我拨的：ID 比我大的成员由我主动连
        for member in members {
            if member.id <= self.cfg.id {
                continue;
            }
            if self.has_link(&member.id) {
                continue;
            }
            {
                let mut dialing = self.dialing.lock().unwrap();
                if dialing.contains(&member.id) {
                    continue;
                }
                dialing.insert(member.id.clone());
            }
            let me = self.clone();
            let peer_id = member.id.clone();
            let handle = tokio::spawn(async move {
                // **只传 peer_id**：拨号循环自己每轮去成员表取最新的信息，
                // 这里给的快照会立刻过期（对端换地址 / 换中继端口后就过期了）。
                me.dial_loop(peer_id).await;
            });
            self.track_task(handle);
        }
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        // 走的时候跟会合服务器说一声，别让它等着我们。
        //
        // [`Manager::shutdown`] 也会发这条（停机时不等 `Arc` 归零），
        // 这里再发一遍是无害的（服务端收到重复的注销照样处理）。
        let msg = proto::fmt_unreg_v5(&self.room_id, &self.cfg.id, &self.registration_proof());
        for server in &self.cfg.servers {
            self.board.try_send_to(0, *server, &msg);
        }
    }
}

/// 对端可能用到的 IP 集合：公网映射 + 候选地址。
fn member_ips(member: &Member) -> Vec<IpAddr> {
    let mut ips: Vec<IpAddr> = Vec::new();
    if let Some(public) = member.public {
        ips.push(public.ip());
    }
    for candidate in &member.candidates {
        if !ips.contains(&candidate.ip()) {
            ips.push(candidate.ip());
        }
    }
    ips
}

/// 拨号目标的计算器：给一份成员信息，算出这一轮要试的目标。
///
/// **做成可注入的**（测试用）：换成假的计算器就能在完全不连网的情况下
/// 断言「拨号循环每一轮用的都是最新的成员信息」。
type DialTargets = Arc<dyn Fn(&Member) -> Vec<SocketAddr> + Send + Sync>;

/// 该不该为这一条记一条日志（限流，免得被刷屏）。
///
/// 第一次记（出事了），之后每 64 条再记一条：够看出趋势，又不会淹掉日志。
fn log_throttled(count: u64) -> bool {
    count <= 1 || count % 64 == 0
}

/// 一轮拨号要试的目标：中继 → 对端公网映射 → 候选地址。
///
/// 纯函数：只依赖「这一对节点该用的中继地址」和成员信息，
/// 所以单测能直接断言「成员信息变了，目标就跟着变」。
fn dial_targets_of(relay: Option<SocketAddr>, member: &Member) -> Vec<SocketAddr> {
    let mut targets: Vec<SocketAddr> = Vec::new();
    if let Some(relay) = relay {
        targets.push(relay);
    }
    if let Some(public) = member.public {
        if !targets.contains(&public) {
            targets.push(public);
        }
    }
    for candidate in &member.candidates {
        // IPv6 候选不走拨号：它由升级任务的先行阶段处理（从 IPv6 通道发）。
        if candidate.is_ipv6() {
            continue;
        }
        if !targets.contains(candidate) {
            targets.push(*candidate);
        }
    }
    targets
}

/// 会合 + 成员表。
struct Rendezvous {
    board: Arc<Switchboard>,
    servers: Vec<SocketAddr>,
    room: String,
    id: String,
    alias: String,
    /// 设备凭据（**只留在本地**：注册报文里带的是拿它算出来的**证明**）。
    credential: Vec<u8>,
    /// 当前用的注册证明（协议 v5 的挑战应答）。
    ///
    /// **空 = 还没拿到挑战** → 注册报文不带证明，服务端会回一个随机数（`/C`）。
    proof: Vec<u8>,
    /// 拿到挑战后算证明的时刻（用来判断证明是不是太老了）。
    proof_at: Option<Instant>,
    /// 算出当前这份证明时用的**随机数**。
    ///
    /// **用来去重重复的挑战**：服务端在「证明为空」时会**把同一个挑战重发一遍**
    /// （客户端刚注册、证明还没算出来，或者包丢了）。
    /// 每次都重算 + 重发注册没有必要 —— 认得出「还是那个随机数」就直接跳过。
    proof_nonce: Vec<u8>,
    /// 每个会合地址看到的本方公网映射。
    ///
    /// 这就是「把会合服务器当 STUN 服务器」测出来的 NAT 映射行为：
    /// 同一个 socket 发往不同端口，回来时映射端口一样 → 锥形；不一样 → 对称。
    ///
    /// 观测带**分配序号**（[`nat::Observed::seq`]）：报给对端的采样顺序就是分配先后，
    /// 对端要靠它推端口步长。
    mappings: Vec<nat::Observed>,
    last_register: Instant,
    manager: Arc<Manager>,
    public_tx: watch::Sender<Option<SocketAddr>>,
    vip_tx: watch::Sender<Option<Ipv4Addr>>,
    profile_tx: watch::Sender<Vec<nat::Observed>>,
    /// 停机信号：会合循环靠它退出。
    stop: watch::Receiver<bool>,
    /// 上一次上报的候选（只用来判断「候选变了没」，变了才记一条日志）。
    last_candidates: Vec<SocketAddr>,
}

impl Rendezvous {
    /// 会合循环：注册、收 `/Y` 和 `/P`、定时清成员。
    async fn run(mut self, mut ctrl: mpsc::Receiver<proto::CtrlPacket>) {
        let mut last_sweep = Instant::now();
        let mut last_publish = Instant::now();
        loop {
            // 停机：别再注册了（否则房间里的幽灵成员会一直在）
            if *self.stop.borrow() {
                break;
            }
            // 1) 注册
            if self.last_register.elapsed() >= REGISTER_INTERVAL {
                self.last_register = Instant::now();
                self.register();
            }
            // 2) 收会合服务器的回复
            while let Ok(Some(packet)) =
                tokio::time::timeout(Duration::from_millis(100), ctrl.recv()).await
            {
                self.on_packet(packet);
            }
            // 3) 清掉久没露面的成员
            if last_sweep.elapsed() >= MEMBER_SWEEP {
                last_sweep = Instant::now();
                self.manager.sweep_members();
            }
            // 4) **定期重发链路信息**：延迟与流量是「活的」数据，
            // 只在链路变化时发一次的话，界面上看到的永远是建连那一刻的值。
            if last_publish.elapsed() >= LINK_INFO_REFRESH {
                last_publish = Instant::now();
                self.manager.publish_infos();
            }
        }
    }

    /// 向全部会合地址注册一次。
    fn register(&mut self) {
        let port = self.board.local_addr().map(|a| a.port()).unwrap_or(0);
        // IPv6 候选带的是 **IPv6 通道**的端口：拿 IPv4 通道的端口去连 IPv6 地址根本到不了。
        let v6_port = self.board.v6_addr().map(|a| a.port());
        let mut hosts = crate::candidate::Candidates::local(port, v6_port).hosts;
        // 测试钩子：强制上报的 IPv6 候选（替掉按网卡收集的那部分）。
        if let Some(over) = &self.manager.cfg.v6_override {
            hosts.retain(|addr| !addr.is_ipv6());
            match over {
                V6Override::Addresses(ips) => {
                    for ip in ips {
                        if let Some(p) = v6_port {
                            hosts.push(SocketAddr::new(IpAddr::V6(*ip), p));
                        }
                    }
                }
                V6Override::Endpoints(endpoints) => {
                    for endpoint in endpoints {
                        hosts.push(*endpoint);
                    }
                }
            }
        }
        // **追加**平台自己收集的候选（安卓端用它补上被 SELinux 拦掉的局域网地址）。
        //
        // **端口用主通道的**（与按网卡收集的那份一样）：候选的用途是
        // 「告诉对端往哪儿发探测包」—— 端口必须是本机真的在用的那个。
        // 重复的地址不重复上报（`if_addrs` 拿到的与 Kotlin 拿到的可能重叠）。
        for ip in &self.manager.cfg.extra_candidates {
            let addr = SocketAddr::new(*ip, port);
            if !hosts.contains(&addr) {
                hosts.push(addr);
            }
        }
        let candidates = hosts;
        // 候选变了就记一条：**对端拿到的是这份列表**，
        // 「IPv6 直连探不通」时第一件事就是核对双方上报了什么。
        if self.last_candidates != candidates {
            let v6: Vec<SocketAddr> = candidates.iter().copied().filter(|a| a.is_ipv6()).collect();
            tracing::info!(
                "上报候选：{} 个（IPv6 {} 个：{v6:?}）",
                candidates.len(),
                v6.len()
            );
            self.last_candidates = candidates.clone();
        }
        let msg = proto::fmt_reg_v5(
            &self.room,
            &self.id,
            &self.alias,
            &candidates,
            &proto::PeerFlags::default(),
            &self.proof,
        );
        for server in &self.servers {
            if self.board.try_send_to(0, *server, &msg) {
                tracing::trace!("已在 {server} 注册");
            }
        }
    }

    /// 处理一条会合服务器的报文。
    ///
    /// **`/Y` 和 `/P` 只接受配置里的会合服务器发来的**（见 [`Rendezvous::is_trusted_server`]）：
    /// 这两种报文里带着能直接改写链路行为的字段 ——
    /// 公网映射、虚拟 IP、中继端口、候选地址、别名。
    /// 谁都能发的话，一条伪造的 `/Y` 就能改掉本机的公网映射和虚拟 IP
    /// （虚拟 IP 改错 → 网卡配错地址），一条伪造的 `/P` 就能往成员表里
    /// 塞一个假的对端（它的 `relay_port` 是交换板路由表的键，
    /// 它的 `vip` 是入站防欺骗校验的基准）。
    fn on_packet(&mut self, packet: proto::CtrlPacket) {
        match &packet.ctrl {
            Ctrl::You { public, vip, extra } => {
                // **注册成功了**（`/Y` 是注册回执）。
                self.manager.note_registered();
                // 来源不可信就丢：不能让别人改掉本机的公网映射 / 虚拟 IP。
                if !self.is_trusted_server(packet.from) {
                    self.manager.note_untrusted_ctrl(CtrlKind::You, packet.from);
                    return;
                }
                // 服务器告诉我们它还有哪些端口：拿这些端口也注册一下，
                // 就能看出本机 NAT 是锥形还是对称（映射端口固定与否）。
                //
                // **只接受「已知会合服务器」上的端口**：
                // `servers` 里的每个地址都是「每 500 ms 往那儿发一次房间号」的信任，
                // 让一条报文往里塞地址，就是把房间号送出去（凭据泄露 + SSRF 面）。
                let mut rejected = 0u64;
                for port in extra {
                    if self.servers.contains(port) {
                        continue;
                    }
                    if !self.is_server_ip(port.ip()) {
                        // 端口不在已知会合服务器的地址组里：多半是伪造的。
                        rejected += 1;
                        continue;
                    }
                    if self.servers.len() >= MAX_SERVER_ADDRS {
                        rejected += 1;
                        continue;
                    }
                    self.servers.push(*port);
                    tracing::info!("会合服务器提供了额外的会合端口：{port}");
                }
                if rejected > 0 {
                    self.manager.note_rejected_extra(rejected);
                }
                // `/Y` 是从我们注册的那个端口发回来的，所以来源地址就是那个会合地址。
                let server = packet.from;
                let now = Instant::now();
                let changed = match self.mappings.iter_mut().find(|m| m.sample.server == server) {
                    Some(entry) => {
                        let changed = entry.sample.mapped != *public;
                        entry.note(*public, now);
                        changed
                    }
                    None => {
                        self.mappings.push(nat::Observed::new(server, *public, now));
                        true
                    }
                };
                // 样本每次都重发（内容一样也发）：订阅方（升级任务）拿到的是最新的一份。
                //
                // **映射没变也要刷新观察时间**：`classify` 只认最近 `MAX_AGE`（15 秒）的样本，
                // 而锥形 NAT 的映射永远不变 —— 只在「变了」时才重发的话，样本 15 秒后
                // 一律过期成「未知」→ `make_plan` 退化成普通打洞 → 对面是对称 NAT 时永远打不通。
                let _ = self.profile_tx.send(self.mappings.clone());
                if changed {
                    if self.mappings.len() == 1 {
                        tracing::info!("会合服务器看到的本方公网映射：{public}");
                    } else {
                        let ports: Vec<u16> = self
                            .mappings
                            .iter()
                            .map(|m| m.sample.mapped.port())
                            .collect();
                        let stable = ports.windows(2).all(|w| w[0] == w[1]);
                        tracing::info!(
                            "会合服务器看到的本方公网映射：{public}（各端口看到：{ports:?}）"
                        );
                        tracing::info!(
                            "按会合地址推断：{}",
                            if stable {
                                "稳定映射（锥形）——普通打洞就够"
                            } else {
                                "依赖映射（对称）——需要池式打洞"
                            }
                        );
                    }
                }
                let _ = self.public_tx.send(Some(*public));
                if let Some(vip) = vip {
                    let _ = self.vip_tx.send(Some(*vip));
                }
            }
            Ctrl::Peer {
                id,
                vip,
                public,
                candidates,
                flags,
                relay_port,
                alias,
            } => {
                // 来源不可信就丢：成员表里的字段会被直接当成事实用
                // （中继端口是交换板路由表的键、虚拟 IP 是防欺骗校验的基准、
                //  公网映射和候选地址是拨号目标与探测白名单）。
                if !self.is_trusted_server(packet.from) {
                    self.manager
                        .note_untrusted_ctrl(CtrlKind::Peer, packet.from);
                    return;
                }
                let member = Member {
                    id: id.clone(),
                    alias: alias.clone(),
                    vip: *vip,
                    public: *public,
                    candidates: candidates.clone(),
                    flags: flags.clone(),
                    relay_port: *relay_port,
                    last_seen: Instant::now(),
                };
                let known = self.manager.member(id);
                let is_new = known.is_none();
                let changed = known.is_some_and(|old| {
                    old.public != member.public
                        || old.candidates != member.candidates
                        || old.vip != member.vip
                        || old.relay_port != member.relay_port
                        || old.alias != member.alias
                });
                self.manager.upsert_member(member);
                if is_new {
                    tracing::info!(
                        "房间里有对端：{id}（公网 {public:?}，候选 {} 个 {candidates:?}，中继端口 {relay_port:?}）",
                        candidates.len()
                    );
                } else if changed {
                    tracing::info!("对端 {id} 的信息有更新（公网 {public:?}）");
                }
            }
            Ctrl::Challenge { nonce } => {
                // **服务端发来的挑战**（协议 v5）：拿它算注册证明，再注册一次。
                //
                // **凭据不上网**：以前注册报文里带的就是凭据本身（每 500 ms 明文一次），
                // 嗅探到的人就能冒名进网。现在凭据只用来算证明，证明才上网。
                //
                // **只认配置里的会合服务器发来的**：别的来源的挑战一律丢掉
                // （否则谁都能给我们一个随机数，把注册搞乱）。
                if !self.is_trusted_server(packet.from) {
                    tracing::warn!("收到非会合服务器的挑战（{}），丢掉", packet.from);
                    return;
                }
                if nonce.is_empty() {
                    // 空随机数 = 可重放的静态证明 —— 宁可不要。
                    tracing::warn!("会合服务器发来的挑战是空的，丢掉");
                    return;
                }
                // **重复的挑战直接跳过**（服务端把同一个挑战重发一遍时）。
                //
                // 不跳过的话：每次都重算证明 + 立刻重发注册 ——
                // 两个会合端口各重发一次，就是两轮多余的注册。
                if !self.proof_nonce.is_empty() && self.proof_nonce == nonce.as_slice() {
                    tracing::debug!("收到重复的会合挑战（同一个随机数），忽略");
                    return;
                }
                self.proof = crate::auth::reg_proof(&self.credential, nonce, &self.room, &self.id);
                self.proof_at = Some(Instant::now());
                self.proof_nonce = nonce.clone();
                // 停机时发注销要用它（注销也要证明）。
                self.manager.set_registration_proof(self.proof.clone());
                tracing::debug!("收到会合挑战（{} 字节），已算出注册证明", nonce.len());
                // **立刻重发注册**（别等下一个 500 ms 周期）：省一轮等待。
                self.last_register = Instant::now();
                self.register();
            }
            Ctrl::Reject { reason } => {
                // 记下原因：界面据此提示「重新登录」，不用猜。
                if let Ok(mut slot) = self.manager.rejection.lock() {
                    *slot = Some(reason.clone());
                }
                // **服务器拒绝了我的注册**（纯诊断，不改行为）。
                //
                // 「这台设备一直离线」最难查的一种：房间密钥过期时客户端会一直重试、
                // 从不报错 —— 只有这里能说清原因（重新登录一次就能好）。
                // 只接受配置里的会合服务器发来的（别的来源一律丢掉）。
                if !self.is_trusted_server(packet.from) {
                    return;
                }
                tracing::warn!(
                    "会合服务器拒绝了注册（{}）：{reason} —— {}",
                    packet.from,
                    match reason.as_str() {
                        "no-account" => "房间密钥过期或账号不存在，重新登录一次即可恢复",
                        "bad-credential" => "设备凭据不对，需要重新登录",
                        _ => "原因未知",
                    }
                );
            }
            Ctrl::RelayReady => {
                // 中继凑齐了两端（`/LK`）：客户端现在用不上这个信号，
                // 但**不能静默吞掉** —— 记一笔，留着以后做
                // 「中继就绪就别再拨号了」这类优化时用得上。
                //
                // `/LK` 是**中继**发的（不是会合服务器），所以按配置的
                // 中继地址校验来源；不是那个地址发来的就当伪造的丢掉。
                let expected = self.manager.cfg.relay.map(|a| a.ip());
                let trusted = expected.is_some_and(|ip| ip == packet.from.ip());
                self.manager.note_relay_ready(trusted, packet.from);
            }
            _ => {}
        }
    }

    /// 这个来源是不是配置里的会合服务器。
    ///
    /// **只比 IP，不比端口**：
    ///
    /// * 端口会变 —— `/Y` 是从我们注册的那个端口回来的，中间的 NAT 也可能改端口；
    /// * IP 才是身份 —— 会合服务器在配置里是 IP 字面量（[`SocketAddr`]），
    ///   没有域名解析这一说。
    fn is_trusted_server(&self, from: SocketAddr) -> bool {
        self.is_server_ip(from.ip())
    }

    /// 这个 IP 是不是某个已知会合服务器的 IP。
    fn is_server_ip(&self, ip: IpAddr) -> bool {
        self.servers.iter().any(|s| s.ip() == ip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use meshlink_server::test_support::{TestAccount, TestServer};

    /// 造一个「账号里的设备」的节点配置。
    ///
    /// 账号体系：房间号与设备凭据都是**服务端下发的**，
    /// 节点把它们原样带进 `/R5` / `/U5`（**带的是证明，不是凭据**）。
    fn account_cfg(device: &TestAccount, server: &TestServer) -> ManagerConfig {
        ManagerConfig {
            servers: server.rendezvous.clone(),
            relay: Some(server.relay_ports[0]),
            room: device.room_id.clone(),
            room_id: Some(device.room_id.clone()),
            credential: device.credential.clone(),
            id: device.device_id.clone(),
            alias: format!("节点 {}", device.device_id),
            bind: "127.0.0.1:0".parse().unwrap(),
            budget: control::Budget::DEFAULT,
            upgrade_window: Duration::from_secs(30),
            upgrade: true,
            stun: Vec::new(),
            nat_override: None,
            bind_v6: None,
            v6_override: None,
            extra_candidates: Vec::new(),
        }
    }

    /// 在测试服务端上建一个账号 + 两台设备（登录即绑定设备）。
    ///
    /// 返回 `(权威房间号, 设备 A, 设备 B)`。
    /// 顺带**跨实现对一次房间号**：客户端的
    /// [`crate::api::account::derive_room_id`] 必须与服务端账号记录里存的
    /// `room_id` 逐字节一致 —— 不一致两台设备就进不了同一个房间。
    async fn two_devices(server: &TestServer) -> (String, TestAccount, TestAccount) {
        let device_a = server.register_account("alice", "pw123").await.unwrap();
        let device_b = server.login("alice", "pw123").await.unwrap();

        let (room_id, account_id) = {
            let guard = server.accounts.lock().await;
            let account = guard.account_by_username("alice").expect("账号在库里");
            let derived = crate::api::account::derive_room_id(&account.room_key, &account.id);
            assert_eq!(
                derived, account.room_id,
                "客户端与服务端的房间号派生必须逐字节一致（room_key + account_id）"
            );
            (derived, account.id.clone())
        };
        let _ = account_id;

        let device_a = TestAccount {
            room_id: room_id.clone(),
            ..device_a
        };
        let device_b = TestAccount {
            room_id: room_id.clone(),
            ..device_b
        };
        (room_id, device_a, device_b)
    }

    fn verifier(keys: probe::Keys, lanes: Vec<usize>, ip: &str) -> ProbeVerifier {
        ProbeVerifier {
            keys,
            peer_sender: probe::Sender::Listener,
            lanes,
            peer_ips: vec![ip.parse::<IpAddr>().unwrap()],
            v6_lane: None,
        }
    }

    /// 造一个签过名的探测包。
    fn signed_probe(keys: &probe::Keys, sender: probe::Sender) -> Vec<u8> {
        let mut channel = probe::Channel::new(keys.clone(), sender);
        let packet = channel.make_probe([7u8; 16], 1);
        channel.encode(&packet).to_vec()
    }

    /// 造一个「离线」的节点配置：只认给定的会合地址，不连中继。
    ///
    /// 用来测「收包」那侧的逻辑：不需要真的服务器在场。
    fn offline_cfg(id: &str, servers: Vec<SocketAddr>) -> ManagerConfig {
        ManagerConfig {
            servers,
            relay: None,
            room: "offline-room".to_string(),
            room_id: None,
            credential: Vec::new(),
            id: id.to_string(),
            alias: format!("节点 {id}"),
            bind: "127.0.0.1:0".parse().unwrap(),
            budget: control::Budget::DEFAULT,
            upgrade_window: Duration::from_secs(30),
            upgrade: true,
            stun: Vec::new(),
            nat_override: None,
            bind_v6: None,
            v6_override: None,
            extra_candidates: Vec::new(),
        }
    }

    /// 造一个会合客户端（用的是管理器自己的那对通道）。
    fn test_rendezvous(manager: &Arc<Manager>) -> Rendezvous {
        Rendezvous {
            board: manager.board.clone(),
            servers: manager.cfg.servers.clone(),
            room: manager.room_id.clone(),
            id: manager.cfg.id.clone(),
            alias: manager.cfg.alias.clone(),
            credential: manager.cfg.credential.clone(),
            proof: Vec::new(),
            proof_at: None,
            proof_nonce: Vec::new(),
            mappings: Vec::new(),
            last_register: Instant::now(),
            manager: manager.clone(),
            public_tx: manager.public_tx.clone(),
            vip_tx: manager.vip_tx.clone(),
            profile_tx: manager.profile_tx.clone(),
            stop: manager.stop_rx.clone(),
            last_candidates: Vec::new(),
        }
    }

    /// 造一个成员信息。
    fn member_of(id: &str, public: &str, relay_port: u16, candidates: &[&str]) -> Member {
        Member {
            id: id.to_string(),
            alias: format!("对端 {id}"),
            vip: Some(Ipv4Addr::new(100, 66, 0, 2)),
            public: Some(public.parse().unwrap()),
            candidates: candidates.iter().map(|c| c.parse().unwrap()).collect(),
            flags: PeerFlags::default(),
            relay_port: Some(relay_port),
            last_seen: Instant::now(),
        }
    }

    /// IPv6 通道上的探测按密钥分拣：这条链路的 IPv6 通道认，别的不认。
    #[test]
    fn ipv6_通道上的探测按密钥分拣() {
        let keys = probe::Keys {
            dialer: [1; 32],
            listener: [2; 32],
            generation: [3; 16],
            v6_round: [4; 16],
        };
        let v = ProbeVerifier {
            keys: keys.clone(),
            peer_sender: probe::Sender::Listener,
            lanes: vec![],
            peer_ips: vec!["2001:db8::9".parse().unwrap()],
            v6_lane: Some(3),
        };
        let data = signed_probe(&keys, probe::Sender::Listener);
        let from: SocketAddr = "[2001:db8::9]:5000".parse().unwrap();
        let links = [v];
        assert_eq!(route_probe(&links, 3, from, &data), Some(0), "IPv6 通道认");
        assert_eq!(route_probe(&links, 5, from, &data), None, "别的通道不认");
    }

    /// 拨号目标里不含 IPv6 候选：IPv6 走先行阶段，不参与拨号。
    #[test]
    fn 拨号目标不含_ipv6_候选() {
        let member = member_of(
            "node.b",
            "203.0.113.9:4000",
            7011,
            &["10.0.0.9:9000", "[2001:db8::1]:5"],
        );
        let targets = dial_targets_of(Some("203.0.113.1:7011".parse().unwrap()), &member);
        assert!(targets.contains(&"10.0.0.9:9000".parse().unwrap()));
        assert!(!targets.iter().any(|t| t.is_ipv6()));
    }

    /// 路径族只在直连时报。
    #[test]
    fn 路径族只在直连时报() {
        assert_eq!(
            PathState::new(PathKind::Direct, 3, PathVia::V6).path_family(),
            Some("ipv6")
        );
        assert_eq!(
            PathState::new(PathKind::Direct, 0, PathVia::V4).path_family(),
            Some("ipv4")
        );
        assert_eq!(
            PathState::new(PathKind::Relay, 0, PathVia::V4).path_family(),
            None
        );
    }

    /// IPv6 直连生效时，兜底规则要把 IPv6 通道算进去。
    #[test]
    fn ipv6_直连时兜底规则带上_ipv6_通道() {
        assert_eq!(fallback_lanes_of(&[4, 5], Some(3), true), vec![0, 4, 5, 3]);
        assert_eq!(fallback_lanes_of(&[4, 5], Some(3), false), vec![0, 4, 5]);
        assert_eq!(fallback_lanes_of(&[], None, false), vec![0]);
    }

    /// 给了 `bind_v6` 就启用 IPv6 通道；不给就没有。
    #[tokio::test]
    async fn bind_v6_给了就启用_ipv6_通道() {
        if std::net::UdpSocket::bind("[::1]:0").is_err() {
            eprintln!("环境不支持 IPv6 回环，跳过");
            return;
        }
        let mut cfg = offline_cfg("node.a", vec!["127.0.0.1:45999".parse().unwrap()]);
        cfg.bind_v6 = Some("[::1]:0".parse().unwrap());
        let manager = Manager::start(cfg).await.unwrap();
        assert!(manager.board().v6_lane().is_some());

        let plain = Manager::start(offline_cfg(
            "node.b",
            vec!["127.0.0.1:45999".parse().unwrap()],
        ))
        .await
        .unwrap();
        assert!(plain.board().v6_lane().is_none());
    }

    /// 等到条件成立（最多 10 秒）。
    async fn wait_for(mut f: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    /// 探测包要交给「密钥能验签的那条链路」。
    ///
    /// 两条链路的对端在同一个 NAT 后（peer_ips 相同），
    /// 只有验签能把它们分开。
    #[test]
    fn route_probe_goes_to_the_link_whose_keys_verify() {
        let keys_a = probe::Keys {
            dialer: [1; 32],
            listener: [2; 32],
            generation: [3; 16],
            v6_round: [4; 16],
        };
        let keys_b = probe::Keys {
            dialer: [4; 32],
            listener: [5; 32],
            generation: [6; 16],
            v6_round: [7; 16],
        };
        let links = vec![
            verifier(keys_a, vec![], "203.0.113.1"),
            verifier(keys_b.clone(), vec![7], "203.0.113.1"),
        ];
        let data = signed_probe(&keys_b, probe::Sender::Listener);
        let from: SocketAddr = "203.0.113.1:4000".parse().unwrap();
        assert_eq!(route_probe(&links, 0, from, &data), Some(1));
        assert_eq!(
            route_probe(&links, 7, from, &data),
            Some(1),
            "7 号属于链路 B"
        );
        assert_eq!(
            route_probe(&links, 8, from, &data),
            None,
            "8 号不属于任何链路"
        );
        assert_eq!(route_probe(&links, 0, from, &[0u8; 80]), None, "验不过就丢");
        let other_ip: SocketAddr = "198.51.100.1:4000".parse().unwrap();
        assert_eq!(
            route_probe(&links, 0, other_ip, &data),
            None,
            "来源 IP 不在对端集合里"
        );
    }

    // ── 停机 ──────────────────────────────────────────────────────────────

    /// 停机之后：等待**立刻**返回错误、链路表清空、再停一次不 panic。
    #[tokio::test]
    async fn shutdown_makes_waiters_fail_and_clears_links() {
        let server = TestServer::start().await.unwrap();
        // 账号体系：两台设备 = 同一个账号下的两个设备（登录即绑定设备）
        let (_room, device_a, device_b) = two_devices(&server).await;
        let a = Manager::start(account_cfg(&device_a, &server))
            .await
            .unwrap();
        let b = Manager::start(account_cfg(&device_b, &server))
            .await
            .unwrap();
        // 账号体系：对端的 id 是**服务端下发的设备 id**（不是自己起的）
        let id_a = device_a.device_id.clone();
        let id_b = device_b.device_id.clone();

        // 先把链路建起来（走中继即可）
        tokio::time::timeout(Duration::from_secs(20), async {
            let (a_link, b_link) = tokio::join!(a.wait_link(&id_b), b.wait_link(&id_a));
            a_link.expect("A 应当看到 B 的链路");
            b_link.expect("B 应当看到 A 的链路");
        })
        .await
        .expect("20 秒内两端应当建好链路");
        assert!(!a.links().is_empty(), "停机前应当有链路");

        // 一个正在等着的人：停机后必须立刻拿到错误，不能一直挂着
        let waiter = {
            let a = a.clone();
            tokio::spawn(async move { a.wait_link("node.never").await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;

        a.shutdown().await;

        let result = tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("停机后等待必须立刻返回")
            .expect("等待任务不能 panic");
        let err = match result {
            Ok(_) => panic!("停机后等待必须返回错误"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("停机"),
            "错误信息要说清楚是停机了：{err}"
        );

        // 链路表清空：对端看不到我们了
        assert!(a.links().is_empty(), "停机后链路表必须清空");
        assert!(a.is_shutdown(), "停机后要报出停机状态");

        // 停机后再等：立刻报错（不能挂着）
        let err = match a.wait_any_link().await {
            Ok(_) => panic!("停机后不能等到链路"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("停机"),
            "错误信息要说清楚是停机了：{err}"
        );
        let err = match a.wait_link(&id_b).await {
            Ok(_) => panic!("停机后不能等到链路"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("停机"),
            "错误信息要说清楚是停机了：{err}"
        );

        // 幂等：再停一次不 panic，也不重复做事
        a.shutdown().await;
        a.shutdown().await;
        assert!(a.links().is_empty());

        // 对端那头：链路断了（对端那边不用等，链路层自己会收掉）
        drop(b);
    }

    /// 停机之后不再注册：房间里的幽灵成员没了。
    ///
    /// 停机要发一条注销给会合服务器；不然旧链路层会一直注册下去，
    /// 服务端房间里就会多出一个「幽灵」（对端也就连不上）。
    #[tokio::test]
    async fn shutdown_unregisters_from_the_rendezvous_server() {
        let server = TestServer::start().await.unwrap();
        // 账号体系：两台设备 = 同一个账号下的两个设备（登录即绑定设备）
        let (room, device_a, device_b) = two_devices(&server).await;
        let a = Manager::start(account_cfg(&device_a, &server))
            .await
            .unwrap();
        let b = Manager::start(account_cfg(&device_b, &server))
            .await
            .unwrap();

        // 等两个节点都注册上
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if server.directory().lock().await.member_count(&room) == 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("20 秒内两个节点应当都注册上");

        a.shutdown().await;

        // A 注销之后，服务端房间里只剩 B（幽灵成员没了）
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if server.directory().lock().await.member_count(&room) == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("10 秒内 A 应当从服务端的房间里消失");

        drop(b);
    }

    // ── 拨号：每一轮都要用最新的成员信息 ─────────────────────────────────

    /// 成员信息变了，拨号循环下一轮就要用新的目标。
    ///
    /// 回归的是「拨号循环把启动时的成员快照带进去算目标」那个坑：
    /// 对端换了公网映射 / 中继端口 / 候选之后，那条链路就再也建不起来
    /// （`reconcile` 看到「已经在拨号中」不会再起一个新的拨号循环）。
    #[tokio::test]
    async fn dial_loop_uses_the_latest_member_info() {
        let manager = Manager::start(offline_cfg(
            "node.a",
            vec!["127.0.0.1:45999".parse().unwrap()],
        ))
        .await
        .unwrap();

        // 记录每一轮拨号用的目标（不真的去连）
        let seen: Arc<Mutex<Vec<Vec<SocketAddr>>>> = Arc::new(Mutex::new(Vec::new()));
        let relay_ip: IpAddr = "203.0.113.9".parse().unwrap();
        {
            let seen = seen.clone();
            manager.set_dial_targets(Some(Arc::new(move |member: &Member| {
                let relay = member.relay_port.map(|p| SocketAddr::new(relay_ip, p));
                let targets = dial_targets_of(relay, member);
                seen.lock().unwrap().push(targets);
                Vec::new() // 不真的去连
            })));
        }

        let peer = "node.b";
        manager.upsert_member(member_of(
            peer,
            "198.51.100.1:4000",
            7001,
            &["10.0.0.5:9000"],
        ));
        // 不用等错峰延迟
        manager.first_dial_taken.store(true, Ordering::Relaxed);

        let handle = tokio::spawn({
            let manager = manager.clone();
            let peer = peer.to_string();
            async move { manager.dial_loop(peer).await }
        });

        // 第一轮：用的是刚写进成员表的信息
        assert!(
            wait_for(|| !seen.lock().unwrap().is_empty()).await,
            "拨号循环应当至少跑一轮"
        );
        let first = seen.lock().unwrap()[0].clone();
        assert!(
            first.contains(&"198.51.100.1:4000".parse().unwrap()),
            "第一轮要用当时的公网映射：{first:?}"
        );
        assert!(
            first.contains(&SocketAddr::new(relay_ip, 7001)),
            "第一轮要用当时的中继端口：{first:?}"
        );

        // 对端换了公网映射 / 中继端口 / 候选
        manager.upsert_member(member_of(
            peer,
            "198.51.100.9:4000",
            7002,
            &["10.0.0.6:9000"],
        ));

        // 下一轮必须用新的目标
        assert!(
            wait_for(|| seen.lock().unwrap().len() >= 2).await,
            "成员表变了之后，拨号循环应当再跑一轮"
        );
        let rounds = seen.lock().unwrap().clone();
        let second = &rounds[1];
        assert!(
            second.contains(&"198.51.100.9:4000".parse().unwrap()),
            "下一轮要用新的公网映射：{second:?}"
        );
        assert!(
            second.contains(&SocketAddr::new(relay_ip, 7002)),
            "下一轮要用新的中继端口：{second:?}"
        );
        assert!(
            second.contains(&"10.0.0.6:9000".parse().unwrap()),
            "下一轮要用新的候选：{second:?}"
        );
        assert!(
            !second.contains(&"198.51.100.1:4000".parse().unwrap()),
            "旧目标不该再出现：{second:?}"
        );

        handle.abort();
    }

    // ── 会合层：只信配置里的会合服务器 ────────────────────────────────────

    /// 来源不是配置服务器的 `/Y` / `/P`：一律丢弃，什么都不改。
    ///
    /// `/Y` 带着本机的公网映射和虚拟 IP，`/P` 带着对端的公网映射、
    /// 虚拟 IP、中继端口、候选、别名 —— 这些字段都会被直接当成事实用。
    #[tokio::test]
    async fn untrusted_you_and_peer_are_dropped() {
        let server: SocketAddr = "127.0.0.1:45999".parse().unwrap();
        let manager = Manager::start(offline_cfg("node.a", vec![server]))
            .await
            .unwrap();
        let mut rendezvous = test_rendezvous(&manager);
        let attacker: SocketAddr = "203.0.113.66:4000".parse().unwrap();

        // 伪造的 `/Y`：改本机的公网映射和虚拟 IP，
        // 再把攻击者的地址塞进会合地址表（之后每 500 ms 就把房间号发给它）。
        rendezvous.on_packet(proto::CtrlPacket {
            ctrl: Ctrl::You {
                public: "198.51.100.7:1234".parse().unwrap(),
                vip: Some(Ipv4Addr::new(100, 66, 9, 9)),
                extra: vec![attacker],
            },
            from: attacker,
        });

        assert!(
            manager.public().is_none(),
            "伪造的 /Y 不能改掉本机的公网映射"
        );
        assert!(manager.vip().is_none(), "伪造的 /Y 不能改掉本机的虚拟 IP");
        assert_eq!(
            rendezvous.servers,
            vec![server],
            "伪造的 /Y 不能往会合地址表里塞地址"
        );
        assert_eq!(manager.ctrl_stats().dropped_you, 1, "要计数");

        // 伪造的 `/P`：往成员表里塞一个假的对端
        rendezvous.on_packet(proto::CtrlPacket {
            ctrl: Ctrl::Peer {
                id: "node.evil".to_string(),
                vip: Some(Ipv4Addr::new(100, 66, 0, 7)),
                public: Some("198.51.100.8:4000".parse().unwrap()),
                candidates: vec!["10.0.0.9:9000".parse().unwrap()],
                flags: PeerFlags::default(),
                relay_port: Some(7013),
                alias: "假的".to_string(),
            },
            from: attacker,
        });

        assert!(manager.members().is_empty(), "伪造的 /P 不能进成员表");
        assert_eq!(manager.ctrl_stats().dropped_peer, 1, "要计数");
    }

    /// 来源是配置服务器的 `/Y` / `/P`：正常处理。
    #[tokio::test]
    async fn trusted_you_and_peer_are_accepted() {
        let server: SocketAddr = "127.0.0.1:45999".parse().unwrap();
        let manager = Manager::start(offline_cfg("node.a", vec![server]))
            .await
            .unwrap();
        let mut rendezvous = test_rendezvous(&manager);

        rendezvous.on_packet(proto::CtrlPacket {
            ctrl: Ctrl::You {
                public: "198.51.100.7:1234".parse().unwrap(),
                vip: Some(Ipv4Addr::new(100, 66, 0, 1)),
                extra: vec![],
            },
            from: server,
        });
        assert_eq!(
            manager.public(),
            Some("198.51.100.7:1234".parse().unwrap()),
            "可信服务器的 /Y 要照收"
        );
        assert_eq!(
            manager.vip(),
            Some(Ipv4Addr::new(100, 66, 0, 1)),
            "可信服务器的 /Y 要照收"
        );
        assert_eq!(manager.ctrl_stats().dropped_you, 0);

        rendezvous.on_packet(proto::CtrlPacket {
            ctrl: Ctrl::Peer {
                id: "node.b".to_string(),
                vip: Some(Ipv4Addr::new(100, 66, 0, 2)),
                public: Some("198.51.100.8:4000".parse().unwrap()),
                candidates: vec!["10.0.0.8:9000".parse().unwrap()],
                flags: PeerFlags::default(),
                relay_port: Some(7011),
                alias: "对端 b".to_string(),
            },
            from: server,
        });
        let members = manager.members();
        assert_eq!(members.len(), 1, "可信服务器的 /P 要进成员表");
        let member = &members[0];
        assert_eq!(member.id, "node.b");
        assert_eq!(member.public, Some("198.51.100.8:4000".parse().unwrap()));
        assert_eq!(member.relay_port, Some(7011));
        assert_eq!(member.vip, Some(Ipv4Addr::new(100, 66, 0, 2)));
        assert_eq!(manager.ctrl_stats().dropped_peer, 0);
    }

    /// 映射**没变**时也要刷新 NAT 画像样本。
    ///
    /// 以前只在「映射变了」的时候刷新 —— 而锥形 NAT 的映射**永远不变**，
    /// 样本一发出来就是十几秒前的；样本 15 秒后过期 →
    /// `classify` 只能给出「未知」→ 两端都退化成普通打洞
    /// （对面那台是对称 NAT 时，直连永远打不通）。
    #[tokio::test]
    async fn 映射没变时也刷新_nat_画像() {
        let server_a: SocketAddr = "127.0.0.1:45999".parse().unwrap();
        let server_b: SocketAddr = "127.0.0.1:45998".parse().unwrap();
        let manager = Manager::start(offline_cfg("node.a", vec![server_a, server_b]))
            .await
            .unwrap();
        let mut rendezvous = test_rendezvous(&manager);
        let profile = manager.profile_rx.clone();

        // 两个会合地址看到**同一个**映射（锥形 NAT）。
        let you = |public: &str, from: SocketAddr| proto::CtrlPacket {
            ctrl: Ctrl::You {
                public: public.parse().unwrap(),
                vip: Some(Ipv4Addr::new(100, 66, 0, 1)),
                extra: vec![],
            },
            from,
        };
        rendezvous.on_packet(you("198.51.100.7:1111", server_a));
        rendezvous.on_packet(you("198.51.100.7:1111", server_b));

        let samples = profile.borrow().clone();
        assert_eq!(samples.len(), 2, "两个目的地各一条样本");
        let first_at = samples[0].sample.at;
        assert!(samples[0].seq < samples[1].seq, "分配先后要记下来");
        assert_eq!(
            stun::classify(&nat::samples_of(&samples), Instant::now(), stun::MAX_AGE),
            stun::MappingBehavior::Stable,
            "两个目的地看到同一个映射 → 锥形"
        );

        // 映射**没变**，再来一次 /Y（客户端每 500 ms 注册一次）。
        // 先让时钟走一下：连续两次取时间可能落在同一个刻度上。
        tokio::time::sleep(Duration::from_millis(5)).await;
        rendezvous.on_packet(you("198.51.100.7:1111", server_a));
        let refreshed = profile.borrow().clone();
        assert_eq!(refreshed.len(), 2);
        assert!(
            refreshed[0].sample.at > first_at,
            "画像要刷新：锥形 NAT 的映射不变，样本不刷新就会过期成「未知」"
        );
        assert_eq!(
            stun::classify(&nat::samples_of(&refreshed), Instant::now(), stun::MAX_AGE),
            stun::MappingBehavior::Stable,
            "刷新后仍然判得出 NAT 行为"
        );
    }

    /// `/Y` 里的额外会合端口：只接受「已知会合服务器地址组」里的。
    ///
    /// `servers` 里的每个地址都是「每 500 ms 往那儿发一次房间号」的信任，
    /// 让报文随便往里塞地址 = 把房间号送出去。
    #[tokio::test]
    async fn you_extra_ports_are_whitelisted() {
        let server: SocketAddr = "127.0.0.1:45999".parse().unwrap();
        let manager = Manager::start(offline_cfg("node.a", vec![server]))
            .await
            .unwrap();
        let mut rendezvous = test_rendezvous(&manager);

        // 同一个会合服务器的另一个端口：收下（NAT 画像要用）
        rendezvous.on_packet(proto::CtrlPacket {
            ctrl: Ctrl::You {
                public: "198.51.100.7:1234".parse().unwrap(),
                vip: None,
                extra: vec!["127.0.0.1:46000".parse().unwrap()],
            },
            from: server,
        });
        assert_eq!(
            rendezvous.servers,
            vec![server, "127.0.0.1:46000".parse().unwrap()],
            "同一个服务器的其它端口要收下"
        );

        // 别的地址：不信
        rendezvous.on_packet(proto::CtrlPacket {
            ctrl: Ctrl::You {
                public: "198.51.100.7:1234".parse().unwrap(),
                vip: None,
                extra: vec!["203.0.113.66:4000".parse().unwrap()],
            },
            from: server,
        });
        assert_eq!(
            rendezvous.servers.len(),
            2,
            "不在已知服务器地址组里的端口不能进来：{:?}",
            rendezvous.servers
        );
        assert_eq!(
            manager.ctrl_stats().rejected_extra_ports,
            1,
            "被拒的端口要计数"
        );
    }

    /// `/LK`（中继就绪）：处理掉 + 记日志；来源不对的丢掉。
    ///
    /// 协议里保留它、服务端继续发，客户端这里消费掉并计数 ——
    /// 不动协议格式，也就不会和服务端脱节。
    #[tokio::test]
    async fn relay_ready_is_counted_and_source_checked() {
        let mut cfg = offline_cfg("node.a", vec!["127.0.0.1:45999".parse().unwrap()]);
        cfg.relay = Some("127.0.0.1:7011".parse().unwrap());
        let manager = Manager::start(cfg).await.unwrap();
        let mut rendezvous = test_rendezvous(&manager);

        rendezvous.on_packet(proto::CtrlPacket {
            ctrl: Ctrl::RelayReady,
            from: "127.0.0.1:7013".parse().unwrap(),
        });
        assert_eq!(manager.ctrl_stats().relay_ready, 1);
        assert_eq!(manager.ctrl_stats().dropped_relay_ready, 0);

        rendezvous.on_packet(proto::CtrlPacket {
            ctrl: Ctrl::RelayReady,
            from: "203.0.113.66:4000".parse().unwrap(),
        });
        assert_eq!(manager.ctrl_stats().relay_ready, 1);
        assert_eq!(
            manager.ctrl_stats().dropped_relay_ready,
            1,
            "不是配置的中继地址发来的要丢掉"
        );
    }
}
