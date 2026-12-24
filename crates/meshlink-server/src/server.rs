//! 把各个部件装配成一个能跑的服务器。
//!
//! `main.rs`（命令行）和 [`crate::test_support`]（进程内测试服务端）走的是**同一份**代码，
//! 所以测试里跑的就是生产路径。

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tokio::net::UdpSocket;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::account::AccountStore;
use crate::api;
use crate::proto::{self, Incoming};
use crate::relay;
use crate::rendezvous::{BoxFuture, Directory, Outgoing};
use crate::tls;
use crate::vip::{self, Cidr, VipTable};

/// 服务器的启动参数。
pub struct Config {
    /// 会合监听地址（多个端口共用一个房间：某个端口被运营商拦了就换一个）。
    pub listen: Vec<SocketAddr>,
    /// 中继监听地址（逗号分隔的那一组 = 中继端口组）。
    pub relay: Vec<SocketAddr>,
    /// 中继的对外地址（可以只给一个 IP，端口按 `--relay` 的顺序补齐）。
    pub public: Vec<SocketAddr>,
    /// 本机的公网 IP（会合端口监听在 `0.0.0.0` 上，客户端要用公网 IP 连）。
    pub public_ip: Option<IpAddr>,
    /// 虚拟 IP 的网段。
    pub cidr: Cidr,
    /// 虚拟 IP 表的数据目录（`None` = 不持久化）。
    pub data_dir: Option<PathBuf>,
    /// 会合侧用的账号来源（**校验设备凭据**用）。
    ///
    /// 生产环境传 [`SharedAccounts`]（包着 `Arc<Mutex<AccountStore>>`）；
    /// 测试可以传一个假的（不用真的造账号）。
    ///
    /// `None` = **全拒**：没有账号来源时任何注册都进不了房间（失败要向安全的一边倒）。
    pub account_source: Option<Arc<dyn crate::rendezvous::AccountSource>>,
    /// 账号 API 用的账号存储（`--data-dir/account.json`）。
    ///
    /// **必须和会合侧是同一个实例** —— 注册时要查账号、能更新 `last_seen`。
    pub account_store: Option<Arc<Mutex<AccountStore>>>,
    /// 账号 API 的监听地址（`None` = 不起账号 API）。
    pub api_listen: Option<SocketAddr>,
}

/// 账号存储的共享句柄：会合侧与账号 API 用**同一个实例**。
///
/// 转调 `account.rs` 里的三个方法（**签名照抄那边的**，不另写一套）：
///
/// * `AccountStore::account_of_room` —— 房间号 → 账号；
/// * `AccountStore::device_credential_ok` —— 设备凭据对不对；
/// * `AccountStore::mark_seen` —— 更新 `last_seen`（在线状态用它）。
#[derive(Clone)]
pub struct SharedAccounts {
    store: Arc<Mutex<AccountStore>>,
}

impl SharedAccounts {
    /// 包一个账号存储。
    pub fn new(store: Arc<Mutex<AccountStore>>) -> Self {
        SharedAccounts { store }
    }

    /// 底下的存储（账号 API 用的是**同一个实例**）。
    pub fn store(&self) -> &Arc<Mutex<AccountStore>> {
        &self.store
    }
}

impl crate::rendezvous::AccountSource for SharedAccounts {
    fn room_exists(&self, room_id: &str) -> BoxFuture<'_, bool> {
        // 借用转成拥有：异步块里要跨 `.await` 持锁，不能借着入参的引用。
        let room_id = room_id.to_string();
        Box::pin(async move {
            let guard = self.store.lock().await;
            // **共享网络的房间也算存在**（成员有好几个）。
            guard.room_exists(&room_id)
        })
    }

    fn device_credential(&self, room_id: &str, device_id: &str) -> BoxFuture<'_, Option<Vec<u8>>> {
        let room_id = room_id.to_string();
        let device_id = device_id.to_string();
        Box::pin(async move {
            let guard = self.store.lock().await;
            // **共享网络里一个房间有多个账号** → 设备凭据要在所有成员里找
            // （设备 id 是全局唯一的，最多命中一个）。
            let account = guard.account_of_device_in_room(&room_id, &device_id)?;
            guard.device_credential_of(account, &device_id)
        })
    }

    fn touch_device(&self, room_id: &str, device_id: &str) -> BoxFuture<'_, ()> {
        let room_id = room_id.to_string();
        let device_id = device_id.to_string();
        Box::pin(async move {
            let mut guard = self.store.lock().await;
            // 更新 `last_seen`：在线状态靠它（`mark_seen` 内部按 5 秒节流落盘）。
            if let Err(e) = guard.mark_seen(&room_id, &device_id) {
                tracing::warn!("更新设备 {device_id} 的 last_seen 失败：{e:?}");
            }
        })
    }
}

