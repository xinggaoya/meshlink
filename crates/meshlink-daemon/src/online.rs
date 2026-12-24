//! 「上线」：把守护进程接到**真实的链路层、虚拟网卡与 IP 隧道**上。
//!
//! ## 时序
//!
//! ```text
//!   1. 起 Manager（会合服务器注册、成员表、后台打洞换直连）
//!   2. 等第一条链路（没有链路就没有可用的路径，也就算不出 MTU）
//!      └─ 同时等虚拟 IP（会合服务器 `/Y` 下发；超时还没下来就明确报错）
//!   3. 建虚拟网卡（--no-tun 时跳过这一段）
//!      ├─ MTU：与泵同一套算法；没有链路时用保底值 1141
//!      ├─ 网段路由 100.66.0.0/16 → 本网卡（只加这一条，不碰默认路由）
//!      └─ 防火墙：放行来自 100.66.0.0/16 的 ICMP 回显
//!   4. 起 IP 泵（虚拟网卡 ⇄ QUIC 数据报）
//!   5. 主机路由循环（每 10 秒重算；网关变了就全部重来）
//! ```
//!
//! ## 主机路由是干什么的
//!
//! 代理型 TUN（Clash / sing-box 之类）会抢默认路由，
//! 我们的打洞探测包全从它出去，对端一个都收不到 —— 打洞永远不成功。
//! 所以要把「会合服务器 / 中继 / 对端的公网地址」用 `/32` 主机路由
//! 钉在**物理网关**上（[`meshlink_core::router`]）。
//!
//! 这一层**不碰默认路由**：改默认路由等于接管用户整机的出口，那是事故。

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use meshlink_core::api::config::Config;
use meshlink_core::api::TunStatus;
use meshlink_core::link::manager::{LinkState, Manager};
use meshlink_core::mesh::Mesh;
use meshlink_core::tun::tun_io::TunIo;
use meshlink_core::{firewall, router};
use tokio::sync::watch;

use crate::error::{Error, Result};
use crate::routing::{self, LinkRoute, MemberRoute, RouteInputs};

/// 虚拟网卡的名字（Windows 上就是网卡别名）。
pub const TUN_NAME: &str = "meshlink";

/// 主机路由的重算间隔。
pub const ROUTE_INTERVAL: Duration = Duration::from_secs(10);

/// 等虚拟 IP 的超时。
///
/// 虚拟 IP 是会合服务器 `/Y` 下发的：正常情况下几百毫秒就到。
/// 一直不到说明会合服务器没给（或者地址写错了），再等下去也没意义。
pub const VIP_TIMEOUT: Duration = Duration::from_secs(30);

/// 主机路由的记录文件名（上次加过哪些）。
///
/// 进程被强杀（`kill -9`、Windows 服务被停掉）时来不及删路由，
/// 残留的 `/32` 会把流量钉死在物理网关上。
/// 所以每次改动都把这个文件写一下，下次启动时按它回收。
pub const ROUTES_FILE: &str = "host-routes.json";

/// 记录文件的路径。
pub fn routes_file(dir: &Path) -> PathBuf {
    dir.join(ROUTES_FILE)
}

/// 回收上次残留的主机路由。
///
/// 尽力而为：删不掉的只记日志（那条路由可能已经不在了）。
pub fn cleanup_stale_routes(dir: &Path) {
    let path = routes_file(dir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Some(record) = parse_routes_text(&text) else {
        let _ = std::fs::remove_file(&path);
        return;
    };
    for ip in record.v4 {
        match router::remove_host_route(IpAddr::V4(ip)) {
            Ok(()) => tracing::info!("回收上次残留的主机路由 {ip}"),
            Err(err) => tracing::debug!("回收主机路由 {ip} 失败（可能已经不在了）：{err}"),
        }
    }
    // IPv6 的残留也要回收：网关还在的话按它删。
    if let Ok(Some(gw)) = router::physical_gateway_v6() {
        for ip in record.v6 {
            match router::remove_host_route_v6(ip, &gw) {
                Ok(()) => tracing::info!("回收上次残留的 IPv6 主机路由 {ip}"),
                Err(err) => {
                    tracing::debug!("回收 IPv6 主机路由 {ip} 失败（可能已经不在了）：{err}")
                }
            }
        }
    }
    let _ = std::fs::remove_file(&path);
}

/// 主机路由记录文件的内容（两族都记）。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RouteRecord {
    /// IPv4 的 `/32` 主机路由。
    #[serde(default)]
    v4: Vec<Ipv4Addr>,
    /// IPv6 的 `/128` 主机路由。
    #[serde(default)]
    v6: Vec<Ipv6Addr>,
}

