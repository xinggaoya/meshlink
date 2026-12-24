//! 端口转发：把本机的一个 TCP 端口经 P2P 链路搬到对端。
//!
//! ## 形态
//!
//! ```text
//!   客户端 ──TCP──▶ 本机监听（listen）
//!                     │
//!                     │（QUIC 双向流，首部带目标地址）
//!                     ▼
//!                   对端（peer）
//!                     │
//!                     │（照首部里的目标连）
//!                     ▼
//!                   对端上的目标服务
//! ```
//!
//! `forward add <listen> <peer> <target>` 的语义是：
//!
//! * **`<listen>`**：本机监听的地址（`0.0.0.0:9000` 也行）。
//! * **`<peer>`**：对端节点 ID（房间里另一个节点）。
//! * **`<target>`**：**对端那台机器上**的目标地址。
//!
//! 也就是说：连本机的 `<listen>` → 流量经 P2P 隧道送到 `<peer>` →
//! 对端连 `<target>` 并把数据原样搬回来。
//!
//! ## 隧道本身在 core 里
//!
//! **搬运字节的事全在 [`meshlink_core::tunnel`]**（首部编解码在
//! [`meshlink_core::stream`]）—— core 里只有那一份实现。
//! 这个文件只负责三件事：
//!
//! * **转发表**：哪些监听地址 → 哪个对端 → 哪个目标；
//! * **监听**：每个规则一个 `TcpListener`；
//! * **调度**：按 peer 找链路、把本地连接交给 core 的隧道。
//!
//! 隧道流的首部（core 侧的定义）是：
//!
//! ```text
//!   [0x01][u16 host_len][host（UTF-8 字节）][u16 port]
//! ```
//!
//! | 字段 | 含义 |
//! |------|------|
//! | `0x01` | 流类型标记（[`meshlink_core::stream::TAG_TCP`]） |
//! | `host_len` | 主机文本的**字节数**（大端 u16） |
//! | `host` | 目标主机：域名或 IP 的文本形式（UTF-8） |
//! | `port` | 目标端口（大端 u16；**0 是非法的**） |
//!
//! 首部后面紧跟原始字节（TCP 载荷），双向原样搬运。
//!
//! **为什么首部要带目标地址**：两端都是守护进程，A 端只知道「我要去
//! B 端连 `target`」，B 端必须从流里读到它才知道该连谁 ——
//! 没有协商的余地，所以直接写进首部。
//!
//! ## 两半都要有
//!
//! * **发送半**（本机有转发规则）：`TcpListener` → 每个连接开一条 QUIC
//!   双向流 → 写首部 → 双向搬运（core 的
//!   [`meshlink_core::tunnel::forward_tunnel`]）。
//! * **接收半**（每条链路都要有）：对端开来的流 → 读首部 → 连目标 →
//!   双向搬运（core 的 [`meshlink_core::tunnel::accept_tunnel`]）。
//!   **这一半与「本机有没有转发规则」无关** —— 所以只要链路
//!   建立了就得起它，否则对端发来的隧道流没人接。

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use meshlink_core::link::manager::{Link, LinkInfo, LinkState, Manager};
use meshlink_core::stream::Preamble;
use meshlink_core::tunnel;
use serde::Serialize;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::error::{Error, Result};

/// 拿链路句柄的超时（免得竞态下永远挂着）。
const LINK_WAIT: Duration = Duration::from_secs(5);

// ------------------------------------------------------------------ //
// 转发规则
// ------------------------------------------------------------------ //

/// 一条转发规则（对外可见的那部分）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ForwardInfo {
    /// 本地监听地址。
    pub listen: SocketAddr,
    /// 对端节点 ID。
    pub peer: String,
    /// **对端那台机器上**的目标地址。
    pub target: SocketAddr,
    /// 建立时间（Unix 秒）。
    pub created: u64,
}

/// 转发表：转发规则的那张表（纯数据，好单测）。
#[derive(Debug, Default)]
pub struct ForwardTable {
    rules: Mutex<BTreeMap<SocketAddr, ForwardInfo>>,
}

impl ForwardTable {
    /// 加一条。同一个监听地址只能有一条。
    pub fn insert(&self, info: ForwardInfo) -> Result<()> {
        let mut rules = self.rules.lock().expect("转发表锁中毒了");
        if rules.contains_key(&info.listen) {
            return Err(Error::Other(format!("已经有转发在监听 {} 了", info.listen)));
        }
        rules.insert(info.listen, info);
        Ok(())
    }