/// 什么账号都没有的来源：**全拒**。
///
/// 没有账号存储时用它（而不是放行）—— 失败要向安全的一边倒。
struct NoAccounts;

impl crate::rendezvous::AccountSource for NoAccounts {
    fn room_exists(&self, _room_id: &str) -> BoxFuture<'_, bool> {
        Box::pin(async { false })
    }

    fn device_credential(
        &self,
        _room_id: &str,
        _device_id: &str,
    ) -> BoxFuture<'_, Option<Vec<u8>>> {
        Box::pin(async { None })
    }

    fn touch_device(&self, _room_id: &str, _device_id: &str) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// 一个已经跑起来的服务器。
pub struct Server {
    /// 节点目录（外部也能拿来看设备列表）。
    pub directory: Arc<Mutex<Directory>>,
    /// 实际绑定的会合地址。
    pub rendezvous: Vec<SocketAddr>,
    /// 中继的对外地址（= 客户端要连的地址）。
    pub relay: Vec<SocketAddr>,
    /// 中继端口组（对外端口）。
    pub relay_ports: Vec<u16>,
    /// 账号 API 的地址（`None` = 没起账号 API）。
    pub api_addr: Option<SocketAddr>,
    /// 账号存储（会合侧与账号 API 共用同一个实例）。
    pub accounts: Option<Arc<Mutex<AccountStore>>>,
    /// 后台任务（会合端口、中继端口、每秒推送）。
    pub handles: Vec<JoinHandle<()>>,
    /// 中继的转发计数（端口组共用一份）。
    pub relay_stats: Arc<relay::RelayStats>,
}