/// 读主机路由记录文件：**新旧两种格式都认**。
///
/// 旧格式是一个 IPv4 地址的数组（升级前写的）；新格式是 `{ "v4": [...], "v6": [...] }`。
pub fn parse_routes_text(text: &str) -> Option<RouteRecord> {
    if let Ok(record) = serde_json::from_str::<RouteRecord>(text) {
        return Some(record);
    }
    // 旧格式：IPv4 地址数组。
    serde_json::from_str::<Vec<Ipv4Addr>>(text)
        .ok()
        .map(|v4| RouteRecord { v4, v6: Vec::new() })
}

/// 把「当前加着的路由」写进记录文件。
fn write_routes_file(dir: &Path, added: &BTreeSet<Ipv4Addr>, added_v6: &BTreeSet<Ipv6Addr>) {
    let record = RouteRecord {
        v4: added.iter().copied().collect(),
        v6: added_v6.iter().copied().collect(),
    };
    let Ok(text) = serde_json::to_string(&record) else {
        return;
    };
    if let Err(err) = std::fs::write(routes_file(dir), text) {
        tracing::debug!("写主机路由记录失败：{err}");
    }
}

/// 上线会话：链路层 + （可选）虚拟网卡 + IP 泵 + 后台任务。
///
/// ## 「链路层」与「IP 层」是两层
///
/// * **链路层**（[`Manager`]）：会合、建连、打洞换直连、成员表。
///   **它现在能干净地停掉**：core 的 [`Manager::shutdown()`] 会掐掉这一层
///   派出去的**全部**后台任务、关掉所有 QUIC 连接，并**向会合服务器发 `/U3` 注销**
///   （别在房间里留幽灵成员）。它是幂等的，调两次没坏处。
/// * **IP 层**（虚拟网卡 + [`Mesh`] 泵 + 主机路由）：这一层是说停就停的。
///
/// 所以「离开网络」两层**都**要停：只停 IP 层的话，链路层的会合任务还在
/// 每 500 ms 发 `/R3`，会合服务器还把本机算「活跃」，30 秒内一直推给
/// 房间里所有人 —— 离开的节点变成房间里的**幽灵成员**。
pub struct Session {
    /// 链路层（会合、建连、打洞换直连、成员表）。
    pub manager: Arc<Manager>,
    /// 起会话时用的组网参数。
    config: Config,
    /// 我们要打出去的地址（会合服务器 + 中继 IP）。
    ///
    /// 主机路由要用它们把流量钉在物理网关上。
    endpoints: Vec<SocketAddr>,
    /// 数据目录（主机路由的记录文件写在这儿）。
    dir: PathBuf,
    /// IP 泵（`--no-tun` 时没有）。
    mesh: RwLock<Option<Arc<Mesh>>>,
    /// 虚拟网卡（`--no-tun` 时没有）。
    tun: RwLock<Option<Arc<TunIo>>>,
    /// 网卡状态（给 `Status.tun` 用）。
    tun_status: RwLock<Option<TunStatus>>,
    /// 本机 DNS 应答器监听在哪儿（`None` = 没起）。
    dns_addr: RwLock<Option<SocketAddr>>,
    /// IP 层这一轮的停机信号（每次起 IP 层换一个新的）。
    stop: RwLock<Option<watch::Sender<bool>>>,
    /// 主机路由的状态。
    routes: Mutex<RouteState>,
}

/// 主机路由的状态：加过的地址 + 用的网关。
#[derive(Debug, Default)]
struct RouteState {
    /// 已经加上去的 `/32` 主机路由。
    added: BTreeSet<Ipv4Addr>,
    /// 这些路由用的网关（网关变了要全部重来）。
    gateway: Option<Ipv4Addr>,
    /// 已经加上去的 `/128` IPv6 主机路由。
    added_v6: BTreeSet<Ipv6Addr>,
    /// IPv6 路由用的网关（网关变了要全部重来）。
    gateway_v6: Option<meshlink_core::router::V6Gateway>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("room", &self.config.room)
            .field("endpoints", &self.endpoints)
            .field("tun", &self.tun_status())
            .field("mesh", &self.mesh().is_some())
            .finish()
    }
}