    /// 删一条（按监听地址）。
    pub fn remove(&self, listen: &SocketAddr) -> Option<ForwardInfo> {
        let mut rules = self.rules.lock().expect("转发表锁中毒了");
        rules.remove(listen)
    }

    /// 查一条。
    pub fn get(&self, listen: &SocketAddr) -> Option<ForwardInfo> {
        let rules = self.rules.lock().expect("转发表锁中毒了");
        rules.get(listen).cloned()
    }

    /// 当前所有规则（按监听地址排序）。
    pub fn list(&self) -> Vec<ForwardInfo> {
        let rules = self.rules.lock().expect("转发表锁中毒了");
        rules.values().cloned().collect()
    }

    /// 清空（返回被清掉的规则）。
    pub fn clear(&self) -> Vec<ForwardInfo> {
        let mut rules = self.rules.lock().expect("转发表锁中毒了");
        std::mem::take(&mut *rules).into_values().collect()
    }

    /// 规则条数。
    pub fn len(&self) -> usize {
        let rules = self.rules.lock().expect("转发表锁中毒了");
        rules.len()
    }

    /// 一条规则都没有？
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

// ------------------------------------------------------------------ //
// 运行时
// ------------------------------------------------------------------ //

/// 监听任务（连同停机信号）。
struct Task {
    /// 停机信号（关掉监听）。
    stop: watch::Sender<bool>,
    /// 监听循环的任务。
    handle: JoinHandle<()>,
}

/// 端口转发的运行时：规则表 + 监听任务 + 「接隧道」的那一半。
pub struct Forwarder {
    /// 规则表。
    table: ForwardTable,
    /// 监听任务（按监听地址索引）。
    tasks: Mutex<HashMap<SocketAddr, Task>>,
    /// 链路层（没上线时是 `None`）。
    manager: RwLock<Option<Arc<Manager>>>,
    /// 监督任务：盯链路表，给新链路开「接隧道」的那一半。
    supervisor: Mutex<Option<JoinHandle<()>>>,
    /// 「接隧道」的任务（按对端节点 ID 索引：一个对端一个）。
    ///
    /// **按 peer 索引**：链路断了重连后会换一条新链路，旧的那个接收循环
    /// 必须作废（它盯着的是已经断掉的连接）。
    acceptors: Mutex<HashMap<String, JoinHandle<()>>>,
    /// 入站隧道允许连的目标（**本机**决定，默认只允许回环）。
    ///
    /// 见 [`meshlink_core::tunnel::TargetPolicy`]：对端能开隧道让本机去连
    /// 任意地址（路由器管理页、内网服务……），等于把本机变成进内网的跳板。
    policy: meshlink_core::tunnel::SharedPolicy,
    /// 允许把转发监听开在**非回环**地址上。
    ///
    /// **特权守护进程默认不允许**：监听在 `0.0.0.0` 上 = 局域网里任何人都能
    /// 用这台机器当跳板（把流量送进另一台设备）。要开得**显式**启动参数
    /// （`meshlinkd run --forward-lan-listen`）—— 那是**运维级别**的决定，
    /// 不在本地 API 里（否则拿到令牌的程序也能自己开）。
    allow_lan_listen: AtomicBool,
    /// 串流远程桌面的被控侧桥（没宿主时就是「没有串流能力」）。
    desktop: RwLock<Option<Arc<crate::desktop::HostBridge>>>,
}

impl Forwarder {
    /// 建一个转发器（默认只允许回环目标）。
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            table: ForwardTable::default(),
            tasks: Mutex::new(HashMap::new()),
            manager: RwLock::new(None),
            supervisor: Mutex::new(None),
            acceptors: Mutex::new(HashMap::new()),
            policy: meshlink_core::tunnel::shared_policy(
                meshlink_core::tunnel::TargetPolicy::default(),
            ),
            allow_lan_listen: AtomicBool::new(false),
            desktop: RwLock::new(None),
        })
    }

    /// 装上串流远程桌面的桥。
    ///
    /// **装了才有串流能力**：没装的话，对端发来的 `0x04` 流会被丢掉
    /// （旧版本守护进程就是这个行为）。
    pub fn set_desktop_bridge(&self, bridge: Option<Arc<crate::desktop::HostBridge>>) {
        *self.desktop.write().expect("串流桥锁中毒了") = bridge;
    }

    /// 当前的串流桥。
    fn desktop_bridge(&self) -> Option<Arc<crate::desktop::HostBridge>> {
        self.desktop.read().expect("串流桥锁中毒了").clone()
    }

    /// 允许把转发监听开在非回环地址上（特权守护进程默认不允许）。
    pub fn set_allow_lan_listen(&self, allow: bool) {
        self.allow_lan_listen.store(allow, Ordering::Relaxed);
    }

    /// 现在允许对外（LAN）监听吗。
    pub fn allow_lan_listen(&self) -> bool {
        self.allow_lan_listen.load(Ordering::Relaxed)
    }

    /// 入站隧道的目标许可策略（当前值）。
    pub fn policy(&self) -> meshlink_core::tunnel::TargetPolicy {
        self.policy
            .read()
            .map(|policy| policy.clone())
            .unwrap_or_else(|_| meshlink_core::tunnel::TargetPolicy::default())
    }

    /// 改入站隧道的目标许可策略。
    ///
    /// **立刻生效**：正在跑的接收循环每次开流都会读它。
    pub fn set_policy(&self, policy: meshlink_core::tunnel::TargetPolicy) {
        match self.policy.write() {
            Ok(mut current) => {
                *current = policy;
            }
            Err(_) => {
                tracing::warn!("改入站隧道策略失败（锁中毒了）");
            }
        }
    }

    /// 共享策略的句柄（接收循环拿着它，改策略时能立刻看到）。
    pub fn policy_handle(&self) -> meshlink_core::tunnel::SharedPolicy {
        self.policy.clone()
    }

    /// 读本机的入站隧道策略（读不出来就用默认的「只允许回环」）。
    ///
    /// **读不出来时用最严的那个**（只允许回环），不是最松的那个 ——
    /// 策略文件坏了不等于「允许全部」。
    pub fn load_policy(dir: &std::path::Path) -> meshlink_core::tunnel::TargetPolicy {
        let path = meshlink_core::api::paths::forward_policy_path(dir);
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let text = text.trim();
                match meshlink_core::tunnel::TargetPolicy::parse(text) {
                    Some(policy) => policy,
                    None => {
                        tracing::warn!(
                            "入站隧道策略文件看不懂（{}：{text}），按最严的「只允许回环」走",
                            path.display()
                        );
                        meshlink_core::tunnel::TargetPolicy::default()
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                meshlink_core::tunnel::TargetPolicy::default()
            }
            Err(err) => {
                tracing::warn!(
                    "读入站隧道策略失败（{}：{err}），按最严的来",
                    path.display()
                );
                meshlink_core::tunnel::TargetPolicy::default()
            }
        }
    }

    /// 把入站隧道策略写到磁盘（下次启动继续用）。
    pub fn save_policy(
        dir: &std::path::Path,
        policy: &meshlink_core::tunnel::TargetPolicy,
    ) -> Result<()> {
        let path = meshlink_core::api::paths::forward_policy_path(dir);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, policy.as_string())?;
        Ok(())
    }

    /// 换链路层（上线 / 离开网络时调）。
    ///
    /// 给了 `Some` 就起监督任务（每条新链路都开一个「接隧道」的循环）；
    /// 给了 `None` 就把监督任务停掉。
    pub fn set_manager(self: &Arc<Self>, manager: Option<Arc<Manager>>) {
        self.stop_supervisor();
        *self.manager.write().expect("链路层锁中毒了") = manager.clone();
        let Some(manager) = manager else {
            return;
        };
        let me = self.clone();
        let handle = tokio::spawn(async move { supervise(me, manager).await });
        *self.supervisor.lock().expect("监督任务锁中毒了") = Some(handle);
    }

    /// 当前的链路层。
    fn manager(&self) -> Option<Arc<Manager>> {
        self.manager.read().expect("链路层锁中毒了").clone()
    }

    /// 加一条转发。
    ///
    /// * 还没上线 → [`Error::NotJoined`]；
    /// * 对端不在房间里 → 「对端不在线」；
    /// * 监听地址已经有规则 → 报错；
    /// * 端口被占用 → 明确报错。
    pub async fn add(
        self: &Arc<Self>,
        listen: SocketAddr,
        peer: String,
        target: SocketAddr,
    ) -> Result<ForwardInfo> {
        // 对端得在房间里（否则这条转发永远通不了）。
        let manager = self.manager().ok_or(Error::NotJoined)?;
        if !manager.members().iter().any(|member| member.id == peer) {
            return Err(Error::Other(format!("对端不在线：房间里没有 {peer}")));
        }
        if !manager
            .links()
            .iter()
            .any(|info| info.peer_id == peer && info.state == LinkState::Connected)
        {
            // 不拦着：等对端连上来照样能用。
            tracing::warn!("对端 {peer} 还没有链路，转发 {listen} 先挂着，等它连上来");
        }

        // **对外监听**（非回环）要显式允许：监听在 `0.0.0.0` 上，
        // 局域网里任何人都能用这台机器当跳板（把流量送进组网里的另一台设备）。
        // 特权守护进程默认不许 —— 要开得用 `--forward-lan-listen` 启动
        // （**运维级别的决定**，不在本地 API 里）。
        if !listen.ip().is_loopback() {
            if !self.allow_lan_listen() {
                return Err(Error::Other(format!(
                    "不许把转发监听开在 {listen}（非回环）：局域网里任何人都能用这台机器当跳板。\
                     要开的话，用 `meshlinkd run --forward-lan-listen` 启动守护进程（需要管理员）。"
                )));
            }
            tracing::warn!("转发监听开在 {listen}（对外）：局域网里的人可以用这台机器当跳板");
        }

        // 监听：端口被占用 → 明确报错。
        let listener = TcpListener::bind(listen)
            .await
            .map_err(|err| Error::Other(format!("监听 {listen} 失败：{err}（端口被占用？）")))?;

        let info = ForwardInfo {
            listen,
            peer: peer.clone(),
            target,
            created: now_secs(),
        };
        // 表里已经有同一个监听地址 → 报错（刚绑的监听随 listener 一起丢掉）。
        self.table.insert(info.clone())?;

        // 监听循环。
        let (stop, stop_rx) = watch::channel(false);
        let me = self.clone();
        let task_info = info.clone();
        let handle = tokio::spawn(async move {
            if let Err(err) = accept_loop(me, task_info.clone(), listener, stop_rx).await {
                tracing::error!("转发 {} 结束：{err}", task_info.listen);
            }
        });
        self.tasks
            .lock()
            .expect("任务锁中毒了")
            .insert(listen, Task { stop, handle });
        tracing::info!(
            "转发已建立：监听 {} → 对端 {} 的 {}",
            info.listen,
            info.peer,
            info.target
        );
        Ok(info)
    }

    /// 当前所有转发。
    pub fn list(&self) -> Vec<ForwardInfo> {
        self.table.list()
    }

    /// 删一条转发（按监听地址）。没有就报错。
    pub fn remove(&self, listen: &SocketAddr) -> Result<ForwardInfo> {
        let info = self
            .table
            .remove(listen)
            .ok_or_else(|| Error::Other(format!("没有找到要删除的转发：{listen}")))?;
        self.stop_task(listen);
        tracing::info!(
            "转发已删除：监听 {}（对端 {}，目标 {}）",
            info.listen,
            info.peer,
            info.target
        );
        Ok(info)
    }

    /// 停掉所有转发（离开网络 / 守护进程退出时调）。
    pub fn stop_all(&self) {
        let rules = self.table.clear();
        let tasks: Vec<(SocketAddr, Task)> = {
            let mut tasks = self.tasks.lock().expect("任务锁中毒了");
            tasks.drain().collect()
        };
        for (listen, task) in tasks {
            let _ = task.stop.send(true);
            task.handle.abort();
            tracing::info!("转发已停止：监听 {listen}");
        }
        if !rules.is_empty() {
            tracing::info!("已停掉 {} 条端口转发", rules.len());
        }
        self.stop_supervisor();
        let acceptors: Vec<JoinHandle<()>> = {
            let mut list = self.acceptors.lock().expect("接隧道任务锁中毒了");
            list.drain().map(|(_, handle)| handle).collect()
        };
        for handle in acceptors {
            handle.abort();
        }
        *self.manager.write().expect("链路层锁中毒了") = None;
    }

    /// 记下某个对端的「接隧道」循环（**换掉旧的**）。
    ///
    /// 旧的先作废：它盯着的是已经断掉的那条链路。
    fn set_acceptor(&self, peer: &str, handle: JoinHandle<()>) {
        let mut acceptors = self.acceptors.lock().expect("接隧道任务锁中毒了");
        if let Some(old) = acceptors.insert(peer.to_string(), handle) {
            old.abort();
        }
    }

    /// 干掉某个对端的「接隧道」循环（链路断了 / 对端走了）。
    fn drop_acceptor(&self, peer: &str) {
        let handle = self
            .acceptors
            .lock()
            .expect("接隧道任务锁中毒了")
            .remove(peer);
        if let Some(handle) = handle {
            handle.abort();
        }
    }

    /// 现在有几个「接隧道」循环（测试与日志用）。
    #[cfg(test)]
    fn acceptor_count(&self) -> usize {
        self.acceptors.lock().expect("接隧道任务锁中毒了").len()
    }

    /// 停掉一条转发对应的监听任务。
    fn stop_task(&self, listen: &SocketAddr) {
        let task = self.tasks.lock().expect("任务锁中毒了").remove(listen);
        if let Some(task) = task {
            let _ = task.stop.send(true);
            task.handle.abort();
        }
    }

    /// 停掉监督任务。
    fn stop_supervisor(&self) {
        let handle = self.supervisor.lock().expect("监督任务锁中毒了").take();
        if let Some(handle) = handle {
            handle.abort();
        }
    }
}

