//! 安卓端的运行时状态与「内嵌守护逻辑」。
//!
//! 桌面上是「不提权界面 + 特权守护进程」；**安卓上没有守护进程**：
//! 链路层（`link::Manager`）与 IP 泵（`mesh::Mesh`）都跑在本进程里，
//! 虚拟网卡是 `VpnService` 给的 fd（`TunIo::from_fd` 接管）。
//!
//! ## 起网的流程
//!
//! ```text
//!   1. vpn_prepare       弹系统授权框（用户拒绝就停在这儿，不崩）
//!   2. Manager::start    会合服务器注册、成员表、后台打洞换直连
//!   3. set_fd_hook       每个 socket 都 protect()（安卓必须，见下）
//!   4. 等虚拟 IP          会合服务器 `/Y` 下发的 100.66.x.x
//!   5. vpn_establish     建 TUN（网卡地址就是那个虚拟 IP）
//!   6. TunIo::from_fd    接管 fd
//!   7. Mesh::start       IP 泵：虚拟网卡 ⇄ QUIC 数据报
//! ```
//!
//! ## 为什么先起链路层、后建网卡
//!
//! 虚拟 IP 是会合服务器按节点 ID 分配的，**建网卡之前就得知道它**
//! （网卡的地址就是虚拟 IP）。所以顺序只能是「先链路层、后网卡」。
//!
//! ## `protect()` 为什么重要
//!
//! 安卓的 VPN 会把 App 自己的流量收进虚拟网卡。meshlink 自己的 UDP socket
//! 必须调 `VpnService.protect(fd)`，不然发出去的包会被自己的虚拟网卡绕回来
//! （自己吃自己，链路根本建不起来）。
//! 钩子挂在 `link::board::Switchboard::set_fd_hook` 上：**每个新建的 socket 都过一遍**。
//!
//! 钩子**装在 `Manager::start` 之后、等虚拟 IP 之前**：主通道（0 号）是
//! `Manager::start` 时就建好的，钩子装晚了它就有一段时间没被 `protect`。
//! 装上之后**立刻检查**主通道有没有被拒——被拒了就直接失败，
//! 别建网卡（不然界面显示「已入网」，数据却根本不通）。
//!
//! ## 「VPN 被系统断开」怎么发现
//!
//! 用户在系统设置里断开 VPN 时，系统会把 TUN 接口拆掉。三个信号：
//!
//! 1. **Kotlin 侧的撤销通知**：`MeshVpnService.onRevoke()` 往一个
//!    Tauri `Channel` 推消息（Rust 侧收到就翻成「VPN 已被系统断开」）；
//! 2. **泵的存活标志**（[`Mesh::alive`]）：泵死了 = 数据面不通了；
//! 3. **网卡接口还在不在**（`/sys/class/net/<iface>`）：兜底，
//!    而且**只在确实见过这个接口之后**才算数。
//!
//! 安卓上第 3 条多半用不了（SELinux 不让应用读 `/sys/class/net`），
//! 所以真正靠得住的是前两条。
//!
//! ## 「离开网络」会把链路层也停掉
//!
//! core 的 `Manager::shutdown()` 是**幂等**的：广播停机信号、掐掉本层的后台任务、
//! 关掉链路与端点、向会合服务器注销。所以「离开」会把它停掉
//! ——不然设备就以幽灵成员的身份留在房间里。
//! 重新加入同一个房间时重新起一个（对端的链路会重建）。
//!
//! ## 账号与入网是**两回事**
//!
//! ```text
//!   1. login / register   账号 API（口令不上网，只上网 proof）→ 凭据写进 account.json
//!   2. derive_room_id     组号 = HMAC(room_key, account_id)（不再是用户口令）
//!   3. Manager::start     会合服务器注册（`/R4` 带设备凭据）
//!   4. 弹 VPN 授权         **入网才需要它**（登录不需要）
//!   5. 建 TUN + IP 泵
//! ```
//!
//! **账号登录不需要 VPN 授权** —— VPN 授权是入网（建 TUN）时的事。
//! 所以「已登录但用户还没授权 VPN」是个**合法的中间状态**：
//! `Status.logged_in = true` 而 `Status.tun = None`（文案由界面那边定）。
//!
//! App 启动时如果本地有凭据 → **自动登录**（用 token 刷新）→ **自动入网**，
//! 不需要用户在界面上再操作。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use meshlink_core::api::account::{
    AccountClient, AccountDeviceView, AccountError, AccountFile, AccountNetwork, clear_account,
    load_account, own_room_key_of, room_id_of, save_account,
};
use meshlink_core::api::config::{self, Config};
use meshlink_core::api::{AccountInfo, Device, Status, TunStatus};
use meshlink_core::link::control;
use meshlink_core::link::manager::{LinkState, Manager, ManagerConfig, PathKind};
use meshlink_core::mesh::{Mesh, MeshStats};
use meshlink_core::stun;
#[cfg(unix)]
use meshlink_core::tun::PacketIo;
use meshlink_core::tun::tun_io::TunIo;
use tauri::{AppHandle, Emitter, Manager as _, Runtime};

use crate::error::BridgeError;

/// 状态事件名（载荷 `Status`）。
pub const EVENT_STATUS: &str = "meshlink://status";
/// 设备事件名（载荷 `Vec<Device>`）。
pub const EVENT_DEVICES: &str = "meshlink://devices";

/// 虚拟网卡的前缀长度（虚拟网段 100.66.0.0/16）。
#[cfg_attr(not(unix), allow(dead_code))]
pub const VIRTUAL_PREFIX: u8 = 16;
/// 虚拟网卡的 MTU。
///
/// 与泵内部同一套算法（QUIC UDP 负载上限 1340 → 数据报上限 1302 − 标记 1 − 余量 20 = 1281）。
/// 网卡建的时候链路可能还没建好（算不出路径 MTU），所以用这个保底值；
/// 泵内部还会按实际路径 MTU 丢超限的包。
///
/// **不能低于 1280**：Android 的 `VpnService.Builder.setMtu` 与 Windows 的网卡 MTU 一样，
/// 小于 1280 会被系统直接拒掉（Windows 报 `ERROR_INVALID_PARAMETER`，安卓报参数非法）。
pub const TUN_MTU: usize = 1281;
/// 等虚拟 IP 的超时（会合服务器 `/Y` 下发）。
pub const VIP_TIMEOUT: Duration = Duration::from_secs(30);
/// 后台把链路从中继升级成直连的窗口时长。
pub const UPGRADE_WINDOW: Duration = Duration::from_secs(30);
/// 状态推送的间隔。
const PUBLISH_INTERVAL: Duration = Duration::from_secs(1);

/// 默认**账号 API** 地址（指向本机 `https://127.0.0.1:8443`，供本地开发）。
///
/// 与守护进程（`crates/meshlink-daemon/src/account.rs`）保持一致 ——
/// 安卓端不能依赖守护进程那个 crate（它是独立工程），所以这里抄一份。
pub const DEFAULT_ACCOUNT_API: &str = "https://127.0.0.1:8443";
/// 会合服务器的默认端口（账号 API 的**主机** + 这个端口）。
///
/// 账号 API（TCP + TLS，443）与会合服务器（UDP，7000）是两回事；
/// 内置服务器把两者放在同一台机器上，所以会合地址从账号地址推出来。
pub const DEFAULT_RENDEZVOUS_PORT: u16 = 7000;
/// 设备名的最大长度（按字符计）。
pub const DEVICE_NAME_MAX_CHARS: usize = 32;
/// 账号设备列表的刷新间隔。
pub const ACCOUNT_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
/// 账号 API 的超时（连服务器 / 一次请求）。
///
/// core 的 `AccountClient` **没有连接超时**：服务器不可达时（包被丢掉而不是
/// 拒绝连接）请求会一直挂着，界面上的按钮就永远转圈。所以这一层自己加超时。
pub const ACCOUNT_TIMEOUT: Duration = Duration::from_secs(20);

/// 运行时状态机。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// 还没入网（没配置，或已离开）。
    Idle,
    /// 正在起（申请授权 → 起链路层 → 等虚拟 IP → 建网卡 → 起泵）。
    Starting,
    /// 在网里。
    #[cfg_attr(not(unix), allow(dead_code))]
    Online,
    /// 出错了（消息给界面看）。
    Failed(String),
}

/// 应用状态（Tauri 的 managed state）。
pub struct AppState {
    /// 数据目录（节点 ID、配置都在这儿）。
    dir: PathBuf,
    inner: Mutex<Inner>,
    /// 「系统撤销了 VPN」的收件箱。
    ///
    /// Kotlin 侧 `onRevoke()` 往 Tauri `Channel` 推消息，通道的回调写进这里；
    /// 状态推送循环（每秒）看一眼，消息在就把状态翻成「VPN 已被系统断开」。
    ///
    /// 单独一个 `Arc`（而不是放进 [`Inner`]）：通道的回调是在 JNI 线程上跑的，
    /// 拿不到 `&self`（不然就会与 `AppState` 互相持有，环）。
    revoke: Arc<Mutex<Option<String>>>,
    /// 起网的互斥锁（**整个 `start()` 串行化**）。
    ///
    /// 自动恢复任务（App 启动时读配置自动入网，最长 30 秒）与用户点的
    /// `join` / `start_daemon` 可能撞上：撞上就会起两套链路层、建两个 TUN，
    /// 两套链路层同时向会合服务器注册（房间里多一个幽灵成员）。
    start_lock: tokio::sync::Mutex<()>,
    /// 账号客户端（连账号服务器；按服务器地址缓存）。
    ///
    /// `login` / `register` 要 `&mut self`，那两条路另造一个客户端
    /// （见 [`AppState::login_account`]）；只读的那些（设备列表 / 改名 /
    /// 移除 / 注销）用这个缓存的。
    account_client: tokio::sync::Mutex<Option<(String, Arc<AccountClient>)>>,
}