impl Session {
    /// 新建一个会话（链路层已经起来了）。
    pub fn new(
        manager: Arc<Manager>,
        config: Config,
        endpoints: Vec<SocketAddr>,
        dir: PathBuf,
    ) -> Arc<Self> {
        Arc::new(Self {
            manager,
            config,
            endpoints,
            dir,
            mesh: RwLock::new(None),
            tun: RwLock::new(None),
            tun_status: RwLock::new(None),
            dns_addr: RwLock::new(None),
            stop: RwLock::new(None),
            routes: Mutex::new(RouteState::default()),
        })
    }

    /// IP 泵（`--no-tun` 时是 `None`）。
    pub fn mesh(&self) -> Option<Arc<Mesh>> {
        self.mesh.read().expect("泵锁中毒了").clone()
    }

    /// 本机 DNS 应答器监听在哪儿（`None` = 没起）。
    pub fn dns_addr(&self) -> Option<SocketAddr> {
        *self.dns_addr.read().expect("DNS 锁中毒了")
    }

    /// 网卡状态（`--no-tun` 时是 `None`）。
    pub fn tun_status(&self) -> Option<TunStatus> {
        self.tun_status.read().expect("网卡锁中毒了").clone()
    }

    /// 起 IP 层：等第一条链路 → 建网卡 → 起泵 → 防火墙 → 主机路由循环。
    ///
    /// 链路层是现成的（[`Session::manager`]）：本函数只管 IP 层，
    /// 链路层什么时候停由 [`Session::shutdown`] 说。
    pub async fn start_ip_layer(self: &Arc<Self>, no_tun: bool) -> Result<()> {
        let manager = self.manager.clone();

        // 这一轮的停机信号（IP 层停了就用它打断等待）。
        let (stop_tx, mut stop_rx) = watch::channel(false);
        *self.stop.write().expect("停机锁中毒了") = Some(stop_tx);

        // 等虚拟 IP（会合服务器 `/Y` 下发）。
        //
        // **不依赖链路**：虚拟网卡只要有虚拟 IP 就能建；
        // 早期版本等的是「第一条链路 + 虚拟 IP」，结果房间里只有自己一台设备时
        // 链路永远不会来 → 网卡永远建不出来 → 用户看着就是「加入成功但什么也没有」。
        //
        // 期间要能被打断（离开网络 / 改房间会把 IP 层停掉）。
        let vip = tokio::select! {
            result = wait_vip(&manager, VIP_TIMEOUT) => result,
            _ = stop_rx.changed() => return Err(Error::Other("上线被取消".to_string())),
        };

        if no_tun {
            // 不建网卡，也就没有 IP 包可泵；链路层照常工作（设备列表、打洞换直连）。
            tracing::info!("--no-tun：不建虚拟网卡，不起 IP 泵");
            if vip.is_none() {
                tracing::warn!("会合服务器还没下发虚拟 IP（--no-tun 模式下不影响组网）");
            }
        } else {
            let vip = vip.ok_or_else(|| {
                Error::Other(
                    "会合服务器没有下发虚拟 IP：没法给虚拟网卡配地址。\
                     （检查 --server / --room 对不对，以及会合服务器是不是开着虚拟 IP 分配）"
                        .to_string(),
                )
            })?;

            // 网卡 MTU：与泵内部同一套算法（各链路数据报上限的最小值 − 标记 − 余量）。
            // 已经有链路就用它的数据报上限；还没有就用保底值 1141（1162 − 1 − 20）。
            let mtu = match tokio::time::timeout(Duration::ZERO, manager.wait_any_link()).await {
                Ok(Ok(link)) => {
                    tracing::info!("第一条链路已建立：对端 {}", link.peer_id);
                    // `max_datagram_size` 是 Option（还没拿到就是 None），
                    // None 时按「没有链路」算 → 用保底 MTU。
                    let sizes: Vec<usize> = link.conn.max_datagram_size().into_iter().collect();
                    routing::mtu_for_links(sizes)
                }
                _ => routing::resolve_mtu(0),
            };
            tracing::info!("虚拟网卡 MTU {mtu}（虚拟 IP {vip}）");

            let tun = open_tun(TUN_NAME, vip, routing::VIRTUAL_CIDR.1, mtu).await?;

            // 网段路由：只加这一条，**不碰默认路由**。
            let target = tun.route_target();
            if let Err(err) = router::add_cidr_route(routing::VIRTUAL_CIDR, &target) {
                tracing::warn!(
                    "加虚拟网段路由 {} → {} 失败：{err}（虚拟 IP 之间可能不通）",
                    routing::VIRTUAL_CIDR_TEXT,
                    target
                );
            } else {
                tracing::info!(
                    "已加虚拟网段路由 {} → {}",
                    routing::VIRTUAL_CIDR_TEXT,
                    target
                );
            }

            // 防火墙：新网卡常被归到「公用网络」，入站流量会被拦掉。
            // * ICMP：ping 不到对方虚拟 IP；
            // * 全部入站：远程桌面（3389）、文件共享……连不上（能 ping 通但服务连不上）。
            if let Err(err) = firewall::allow_icmp_from(routing::VIRTUAL_CIDR_TEXT) {
                tracing::warn!(
                    "放行来自 {} 的 ICMP 失败（ping 不到对方虚拟 IP）：{err}",
                    routing::VIRTUAL_CIDR_TEXT
                );
            }
            if let Err(err) = firewall::allow_subnet_from(routing::VIRTUAL_CIDR_TEXT) {
                tracing::warn!(
                    "放行来自 {} 的入站流量失败（远程桌面等连不上）：{err}",
                    routing::VIRTUAL_CIDR_TEXT
                );
            }

            // IP 泵：虚拟网卡 ⇄ QUIC 数据报。
            let io: Arc<dyn meshlink_core::tun::PacketIo> = tun.clone();
            let mesh = Mesh::start(manager.clone(), io);
            *self.mesh.write().expect("泵锁中毒了") = Some(mesh);
            *self.tun.write().expect("网卡锁中毒了") = Some(tun.clone());
            *self.tun_status.write().expect("网卡锁中毒了") = Some(TunStatus {
                iface: tun.iface().to_string(),
                addr: vip,
                mtu,
            });

            // 本机 DNS 应答器：把 mesh 里的名字解析成虚拟 IP
            // （`书房机.meshlink` → 100.66.0.7）。
            self.start_dns(manager.clone(), tun.iface().to_string(), vip);
        }

        // 主机路由循环：让我们的 QUIC 不被代理 TUN 截走。
        spawn_route_loop(self.clone(), stop_rx);
        Ok(())
    }