// ------------------------------------------------------------------ //
// 监听循环（发送半）
// ------------------------------------------------------------------ //

/// 监听循环：每进来一个连接就开一条隧道流送过去。
async fn accept_loop(
    forwarder: Arc<Forwarder>,
    info: ForwardInfo,
    listener: TcpListener,
    mut stop_rx: watch::Receiver<bool>,
) -> Result<()> {
    loop {
        let (tcp, from) = tokio::select! {
            accepted = listener.accept() => accepted?,
            _ = stop_rx.changed() => break,
        };
        let forwarder = forwarder.clone();
        let info = info.clone();
        tokio::spawn(async move {
            if let Err(err) = tunnel_one(forwarder, info.clone(), tcp, from).await {
                tracing::error!("转发 {}：{} 的隧道失败：{err}", info.listen, from);
            }
        });
    }
    tracing::info!("转发已停止：监听 {}（对端 {}）", info.listen, info.peer);
    Ok(())
}

/// 一个进来的 TCP 连接：开一条隧道流送过去。
///
/// 搬运字节的部分交给 core（[`meshlink_core::tunnel::forward_tunnel`]）：
/// 开流 → 写首部（目标地址）→ 双向搬运。
async fn tunnel_one(
    forwarder: Arc<Forwarder>,
    info: ForwardInfo,
    tcp: TcpStream,
    from: SocketAddr,
) -> Result<()> {
    let manager = forwarder
        .manager()
        .ok_or_else(|| Error::Other("链路层不在了（已经离开网络？）".to_string()))?;
    let link = link_for(&manager, &info.peer).await?;

    // 首部里的目标地址：**在对端那台机器上解析**。
    let preamble = preamble_for(info.target)?;
    tracing::info!(
        "转发 {}：{} 已接入隧道（对端 {} → {}）",
        info.listen,
        from,
        info.peer,
        info.target
    );
    tunnel::forward_tunnel(&link.conn, tcp, &preamble)
        .await
        .map_err(|err| Error::Other(err.to_string()))?;
    tracing::info!(
        "转发 {}：{} 的隧道已结束（对端 {}）",
        info.listen,
        from,
        info.peer
    );
    Ok(())
}