/// 会被并发读写的部分。
struct Inner {
    /// 当前阶段。
    phase: Phase,
    /// 本机节点 ID。
    ///
    /// **账号体系下它 = 账号里的设备 ID**（服务端分配的）：
    /// 会合服务器校验 `/R4` 时要「报上来的 id 与账号里的设备一致」——
    /// 所以登录之后要把它换成设备 ID（见 [`AppState::adopt_node_id`]）。
    node_id: String,
    /// 组网配置（磁盘上 `config.json` 的内存副本）。
    config: Option<Config>,
    /// 链路层。
    manager: Option<Arc<Manager>>,
    /// 链路层是按哪组参数起的（房间 / 会合服务器变了就另起一个）。
    manager_key: Option<(SocketAddr, String)>,
    /// IP 泵。
    mesh: Option<Arc<Mesh>>,
    /// 虚拟网卡（`VpnService` 给的 fd）。
    tun: Option<Arc<TunIo>>,
    /// 虚拟网卡的 MTU。
    mtu: usize,
    /// 见过虚拟网卡在吗（用来判「被系统收走了」）。
    tun_seen: bool,
    /// 「接口名探测」还能用吗？
    ///
    /// 安卓上 SELinux 不让应用读 `/sys/class/net`（`ls` → Permission denied），
    /// 所以这条判据在安卓上永远不成立。**试一次不行就不试了** ——
    /// 免得每秒刷一条 SELinux 拒绝日志。
    iface_probe: bool,
    /// 「protect 钩子」的状态（钩子拒绝过几个 socket、什么原因）。
    #[cfg(unix)]
    protect: Option<Arc<Mutex<ProtectState>>>,
    /// 账号凭据（登录成功后有值；`None` = 没登录 / 已注销）。
    account: Option<AccountFile>,
    /// 是否已登录账号（本地有凭据就算「已登录」）。
    logged_in: bool,
    /// 账号的设备列表（缓存；来自账号 API，是**全集**：含离线设备）。
    account_devices: Vec<AccountDeviceView>,
    /// 账号相关的错误（账号服务器连不上、令牌过期了……）。
    account_error: Option<String>,
    /// 设备凭据的原始字节（会合报文 `/R4` 里带的就是它）。
    ///
    /// **没有它就进不了组**：房间号只是「组」的钥匙，设备凭据才是
    /// 「你是哪台设备」的证明（同一账号的设备之间也不能冒名）。
    credential: Option<Vec<u8>>,
    /// **算好的房间号**（账号体系：`derive_room_id(room_key, account_id)`）。
    ///
    /// 服务端按账号记录里的房间号认人 —— 所以这里给的是算好的值，
    /// 不是「让链路层再派生一遍口令」。
    /// `None` = 老模式（按房间口令派生）。
    room_id: Option<String>,
    /// 账号的**房间密钥**（`room_key`）。
    ///
    /// **它是链路层握手的共同秘密**：QUIC 握手后双方用同一个密钥做证明
    /// （`quic::authenticate(&conn, cfg.room, …)`）——
    /// 两端不一致的话，握手直接被拒（对方显示「离线」链路永远建不起来）。
    ///
    /// **必须和守护进程用同一个**：守护进程（桌面端）用的是 `room_key`
    /// （见 `crates/meshlink-daemon/src/app.rs`）。
    room_key: Option<String>,
    /// 本机别名（账号体系下 = 账号里的设备名）。
    alias: String,
}

/// 「protect 钩子」的状态。
///
/// 钩子只能**记下失败**（它跑在链路层的线程里），由 `start()` 在装完钩子后
/// **立刻检查**：主通道（0 号）被拒了就直接失败——不然界面显示「已入网」，
/// 而包全被自己的虚拟网卡绕回来，链路根本不通。
#[cfg(unix)]
#[derive(Debug, Default)]
struct ProtectState {
    /// 被拒绝的次数。
    failures: u64,
    /// 最后一次被拒绝的原因。
    last: Option<String>,
}

impl AppState {
    /// 数据目录（节点 ID、配置、更新包都在这儿）。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 新建状态。
    pub fn new(dir: PathBuf, node_id: String) -> Self {
        // 磁盘上的组网参数（`config.json`）要读进来：
        // App 被系统杀掉后重开，靠它恢复到上次的网络
        // （读配置 → 重新申请 VPN → 重新入网）。
        // 配置坏了不当回事（只是「没加入过网络」），别把 App 卡在起不来。
        let stored = Config::load(&dir).ok();
        // 「用户离开过网络」= 配置文件在，但里面没有组号。
        // （离开 = 停链路层、**保留账号**；所以凭据还在，只是不自动入网。）
        let left = stored
            .as_ref()
            .is_some_and(|config| config.room.trim().is_empty());
        let mut config = stored.filter(|config| !config.room.trim().is_empty());

        // 账号凭据：数据目录里有 → **自动登录**（不用再输密码）。
        //
        // 账号服务器连不上也不要紧：凭据在本地，入网不依赖账号服务器
        // （账号服务器只管「你是谁」，会合服务器才管「组网」）。
        let account = load_account(&dir).ok().flatten();
        let mut logged_in = false;
        let mut credential = None;
        let mut node_id = node_id;
        let mut alias = config
            .as_ref()
            .map(|config| config.alias.clone())
            .unwrap_or_default();
        let mut room_id = None;
        let mut room_key = None;
        if let Some(file) = account.as_ref() {
            logged_in = true;
            credential = file.device.credential_bytes().ok();
            // 房间号是**算好的**（不是从口令再派生一遍）。
            //
            // **用 core 的 [`room_id_of`]**（唯一的一份推导）：它认得
            // 「选了共享网络」的情况（房间号由网络密钥 + 网络 id 派生）。
            //
            // 以前安卓端**只按账号 id 派生**，于是「桌面端进了共享网络、
            // 安卓端还在个人房间」—— 两台设备在不同的房间里，互相看不见。
            room_id = Some(room_id_of(file));
            // 房间密钥：链路层握手的共同秘密（要和守护进程一致）。
            room_key = Some(file.room_key.clone());
            // 别名 = 账号里的设备名（账号体系下设备名就是这台机器的名字）。
            alias = file.device.name.clone();
            // 节点 ID = 账号里的设备 ID（服务端分配的）——
            // 不换的话会合服务器会把这个注册当「冒名」丢掉。
            if file.device.id != node_id {
                tracing::info!("节点 ID 用账号里的设备 ID：{}", file.device.id);
                if let Err(err) = write_node_id(&dir, &file.device.id) {
                    tracing::warn!("写节点 ID 文件失败：{err}");
                }
                node_id = file.device.id.clone();
            }
            if left {
                tracing::info!("用户离开过网络：账号还在，但不自动入网");
            } else {
                // 自动入网：组号从 `room_key` + `account_id` 派生（不再是口令）。
                match link_config_of(file) {
                    Ok(link_config) => {
                        if let Err(err) = link_config.save(&dir) {
                            tracing::warn!("写组网配置失败：{err}");
                        }
                        config = Some(link_config);
                    }
                    Err(err) => {
                        tracing::warn!("算不出会合服务器地址（不自动入网）：{err}");
                    }
                }
            }
        }
        Self {
            dir,
            inner: Mutex::new(Inner {
                phase: Phase::Idle,
                node_id,
                config,
                manager: None,
                manager_key: None,
                mesh: None,
                tun: None,
                mtu: TUN_MTU,
                tun_seen: false,
                iface_probe: true,
                #[cfg(unix)]
                protect: None,
                account,
                logged_in,
                account_devices: Vec::new(),
                account_error: None,
                credential,
                room_id,
                room_key,
                alias,
            }),
            revoke: Arc::new(Mutex::new(None)),
            start_lock: tokio::sync::Mutex::new(()),
            account_client: tokio::sync::Mutex::new(None),
        }
    }