    /// 起本机 DNS 应答器，并把虚拟网卡的 DNS 指过去。
    ///
    /// * 应答器只监听 **127.0.0.1**（不对外）；
    /// * 名字表来自**成员表**（别名 + 节点 ID → 虚拟 IP），成员变了立刻生效；
    /// * 把网卡的 DNS 指到它之后，用户就能直接用**名字**访问对端。
    ///
    /// **失败不致命**：没有名字解析一样能用 IP 访问。
    fn start_dns(self: &Arc<Self>, manager: Arc<Manager>, iface: String, vip: Ipv4Addr) {
        let source: crate::dns::NameSource = {
            let manager = manager.clone();
            let alias = self.config.alias.clone();
            Arc::new(move || {
                let peers: Vec<(String, String, Option<Ipv4Addr>)> = manager
                    .members()
                    .into_iter()
                    .map(|member| (member.id, member.alias, member.vip))
                    .collect();
                crate::dns::name_table(&peers, Some((alias.clone(), Some(vip))))
            })
        };
        let session = self.clone();
        tokio::spawn(async move {
            match crate::dns::serve(source).await {
                Ok(addr) => {
                    tracing::info!("本机 DNS 应答器已启动：{addr}");
                    *session.dns_addr.write().expect("DNS 锁中毒了") = Some(addr);
                    // **只有应答器真的在 53 端口上才把系统的 DNS 指过去**。
                    //
                    // 系统解析器没法指定端口（Windows 尤其如此）：把 DNS 指到
                    // 一个**不在 53 上**的应答器 = 那个适配器的 DNS 全都超时
                    // （连正常的上网域名都解析不了）—— 那比没有名字解析糟得多。
                    if addr.port() != meshlink_core::dnsconf::DNS_PORT {
                        tracing::warn!(
                            "本机 DNS 应答器在 {addr}（不是 53 端口），不把系统的 DNS 指过去——                             指过去会让这个适配器的 DNS 全超时。名字仍可以用 `meshlink resolve <名字>` 查"
                        );
                        return;
                    }
                    // 把虚拟网卡的 DNS 指过去 + 加搜索后缀。
                    if let Err(err) =
                        meshlink_core::dnsconf::set_dns(&iface, meshlink_core::dnsconf::LOCAL_DNS)
                    {
                        tracing::warn!("把 {} 的 DNS 指到本机应答器失败：{err}", iface);
                    }
                    if let Err(err) = meshlink_core::dnsconf::set_search_domain(
                        &iface,
                        meshlink_core::dnsconf::MESH_DOMAIN,
                    ) {
                        tracing::warn!("给 {} 加搜索后缀失败：{err}", iface);
                    }
                }
                Err(err) => {
                    tracing::warn!("起本机 DNS 应答器失败：{err}（用 IP 访问不受影响）");
                }
            }
        });
    }

