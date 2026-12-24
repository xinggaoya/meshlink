//! 多通道 UDP 交换板：QUIC 眼里的「一个 socket」，底下其实是好几条 UDP 通道。
//!
//! 为什么需要它：NAT 映射绑定在本地端口上，池式打洞要到**命中之后**才知道
//! 哪个端口是通的。而这时 QUIC 连接早就建好了（先经中继连上的）。
//! 与其重建连接，不如让同一个连接换一条路走：
//!
//! * **发包**：查路由表，决定这个包从哪条通道发出、发往哪里；
//! * **收包**：所有通道收到的 QUIC 包都交给同一个 QUIC 端点。
//!
//! 通道编号从 0 开始，0 号是主通道（打洞、会合、QUIC 都从它开始），
//! 其余是池式打洞时开的「备用通道」，命中后才启用（[`Switchboard::arm_lanes`]）。
//!
//! ## 路径切换是怎么做到「不惊动 QUIC」的
//!
//! QUIC 只允许**服务端**跟随对端换地址；拨号端收到「对端换了地址」的包会直接丢弃，
//! 而服务端的迁移又要靠拨号端回应路径验证 —— 拨号端不回应，迁移永远验证不过。
//! 所以**两端都由交换板做地址翻译**，各自的 QUIC 从头到尾都以为在跟中继说话：
//!
//! * 发包：发往「中继地址」的包改从直连通道发给对端的直连地址（[`Switchboard::set_route`]）；
//! * 收包：对端直连地址发来的包改写成「从中继来」（[`Switchboard::add_rewrite`]）。
//!
//! **两端都要改道**：只给拨号端改的话，接听端的回程还发往中继 ——
//! 去程直连、回程绕中继，界面显示直连，延迟却一点没降。
//!
//! ## 改写是「精确」的：按 (通道, 来源地址) 匹配
//!
//! 入站改写表 `rewrites` 的键是 `(通道号, 实际来源地址)`，值是冒充的源地址（别名）。
//! 只有两个维度都对上才改写：
//!
//! * **通道要对**：直连的两端可能落在不同通道上（锚点从它撞上的那条通道切，
//!   池从它自己撞上的那条通道切），按通道分别登记才不会互相跎脚。
//! * **来源地址要对**：命中地址是「打洞探测拿到的那个地址」。不能拿对端上报的
//!   候选集合去匹配——直连之后来源是对称 NAT 给备用通道分配的端口，从不在候选里。
//!
//! 之所以不再有「整板一律改写」的开关：那条规则会让链路 A 切直连时把链路 B 的包
//! 一起改掉，多 peer 时必然出错。
//!
//! ## 窄兜底：精确改写对不上时怎么办
//!
//! 精确改写只认「打洞探测拿到的那个命中地址」。但对端直连之后**实际发包的地址**
//! 可能 ≠ 命中地址：对称 NAT 给备用通道分配的端口从不在候选集合里，
//! 于是切过去之后入站包对不上改写表，QUIC 把它们当陌生地址丢掉——
//! 表现是「路径切换成功、验证也过了，之后连接却卡死」。
//!
//! 所以留了一条**窄兜底**（[`Switchboard::add_rewrite_fallback`]）：
//!
//! * 规则是**按链路**登记的：带着这条链路的别名、对端 IP 白名单、这条链路的通道集合；
//! * 命中条件：包来自白名单里的 IP、且落在本链路的通道上；
//! * **有歧义就放弃**：同一个 IP 被两条链路共用时，两条规则都会命中 → 谁的包都不改。
//!   宁可卡住，也不能把包改给错的对象（那会把另一条连接打坏）。

//! ## 通道有两族：IPv4 的 0 号主通道，和一条常驻的 IPv6 通道
//!
//! 0 号主通道是**纯 IPv4** 的（不能绑 `[::]`：quinn 会把 IPv4 全部映射成
//! `::ffff:`，所有地址精确比较都会失配）。IPv6 直连走**另一条**通道
//! （[`Switchboard::enable_ipv6`]），它只收 IPv6（`IPV6_V6ONLY`）、
//! **常驻**（不占备用通道的名额、也关不掉）。
//!
//! 两族的地址不能混：IPv4 通道发不出 IPv6，IPv6 通道发不出 IPv4
//! （[`Switchboard::try_send_to`] 里有地址族守卫）。

use std::collections::HashMap;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};

// fd hook 只在 Unix 上有（安卓要用）：Windows 没有 `RawFd` 这套。
#[cfg(unix)]
use std::os::unix::io::{AsRawFd, RawFd};

use quinn_udp::{EcnCodepoint, RecvMeta, Transmit, UdpSocketState};
use tokio::io::Interest;
use tokio::net::UdpSocket as TokioUdpSocket;
use tokio::sync::mpsc;

use crate::link::probe;
use crate::proto::{self, CtrlPacket};
use crate::stun;

/// 交给 QUIC 的收包队列容量（按包数）。满了就丢，等同于网卡缓冲区溢出，QUIC 会重传。
const QUIC_QUEUE: usize = 4096;
/// **没武装**的通道的接收缓冲区：会合 / 探测 / STUN 报文都在这儿以内。
///
/// **为什么 unarmed 通道用小缓冲**：池式打洞一次开 128 条备用通道，
/// 每条都按 GRO 上限开 64 KiB 就是 8 MiB —— 安卓吃不消。
/// 备用通道在武装之前只走几十字节的探测包，用不着大缓冲。
const SMALL_BUF_LEN: usize = 2048;
/// **武装**（承载 QUIC）的通道的接收缓冲区：按内核的 GRO 能力定容，
/// 见 [`recv_buf_len`]。
/// 一个交换板最多开多少条通道（**含 0 号主通道**）。
///
/// 为什么要有全板上限：池式打洞会一口气保留上百条备用通道，乘以链路数，
/// 安卓那点文件描述符根本不够用。开多了直接报错，不要默默把包丢掉。
pub const MAX_LANES: usize = 512;

/// 一条 UDP 通道：一个本地端口。
struct Lane {
    io: Arc<TokioUdpSocket>,
    state: Arc<UdpSocketState>,
    /// 是否承载 QUIC。备用通道打洞命中前，到它的 QUIC 包一律丢弃。
    armed: Arc<AtomicBool>,
    reader: tokio::task::AbortHandle,
    /// **不占通道配额**（IPv6 通道）：它是常驻的，不能因为备用通道开满了而被拒。
    free: bool,
    /// 这条通道是 IPv6 的（地址族守卫用；不用查系统调用）。
    is_v6: bool,
}

/// 窄兜底规则：`(别名, 对端 IP 白名单, 生效的通道)`。
///
/// 精确改写对不上时的最后一层保险，**只作用于登记它的那条链路**。
#[derive(Debug, Clone)]
struct Fallback {
    /// 这条链路的别名（QUIC 眼里的对端地址）。
    alias: SocketAddr,
    /// 对端的 IP 白名单：只有这些 IP 上的包才归这条链路管。
    ips: Vec<IpAddr>,
    /// 生效的通道号（这条链路自己的通道，含 0 号主通道）。
    lanes: Vec<usize>,
    /// 对端 IPv6 地址的 **/64 前缀**。
    ///
    /// 为什么需要它：IPv4 的窄兜底靠「IP 白名单」就够（源地址的**端口**会变，IP 不变）。
    /// IPv6 不行 —— 运营商给的临时地址（privacy address）过一阵就换一个，
    /// 源 IP 换了白名单就失效。所以 IPv6 认的是 /64 前缀：
    /// 前缀不变就一直认。
    v6_prefixes: Vec<Ipv6Addr>,
}

impl Fallback {
    /// 这个来源 IP 归这条链路管吗？
    ///
    /// IPv4 看 IP 白名单；IPv6 看白名单**或** /64 前缀
    /// （临时地址会换，前缀不会）。
    fn claims(&self, ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(_) => self.ips.contains(&ip),
            IpAddr::V6(v6) => self.ips.contains(&ip) || self.v6_prefixes.contains(&v6_prefix64(v6)),
        }
    }
}

/// 一个包的下一跳：从 `lane` 号通道发给 `to`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Hop {
    lane: usize,
    to: SocketAddr,
}

/// 「新建 socket 时要跑的钩子」的类型：拿到 socket 的 fd，返回「要不要用它」。
///
/// 安卓上这是 `VpnService.protect(fd)`：meshlink 自己的 UDP socket 不保护的话，
/// 发出去的包会被自己的虚拟网卡绕回来（自己吃自己）。
#[cfg(unix)]
pub type FdHook = Arc<dyn Fn(RawFd) -> bool + Send + Sync>;