    /// 锁（锁中毒了就直接 panic —— 那说明代码有 bug，不是运行时能补救的）。
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().expect("状态锁中毒了")
    }

    /// 当前的链路层（没上线时是 `None`）。
    ///
    /// 串流远程桌面要用它开流（**安卓端在进程内持有链路层**，
    /// 不像桌面端要经守护进程代开）。
    pub fn manager(&self) -> Option<Arc<meshlink_core::link::manager::Manager>> {
        self.lock().manager.clone()
    }

    /// 有没有可用的组网配置（有房间口令才算）。
    pub fn has_config(&self) -> bool {
        let inner = self.lock();
        inner
            .config
            .as_ref()
            .is_some_and(|config| !config.room.trim().is_empty())
    }

    /// IP 泵的统计（在线时才有）。
    pub fn mesh_stats(&self) -> Option<MeshStats> {
        self.lock().mesh.as_ref().map(|mesh| mesh.stats())
    }

    /// 当前状态（给 `get_status` 与状态事件用）。
    pub fn status(&self) -> Status {
        let inner = self.lock();
        let online = matches!(inner.phase, Phase::Online);
        let config = inner.config.as_ref();
        let room = config
            .map(|config| config.room.trim().to_string())
            .filter(|room| !room.is_empty());
        let alias = inner.alias.clone();
        // 虚拟 IP / 公网映射是链路层给的，会随时间变（会合服务器 `/Y` 下发）。
        let vip = if online {
            inner.manager.as_ref().and_then(|manager| manager.vip())
        } else {
            None
        };
        let public = if online {
            inner.manager.as_ref().and_then(|manager| manager.public())
        } else {
            None
        };
        let tun = if online {
            inner.tun.as_ref().map(|tun| TunStatus {
                iface: tun.iface().to_string(),
                addr: vip.unwrap_or(Ipv4Addr::UNSPECIFIED),
                mtu: inner.mtu,
            })
        } else {
            None
        };
        // 出错时的原因：`Status` 没有「错误」字段，借 `conflict` 那个
        // （界面把它当警告条显示）——总比界面光秃秃的强。
        let conflict = match &inner.phase {
            Phase::Failed(message) => Some(message.clone()),
            _ => inner.account_error.clone(),
        };
        Status {
            joined: online,
            room,
            node_id: inner.node_id.clone(),
            alias,
            vip,
            public,
            tun,
            // 安卓上虚拟网段是 VpnService 自己管的（addRoute），
            // 路由冲突由系统提示，这里不重复报。
            conflict,
            version: env!("CARGO_PKG_VERSION").to_string(),
            // 登录与入网是**两回事**：登录了但还没给 VPN 授权时，
            // 这里 `logged_in = true` 而 `tun = None` ——
            // 界面据此显示「已登录，等待 VPN 授权」。
            logged_in: inner.logged_in,
            account: inner.account.as_ref().map(account_info_of),
            // 安卓不需要放行入站 UDP（系统不拦应用的 UDP）。
            firewall: None,
            join_rejected: None,
            // 当前所在的共享网络（没有 = 账号自己的房间）。
            network_id: inner
                .account
                .as_ref()
                .and_then(|account| account.network_id.clone()),
            server_connected: None,
        }
    }

    /// 设备列表（**账号的设备全集** + 链路层的在线信息）。
    ///
    /// 账号 API 不可达时退回链路层的成员表（**不能整个列表变空**）。
    pub fn devices(&self) -> Vec<Device> {
        let local = self.local_devices();
        let (account_devices, node_id) = {
            let inner = self.lock();
            (inner.account_devices.clone(), inner.node_id.clone())
        };
        meshlink_core::api::account::merge_devices(&account_devices, &local, &node_id)
    }

    /// 链路层的成员表（本机 + 房间里的其它成员）。
    ///
    /// 这是**在线**的那一半；离线设备只有账号 API 知道。
    fn local_devices(&self) -> Vec<Device> {
        let inner = self.lock();
        let Some(manager) = inner.manager.as_ref() else {
            return Vec::new();
        };
        let links = manager.links();
        let mut devices = Vec::new();
        // 本机排第一个。
        devices.push(Device {
            id: inner.node_id.clone(),
            alias: inner
                .config
                .as_ref()
                .map(|config| config.alias.clone())
                .unwrap_or_default(),
            vip: manager.vip(),
            online: true,
            path: None,
            path_family: None,
            is_self: true,
            // 本机没有「对端链路」，延迟与流量没有意义。
            rtt_ms: None,
            tx_bytes: 0,
            rx_bytes: 0,
        });
        for member in manager.members() {
            let link = links.iter().find(|link| link.peer_id == member.id);
            // **「在线」与「链路」分开**：成员在表里 = 它在这张网里（在线），
            // 链路的强弱由 `path` 表达（直连 / 中继 / 连接中）。
            let path = match link {
                Some(link) => match link.state {
                    LinkState::Connected => Some(path_label(link.path.kind).to_string()),
                    LinkState::Dialing => Some("connecting".to_string()),
                    LinkState::Closed => None,
                },
                None => None,
            };
            devices.push(Device {
                id: member.id.clone(),
                alias: if member.alias.is_empty() {
                    member.id.clone()
                } else {
                    member.alias.clone()
                },
                vip: member.vip,
                online: true,
                path,
                // **地址族**：只有直连才有（`ipv4` / `ipv6`），中继路径没有这回事。
                path_family: link.and_then(|link| link.path.path_family().map(str::to_string)),
                is_self: false,
                // **延迟与流量**：链路的实时统计（链断了就没有了）。
                rtt_ms: link.and_then(|link| link.rtt_ms),
                tx_bytes: link.map(|link| link.tx_bytes).unwrap_or(0),
                rx_bytes: link.map(|link| link.rx_bytes).unwrap_or(0),
            });
        }
        devices
    }

    /// 写组网参数（并落盘）。
    pub fn write_config(&self, config: Config) -> Result<(), BridgeError> {
        config
            .save(&self.dir)
            .map_err(|err| BridgeError::api(format!("写配置失败：{err}")))?;
        let mut inner = self.lock();
        inner.config = Some(config);
        // 老流程（房间口令）：房间号由链路层按口令派生，
        // 不能拿账号体系算好的那个房间号。
        inner.room_id = None;
        inner.room_key = None;
        Ok(())
    }

    /// 改本机别名（别名规则只有一份：core 的 `clamp_alias`）。
    pub fn set_alias(&self, alias: &str) -> Result<(), BridgeError> {
        let alias = config::clamp_alias(alias).map_err(|err| BridgeError::api(err.to_string()))?;
        let mut inner = self.lock();
        {
            let Some(config) = inner.config.as_mut() else {
                return Err(BridgeError::not_joined("还没加入网络"));
            };
            config.alias = alias.clone();
            config
                .save(&self.dir)
                .map_err(|err| BridgeError::api(format!("写配置失败：{err}")))?;
        }
        inner.alias = alias;
        Ok(())
    }

    // ------------------------------------------------------------------ //
    // 账号
    // ------------------------------------------------------------------ //

    /// 是否已登录账号（本地有凭据就算）。
    pub fn logged_in(&self) -> bool {
        self.lock().logged_in
    }

    /// 账号信息（状态里报给用户看的）。
    pub fn account_info(&self) -> Option<AccountInfo> {
        self.lock().account.as_ref().map(account_info_of)
    }

    /// 登录 / 注册。
    ///
    /// 时序：
    ///
    /// 1. 账号服务器地址（空 → 默认地址）；
    /// 2. 连账号服务器（core 的 `AccountClient`，TOFU 记下证书指纹）；
    /// 3. 登录（`login`）或注册（`register`）——**口令不上网**（只上网 `proof`）；
    /// 4. 凭据写进 `<数据目录>/account.json`；
    /// 5. 组号 = `derive_room_id(room_key, account_id)` → 写组网参数
    ///    （会合服务器地址 + 组号 + 设备名）；
    /// 6. 拉一次账号的设备列表（拉不到就退回链路层的成员表）；
    /// 7. **后台**起链路层（入网要弹系统 VPN 授权框，所以不能挡着登录命令）。
    ///
    /// **登录与入网是分开的**：登录成功但用户还没给 VPN 授权时，
    /// 状态是「已登录（`logged_in = true`）但没入网（`tun = None`）」。
    #[allow(clippy::too_many_arguments)]
    pub async fn login_account<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        username: &str,
        password: &str,
        device_name: &str,
        server: Option<&str>,
        register: bool,
        network_id: Option<&str>,
    ) -> Result<(), BridgeError> {
        let username = username.trim();
        if username.is_empty() {
            return Err(BridgeError::api("用户名不能为空"));
        }
        if password.is_empty() {
            return Err(BridgeError::api("密码不能为空"));
        }
        let server = resolve_server(server)?;
        let node_id = self.lock().node_id.clone();
        let device_name =
            resolve_device_name(device_name, &node_id, &system_device_name(app).await);

        // 2. 连账号服务器（TOFU：首次接受证书并把指纹记下来）。
        let mut client = with_account_timeout(AccountClient::new_in(&server, &self.dir)).await?;

        // 3. 登录 / 注册。
        let session = if register {
            with_account_timeout(client.register(username, password, &device_name)).await?
        } else {
            with_account_timeout(client.login(username, password, &device_name)).await?
        };

        // 4. 凭据落盘（`account.json`：会话令牌 + 设备凭据）。
        //
        //    **默认进账号自己的房间**（与桌面端一致）：登录不自动跳进
        //    共享网络 —— 那样会让同账号的设备被拆散到不同的房间里
        //    （安卓端进了、安卓端没进 → 互相看不见）。
        //    共享网络是**显式**切换过去的。
        let mut file = session.to_file(&server, &client.tls_fingerprint());
        if let Some(network_id) = network_id {
            let wanted = network_id.trim();
            if !wanted.is_empty() {
                let network = session
                    .networks
                    .iter()
                    .find(|network| network.id == wanted)
                    .ok_or_else(|| BridgeError::api(format!("没有这个共享网络（{wanted}）")))?;
                file.room_key = network.room_key.clone();
                file.network_id = Some(network.id.clone());
            }
        }
        save_account(&self.dir, &file).map_err(|err| BridgeError::account(&err))?;
        tracing::info!(
            "账号已{}：{}（设备 {} / {}）",
            if register { "注册" } else { "登录" },
            file.username,
            file.device.name,
            file.device.id
        );

        // 5. 组号与组网参数。
        let credential = file.device.credential_bytes().ok();
        // 节点 ID 换成账号里的设备 ID（**必须换**：
        // 会合服务器校验 `/R4` 时要「报上来的 id 与账号里的设备一致」）。
        self.adopt_node_id(&file.device.id);
        {
            let mut inner = self.lock();
            inner.account = Some(file.clone());
            inner.logged_in = true;
            inner.credential = credential;
            // 房间号 = **core 的 [`room_id_of`]**（算好的，不重派生；
            // 共享网络与个人房间两套规则都在里面）。
            inner.room_id = Some(room_id_of(&file));
            // 房间密钥：链路层握手的共同秘密（要和守护进程一致）。
            inner.room_key = Some(file.room_key.clone());
            inner.account_devices.clear();
            inner.account_error = None;
            // 别名 = 账号里的设备名。
            inner.alias = file.device.name.clone();
        }
        self.write_link_config(&file)?;

        // 客户端缓存起来（后面的设备列表 / 改名 / 移除都用它）。
        *self.account_client.lock().await = Some((server, Arc::new(client)));

        // 6. 账号的设备列表（拉不到不算失败：列表会退回链路层的成员表）。
        if let Err(err) = self.refresh_account_devices().await {
            tracing::warn!("拉账号的设备列表失败：{err}");
        }

        // 7. 入网（**后台**：VPN 授权要弹系统授权框，不能挡着登录命令）。
        self.spawn_join(app);
        Ok(())
    }

    /// 把节点 ID 换成账号里的设备 ID（并落盘）。
    ///
    /// **账号体系下节点 ID 就是设备 ID**：设备 ID 是服务端分配的，
    /// 而会合服务器校验 `/R4`（注册报文）时要「报上来的 id 与账号里的
    /// 设备一致」——不换的话这个注册会被当成「冒名」丢掉。
    fn adopt_node_id(&self, id: &str) {
        let id = id.trim();
        if id.is_empty() {
            return;
        }
        {
            let mut inner = self.lock();
            if inner.node_id == id {
                return;
            }
            tracing::info!("节点 ID 换成账号里的设备 ID：{id}");
            inner.node_id = id.to_string();
        }
        if let Err(err) = write_node_id(&self.dir, id) {
            tracing::warn!("写节点 ID 文件失败：{err}");
        }
    }

    /// 登出：令牌作废 + 清凭据 + 停链路层。
    ///
    /// 账号服务器连不上也要清本地凭据（本地那份才是「登录没过期」的真相）。
    pub async fn logout_account<R: Runtime>(&self, app: &AppHandle<R>) -> Result<(), BridgeError> {
        // 1. 通知账号服务器（令牌作废）——尽力而为。
        //
        //    （先把凭据**拷出来**再 await：锁不能跨 await 持有。）
        let stored = self.lock().account.clone();
        if let Some(file) = stored {
            match self.client(&file.server).await {
                Ok(client) => {
                    if let Err(err) = with_account_timeout(client.logout(&file.token)).await {
                        tracing::warn!("账号服务器注销失败（本地凭据照样清掉）：{err}");
                    }
                }
                Err(err) => {
                    tracing::warn!("连不上账号服务器（本地凭据照样清掉）：{err}");
                }
            }
        }
        // 2. 清凭据文件。
        clear_account(&self.dir).map_err(|err| BridgeError::account(&err))?;
        // 3. 清状态。
        {
            let mut inner = self.lock();
            inner.account = None;
            inner.logged_in = false;
            inner.credential = None;
            inner.room_id = None;
            inner.room_key = None;
            inner.account_devices.clear();
            inner.account_error = None;
        }
        // 4. 停链路层 + 断 VPN（= 离开网络；组网参数也清掉，
        //    不然 App 一重启又自动入网了 —— 用户明明说了「登出」）。
        self.leave(app).await?;
        tracing::info!("已登出");
        Ok(())
    }

    /// 给账号里的某台设备改名。
    ///
    /// 改的是**账号里**的名字（服务端那份）——所以对端也能看到。
    /// 本机设备改名时，本地的凭据文件 / 状态 / 组网参数也跟着改。
    pub async fn rename_device(&self, device_id: &str, name: &str) -> Result<(), BridgeError> {
        let file = self
            .lock()
            .account
            .clone()
            .ok_or_else(|| BridgeError::not_joined("还没登录账号"))?;
        // 名字规则只有一份（core 的 `clamp_alias`）。
        let name = config::clamp_alias(name).map_err(|err| BridgeError::api(err.to_string()))?;
        let client = self.client(&file.server).await?;
        with_account_timeout(client.rename(&file.token, device_id, &name)).await?;
        // 本机设备改名 → 凭据文件里的名字也要改（不然下次启动又变回去了）。
        if device_id == file.device.id {
            let mut updated = file.clone();
            updated.device.name = name.clone();
            save_account(&self.dir, &updated).map_err(|err| BridgeError::account(&err))?;
            let mut inner = self.lock();
            inner.account = Some(updated);
            inner.alias = name.clone();
            if let Some(config) = inner.config.as_mut() {
                config.alias = name.clone();
                if let Err(err) = config.save(&self.dir) {
                    tracing::warn!("写组网配置失败：{err}");
                }
            }
        }
        // 刷新设备列表（名字要立刻在列表里看到）。
        if let Err(err) = self.refresh_account_devices().await {
            tracing::warn!("拉账号的设备列表失败：{err}");
        }
        Ok(())
    }

    /// 移除账号里的某台设备（**该设备的凭据立即失效**）。
    ///
    /// 移除的是本机时 → 本地也登出（不然下次启动会拿废凭据去入网）。
    pub async fn remove_device<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        device_id: &str,
    ) -> Result<(), BridgeError> {
        let file = self
            .lock()
            .account
            .clone()
            .ok_or_else(|| BridgeError::not_joined("还没登录账号"))?;
        let client = self.client(&file.server).await?;
        with_account_timeout(client.remove(&file.token, device_id)).await?;
        if device_id == file.device.id {
            tracing::info!("本机设备被移出账号：本地登出");
            self.logout_account(app).await?;
            return Ok(());
        }
        if let Err(err) = self.refresh_account_devices().await {
            tracing::warn!("拉账号的设备列表失败：{err}");
        }
        Ok(())
    }

    /// 拉一次账号的设备列表（**全集**：含离线设备）。
    ///
    /// **拉不到不报错**：账号服务器连不上时，设备列表退回链路层的成员表。
    ///
    /// ## 在共享网络里要查「整个网络」的设备（2026-11-26 修的真 bug）
    ///
    /// 「有哪些设备」在个人房间里 = 本账号的设备（`/api/devices`）；
    /// 在**共享网络**里 = **所有成员**的设备（`/api/networks/devices`）——
    /// 共享网络的意义就是「多个人各自的设备都在同一张网里」。
    pub async fn refresh_account_devices(&self) -> Result<(), BridgeError> {
        let Some(file) = self.lock().account.clone() else {
            return Ok(());
        };
        let client = self.client(&file.server).await?;
        // 共享网络里查全网的设备；个人房间查本账号的设备。
        let network_id = file.network_id.clone();
        let fetched = async {
            match network_id.as_deref() {
                Some(network_id) => client.network_devices(&file.token, network_id).await,
                None => client.devices(&file.token).await,
            }
        };
        // 令牌过期了要单独认出来（→ 「没登录，请重新登录」），所以这里
        // 不用 `with_account_timeout`（它把错误都归一化了）。
        match tokio::time::timeout(ACCOUNT_TIMEOUT, fetched).await {
            Ok(Ok(devices)) => {
                let mut inner = self.lock();
                inner.account_devices = devices;
                inner.account_error = None;
                inner.logged_in = true;
                Ok(())
            }
            Ok(Err(AccountError::Unauthorized)) => {
                // 令牌过期了（服务器把会话作废了）→ 标记成「没登录」，
                // 让用户知道要重新登录。
                let mut inner = self.lock();
                inner.logged_in = false;
                inner.account_error = Some("登录已过期了，请重新登录".to_string());
                Err(BridgeError::api("登录已过期了，请重新登录"))
            }
            Ok(Err(err)) => {
                // 连不上：保留上一次拉到的列表（列表退回链路层的成员表）。
                let message = BridgeError::account(&err).message().to_string();
                let mut inner = self.lock();
                if inner.account_error.is_none() {
                    inner.account_error = Some(message.clone());
                }
                Err(BridgeError::api(message))
            }
            Err(_) => {
                let message = format!("账号服务器没响应（{ACCOUNT_TIMEOUT:?} 超时）");
                let mut inner = self.lock();
                if inner.account_error.is_none() {
                    inner.account_error = Some(message.clone());
                }
                Err(BridgeError::api(message))
            }
        }
    }

    /// 取账号客户端（按服务器地址缓存；没有就连一次）。
    async fn client(&self, server: &str) -> Result<Arc<AccountClient>, BridgeError> {
        let mut guard = self.account_client.lock().await;
        if let Some((addr, client)) = guard.as_ref()
            && addr == server
        {
            return Ok(client.clone());
        }
        let client =
            Arc::new(with_account_timeout(AccountClient::new_in(server, &self.dir)).await?);
        *guard = Some((server.to_string(), client.clone()));
        Ok(client)
    }

    /// 按账号写组网参数（会合服务器 + 派生的组号 + 设备名）。
    fn write_link_config(&self, file: &AccountFile) -> Result<(), BridgeError> {
        let config = link_config_of(file).map_err(BridgeError::api)?;
        config
            .save(&self.dir)
            .map_err(|err| BridgeError::api(format!("写配置失败：{err}")))?;
        let mut inner = self.lock();
        inner.config = Some(config);
        inner.room_id = Some(room_id_of(file));
        inner.room_key = Some(file.room_key.clone());
        Ok(())
    }

    // ------------------------------------------------------------------ //
    // 共享网络
    // ------------------------------------------------------------------ //

    /// 我加入的共享网络。
    pub async fn list_networks(&self) -> Result<Vec<AccountNetwork>, BridgeError> {
        let file = self
            .lock()
            .account
            .clone()
            .ok_or_else(|| BridgeError::not_joined("还没登录账号"))?;
        let client = self.client(&file.server).await?;
        with_account_timeout(client.networks(&file.token)).await
    }

    /// 创建一个共享网络（**建完就进去**）。
    pub async fn create_network<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        name: &str,
    ) -> Result<AccountNetwork, BridgeError> {
        let file = self
            .lock()
            .account
            .clone()
            .ok_or_else(|| BridgeError::not_joined("还没登录账号"))?;
        let client = self.client(&file.server).await?;
        let network = with_account_timeout(client.create_network(&file.token, name)).await?;
        self.enter_network(app, &network).await?;
        Ok(network)
    }

    /// 用加入口令加入一个共享网络（**加完就进去**）。
    pub async fn join_network<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        join_key: &str,
    ) -> Result<AccountNetwork, BridgeError> {
        let file = self
            .lock()
            .account
            .clone()
            .ok_or_else(|| BridgeError::not_joined("还没登录账号"))?;
        let client = self.client(&file.server).await?;
        let network = with_account_timeout(client.join_network(&file.token, join_key)).await?;
        self.enter_network(app, &network).await?;
        Ok(network)
    }

    /// 退出（或解散）一个共享网络。
    ///
    /// **退出的正好是当前所在的网络** → 自动切回账号自己的房间。
    pub async fn leave_network<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        network_id: &str,
    ) -> Result<(), BridgeError> {
        let file = self
            .lock()
            .account
            .clone()
            .ok_or_else(|| BridgeError::not_joined("还没登录账号"))?;
        let client = self.client(&file.server).await?;
        with_account_timeout(client.leave_network(&file.token, network_id)).await?;
        if self
            .lock()
            .account
            .as_ref()
            .and_then(|account| account.network_id.as_deref())
            == Some(network_id)
        {
            self.switch_to_personal_room(app).await?;
        }
        Ok(())
    }

    /// 切换到另一个共享网络（**不用密码**）。
    pub async fn switch_network<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        network_id: &str,
    ) -> Result<(), BridgeError> {
        let networks = self.list_networks().await?;
        let network = networks
            .into_iter()
            .find(|network| network.id == network_id)
            .ok_or_else(|| BridgeError::api(format!("没有这个共享网络（{network_id}）")))?;
        self.enter_network(app, &network).await?;
        Ok(())
    }

    /// **切回账号自己的房间**（共享网络的“个人默认网络”）。
    pub async fn switch_to_personal_room<R: Runtime>(
        &self,
        app: &AppHandle<R>,
    ) -> Result<(), BridgeError> {
        let updated = {
            let mut inner = self.lock();
            let mut file = inner
                .account
                .clone()
                .ok_or_else(|| BridgeError::not_joined("还没登录账号"))?;
            // 房间密钥换回**账号自己的**那份（`own_room_key`）。
            file.room_key = own_room_key_of(&file).to_string();
            file.network_id = None;
            inner.account = Some(file.clone());
            inner.room_id = Some(room_id_of(&file));
            inner.room_key = Some(file.room_key.clone());
            file
        };
        save_account(&self.dir, &updated).map_err(|err| BridgeError::account(&err))?;
        self.write_link_config(&updated)?;
        // 组号变了 → 链路层要重建（否则它还向**旧房间**注册）。
        self.restart_link_layer(app).await?;
        Ok(())
    }

    /// **进入一个共享网络**（换房间密钥 + 重建链路层）。
    async fn enter_network<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        network: &AccountNetwork,
    ) -> Result<(), BridgeError> {
        let updated = {
            let mut inner = self.lock();
            let mut file = inner
                .account
                .clone()
                .ok_or_else(|| BridgeError::not_joined("还没登录账号"))?;
            // 自己的房间密钥保留着（第一次用共享网络时它就是现有的 room_key）。
            file.own_room_key = own_room_key_of(&file).to_string();
            file.room_key = network.room_key.clone();
            file.network_id = Some(network.id.clone());
            inner.account = Some(file.clone());
            inner.room_id = Some(room_id_of(&file));
            inner.room_key = Some(file.room_key.clone());
            file
        };
        save_account(&self.dir, &updated).map_err(|err| BridgeError::account(&err))?;
        self.write_link_config(&updated)?;
        // 组号变了 → 链路层要重建（否则它还向**旧房间**注册）。
        self.restart_link_layer(app).await?;
        Ok(())
    }

    /// **重建链路层**（换房间时用）。
    ///
    /// 旧链路层不停掉的话，它会继续向**旧房间**注册 —— 房间里多一个幽灵成员，
    /// 而且界面显示的还是旧房间的设备列表。
    ///
    /// **虚拟网卡也要重建**：组号变了，重新入网后**虚拟 IP 可能不同**
    /// （服务端按「房间 + 设备」分配），网卡地址要跟着改。
    async fn restart_link_layer<R: Runtime>(&self, app: &AppHandle<R>) -> Result<(), BridgeError> {
        // 1. 停泵、丢网卡、停链路层（顺序与 [`AppState::leave`] 一样）。
        let manager = {
            let mut inner = self.lock();
            if let Some(mesh) = inner.mesh.take() {
                mesh.stop();
            }
            // 丢掉网卡句柄 → fd 被关掉 → 虚拟网卡拆了。
            inner.tun = None;
            inner.tun_seen = false;
            inner.manager_key = None;
            inner.manager.take()
        };
        if let Some(manager) = manager {
            tracing::info!("换房间：停掉旧的链路层");
            manager.shutdown().await;
        }
        // 2. 重新入网（VPN 已授权时不会再弹系统框）。
        self.start(app).await
    }

    /// 起链路层（**后台**）：入网要弹系统 VPN 授权框，不能挡着命令。
    pub fn spawn_join<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>) {
        let state = self.clone();
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(err) = state.start(&app).await {
                // 失败不致命：账号已经登录了（`logged_in = true`），
                // 界面据此显示「已登录，等待 VPN 授权」。
                tracing::warn!("入网失败：{err}");
            }
        });
    }

    /// 链路层的配置。
    ///
    /// `extra_candidates` = **平台自己收集的候选地址**（安卓端用它补上
    /// 被 SELinux 拦掉的局域网 IPv4 地址，见 `ManagerConfig::extra_candidates`）。
    fn manager_config(
        &self,
        config: &Config,
        alias: &str,
        extra_candidates: Vec<IpAddr>,
    ) -> ManagerConfig {
        // 房间号与设备凭据（账号体系）：
        //
        // * `room_id` = **算好的**房间号（core 的 `room_id_of`）。
        //   服务端按账号记录里的房间号认人 —— 不能再让链路层按口令派生一遍。
        // * `credential` = 设备凭据（会合报文 `/R4` 的最后一个字段）。
        //   **没有它就进不了组**：房间号只是「组」的钥匙，设备凭据才是
        //   「你是哪台设备」的证明（同一账号的设备之间也不能冒名）。
        let (room_id, room_key, credential, node_id) = {
            let inner = self.lock();
            (
                inner.room_id.clone(),
                inner.room_key.clone().unwrap_or_default(),
                inner.credential.clone().unwrap_or_default(),
                inner.node_id.clone(),
            )
        };
        ManagerConfig {
            servers: vec![config.server],
            // 中继的 **IP**：端口是会合服务器按「每对节点一个」下发的，这里的端口没用。
            // 默认用会合服务器的 IP（中继与会合同机部署）。
            relay: Some(config.server),
            // **握手的共同秘密**：账号的 `room_key`（守护进程也用它）——
            // 两端必须一致，否则握手认证失败、链路建不起来。
            room: room_key,
            room_id,
            credential,
            id: node_id,
            alias: alias.to_string(),
            bind: "0.0.0.0:0".parse().expect("固定地址"),
            budget: control::Budget::DEFAULT,
            upgrade_window: UPGRADE_WINDOW,
            upgrade: true,
            stun: stun::DEFAULT_SERVERS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            nat_override: None,
            // **默认开 IPv6 直连通道**：本机有公网 IPv6 时可以走 IPv6 直连。
            // 绑不上只记一条 INFO，不影响启动。
            bind_v6: meshlink_core::link::manager::DEFAULT_BIND_V6,
            v6_override: None,
            extra_candidates,
        }
    }

    /// 起内嵌守护逻辑：申请授权 → 链路层 → 钩子 → 虚拟 IP → 虚拟网卡 → IP 泵。
    ///
    /// 已经在网里就直接返回（幂等）。
    ///
    /// **整个过程是串行的**（`start_lock`）：自动恢复任务与用户点的
    /// `join` / `start_daemon` 可能撞上，撞上就会起两套链路层、建两个 TUN。
    pub async fn start<R: Runtime>(&self, app: &AppHandle<R>) -> Result<(), BridgeError> {
        // 重入保护：已经在起网就直接返回，别再起一套。
        let _guard = match self.start_lock.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                let phase = self.lock().phase.clone();
                if matches!(phase, Phase::Online) {
                    return Ok(());
                }
                tracing::info!("已经在起网了（当前阶段 {phase:?}），忽略这次重复请求");
                return Err(BridgeError::api("正在入网中，请稍候"));
            }
        };

        if matches!(self.lock().phase, Phase::Online) {
            return Ok(());
        }
        {
            // 拿到锁了：阶段还停在 Starting 说明上一次起网中途挂了（没跑到终态），
            // 清一下再来（不然界面会永远显示「正在起网」）。
            let mut inner = self.lock();
            if matches!(inner.phase, Phase::Starting) {
                tracing::warn!("上一次的起网没有走到终态，重新来一次");
                inner.phase = Phase::Idle;
            }
        }
        let config = {
            let inner = self.lock();
            inner.config.clone()
        }
        .ok_or_else(|| BridgeError::not_joined("还没加入网络：先填服务器、房间口令与别名"))?;
        // 上一轮的「系统撤销了 VPN」通知作废（这一轮重新开始）。
        *self.revoke.lock().expect("撤销通知锁中毒了") = None;
        if config.room.trim().is_empty() {
            return Err(BridgeError::not_joined("还没加入网络"));
        }
        // 别名：账号体系下用**账号里的设备名**（别的设备看到的名字）；
        // 没有账号时才退回本地配置里的别名（再不行就是节点 ID）。
        let alias = {
            let inner = self.lock();
            let from_account = inner.alias.clone();
            if from_account.trim().is_empty() {
                config::clamp_alias(&config.alias).unwrap_or_else(|_| inner.node_id.clone())
            } else {
                from_account
            }
        };

        self.lock().phase = Phase::Starting;

        let vpn = app.state::<vpn::Vpn<R>>().inner().clone();

        // 1. 系统授权（用户拒绝就停在这儿，不崩）。
        let prepared = vpn::prepare_vpn(&vpn)
            .await
            .map_err(|err| BridgeError::needs_admin(format!("申请 VPN 授权失败：{err}")))?;
        if !prepared {
            self.lock().phase = Phase::Failed("用户拒绝了 VPN 授权".to_string());
            return Err(BridgeError::needs_admin("用户拒绝了 VPN 授权"));
        }

        // 2. 链路层。房间 / 会合服务器变了就另起一个（旧的**停掉**，不然它会变成幽灵）。
        //
        //    注意：锁**不能**跨 `.await` 持有（那样 future 就不 Send 了，
        //    Tauri 的命令会拒收），所以每一步都单独拿锁、放锁。
        let key = (config.server, config.room.clone());
        let reuse = {
            let inner = self.lock();
            inner.manager.is_some() && inner.manager_key.as_ref() == Some(&key)
        };
        let manager = if reuse {
            self.lock().manager.clone().expect("刚判断过有")
        } else {
            // 旧的链路层停掉（`Manager::shutdown` 是幂等的）：
            // 不停的话它会继续向会合服务器注册，房间里多一个幽灵成员。
            let old = {
                let mut inner = self.lock();
                inner.manager_key = None;
                inner.manager.take()
            };
            if let Some(old) = old {
                tracing::info!("房间 / 会合服务器变了，停掉旧的链路层");
                old.shutdown().await;
            }
            // **补上本机的局域网地址**（安卓 11+ 的 SELinux 会拦掉 `if_addrs`，
            // Rust 侧只能拿到 `127.0.0.1` —— 少了局域网地址就直连不了）。
            let extra_candidates = local_candidates(vpn.clone()).await;
            match Manager::start(self.manager_config(&config, &alias, extra_candidates)).await {
                Ok(manager) => {
                    let mut inner = self.lock();
                    inner.manager_key = Some(key);
                    inner.manager = Some(manager.clone());
                    manager
                }
                Err(err) => {
                    self.lock().phase = Phase::Failed(format!("起链路层失败：{err}"));
                    return Err(BridgeError::daemon_down(format!("起链路层失败：{err}")));
                }
            }
        };

        // 3. 装「保护 socket」的钩子（安卓必须）。
        //
        //    **必须早于等虚拟 IP**：主通道（0 号）是 `Manager::start` 时就建好的，
        //    钩子装晚了它就有一段时间没被 protect —— 那段时间里发出去的包
        //    会被自己的虚拟网卡绕回来（链路根本建不起来）。
        //
        //    钩子会补跑一遍**已经建好**的通道（主通道就是 `Manager::start` 时建的），
        //    之后新建的通道也会自动过一遍。
        #[cfg(unix)]
        {
            let protect = Arc::new(Mutex::new(ProtectState::default()));
            let before = protect.lock().expect("protect 状态锁中毒了").failures;
            manager
                .board()
                .set_fd_hook(protect_hook(vpn.clone(), protect.clone()));

            // **立刻检查**：主通道被拒了就直接失败，别建网卡。
            let rejected = {
                let guard = protect.lock().expect("protect 状态锁中毒了");
                if guard.failures > before {
                    Some(
                        guard
                            .last
                            .clone()
                            .unwrap_or_else(|| "主通道被 protect 拒绝".to_string()),
                    )
                } else {
                    None
                }
            };
            if let Some(reason) = rejected {
                let message = format!("protect 失败：{reason}");
                tracing::error!("{message}（主通道没被保护，链路建不起来）");
                self.lock().phase = Phase::Failed(message.clone());
                return Err(BridgeError::api(message));
            }
            self.lock().protect = Some(protect);
        }

        // 4. 等虚拟 IP（会合服务器 `/Y` 下发）。
        let vip = match wait_vip(&manager, VIP_TIMEOUT).await {
            Ok(vip) => vip,
            Err(err) => {
                self.lock().phase = Phase::Failed(err.clone());
                return Err(BridgeError::api(err));
            }
        };
        tracing::info!("虚拟 IP {vip}");

        // 5~7：建虚拟网卡 + 起泵。
        //
        // 安卓是 Unix，TUN fd 是系统给的（`VpnService`），
        // 所以「接管已有 fd」与「socket 保护钩子」这两件事 Unix only。
        #[cfg(unix)]
        {
            // 5. 建 TUN（地址就是虚拟 IP）。
            //
            //    顺带把「系统撤销了 VPN」的回调通道交给 Kotlin：
            //    用户从系统设置里断开 VPN 时，`onRevoke()` 会往这个通道推消息。
            let revoke = self.revoke_channel();
            let (fd, iface) = match vpn::establish_vpn(
                &vpn,
                vip.to_string(),
                VIRTUAL_PREFIX,
                TUN_MTU as u32,
                revoke,
            )
            .await
            {
                Ok(handle) => handle,
                Err(err) => {
                    self.lock().phase = Phase::Failed(format!("建虚拟网卡失败：{err}"));
                    return Err(BridgeError::api(format!("建虚拟网卡失败：{err}")));
                }
            };

            // 6. 接管 fd（安卓上的 TUN 是系统给的，不能自己建）。
            //    网卡名由 Kotlin 侧告知（建网卡前后对比 `/sys/class/net` 找新出现的那个）。
            let tun = match TunIo::from_fd_with_name(fd, TUN_MTU, iface.as_deref()).await {
                Ok(tun) => Arc::new(tun),
                Err(err) => {
                    self.lock().phase = Phase::Failed(format!("接管虚拟网卡失败：{err}"));
                    return Err(BridgeError::api(format!("接管虚拟网卡失败：{err}")));
                }
            };

            // 7. IP 泵。
            let io: Arc<dyn PacketIo> = tun.clone();
            let mesh = Mesh::start(manager.clone(), io);

            // 8. **建网卡之后，再补一次 protect**（2026-11-26 修的真 bug）。
            //
            //    主通道（0 号）是在**建网卡之前**建好的 —— 那时虚拟网卡还不存在，
            //    `protect(fd)` **会失败**（系统里没有 TUN 可绕）。
            //    ⇒ 主通道一直没被保护 → meshlink 自己的包被自己的虚拟网卡绕回来
            //    → **自吃自**，链路根本建不起来（界面显示「已入网」但数据不通）。
            //
            //    现在虚拟网卡已经在了，补跑一次 protect 就对了。
            #[cfg(unix)]
            {
                let before = {
                    let inner = self.lock();
                    inner
                        .protect
                        .as_ref()
                        .map(|state| state.lock().expect("protect 状态锁中毒了").failures)
                };
                if let Some(protect) = self.lock().protect.clone() {
                    manager.board().reprotect_all();
                    let after = protect.lock().expect("protect 状态锁中毒了").failures;
                    if before.is_some_and(|before| after > before) {
                        let message = "protect 补跑失败：主通道仍没被保护，链路会不通".to_string();
                        tracing::error!("{message}");
                        self.lock().phase = Phase::Failed(message.clone());
                        return Err(BridgeError::api(message));
                    }
                    tracing::info!("建网卡后已补跑 protect：socket 现在绕开虚拟网卡了");
                }
            }

            {
                let mut inner = self.lock();
                inner.mesh = Some(mesh);
                inner.tun = Some(tun);
                inner.mtu = TUN_MTU;
                inner.tun_seen = false;
                inner.phase = Phase::Online;
            }
            tracing::info!("已入网：虚拟 IP {vip}");
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = (vip, manager);
            Err(BridgeError::api(
                "虚拟网卡只支持 Unix 平台（安卓 / Linux / macOS）",
            ))
        }
    }

    /// 检查「VPN 还在不在」以及「泵还活着吗」。
    ///
    /// 安卓上用户从系统设置里断开 VPN 时，系统会把 TUN 接口拆掉 ——
    /// 这时界面不能还显示「在线」。三个信号（任何一个都能发现）：
    ///
    /// 1. **Kotlin 侧的撤销通知**（`onRevoke()` 推过来的）：最准；
    /// 2. **泵的存活标志**（[`Mesh::alive`]）：泵死了 = 数据面不通了；
    /// 3. **网卡接口还在不在**（`/sys/class/net/<iface>`）：兜底，
    ///    而且**只在确实见过这个接口之后**才算数（有些 ROM 上读不到）。
    ///
    /// 返回「刚刚翻成失败」没有（调用方据此断 VPN）。
    pub fn check_tun_alive(&self) -> bool {
        // 1. Kotlin 侧报「系统撤销了 VPN」。
        if let Some(reason) = self.take_revoked() {
            tracing::warn!("系统撤销了 VPN：{reason}");
            return self.fail(reason);
        }

        let mut inner = self.lock();
        let Some(mesh) = inner.mesh.clone() else {
            return false;
        };
        // 2. 泵还活着吗？（泵死了 = 数据面不通了）
        if !mesh.alive() {
            drop(inner);
            let reason = "VPN 已被系统断开".to_string();
            tracing::warn!("IP 泵已经退出（{reason}）");
            return self.fail(reason);
        }
        // 3. 网卡接口还在不在？
        if !inner.iface_probe {
            // 这个平台上 `/sys/class/net` 读不到 → 这条判据用不了。
            return false;
        }
        let Some(tun) = inner.tun.clone() else {
            return false;
        };
        let iface = tun.iface().to_string();
        if tun_alive(&iface) {
            inner.tun_seen = true;
            return false;
        }
        if !net_dir_readable() {
            // 目录都读不到（安卓的 SELinux 就是这样）→ 永久停用这条判据。
            inner.iface_probe = false;
            tracing::warn!(
                "读不到 /sys/class/net：接口名探测用不了（改用「撤销通知」与「泵的存活标志」）"
            );
            return false;
        }
        if !inner.tun_seen {
            // 从来没看见过它（有些 ROM 上 `/sys/class/net` 读不到）→ 不当回事。
            return false;
        }
        drop(inner);
        tracing::warn!("虚拟网卡不见了（用户可能从系统设置里断开了 VPN）");
        self.fail("VPN 已被系统断开".to_string())
    }

    /// 拿走「系统撤销了 VPN」的通知（拿过就没了）。
    fn take_revoked(&self) -> Option<String> {
        self.revoke.lock().expect("撤销通知锁中毒了").take()
    }

    /// 把状态翻成「失败」，停泵、丢网卡句柄。
    ///
    /// 返回 true = 刚刚翻成失败（调用方据此断 VPN）。
    fn fail(&self, reason: String) -> bool {
        let mut inner = self.lock();
        if !matches!(inner.phase, Phase::Online) {
            // 不在线就别乱翻状态（可能用户已经「离开」了，或者已经失败过了）。
            return false;
        }
        if let Some(mesh) = inner.mesh.take() {
            mesh.stop();
        }
        // 丢掉网卡句柄 → fd 被关掉 → 虚拟网卡拆了。
        inner.tun = None;
        inner.tun_seen = false;
        inner.phase = Phase::Failed(reason);
        true
    }

    /// 造一个「系统撤销了 VPN」的回调通道。
    ///
    /// Kotlin 侧 `MeshVpnService.onRevoke()` 会往这个通道推一条消息；
    /// 收到之后（状态推送循环每秒看一眼）状态就翻成「VPN 已被系统断开」。
    ///
    /// 返回的是 Tauri `Channel` 序列化后的字符串（`"__CHANNEL__:<id>"`），
    /// Kotlin 侧（Jackson）认得这个格式。
    #[cfg(unix)]
    fn revoke_channel(&self) -> Option<String> {
        let inbox = self.revoke.clone();
        let channel = tauri::ipc::Channel::<serde_json::Value>::new(move |body| {
            let reason = match body {
                tauri::ipc::InvokeResponseBody::Json(text) => {
                    serde_json::from_str::<serde_json::Value>(&text)
                        .ok()
                        .and_then(|value| {
                            value
                                .get("reason")
                                .and_then(|reason| reason.as_str())
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| "VPN 已被系统断开".to_string())
                }
                tauri::ipc::InvokeResponseBody::Raw(_) => "VPN 已被系统断开".to_string(),
            };
            let mut slot = inbox.lock().expect("撤销通知锁中毒了");
            if slot.is_none() {
                *slot = Some(reason);
            }
            Ok(())
        });
        serde_json::to_value(&channel)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
    }

    /// 离开网络：停泵、关网卡、停链路层、断 VPN。
    ///
    /// **链路层也停掉**（core 的 `Manager::shutdown()` 是幂等的）：
    /// 不停的话设备会以幽灵成员的身份留在房间里。
    ///
    /// 配置里的房间与别名也会清掉（与桌面端守护进程的行为一致）：
    /// 不然 App 一重启又自动入网了 —— 用户明明说了「离开」。
    pub async fn leave<R: Runtime>(&self, app: &AppHandle<R>) -> Result<(), BridgeError> {
        // 1. 停泵、丢网卡、清状态（锁内，**不 await**）。
        let manager = {
            let mut inner = self.lock();
            if let Some(mesh) = inner.mesh.take() {
                mesh.stop();
            }
            // 丢掉网卡句柄 → fd 被关掉 → 虚拟网卡拆了。
            inner.tun = None;
            inner.tun_seen = false;
            inner.phase = Phase::Idle;
            inner.manager_key = None;
            inner.manager.take()
        };
        // 2. 停链路层（**别在房间里留幽灵成员**）。
        if let Some(manager) = manager {
            tracing::info!("离开网络：停掉链路层");
            manager.shutdown().await;
        }
        // 3. 清配置（房间 / 别名）。
        {
            let mut inner = self.lock();
            if let Some(config) = inner.config.as_mut() {
                config.room.clear();
                config.alias.clear();
                if let Err(err) = config.save(&self.dir) {
                    tracing::warn!("离开网络后写配置失败：{err}");
                }
            }
        }
        // 4. 断 VPN（拆 TUN、停前台服务）。
        let vpn = app.state::<vpn::Vpn<R>>().inner().clone();
        if let Err(err) = vpn::stop_vpn(&vpn).await {
            tracing::warn!("断 VPN 失败：{err}");
        }
        // 5. 清掉「系统撤销了 VPN」的旧通知（别让上一轮的残留影响下一轮）。
        *self.revoke.lock().expect("撤销通知锁中毒了") = None;
        Ok(())
    }
}