    /// 停 IP 层：停泵 → 删主机路由 → 删网段路由 → 关网卡。
    ///
    /// **只停 IP 层**：链路层照旧跑着（会合、注册、报到都还在）。
    ///
    /// 「离开网络」不要用这个 —— 必须用 [`Session::shutdown`]，
    /// 否则链路层还在向会合服务器报到，房间里会多出一个幽灵成员。
    pub fn stop_ip_layer(&self) {
        // 停这一轮的后台任务（主机路由循环、等待链路）。
        let stop = self.stop.write().expect("停机锁中毒了").take();
        if let Some(stop) = stop {
            let _ = stop.send_replace(true);
        }

        // 停泵。
        if let Some(mesh) = self.mesh.read().expect("泵锁中毒了").clone() {
            mesh.stop();
        }

        // 删主机路由（一条一条删，别留下指向物理网关的僵尸路由）。
        {
            let mut state = self.routes.lock().expect("路由锁中毒了");
            for ip in std::mem::take(&mut state.added) {
                if let Err(err) = router::remove_host_route(IpAddr::V4(ip)) {
                    tracing::warn!("停 IP 层时删主机路由 {ip} 失败：{err}");
                }
            }
            state.gateway = None;
        }
        // 路由都删干净了，记录文件就没用了。
        let _ = std::fs::remove_file(routes_file(&self.dir));

        // 删虚拟网段路由 + 关网卡。
        let tun = self.tun.read().expect("网卡锁中毒了").clone();
        if let Some(tun) = tun {
            if let Err(err) =
                crate::route_cmd::remove_cidr_route(routing::VIRTUAL_CIDR, &tun.route_target())
            {
                tracing::warn!("停 IP 层时删虚拟网段路由失败：{err}");
            }
        }
        // 网卡句柄一放就关（Windows 上网卡别名会留下，但不再收发包）。
        *self.mesh.write().expect("泵锁中毒了") = None;
        *self.tun.write().expect("网卡锁中毒了") = None;
        *self.tun_status.write().expect("网卡锁中毒了") = None;
    }

    /// 完全收摊：停链路层 + 停 IP 层。
    ///
    /// **先停链路层**（[`Manager::shutdown`]：掐掉全部后台任务、关掉所有
    /// QUIC 连接、向会合服务器发 `/U3` 注销），**再停 IP 层**。
    ///
    /// 顺序有讲究：注销报文先发出去，本机紧接着重新加入同一个房间时，
    /// 新登记才不会被那条迟到的注销抵掉。
    ///
    /// 幂等：core 的 [`Manager::shutdown`] 自己就是幂等的，
    /// 这里调第二次也没坏处（只是 IP 层已经停了，什么都不做）。
    pub async fn shutdown(&self) {
        self.manager.shutdown().await;
        self.stop_ip_layer();
    }
}