/// 首部里写的目标地址（IP 文本；域名由对端解析）。
fn preamble_for(target: SocketAddr) -> Result<Preamble> {
    Preamble::from_addr(target).map_err(|err| Error::Other(err.to_string()))
}

/// 找对端的链路。没有就是「对端不在线」。
async fn link_for(manager: &Manager, peer: &str) -> Result<Arc<Link>> {
    let connected = manager
        .links()
        .iter()
        .any(|info| info.peer_id == peer && info.state == LinkState::Connected);
    if !connected {
        return Err(Error::Other(format!("对端不在线：{peer}")));
    }
    match tokio::time::timeout(LINK_WAIT, manager.wait_link(peer)).await {
        Ok(Ok(link)) => Ok(link),
        Ok(Err(err)) => Err(Error::Other(format!("拿不到对端 {peer} 的链路：{err}"))),
        Err(_) => Err(Error::Other(format!("对端不在线：{peer}"))),
    }
}

// ------------------------------------------------------------------ //
// 接收半（每条链路都要有）
// ------------------------------------------------------------------ //

/// 监督任务：盯链路表，每条新链路都开一个「接隧道」的循环。
///
/// **为什么不能跟链路层的控制流抢**：升级控制流也是一条双向流，
/// 而且是**拨号端先开**的。QUIC 按创建顺序交付，所以链路层在
/// `install_link` 里先接住控制流，之后才把链路放进表里 ——
/// 我们是看见链路之后才起这个循环的，碰不到它。
///
/// **怎么知道链路是不是换过了**：记住**链路本身**（`Arc<Link>`），
/// 不只记 peer_id。链路断了重连后会建一条**新的**链路（`Arc` 都不一样），
/// 只记 peer_id 的话重连后就不会再开接收循环 —— 对端发来的隧道流没人接，
/// 端口转发就**永久失效**了。
async fn supervise(forwarder: Arc<Forwarder>, manager: Arc<Manager>) {
    let mut rx = manager.subscribe();
    // peer → 我们给它开过接收循环的那条链路。
    let mut seen: HashMap<String, Arc<Link>> = HashMap::new();
    loop {
        let infos: Vec<LinkInfo> = rx.borrow_and_update().to_vec();
        for info in infos {
            if info.state != LinkState::Connected {
                // 链路断了（或对端走了）：从表里去掉，重连后会重新开一个。
                if seen.remove(&info.peer_id).is_some() {
                    tracing::info!(
                        "对端 {} 的链路断了，暂停接收隧道流（等它重连）",
                        info.peer_id
                    );
                    forwarder.drop_acceptor(&info.peer_id);
                }
                continue;
            }
            // 拿这条链路的句柄。
            let link = match tokio::time::timeout(LINK_WAIT, manager.wait_link(&info.peer_id)).await
            {
                Ok(Ok(link)) => link,
                _ => {
                    // 没拿到：下轮再来。
                    continue;
                }
            };
            // 还是**同一条**链路吗？（重连会换一条新的）
            if let Some(old) = seen.get(&info.peer_id) {
                if Arc::ptr_eq(old, &link) {
                    continue;
                }
                tracing::info!("对端 {} 的链路换过了，重新开接收隧道流", info.peer_id);
            }
            let peer_id = link.peer_id.clone();
            seen.insert(peer_id.clone(), link.clone());
            tracing::info!("对端 {peer_id} 的链路就绪，开始接收隧道流");
            let policy = forwarder.policy_handle();
            let desktop = forwarder.desktop_bridge();
            let handle =
                tokio::spawn(async move { accept_peer_streams(link, policy, desktop).await });
            // 换掉旧的那半（它盯着的是已经断掉的链路）。
            forwarder.set_acceptor(&peer_id, handle);
        }
        if rx.changed().await.is_err() {
            break;
        }
    }
    tracing::debug!("链路监督任务收摊");
}

