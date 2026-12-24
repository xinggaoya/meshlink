//! 守护进程的状态与本地 API 处理。
//!
//! 这一层是「进程 + 配置 + 令牌 + API + 组网」的接线处：
//!
//! * 状态只有一份（`State`），用 `RwLock` 保护 —— 读写都是短操作，
//!   不跨 `await`，所以用标准库的锁就够（`tokio::sync` 的锁反而更重）。
//! * 状态一变就往事件通道里推一次 [`ApiEvent::Status`]，
//!   订阅着的客户端立刻能收到（`watch` 的现值会在新订阅者订阅时立刻推一次）。
//! * **组网**（链路层 + 虚拟网卡 + IP 泵 + 主机路由）在 [`crate::online`] 里，
//!   这里负责起它、盯着它、收摊时拆它。

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use meshlink_core::api::account::{AccountError, AccountFile};
use meshlink_core::api::config::Config;
use meshlink_core::api::{
    self, AccountInfo, ApiHandler, Device, EventSnapshot, FirewallInfo, Request, Status, TunStatus,
};
use meshlink_core::firewall::FirewallMode;
use meshlink_core::link::control;
use meshlink_core::link::manager::{LinkState, Manager, ManagerConfig, PathKind};
use meshlink_core::mesh::MeshStats;
use meshlink_core::{router, stun};
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::account::{self, AccountServiceFactory, CoreAccountFactory, LoginMode, LoginRequest};
use crate::elevate;
use crate::error::{Error, Result};
use crate::forward::Forwarder;
use crate::online::Session;

/// 后台升级的窗口时长（秒）：这段时间里一直尝试打洞，打通就切直连。
const UPGRADE_WINDOW: Duration = Duration::from_secs(30);

/// 状态刷新循环的间隔（秒）。
const STATUS_INTERVAL: Duration = Duration::from_secs(1);
/// 心跳间隔（秒）：证明守护进程还活着。
const HEARTBEAT_SECS: u32 = 30;
/// 「本机还连着会合服务器」的判定窗口（秒）。
///
/// 注册周期是 500 ms，所以几秒没收到回执就说明真断了。
const SERVER_REGISTER_TIMEOUT: Duration = Duration::from_secs(5);

/// 账号设备列表的刷新间隔（秒）。
///
/// 不用 `STATUS_INTERVAL`（1 秒）：那是给链路层状态用的，账号服务器
/// 不用每秒问一次。
const ACCOUNT_REFRESH_INTERVAL: Duration = Duration::from_secs(30);

/// 还没配置防火墙时的默认状态。
fn default_firewall_status() -> FirewallInfo {
    FirewallInfo {
        mode: FirewallMode::Auto.as_str().to_string(),
        configured: false,
        allowed: Some(false),
        error: None,
        note: None,
    }
}

/// 守护进程。
pub struct App {
    /// 数据目录（节点 ID、令牌、配置都在这儿）。
    dir: PathBuf,
    /// 是不是「不建虚拟网卡」模式。
    no_tun: bool,
    /// 是不是提权跑的。
    elevated: bool,
    /// 本机节点 ID。
    node_id: String,
    /// 中继地址的覆盖（`--relay`）；没给就用会合服务器的 IP。
    relay: RwLock<Option<SocketAddr>>,
    /// 会合服务器地址的覆盖（`--server`）；没给就按账号服务器地址推导。
    rendezvous_override: RwLock<Option<SocketAddr>>,
    /// NAT 行为覆盖（`--nat-behavior` / `MESHLINK_NAT_BEHAVIOR`）。
    ///
    /// `None` = 按实测结果走（自动判断）。
    nat_override: RwLock<Option<stun::MappingBehavior>>,
    /// 防火墙入站放行的结果（失败也要能看到，不能静默）。
    firewall: RwLock<FirewallInfo>,
    /// 运行时状态。
    state: RwLock<State>,
    /// 账号服务（登录 / 注册 / 设备列表）。
    ///
    /// **做成工厂**：单测里换成假的（不连真的账号服务器）。
    account_factory: Arc<dyn AccountServiceFactory>,
    /// 事件出口（状态一变就推一次）。
    ///
    /// 推的是**快照**（设备列表 + 状态，各自带版本号），
    /// 不是单个事件 —— `watch` 只有一个槽位，两条事件紧挨着发会互相覆盖。
    events: watch::Sender<Option<EventSnapshot>>,
    /// 设备列表的版本号（变了才推设备列表事件）。
    devices_version: AtomicU64,
    /// 状态的版本号（变了才推状态事件）。
    status_version: AtomicU64,
    /// **串流会话列表的版本号**（变了才推会话列表事件）。
    desktop_version: AtomicU64,
    /// **最近一次测到的往返延迟**（会话 ID + 毫秒）。
    ///
    /// **为什么存着**：事件快照只有一个槽位（`watch` 只留最新一份）——
    /// 延迟样本要是只在发布的那一刻带一下，下一次状态变化就会把它顶掉，
    /// 订阅方可能根本没看到。存着它，每次发布都带上，订阅方按值去重。
    latency: RwLock<Option<meshlink_core::api::LatencySample>>,
    /// 端口转发（规则表 + 监听任务 + 「接隧道」的那一半）。
    forwarder: Arc<Forwarder>,
    /// 串流远程桌面的被控侧桥（桌面端登记后才有宿主）。
    desktop_bridge: Arc<crate::desktop::HostBridge>,
    /// 串流远程桌面的主控侧会话表。
    desktop_sessions: Arc<crate::desktop::ViewerSessions>,
    /// 主控侧的帧读取端口（**进程级单例**：所有会话共用，不再每个会话泄漏一个监听）。
    frame_port: tokio::sync::OnceCell<(u16, String)>,
    /// 自己的弱引用（后台任务要拿 `Arc<App>` 才能 spawn）。
    me: OnceLock<Weak<App>>,
}

/// 运行时状态。
#[derive(Debug, Default)]
struct State {
    /// 磁盘上的组网参数（`None` = 还没加入过网络）。
    config: Option<Config>,
    /// 本机别名（没有配置时也可能有值，例如命令行给的）。
    alias: String,
    /// 虚拟 IP（接上 Manager 之后才有）。
    vip: Option<Ipv4Addr>,
    /// 公网映射地址（接上 Manager 之后才有）。
    public: Option<SocketAddr>,
    /// 虚拟网卡状态（接上 TUN 之后才有）。
    tun: Option<TunStatus>,
    /// 冲突描述（例如虚拟网段被别的软件占了）。
    conflict: Option<String>,
    /// 上线会话（链路层 + 网卡 + 泵）。
    online: Option<Arc<Session>>,
    /// 正在上线（`ensure_online` 跑到一半）。
    starting: bool,
    /// 上线代数：每次上线 / 拆掉 +1。
    ///
    /// 用来识别「过期的那一次上线」——
    /// 上线要等第一条链路，可能等很久，期间用户可能离开网络或改别名，
    /// 那时在飞的上线必须作废，不能再去改状态。
    generation: u64,
    /// 设备列表的缓存（用来判断要不要推事件）。
    devices: Vec<Device>,
    /// 账号凭据（登录成功后有值；`None` = 没登录 / 已注销）。
    account: Option<meshlink_core::api::account::AccountFile>,
    /// 登录状态（令牌还有效 = 已登录）。
    logged_in: bool,
    /// 账号的设备列表（缓存；来自账号 API，是**全集**：含离线设备）。
    account_devices: Vec<meshlink_core::api::account::AccountDeviceView>,
    /// 账号相关的错误（例如账号服务器连不上、令牌过期了）。
    account_error: Option<String>,
    /// 设备凭据的原始字节（会合 v4 用；登录后有值）。
    credential: Option<Vec<u8>>,
    /// IP 泵的统计。
    ///
    /// **不进 `Status`**：那个结构的字段是前端定死的
    /// （joined / room / node_id / alias / vip / public / tun / conflict / version），
    /// 加字段会改前端的契约。这里记在日志里。
    mesh_stats: Option<MeshStats>,
    /// 最近一次组网失败的说明。
    error: Option<String>,
}

impl App {
    /// 建一个守护进程（数据目录没有就建，节点 ID / 令牌没有就生成）。
    pub fn new(dir: PathBuf, no_tun: bool) -> Result<Arc<Self>> {
        Self::new_with_account(dir, no_tun, Arc::new(CoreAccountFactory))
    }