/// 等虚拟 IP（会合服务器 `/Y` 下发）。
async fn wait_vip(manager: &Manager, timeout: Duration) -> Option<Ipv4Addr> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(vip) = manager.vip() {
            return Some(vip);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// 建虚拟网卡。
///
/// 失败时把底层错误原文带出来（Windows 上最常见的两条原因：
/// 没有管理员权限、机器上缺 `wintun.dll`）。
/// 核对（必要时修）虚拟网卡上的 IPv4 地址。
///
/// 对不上就**重设**（`netsh interface ip set address` 是「设置」，会把旧地址顶掉 ✓）。
fn verify_adapter_address(
    name: &str,
    addr: Ipv4Addr,
    prefix: u8,
) -> std::result::Result<(), String> {
    let addrs = meshlink_core::tun::tun_io::interface_ipv4(name);
    if addrs.contains(&addr) {
        return Ok(());
    }
    tracing::warn!("虚拟网卡 {name} 上的地址是 {addrs:?}，不是本机的 {addr} —— 重新设置");
    #[cfg(target_os = "windows")]
    {
        let mask = format!(
            "255.255.255.{}",
            if prefix == 0 {
                0
            } else {
                256u32.saturating_sub(1u32 << (32 - prefix as u32))
            }
        );
        let output = std::process::Command::new("netsh")
            .args([
                "interface",
                "ip",
                "set",
                "address",
                &format!("name={name}"),
                "source=static",
                &format!("addr={addr}"),
                &format!("mask={mask}"),
            ])
            .output()
            .map_err(|err| format!("跑 netsh 失败：{err}"))?;
        if !output.status.success() {
            return Err(format!(
                "netsh 设置地址失败：{}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let after = meshlink_core::tun::tun_io::interface_ipv4(name);
        if !after.contains(&addr) {
            return Err(format!("设完还是不对（现在是 {after:?}）"));
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = prefix;
        Err(format!("网卡上只有 {addrs:?}，没有 {addr}"))
    }
}

async fn open_tun(name: &str, addr: Ipv4Addr, prefix: u8, mtu: usize) -> Result<Arc<TunIo>> {
    #[cfg(any(
        target_os = "windows",
        all(target_os = "linux", not(target_env = "ohos")),
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "illumos",
    ))]
    {
        let io = TunIo::open(name, addr, prefix, mtu).await.map_err(|err| {
            Error::Other(format!(
                "建虚拟网卡失败（{name}，{addr}/{prefix}，MTU {mtu}）：{err}
                 （Windows 上要管理员权限，机器上还要有 wintun.dll）"
            ))
        })?;
        // **核对网卡上的地址**：网卡是按名字复用的，上一轮残留的地址可能还在，
        // 而 `tun` 库配地址是「加」不是「换」—— 没配上也不报错。
        // 结果就是「网卡地址 ≠ 本机虚拟 IP」，发出去的包源地址是错的，
        // 对端按防欺骗规则全丢掉（症状：链路能建起来，但 ping 不通）。
        // 修不好也**不要把守护进程打死**：服务挂着界面还能用、还能提示用户；
        // 打死的话服务会反复重启（而且升级时文件被占着，装不进新版本）。
        if let Err(err) = verify_adapter_address(name, addr, prefix) {
            tracing::error!(
                "虚拟网卡 {name} 的地址不是 {addr}（{err}）——隧道可能不通：                 发出去的包源地址是错的，对端会按防欺骗规则丢掉。"
            );
        }
        Ok(Arc::new(io))
    }
    #[cfg(not(any(
        target_os = "windows",
        all(target_os = "linux", not(target_env = "ohos")),
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "illumos",
    )))]
    {
        let _ = (name, addr, prefix, mtu);
        Err(Error::Other(
            "这个平台还不会自己建虚拟网卡（需要外部把 TUN fd 交给守护进程）".to_string(),
        ))
    }
}