/// 各类入包的投递口。
#[derive(Clone)]
struct Feeds {
    ctrl: mpsc::Sender<CtrlPacket>,
    probe: mpsc::Sender<ProbeDatagram>,
    stun: mpsc::Sender<StunReply>,
    quic: mpsc::Sender<QuicDatagram>,
}

/// 交给 QUIC 的一个数据报。
struct QuicDatagram {
    lane: usize,
    addr: SocketAddr,
    dst_ip: Option<IpAddr>,
    ecn: Option<EcnCodepoint>,
    data: Vec<u8>,
}

/// 某条通道上收到的一个探测报文。
#[derive(Debug, Clone)]
pub struct ProbeDatagram {
    /// 从哪条通道收到的。
    pub lane: usize,
    /// 对端地址。
    pub from: SocketAddr,
    /// 原始报文（80 字节）。
    pub data: Vec<u8>,
}

/// STUN 服务器的一次回答。
#[derive(Debug, Clone, Copy)]
pub struct StunReply {
    pub txid: [u8; 12],
    pub server: SocketAddr,
    pub mapped: SocketAddr,
}

/// 各类入包的接收端，交给对应的处理者。
pub struct Inbox {
    /// 会合 / 常规打洞报文（`/Y` `/P` `/PP` `/PA` …）。
    pub ctrl: mpsc::Receiver<CtrlPacket>,
    /// 池式打洞的探测报文。
    pub probe: mpsc::Receiver<ProbeDatagram>,
    /// STUN 响应。
    pub stun: mpsc::Receiver<StunReply>,
}

/// 交换板。
pub struct Switchboard {
    lanes: RwLock<Vec<Option<Lane>>>,
    /// 发包路由：`quinn 想发往的地址` → 实际的下一跳。
    routes: RwLock<HashMap<SocketAddr, Hop>>,
    /// 收包改写：`(通道, 实际源地址)` → 交给 QUIC 时冒充的源地址。
    ///
    /// 键必须两个维度都对上才改写（见模块注释）。
    rewrites: RwLock<HashMap<(usize, SocketAddr), SocketAddr>>,
    /// 窄兜底规则：精确改写对不上时按「链路自己的 IP 白名单 + 通道」找。
    fallbacks: RwLock<Vec<Fallback>>,
    feeds: Feeds,
    quic_rx: Mutex<mpsc::Receiver<QuicDatagram>>,
    bind_ip: IpAddr,
    /// 通道数上限（含 0 号主通道）。
    max_lanes: usize,
    /// IPv6 通道的编号（没开就是 `None`）。
    ///
    /// 这条通道是**常驻**的：它不占备用通道的名额，也关不掉。
    v6_lane: RwLock<Option<usize>>,
    /// 新建 socket 时要跑的钩子（Unix only；安卓用它做 `protect(fd)`）。
    #[cfg(unix)]
    fd_hook: RwLock<Option<FdHook>>,
}

impl std::fmt::Debug for Switchboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Switchboard")
            .field("lanes", &self.lanes.read().map(|l| l.len()).unwrap_or(0))
            .finish()
    }
}

impl Switchboard {
    /// 绑定主通道。
    pub fn bind(addr: SocketAddr) -> io::Result<(Arc<Self>, Inbox)> {
        Self::bind_with(addr, MAX_LANES)
    }

    /// 绑定主通道，并指定这个交换板最多能开多少条通道（**含 0 号主通道**）。
    pub fn bind_with(addr: SocketAddr, max_lanes: usize) -> io::Result<(Arc<Self>, Inbox)> {
        let (ctrl_tx, ctrl_rx) = mpsc::channel(256);
        let (probe_tx, probe_rx) = mpsc::channel(1024);
        let (stun_tx, stun_rx) = mpsc::channel(64);
        let (quic_tx, quic_rx) = mpsc::channel(QUIC_QUEUE);
        let board = Arc::new(Switchboard {
            lanes: RwLock::new(Vec::new()),
            routes: RwLock::new(HashMap::new()),
            rewrites: RwLock::new(HashMap::new()),
            fallbacks: RwLock::new(Vec::new()),
            feeds: Feeds {
                ctrl: ctrl_tx,
                probe: probe_tx,
                stun: stun_tx,
                quic: quic_tx,
            },
            quic_rx: Mutex::new(quic_rx),
            bind_ip: addr.ip(),
            max_lanes,
            v6_lane: RwLock::new(None),
            #[cfg(unix)]
            fd_hook: RwLock::new(None),
        });
        // 主通道不算在上限里：它是这个交换板存在的理由
        board.open_bound(addr, true)?;
        Ok((
            board,
            Inbox {
                ctrl: ctrl_rx,
                probe: probe_rx,
                stun: stun_rx,
            },
        ))
    }