// ------------------------------------------------------------------ //
// 账号相关的自由函数
// ------------------------------------------------------------------ //

/// 给账号 API 的调用加个超时（core 的客户端自己不带）。
///
/// 服务器不可达时（包被丢掉，不是拒绝连接）请求会一直挂着 ——
/// 界面上就会看到按钮永远转圈。
async fn with_account_timeout<T>(
    fut: impl std::future::Future<Output = Result<T, AccountError>>,
) -> Result<T, BridgeError> {
    match tokio::time::timeout(ACCOUNT_TIMEOUT, fut).await {
        Ok(result) => result.map_err(|err| BridgeError::account(&err)),
        Err(_) => Err(BridgeError::api(format!(
            "账号服务器没响应（{ACCOUNT_TIMEOUT:?} 超时）"
        ))),
    }
}

/// **本机的局域网 IPv4 地址**（作为候选地址的 IP 部分）。
///
/// ## 为什么需要它（2026-11-26 修的真 bug）
///
/// 安卓 11+（Target SDK 35）的 SELinux **拦掉了 `if_addrs` 的 Netlink 调用**：
/// Rust 侧 `if_addrs::get_if_addrs()` 只能拿到 `127.0.0.1`。
/// ⇒ 全部局域网 IPv4 地址丢失 ⇒ **同一个 Wi-Fi 下的两台设备也没法直连**
/// （只能绕公网打洞；两边都在对称 NAT 后面时就是「永远连不上」）。
///
/// Kotlin 侧用 `NetworkInterface` 枚举拿到真实地址（`getifaddrs()` 系统调用，
/// 普通应用能调），这里转成 IP 交回去。
///
/// **端口由链路层补上**（主通道的端口只有链路层知道）——
/// 所以这里给的是 IP，core 的 `ManagerConfig::extra_candidates` 收的是 IP。
///
/// 取不到就返回空列表（不报错）：候选只是「多几条路试试」，
/// 没有它照样能走公网打洞。
async fn local_candidates<R: Runtime>(vpn: vpn::Vpn<R>) -> Vec<IpAddr> {
    let addresses = match vpn::local_addresses(&vpn).await {
        Ok(addresses) => addresses,
        Err(err) => {
            tracing::debug!("取本机局域网地址失败（候选少几条）：{err}");
            return Vec::new();
        }
    };
    let ips: Vec<IpAddr> = addresses
        .iter()
        .filter_map(|text| text.parse::<IpAddr>().ok())
        .filter(|ip| ip.is_ipv4())
        .filter(|ip| !is_unusable_candidate(*ip))
        .collect();
    if ips.is_empty() {
        tracing::info!("没取到本机局域网地址：直连只能靠公网打洞");
    } else {
        tracing::info!("本机局域网地址（候选）：{ips:?}");
    }
    ips
}