impl Server {
    /// 绑端口、拉起任务。
    pub async fn start(cfg: Config) -> anyhow::Result<Self> {
        // 1) 会合 socket
        let mut rendezvous_sockets = Vec::new();
        let mut rendezvous_addrs = Vec::new();
        for addr in &cfg.listen {
            let socket = UdpSocket::bind(addr)
                .await
                .with_context(|| format!("会合端口 {addr} 绑定失败"))?;
            rendezvous_addrs.push(socket.local_addr()?);
            rendezvous_sockets.push(Arc::new(socket));
        }
        for addr in &rendezvous_addrs {
            tracing::info!("会合监听 {addr}");
        }

        // 2) 本服务器的其它端口：客户端分别向它们注册，从回来的映射地址里
        //    就能看出本机 NAT 是稳定映射（锥形）还是依赖映射（对称）。
        let extra = extra_ports(
            &rendezvous_addrs
                .iter()
                .map(|a| a.port())
                .collect::<Vec<_>>(),
            cfg.public_ip,
        );

        // 3) 中继 socket
        let plan = resolve_relay(&cfg.relay, &cfg.public)?;
        let mut relay_sockets = Vec::new();
        let mut relay_addrs = Vec::new();
        for (advertise, fallback) in plan {
            let socket = match UdpSocket::bind(advertise).await {
                Ok(s) => s,
                Err(e) => {
                    // 对外地址不在本机（比如服务器在 NAT 后面）：退而求其次绑 `--relay` 的地址。
                    tracing::warn!("中继绑定 {advertise} 失败（{e}），改绑 {fallback}");
                    UdpSocket::bind(fallback)
                        .await
                        .with_context(|| format!("中继端口 {fallback} 绑定失败"))?
                }
            };
            let bound = socket.local_addr()?;
            // 对外地址的端口用**实际绑定的**端口：绑 0 端口时（测试用）两者不一样。
            let adv = SocketAddr::new(advertise.ip(), bound.port());
            tracing::info!("中继监听 {bound}（对外 {adv}）");
            relay_addrs.push(adv);
            relay_sockets.push(Arc::new(socket));
        }

        // 4) 节点目录
        let relay_ports = dedup_ports(relay_addrs.iter().map(|a| a.port()));
        if let Some(dir) = &cfg.data_dir {
            // 数据目录自己建：docker 里 `./data` 这种 bind mount，
            // 目录不存在时服务端自己建出来（不用手动 mkdir）。
            prepare_data_dir(dir);
        }
        let vip_path = cfg.data_dir.as_ref().map(|d| d.join(vip::VIP_FILE));
        let vips = VipTable::load(vip_path.as_deref(), cfg.cidr)?;
        let directory = Arc::new(Mutex::new(Directory::new(
            cfg.cidr,
            relay_ports.clone(),
            vips,
        )?));

        // 5) 账号来源：没有就全拒（不能因为没配账号就把房间敞开）。
        let account_source: Arc<dyn crate::rendezvous::AccountSource> = match &cfg.account_source {
            Some(src) => src.clone(),
            None => {
                tracing::warn!("没有账号来源：所有注册都会被拒（房间是关着的）");
                Arc::new(NoAccounts)
            }
        };

        // 6) 账号 API（TLS，独立的 TCP 端口）
        let api_addr = start_account_api(&cfg).await?;

        // 7) 后台任务
        let mut handles = Vec::new();
        // **挑战表**（协议 v5 的挑战应答）：`(房间, 设备)` → 当前随机数。
        // 所有会合端口共用一份（同一台设备可能从另一个端口注册回来）。
        let challenges = Arc::new(Mutex::new(crate::rendezvous::Challenges::default()));
        for socket in rendezvous_sockets {
            let directory = directory.clone();
            let account_source = account_source.clone();
            let extra = extra.clone();
            let challenges = challenges.clone();
            handles.push(tokio::spawn(async move {
                serve_rendezvous(socket, directory, account_source, extra, challenges).await;
            }));
        }
        {
            let directory = directory.clone();
            let extra = extra.clone();
            handles.push(tokio::spawn(async move {
                push_loop(directory, extra).await;
            }));
        }
        let relay_stats = Arc::new(relay::RelayStats::default());
        for socket in relay_sockets {
            let stats = relay_stats.clone();
            // **边校验器**：问节点目录「这条边是不是真的分到了本端口」。
            // 中继与会合服务器在同一个进程里，查的是同一份端口分配表。
            let checker = Arc::new(AssignedEdges {
                directory: directory.clone(),
            });
            handles.push(tokio::spawn(async move {
                relay::serve_checked(socket, stats, checker).await;
            }));
        }

        Ok(Server {
            directory,
            rendezvous: rendezvous_addrs,
            relay: relay_addrs,
            relay_ports,
            api_addr,
            accounts: cfg.account_store.clone(),
            handles,
            relay_stats,
        })
    }

    /// 中继一共转发了多少个数据报（`/L` 报到不算）。
    pub fn relay_forwarded(&self) -> u64 {
        self.relay_stats.forwarded()
    }
}

/// 中继端口的边校验器：问节点目录「这条边是不是分到了本端口」。
///
/// 中继端口是会合服务器**按边**分配的（同一节点的不同链路必须用不同端口），
/// 所以中继可以自己验一把：报到的键不归本端口管，就不认 ——
/// 免得「知道中继键的人」把别人的流量引走。
struct AssignedEdges {
    /// 节点目录（与会合用的是同一个实例）。
    directory: Arc<Mutex<Directory>>,
}