    /// 主通道的本地地址。
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.lane_addr(0)
            .ok_or_else(|| io::Error::other("主通道不存在"))
    }

    /// 某条通道的本地地址。
    pub fn lane_addr(&self, idx: usize) -> Option<SocketAddr> {
        let lanes = self.lanes.read().unwrap();
        lanes.get(idx)?.as_ref()?.io.local_addr().ok()
    }

    /// 通道槽位总数（**含 0 号主通道**；已关掉的通道仍占编号）。
    ///
    /// 通道号的上限就是它减一，所以 `0..lane_count()` 盖住了所有可能的通道号。
    pub fn lane_count(&self) -> usize {
        self.lanes.read().unwrap().len()
    }

    /// **还能开几条通道**（按上限算）。
    ///
    /// 只数「占名额」的通道：0 号主通道照旧占一个（它也是通道），
    /// IPv6 通道不占（常驻，不能因为备用通道开满了而被拒），
    /// 已关掉的通道（`free`）也不占。
    ///
    /// 用来**按链路收窄通道上限**（见 `link/upgrade.rs` 的 `narrow_budget`）：
    /// 板是全设备共享的，一条链路不能把别人的额度抢光。
    pub fn remaining_lanes(&self) -> usize {
        let lanes = self.lanes.read().unwrap();
        let open = lanes
            .iter()
            .filter(|lane| lane.as_ref().is_some_and(|lane| !lane.free))
            .count();
        self.max_lanes.saturating_sub(open)
    }

    /// 开一条备用通道（随机端口，和主通道绑在同一个本地 IP 上）。返回通道编号。
    ///
    /// 已开通道数（含 0 号主通道）达到上限时直接报错。
    pub fn open_lane(&self) -> io::Result<usize> {
        self.open_bound(SocketAddr::new(self.bind_ip, 0), false)
    }

    /// 开一条 **IPv6 通道**（常驻）。返回通道编号。
    ///
    /// * 这条通道**只收 IPv6**（`IPV6_V6ONLY`）：0 号主通道是纯 IPv4 的，
    ///   双栈 socket 会把 IPv4 也收进来，地址族判断就失灵了；
    /// * 它**不占**备用通道的名额，也**关不掉**（[`Self::close_lanes`] 会跳过它）；
    /// * 只能开一条：重复调用返回同一个通道号。
    pub fn enable_ipv6(&self, bind: SocketAddr) -> io::Result<usize> {
        if let Some(lane) = self.v6_lane() {
            return Ok(lane);
        }
        if !bind.is_ipv6() {
            return Err(io::Error::other("IPv6 通道必须绑 IPv6 地址"));
        }
        let socket = socket2::Socket::new(
            socket2::Domain::IPV6,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )?;
        socket.set_only_v6(true)?;
        socket.bind(&bind.into())?;
        socket.set_nonblocking(true)?;
        let std_sock: std::net::UdpSocket = socket.into();
        // 初始不武装：IPv6 通道只有在切换到 IPv6 直连时才承载 QUIC。
        let lane = self.open_socket(std_sock, false, true)?;
        *self.v6_lane.write().unwrap() = Some(lane);
        Ok(lane)
    }

    /// IPv6 通道的编号（没开就是 `None`）。
    pub fn v6_lane(&self) -> Option<usize> {
        *self.v6_lane.read().unwrap()
    }

    /// IPv6 通道的本地地址（没开就是 `None`）。
    pub fn v6_addr(&self) -> Option<SocketAddr> {
        let lane = self.v6_lane()?;
        self.lane_addr(lane)
    }

    /// 某条通道是不是承载 QUIC。
    pub fn is_armed(&self, idx: usize) -> bool {
        self.armed_flag(idx)
            .is_some_and(|armed| armed.load(Ordering::Relaxed))
    }

    fn open_bound(&self, addr: SocketAddr, armed: bool) -> io::Result<usize> {
        let std_sock = std::net::UdpSocket::bind(addr)?;
        self.open_socket(std_sock, armed, false)
    }

    /// 用一个现成的 socket 开一条通道。
    ///
    /// * `armed`：这条通道是否一开始就承载 QUIC；
    /// * `free`：是否**不占**通道配额（IPv6 通道）。
    fn open_socket(
        &self,
        std_sock: std::net::UdpSocket,
        armed: bool,
        free: bool,
    ) -> io::Result<usize> {
        // **钩子要在 socket **刚建出来**的时候跑**：安卓的 `protect(fd)` 必须赶在
        // 第一次发包之前，不然包会被自己的 TUN 绕回去。
        //
        // **必须在写锁外面跑**（2026-11-26 修的真 bug）：
        // 安卓的 `protect(fd)` 是**跨线程的 JNI 调用**（要调到 Kotlin 那边），
        // 一次要几毫秒。池式打洞一口气开 128 条通道 → 写锁被占住几百毫秒到几秒
        // ⇒ **整块板**（所有链路的收发）都卡住 → 直接错过打洞窗口。
        //
        // 钩子被拒（返回 false）时这条通道作废：这时**还没占坑**，配额不受影响。
        #[cfg(unix)]
        self.run_fd_hook(&std_sock)?;
        let is_v6 = std_sock
            .local_addr()
            .map(|addr| addr.is_ipv6())
            .unwrap_or(false);
        // UdpSocketState::new 内部会把 socket 设成非阻塞，并关掉 Windows 的「端口不可达」上报
        let state = Arc::new(UdpSocketState::new((&std_sock).into())?);
        let io = Arc::new(TokioUdpSocket::from_std(std_sock)?);

        // 整个「查上限 + 占坑」过程都在写锁里：并发的 open_lane 也不能突破上限
        let mut lanes = self.lanes.write().unwrap();
        // 配额只算「占名额」的通道：0 号主通道照旧占一个（今天就是这样），
        // IPv6 通道不占（它是常驻的，不能因为备用通道开满了而被拒）。
        let open = lanes
            .iter()
            .filter(|lane| lane.as_ref().is_some_and(|lane| !lane.free))
            .count();
        // 主通道本身不算在上限里（它是交换板存在的理由），
        // 所以第一次开通道——也就是开主通道——不受上限约束。
        let main_alive = lanes.first().is_some_and(|lane| lane.is_some());
        if main_alive && open >= self.max_lanes {
            return Err(io::Error::other("通道数达到上限"));
        }
        // 复用已关闭的槽位，保证已有的通道编号不变
        let slot = lanes
            .iter()
            .position(|lane| lane.is_none())
            .unwrap_or(lanes.len());
        let armed = Arc::new(AtomicBool::new(armed));
        // 收包循环必须知道自己是谁：探测包和 QUIC 包都要带上通道编号上报
        let reader = tokio::spawn(read_lane(
            slot,
            self.feeds.clone(),
            io.clone(),
            state.clone(),
            armed.clone(),
        ))
        .abort_handle();
        let lane = Lane {
            io,
            state,
            armed,
            reader,
            free,
            is_v6,
        };
        if slot == lanes.len() {
            lanes.push(Some(lane));
        } else {
            lanes[slot] = Some(lane);
        }
        Ok(slot)
    }

    /// 挂一个「新建 socket 时要跑」的钩子（Unix only）。
    ///
    /// 安卓上**必须**用：meshlink 自己的 UDP socket 不调 `VpnService.protect(fd)`
    /// 的话，发出去的包会被自己的虚拟网卡绕回来（自己吃自己，链路根本建不起来）。
    ///
    /// * 钩子对**每个新 socket**（每条通道）调用一次；
    /// * 钩子返回 `false` → 当这条通道建不起来（记日志、跳过该通道）。
    ///
    /// **已建好的通道也会补跑一遍**：主通道（0 号）是 [`Switchboard::bind`] 时就建好的，
    /// 那时还没有钩子；不补跑的话主通道就永远没被保护。
    /// 主通道被钩子拒绝时只能记日志（它是这个交换板存在的理由，拆不掉），
    /// 调用方（安卓端）自己在钩子里记下失败并报错。
    #[cfg(unix)]
    pub fn set_fd_hook(&self, hook: FdHook) {
        {
            let mut slot = self.fd_hook.write().unwrap();
            *slot = Some(hook.clone());
        }
        // 补跑：已经开好的通道（主通道 0 号）也要过一遍钩子。
        let lanes = self.lanes.read().unwrap();
        for lane in lanes.iter().flatten() {
            let fd = lane.io.as_raw_fd();
            if !hook(fd) {
                tracing::error!(
                    "fd hook 拒绝了已建好的通道（fd={fd}）：这条链路可能走不通 \
                     （安卓上通常是 protect() 失败）"
                );
            }
        }
    }

    /// 让钩子过一遍这个 socket；钩子拒绝就当这条通道建不起来。
    #[cfg(unix)]
    fn run_fd_hook(&self, sock: &std::net::UdpSocket) -> io::Result<()> {
        let hook = self.fd_hook.read().unwrap().clone();
        let Some(hook) = hook else {
            return Ok(());
        };
        let fd = sock.as_raw_fd();
        if hook(fd) {
            Ok(())
        } else {
            tracing::warn!("fd hook 拒绝了新建的 socket（fd={fd}），这条通道作废");
            Err(io::Error::other("socket 被 fd hook 拒绝"))
        }
    }

    /// **补跑一遍钩子**（对所有已建好的通道）。
    ///
    /// ## 为什么需要它（2026-11-26 修的真 bug）
    ///
    /// 安卓上 `protect(fd)` 要绕开**已经建好的虚拟网卡**。
    /// 主通道（0 号）是在**建网卡之前**建好的 —— 那时 TUN 还不存在，
    /// `protect(fd)` 会失败（系统里没有 TUN 可绕）⇒ 主通道一直没被保护
    /// ⇒ meshlink 自己的包被自己的虚拟网卡绕回来（自吃自），
    /// **链路根本建不起来**（界面显示「已入网」但数据不通）。
    ///
    /// 虚拟网卡建好之后补跑一次就对了。
    ///
    /// **不占写锁**：钩子可能是跨线程的 JNI 调用（安卓上要几毫秒），
    /// 拿着写锁跑会把**整块板**卡住（所有链路的收发都停）。
    #[cfg(unix)]
    pub fn reprotect_all(&self) {
        let Some(hook) = self.fd_hook.read().unwrap().clone() else {
            return;
        };
        let lanes = self.lanes.read().unwrap();
        for lane in lanes.iter().flatten() {
            let fd = lane.io.as_raw_fd();
            if !hook(fd) {
                tracing::warn!("补跑 protect 失败（fd={fd}）：这条通道可能走不通");
            }
        }
    }

    /// 让这几条通道开始承载 QUIC。
    ///
    /// 直连的两端可能落在不同通道上：池式打洞里，锚点是从「它撞上的那条通道」
    /// 切的，池是从「它自己撞上的那条通道」切的——两条不同的通道。
    /// 只武装一条的话，对端发来的 QUIC 包会被丢掉，
    /// 表现就是切过去之后连接卡死、验证超时。
    ///
    /// 主通道也可以在列（它本来就武装着）。
    pub fn arm_lanes(&self, lanes: &[usize]) {
        for idx in lanes {
            if let Some(armed) = self.armed_flag(*idx) {
                armed.store(true, Ordering::Relaxed);
            }
        }
    }

    /// 让这几条通道不再承载 QUIC（退回中继时用）。
    ///
    /// **主通道永远不受影响**：中继路径就靠它。
    pub fn disarm_lanes(&self, lanes: &[usize]) {
        for idx in lanes {
            if *idx == 0 {
                continue;
            }
            if let Some(armed) = self.armed_flag(*idx) {
                armed.store(false, Ordering::Relaxed);
            }
        }
    }

    /// 关掉这几条通道。
    ///
    /// **主通道与 IPv6 通道永远关不掉**：主通道承载着中继路径；
    /// IPv6 通道是常驻的（它不占配额，也就不能被回收）。
    /// 关掉的通道，它的入站改写也一起作废——槽位会被复用。
    pub fn close_lanes(&self, lanes: &[usize]) {
        let v6 = self.v6_lane();
        for idx in lanes {
            if *idx == 0 {
                continue;
            }
            if Some(*idx) == v6 {
                continue;
            }
            let mut board_lanes = self.lanes.write().unwrap();
            if let Some(lane) = board_lanes.get_mut(*idx).and_then(Option::take) {
                lane.reader.abort();
                drop(lane);
            }
            drop(board_lanes);
            self.rewrites
                .write()
                .unwrap()
                .retain(|(lane, _), _| *lane != *idx);
        }
    }

    /// 某条通道的「承载 QUIC」开关。
    fn armed_flag(&self, idx: usize) -> Option<Arc<AtomicBool>> {
        self.lanes
            .read()
            .unwrap()
            .get(idx)?
            .as_ref()
            .map(|lane| lane.armed.clone())
    }

    /// 某个目的地址的下一跳；没有专门的路由就是 `(0 号通道, 原地址)`。
    pub fn hop_for(&self, dest: SocketAddr) -> (usize, SocketAddr) {
        match self.routes.read().unwrap().get(&dest) {
            Some(hop) => (hop.lane, hop.to),
            None => (0, dest),
        }
    }

    /// 计算交给 QUIC 的源地址：必要时改写成中继地址。
    ///
    /// 先认精确改写：`(通道号, 实际来源地址)` 两个维度都要对上。
    /// 对不上再走**窄兜底**（见模块注释）：只有唯一一条链路认领这个包时才改。
    /// 两条链路都认领（有歧义）就原样交给 QUIC——
    /// 宁可让 quinn 丢包，也不能把别的连接的包改错。
    pub(crate) fn rewrite_addr(&self, lane: usize, addr: SocketAddr) -> SocketAddr {
        if let Some(alias) = self.rewrites.read().unwrap().get(&(lane, addr)).copied() {
            return alias;
        }
        let fallbacks = self.fallbacks.read().unwrap();
        let mut hit: Option<SocketAddr> = None;
        for rule in fallbacks.iter() {
            if !rule.lanes.contains(&lane) {
                continue;
            }
            if !rule.claims(addr.ip()) {
                continue;
            }
            if hit.is_some() {
                // 两条链路都认领这个 IP：有歧义，宁可不改
                return addr;
            }
            hit = Some(rule.alias);
        }
        hit.unwrap_or(addr)
    }

    /// 登记一条**窄兜底**规则：精确改写对不上时，这条链路的包怎么算。
    ///
    /// * `alias`：这条链路的别名（QUIC 眼里的对端地址）；
    /// * `ips`：对端的 IP 白名单（只有这些 IP 上的包归这条链路）；
    /// * `lanes`：这条链路自己的通道号（含 0 号主通道）。
    ///
    /// 同一个 IP 被两条链路共用时，两条规则都会命中 → **放弃改写**：
    /// 宁可让这条链路卡住，也不能把包改给错的对象。
    pub fn add_rewrite_fallback(&self, alias: SocketAddr, ips: Vec<IpAddr>, lanes: Vec<usize>) {
        let mut fallbacks = self.fallbacks.write().unwrap();
        fallbacks.retain(|rule| rule.alias != alias);
        // IPv6 的白名单要按 /64 存：临时地址会换，/64 不换。
        let v6_prefixes = ips
            .iter()
            .filter_map(|ip| match ip {
                IpAddr::V6(v6) => Some(v6_prefix64(*v6)),
                IpAddr::V4(_) => None,
            })
            .collect();
        fallbacks.push(Fallback {
            alias,
            ips,
            lanes,
            v6_prefixes,
        });
    }

    /// 撤掉某条链路的窄兜底规则（退回中继时用）。
    pub fn clear_rewrite_fallback(&self, alias: SocketAddr) {
        self.fallbacks
            .write()
            .unwrap()
            .retain(|rule| rule.alias != alias);
    }

    /// 登记一条入站改写：从 `lane` 号通道、来源地址是 `from` 的包，
    /// 交给 QUIC 时冒充成 `alias`。
    ///
    /// `from` 必须是「打洞探测拿到的那个地址」，不能拿对端上报的候选集合去猜：
    /// 直连之后来源是对称 NAT 给备用通道分配的端口，从不在候选里。
    pub fn add_rewrite(&self, lane: usize, from: SocketAddr, alias: SocketAddr) {
        self.rewrites.write().unwrap().insert((lane, from), alias);
        // 命中地址的 /64 也进窄兜底：IPv6 的源端口会变，但 /64 不变。
        if let IpAddr::V6(v6) = from.ip() {
            let prefix = v6_prefix64(v6);
            let mut fallbacks = self.fallbacks.write().unwrap();
            if let Some(rule) = fallbacks.iter_mut().find(|rule| rule.alias == alias) {
                if !rule.v6_prefixes.contains(&prefix) {
                    rule.v6_prefixes.push(prefix);
                }
            }
        }
    }

    /// 清掉所有指向 `alias` 的入站改写（退回中继时用）。
    ///
    /// 只清这个别名：别的连接不能被误伤。
    pub fn clear_rewrites(&self, alias: SocketAddr) {
        self.rewrites.write().unwrap().retain(|_, to| *to != alias);
    }

    /// 把通往某个对端的流量改走直连。**不分角色，两端都做。**
    ///
    /// * `alias`：QUIC 现在认为的对端地址（通常是中继服务器的地址）；
    /// * `direct`：对端的直连地址；
    /// * `lane`：直连用的本地通道。
    ///
    /// 调用之后，无论 QUIC 往 `alias` 还是往 `direct` 发，都会从 `lane` 号通道发给 `direct`。
    pub fn set_route(&self, alias: SocketAddr, direct: SocketAddr, lane: usize) {
        let hop = Hop { lane, to: direct };
        let mut routes = self.routes.write().unwrap();
        // **两端都登记**「中继地址 → 直连」的路由。
        //
        // 为什么：本端的 QUIC 眼里的对端地址**一直是中继地址**（入站直连包被改写成
        // 「从中继来」，见 `add_rewrite`）。接听端不回程改道的话，它的包就还发往中继 ——
        // **去程直连、回程绕中继**：界面显示直连，延迟却一点没降
        // （真机实测 190 ms ≈ 直连 10 ms + 绕美国中继 175 ms）。
        routes.insert(alias, hop);
        routes.insert(direct, hop);
        // 入站也改写：直连来的包冒充成「从中继来」，本端的 QUIC 才认
        // （它只认自己当前的对端地址）。
        self.rewrites.write().unwrap().insert((lane, direct), alias);
    }

    /// 撤销 [`Self::set_route`]，让这条连接回到原来的路径（中继）。
    pub fn clear_route(&self, alias: SocketAddr, direct: SocketAddr) {
        let mut routes = self.routes.write().unwrap();
        routes.remove(&alias);
        routes.remove(&direct);
        // 这条连接的入站改写全部撤掉：既包括 set_route 登记的，
        // 也包括打洞命中时按 (通道, 来源地址) 登记的。
        self.rewrites
            .write()
            .unwrap()
            .retain(|(_, from), to| *from != direct && *to != alias);
    }

    /// 链路没了：把它留在交换板上的东西**全部**撤掉。
    ///
    /// * `alias`：这条链路的别名（QUIC 眼里的对端地址，通常就是中继地址）；
    /// * `switched`：它切过去的直连路径（[`Self::set_route`] 登记的那条），没切过就是 `None`；
    /// * `lanes`：这条链路自己的备用通道（0 号主通道关不掉，也不用关）。
    ///
    /// 为什么必须有这一步：中继端口会被会合服务器收回、再分给别的边。旧链路的改道要是不撤，
    /// 新链路发往同一个中继地址的包就被转给了早已不在的旧对端 —— 握手永远完不成；
    /// 而 `/L` 报到不经改道（[`Self::try_send_to`]），中继照常「凑齐两端」，日志里毫无异常。
    ///
    /// 幂等：重复调用没有副作用。
    ///
    /// **不碰 IPv6 通道的武装**（2026-11-27 修）：IPv6 通道是**全板共用**的
    /// 常驻通道（不占配额、关不掉），而「武装」状态只有一份。这里按链路撤武装的话，
    /// 一条链路消失就会把**别的**还在用 IPv6 直连的链路一起打哑 ——
    /// 表现是从 v6 通道进来的包被 `dispatch` 直接丢掉，20 秒后空闲超时断链，
    /// 日志里只剩一句「链路断开」，没有任何线索指向另一条无辜的链路。
    ///
    /// 武装只在 `upgrade::do_switch` 里按需打开；没人用时**留着武装是无害的**：
    /// 没有对应改写的包，`rewrite_addr` 原样返回真实来源地址，quinn 按
    /// 「来源地址对不上任何连接」直接丢掉。
    pub fn release(
        &self,
        alias: SocketAddr,
        switched: Option<(usize, SocketAddr)>,
        lanes: &[usize],
    ) {
        if let Some((_, direct)) = switched {
            self.clear_route(alias, direct);
        }
        // 打洞命中过但还没切换的链路，改写是按 (通道, 来源地址) 登记的，不在上面那一步里
        self.clear_rewrites(alias);
        self.clear_rewrite_fallback(alias);
        self.disarm_lanes(lanes);
        self.close_lanes(lanes);
    }

    /// 从某条通道发一个数据报（异步，等端口可写）。
    pub async fn send(&self, lane: usize, to: SocketAddr, data: &[u8]) -> io::Result<()> {
        let sock = {
            let lanes = self.lanes.read().unwrap();
            lanes
                .get(lane)
                .and_then(Option::as_ref)
                .map(|lane| lane.io.clone())
                .ok_or_else(|| io::Error::other(format!("通道 {lane} 不存在")))?
        };
        sock.send_to(data, to).await?;
        Ok(())
    }

    /// 从某条通道发一个数据报（非阻塞）。发不出去直接丢弃，返回 `false`。
    ///
    /// 打洞探测包都是会重发的，宁可丢也不能让发送阻塞住收包。
    pub fn try_send_to(&self, lane: usize, to: SocketAddr, data: &[u8]) -> bool {
        let lanes = self.lanes.read().unwrap();
        let Some(sock) = lanes.get(lane).and_then(Option::as_ref) else {
            return false;
        };
        // 地址族守卫：IPv4 通道发不出 IPv6，IPv6 通道发不出 IPv4。
        // 不拦住的话，IPv6 通道上的发包会静默失败（或者发出一个没人认领的包）。
        if sock.is_v6 != to.is_ipv6() {
            tracing::debug!("地址族不一致：通道 {lane} 发不出 {to}");
            return false;
        }
        sock.io.try_send_to(data, to).is_ok()
    }
}