/// 这个地址**不能**当直连候选吗？
///
/// **要留下站点本地地址**（10/8、172.16/12、192.168/16）——
/// 那些**正是我们要的局域网地址**（同一个 Wi-Fi 下直连靠它们）。
///
/// 只排掉：
///
/// * 回环（127/8）—— 自己；
/// * 链路本地（169.254/16）—— 没有固定地址；
/// * 未指定（0/8）；
/// * **虚拟网段**（100.66.0.0/16）—— 那个地址**要穿过隧道**才到得了对端，
///   把它当「直连候选」会让打洞选它 → 隧道里套隧道 → 全丢。
fn is_unusable_candidate(ip: IpAddr) -> bool {
    let IpAddr::V4(v4) = ip else {
        return false;
    };
    let o = v4.octets();
    o[0] == 127
        || (o[0] == 169 && o[1] == 254)
        || o[0] == 0
        // 虚拟网段（100.66.0.0/16）。
        || (o[0] == 100 && o[1] == 66)
}

/// 把节点 ID 写进数据目录（`<dir>/node-id`）。
///
/// core 的 `config::node_id` 只会「读或生成」，没有「写成指定值」的入口——
/// 所以这里自己写（格式一样：一行文本，Unix 下权限 `0600`）。
fn write_node_id(dir: &std::path::Path, id: &str) -> Result<(), String> {
    use std::io::Write;
    let path = meshlink_core::api::paths::node_id_path(dir);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|err| format!("写节点 ID 文件失败（{}）：{err}", path.display()))?;
    file.write_all(id.trim().as_bytes())
        .map_err(|err| format!("写节点 ID 文件失败：{err}"))
}