/// 「接隧道」的那一半：对端开来的流 → 读首部 → 连目标 → 双向搬。
///
/// 隧道本身在 core 里（[`meshlink_core::tunnel::accept_tunnel`]），
/// 这里只负责把链路的 QUIC 连接交给它。
///
/// `policy` 是**本机**的目标许可策略：默认只允许回环，
/// 对端不能借隧道把本机变成进内网的跳板。
///
/// `desktop` 是串流远程桌面的桥（`None` = 这台机器没有串流能力）。
async fn accept_peer_streams(
    link: Arc<Link>,
    policy: meshlink_core::tunnel::SharedPolicy,
    desktop: Option<Arc<crate::desktop::HostBridge>>,
) {
    let peer_id = link.peer_id.clone();
    // 串流流的处理器：**每条链路一个**（要带上对端是谁）。
    let handler = desktop.map(|bridge| bridge.stream_handler(peer_id.clone()));
    if let Err(err) = tunnel::accept_tunnel(link.conn.clone(), policy, handler).await {
        tracing::debug!("对端 {peer_id} 的隧道流接收结束：{err}");
    }
}

/// 现在是几点（Unix 秒）。
fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── 转发表 ────────────────────────────────────────────────────────────

    /// 转发表：增 / 查 / 删。
    #[test]
    fn table_add_get_remove() {
        let table = ForwardTable::default();
        assert!(table.is_empty());

        let info = ForwardInfo {
            listen: "127.0.0.1:13389".parse().unwrap(),
            peer: "node.bbbb".to_string(),
            target: "127.0.0.1:19999".parse().unwrap(),
            created: 42,
        };
        table.insert(info.clone()).unwrap();
        assert_eq!(table.len(), 1);
        assert_eq!(table.get(&info.listen), Some(info.clone()));
        assert_eq!(table.list(), vec![info.clone()]);

        // 同一个监听地址不能加两次。
        let err = table.insert(info.clone()).unwrap_err();
        assert!(err.to_string().contains("已经有转发"), "unexpected: {err}");

        assert_eq!(table.remove(&info.listen), Some(info.clone()));
        assert!(table.is_empty());
        assert!(table.remove(&info.listen).is_none(), "删不存在的要返回空");
    }

    /// 转发表：多条按监听地址排序。
    #[test]
    fn table_lists_in_order() {
        let table = ForwardTable::default();
        for port in [13390u16, 13389, 13391] {
            table
                .insert(ForwardInfo {
                    listen: format!("127.0.0.1:{port}").parse().unwrap(),
                    peer: "node.bbbb".to_string(),
                    target: "127.0.0.1:19999".parse().unwrap(),
                    created: 1,
                })
                .unwrap();
        }
        let ports: Vec<u16> = table.list().iter().map(|info| info.listen.port()).collect();
        assert_eq!(ports, vec![13389, 13390, 13391]);
    }

    // ── 首部 ────────────────────────────────────────────────────────────

    /// 首部里写的目标是**对端那台机器上**的地址（IP 文本）。
    #[test]
    fn preamble_carries_the_peer_side_target() {
        let target: SocketAddr = "127.0.0.1:19999".parse().unwrap();
        let preamble = preamble_for(target).unwrap();
        assert_eq!(preamble.host, "127.0.0.1");
        assert_eq!(preamble.port, 19999);
    }

    /// 目标端口是 0 → 明确报错（core 的首部格式不许端口为 0）。
    #[test]
    fn preamble_rejects_a_zero_port() {
        let target: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let err = preamble_for(target).unwrap_err();
        assert!(err.to_string().contains("端口"), "unexpected: {err}");
    }

    // ── 「接隧道」那一半的任务簿记 ──────────────────────────────────────

    /// 一个「任务被作废」的标记：任务被 abort 时，它持有的东西会被 drop。
    struct DropFlag(Arc<std::sync::atomic::AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// 「接隧道」的任务：同一个对端只留最新的那个（旧的当场作废）。
    #[tokio::test]
    async fn acceptors_are_replaced_per_peer() {
        let forwarder = Forwarder::new();
        assert_eq!(forwarder.acceptor_count(), 0);

        // 第一个对端：开一个接收循环。
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = dropped.clone();
        let first = tokio::spawn(async move {
            let _guard = DropFlag(flag);
            std::future::pending::<()>().await;
        });
        // 让它真的跑起来（guard 得先建好）。
        tokio::task::yield_now().await;
        forwarder.set_acceptor("node.a", first);
        assert_eq!(forwarder.acceptor_count(), 1);

        // 同一个对端又来一条（新链路）：旧的当场作废，计数不变。
        let second = tokio::spawn(async { std::future::pending::<()>().await });
        forwarder.set_acceptor("node.a", second);
        assert_eq!(forwarder.acceptor_count(), 1, "同一个对端只留一个");
        // 作废是异步的：给它一点时间。
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            dropped.load(std::sync::atomic::Ordering::SeqCst),
            "旧的接收循环应该被作废（它盯着的是已经断掉的链路）"
        );

        // 另一个对端：各占一个。
        let third = tokio::spawn(async { std::future::pending::<()>().await });
        forwarder.set_acceptor("node.b", third);
        assert_eq!(forwarder.acceptor_count(), 2);

        // 链路断了 → 那个对端的作废。
        forwarder.drop_acceptor("node.a");
        assert_eq!(forwarder.acceptor_count(), 1);

        // 全停 → 一个不留（不然一直攒着会漏）。
        forwarder.stop_all();
        assert_eq!(forwarder.acceptor_count(), 0);
    }
}