/// IPv6 地址的 /64 前缀（网络地址）。
///
/// IPv6 的窄兜底认前缀，不认完整地址：运营商给的临时地址过一阵就换一个，
/// 但 /64 前缀不变。
pub(crate) fn v6_prefix64(ip: Ipv6Addr) -> Ipv6Addr {
    let mut s = ip.segments();
    s[4] = 0;
    s[5] = 0;
    s[6] = 0;
    s[7] = 0;
    Ipv6Addr::from(s)
}

/// 一条通道的收包循环：收下来、分类、投递。
async fn read_lane(
    lane: usize,
    feeds: Feeds,
    io: Arc<TokioUdpSocket>,
    state: Arc<UdpSocketState>,
    armed: Arc<AtomicBool>,
) {
    // 刚开出来、还没武装的通道先用小缓冲；武装了（开始承载 QUIC）再换上大缓冲。
    let mut buf = vec![0u8; SMALL_BUF_LEN];
    loop {
        if io.readable().await.is_err() {
            return;
        }
        // **武装了就换上能装下 GRO 合并数据报的缓冲**。
        // （武装是「这条通道开始承载 QUIC」的信号，QUIC 包只在武装之后才被投递，
        //   所以这里换上大缓冲不会漏掉任何一个 QUIC 包。）
        if armed.load(Ordering::Relaxed) && buf.len() < recv_buf_len(&state) {
            buf = vec![0u8; recv_buf_len(&state)];
        }
        let mut bufs = [IoSliceMut::new(&mut buf)];
        let mut meta = [RecvMeta::default()];
        let n = match io.try_io(Interest::READABLE, || {
            state.recv((&io).into(), &mut bufs, &mut meta)
        }) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            // Windows 上 UDP 对面端口没人监听时，下一次收包会报这个错；忽略即可
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => continue,
            Err(e) => {
                tracing::debug!("UDP 收包出错，稍后重试：{e}");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                continue;
            }
        };
        for m in meta.iter().take(n) {
            if m.len == 0 || m.len > buf.len() {
                continue;
            }
            // stride 是单个报文的步长；没开 GRO 时它等于长度，保险起见按 0 处理成整段
            let stride = if m.stride == 0 { m.len } else { m.stride };
            let mut rest: &[u8] = &buf[..m.len];
            while !rest.is_empty() {
                let take = stride.min(rest.len());
                dispatch(lane, &feeds, &armed, m.addr, m.dst_ip, m.ecn, &rest[..take]);
                rest = &rest[take..];
            }
        }
    }
}