/// 凭据文件 → 状态里报给用户看的账号信息。
fn account_info_of(file: &AccountFile) -> AccountInfo {
    AccountInfo {
        account_id: file.account_id.clone(),
        username: file.username.clone(),
        device_id: file.device.id.clone(),
        device_name: file.device.name.clone(),
    }
}

/// 凭据 → 组网参数（会合服务器 + 派生的组号 + 设备名）。
///
/// 组号 = **core 的 [`room_id_of`]**（唯一的一份推导，与守护进程完全一致）。
///
/// **为什么不能自己算**：共享网络的组号是「网络密钥 + 网络 id」派生的，
/// 而个人房间是「房间密钥 + 账号 id」派生的 —— 两套规则。
/// 安卓端以前只按账号 id 算，于是桌面端进了共享网络时两端就**不在一个房间里**。
fn link_config_of(file: &AccountFile) -> Result<Config, String> {
    let server = rendezvous_addr(&file.server)?;
    Ok(Config {
        server,
        room: room_id_of(file),
        alias: file.device.name.clone(),
    })
}

/// 账号 API 地址：空 → 默认地址；填了 → 用它（**自建服务器走的就是这条路**）。
fn resolve_server(raw: Option<&str>) -> Result<String, BridgeError> {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_ACCOUNT_API.to_string());
    }
    let trimmed = trimmed.trim_end_matches('/');
    if !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
        return Err(BridgeError::api(format!(
            "账号服务器地址要带协议（https://host:port）：{trimmed}"
        )));
    }
    if host_of(trimmed).is_err() {
        return Err(BridgeError::api(format!("账号服务器地址不合法：{trimmed}")));
    }
    Ok(trimmed.to_string())
}