impl relay::EdgeCheck for AssignedEdges {
    fn check<'a>(
        &'a self,
        key: &'a str,
        port: u16,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
        let directory = self.directory.clone();
        Box::pin(async move {
            let Some((room, x, y)) = split_relay_key(key) else {
                return false;
            };
            let guard = directory.lock().await;
            guard.relay_port_for_edge(&room, &x, &y) == Some(port)
        })
    }
}

/// 拆中继键：`房间|小 id|大 id`。
///
/// 格式与 core 的 `auth::relay_key` **逐字节一致**（两端必须算出同一个键）。
fn split_relay_key(key: &str) -> Option<(String, String, String)> {
    let mut parts = key.split('|');
    let room = parts.next()?.to_string();
    let x = parts.next()?.to_string();
    let y = parts.next()?.to_string();
    if parts.next().is_some() || room.is_empty() || x.is_empty() || y.is_empty() {
        return None;
    }
    Some((room, x, y))
}

/// 起账号 API（实现见 `api.rs`，TLS 见 `tls.rs`）。
///
/// * 监听器**我们自己绑**：这样才知道**实际**的地址（测试用端口 0 时端口是系统分配的）。
/// * TLS 证书在 `--data-dir/tls/{cert.pem,key.pem}`（首次启动生成，之后复用）。
/// * `api::serve_listener(listener, store, tls)` 在后台任务里跑（它不返回）。
async fn start_account_api(cfg: &Config) -> anyhow::Result<Option<SocketAddr>> {
    let (Some(addr), Some(store)) = (&cfg.api_listen, &cfg.account_store) else {
        if cfg.api_listen.is_some() {
            tracing::warn!("没有账号存储，账号 API 不启动");
        }
        return Ok(None);
    };
    // TLS 证书：--data-dir/tls/（没给 --data-dir 就落在当前目录的 tls/ 下）。
    let tls_dir = cfg
        .data_dir
        .as_ref()
        .map(|d| d.join("tls"))
        .unwrap_or_else(|| PathBuf::from("tls"));
    let (cert, key) = tls::ensure_cert(&tls_dir)?;
    let tls_config = tls::server_config(&cert, &key)?;
    let listener = tokio::net::TcpListener::bind(*addr)
        .await
        .with_context(|| format!("账号 API 端口 {addr} 绑定失败"))?;
    let bound = listener.local_addr()?;
    let store = store.clone();
    tokio::spawn(async move {
        if let Err(e) = api::serve_listener(listener, store, tls_config).await {
            tracing::error!("账号 API 退出：{e}");
        }
    });
    tracing::info!("账号 API 监听 {bound}（TLS）");
    Ok(Some(bound))
}

/// 把 `--relay` 与 `--public` 合成「对外地址 + 绑定退路」的列表。
///
/// * `--public` 没给：对外地址就是 `--relay` 里的地址。
/// * `--public` 和 `--relay` 一样多：一一对应（对外地址同时也是绑定地址）。
/// * `--public` 只给了一个 IP（老用法 `--public 1.2.3.4:7001`）：端口按 `--relay` 的顺序补齐。
pub fn resolve_relay(
    relay: &[SocketAddr],
    public: &[SocketAddr],
) -> anyhow::Result<Vec<(SocketAddr, SocketAddr)>> {
    if relay.is_empty() {
        return Ok(Vec::new());
    }
    match public.len() {
        0 => Ok(relay.iter().map(|a| (*a, *a)).collect()),
        1 if relay.len() == 1 => Ok(vec![(public[0], relay[0])]),
        1 => {
            let ip = public[0].ip();
            Ok(relay
                .iter()
                .map(|a| {
                    let addr = SocketAddr::new(ip, a.port());
                    (addr, *a)
                })
                .collect())
        }
        n if n == relay.len() => Ok(relay
            .iter()
            .zip(public.iter())
            .map(|(fallback, advertise)| (*advertise, *fallback))
            .collect()),
        n => anyhow::bail!(
            "--public 有 {n} 个地址，--relay 有 {} 个，对不上",
            relay.len()
        ),
    }
}