    /// 建一个守护进程，**账号服务换成给定的那个**（单测用：假的账号服务）。
    pub fn new_with_account(
        dir: PathBuf,
        no_tun: bool,
        account_factory: Arc<dyn AccountServiceFactory>,
    ) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&dir)?;
        let node_id = api::config::node_id(&dir)?;
        // 令牌：客户端要靠它连上守护进程，没有就生成一份。
        // （镜像到用户目录、ACL 那些事是 `token::install` 干的。）
        let _token = api::config::api_token(&dir)?;

        // 配置：有就读，没有就是「还没加入过网络」。
        // 文件存在但坏了**不**兜底 —— 那是真错误，兜底会把用户的配置悄悄吃掉。
        let mut config = match Config::load(&dir) {
            Ok(config) => Some(config),
            Err(api::ApiError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => {
                return Err(Error::Other(format!(
                    "读配置失败（{}）：{err}",
                    Config::path(&dir).display()
                )))
            }
        };
        // 「用户离开过网络」= 配置文件在，但里面没有组号。
        // （离开 = 停链路层、保留账号；所以凭据还在，只是不自动入网。）
        let left = config
            .as_ref()
            .is_some_and(|config| config.room.trim().is_empty());

        // 账号凭据：数据目录里有 → **自动登录**（不用再输密码）。
        //
        // 账号服务器连不上也不要紧：凭据在本地，入网不依赖账号服务器
        // （账号服务器只管「你是谁」，会合服务器才管「组网」）。
        let stored = match account::load(&dir) {
            Ok(stored) => stored,
            Err(err) => {
                tracing::warn!("读账号凭据失败（当没登录处理）：{err:?}");
                None
            }
        };

        let mut alias = config
            .as_ref()
            .map(|config| config.alias.clone())
            .unwrap_or_default();
        // **还没入网 / 还没登录时也给个能看的名字**（主机名）——
        // 空别名在界面上会退化成显示**节点 ID**（一串十六进制）。
        if alias.trim().is_empty() {
            alias = account::default_alias(&node_id);
        }
        let mut credential = None;
        let account_devices = Vec::new();
        let mut account_error = None;

        if let Some(stored) = stored.as_ref() {
            // 别名：账号里的设备名带机器标识（`名字 (abcdef)`），
            // 这里取回**不带标识**的那部分 —— `/R5` 的 alias 上报用它。
            alias = account::alias_of_device_name(&stored.device.name);
            // **老版本在 Linux 上拿不到主机名** → 账号里存的是**节点 ID**，
            // 界面上显示的也是那串十六进制。
            // 现在能拿到主机名了 → 本机先显示主机名；
            // 账号那边由 `heal_own_device_name` 改（别的设备看到的也是主机名）。
            if account::looks_like_node_id(&alias) {
                alias = account::default_alias(&node_id);
            }
            credential = account::credential_bytes(stored).ok();
            // 自动入网：组号从 `room_key` + `account_id` 派生（不再是口令）。
            if !left {
                match account::rendezvous_addr(&stored.server) {
                    Ok(server) => {
                        let link = Config {
                            server,
                            room: account::room_id(stored),
                            alias: alias.clone(),
                        };
                        if let Err(err) = link.save(&dir) {
                            tracing::warn!("写组网配置失败：{err}");
                        }
                        config = Some(link);
                    }
                    Err(err) => {
                        tracing::warn!("算不出会合服务器地址（不自动入网）：{err}");
                        account_error = Some(err);
                    }
                }
            } else {
                tracing::info!("用户离开过网络：账号还在，但不自动入网");
            }
        }

        let (events, _rx) = watch::channel::<Option<EventSnapshot>>(None);
        // 入站隧道的目标许可：读本机存的（默认「只允许回环」）。
        // **在构造 App 之前读** —— `dir` 进去之后就被移走了。
        let forward_policy = Forwarder::load_policy(&dir);
        let app = Arc::new(Self {
            dir,
            no_tun,
            elevated: elevate::is_elevated(),
            node_id,
            relay: RwLock::new(None),
            rendezvous_override: RwLock::new(None),
            nat_override: RwLock::new(None),
            firewall: RwLock::new(default_firewall_status()),
            account_factory,
            state: RwLock::new(State {
                config,
                alias,
                // 有凭据就算「已登录」（令牌还有效与否由刷新循环确认：
                // 服务端说令牌过期了 → 改成未登录）。
                logged_in: stored.is_some(),
                account: stored,
                account_devices,
                account_error,
                credential,
                ..State::default()
            }),
            events,
            devices_version: AtomicU64::new(0),
            status_version: AtomicU64::new(0),
            desktop_version: AtomicU64::new(0),
            latency: RwLock::new(None),
            forwarder: {
                let forwarder = Forwarder::new();
                forwarder.set_policy(forward_policy);
                forwarder
            },
            desktop_bridge: crate::desktop::HostBridge::new(),
            desktop_sessions: Arc::new(crate::desktop::ViewerSessions::new()),
            frame_port: tokio::sync::OnceCell::new(),
            me: OnceLock::new(),
        });
        // 自己的弱引用：后台任务要 `Arc<App>` 才能 spawn。
        let _ = app.me.set(Arc::downgrade(&app));
        // **串流会话的事件出口装上** —— 会话表变了 / 测到了延迟，
        // 守护进程要推给界面（会话列表 + 延迟事件）。
        app.desktop_sessions.set_sink(app.clone());
        // 串流桥装上信任判定器：**fail-closed**（没装就一律拒绝）。
        //
        // 判定用的是**当前**的设备表 —— 设备表会变（登录 / 刷新），
        // 所以判定器每次都重新读，而不是把表快照进去。
        {
            let bridge = app.desktop_bridge.clone();
            let app = app.clone();
            bridge.set_trust_check(Arc::new(move |peer_id: &str| {
                app.desktop_peer_trusted(peer_id)
            }));
        }
        // 把当前状态放进 watch 的现值里：客户端一订阅就能拿到状态，
        // 不用另外再问一次（watch 的现值会在订阅时立刻推一次）。
        app.publish_status();
        Ok(app)
    }

    /// 数据目录。
    pub fn dir(&self) -> &PathBuf {
        &self.dir
    }

    /// 允许把端口转发的监听开在非回环地址上。
    ///
    /// **特权守护进程默认不许**（见 [`RunOptions::forward_lan_listen`]）。
    pub fn set_forward_lan_listen(&self, allow: bool) {
        self.forwarder.set_allow_lan_listen(allow);
    }

    /// 节点 ID（**本机文件里的**那个）。
    ///
    /// 登录之后，链路层用的节点 ID 是**账号里的设备 ID**（见
    /// [`App::effective_node_id`]）—— 账号的设备 ID 才是会合服务器认的那一个。
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// 链路层用的节点 ID。
    ///
    /// **登录之后 = 账号里的设备 ID**：会合服务器是按「设备 ID + 设备凭据」
    /// 校验注册报文的（`/R5`），用的必须是账号里那台设备的 ID；
    /// 没登录时才用本机 `node-id` 文件里的那个。
    pub fn effective_node_id(&self) -> String {
        self.read_state()
            .account
            .as_ref()
            .map(|account| account.device.id.clone())
            .unwrap_or_else(|| self.node_id.clone())
    }

    /// 是不是提权跑的。
    pub fn is_elevated(&self) -> bool {
        self.elevated
    }

    /// 是不是「不建虚拟网卡」模式。
    pub fn no_tun(&self) -> bool {
        self.no_tun
    }

    /// 指定中继地址（`--relay`）。
    ///
    /// 只用它的 **IP**：端口是会合服务器按「每对节点一个」下发的。
    /// 不给就用会合服务器的 IP（中继与会合在同一台机器上的常规部署）。
    pub fn set_relay(&self, relay: Option<SocketAddr>) {
        *self.relay.write().expect("中继锁中毒了") = relay;
    }

    /// 指定会合服务器地址（`--server`）。
    ///
    /// **为什么需要它**：账号服务器地址只能推出「同一个主机 + 固定端口 7000」
    /// （见 [`account::rendezvous_addr`]）—— 自建服务器把会合端口改成别的，
    /// 就没法用了。有了这个覆盖参数，会合地址想怎么放就怎么放。
    ///
    /// `None` = 按账号服务器地址推导（默认）。
    pub fn set_rendezvous_override(&self, server: Option<SocketAddr>) {
        *self.rendezvous_override.write().expect("会合锁中毒了") = server;
        let Some(server) = server else {
            return;
        };
        // **已经落盘的组网参数要跟着改**：自动入网是在 [`App::new`] 里
        // 按账号地址算的（那时还不知道这个覆盖值）。
        let mut state = self.write_state();
        let Some(config) = state.config.as_mut() else {
            return;
        };
        if config.server == server {
            return;
        }
        tracing::info!("会合服务器地址改为 {server}（原来是 {}）", config.server);
        config.server = server;
        if let Err(err) = config.save(&self.dir) {
            tracing::warn!("写组网配置失败：{err}");
        }
    }

    /// 会合服务器地址的覆盖值（`None` = 按账号服务器推导）。
    fn rendezvous_override(&self) -> Option<SocketAddr> {
        *self.rendezvous_override.read().expect("会合锁中毒了")
    }

    /// 指定 NAT 行为（`--nat-behavior` / `MESHLINK_NAT_BEHAVIOR`）。
    ///
    /// `None` = 按实测结果走（自动判断，这是默认）。
    /// 强制成 [`stun::MappingBehavior::Dependent`]（对称 NAT）时会走
    /// 「128 通道池」式的打洞路径 —— 调试打洞时有用。
    pub fn set_nat_behavior(&self, behavior: Option<stun::MappingBehavior>) {
        *self.nat_override.write().expect("NAT 锁中毒了") = behavior;
    }

    /// 记下防火墙入站放行的结果（失败也要能看到，不能静默）。
    pub fn set_firewall_status(&self, status: FirewallInfo) {
        *self.firewall.write().expect("防火墙锁中毒了") = status;
    }

    /// 防火墙入站放行的状态。
    pub fn firewall_status(&self) -> FirewallInfo {
        self.firewall.read().expect("防火墙锁中毒了").clone()
    }

    /// 把守护进程拉上线：起 Manager → 等第一条链路 → 建网卡（非 no_tun）→ Mesh
    /// → 防火墙规则 → 主机路由循环。
    ///
    /// * 没加入网络 → [`Error::NotJoined`]（不是错误，等 API 下发 `join` 就行）；
    /// * 拿不到虚拟 IP / 网卡建不起来 → 明确报错（**不**拿随机地址凑合）。
    ///
    /// 这一步会**等第一条链路**：没有链路就没有可用的路径，也算不出 MTU。
    /// 所以它应当在后台跑（[`App::start_online`]），别把 API 堵住。
    pub async fn ensure_online(&self) -> Result<()> {
        let generation = {
            let mut state = self.write_state();
            // 已经在线上 / 正在上线 → 什么都不用做。
            if state.online.is_some() || state.starting {
                return Ok(());
            }
            state.generation += 1;
            state.starting = true;
            state.generation
        };

        let result = self.bring_up_inner(generation).await;

        {
            let mut state = self.write_state();
            // 只有「还是我这一轮」才能清标志（别把新一次上线的标志清了）。
            if state.generation == generation {
                state.starting = false;
            }
        }
        result
    }

    /// 上线的真正流程（要等第一条链路，可能等很久，所以不持锁）。
    async fn bring_up_inner(&self, generation: u64) -> Result<()> {
        let (config, alias) = {
            let state = self.read_state();
            let Some(config) = state.config.clone() else {
                return Err(Error::NotJoined);
            };
            if config.room.trim().is_empty() {
                return Err(Error::NotJoined);
            }
            // 别名规则只有一份：core 的 `clamp_alias`。
            let alias =
                api::config::clamp_alias(&config.alias).unwrap_or_else(|_| self.node_id.clone());
            (config, alias)
        };

        // 还有旧会话？`ensure_online` 已经保证「有会话就直接返回」，
        // 真撞上了（比如换房间时旧的还没拆干净）就先把它**彻底停掉**：
        // 同一个节点 ID 不能同时在两个房间里（两边的虚拟 IP 映射与
        // 打洞用的边着色端口全乱）。
        let existing = { self.read_state().online.clone() };
        if let Some(session) = existing {
            tracing::info!("还有旧会话在，先停掉（否则同一个节点 ID 会同时出现在两个房间里）");
            self.teardown_session(&session).await;
        }

        let manager = Manager::start(self.manager_config(&config, &alias))
            .await
            .map_err(|err| Error::Other(format!("起链路层失败：{err}")))?;
        let session = Session::new(
            manager.clone(),
            config.clone(),
            self.endpoints(&config),
            self.dir.clone(),
        );

        // 先把会话放进状态：设备列表立刻能用（成员表是会合服务器推下来的，
        // 不用等链路建起来）。
        let cancelled = {
            let mut state = self.write_state();
            if state.generation != generation || !state.starting {
                // 已经被「离开网络 / 改别名」取消了。
                true
            } else {
                state.online = Some(session.clone());
                state.error = None;
                false
            }
        };
        if cancelled {
            // 彻底停掉：否则这个刚起的链路层会变成一个幽灵成员。
            session.shutdown().await;
            return Err(Error::NotJoined);
        }
        // 端口转发：把链路层交给转发器（「接隧道」的那一半要盯着链路）。
        self.forwarder.set_manager(Some(session.manager.clone()));
        // 串流桥：有了它，对端开来的 `0x04` 流才会被接住。
        self.forwarder
            .set_desktop_bridge(Some(self.desktop_bridge.clone()));
        // 状态刷新循环：虚拟 IP / 公网映射 / 设备列表都会随时间变。
        if let Some(app) = self.arc() {
            spawn_status_loop(app, session.clone());
        }

        match session.start_ip_layer(self.no_tun).await {
            Ok(()) => {
                tracing::info!("组网已就绪");
                self.refresh_status();
                self.check_conflict();
                Ok(())
            }
            Err(err) => {
                // 会话是不是已经被拆掉了（离开网络 / 改别名）？
                // 被拆掉了就是「取消」，不是失败。
                let ours = {
                    self.read_state()
                        .online
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &session))
                };
                self.teardown_session(&session).await;
                if ours {
                    self.write_state().error = Some(err.to_string());
                    Err(err)
                } else {
                    tracing::info!("上线被取消：{err}");
                    Ok(())
                }
            }
        }
    }

    /// 后台把守护进程拉上线（不等它完，API 立刻能回）。
    pub fn start_online(&self) {
        let Some(app) = self.arc() else { return };
        tokio::spawn(async move {
            if let Err(err) = app.ensure_online().await {
                if !matches!(err, Error::NotJoined) {
                    tracing::error!("组网失败：{err}");
                }
            }
        });
    }

    /// 收摊：停链路层、停泵、删主机路由、删网段路由、关网卡。
    pub async fn shutdown(&self) {
        self.teardown().await;
    }

    /// 拆掉上线会话（进程退出 / 换房间时调）。
    ///
    /// **链路层也要停**（[`Session::shutdown`]）：不停的话它会继续向会合服务器
    /// 注册、继续报到，房间里就多出一个「幽灵成员」。
    async fn teardown(&self) {
        if let Some(session) = self.detach_online() {
            tracing::info!("正在收摊：停链路层、停泵、删路由、关网卡");
            session.shutdown().await;
        }
        self.clear_online_state();
    }

    /// 把上线会话从状态里**摘掉**（快），返回它。
    ///
    /// 真正的停机（停链路层、停泵、删路由、关网卡）可能要点时间
    /// （关虚拟网卡尤其慢），所以给「后台停机」用：
    /// 先摘掉（状态马上变成「没上线」），再在后台慢慢收。
    fn detach_online(&self) -> Option<Arc<Session>> {
        // 端口转发随守护进程一起结束（监听端口要释放）。
        self.forwarder.stop_all();
        let mut state = self.write_state();
        // 代数 +1：在飞的上线全部作废。
        state.generation += 1;
        state.starting = false;
        state.online.take()
    }

    /// 拆掉**某一个**会话（只拆它自己，别碰新上线那个）。
    ///
    /// **不管它是不是当前那个，都要真的停掉**：链路层不停的话，
    /// 它会继续向会合服务器报到 → 房间里多一个幽灵成员。
    async fn teardown_session(&self, session: &Arc<Session>) {
        let is_current = {
            let mut state = self.write_state();
            match &state.online {
                Some(current) if Arc::ptr_eq(current, session) => {
                    state.online.take();
                    true
                }
                _ => false,
            }
        };
        session.shutdown().await;
        if is_current {
            self.clear_online_state();
        }
    }

    /// 清掉「已上线」带来的状态。
    fn clear_online_state(&self) {
        {
            let mut state = self.write_state();
            state.vip = None;
            state.public = None;
            state.tun = None;
            state.devices.clear();
        }
        // 设备列表与状态都变了（离开网络了）→ 两样都要推。
        self.publish_events(true, true);
    }

    /// 当前状态。
    ///
    /// **锁的范围只包住「读状态」，不包住后面调链路层的方法**：
    /// `online` / `tun` 这些是 `std::sync::RwLock`。链断时曾经因为
    /// 「读状态时等链路层锁、链路层任务等写状态」把整个守护进程冻住（API 也不响应）。
    pub fn status(&self) -> Status {
        let (session, vip, public, tun, room, alias, conflict, logged_in, account, network_id) = {
            let state = self.read_state();
            let room = state
                .config
                .as_ref()
                .map(|config| config.room.trim().to_string())
                .filter(|room| !room.is_empty());
            (
                state.online.clone(),
                state.vip,
                state.public,
                state.tun.clone(),
                room,
                state.alias.clone(),
                state.conflict.clone(),
                state.logged_in,
                state.account.as_ref().map(account::info),
                state
                    .account
                    .as_ref()
                    .and_then(|account| account.network_id.clone()),
            )
        };
        // 虚拟 IP / 公网映射是链路层给的，会随时间变（会合服务器 `/Y` 下发）。
        let vip = session
            .as_ref()
            .and_then(|session| session.manager.vip())
            .or(vip);
        let public = session
            .as_ref()
            .and_then(|session| session.manager.public())
            .or(public);
        let tun = session
            .as_ref()
            .and_then(|session| session.tun_status())
            .or(tun);
        // **入网被服务器拒绝**：把原因放进状态里（界面上直接提示「重新登录」）。
        // 没有它的话，房间密钥过期时界面只显示「离线」，没人猜得到原因。
        let join_rejected = session.as_ref().and_then(|session| {
            session
                .manager
                .rejection()
                .map(|reason| match reason.as_str() {
                    "no-account" => {
                        "会合服务器拒绝了入网：房间密钥可能已过期，重新登录一次即可恢复".to_string()
                    }
                    "bad-credential" => {
                        "会合服务器拒绝了入网：设备凭据无效，需要重新登录".to_string()
                    }
                    _ => format!("会合服务器拒绝了入网：{reason}"),
                })
        });
        // **本机连上服务端了吗**：最近 5 秒内收到过注册回执就算连上了
        // （注册周期 500 ms，几秒没回执就说明真断了）。
        let server_connected = session
            .as_ref()
            .map(|session| session.manager.server_connected(SERVER_REGISTER_TIMEOUT));
        Status {
            joined: room.is_some(),
            room,
            node_id: self.effective_node_id(),
            alias,
            vip,
            public,
            tun,
            conflict,
            version: env!("CARGO_PKG_VERSION").to_string(),
            // 账号：登录了没有、是谁、哪台设备。
            logged_in,
            account,
            // 防火墙：入站 UDP 放行了没有（没放行 → 打不通直连、只能走中继）。
            firewall: Some(self.firewall_status()),
            join_rejected,
            server_connected,
            // 当前所在的共享网络（没有 = 账号自己的房间）。
            network_id,
        }
    }

    /// 当前用的会合服务器地址（没加入过网络就是 `None`）。
    ///
    /// 状态里要报「现在连的是哪台会合服务器」，但 `Status` 的字段是前端定死的
    /// （不能加字段），所以这里单独提供一个读法。
    pub fn current_server(&self) -> Option<SocketAddr> {
        self.read_state()
            .config
            .as_ref()
            .map(|config| config.server)
    }

    /// 设备列表（**合并**后的：账号的全集 + 链路层的在线信息）。
    ///
    /// * 「有哪些设备、叫什么」→ **账号 API**（含离线设备）；
    /// * 「在线吗、虚拟 IP 是多少、走的直连还是中继」→ **链路层**。
    ///
    /// 账号 API 不可达时**退回链路层的成员表**（不能因为账号服务器挂了
    /// 整个列表就空）。
    pub fn devices(&self) -> Vec<Device> {
        // **别在持锁的时候调 `local_devices`**（它自己也要拿锁）：
        // 读锁重入碰上写者排队会死锁。
        let local = self.local_devices();
        let account_devices = self.read_state().account_devices.clone();
        let self_id = self.effective_node_id();
        account::merge_devices(&account_devices, &local, &self_id)
    }

    /// 链路层的成员表（本机 + 房间里的其它成员）。
    ///
    /// 这是**在线**的那一半；离线设备只有账号 API 知道。
    pub fn local_devices(&self) -> Vec<Device> {
        // **先克隆、立刻出锁**：后面要调链路层的方法（watch 查询），
        // 不能在持 `state` 读锁时做 —— 链断时这里曾经与写状态的任务互等。
        let (session, alias, vip, self_id) = {
            let state = self.read_state();
            let self_id = state
                .account
                .as_ref()
                .map(|account| account.device.id.clone())
                .unwrap_or_else(|| self.node_id.clone());
            (
                state.online.clone(),
                state.alias.clone(),
                state.vip,
                self_id,
            )
        };
        let Some(session) = session else {
            return Vec::new();
        };
        let manager = &session.manager;
        let links = manager.links();
        let members = manager.members();
        let manager_vip = manager.vip();

        let mut devices = Vec::new();
        devices.push(Device {
            id: self_id,
            alias,
            vip: manager_vip.or(vip),
            online: true,
            path: None,
            path_family: None,
            is_self: true,
            // 本机没有「对端链路」，延迟与流量没有意义。
            rtt_ms: None,
            tx_bytes: 0,
            rx_bytes: 0,
        });
        for member in members {
            let link = links.iter().find(|link| link.peer_id == member.id);
            // **「在线」与「链路」分开**：
            // 成员在表里 = 服务端刚推过它 = 它在这张网里（在线）；
            // 链路的强弱由 `path` 表达（直连 / 中继 / 连接中）。
            // 以前“在线”只看“链路是不是已经连上”，重拨的那几秒就显示「离线」，
            // 明明能 ping 通、明明它就在网里，却看着像掉线了。
            let path = match link {
                Some(link) => match link.state {
                    LinkState::Connected => Some(path_label(link.path.kind).to_string()),
                    LinkState::Dialing => Some("connecting".to_string()),
                    LinkState::Closed => None,
                },
                None => None,
            };
            // **地址族**：只有直连才有（`ipv4` / `ipv6`），中继路径没有这回事。
            let path_family = link.and_then(|link| link.path.path_family().map(str::to_string));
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
                path_family,
                is_self: false,
                // **延迟与流量**：链路的实时统计（链断了就没有了）。
                rtt_ms: link.and_then(|link| link.rtt_ms),
                tx_bytes: link.map(|link| link.tx_bytes).unwrap_or(0),
                rx_bytes: link.map(|link| link.rx_bytes).unwrap_or(0),
            });
        }
        devices
    }

    // ------------------------------------------------------------------ //
    // 账号
    // ------------------------------------------------------------------ //

    /// 账号信息（状态里报给用户看的）。
    pub fn account_info(&self) -> Option<AccountInfo> {
        self.read_state().account.as_ref().map(account::info)
    }

    /// 跑一遍诊断，出一份逐项有结论的报告。
    ///
    /// **只读不改**：不改路由、不改防火墙、不建网卡 ——
    /// 没提权时也要能跑（能查的照查，不能查的标「跳过」）。
    pub fn doctor_report(&self) -> api::DoctorReport {
        // **先克隆会话、立刻出锁**：后面要调 `status()` / 链路层方法，
        // 不能与写状态的任务形成锁嵌套。
        let (session, account) = {
            let state = self.read_state();
            (
                state.online.clone(),
                state.account.as_ref().map(account::info),
            )
        };
        // 链路与成员：在线会话才有（没入网就是空的）。
        let (links, peer_count) = match session.as_ref() {
            Some(session) => (session.manager.links(), session.manager.members().len()),
            None => (Vec::new(), 0),
        };
        // 超过路径 MTU 而被丢掉的包数（PMTUD；没入网就是 0）。
        let dropped_oversize = session
            .as_ref()
            .and_then(|session| session.mesh())
            .map(|mesh| mesh.dropped_oversize())
            .unwrap_or(0);
        // NAT 画像：没入网就没有样本（`unknown`）。
        let nat = session
            .as_ref()
            .map(|session| session.manager.nat_behavior())
            .map(|behavior| match behavior {
                meshlink_core::stun::MappingBehavior::Stable => "stable",
                meshlink_core::stun::MappingBehavior::Dependent => "dependent",
                meshlink_core::stun::MappingBehavior::Unknown => "unknown",
            })
            .unwrap_or("unknown");
        let dns_addr = session
            .as_ref()
            .and_then(|session| session.dns_addr())
            .map(|addr| addr.to_string());
        let facts = crate::doctor::Facts {
            status: self.status(),
            account,
            server: self.current_server(),
            firewall: self.firewall_status(),
            links,
            peer_count,
            elevated: self.elevated,
            no_tun: self.no_tun,
            segment_route_owner: crate::doctor::segment_route_owner(),
            forward_policy: self.forwarder.policy().as_string(),
            dropped_oversize,
            nat: nat.to_string(),
            dns_addr,
        };
        crate::doctor::report(&facts)
    }

    /// 打一个支持包（zip）：体检报告 + 设备 + 状态 + 配置 + 日志。
    ///
    /// * `out` 给了就写那儿（**目录** → 放进去；**文件** → 直接写那儿），
    ///   不给就写到 `<数据目录>/support/` 下；
    /// * **包里绝不含凭据 / 令牌 / 口令**（见 [`crate::support::redact`]）。
    pub fn support_bundle(&self, out: Option<&Path>) -> Result<crate::support::Bundle> {
        let dir = self.dir().clone();
        let contents = crate::support::Contents {
            doctor: serde_json::to_value(self.doctor_report()).unwrap_or(serde_json::Value::Null),
            devices: serde_json::to_value(self.devices()).unwrap_or(serde_json::Value::Null),
            status: serde_json::to_value(self.status()).unwrap_or(serde_json::Value::Null),
            config: crate::support::redact_text(
                &self.read_text_file(&api::paths::config_path(&dir)),
            ),
            account: crate::support::redact_text(
                &self.read_text_file(&api::account::account_path(&dir)),
            ),
            logs: crate::support::log_files(&dir)
                .into_iter()
                .filter_map(|(name, path)| {
                    crate::support::read_log_tail(&path).map(|body| (name, body))
                })
                .collect(),
        };
        crate::support::build(&dir, out, contents)
    }

    /// 测速：量到某个对端的链路有多快。
    ///
    /// 走**这条链路的 QUIC 连接**（直连就是直连的速度，中继就是中继的速度）。
    pub async fn speed_test(&self, peer: &str, bytes: Option<u64>) -> Result<api::SpeedTestResult> {
        let session = self.read_state().online.clone().ok_or(Error::NotJoined)?;
        // 找到对端的链路（没连上就明确报错，别让用户等超时）。
        let link = session
            .manager
            .links()
            .into_iter()
            .find(|info| info.peer_id == peer)
            .ok_or_else(|| Error::Other(format!("没有到 {peer} 的链路（对方不在线或还没连上）")))?;
        let arc = session
            .manager
            .wait_link(&link.peer_id)
            .await
            .map_err(|err| Error::Other(format!("拿不到到 {peer} 的链路：{err}")))?;
        let path = arc.path();
        let result = meshlink_core::probe::run(&arc.conn, bytes.unwrap_or(0))
            .await
            .map_err(|err| Error::Other(format!("测速失败：{err}")))?;
        Ok(api::SpeedTestResult {
            peer: peer.to_string(),
            bytes: result.bytes,
            elapsed_ms: result.elapsed.as_millis() as u64,
            mbps: result.mbps(),
            path: Some(path_label(path.kind).to_string()),
        })
    }

    /// Web 控制台用的串流帧数据源。
    pub fn desktop_frame_source(&self) -> Arc<dyn meshlink_core::api::web::DesktopFrameSource> {
        self.desktop_sessions.hub()
    }

    /// 「这个对端能不能控我」。    ///
    /// **fail-closed**：设备表空 / 读不到 → 拒绝。
    ///
    /// **注意不能把读锁带过 await**（[`Self::read_state`] 返回的是
    /// std 读守卫，不是 tokio 的）—— 所以这里先克隆出来、立刻出锁。
    ///
    /// ## 当前的模式是 `SameNetwork`
    ///
    /// 在**共享网络**里账号设备表查的是**全网设备**（含别人账号的），
    /// 而设备项**没有「属于哪个账号」的字段** —— 按现有数据，
    /// 「同账号」与「同共享网络」分不开。服务端补上账号字段后，
    /// 把这里改成 `TrustMode::SameAccount` 即可（**协议不用改**）。
    pub fn desktop_peer_trusted(&self, peer_id: &str) -> bool {
        let (devices, my_account) = {
            let state = self.read_state();
            let devices = state
                .account_devices
                .iter()
                .map(|device| meshlink_core::desktop::trust::TrustedDevice {
                    id: device.id.clone(),
                    account_id: None,
                })
                .collect::<Vec<_>>();
            let my_account = state
                .account
                .as_ref()
                .map(|account| account.account_id.clone());
            (devices, my_account)
        };
        meshlink_core::desktop::trust::peer_trusted(
            peer_id,
            &devices,
            my_account.as_deref(),
            meshlink_core::desktop::trust::TrustMode::SameNetwork,
        )
    }

    /// 我加入的共享网络。
    pub async fn list_networks(&self) -> Result<Vec<meshlink_core::api::account::AccountNetwork>> {
        let stored = self
            .read_state()
            .account
            .clone()
            .ok_or_else(|| Error::Other("还没登录账号".to_string()))?;
        let service = self
            .account_factory
            .create(&stored.server, &self.dir)
            .await
            .map_err(account::account_error)?;
        service
            .networks(&stored.token)
            .await
            .map_err(account::account_error)
    }

    /// 创建一个共享网络。
    ///
    /// **建完就进去**（切进那个网络）：用户刚建的网络，目的就是要用。
    pub async fn create_network(
        &self,
        name: &str,
    ) -> Result<meshlink_core::api::account::AccountNetwork> {
        let stored = self
            .read_state()
            .account
            .clone()
            .ok_or_else(|| Error::Other("还没登录账号".to_string()))?;
        let service = self
            .account_factory
            .create(&stored.server, &self.dir)
            .await
            .map_err(account::account_error)?;
        let network = service
            .create_network(&stored.token, name)
            .await
            .map_err(account::account_error)?;
        // 建完就进去（“我建这个网络就是要用它”）。
        self.enter_network(&network).await?;
        Ok(network)
    }

    /// 用加入口令加入一个共享网络。
    ///
    /// **加完就进去**：用户拿着口令进来就是要用这个网络。
    pub async fn join_network(
        &self,
        join_key: &str,
    ) -> Result<meshlink_core::api::account::AccountNetwork> {
        let stored = self
            .read_state()
            .account
            .clone()
            .ok_or_else(|| Error::Other("还没登录账号".to_string()))?;
        let service = self
            .account_factory
            .create(&stored.server, &self.dir)
            .await
            .map_err(account::account_error)?;
        let network = service
            .join_network(&stored.token, join_key)
            .await
            .map_err(account::account_error)?;
        // 加完就进去。
        self.enter_network(&network).await?;
        Ok(network)
    }

    /// 退出（或解散）一个共享网络。
    ///
    /// **退出的正好是当前所在的网络** → 自动切回账号自己的房间
    /// （否则设备就卡在一个已经不存在的房间里了）。
    pub async fn leave_network(&self, network_id: &str) -> Result<()> {
        let stored = self
            .read_state()
            .account
            .clone()
            .ok_or_else(|| Error::Other("还没登录账号".to_string()))?;
        let service = self
            .account_factory
            .create(&stored.server, &self.dir)
            .await
            .map_err(account::account_error)?;
        service
            .leave_network(&stored.token, network_id)
            .await
            .map_err(account::account_error)?;
        // 当前就在这个网络里 → 切回个人房间。
        if self
            .read_state()
            .account
            .as_ref()
            .and_then(|a| a.network_id.as_deref())
            == Some(network_id)
        {
            self.switch_to_personal_room()?;
        }
        Ok(())
    }

    /// 切换到另一个共享网络（**不用密码**：设备凭据已经存着了）。
    ///
    /// 做的事：把本地凭据里的房间密钥换成目标网络的，再重建链路层
    /// （组号是 `derive_room_id(room_key, network_id)` 派生出来的，变了就得重建）。
    pub async fn switch_network(&self, network_id: &str) -> Result<()> {
        let networks = self.list_networks().await?;
        let network = networks
            .iter()
            .find(|network| network.id == network_id)
            .ok_or_else(|| Error::Other(format!("没有这个共享网络（{network_id}）")))?
            .clone();
        self.enter_network(&network).await?;
        Ok(())
    }

    /// **切回账号自己的房间**（退出共享网络，回到「同账号设备都在这里」那张网）。
    ///
    /// 这是共享网络的“个人默认网络”：同账号的设备天然在一起，
    /// 不需要建任何东西。共享网络是给「多个人一起用」准备的额外空间。
    pub fn switch_to_personal_room(&self) -> Result<()> {
        let alias = self.read_state().alias.clone();
        let stored = {
            let mut state = self.write_state();
            let mut stored = state
                .account
                .clone()
                .ok_or_else(|| Error::Other("还没登录账号".to_string()))?;
            // 房间密钥换回**账号自己的**那份（`own_room_key`）。
            stored.room_key = account::own_room_key(&stored).to_string();
            stored.network_id = None;
            account::save(&self.dir, &stored).map_err(account::account_error)?;
            state.account = Some(stored.clone());
            stored
        };
        // 组号变了 → 配置文件也要跟着改（链路层按它启动）。
        //
        // **必须在锁外面调**：`apply_link_config` 自己也要拿写锁（不可重入）。
        self.apply_link_config(&stored, &alias)?;
        // 重建链路层：旧会话要停（否则会变成「还在旧组里的幽灵成员」）。
        self.restart_online();
        Ok(())
    }

    /// **进入一个共享网络**（换房间密钥 + 重建链路层）。
    ///
    /// 账号自己的房间密钥**一直保留着**（`own_room_key`），
    /// 所以随时能切回去（见 [`App::switch_to_personal_room`]）。
    async fn enter_network(
        &self,
        network: &meshlink_core::api::account::AccountNetwork,
    ) -> Result<()> {
        let alias = self.read_state().alias.clone();
        let stored = {
            let mut state = self.write_state();
            let mut stored = state
                .account
                .clone()
                .ok_or_else(|| Error::Other("还没登录账号".to_string()))?;
            // 自己的房间密钥保留着（第一次用共享网络时它就是现有的 room_key）。
            let own = account::own_room_key(&stored).to_string();
            stored.own_room_key = own;
            stored.room_key = network.room_key.clone();
            stored.network_id = Some(network.id.clone());
            account::save(&self.dir, &stored).map_err(account::account_error)?;
            state.account = Some(stored.clone());
            stored
        };
        // 组号变了 → 配置文件也要跟着改（链路层按它启动）。
        //
        // **必须在锁外面调**：`apply_link_config` 自己也要拿写锁（不可重入）。
        self.apply_link_config(&stored, &alias)?;
        // 重建链路层：旧会话要停（否则会变成「还在旧组里的幽灵成员」）。
        self.restart_online();
        Ok(())
    }

    /// 把 mesh 里的**名字**解析成虚拟 IP。
    ///
    /// 名字可以是**别名**（中文也行）或**节点 ID**，带不带 `.meshlink` 都行。
    pub fn resolve_name(&self, name: &str) -> Option<std::net::Ipv4Addr> {
        let state = self.read_state();
        let peers: Vec<(String, String, Option<std::net::Ipv4Addr>)> = state
            .online
            .as_ref()
            .map(|session| {
                session
                    .manager
                    .members()
                    .into_iter()
                    .map(|member| (member.id, member.alias, member.vip))
                    .collect()
            })
            .unwrap_or_default();
        let self_entry = Some((
            state.alias.clone(),
            state
                .online
                .as_ref()
                .and_then(|session| session.manager.vip())
                .or(state.vip),
        ));
        let table = crate::dns::name_table(&peers, self_entry);
        let wanted = name.trim();
        table
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(wanted))
            .map(|(_, vip)| *vip)
    }

    /// 读一个文本文件（读不到就空串）。
    fn read_text_file(&self, path: &Path) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// 登录 / 注册。
    ///
    /// 时序：
    ///
    /// 1. 账号服务器地址（空 → 默认地址）；
    /// 2. 连账号服务器（core 的 `AccountClient`）；
    /// 3. 登录（`register = false`）或注册（`register = true`）；
    /// 4. 拿到会话 → **凭据写进 `account.json`**；
    /// 5. 组号 = `derive_room_id(room_key, account_id)` → 写组网参数；
    /// 6. 拉一次账号的设备列表；
    /// 7. 起链路层（后台；注册时带设备凭据）。
    pub async fn login(&self, request: &LoginRequest) -> Result<AccountInfo> {
        let server = account::resolve_server(request.server.as_deref()).map_err(Error::Other)?;
        let service = self
            .account_factory
            .create(&server, &self.dir)
            .await
            .map_err(account::account_error)?;
        let stored =
            account::login_and_store(service.as_ref(), &self.dir, &server, request, &self.node_id)
                .await
                .map_err(account::account_error)?;

        {
            let mut state = self.write_state();
            state.account = Some(stored.clone());
            state.logged_in = true;
            state.credential = account::credential_bytes(&stored).ok();
            // `/R5` 的 alias 是**不带机器标识**的那个名字。
            state.alias = account::resolve_alias(&request.device_name, &self.node_id);
            state.account_devices.clear();
            state.account_error = None;
        }

        // 组网参数变了 → 旧的链路层要拆掉重起（同一个节点 ID 不能同时在两个组里）。
        let old = self.read_state().config.clone();
        let alias = account::resolve_alias(&request.device_name, &self.node_id);
        self.apply_link_config(&stored, &alias)?;
        let new = self.read_state().config.clone();
        let restart = match new.as_ref() {
            Some(new) => needs_link_restart(old.as_ref(), new),
            None => true,
        };
        if self.read_state().online.is_some() && restart {
            self.teardown().await;
        }

        // 拉一次账号的设备列表（拉不到也没关系：列表会退回链路层的成员表）。
        if let Err(err) = self.refresh_account_devices().await {
            tracing::warn!("拉账号的设备列表失败：{err}");
        }

        // 登录后设备列表也变了（多了本机那台）→ 一起推。
        self.refresh_status();
        // 起链路层（后台；不等它完，API 立刻能回）。
        self.start_online();
        Ok(account::info(&stored))
    }

    /// 注销：令牌作废 + 清凭据 + 清组网参数。
    ///
    /// **链路层由调用方停**（跟「离开网络」一样：先停链路层再清凭据，
    /// 免得链路层还在拿旧凭据报到）。
    pub async fn logout(&self) -> Result<()> {
        // 1. 通知账号服务器（令牌作废）——尽力而为，连不上也要清本地凭据。
        // **别把读锁带过 await**（读锁不是 Send，future 就不 Send 了）。
        let stored = self.read_state().account.clone();
        if let Some(stored) = stored {
            match self.account_factory.create(&stored.server, &self.dir).await {
                Ok(service) => {
                    if let Err(err) = service.logout(&stored.token).await {
                        tracing::warn!("账号服务器注销失败（本地凭据照样清掉）：{err:?}");
                    }
                }
                Err(err) => {
                    tracing::warn!("连不上账号服务器（本地凭据照样清掉）：{err:?}");
                }
            }
        }
        // 2. 清凭据文件。
        account::clear(&self.dir).map_err(account::account_error)?;
        // 3. 清状态（账号没了，组网参数也没用了）。
        {
            let mut state = self.write_state();
            state.account = None;
            state.logged_in = false;
            state.credential = None;
            state.account_devices.clear();
            state.account_error = None;
            if let Some(config) = state.config.as_mut() {
                config.room.clear();
                config.alias.clear();
                if let Err(err) = config.save(&self.dir) {
                    tracing::warn!("写组网配置失败：{err}");
                }
            }
            state.alias.clear();
        }
        // 账号没了 → 设备列表与状态都变了。
        self.refresh_status();
        Ok(())
    }

    /// 改账号里**某台设备**的名字（界面上的「重命名」）。
    pub async fn rename_account_device(&self, device_id: &str, name: &str) -> Result<()> {
        let device_id = device_id.trim();
        if device_id.is_empty() {
            return Err(Error::Other("设备 id 不能为空".to_string()));
        }
        let name = api::config::clamp_alias(name)?;
        let stored = self.read_state().account.clone().ok_or(Error::NotJoined)?;
        let service = self
            .account_factory
            .create(&stored.server, &self.dir)
            .await
            .map_err(account::account_error)?;
        service
            .rename(&stored.token, device_id, &name)
            .await
            .map_err(account::account_error)?;
        // 名字变了 → 设备列表要刷新。
        self.refresh_account_devices().await?;
        Ok(())
    }

    /// 把账号里的**某台设备**移除（凭据立即作废；界面上的「移除」）。
    pub async fn remove_account_device(&self, device_id: &str) -> Result<()> {
        let device_id = device_id.trim();
        if device_id.is_empty() {
            return Err(Error::Other("设备 id 不能为空".to_string()));
        }
        let stored = self.read_state().account.clone().ok_or(Error::NotJoined)?;
        // 不能移除自己（那等于退出账号）—— 退出走 `logout`。
        if device_id == stored.device.id {
            return Err(Error::Other("不能移除本机，请用「退出登录」".to_string()));
        }
        let service = self
            .account_factory
            .create(&stored.server, &self.dir)
            .await
            .map_err(account::account_error)?;
        service
            .remove(&stored.token, device_id)
            .await
            .map_err(account::account_error)?;
        self.refresh_account_devices().await?;
        Ok(())
    }

    /// 改本机设备名（账号里改 + 本地跟着改）。
    pub async fn rename_device(&self, name: &str) -> Result<()> {
        // 名字规则只有一份（core 的 `clamp_alias`）。
        let name = api::config::clamp_alias(name)?;
        let stored = self.read_state().account.clone().ok_or(Error::NotJoined)?;
        let service = self
            .account_factory
            .create(&stored.server, &self.dir)
            .await
            .map_err(account::account_error)?;
        service
            .rename(&stored.token, &stored.device.id, &name)
            .await
            .map_err(account::account_error)?;

        {
            let mut state = self.write_state();
            if let Some(account) = state.account.as_mut() {
                account.device.name = name.clone();
            }
            state.alias = name.clone();
            if let Some(config) = state.config.as_mut() {
                config.alias = name.clone();
                if let Err(err) = config.save(&self.dir) {
                    tracing::warn!("写组网配置失败：{err}");
                }
            }
        }
        // 凭据文件里的名字也改一份（不然下次启动又变回去了）。
        //
        // **注意**：账号里的设备名带机器标识（`名字 (abcdef)`），
        // 改名时要把标识补回去 —— 服务端按设备名去重，标识不能丢。
        let mut updated = stored;
        updated.device.name = account::resolve_device_name(&name, &self.node_id);
        if let Err(err) = account::save(&self.dir, &updated) {
            tracing::warn!("写账号凭据失败：{err:?}");
        }
        // 名字改了 → 设备列表与状态都变了。
        self.refresh_status();
        Ok(())
    }

    /// 刷新账号的设备列表（缓存）。
    ///
    /// **拉不到不报错**：账号服务器连不上时，设备列表退回链路层的成员表。
    ///
    /// ## 在共享网络里要查「整个网络」的设备（2026-11-26 修的真 bug）
    ///
    /// 「有哪些设备」在个人房间里 = 本账号的设备（`/api/devices`）；
    /// 在**共享网络**里 = **所有成员**的设备（`/api/networks/devices`）——
    /// 共享网络的意义就是「多个人各自的设备都在同一张网里」。
    ///
    /// 以前只查 `/api/devices`，于是共享网络里**别人的设备一台都看不到**
    /// （界面显示的只有自己那几台，其他人就是「进来了但列表里没有」）。
    pub async fn refresh_account_devices(&self) -> Result<()> {
        // **别把读锁带过 await**（读锁不是 Send，future 就不 Send 了）。
        let stored = self.read_state().account.clone();
        let Some(stored) = stored else {
            return Ok(());
        };
        let service = self
            .account_factory
            .create(&stored.server, &self.dir)
            .await
            .map_err(account::account_error)?;
        // 共享网络里查全网的设备；个人房间查本账号的设备。
        let network_id = stored.network_id.clone();
        let fetched = match network_id.as_deref() {
            Some(network_id) => service.network_devices(&stored.token, network_id).await,
            None => service.devices(&stored.token).await,
        };
        let devices = match fetched {
            Ok(devices) => devices,
            Err(err) => {
                // 令牌过期了（服务器把会话作废了）→ 标记成「没登录」，
                // 让用户知道要重新登录。
                if matches!(err, AccountError::Unauthorized) {
                    let mut state = self.write_state();
                    state.logged_in = false;
                    state.account_error = Some("登录已过期了，请重新登录".to_string());
                    drop(state);
                    self.publish_status();
                }
                return Err(account::account_error(err));
            }
        };
        {
            let mut state = self.write_state();
            state.account_devices = devices;
            state.account_error = None;
            state.logged_in = true;
        }
        // 账号的设备列表变了 → 设备列表事件要推出去（否则界面一直显示离线）。
        self.refresh_status();
        // 老版本在 Linux 上把本机的设备名注册成了**节点 ID** → 改成主机名。
        self.heal_own_device_name(&service, &stored).await;
        Ok(())
    }

    /// **把账号里本机的设备名从节点 ID 改成主机名**（老版本的遗留）。
    ///
    /// **什么时候需要**：以前在 Linux 上拿不到主机名
    /// （`HOSTNAME` 是 bash 的 shell 变量、systemd 的服务里没有），
    /// 于是登录/注册时把设备名注册成了**节点 ID**（`node.f54e…`）——
    /// 界面上设备名就是一串十六进制。
    ///
    /// **只改一次**：改完就不是节点 ID 了，这个函数以后就是空转。
    /// 失败不致命（下次刷新再试；用户也能在界面上手动改名）。
    async fn heal_own_device_name(
        &self,
        service: &Arc<dyn crate::account::AccountService>,
        stored: &AccountFile,
    ) {
        if !account::looks_like_node_id(&stored.device.name) {
            return;
        }
        let alias = account::default_alias(&stored.device.id);
        if alias == stored.device.name {
            // 连主机名都拿不到 → 没什么可改的（还是节点 ID）。
            return;
        }
        if let Err(err) = service
            .rename(&stored.token, &stored.device.id, &alias)
            .await
        {
            tracing::warn!("把本机设备名从节点 ID 改成主机名失败：{err}");
            return;
        }
        tracing::info!("账号里本机的设备名原来是节点 ID，已改成主机名：{alias}");
        // 本地凭据里的名字也改掉（不然重启后又显示旧的节点 ID）。
        if let Ok(Some(mut file)) = account::load(&self.dir) {
            file.device.name = alias.clone();
            if let Err(err) = account::save(&self.dir, &file) {
                tracing::warn!("写本地凭据失败（设备名没同步）：{err}");
            }
        }
        // 内存里的别名也换掉（界面马上能看到新名字）。
        // 设备列表的刷新交给**定期循环**（不能在这里再调 `refresh_account_devices`
        // —— 那会递归）。
        {
            let mut state = self.write_state();
            state.alias = alias;
        }
        self.refresh_status();
    }

    /// 账号刷新循环：定期用令牌刷新设备列表。
    ///
    /// **账号服务器连不上不是致命的**：设备列表退回链路层的成员表，
    /// 守护进程照常跑（界面显示「未连接」）。
    pub async fn refresh_account_loop(&self) {
        let mut ticker = tokio::time::interval(ACCOUNT_REFRESH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            if !self.read_state().logged_in {
                continue;
            }
            if let Err(err) = self.refresh_account_devices().await {
                tracing::warn!("刷新账号设备列表失败：{err}");
            }
        }
    }

    /// 用账号的凭据写组网参数（组号派生自 `room_key` + `account_id`）。
    fn apply_link_config(
        &self,
        stored: &meshlink_core::api::account::AccountFile,
        alias: &str,
    ) -> Result<()> {
        // 会合地址：**覆盖优先**（`--server`），没覆盖才按账号服务器地址推导。
        let server = match self.rendezvous_override() {
            Some(server) => server,
            None => account::rendezvous_addr(&stored.server).map_err(Error::Other)?,
        };
        let config = Config {
            server,
            room: account::room_id(stored),
            alias: alias.to_string(),
        };
        config.save(&self.dir)?;
        {
            let mut state = self.write_state();
            state.config = Some(config);
            state.alias = alias.to_string();
        }
        self.publish_status();
        Ok(())
    }

    /// 停掉链路层（离开网络 / 注销时用）。
    ///
    /// * **链路层先停**（[`Session::shutdown`] 的第一步：掐后台任务 + 关连接 +
    ///   发 `/U3` 注销）：不停的话它会继续向会合服务器报到 → 变成「幽灵成员」。
    ///   这一步**同步等**：注销报文先出去，本机紧接着重新加入时，
    ///   新登记才不会被那条迟到的注销抵掉。
    /// * **IP 层慢活**（关虚拟网卡尤其慢）：丢到后台，请求立刻返回。
    async fn stop_link(&self) {
        if let Some(session) = self.detach_online() {
            session.manager.shutdown().await;
            tokio::task::spawn_blocking(move || {
                tracing::info!("停链路层：停泵、删路由、关网卡");
                session.stop_ip_layer();
            });
        }
    }

    /// 命令行直传的别名：内存里一定生效，有配置就顺手写盘。
    pub fn set_startup_alias(&self, alias: &str) -> Result<()> {
        let alias = api::config::clamp_alias(alias)?;
        let mut state = self.write_state();
        let mut saved = false;
        if let Some(config) = state.config.as_mut() {
            config.alias = alias.clone();
            saved = config.save(&self.dir).is_ok();
        }
        state.alias = alias;
        drop(state);
        if saved {
            self.publish_status();
        }
        Ok(())
    }

    /// 离开网络：清掉配置里的组号与设备名（**账号留着**，节点 ID 与令牌不动）。
    ///
    /// 「离开」= 不在这张网里了；「注销」才是把账号也删了（`Request::Logout`）。
    pub fn leave(&self) -> Result<()> {
        {
            let mut state = self.write_state();
            if let Some(config) = state.config.as_mut() {
                config.room.clear();
                config.alias.clear();
                config.save(&self.dir)?;
                state.alias.clear();
            }
        }
        self.publish_status();
        Ok(())
    }

    /// 链路层的配置。
    fn manager_config(&self, config: &Config, alias: &str) -> ManagerConfig {
        // 设备凭据（会合 v4 用）：登录之后才有。
        //
        // **没有它就进不了组**：房间号只是「组」的钥匙，设备凭据才是
        // 「你是哪台设备」的证明（同一账号的设备之间也不能冒名）。
        let credential = self.read_state().credential.clone().unwrap_or_default();
        // 房间密钥（QUIC 握手证明的共享密钥 —— 同一个账号的设备都一样）。
        let room_key = self
            .read_state()
            .account
            .as_ref()
            .map(|account| account.room_key.clone())
            .unwrap_or_default();
        ManagerConfig {
            servers: vec![config.server],
            // 中继的 **IP**：端口是会合服务器按「每对节点一个」下发的，
            // 这里的端口没用。默认用会合服务器的 IP（中继与会合同机部署）。
            relay: Some(self.relay_addr(config)),
            // 房间密钥：QUIC 握手证明用它（两端必须一样 → 同一个账号的 room_key）。
            room: room_key,
            // **算好的组号**（账号体系）：`derive_room_id(room_key, account_id)`。
            //
            // 必须与服务端账号记录里存的 `room_id` **逐字节一致**，
            // 否则两台设备进不了同一个组。
            room_id: Some(config.room.clone()),
            // 设备凭据（会合 v4 用；没登录就是空的）。
            credential,
            // 节点 ID：**登录之后用账号里的设备 ID**（会合服务器按它校验凭据）。
            id: self.effective_node_id(),
            alias: alias.to_string(),
            bind: "0.0.0.0:0".parse().expect("固定地址"),
            budget: control::Budget::DEFAULT,
            upgrade_window: UPGRADE_WINDOW,
            upgrade: true,
            stun: stun::DEFAULT_SERVERS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            // `--nat-behavior` / `MESHLINK_NAT_BEHAVIOR`（`None` = 按实测自动判断）。
            nat_override: *self.nat_override.read().expect("NAT 锁中毒了"),
            // **默认开 IPv6 直连通道**：本机有公网 IPv6 时可以走 IPv6 直连。
            // 绑不上（没有 IPv6 协议栈、或被策略挡住）只记一条 INFO，不影响启动。
            bind_v6: meshlink_core::link::manager::DEFAULT_BIND_V6,
            v6_override: None,
            extra_candidates: Vec::new(),
        }
    }

    /// 中继地址（`--relay` 优先，否则用会合服务器的 IP）。
    fn relay_addr(&self, config: &Config) -> SocketAddr {
        self.relay
            .read()
            .expect("中继锁中毒了")
            .unwrap_or(config.server)
    }

    /// 我们要打出去的地址（会合服务器 + 中继）：主机路由要把它们钉在物理网关上。
    fn endpoints(&self, config: &Config) -> Vec<SocketAddr> {
        let mut out = vec![config.server];
        let relay = self.relay_addr(config);
        if relay.ip() != config.server.ip() {
            out.push(relay);
        }
        out
    }

    /// 刷新状态（虚拟 IP / 公网映射 / 设备列表都会随时间变）。
    fn refresh_status(&self) {
        let devices = self.devices();
        let (session, vip, public, tun) = {
            let state = self.read_state();
            (
                state.online.clone(),
                state.vip,
                state.public,
                state.tun.clone(),
            )
        };
        // **先查链路层，再拿写锁**：写状态时不能调 `Session` 的方法
        // （链断时这里曾经把整个 API 冻住）。
        let vip = session
            .as_ref()
            .and_then(|session| session.manager.vip())
            .or(vip);
        let public = session
            .as_ref()
            .and_then(|session| session.manager.public())
            .or(public);
        let tun = session
            .as_ref()
            .and_then(|session| session.tun_status())
            .or(tun);
        let stats = session
            .as_ref()
            .and_then(|session| session.mesh())
            .map(|mesh| mesh.stats());
        let mut devices_changed = false;
        let mut status_changed = false;
        {
            let mut state = self.write_state();
            if state.vip != vip {
                state.vip = vip;
                status_changed = true;
            }
            if state.public != public {
                state.public = public;
                status_changed = true;
            }
            if state.tun != tun {
                state.tun = tun;
                status_changed = true;
            }
            if state.devices != devices {
                state.devices = devices;
                devices_changed = true;
            }
            // IP 泵的统计：变了就记一条日志（Status 的字段不能动）。
            if state.mesh_stats != stats {
                state.mesh_stats = stats;
                if let Some(stats) = stats {
                    // **降级成 debug**：统计每秒都在变（收发包数），
                    // 原来 info 一条 → 几十分钟几百条，把真正的日志淹掉。
                    tracing::debug!(
                        "IP 泵统计：收 {} 包 / 发 {} 包 / 丢(无链路) {} / 丢(防欺骗) {}",
                        stats.rx,
                        stats.tx,
                        stats.dropped_no_link,
                        stats.dropped_spoof
                    );
                }
            }
        }
        if !devices_changed && !status_changed {
            return;
        }
        // 一次发布（设备列表 + 状态）：订阅方按版本号拆开，不会丢。
        self.publish_events(devices_changed, status_changed);
    }

    /// 查一下虚拟网段是不是被别的软件占了（别的 VPN / 代理 TUN）。
    fn check_conflict(&self) {
        let Some(tun) = self.read_state().tun.clone() else {
            return;
        };
        let owner = router::route_owner(Ipv4Addr::new(100, 66, 0, 1))
            .ok()
            .flatten();
        let conflict = match owner {
            Some(owner) if owner != tun.iface => Some(format!(
                "虚拟网段 100.66.0.0/16 的路由落在「{owner}」上，不是我们的网卡 {}",
                tun.iface
            )),
            _ => None,
        };
        let mut state = self.write_state();
        state.conflict = conflict.clone();
        drop(state);
        if let Some(conflict) = conflict {
            tracing::warn!("{conflict}");
        }
    }

    /// 推一次状态事件。
    fn publish_status(&self) {
        self.publish_events(false, true);
    }

    /// 发布一次事件快照（设备列表 + 状态，各自带版本号）。
    ///
    /// **一次发布里带着两样**：订阅方按版本号判断哪一样变了，再拆成两条事件。
    /// 以前是分两次发，而 `watch` 只有一个槽位 —— 后一条会把前一条覆盖掉，
    /// 设备列表事件就这么丢了（界面一直显示「离线」，其实链路是通的）。
    fn publish_events(&self, devices_changed: bool, status_changed: bool) {
        if devices_changed {
            self.devices_version.fetch_add(1, Ordering::Relaxed);
        }
        if status_changed {
            self.status_version.fetch_add(1, Ordering::Relaxed);
        }
        self.publish_snapshot();
    }

    /// **推一次串流会话列表事件**（会话状态变了 / 测到了新的延迟）。
    ///
    /// 推的是**整份列表**（与设备列表 / 状态一个口径）——
    /// `watch` 通道只留最新一份，边缘事件会被覆盖掉。
    ///
    /// `latency` 是**边沿事件**（每次探测报一次），单独一个槽：
    /// 带了新的样本就记下来（下次发布继续带着，订阅方按值去重）。
    fn publish_desktop(&self, latency: Option<meshlink_core::api::LatencySample>) {
        if let Some(sample) = latency {
            *self.latency.write().expect("延迟锁中毒了") = Some(sample);
        }
        self.desktop_version.fetch_add(1, Ordering::Relaxed);
        self.publish_snapshot();
    }

    /// 发布一次事件快照（设备列表 + 状态 + 串流会话，各自带版本号）。
    fn publish_snapshot(&self) {
        let status = self.status();
        let devices = self.read_state().devices.clone();
        let latency = self.latency.read().expect("延迟锁中毒了").clone();
        self.events.send_replace(Some(EventSnapshot {
            devices,
            devices_version: self.devices_version.load(Ordering::Relaxed),
            status,
            status_version: self.status_version.load(Ordering::Relaxed),
            sessions: self.desktop_sessions.list(),
            desktop_version: self.desktop_version.load(Ordering::Relaxed),
            latency,
        }));
    }

    /// 自己的 `Arc`（后台任务要它才能 spawn）。
    fn arc(&self) -> Option<Arc<App>> {
        self.me.get().and_then(|weak| weak.upgrade())
    }

    /// 读状态（锁中毒了就直接 panic —— 那说明代码有 bug，不是运行时能补救的）。
    fn read_state(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state.read().expect("状态锁中毒了")
    }

    /// 写状态。
    fn write_state(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state.write().expect("状态锁中毒了")
    }
}