/// 承载 QUIC 的通道，接收缓冲区要开多大（**按平台的 GRO 能力定容**）。
///
/// **为什么不能是固定的小值**：Linux / 安卓上 quinn-udp 会给 socket 打开 `UDP_GRO`
/// —— 内核把**连续到达的多个包合并成一个大数据报**（内核上限 `UDP_GRO_CNT_MAX = 64` 段），
/// 合并后的数据报最大可以到 UDP 的上界 65535 字节。
/// 缓冲区比它小的话，内核**静默截断**（`recvmsg` 不带 `MSG_TRUNC`，既不报错也不告警），
/// 收进来的是残包 → QUIC 校验失败 → 整包丢掉。
///
/// **表现极具迷惑性**：握手、心跳这类小包正常（没被合并），
/// **一上 bulk 流量就全丢** —— 真机表现是「串流会话 10 秒收不到任何帧」，
/// 而心跳还在按 2 秒的节奏发（所以看不出是链路断了）。
/// **只在 Linux / 安卓上出现**：quinn-udp 在 Windows 上默认不开 URO，
/// 所以 Windows 对端之间复现不出来。
///
/// 定容方式与 quinn 自己一致（`quinn::endpoint` 的 `recv_buf`）：
/// `单个包的上限 × 内核最多合并的段数`，再夹到 64 KiB（UDP 数据报的上界）。
fn recv_buf_len(state: &UdpSocketState) -> usize {
    recv_buf_len_for(state.gro_segments())
}

/// 定容的纯函数部分（**与平台无关，所以能在任何平台上测**）。
///
/// 参数 = 内核一次最多合并几段（UDP_GRO_CNT_MAX，Linux 上是 64；
/// 没开 GRO 的平台是 1）。
fn recv_buf_len_for(segments: usize) -> usize {
    /// 单个 QUIC 包的上限（UDP 负载，含 QUIC 头）。
    const MAX_PACKET: usize = 1472;
    /// 兜底下限：连一个满尺寸的 QUIC 包都要装得下。
    const MIN: usize = 2048;
    /// UDP 数据报的上界（超过就装不下了）。
    const MAX: usize = 64 * 1024;
    (MAX_PACKET * segments.max(1)).clamp(MIN, MAX)
}

#[cfg(test)]
mod recv_buf_tests {
    use super::recv_buf_len_for;

    /// **开着 GRO 的平台（Linux / 安卓）必须按合并上限开缓冲**。
    ///
    /// 内核最多合并 64 段 ⇒ 一个数据报最大 64 × 1472 = 94208 字节，
    /// 但 UDP 数据报的上界是 65535 ⇒ 缓冲按 64 KiB 开。
    /// 缓冲小于这个值，内核就会**静默截断**（recvmsg 不带 MSG_TRUNC），
    /// 收进来的是残包 → QUIC 校验失败 → 整包丢掉。
    #[test]
    fn 开着分段合并时缓冲要装得下合并后的数据报() {
        assert_eq!(recv_buf_len_for(64), 64 * 1024);
    }

    /// 没开 GRO 的平台（Windows）：一个数据报就是一个 QUIC 包，
    /// 但 2048 也得装得下一个满尺寸的包（1472 + 头部余量）。
    #[test]
    fn 没开分段合并时也装得下一个满尺寸的包() {
        assert!(recv_buf_len_for(1) >= 1472);
        assert!(recv_buf_len_for(0) >= 1472, "0 段也要按 1 段算");
    }

    /// 上界：缓冲再大也装不进 UDP 数据报（上界 65535）。
    #[test]
    fn 缓冲不超过数据报上界() {
        assert!(recv_buf_len_for(1024) <= 64 * 1024);
    }
}

/// 按首字节把包分到四类去处：会合报文 / 探测报文 / STUN 响应 / QUIC。
fn dispatch(
    lane: usize,
    feeds: &Feeds,
    armed: &AtomicBool,
    from: SocketAddr,
    dst_ip: Option<IpAddr>,
    ecn: Option<EcnCodepoint>,
    data: &[u8],
) {
    if proto::is_control(data) {
        let _ = feeds.ctrl.try_send(CtrlPacket {
            ctrl: proto::parse_ctrl(data),
            from,
        });
    } else if probe::is_probe(data) {
        let _ = feeds.probe.try_send(ProbeDatagram {
            lane,
            from,
            data: data.to_vec(),
        });
    } else if stun::is_response(data) {
        // STUN 只用主通道问，所以只有主通道的响应有意义
        if lane == 0 {
            if let Some((txid, mapped)) = stun::parse_response(data) {
                let _ = feeds.stun.try_send(StunReply {
                    txid,
                    server: from,
                    mapped,
                });
            }
        }
    } else if armed.load(Ordering::Relaxed) {
        let _ = feeds.quic.try_send(QuicDatagram {
            lane,
            addr: from,
            dst_ip,
            ecn,
            data: data.to_vec(),
        });
    }
}

/// 等待发送就绪的轮询器：QUIC 在 socket 不可写时用它挂起。
#[derive(Debug)]
struct Poller {
    socket: Arc<TokioUdpSocket>,
}

impl quinn::UdpPoller for Poller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        self.socket.poll_send_ready(cx)
    }
}