/// 准备好数据目录：不存在就自己建（`create_dir_all`），再确认能不能写。
///
/// * 目录不存在 → **自己建出来**。docker 里 `./data:/var/lib/meshlink` 这种 bind mount，
///   宿主机上没建目录时，容器里的服务端会自己 `create_dir_all`，
///   不用手动 `mkdir`（属主不对的情况会在下面单独报出来）。
/// * 建不出来 / 写不进去 → 把错误说清楚（**路径 + 原因 + errno**），
///   别等到排查「IP 变了」才发现表根本没落盘。
///
/// 注意：这里**不**因此停服 —— 虚拟 IP 表落不了盘只会让节点重启后 IP 变，
/// 服务端本身还能正常跑（在线服务不受影响）。
fn prepare_data_dir(dir: &Path) {
    if let Err(e) = std::fs::create_dir_all(dir) {
        tracing::error!(
            "{}：虚拟 IP 表不会持久化（节点重启后虚拟 IP 会变）",
            vip::io_error_message(dir, "创建数据目录失败", &e)
        );
        return;
    }
    // 目录在但写不进去（比如属主不对）：写个探针文件试一下。
    let probe = dir.join(".meshlink-write-probe");
    if let Err(e) = std::fs::write(&probe, b"") {
        tracing::error!(
            "{}：虚拟 IP 表不会持久化（节点重启后虚拟 IP 会变）",
            vip::io_error_message(dir, "数据目录不可写", &e)
        );
        return;
    }
    let _ = std::fs::remove_file(&probe);
}

/// 端口去重并排序。
fn dedup_ports(ports: impl Iterator<Item = u16>) -> Vec<u16> {
    let mut v: Vec<u16> = ports.collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// 算出本服务器对外的会合端口列表。
fn extra_ports(listen_ports: &[u16], public_ip: Option<IpAddr>) -> Vec<SocketAddr> {
    let Some(ip) = public_ip else {
        return Vec::new();
    };
    listen_ports
        .iter()
        .map(|port| SocketAddr::new(ip, *port))
        .collect()
}

/// 处理一个会合端口上的报文。
async fn serve_rendezvous(
    socket: Arc<UdpSocket>,
    directory: Arc<Mutex<Directory>>,
    accounts: Arc<dyn crate::rendezvous::AccountSource>,
    extra: Vec<SocketAddr>,
    challenges: Arc<Mutex<crate::rendezvous::Challenges>>,
) {
    let mut buf = vec![0u8; 2048];
    loop {
        let (n, from) = match socket.recv_from(&mut buf).await {
            Ok(v) => v,
            // 之前的客户端进程退出后，内核会回一个 ICMP「端口不可达」，
            // 在 Windows 上表现为下一次收包报 10054。这是正常现象，忽略即可。
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
            Err(e) => {
                tracing::warn!("会合端口读取失败：{e}");
                continue;
            }
        };
        match proto::parse_incoming(&buf[..n]) {
            Incoming::Register {
                room,
                id,
                alias,
                candidates,
                flags,
                proof,
            } => {
                // **挑战应答**（协议 v5）：证明为空 → 服务端发挑战；证明对不上 → 换新挑战。
                // 凭据本身不上网（见 `rendezvous::register` 的说明）。
                let out = crate::rendezvous::register(
                    &directory,
                    accounts.as_ref(),
                    &challenges,
                    &room,
                    &id,
                    &alias,
                    &candidates,
                    flags,
                    &proof,
                    from,
                    socket.clone(),
                    &extra,
                )
                .await;
                match out {
                    Ok(outs) => send_all(outs).await,
                    Err(e) => tracing::error!("注册 {room}/{id} 失败：{e}"),
                }
            }
            Incoming::Unregister { room, id, proof } => {
                // 注销也要挑战应答：只有设备自己能把自己摘掉。
                // 带上来源地址：节点 ID 是自声明的，别人可以拿受害者的 ID
                // 发 `/U5` 把受害者踢出房间（详见 `Directory::unregister`）。
                crate::rendezvous::unregister(
                    &directory,
                    accounts.as_ref(),
                    &challenges,
                    &room,
                    &id,
                    &proof,
                    from,
                )
                .await;
            }
            Incoming::Unknown(text) => {
                if proto::is_legacy_reg(&text) {
                    // 旧客户端发来的注册：一律丢弃（协议已升到 v5）。
                    tracing::warn!(
                        "收到旧版注册报文（/R3 或 /R4），已丢弃：会合协议已升到 v5，客户端要升级"
                    );
                } else if !text.is_empty() {
                    tracing::debug!("收到不认识的报文：{text}");
                }
            }
        }
    }
}

/// 每秒把房间里的成员推一遍。
async fn push_loop(directory: Arc<Mutex<Directory>>, extra: Vec<SocketAddr>) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let outs = {
            let mut guard = directory.lock().await;
            guard.tick(&extra)
        };
        send_all(outs).await;
    }
}