/// 状态刷新循环：虚拟 IP / 公网映射 / 设备列表都会变。
fn spawn_status_loop(app: Arc<App>, session: Arc<Session>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(STATUS_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut since_beat = 0u32;
        loop {
            ticker.tick().await;
            // 会话被换掉了（重新起了一个链路层）→ 这个循环收摊。
            let current = app.read_state().online.clone();
            if !current
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &session))
            {
                break;
            }
            app.refresh_status();
            // **心跳**（每 30 秒一条，INFO 级）。
            //
            // 为什么要有它：其它诊断日志（IP 泵统计、拨号失败）都在 debug 级，
            // 默认看不见 —— 一旦守护进程「没动静」，日志里什么都没有，
            // 根本分不清「它卡死了」还是「它活着只是没发生值得记的事」。
            // 这一条给出活着的证据：虚拟 IP、在跑的链路、IP 泵的收发计数。
            since_beat += 1;
            if since_beat as u64 * STATUS_INTERVAL.as_secs() >= HEARTBEAT_SECS as u64 {
                since_beat = 0;
                log_heartbeat(&app);
            }
        }
        tracing::debug!("状态刷新循环收摊");
    });
}

/// 记一条心跳（INFO 级）：证明守护进程活着，并带上链路的当前状态。
fn log_heartbeat(app: &App) {
    // **先克隆会话、立刻出锁**：心跳里要调 `manager.links()` / `members()`，
    // 不能与写状态的任务形成锁嵌套。
    let (session, vip) = {
        let state = app.read_state();
        (state.online.clone(), state.vip)
    };
    let links: Vec<String> = session
        .as_ref()
        .map(|session| {
            session
                .manager
                .links()
                .iter()
                .map(|link| {
                    // **关掉的链路不算数**：它已经断了，显示成「直连」会骗人
                    // （现场就出现过：链路断了界面还显示直连，ping 不通）。
                    let state = match link.state {
                        LinkState::Connected => path_label(link.path.kind).to_string(),
                        LinkState::Dialing => "连接中".to_string(),
                        LinkState::Closed => "已断开".to_string(),
                    };
                    format!(
                        "{}:{}（收 {} / 发 {}，{}ms）",
                        &link.peer_id[..link.peer_id.len().min(12)],
                        state,
                        human_bytes(link.rx_bytes),
                        human_bytes(link.tx_bytes),
                        link.rtt_ms.unwrap_or(0),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let stats = session
        .as_ref()
        .and_then(|session| session.mesh())
        .map(|mesh| mesh.stats());
    let (rx, tx) = match stats {
        Some(stats) => (stats.rx, stats.tx),
        None => (0, 0),
    };
    tracing::info!(
        "心跳：虚拟 IP {}，成员 {} 个，链路 [{}]，IP 泵 收 {} / 发 {}",
        vip.map(|vip| vip.to_string())
            .unwrap_or_else(|| "无".to_string()),
        session
            .as_ref()
            .map(|session| session.manager.members().len())
            .unwrap_or(0),
        links.join("、"),
        rx,
        tx
    );
}

/// 字节数写成人类看得懂的单位（心跳里用）。
fn human_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

/// 链路路径的标签（与前端 / CLI 对齐：`direct` / `relay` / `connecting`）。
fn path_label(kind: PathKind) -> &'static str {
    match kind {
        PathKind::Direct => "direct",
        PathKind::Relay => "relay",
    }
}

/// 守护进程实现串流会话的事件出口（**推界面事件**）。
///
/// 会话表变了 / 测到了往返延迟 → 推一次会话列表（含 `rtt_ms`）。
impl crate::desktop::viewer::DesktopEventSink for App {
    fn on_sessions_changed(&self) {
        self.publish_desktop(None);
    }

    fn on_latency(&self, session_id: &str, rtt_ms: f32) {
        tracing::debug!("串流会话 {session_id} 的往返延迟：{rtt_ms:.1} ms");
        self.publish_desktop(Some(meshlink_core::api::LatencySample {
            session_id: session_id.to_string(),
            rtt_ms,
        }));
    }
}

/// 守护进程实现 [`ApiHandler`]：本地 NDJSON API 的服务端逻辑。
#[async_trait]
impl ApiHandler for App {
    async fn call(&self, req: Request) -> api::Result<Value, (String, String)> {
        // 「登录」与「注册」的区分标志。
        //
        // **为什么在 match 之前算**：match 会把请求的字段拆走，
        // 那之后就借不到整个请求了。
        let register_flag = request_flag(&req, "register");
        match req {
            Request::Status => {
                let mut value = to_value(self.status())?;
                if let Value::Object(map) = &mut value {
                    // 组网失败的原因额外带一个字段（前端按已知字段读，多一个不影响）。
                    if let Some(err) = self.read_state().error.clone() {
                        map.insert("error".to_string(), Value::String(err));
                    }
                    // 会合服务器地址也带一个（**多一个键，不改 `Status` 的字段名**：
                    // 前端按已知字段读，多一个不影响）。
                    // 用户就靠它确认「现在连的是哪台会合服务器」。
                    if let Some(server) = self.current_server() {
                        map.insert("server".to_string(), Value::String(server.to_string()));
                    }
                }
                Ok(value)
            }

            // 防火墙：只查（不改系统）。
            Request::FirewallStatus => {
                let mut status = self.firewall_status();
                // **以系统的真实规则为准**（缓存里的那份可能是启动时的旧值）。
                //
                // 非 Windows 平台查不出「按程序放行」的真实状态（返回 `None`），
                // 这时**保留原值**（启动时写的那份「本平台未配置入站放行」）——
                // 拿 `true` 当答案会误报「已放行」，用户就不会去手工放行了。
                if let Some(allowed) = meshlink_core::firewall::inbound_allowed() {
                    status.allowed = Some(allowed);
                }
                self.set_firewall_status(status.clone());
                Ok(to_value(status)?)
            }

            // 防火墙：确保放行（必要时提权，会弹 UAC）。
            Request::EnsureFirewall => {
                let mode = match self.firewall_status().mode.as_str() {
                    "on" => meshlink_core::firewall::FirewallMode::On,
                    "off" => meshlink_core::firewall::FirewallMode::Off,
                    _ => meshlink_core::firewall::FirewallMode::Auto,
                };
                let supported = meshlink_core::firewall::supported();
                let error = meshlink_core::firewall::ensure_inbound_udp(mode, self.elevated).err();
                let allowed = meshlink_core::firewall::inbound_allowed();
                let note = if supported {
                    // 自动放行做得到的平台，也可能还有「自动做不了的那部分」
                    //（macOS：发往本机协议栈的虚拟网段流量）。
                    meshlink_core::firewall::platform_note()
                } else {
                    Some(meshlink_core::firewall::manual_hint())
                };
                let status = FirewallInfo {
                    mode: mode.as_str().to_string(),
                    configured: supported
                        && mode != meshlink_core::firewall::FirewallMode::Off
                        && error.is_none(),
                    allowed,
                    error,
                    note,
                };
                self.set_firewall_status(status.clone());
                self.publish_status();
                Ok(to_value(status)?)
            }

            Request::Login {
                username,
                password,
                device_name,
                server,
                network_id,
                ..
            } => {
                // **登录与注册是分开的两个动作**：用户明确说「我要注册」
                // 才建账号，不能靠「本地有没有凭据」去猜。
                //
                // core 的 `Request::Login` 里暂时**没有** `register` 字段
                // （房间模式那套变体正在被删），所以这里按 JSON 的键名读它：
                // core 加上 `register: bool` 之后，这里不用改就能用上；
                // 读不到就按「登录」处理（**不会**误建账号）。
                let register = register_flag;
                let request = LoginRequest {
                    username,
                    password,
                    device_name,
                    server,
                    mode: if register {
                        LoginMode::Register
                    } else {
                        LoginMode::Login
                    },
                    network_id,
                };
                match self.login(&request).await {
                    Ok(info) => Ok(json!({
                        "account": info,
                        "node_id": self.node_id,
                        "logged_in": true,
                        // 告诉客户端「这回到底是登录还是注册」——
                        // core 还没加 `register` 字段时，客户端靠它知道自己
                        // 的「注册」请求被当成了「登录」。
                        "registered": register,
                    })),
                    Err(err) => Err(business(err)),
                }
            }

            Request::Register {
                username,
                password,
                device_name,
                server,
                network_id,
            } => {
                // 注册 = 登录流程 + 「服务端建账号」这一个差别。
                let request = LoginRequest {
                    username,
                    password,
                    device_name,
                    server,
                    mode: LoginMode::Register,
                    network_id,
                };
                match self.login(&request).await {
                    Ok(info) => Ok(json!({
                        "account": info,
                        "node_id": self.node_id,
                        "logged_in": true,
                        "registered": true,
                    })),
                    Err(err) => Err(business(err)),
                }
            }

            Request::Logout => {
                // 注销 = **先停链路层**（跟离开网络一样），
                // 再让账号服务器把令牌作废 + 清本地凭据。
                self.stop_link().await;
                match self.logout().await {
                    Ok(()) => Ok(json!({ "logged_in": false })),
                    Err(err) => Err(business(err)),
                }
            }

            Request::Account => {
                let account = self.account_info();
                let devices = self.devices();
                Ok(json!({ "account": account, "devices": devices }))
            }

            Request::Leave => {
                // 离开网络 = **停链路层，但保留账号**。
                //
                // 「离开」只是不在这张网里了；账号还在（下次启动还能自动入网）。
                // 「注销」才是把账号也删了（`Request::Logout`）。
                self.leave().map_err(business)?;
                self.stop_link().await;
                Ok(json!({ "joined": false }))
            }

            Request::Devices => {
                // 先试一次实时的（账号服务器可达时列表是最新的）；
                // 拉不到就用缓存，再不济退回链路层的成员表 —— **列表不能空**。
                if let Err(err) = self.refresh_account_devices().await {
                    tracing::warn!("拉账号的设备列表失败（退回本地链路层的成员表）：{err}");
                }
                Ok(to_value(self.devices())?)
            }

            Request::Forward {
                listen,
                peer,
                target,
            } => match self.forwarder.add(listen, peer, target).await {
                Ok(info) => Ok(to_value(info)?),
                Err(err) => Err(business(err)),
            },

            Request::ForwardList => Ok(json!({ "forwards": self.forwarder.list() })),

            // 入站隧道的目标许可策略（本机的安全设置）。
            Request::ForwardPolicy => Ok(json!({
                "policy": self.forwarder.policy().as_string(),
            })),

            Request::SetForwardPolicy { policy } => {
                // **认不出来就报错**：默默退回默认值的话，用户以为放开了、
                // 实际没放开（或者反过来）。
                let parsed =
                    meshlink_core::tunnel::TargetPolicy::parse(&policy).ok_or_else(|| {
                        (
                            "invalid".to_string(),
                            format!(
                                "看不懂的策略写法 {policy:?}：\
                             用 loopback（只允许回环，默认）/ all（全允许）/ \
                             allow:10.0.0.0/8,192.168.1.10（允许列表）"
                            ),
                        )
                    })?;
                self.forwarder.set_policy(parsed.clone());
                // 落盘：下次启动继续用。
                if let Err(err) = Forwarder::save_policy(&self.dir, &parsed) {
                    tracing::warn!("写入站隧道策略失败（{err}）——本次运行仍然生效");
                }
                tracing::info!("入站隧道策略已改成 {}", parsed.as_string());
                Ok(json!({ "policy": parsed.as_string() }))
            }

            Request::ForwardRemove { listen } => match self.forwarder.remove(&listen) {
                Ok(info) => Ok(json!({
                    "removed": true,
                    "listen": info.listen.to_string(),
                    "peer": info.peer,
                    "target": info.target.to_string(),
                })),
                Err(err) => Err(business(err)),
            },

            // 诊断：逐项给结论（只读不改）。
            Request::Doctor => Ok(to_value(self.doctor_report())?),

            // 共享网络：列出 / 创建 / 加入 / 退出。
            Request::Networks => {
                let networks = self.list_networks().await.map_err(business)?;
                Ok(to_value(networks)?)
            }
            Request::CreateNetwork { name } => {
                let network = self.create_network(&name).await.map_err(business)?;
                Ok(to_value(network)?)
            }
            Request::JoinNetwork { join_key } => {
                let network = self.join_network(&join_key).await.map_err(business)?;
                Ok(to_value(network)?)
            }
            Request::LeaveNetwork { network_id } => {
                self.leave_network(&network_id).await.map_err(business)?;
                Ok(json!({ "ok": true }))
            }
            Request::SwitchNetwork { network_id } => {
                self.switch_network(&network_id).await.map_err(business)?;
                Ok(json!({ "ok": true }))
            }
            // 切回账号自己的房间（共享网络的“个人默认网络”）。
            Request::SwitchToPersonalRoom => {
                self.switch_to_personal_room().map_err(business)?;
                Ok(json!({ "ok": true }))
            }

            // 名字解析：mesh 里的名字 → 虚拟 IP。
            Request::Resolve { name } => {
                let ip = self.resolve_name(&name);
                Ok(json!({
                    "name": name,
                    "ip": ip.map(|v| v.to_string()),
                }))
            }

            // 测速：量一条链路有多快。
            Request::SpeedTest { peer, bytes } => {
                let result = self.speed_test(&peer, bytes).await.map_err(business)?;
                Ok(to_value(result)?)
            }

            // 支持包：把排查要用的东西打成一包（已脱敏）。
            Request::SupportBundle { out } => {
                let path = out.as_ref().map(PathBuf::from);
                let bundle = self.support_bundle(path.as_deref()).map_err(business)?;
                Ok(to_value(api::SupportBundle {
                    path: bundle.path.to_string_lossy().to_string(),
                    files: bundle.files,
                })?)
            }

            // `subscribe` 由服务端截胡（它自己回 ok 并登记订阅），走不到这里。
            Request::Subscribe => Ok(json!({ "subscribed": true })),

            // 服务管理（装 / 启 / 停 / 状态）。
            //
            // **特权在守护进程这边**：CLI 与 Web 只是转发，
            // systemd / launchd / SCM 的实际操作由守护进程以特权身份执行。
            Request::Service { action, copy } => {
                // **同步的服务操作会阻塞 worker**（子进程 + sleep）——
                // 放到阻塞线程池里，别把异步运行时的一个 worker 占死
                // （1 核的 NAS 上只有 1 个 worker）。
                let status =
                    tokio::task::spawn_blocking(move || crate::service::handle(action, copy))
                        .await
                        .map_err(|err| ("api".to_string(), format!("服务操作没跑完：{err}")))??;
                Ok(to_value(status)?)
            }

            // ── 串流远程桌面 ───────────────────────────────────────────
            Request::DesktopHostRegister { caps, exe_path } => {
                let (host_port, host_token) = self
                    .desktop_bridge
                    .register_host_with_path(caps, exe_path)
                    .await
                    .map_err(|err| ("api".to_string(), err.to_string()))?;
                Ok(to_value(serde_json::json!({
                    "host_port": host_port,
                    "host_token": host_token,
                }))?)
            }

            // 桌面端主动退出：记下「这次是自己走的」，之后控制连接断开就不当崩溃去拉它。
            Request::DesktopHostUnregister => {
                self.desktop_bridge.host_gone().await;
                Ok(to_value(serde_json::json!({}))?)
            }

            Request::DesktopStatus => Ok(to_value(api::DesktopStatusView {
                host: self.desktop_bridge.has_host().await,
                host_caps: self.desktop_bridge.host_caps().await,
                sessions: self.desktop_sessions.list(),
            })?),

            Request::DesktopSessionOpen {
                peer,
                max_w,
                max_h,
                max_fps,
                bitrate_kbps,
                controls,
                monitor,
                caps,
                prefer_hw,
                scale_mode,
                viewer_w,
                viewer_h,
            } => {
                // 找到对端的链路（没连上就明确报错）。
                let session = self
                    .read_state()
                    .online
                    .clone()
                    .ok_or(("not_joined".to_string(), "还没有加入网络".to_string()))?;
                // **等链路要有时限**：对端不在线时 `wait_link` 会一直等，
                // 而 `Client::call` 那边 10 秒就超时了 —— 这里 3 秒先报清楚。
                // （握手本身再给 6 秒，总共不超 9 秒，留出往返余量。）
                let arc = match tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    session.manager.wait_link(&peer),
                )
                .await
                {
                    Ok(Ok(link)) => link,
                    Ok(Err(err)) => {
                        return Err(("api".to_string(), format!("拿不到到 {peer} 的链路：{err}")))
                    }
                    Err(_) => {
                        return Err(("api".to_string(), format!("对方不在线或还没连上（{peer}）")))
                    }
                };
                let hello = meshlink_core::desktop::negotiate::Hello {
                    ver: 1,
                    codec: "h264".to_string(),
                    max_w,
                    max_h,
                    max_fps,
                    bitrate_kbps,
                    monitor,
                    controls,
                    // **主控端的能力位**：被控端据此决定能不能给它发新帧类型。
                    // **按主控端自己声明的来**（见 [`crate::desktop::viewer::hello_caps`]）——
                    // 守护进程不知道界面上能不能渲染光标通道，替它补就是在撒谎。
                    caps: crate::desktop::viewer::hello_caps(caps),
                    prefer_hw,
                    scale_mode,
                    viewer_w,
                    viewer_h,
                };
                // 开流（握手最多等 5 秒）。
                let (session_id, ack) = crate::desktop::viewer::Viewer::open(
                    &self.desktop_sessions,
                    &arc.conn,
                    &peer,
                    &hello,
                )
                .await
                .map_err(|err| ("api".to_string(), err.to_string()))?;
                // 帧端口（桌面端用它拉帧；Web 端用帧分发中心）。
                // **进程级单例**：第一次开，之后所有会话复用同一个端口。
                let (frame_port, frame_token) = self
                    .frame_port
                    .get_or_try_init(|| {
                        crate::desktop::viewer::open_frame_port(self.desktop_sessions.hub_inner())
                    })
                    .await
                    .map_err(|err| ("api".to_string(), err.to_string()))?;
                // **握手结果一并返回**：界面要靠它建解码器（分辨率不对 WebCodecs 直接拒解）。
                Ok(to_value(serde_json::json!({
                    "session_id": session_id,
                    "frame_port": frame_port,
                    "frame_token": frame_token,
                    "w": ack.w,
                    "h": ack.h,
                    "fps": ack.fps,
                    "monitors": ack.monitors,
                    // 工具栏要显示「实际生效值」—— 编码器、码率、帧率上限。
                    "bitrate_kbps": ack.bitrate_kbps,
                    "encoder": ack.encoder,
                    "max_fps": ack.max_fps,
                }))?)
            }

            Request::DesktopSessionInput { session_id, events } => {
                self.desktop_sessions
                    .send_input(&session_id, &events)
                    .await
                    .map_err(|err| ("api".to_string(), err.to_string()))?;
                Ok(Value::Null)
            }

            Request::DesktopSessionKeyframe { session_id } => {
                self.desktop_sessions
                    .request_keyframe(&session_id)
                    .await
                    .map_err(|err| ("api".to_string(), err.to_string()))?;
                Ok(Value::Null)
            }

            Request::DesktopSessionFeedback {
                session_id,
                recv_frames,
                lost_frames,
                dec_ms,
                queue_ms,
                rtt_us,
                jitter_us,
            } => {
                let feedback = api::DesktopSessionFeedback {
                    session_id,
                    recv_frames,
                    lost_frames,
                    dec_ms,
                    queue_ms,
                    rtt_us,
                    jitter_us,
                };
                self.desktop_sessions
                    .send_feedback(&feedback.session_id, &feedback)
                    .await
                    .map_err(|err| ("api".to_string(), err.to_string()))?;
                Ok(Value::Null)
            }

            Request::DesktopSessionDisplay {
                session_id,
                scale_mode,
                w,
                h,
                fps,
                bitrate_kbps,
            } => {
                let value = meshlink_core::desktop::frame::SetDisplay {
                    scale_mode,
                    w,
                    h,
                    fps,
                    bitrate_kbps,
                };
                self.desktop_sessions
                    .set_display(&session_id, &value)
                    .await
                    .map_err(|err| ("api".to_string(), err.to_string()))?;
                Ok(Value::Null)
            }

            Request::DesktopSessionDisplayMode {
                session_id,
                w,
                h,
                fps,
                restore,
            } => {
                let value = meshlink_core::desktop::frame::SetDisplayMode { w, h, fps, restore };
                self.desktop_sessions
                    .set_display_mode(&session_id, &value)
                    .await
                    .map_err(|err| ("api".to_string(), err.to_string()))?;
                Ok(Value::Null)
            }

            Request::DesktopSessionClose { session_id } => {
                self.desktop_sessions.close(&session_id, "done");
                Ok(Value::Null)
            }

            Request::DesktopSessionPing { session_id } => {
                // **发起一次延迟探测**：对端回 Pong 后守护进程算 RTT 并推给界面。
                self.desktop_sessions
                    .send_ping(&session_id)
                    .await
                    .map_err(|err| ("api".to_string(), err.to_string()))?;
                Ok(Value::Null)
            }

            // 别的请求按**方法名**分派。
            //
            // **为什么不直接匹配变体**：core 的 `Request` 变体增删由 core 说了算
            // （房间模式那几个变体正在被删掉），按方法名分派就不用编译期依赖它们。
            other => {
                let value = serde_json::to_value(&other).unwrap_or(Value::Null);
                let method = value
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let params = value.get("params").cloned().unwrap_or(Value::Null);
                match method.as_str() {
                    // 改本机设备名：账号里改 + 本地跟着改。
                    "set_alias" => {
                        let alias = params
                            .get("alias")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        match self.rename_device(&alias).await {
                            Ok(()) => {
                                // 名字是报给会合服务器的 → 要重建链路层才对端生效。
                                self.restart_online();
                                Ok(json!({ "alias": self.status().alias }))
                            }
                            Err(err) => Err(business(err)),
                        }
                    }
                    // 改**某台设备**的名字（界面上的「重命名」）。
                    "rename_device" => {
                        let id = params
                            .get("id")
                            .or_else(|| params.get("device_id"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let name = params
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        match self.rename_account_device(&id, &name).await {
                            Ok(()) => Ok(json!({ "id": id, "name": name })),
                            Err(err) => Err(business(err)),
                        }
                    }
                    // 移除**某台设备**（界面上的「移除」）。
                    "remove_device" => {
                        let id = params
                            .get("id")
                            .or_else(|| params.get("device_id"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        match self.remove_account_device(&id).await {
                            Ok(()) => Ok(json!({ "id": id })),
                            Err(err) => Err(business(err)),
                        }
                    }
                    "join" => Err((
                        "api".to_string(),
                        "房间模式已经去掉了：用 login（登录）或 register（注册）".to_string(),
                    )),
                    other => Err(("api".to_string(), format!("不认识的请求：{other}"))),
                }
            }
        }
    }

    fn events(&self) -> watch::Receiver<Option<EventSnapshot>> {
        self.events.subscribe()
    }
}

impl App {
    /// 别名改了 → 重建链路层（后台做，别堵住这一条请求）。
    ///
    /// **现在能干净地做了**：core 的 [`Manager::shutdown()`] 能掐掉链路层的
    /// 全部后台任务、关掉所有 QUIC 连接，并向会合服务器发 `/U3` 注销。
    /// 所以旧链路层不会变成「还在注册的幽灵」，重建是安全的。
    fn restart_online(&self) {
        let Some(app) = self.arc() else { return };
        tokio::spawn(async move {
            // 先把旧会话彻底拆掉（这也会让在飞的上线作废）。
            app.teardown().await;
            if let Err(err) = app.ensure_online().await {
                if !matches!(err, Error::NotJoined) {
                    tracing::error!("重建链路层失败：{err}");
                }
            }
        });
    }
}

/// 配置变了要不要重建链路层（纯函数）。
///
/// * 房间 / 会合服务器变了 → **要**重建（链路层的配置是启动时定下的）。
/// * 只改了别名 → **也要**重建。
///
///   别名是 `/R3` 里报给会合服务器的，要链路层重建才对端生效。
///   以前做不到（core 的 [`Manager`] 在进程内停不下来，只能让用户重启守护进程），
///   现在 core 有了幂等的 [`Manager::shutdown()`]：掐掉全部后台任务、
///   关掉所有 QUIC 连接、向会合服务器发 `/U3` 注销 —— 重建不会留下幽灵成员。
pub fn needs_link_restart(old: Option<&Config>, new: &Config) -> bool {
    match old {
        Some(old) => old.server != new.server || old.room != new.room || old.alias != new.alias,
        None => true,
    }
}

/// 解析 NAT 行为（`--nat-behavior` / `MESHLINK_NAT_BEHAVIOR`）。
///
/// 取值与 core 的 [`meshlink_core::cli::CommonArgs::nat_behavior`] 一致，
/// 多一个 `auto`（= 不覆盖，按实测自动判断，这是默认）。
///
/// * `auto` → `None`（按实测）
/// * `stable` / `cone` → [`stun::MappingBehavior::Stable`]（锥形 NAT）
/// * `dependent` / `symmetric` → [`stun::MappingBehavior::Dependent`]（对称 NAT，走 128 通道池）
/// * `unknown` → [`stun::MappingBehavior::Unknown`]
pub fn parse_nat_behavior(raw: &str) -> Result<Option<stun::MappingBehavior>> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "auto" | "none" => Ok(None),
        "stable" | "cone" => Ok(Some(stun::MappingBehavior::Stable)),
        "dependent" | "symmetric" => Ok(Some(stun::MappingBehavior::Dependent)),
        "unknown" => Ok(Some(stun::MappingBehavior::Unknown)),
        other => Err(Error::Other(format!(
            "--nat-behavior 取值不对：{other}（可用 auto / stable / dependent / unknown）"
        ))),
    }
}

/// 业务错误 → `(错误码, 描述)`。
fn business(err: Error) -> (String, String) {
    (err.code().to_string(), err.to_string())
}

/// 请求参数里的一个布尔标志（按 JSON 的键名读）。
///
/// **为什么绕这一圈**：core 的 `Request::Login` 里「登录」与「注册」
/// 暂时是**同一个变体**（区分靠 `register` 标志），而 core 还没加这个字段。
/// 这里按序列化后的键名读：core 加上 `register: bool` 之后，这里不用改就能用上；
/// 读不到就当 `false`（= 按「登录」处理，**不会**误建账号）。
fn request_flag(req: &Request, key: &str) -> bool {
    serde_json::to_value(req)
        .ok()
        .and_then(|value| {
            value
                .pointer("/params")
                .and_then(|params| params.get(key))
                .cloned()
        })
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// 序列化成 JSON（失败也是业务错误，不是 panic）。
fn to_value<T: serde::Serialize>(value: T) -> api::Result<Value, (String, String)> {
    serde_json::to_value(value).map_err(|err| ("api".to_string(), format!("序列化失败：{err}")))
}