/// 主机路由循环：每 10 秒重算一次。
fn spawn_route_loop(session: Arc<Session>, mut stop: watch::Receiver<bool>) {
    tokio::spawn(async move {
        let mut ticker =
            tokio::time::interval_at(tokio::time::Instant::now() + ROUTE_INTERVAL, ROUTE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // 第一轮立刻算一次（不用先干等 10 秒）。
        refresh_routes(&session).await;
        loop {
            tokio::select! {
                _ = ticker.tick() => refresh_routes(&session).await,
                _ = stop.changed() => break,
            }
        }
        tracing::debug!("主机路由循环收摊");
    });
}

/// 重算一轮主机路由。
async fn refresh_routes(session: &Arc<Session>) {
    let inputs = collect_inputs(session).await;
    let desired = routing::desired_host_routes(&inputs);
    let desired_v6 = routing::desired_host_routes_v6(&inputs);
    let session = session.clone();
    // 路由命令是同步的（要拉起 route.exe / ip），丢到阻塞线程池里跑，
    // 别把异步执行器占住。
    let _ = tokio::task::spawn_blocking(move || apply_routes(&session, desired, desired_v6)).await;
}

/// 收集这一轮的主机路由输入（数据全部来自链路层，不猜）。
/// 本机各网卡的地址（两族）。
fn local_addrs() -> Vec<std::net::IpAddr> {
    meshlink_core::candidate::Candidates::local_addrs()
}

async fn collect_inputs(session: &Arc<Session>) -> RouteInputs {
    let manager = &session.manager;
    let mut inputs = RouteInputs {
        servers: session.endpoints.clone(),
        // 本机自己的网卡地址：不钉到物理网关（会合服务器是本机 LAN 地址时会把链路打死自己）
        // 本机自己的网卡地址：两族都不钉到物理网关
        //（会合服务器是本机 LAN 地址时会把链路打死自己）。
        //
        // 用 `local_addrs()` 而不是 `Candidates::local(0, None)` ——
        // 后者没有端口就不收 IPv6 地址，`local_ips_v6` 会恒为空，
        // 「不钉自己的 IPv6 地址」这道护栏就成了死代码。
        local_ips: local_addrs()
            .iter()
            .filter_map(|ip| match ip {
                std::net::IpAddr::V4(v4) => Some(*v4),
                std::net::IpAddr::V6(_) => None,
            })
            .collect(),
        local_ips_v6: local_addrs()
            .iter()
            .filter_map(|ip| match ip {
                std::net::IpAddr::V4(_) => None,
                std::net::IpAddr::V6(v6) => Some(*v6),
            })
            .collect(),
        // 本机**直连**的网段：这些网段里的地址不钉到物理网关
        // （同网段的设备之间本来就该直接走网卡，绕网关反而连不上）。
        on_link: router::on_link_nets().unwrap_or_default(),
        ..RouteInputs::default()
    };

    for info in manager.links() {
        if info.state != LinkState::Connected {
            continue;
        }
        // 拿这条链路的句柄（拿不到就跳过这一轮，下一轮再来）。
        let Ok(Ok(link)) =
            tokio::time::timeout(Duration::ZERO, manager.wait_link(&info.peer_id)).await
        else {
            continue;
        };
        // 下一跳：切直连之后就是「直连命中地址」。
        // 这是向交换板的路由表问出来的（`hop_for`），不是自己猜的。
        let next_hop = {
            let (_lane, to) = manager.board().hop_for(link.alias);
            (to != link.alias).then_some(to)
        };
        inputs.links.push(LinkRoute {
            alias: link.alias,
            next_hop,
            peer_ips: link.peer_ips().to_vec(),
        });
    }

    for member in manager.members() {
        inputs.members.push(MemberRoute {
            public: member.public,
            candidates: member.candidates.clone(),
        });
    }

    inputs
}

/// 真正去加 / 删主机路由（同步，跑在阻塞线程池里）。
fn apply_routes(session: &Session, desired: BTreeSet<Ipv4Addr>, desired_v6: BTreeSet<Ipv6Addr>) {
    let gateway = match router::physical_gateway() {
        Ok(gateway) => gateway,
        Err(err) => {
            tracing::warn!("查不到物理网关，主机路由这一轮不加：{err}");
            return;
        }
    };

    let mut state = session.routes.lock().expect("路由锁中毒了");

    // 网关变了：之前加的路由全部作废。
    // （`route add` 不幂等，路由已存在会失败，所以先删后加。）
    if state.gateway != Some(gateway) {
        for ip in std::mem::take(&mut state.added) {
            if let Err(err) = router::remove_host_route(IpAddr::V4(ip)) {
                tracing::debug!("网关变了，删主机路由 {ip} 失败：{err}");
            }
        }
        state.gateway = Some(gateway);
        tracing::info!("物理网关是 {gateway}，主机路由按它重算");
    }

    let diff = routing::diff_host_routes(&state.added, &desired);
    for ip in diff.remove {
        match router::remove_host_route(IpAddr::V4(ip)) {
            Ok(()) => {
                state.added.remove(&ip);
            }
            Err(err) => tracing::warn!("删主机路由 {ip} 失败：{err}"),
        }
    }
    for ip in diff.add {
        match router::add_host_route(IpAddr::V4(ip), gateway) {
            Ok(()) => {
                tracing::debug!("已加主机路由 {ip} → {gateway}");
                state.added.insert(ip);
            }
            Err(err) => tracing::warn!("加主机路由 {ip} → {gateway} 失败：{err}"),
        }
    }

    apply_routes_v6(&mut state, &desired_v6);

    // 记一笔：下次启动时按它回收残留的路由（进程被强杀时没清干净）。
    write_routes_file(&session.dir, &state.added, &state.added_v6);
}

/// 下发 / 回收 IPv6 的 `/128` 主机路由。
///
/// 与 IPv4 分开算：两者的网关不同（IPv6 的网关是链路本地地址 + 网卡）。
fn apply_routes_v6(state: &mut RouteState, desired: &BTreeSet<Ipv6Addr>) {
    // 没有 IPv6 默认路由 → 不钉（IPv6 直连走系统默认路由）。
    let gateway = match router::physical_gateway_v6() {
        Ok(Some(gateway)) => gateway,
        Ok(None) => {
            if !desired.is_empty() {
                tracing::debug!("没有 IPv6 默认路由，IPv6 主机路由这一轮不加");
            }
            return;
        }
        Err(err) => {
            tracing::warn!("查不到 IPv6 物理网关，IPv6 主机路由这一轮不加：{err}");
            return;
        }
    };

    // 网关变了：之前加的 IPv6 路由全部作废（先删后加）。
    if state.gateway_v6.as_ref() != Some(&gateway) {
        if let Some(old) = state.gateway_v6.take() {
            for ip in std::mem::take(&mut state.added_v6) {
                if let Err(err) = router::remove_host_route_v6(ip, &old) {
                    tracing::debug!("IPv6 网关变了，删主机路由 {ip} 失败：{err}");
                }
            }
        }
        state.gateway_v6 = Some(gateway.clone());
        tracing::info!(
            "IPv6 物理网关是 {}（网卡 {}），主机路由按它重算",
            gateway.addr,
            gateway.iface
        );
    }

    let diff = routing::diff_host_routes(&state.added_v6, desired);
    for ip in diff.remove {
        match router::remove_host_route_v6(ip, &gateway) {
            Ok(()) => {
                state.added_v6.remove(&ip);
            }
            Err(err) => tracing::warn!("删 IPv6 主机路由 {ip} 失败：{err}"),
        }
    }
    for ip in diff.add {
        match router::add_host_route_v6(ip, &gateway) {
            Ok(()) => {
                tracing::debug!("已加 IPv6 主机路由 {ip} → {}", gateway.addr);
                state.added_v6.insert(ip);
            }
            Err(err) => tracing::warn!("加 IPv6 主机路由 {ip} → {} 失败：{err}", gateway.addr),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 主机路由记录文件：**新旧两种格式都读得懂**。
    ///
    /// 旧格式是一个 IPv4 地址的数组（升级前写的）；新格式是两族都记的对象。
    #[test]
    fn 主机路由记录新旧两种格式都能读() {
        let old = parse_routes_text(r#"["1.2.3.4"]"#).expect("旧格式");
        assert_eq!(old.v4, vec!["1.2.3.4".parse::<Ipv4Addr>().unwrap()]);
        assert!(old.v6.is_empty());

        let new = parse_routes_text(r#"{"v4":["1.2.3.4"],"v6":["240e::1"]}"#).expect("新格式");
        assert_eq!(new.v4, vec!["1.2.3.4".parse::<Ipv4Addr>().unwrap()]);
        assert_eq!(new.v6, vec!["240e::1".parse::<Ipv6Addr>().unwrap()]);

        assert!(parse_routes_text("not json").is_none());
    }
}