/// 把要发出去的报文发掉。
async fn send_all(outs: Vec<Outgoing>) {
    for out in outs {
        if let Err(e) = out.socket.send_to(&out.data, out.to).await {
            tracing::warn!("发给 {} 失败：{e}", out.to);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 假的账号源：全都放行（这里只关心会合/虚拟 IP 的行为）。
    struct AllowAll;

    /// `AllowAll` 给的「凭据」—— 测试算证明时要用同一个。
    const ALLOW_ALL_CRED: &[u8] = b"allow-all-credential";

    impl crate::rendezvous::AccountSource for AllowAll {
        fn room_exists(&self, _room_id: &str) -> BoxFuture<'_, bool> {
            Box::pin(async { true })
        }

        fn device_credential(
            &self,
            _room_id: &str,
            _device_id: &str,
        ) -> BoxFuture<'_, Option<Vec<u8>>> {
            // 给一份固定的「凭据」：这里只关心会合 / 虚拟 IP 的行为，
            // 挑战应答这一步要有个非空的凭据才能算出证明。
            Box::pin(async { Some(ALLOW_ALL_CRED.to_vec()) })
        }

        fn touch_device(&self, _room_id: &str, _device_id: &str) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    /// 一份最小可用的配置（测试里只改自己关心的字段）。
    fn base_config(data_dir: Option<PathBuf>) -> Config {
        Config {
            listen: vec!["127.0.0.1:0".parse::<SocketAddr>().unwrap()],
            relay: Vec::new(),
            public: Vec::new(),
            public_ip: None,
            cidr: ("100.66.0.0".parse().unwrap(), 16),
            data_dir,
            account_source: Some(Arc::new(AllowAll)),
            account_store: None,
            api_listen: None,
        }
    }

    #[test]
    fn 没有公网地址时就用监听地址() {
        let relay = vec![
            "0.0.0.0:7001".parse::<SocketAddr>().unwrap(),
            "0.0.0.0:7011".parse::<SocketAddr>().unwrap(),
        ];
        let plan = resolve_relay(&relay, &[]).unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].0, "0.0.0.0:7001".parse::<SocketAddr>().unwrap());
    }

    #[test]
    fn 老用法_一个公网地址配一个中继端口() {
        let relay = vec!["0.0.0.0:7001".parse::<SocketAddr>().unwrap()];
        let public = vec!["1.2.3.4:7001".parse::<SocketAddr>().unwrap()];
        let plan = resolve_relay(&relay, &public).unwrap();
        // 对外地址就是公网地址，绑定失败时退回监听地址
        assert_eq!(plan[0].0, "1.2.3.4:7001".parse::<SocketAddr>().unwrap());
        assert_eq!(plan[0].1, "0.0.0.0:7001".parse::<SocketAddr>().unwrap());
    }

    #[test]
    fn 一个公网地址配一组中继端口时端口依次补齐() {
        let relay: Vec<SocketAddr> = ["0.0.0.0:7001", "0.0.0.0:7011", "0.0.0.0:7012"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        let public = vec!["1.2.3.4:7001".parse::<SocketAddr>().unwrap()];
        let plan = resolve_relay(&relay, &public).unwrap();
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].0, "1.2.3.4:7001".parse::<SocketAddr>().unwrap());
        assert_eq!(plan[1].0, "1.2.3.4:7011".parse::<SocketAddr>().unwrap());
        assert_eq!(plan[2].0, "1.2.3.4:7012".parse::<SocketAddr>().unwrap());
    }

    #[test]
    fn 公网地址数量对不上时报错() {
        let relay: Vec<SocketAddr> = ["0.0.0.0:7001", "0.0.0.0:7011"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        let public: Vec<SocketAddr> = ["1.2.3.4:7001", "1.2.3.4:7011", "1.2.3.4:7012"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        assert!(resolve_relay(&relay, &public).is_err());
    }

    #[tokio::test]
    async fn 数据目录不存在时服务端自己建出来() {
        let tmp = tempfile::tempdir().unwrap();
        // 故意用两层不存在的路径：create_dir_all 要把中间的目录也建上
        let dir = tmp.path().join("var").join("lib").join("meshlink");
        assert!(!dir.exists(), "前置：数据目录还不存在");

        let cfg = base_config(Some(dir.clone()));
        let server = Server::start(cfg).await.unwrap();
        assert!(dir.exists(), "服务端要自己把数据目录建出来");
        for handle in server.handles {
            handle.abort();
        }
    }

    #[tokio::test]
    async fn 虚拟ip表落在自建的数据目录里() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("data");
        let cfg = base_config(Some(dir.clone()));
        let server = Server::start(cfg).await.unwrap();

        // 注册一个节点 → 虚拟 IP 表要落在刚建出来的目录里
        //
        // **走一遍挑战应答**（协议 v5）：先发一条没有证明的注册 → 服务端回挑战 →
        // 拿挑战算证明 → 再注册一次。
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let credential = ALLOW_ALL_CRED;
        let reg = proto::fmt_reg(
            "room",
            "node.a",
            "甲",
            &[],
            &proto::PeerFlags::default(),
            &[],
        );
        sock.send_to(&reg, server.rendezvous[0]).await.unwrap();

        // 收挑战。
        let mut buf = [0u8; 256];
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), sock.recv_from(&mut buf))
            .await
            .expect("服务端应该发挑战")
            .expect("收挑战失败");
        let text = String::from_utf8_lossy(&buf[..n]).to_string();
        assert!(text.starts_with("/C "), "挑战报文：{text}");
        let nonce = proto::decode_nonce(text.trim_start_matches("/C ").trim())
            .expect("挑战里的随机数要能解开");
        let proof = proto::reg_proof(credential, &nonce, "room", "node.a");
        let reg = proto::fmt_reg(
            "room",
            "node.a",
            "甲",
            &[],
            &proto::PeerFlags::default(),
            &proof,
        );
        sock.send_to(&reg, server.rendezvous[0]).await.unwrap();

        let path = dir.join(vip::VIP_FILE);
        for _ in 0..50 {
            if path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(path.exists(), "虚拟 IP 表要落在 {}", path.display());
        for handle in server.handles {
            handle.abort();
        }
    }

    #[tokio::test]
    async fn 没有账号来源时注册一律被拒() {
        // 失败要向安全的一边倒：没有账号来源 = 房间是关着的。
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = base_config(Some(tmp.path().to_path_buf()));
        cfg.account_source = None;
        let server = Server::start(cfg).await.unwrap();

        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let reg = proto::fmt_reg(
            "room",
            "node.a",
            "甲",
            &[],
            &proto::PeerFlags::default(),
            b"0123456789abcdef0123456789abcdef",
        );
        sock.send_to(&reg, server.rendezvous[0]).await.unwrap();

        // 等一会儿，看目录里有没有人被登记进来
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            server.directory.lock().await.member_count("room"),
            0,
            "没有账号来源时不能注册"
        );
        assert_eq!(
            server.directory.lock().await.rejected().no_account,
            1,
            "被拒的注册要计数"
        );
        for handle in server.handles {
            handle.abort();
        }
    }
}