impl quinn::AsyncUdpSocket for Switchboard {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn quinn::UdpPoller>> {
        let socket = self
            .lanes
            .read()
            .unwrap()
            .first()
            .and_then(Option::as_ref)
            .map(|lane| lane.io.clone())
            .expect("主通道一定存在");
        Box::pin(Poller { socket })
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        let (lane_idx, to) = self.hop_for(transmit.destination);
        let lanes = self.lanes.read().unwrap();
        let Some(lane) = lanes.get(lane_idx).and_then(Option::as_ref) else {
            // 通道刚被关掉：这个包丢了就丢了，QUIC 会重传
            return Ok(());
        };
        let hop = Transmit {
            destination: to,
            ecn: transmit.ecn,
            contents: transmit.contents,
            segment_size: transmit.segment_size,
            // **不用 quinn 指定的源地址**。
            //
            // quinn 记住的是「这条连接建立时用的本地地址」（经中继建立时就是中继那一侧的
            // 本地地址，比如 127.0.0.1）。切换路径之后那个地址就不对了：拿它去发往
            // 新的目的地址会被路由表拒绝（Windows 报 10051 NetworkUnreachable）。
            //
            // socket 绑在通配地址上，由系统按目的地址挑源地址才是对的。
            src_ip: None,
        };
        tracing::debug!("发包：通道 {lane_idx} → {to}，{} 字节", hop.contents.len());
        let result = lane.io.try_io(Interest::WRITABLE, || {
            lane.state.send((&lane.io).into(), &hop)
        });
        match result {
            // 备用通道的发送缓冲满了也只能丢：QUIC 的可写事件只挂在主通道上
            Err(e) if lane_idx != 0 && e.kind() == io::ErrorKind::WouldBlock => Ok(()),
            other => other.map(|_| ()),
        }
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut rx = self.quic_rx.lock().unwrap();
        let mut batch: Vec<QuicDatagram> = Vec::new();
        match Pin::new(&mut *rx).poll_recv_many(cx, &mut batch, bufs.len()) {
            Poll::Ready(0) | Poll::Pending => return Poll::Pending,
            Poll::Ready(_) => {}
        }
        let count = batch.len();
        for (i, datagram) in batch.into_iter().enumerate() {
            tracing::debug!(
                "收包：通道 {} ← {}，{} 字节",
                datagram.lane,
                datagram.addr,
                datagram.data.len()
            );
            let len = datagram.data.len().min(bufs[i].len());
            bufs[i][..len].copy_from_slice(&datagram.data[..len]);
            // 地址改写：让 QUIC 以为这个包还是从中继来的
            let addr = self.rewrite_addr(datagram.lane, datagram.addr);
            meta[i] = RecvMeta {
                addr,
                dst_ip: datagram.dst_ip,
                len,
                stride: len,
                ecn: datagram.ecn,
            };
        }
        Poll::Ready(Ok(count))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Switchboard::local_addr(self)
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        self.lanes
            .read()
            .unwrap()
            .first()
            .and_then(Option::as_ref)
            .map(|lane| lane.state.may_fragment())
            .unwrap_or(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// 测试用的最小收包通道，不需要真正绑端口。
    fn test_board(max_lanes: usize) -> Switchboard {
        Switchboard {
            lanes: RwLock::new(Vec::new()),
            routes: RwLock::new(HashMap::new()),
            rewrites: RwLock::new(HashMap::new()),
            fallbacks: RwLock::new(Vec::new()),
            feeds: Feeds {
                ctrl: mpsc::channel(1).0,
                probe: mpsc::channel(1).0,
                stun: mpsc::channel(1).0,
                quic: mpsc::channel(1).0,
            },
            quic_rx: Mutex::new(mpsc::channel(1).1),
            bind_ip: "127.0.0.1".parse().unwrap(),
            max_lanes,
            v6_lane: RwLock::new(None),
            #[cfg(unix)]
            fd_hook: RwLock::new(None),
        }
    }

    /// 某条通道是不是武装着（测试用）。
    fn is_armed(board: &Switchboard, idx: usize) -> bool {
        board
            .lanes
            .read()
            .unwrap()
            .get(idx)
            .and_then(Option::as_ref)
            .map(|lane| lane.armed.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    /// 路由表：默认走主通道原地址。
    #[test]
    fn 路由表_默认走主通道原地址() {
        let board = test_board(MAX_LANES);
        let alias: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let direct: SocketAddr = "9.9.9.9:51234".parse().unwrap();
        assert_eq!(board.hop_for(alias), (0, alias));

        board.set_route(alias, direct, 5);
        assert_eq!(board.hop_for(alias), (5, direct), "旧地址被改写到直连");
        assert_eq!(board.hop_for(direct), (5, direct), "直连地址也走直连通道");

        board.clear_route(alias, direct);
        assert_eq!(board.hop_for(alias), (0, alias), "回退后恢复默认");
        assert_eq!(board.hop_for(direct), (0, direct));
    }

    /// 链路没了，它留在交换板上的东西要一样不剩：改道、入站改写、兜底规则、备用通道。
    ///
    /// 中继端口会被收回再分给别的边 —— 改道残留的话，新链路发往同一个中继地址的包
    /// 就被转给了早已不在的旧对端（2026-11-24 真机：两台设备都「在线」却「未连接」）。
    #[tokio::test]
    async fn release_removes_everything_the_link_left() {
        let (board, _inbox) = Switchboard::bind_with("127.0.0.1:0".parse().unwrap(), 8).unwrap();
        let alias: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let direct: SocketAddr = "9.9.9.9:51234".parse().unwrap();
        let other: SocketAddr = "9.9.9.9:51240".parse().unwrap();
        let peer_ip = "9.9.9.9".parse().unwrap();
        let extra = board.open_lane().unwrap();

        board.set_route(alias, direct, extra);
        board.add_rewrite(extra, other, alias);
        board.add_rewrite_fallback(alias, vec![peer_ip], vec![0, extra]);
        assert_eq!(board.hop_for(alias), (extra, direct));

        board.release(alias, Some((extra, direct)), &[extra]);

        assert_eq!(
            board.hop_for(alias),
            (0, alias),
            "改道撤了：发往中继地址的包回到中继"
        );
        assert_eq!(board.hop_for(direct), (0, direct));
        assert_eq!(board.rewrite_addr(extra, other), other, "入站改写撤了");
        assert_eq!(board.rewrite_addr(0, other), other, "窄兜底撤了");
        assert!(board.lane_addr(extra).is_none(), "备用通道关了");
        assert!(!is_armed(&board, extra), "关掉的通道不再承载 QUIC");
        assert!(is_armed(&board, 0), "主通道不受影响");

        // 幂等：重复调用不出事
        board.release(alias, Some((extra, direct)), &[extra]);
        assert_eq!(board.hop_for(alias), (0, alias));

        // 没切过直连的链路：打洞命中时登记的改写也要撤
        board.add_rewrite(0, other, alias);
        board.release(alias, None, &[]);
        assert_eq!(board.rewrite_addr(0, other), other);
    }

    /// **共用 IPv6 通道不能被别的链路收尾撤武装**（2026-11-27 修的真 bug）。
    ///
    /// IPv6 通道是**全板共用**的常驻通道（不占配额、关不掉）。`release` 以前
    /// 无条件 `disarm_lanes(&[v6])`：多设备房间里，一条链路消失就会把**别的**
    /// 还在用 IPv6 直连的链路一起打哑 —— 从 v6 通道进来的包被 `dispatch` 直接丢掉，
    /// 20 秒后空闲超时，日志里只有一句「链路断开」。
    #[tokio::test]
    async fn release_keeps_shared_ipv6_lane_armed() {
        let (board, _inbox) = Switchboard::bind_with("127.0.0.1:0".parse().unwrap(), 8).unwrap();
        // 回环 IPv6 不可用（部分 CI / 容器）就跳过。
        let Some(v6) = board.enable_ipv6("[::1]:0".parse().unwrap()).ok() else {
            eprintln!("环境不支持 IPv6 回环，跳过");
            return;
        };
        board.arm_lanes(&[v6]);
        assert!(is_armed(&board, v6), "v6 通道先被某条链路武装了");

        // 另一条链路（不同的别名）收尾。
        let alias: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let extra = board.open_lane().unwrap();
        board.release(alias, None, &[extra]);

        assert!(
            is_armed(&board, v6),
            "别的链路收尾不能把共用的 IPv6 直连通道撤武装"
        );
    }

    /// 改写必须精确到 (通道, 来源地址)：两个维度都要对才改写。
    ///
    /// 命中地址是「打洞探测拿到的那个地址」——直连后的来源是对称 NAT 给备用通道
    /// 分配的端口，从不在对端上报的候选集合里，所以不能拿候选集合去匹配。
    #[tokio::test]
    async fn rewrite_is_precise_per_lane_and_source() {
        let (board, _inbox) = Switchboard::bind_with("127.0.0.1:0".parse().unwrap(), 2).unwrap();
        let alias: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let x: SocketAddr = "9.9.9.9:5000".parse().unwrap();
        let y: SocketAddr = "9.9.9.9:5001".parse().unwrap();
        board.open_lane().unwrap();
        let lane1 = board.lane_count() - 1;
        board.add_rewrite(0, x, alias);
        board.add_rewrite(lane1, y, alias);
        assert_eq!(board.rewrite_addr(0, x), alias);
        assert_ne!(board.rewrite_addr(0, y), alias, "来源地址不对，不改写");
        assert_ne!(board.rewrite_addr(lane1, x), alias, "通道不对，不改写");
        assert_eq!(board.rewrite_addr(lane1, y), alias);
        board.clear_rewrites(alias);
        assert_ne!(board.rewrite_addr(0, x), alias);
    }

    /// 通道数有上限（池式打洞会一口气开很多条，安卓的 fd 不够用）。
    #[tokio::test]
    async fn lane_cap_is_enforced() {
        let (board, _inbox) = Switchboard::bind_with("127.0.0.1:0".parse().unwrap(), 2).unwrap();
        assert!(board.open_lane().is_ok());
        assert!(board.open_lane().is_err(), "超过上限要报错");
    }

    /// 关通道永远关不掉主通道。
    #[tokio::test]
    async fn close_lanes_never_closes_main() {
        let (board, _inbox) = Switchboard::bind_with("127.0.0.1:0".parse().unwrap(), 4).unwrap();
        let extra = board.open_lane().unwrap();
        board.close_lanes(&[0, extra]);
        assert!(board.lane_addr(0).is_some());
        assert!(board.lane_addr(extra).is_none());
    }

    /// 清改写只清那一个别名：别的连接不能被误伤。
    #[test]
    fn clear_rewrites_only_clears_that_alias() {
        let board = test_board(MAX_LANES);
        let alias_a: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let alias_b: SocketAddr = "1.1.1.1:7002".parse().unwrap();
        let x: SocketAddr = "9.9.9.9:5000".parse().unwrap();
        board.add_rewrite(0, x, alias_a);
        board.add_rewrite(1, x, alias_b);
        board.clear_rewrites(alias_a);
        assert_ne!(board.rewrite_addr(0, x), alias_a, "这个别名清了");
        assert_eq!(board.rewrite_addr(1, x), alias_b, "别的别名不能动");
    }

    /// 解除武装永远不动主通道。
    #[tokio::test]
    async fn disarm_lanes_never_disarms_main() {
        let board = test_board(MAX_LANES);
        board
            .open_bound("127.0.0.1:0".parse().unwrap(), true)
            .unwrap();
        let extra = board
            .open_bound("127.0.0.1:0".parse().unwrap(), false)
            .unwrap();
        board.disarm_lanes(&[0, extra]);
        assert!(is_armed(&board, 0), "主通道不能解除武装");
        assert!(!is_armed(&board, extra));
    }

    /// 武装可以作用在主通道上：直连切换时所有通道都要能承载 QUIC。
    #[tokio::test]
    async fn arm_lanes_can_arm_main() {
        let board = test_board(MAX_LANES);
        board
            .open_bound("127.0.0.1:0".parse().unwrap(), true)
            .unwrap();
        let extra = board
            .open_bound("127.0.0.1:0".parse().unwrap(), false)
            .unwrap();
        board.arm_lanes(&[0, extra]);
        assert!(is_armed(&board, 0));
        assert!(is_armed(&board, extra));
    }

    /// 武装/解除武装不存在的通道不会出事。
    #[test]
    fn arm_lanes_ignores_missing_lanes() {
        let board = test_board(MAX_LANES);
        board.arm_lanes(&[0, 7]);
        board.disarm_lanes(&[0, 7]);
        board.close_lanes(&[0, 7]);
        assert!(board.lane_addr(0).is_none(), "本来就没有通道");
    }

    /// 通道数含 0 号主通道。
    #[tokio::test]
    async fn lane_count_includes_main() {
        let (board, _inbox) = Switchboard::bind_with("127.0.0.1:0".parse().unwrap(), 4).unwrap();
        assert_eq!(board.lane_count(), 1, "只有主通道");
        board.open_lane().unwrap();
        assert_eq!(board.lane_count(), 2);
    }

    /// 回退时要把这条连接的改写撤干净。
    #[test]
    fn clear_route_removes_rewrites_of_this_alias() {
        let board = test_board(MAX_LANES);
        let alias: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let direct: SocketAddr = "9.9.9.9:51234".parse().unwrap();
        board.set_route(alias, direct, 3);
        assert_eq!(board.rewrite_addr(3, direct), alias);
        board.clear_route(alias, direct);
        assert_ne!(board.rewrite_addr(3, direct), alias, "回退后不再改写");
    }

    /// 关掉的通道不能留着改写：槽位会被复用。
    #[test]
    fn close_lanes_drops_its_rewrites() {
        let board = test_board(MAX_LANES);
        let alias: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let x: SocketAddr = "9.9.9.9:5000".parse().unwrap();
        board.add_rewrite(2, x, alias);
        board.close_lanes(&[2]);
        assert_ne!(board.rewrite_addr(2, x), alias);
    }

    /// 同一个 IP 被两条链路共用时（有歧义）→ **不改写**。
    ///
    /// 两端都做地址翻译，所以两条链路的规则都可能命中同一个来源 IP ——
    /// 这时宁可不改，也不能把包改给错的对象（那会把另一条连接打坏）。
    #[test]
    fn 同一个_ip_被两条链路共用时不改写() {
        let board = test_board(MAX_LANES);
        let alias_a: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let alias_b: SocketAddr = "1.1.1.1:7002".parse().unwrap();
        let peer_ip: IpAddr = "203.0.113.1".parse().unwrap();
        let from_peer: SocketAddr = "203.0.113.1:5000".parse().unwrap();

        board.add_rewrite_fallback(alias_a, vec![peer_ip], vec![0]);
        board.add_rewrite_fallback(alias_b, vec![peer_ip], vec![0]);
        assert_eq!(
            board.rewrite_addr(0, from_peer),
            from_peer,
            "同一个 IP 有两条链路认领 → 有歧义，不改写"
        );

        // 撤掉一条 → 另一条恢复改写
        board.clear_rewrite_fallback(alias_b);
        assert_eq!(board.rewrite_addr(0, from_peer), alias_a);
    }

    /// 窄兜底：精确改写对不上时，按「本链路的 IP 白名单 + 通道集合」改。
    #[test]
    fn fallback_only_covers_its_own_link() {
        let board = test_board(MAX_LANES);
        let alias_a: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let peer_ip: IpAddr = "203.0.113.1".parse().unwrap();
        let from_peer: SocketAddr = "203.0.113.1:5000".parse().unwrap();
        let from_other: SocketAddr = "198.51.100.1:5000".parse().unwrap();
        board.add_rewrite_fallback(alias_a, vec![peer_ip], vec![0, 1]);

        assert_eq!(
            board.rewrite_addr(0, from_peer),
            alias_a,
            "本链路的通道 + 白名单里的 IP：改写"
        );
        assert_eq!(
            board.rewrite_addr(1, from_peer),
            alias_a,
            "备用通道也算本链路的"
        );
        assert_ne!(
            board.rewrite_addr(5, from_peer),
            alias_a,
            "不是本链路的通道：不改"
        );
        assert_ne!(
            board.rewrite_addr(0, from_other),
            alias_a,
            "IP 不在白名单里：不改"
        );
    }

    /// 同一个 IP 被两条链路共用 → 有歧义 → 放弃改写。
    ///
    /// 宁可卡住，也不能把包改给错的对象：那会把另一条连接打坏。
    #[test]
    fn ambiguous_fallback_is_dropped() {
        let board = test_board(MAX_LANES);
        let alias_a: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let alias_b: SocketAddr = "1.1.1.1:7002".parse().unwrap();
        let peer_ip: IpAddr = "203.0.113.1".parse().unwrap();
        let from_peer: SocketAddr = "203.0.113.1:5000".parse().unwrap();
        board.add_rewrite_fallback(alias_a, vec![peer_ip], vec![0]);
        board.add_rewrite_fallback(alias_b, vec![peer_ip], vec![0]);

        assert_ne!(
            board.rewrite_addr(0, from_peer),
            alias_a,
            "两条链路都认领：不改写"
        );
        assert_ne!(board.rewrite_addr(0, from_peer), alias_b);

        // 通道不同就没有歧义了：只有一条链路的规则覆盖这个通道
        board.clear_rewrite_fallback(alias_b);
        board.add_rewrite_fallback(alias_b, vec![peer_ip], vec![7]);
        assert_eq!(board.rewrite_addr(0, from_peer), alias_a, "只有链路 A 认领");
    }

    /// 精确改写优先于兜底。
    #[test]
    fn exact_rewrite_wins_over_fallback() {
        let board = test_board(MAX_LANES);
        let alias_a: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let peer_ip: IpAddr = "203.0.113.1".parse().unwrap();
        let from_peer: SocketAddr = "203.0.113.1:5000".parse().unwrap();
        board.add_rewrite_fallback(alias_a, vec![peer_ip], vec![0]);
        board.add_rewrite(0, from_peer, alias_a);
        assert_eq!(board.rewrite_addr(0, from_peer), alias_a);
    }

    /// fd hook：每建一条通道都要跑一次（安卓的 `protect(fd)`）。
    #[cfg(unix)]
    #[tokio::test]
    async fn fd_hook_runs_for_every_lane() {
        let (board, _inbox) = Switchboard::bind_with("127.0.0.1:0".parse().unwrap(), 4).unwrap();
        let seen: Arc<Mutex<Vec<RawFd>>> = Arc::new(Mutex::new(Vec::new()));
        let recorder = seen.clone();
        board.set_fd_hook(Arc::new(move |fd| {
            recorder.lock().unwrap().push(fd);
            true
        }));

        // 主通道是 bind 时就建好的，挂上钩子后要补跑一遍。
        assert_eq!(seen.lock().unwrap().len(), 1, "主通道也要过钩子");

        board.open_lane().unwrap();
        board.open_lane().unwrap();
        assert_eq!(seen.lock().unwrap().len(), 3, "每条新通道都要过钩子");
    }

    /// fd hook 返回 false → 这条通道建不起来。
    #[cfg(unix)]
    #[tokio::test]
    async fn fd_hook_rejection_fails_the_lane() {
        let (board, _inbox) = Switchboard::bind_with("127.0.0.1:0".parse().unwrap(), 4).unwrap();
        board.set_fd_hook(Arc::new(|_| false));
        assert!(board.open_lane().is_err(), "钩子拒绝 → 这条通道作废");
        assert_eq!(board.lane_count(), 1, "只有主通道（主通道拆不掉）");
    }

    // ------------------------------------------------------------------ //
    // IPv6 通道
    // ------------------------------------------------------------------ //

    /// 测试辅助：等一小会儿，取一个交给 QUIC 的包。
    ///
    /// 不用 `recv().await`（那会把 `MutexGuard` 持过 await 点），
    /// 改成短间隔轮询。
    async fn recv_quic(
        board: &Switchboard,
        wait: Duration,
    ) -> Option<(usize, SocketAddr, Vec<u8>)> {
        let deadline = std::time::Instant::now() + wait;
        loop {
            {
                let mut rx = board.quic_rx.lock().unwrap();
                if let Ok(d) = rx.try_recv() {
                    return Some((d.lane, d.addr, d.data));
                }
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// 绑一块带 IPv6 回环通道的板；环境不支持时返回 None。
    fn board_with_v6() -> Option<Arc<Switchboard>> {
        let (board, _inbox) = Switchboard::bind_with("127.0.0.1:0".parse().unwrap(), 8).unwrap();
        board.enable_ipv6("[::1]:0".parse().unwrap()).ok()?;
        Some(board)
    }

    /// IPv6 通道是**常驻**的：关不掉、不占备用通道的名额。
    #[tokio::test]
    async fn ipv6_通道是常驻的() {
        let Some(board) = board_with_v6() else {
            eprintln!("环境不支持 IPv6 回环，跳过");
            return;
        };
        let lane = board.v6_lane().unwrap();
        assert_eq!(
            board.v6_addr().unwrap().port(),
            board.lane_addr(lane).unwrap().port()
        );
        assert_eq!(
            board.enable_ipv6("[::1]:0".parse().unwrap()).unwrap(),
            lane,
            "重复调用返回同一个通道"
        );
        board.close_lanes(&[lane]);
        board.disarm_lanes(&[lane]);
        assert!(board.lane_addr(lane).is_some(), "IPv6 通道关不掉");

        // 不占备用通道的名额：上限 8，IPv6 通道不算在里面
        // （0 号主通道照旧占一个 —— 今天就是这样，备用通道上限 7）。
        for _ in 0..6 {
            board.open_lane().unwrap();
        }
        assert!(board.open_lane().is_ok());
        assert!(board.open_lane().is_err(), "第 8 条才到上限");
    }

    /// 地址族对不上就发不出去：IPv4 通道发不出 IPv6，IPv6 通道发不出 IPv4。
    #[tokio::test]
    async fn 地址族不一致就发不出去() {
        let Some(board) = board_with_v6() else {
            eprintln!("环境不支持 IPv6 回环，跳过");
            return;
        };
        let lane = board.v6_lane().unwrap();
        assert!(
            !board.try_send_to(0, "[::1]:9".parse().unwrap(), b"x"),
            "IPv4 通道发不出 IPv6"
        );
        assert!(
            !board.try_send_to(lane, "127.0.0.1:9".parse().unwrap(), b"x"),
            "IPv6 通道发不出 IPv4"
        );
    }

    /// 没武装的 IPv6 通道不把包交给 QUIC。
    #[tokio::test]
    async fn 没武装的_ipv6_通道不把包交给_quic() {
        let Some(board) = board_with_v6() else {
            eprintln!("环境不支持 IPv6 回环，跳过");
            return;
        };
        let lane = board.v6_lane().unwrap();
        let peer = std::net::UdpSocket::bind("[::1]:0").unwrap();
        let quic_like = [0x40u8; 1200]; // 长头包：不是会合、探测、STUN
        peer.send_to(&quic_like, board.v6_addr().unwrap()).unwrap();
        assert!(
            recv_quic(&board, Duration::from_millis(300))
                .await
                .is_none(),
            "没武装就丢了"
        );
        board.arm_lanes(&[lane]);
        peer.send_to(&quic_like, board.v6_addr().unwrap()).unwrap();
        let got = recv_quic(&board, Duration::from_millis(300))
            .await
            .expect("武装后要交给 QUIC");
        assert_eq!(got.0, lane);
        assert_eq!(got.2.len(), 1200);
    }

    /// 目的地址是 IPv6 时路由照样生效。
    #[test]
    fn 目的地址是_ipv6_时路由照样生效() {
        let board = test_board(MAX_LANES);
        let alias: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let direct: SocketAddr = "[2001:db8::5]:4000".parse().unwrap();
        board.set_route(alias, direct, 3);
        assert_eq!(board.hop_for(alias), (3, direct));
        assert_eq!(board.hop_for(direct), (3, direct));
        board.clear_route(alias, direct);
        assert_eq!(board.hop_for(alias), (0, alias));
    }

    /// 窄兜底按 /64 前缀命中。
    #[test]
    fn 窄兜底按_64_前缀命中() {
        let board = test_board(MAX_LANES);
        let alias: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let ip: IpAddr = "2001:db8:1:2::10".parse().unwrap();
        board.add_rewrite_fallback(alias, vec![ip], vec![3]);
        assert_eq!(
            board.rewrite_addr(3, "[2001:db8:1:2::99]:5000".parse().unwrap()),
            alias,
            "同一个 /64"
        );
        assert_ne!(
            board.rewrite_addr(3, "[2001:db8:1:3::99]:5000".parse().unwrap()),
            alias,
            "不同 /64 不改"
        );
    }

    /// 同一个 /64 被两条链路共用时不改写。
    #[test]
    fn 同一个_64_被两条链路共用时不改写() {
        let board = test_board(MAX_LANES);
        let a: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        let b: SocketAddr = "1.1.1.1:7002".parse().unwrap();
        let ip: IpAddr = "2001:db8:1:2::10".parse().unwrap();
        board.add_rewrite_fallback(a, vec![ip], vec![3]);
        board.add_rewrite_fallback(b, vec![ip], vec![3]);
        let from: SocketAddr = "[2001:db8:1:2::99]:5000".parse().unwrap();
        assert_eq!(board.rewrite_addr(3, from), from, "有歧义就不改");
        board.clear_rewrite_fallback(b);
        assert_eq!(board.rewrite_addr(3, from), a, "撤掉一条后另一条恢复");
    }

    /// 命中地址的 /64 也进窄兜底。
    #[test]
    fn 命中地址的_64_也进窄兜底() {
        let board = test_board(MAX_LANES);
        let alias: SocketAddr = "1.1.1.1:7001".parse().unwrap();
        board.add_rewrite_fallback(alias, vec![], vec![3]);
        board.add_rewrite(3, "[2001:db8:1:2::10]:5000".parse().unwrap(), alias);
        assert_eq!(
            board.rewrite_addr(3, "[2001:db8:1:2::77]:5000".parse().unwrap()),
            alias
        );
    }
}