/// 账号 API 地址里的主机（不含端口、不含协议）。
fn host_of(api_base: &str) -> Result<String, String> {
    let rest = api_base
        .strip_prefix("https://")
        .or_else(|| api_base.strip_prefix("http://"))
        .unwrap_or(api_base);
    let rest = rest.split('/').next().unwrap_or("");
    if rest.is_empty() {
        return Err(format!("账号服务器地址里没有主机：{api_base}"));
    }
    // IPv6 写成 `[::1]:8443`；裸的 `::1` 端口分不开，不支持。
    let host = if let Some(rest) = rest.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        match rest.rsplit_once(':') {
            Some((host, _port)) => host,
            None => rest,
        }
    };
    if host.is_empty() {
        return Err(format!("账号服务器地址里没有主机：{api_base}"));
    }
    Ok(host.to_string())
}

/// 会合服务器地址：账号 API 地址的**主机** + 默认端口（7000）。
///
/// 默认（本地）服务器把账号 API 与会合服务器放在同一台机器上，所以这么推。
fn rendezvous_addr(api_base: &str) -> Result<SocketAddr, String> {
    let host = host_of(api_base)?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, DEFAULT_RENDEZVOUS_PORT));
    }
    // 不是 IP（域名）→ 解析一次（会做一次 DNS 查询）。
    use std::net::ToSocketAddrs;
    (host.as_str(), DEFAULT_RENDEZVOUS_PORT)
        .to_socket_addrs()
        .map_err(|err| format!("解析会合服务器地址 {host} 失败：{err}"))?
        .next()
        .ok_or_else(|| format!("解析会合服务器地址 {host} 失败：没有地址"))
}

/// 设备名：用户给了就用用户的；没给用本机名；本机名也没有就用节点 ID 顶一下。
fn resolve_device_name(raw: &str, node_id: &str, system_name: &str) -> String {
    let trimmed = raw.trim();
    let base = if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        // 优先级：主机名 → 系统给的真实设备名 → 节点 ID。
        //
        // **安卓上 `hostname()` 是空的**，以前只能退回节点 ID，
        // 设备列表里显示的是「node.a3f94208…」这种没人认得的串；
        // 系统设备名（设置里的设备名 / 蓝牙名 / 型号）由 Kotlin 侧取。
        let host = hostname();
        if !host.trim().is_empty() {
            host
        } else if !system_name.trim().is_empty() {
            system_name.trim().to_string()
        } else {
            node_id.to_string()
        }
    };
    // **不带编号**：编号只给服务端区分同名设备用，界面也不显示它。
    // 身份由「设备编码 + 设备 id」决定 → 改名字不会丢身份。
    base.chars().take(DEVICE_NAME_MAX_CHARS).collect()
}

/// 本机的真实设备名（安卓上才有意义：Kotlin 侧从系统设置里取）。
///
/// 取不到就返回空串（调用方退回节点 ID）。
async fn system_device_name<R: Runtime>(app: &AppHandle<R>) -> String {
    let vpn = app.state::<vpn::Vpn<R>>().inner().clone();
    match vpn::device_name(&vpn).await {
        Ok(name) => name.trim().to_string(),
        Err(err) => {
            tracing::debug!("取安卓设备名失败（退回节点 ID）：{err}");
            String::new()
        }
    }
}

/// 本机主机名（Windows 是 `COMPUTERNAME`，其它平台是 `HOSTNAME`）。
fn hostname() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(name) = std::env::var(key) {
            let name = name.trim();
            if !name.is_empty() {
                return name.to_string();
            }
        }
    }
    String::new()
}

/// 造一个「保护 socket」的钩子。
///
/// 安卓上 meshlink 自己的 UDP socket 必须 `protect()`
/// （`VpnService.protect(fd)`）：不然发出去的包会被自己的虚拟网卡绕回来。
///
/// 钩子返回 `false` 表示「这个 socket 不要用」——交换板会把这条通道作废。
///
/// **失败会记进 [`ProtectState`]**：`start()` 装完钩子后立刻查一次——
/// 主通道（承载全部流量）被拒了就直接失败，不能继续建网卡。
#[cfg(unix)]
fn protect_hook<R: Runtime>(
    vpn: vpn::Vpn<R>,
    state: Arc<Mutex<ProtectState>>,
) -> Arc<dyn Fn(std::os::unix::io::RawFd) -> bool + Send + Sync> {
    Arc::new(move |fd| match vpn.protect_blocking(fd) {
        Ok(true) => true,
        Ok(false) => {
            let message = format!("protect(fd={fd}) 返回 false");
            tracing::warn!("{message}：这个 socket 会被自己的虚拟网卡绕回来");
            record_protect_failure(&state, message);
            false
        }
        Err(err) => {
            let message = format!("protect(fd={fd}) 失败：{err}");
            tracing::warn!("{message}");
            record_protect_failure(&state, message);
            false
        }
    })
}

/// 记下一次 protect 失败（供 `start()` 事后检查）。
#[cfg(unix)]
fn record_protect_failure(state: &Arc<Mutex<ProtectState>>, message: String) {
    let mut guard = state.lock().expect("protect 状态锁中毒了");
    guard.failures += 1;
    guard.last = Some(message);
}

/// 等会合服务器下发虚拟 IP。
async fn wait_vip(manager: &Arc<Manager>, timeout: Duration) -> Result<Ipv4Addr, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(vip) = manager.vip() {
            return Ok(vip);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "等了 {timeout:?} 会合服务器还没下发虚拟 IP（检查服务器地址与房间口令）"
            ));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// 虚拟网卡还在不在。
///
/// 判据是 `/sys/class/net/<iface>`：接口在就在。
///
/// **在安卓上这个判据多半用不了**：SELinux 不让普通应用读 `/sys/class/net`
/// （`ls /sys/class/net` → Permission denied），所以这里永远是「不在」。
/// 没关系——[`AppState::check_tun_alive`] 有 `tun_seen` 门闩：
/// 从来没看见过这个接口，就不当它被断开了（不会误报）。
///
/// 真正靠得住的是另外两个信号：Kotlin 侧的撤销通知与泵的存活标志。
/// （桌面上没有 SELinux，这一条是有效的。）
fn tun_alive(iface: &str) -> bool {
    std::path::Path::new("/sys/class/net").join(iface).exists()
}

/// `/sys/class/net` 能不能读？
///
/// 安卓上 SELinux 不让普通应用读它 → false（这时候接口名探测用不了）。
fn net_dir_readable() -> bool {
    std::fs::read_dir("/sys/class/net").is_ok()
}

/// 链路路径的标签（与前端 / CLI 对齐：`direct` / `relay` / `connecting`）。
fn path_label(kind: PathKind) -> &'static str {
    match kind {
        PathKind::Direct => "direct",
        PathKind::Relay => "relay",
    }
}

/// 账号设备列表的刷新循环。
///
/// **账号服务器连不上不是致命的**：设备列表退回链路层的成员表，
/// App 照常跑（界面显示「未连接」）。
pub fn spawn_account_refresher(state: Arc<AppState>) {
    tauri::async_runtime::spawn(async move {
        let mut ticker = tokio::time::interval(ACCOUNT_REFRESH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            if !state.logged_in() {
                continue;
            }
            if let Err(err) = state.refresh_account_devices().await {
                tracing::warn!("刷新账号的设备列表失败：{err}");
            }
        }
    });
}

/// 状态推送循环：每秒把状态与设备列表推给前端。
///
/// 事件名与桌面前端一致（`meshlink://status` / `meshlink://devices`），
/// 载荷形状也一致（`Status` / `Vec<Device>`）。
pub fn spawn_publisher<R: Runtime>(app: AppHandle<R>, state: Arc<AppState>) {
    tauri::async_runtime::spawn(async move {
        let mut ticker = tokio::time::interval(PUBLISH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_stats: Option<MeshStats> = None;
        // 上次推出去的（变了才推）。
        let mut last_status: Option<Status> = None;
        let mut last_devices: Option<Vec<Device>> = None;
        loop {
            ticker.tick().await;
            // 虚拟网卡被系统收走了没有（用户从系统设置里断开 VPN）。
            // 刚刚失败 → 把 VPN 服务也断掉（不然前台服务还在，通知还挂着）。
            if state.check_tun_alive() {
                let vpn = app.state::<vpn::Vpn<R>>().inner().clone();
                if let Err(err) = vpn::stop_vpn(&vpn).await {
                    tracing::warn!("断 VPN 失败：{err}");
                }
            }
            // IP 泵的统计：变了就记一条日志（安卓上 logcat 能看到）。
            let stats = state.mesh_stats();
            if stats != last_stats {
                if let Some(stats) = stats {
                    tracing::info!(
                        "IP 泵统计：收 {} 包 / 发 {} 包 / 丢(无链路) {} / 丢(防欺骗) {}",
                        stats.rx,
                        stats.tx,
                        stats.dropped_no_link,
                        stats.dropped_spoof
                    );
                }
                last_stats = stats;
            }
            // **变了才推**：原来每秒都推两条，WebView 那边一直在收没变化的事件
            // （安卓上 WebView 更吃紧）。状态与设备列表各自比较。
            let status = state.status();
            if last_status.as_ref() != Some(&status) {
                last_status = Some(status.clone());
                if let Err(err) = app.emit(EVENT_STATUS, &status) {
                    tracing::debug!("推状态事件失败：{err}");
                }
            }
            let devices = state.devices();
            if last_devices.as_ref() != Some(&devices) {
                last_devices = Some(devices.clone());
                if let Err(err) = app.emit(EVENT_DEVICES, &devices) {
                    tracing::debug!("推设备事件失败：{err}");
                }
            }
        }
    });
}
