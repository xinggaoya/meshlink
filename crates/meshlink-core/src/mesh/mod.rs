//! Mesh 层：把 IP 包在虚拟 IP 网络里转发。
//!
//! 这一层是「泵」：把虚拟网卡读到的 IP 包，按目的虚拟 IP 路由，
//! 装进 QUIC **数据报**发给对端；对端收到后校验一遍，再写进自己的虚拟网卡。
//!
//! ```text
//!   本机虚拟网卡 ──io.recv()──▶ 路由（vip → peer）──▶ link.conn.send_datagram()
//!                                                    （对端链路）
//!   本机虚拟网卡 ◀──io.send()──── 校验（防欺骗）◀── link.conn.read_datagram()
//! ```
//!
//! ## 几个任务
//!
//! | 任务 | 个数 | 干什么 |
//! |---|---|---|
//! | 监督 | 1 | 订阅链路层���链路表，链路多了起收包任务，链路没了停掉 |
//! | 收包 | 每条 Connected 链路 1 个 | 读数据报 → 解封装 → 防欺骗校验 → 写进虚拟网卡 |
//! | 发包 | 1 | 从虚拟网卡读包 → 查路由 → 找链路 → 发数据报 |
//!
//! **怎么跟随链路变化**：监督任务订阅 [`Manager::subscribe`]（链路增减、路径变化都会推），
//! 拿到的 [`LinkInfo`] 里 `state == Connected` 的对端各起一个收包任务；
//! 状态不再是 `Connected` 的，任务停掉。收包任务自己盯着连接：
//! 连接断了就摘掉这条链路，然后回到 [`Manager::wait_link`] 等下一条（重连后自动接上）。
//!
//! ## 路由
//!
//! 路由表就是**成员表**（[`Manager::members`]）：`虚拟 IP → 对端节点 ID`。
//! 目的虚拟 IP 在成员表里找不到，就退到「链路自己记着的对端虚拟 IP」
//! （成员表还没推下来的那一小会儿）。两条路都找不到 → 丢包（`dropped_no_link`），
//! 由上层自己重传。
//!
//! ## 丢包的三种情形
//!
//! * `dropped_no_link`：没有路由 / 链路没连上 / 数据报发不出去；
//! * `dropped_spoof`：入站校验没过（源地址不是这条链路对端的虚拟 IP）；
//! * 超过 MTU 的包：直接丢（还没做分片），另有一个计数
//!   （[`Mesh::dropped_oversize`]），不混进上面两个计数里。

use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::link::manager::{Link, LinkInfo, LinkState, Manager};
use crate::tun::PacketIo;

pub mod ip;

/// 收包缓冲的最小尺寸（字节）。
///
/// 缓冲必须 ≥ MTU，否则 [`PacketIo::recv`] 会以「缓冲区太小」把包丢掉。
/// 没有链路时 MTU 是 0，所以这里给个保底值：常见以太网 MTU 是 1500，
/// 加上各种封装余量 2048 够了。
const MIN_RECV_BUF: usize = 2048;

/// 重算 MTU 的间隔。
///
/// 路径从中继换成直连时链路集合没变，但路径 MTU 可能变了，
/// 所以除了链路变化时重算，还定期重算一次。
const MTU_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// Mesh 泵的统计。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MeshStats {
    /// 收：从对端收到、校验通过、写进虚拟网卡的 IP 包数。
    pub rx: u64,
    /// 发：从虚拟网卡读出、发给对端的 IP 包数。
    pub tx: u64,
    /// 丢：没有路由 / 链路没连上 / 数据报发不出去而丢掉的包数。
    pub dropped_no_link: u64,
    /// 丢：入站校验没过（防欺骗）而丢掉的包数。
    pub dropped_spoof: u64,
}

/// Mesh 泵：虚拟网卡 ⇄ QUIC 数据报。
///
/// 起法：[`Mesh::start`]（要在 tokio 运行时里调）。
///
/// ```no_run
/// # use std::sync::Arc;
/// # use meshlink_core::link::manager::Manager;
/// # use meshlink_core::mesh::Mesh;
/// # use meshlink_core::tun::PacketIo;
/// # async fn f(manager: Arc<Manager>, io: Arc<dyn PacketIo>) {
/// let mesh = Mesh::start(manager, io);
/// println!("MTU = {}", mesh.mtu());
/// # }
/// ```
pub struct Mesh {
    /// 链路层：成员表（路由表）+ 链路表。
    manager: Arc<Manager>,
    /// 虚拟网卡。
    io: Arc<dyn PacketIo>,
    /// 当前活着的链路：`对端节点 ID → 链路`。
    links: Mutex<HashMap<String, Arc<Link>>>,
    /// 收包计数。
    rx: AtomicU64,
    /// 发包计数。
    tx: AtomicU64,
    /// 没有路由/没有链路而丢掉的包数。
    dropped_no_link: AtomicU64,
    /// 防欺骗丢弃的包数。
    dropped_spoof: AtomicU64,
    /// 超过 MTU 而丢掉的包数（已回 ICMP 让对方重新分片）。
    dropped_oversize: AtomicU64,
    /// 回过多少条「需要分片」的 ICMP（PMTUD）。
    pmtud_sent: AtomicU64,
    /// 当前 MTU（各链路数据报上限的最小值减去开销）。
    mtu: AtomicUsize,
    /// 泵还活着吗（见 [`Mesh::alive`]）。
    alive: AtomicBool,
    /// 停机信号（`true` = 收摊）。
    stop_tx: watch::Sender<bool>,
}

impl Mesh {
    /// 起泵。
    ///
    /// * `manager`：链路层。路由表（虚拟 IP → 对端）来自它的成员表，
    ///   链路（QUIC 连接）也从它那里拿。
    /// * `io`：虚拟网卡（真 TUN 以后也是这个接口）。
    ///
    /// **必须在 tokio 运行时里调用**（内部要起任务）。
    ///
    /// 返回的 `Arc<Mesh>` 拿着只是为了能查统计和 MTU；
    /// **泵的生命不取决于它**——就算把它丢了，泵照样跑（任务自己抱着自己）。
    /// 想收摊就调 [`Mesh::stop`]。
    pub fn start(manager: Arc<Manager>, io: Arc<dyn PacketIo>) -> Arc<Self> {
        let (stop_tx, _) = watch::channel(false);
        let mesh = Arc::new(Self {
            manager,
            io,
            links: Mutex::new(HashMap::new()),
            rx: AtomicU64::new(0),
            tx: AtomicU64::new(0),
            dropped_no_link: AtomicU64::new(0),
            dropped_spoof: AtomicU64::new(0),
            dropped_oversize: AtomicU64::new(0),
            pmtud_sent: AtomicU64::new(0),
            mtu: AtomicUsize::new(0),
            alive: AtomicBool::new(true),
            stop_tx,
        });

        // 监督任务：跟着链路表走
        let supervisor = mesh.clone();
        tokio::spawn(async move { supervisor.supervisor().await });
        // 发包任务：虚拟网卡 → 路由 → 数据报
        let sender = mesh.clone();
        tokio::spawn(async move { sender.sender_loop().await });

        mesh
    }

    /// 当前 MTU：各链路数据报上限的最小值减去类型标记和余量。
    ///
    /// 没有链路时是 0（这时候还没有能用的路径，别拿它配 TUN）。
    pub fn mtu(&self) -> usize {
        self.mtu.load(Ordering::Relaxed)
    }

    /// 泵还活着吗。
    ///
    /// `false` = 泵的关键任务已经退出，**数据面不会再动了**：
    ///
    /// * 发包任务读不动虚拟网卡了（安卓上用户从系统设置里断开了 VPN，
    ///   系统把 TUN 接口拆了）；
    /// * 收包任务写不进虚拟网卡了；
    /// * 链路层被停掉了（[`crate::link::manager::Manager::shutdown`]）。
    ///
    /// 这是「安卓上界面还显示在线、其实数据不通」的**兜底信号**：
    /// 上层（安卓端的状态机）定时查它，泵一死就把状态翻成「失败」。
    ///
    /// 刻意**不**依赖「网卡接口还在不在」这种外部探测 ——
    /// 安卓上接口名不可靠（`leave()` → `join()` 之后可能就不是 `tun0` 了）。
    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// 统计。
    pub fn stats(&self) -> MeshStats {
        MeshStats {
            rx: self.rx.load(Ordering::Relaxed),
            tx: self.tx.load(Ordering::Relaxed),
            dropped_no_link: self.dropped_no_link.load(Ordering::Relaxed),
            dropped_spoof: self.dropped_spoof.load(Ordering::Relaxed),
        }
    }

    /// 超过 MTU 而丢掉的包数（分片还没做）。
    pub fn dropped_oversize(&self) -> u64 {
        self.dropped_oversize.load(Ordering::Relaxed)
    }

    /// 回过多少条「需要分片」的 ICMP（PMTUD）。
    ///
    /// **这个数不为 0 就说明路径 MTU 偏小**（比如走了窄路径），
    /// 大包会被丢掉、靠 ICMP 让对方重新分片。
    pub fn pmtud_sent(&self) -> u64 {
        self.pmtud_sent.load(Ordering::Relaxed)
    }

    /// 收摊：所有任务停掉。
    ///
    /// 幂等；停完之后 [`Mesh::stats`] 不再变化。
    pub fn stop(&self) {
        // 立刻把「活着」标志翻掉：别等任务真的醒来（任务可能正卡在读网卡上）。
        self.alive.store(false, Ordering::Relaxed);
        let _ = self.stop_tx.send_replace(true);
    }

    // ── 内部：监督 ────────────────────────────────────────────────────────

    /// 监督任务：订阅链路表，链路增减时起停收包任务。
    async fn supervisor(self: Arc<Self>) {
        let mut infos = self.manager.subscribe();
        let mut stop = self.stop_tx.subscribe();
        // 定期重算 MTU：路径从中继换成直连时，链路集合没变，
        // 但路径 MTU 可能变了（`max_datagram_size` 会跟着变）。
        let mut tick = tokio::time::interval(MTU_REFRESH_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // 收包任务由监督任务拿着：链路没了就停掉，重连了就再起一个
        let mut workers: HashMap<String, JoinHandle<()>> = HashMap::new();
        loop {
            let current = infos.borrow_and_update().clone();
            self.reconcile(&current, &mut workers);
            tokio::select! {
                r = infos.changed() => {
                    if r.is_err() {
                        // 链路层没了（Manager 被丢）→ 收摊
                        break;
                    }
                }
                _ = tick.tick() => {
                    self.refresh_mtu();
                }
                _ = stop.changed() => break,
            }
        }
        for (_, handle) in workers.drain() {
            handle.abort();
        }
        self.links.lock().unwrap().clear();
        self.refresh_mtu();
    }

    /// 对齐收包任务和链路表。
    fn reconcile(
        self: &Arc<Self>,
        infos: &[LinkInfo],
        workers: &mut HashMap<String, JoinHandle<()>>,
    ) {
        let wanted: HashSet<&str> = infos
            .iter()
            .filter(|i| i.state == LinkState::Connected)
            .map(|i| i.peer_id.as_str())
            .collect();

        // 不再需要的：停掉
        let stale: Vec<String> = workers
            .keys()
            .filter(|peer_id| !wanted.contains(peer_id.as_str()))
            .cloned()
            .collect();
        for peer_id in stale {
            if let Some(handle) = workers.remove(&peer_id) {
                handle.abort();
            }
            self.links.lock().unwrap().remove(&peer_id);
        }

        // 新出现的：起一个
        for peer_id in wanted {
            if workers.contains_key(peer_id) {
                continue;
            }
            let mesh = self.clone();
            let peer_id = peer_id.to_string();
            let handle = tokio::spawn({
                let peer_id = peer_id.clone();
                async move { mesh.link_worker(peer_id).await }
            });
            workers.insert(peer_id, handle);
        }

        self.refresh_mtu();
    }

    // ── 内部：收包 ────────────────────────────────────────────────────────

    /// 一条链路的收包任务：读数据报 → 解封装 → 校验 → 写进虚拟网卡。
    ///
    /// 连接断了就摘掉这条链路，回到 [`Manager::wait_link`] 等下一条
    /// （对端重连后自动接上）。
    async fn link_worker(self: Arc<Self>, peer_id: String) {
        loop {
            let link = match self.manager.wait_link(&peer_id).await {
                Ok(link) => link,
                Err(_) => {
                    // 链路层没了（被停机了）→ 泵没用了。
                    self.alive.store(false, Ordering::Relaxed);
                    return;
                }
            };
            // 对端的虚拟 IP：链路自己记着的优先，成员表里的是保底
            let peer_vip = link.vip().or_else(|| self.member_vip(&peer_id));
            self.links
                .lock()
                .unwrap()
                .insert(peer_id.clone(), link.clone());
            self.refresh_mtu();

            loop {
                let datagram = match link.conn.read_datagram().await {
                    Ok(d) => d,
                    Err(e) => {
                        tracing::debug!("到 {peer_id} 的链路断了：{e}");
                        break;
                    }
                };
                // 不是 IP 包 → 丢（不算防欺骗）
                let Some(pkt) = ip::unpack(&datagram) else {
                    continue;
                };
                let Some(vip) = peer_vip else {
                    self.dropped_spoof.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!("不知道对端 {peer_id} 的虚拟 IP，入站包一律丢掉");
                    continue;
                };
                if !ip::check_inbound(pkt, vip) {
                    self.dropped_spoof.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!("入站包校验没过（源地址不是 {vip}），丢掉");
                    continue;
                }
                if self.io.send(pkt).await.is_err() {
                    tracing::warn!("虚拟网卡写不进去了，收包任务收摊");
                    // 网卡没了（安卓上 = 系统撤销了 VPN）→ 泵没用了。
                    self.alive.store(false, Ordering::Relaxed);
                    return;
                }
                self.rx.fetch_add(1, Ordering::Relaxed);
            }

            // 只摘自己那一条（别把重连之后的新链路摘了）
            {
                let mut links = self.links.lock().unwrap();
                let same = links
                    .get(&peer_id)
                    .is_some_and(|current| Arc::ptr_eq(current, &link));
                if same {
                    links.remove(&peer_id);
                }
            }
            self.refresh_mtu();
            // 回到循环头：等下一条链路
        }
    }

    // ── 内部：发包 ────────────────────────────────────────────────────────

    /// 发包任务：虚拟网卡 → 路由 → QUIC 数据报。
    async fn sender_loop(self: Arc<Self>) {
        let mut buf = vec![0u8; MIN_RECV_BUF];
        let mut stop = self.stop_tx.subscribe();
        loop {
            if *stop.borrow() {
                break;
            }
            // 缓冲跟着 MTU 走（必须 ≥ MTU，否则包会被网卡那侧丢掉）
            let need = self.mtu().max(MIN_RECV_BUF);
            if buf.len() < need {
                buf.resize(need, 0);
            }
            let n = tokio::select! {
                r = self.io.recv(&mut buf) => match r {
                    Ok(n) => n,
                    Err(e) => {
                        tracing::info!("虚拟网卡读不了了（{e}），发包任务收摊");
                        break;
                    }
                },
                _ = stop.changed() => break,
            };
            // 0 字节 = 这一轮没有包（不是错误）
            if n == 0 {
                continue;
            }
            self.handle_outbound(&buf[..n]).await;
        }
        // 任务退出了（网卡读不动了，或者被停机了）→ 泵不再alive。
        self.alive.store(false, Ordering::Relaxed);
    }

    /// 处理一个从虚拟网卡读出来的 IP 包。
    async fn handle_outbound(&self, pkt: &[u8]) {
        let Some(dst) = dst_vip(pkt) else {
            self.dropped_no_link.fetch_add(1, Ordering::Relaxed);
            // **降级成 debug**：虚拟网卡刚建好时，系统会往上面发一批 IPv6 的
            // MLD/邻居发现报文（不是给我们的流量）。原来每条都 warn 一句，
            // 几分钟就能把日志刷出几百 KB，把真正的日志淹掉。
            tracing::debug!("不是 IPv4 包，丢掉");
            return;
        };
        let Some(peer_id) = self.route(dst) else {
            self.dropped_no_link.fetch_add(1, Ordering::Relaxed);
            tracing::debug!("没有到 {dst} 的路由，丢掉");
            return;
        };
        let Some(link) = self.link_for(&peer_id).await else {
            self.dropped_no_link.fetch_add(1, Ordering::Relaxed);
            tracing::debug!("到 {peer_id} 的链路还没连上，丢掉");
            return;
        };
        // 超过 MTU 的包直接丢（并告诉源主机「这条路只能走这么大的包」）。
        let mtu = self.mtu();
        if mtu > 0 && pkt.len() > mtu {
            self.dropped_oversize.fetch_add(1, Ordering::Relaxed);
            self.send_frag_needed(pkt, mtu).await;
            tracing::warn!(
                "包长 {} 超过 MTU {mtu}，丢掉（已回 ICMP 让对方重新分片）",
                pkt.len()
            );
            return;
        }
        match link.conn.send_datagram(ip::pack(pkt).into()) {
            Ok(()) => {
                self.tx.fetch_add(1, Ordering::Relaxed);
            }
            Err(quinn::SendDatagramError::TooLarge) => {
                self.dropped_oversize.fetch_add(1, Ordering::Relaxed);
                tracing::warn!("发给 {peer_id} 的数据报太大，丢掉");
            }
            Err(e) => {
                self.dropped_no_link.fetch_add(1, Ordering::Relaxed);
                tracing::warn!("发给 {peer_id} 失败：{e}");
            }
        }
    }

    // ── 内部：查表 ────────────────────────────────────────────────────────

    /// **路径 MTU 发现（PMTUD）**：告诉源主机「这条路只能走这么大的包」。
    ///
    /// 把「需要分片」的 ICMP 写进**本地虚拟网卡** —— 被丢的包是本机应用
    /// 发出来的，所以这条 ICMP 要回到本机的协议栈：它会把 PMTU 记小，
    /// 以后按新的 MTU 分片或改发小包。
    ///
    /// **不发会怎样**：小包能通、大包凭空消失（PMTU 黑洞）——
    /// 表现是「能 ping 通，但 SSH / 文件传输一卡一卡」。
    ///
    /// **只对完整的包发**（RFC 1191）：非首个分片回了也没用。
    async fn send_frag_needed(&self, pkt: &[u8], mtu: usize) {
        if ip::is_fragment(pkt) {
            return;
        }
        let (Some(src), Some(dst)) = (self.manager.vip(), ip::src_vip(pkt)) else {
            // 没有自己的虚拟 IP（还没入网）或包头不完整 → 发不了。
            return;
        };
        let msg = ip::icmp_frag_needed(src, dst, pkt, mtu);
        if self.io.send(&msg).await.is_ok() {
            self.pmtud_sent.fetch_add(1, Ordering::Relaxed);
        } else {
            tracing::debug!("ICMP（需要分片）写不进虚拟网卡");
        }
    }

    /// 路由表：目的虚拟 IP → 对端节点 ID。
    ///
    /// 主表是成员表（[`Manager::peer_of_vip`]，成员变化时重建的缓存，只克隆一个 id）；
    /// 成员表还没推过来的时候，退到链路自己记着的对端虚拟 IP。
    ///
    /// **不能每次 `members().into_iter().find(..)`**：那是**每个出站包**都把整张
    /// 成员表（连同 `String` / `Vec<SocketAddr>`）克隆一遍，1000 pps 下就是每秒上千次
    /// 整表分配（安卓上直接是 CPU 与 GC 抖动）。
    fn route(&self, dst: Ipv4Addr) -> Option<String> {
        if let Some(peer_id) = self.manager.peer_of_vip(dst) {
            return Some(peer_id);
        }
        self.links
            .lock()
            .unwrap()
            .iter()
            .find(|(_, link)| link.vip() == Some(dst))
            .map(|(peer_id, _)| peer_id.clone())
    }

    /// 找一条活着的链路。
    ///
    /// 先看本地表（快）；本地还没有登记（收包任务刚起、还没登记上），
    /// 就问链路层要一条**已经存在**的（不在这儿等它出现）。
    async fn link_for(&self, peer_id: &str) -> Option<Arc<Link>> {
        if let Some(link) = self.links.lock().unwrap().get(peer_id) {
            return Some(link.clone());
        }
        match tokio::time::timeout(Duration::ZERO, self.manager.wait_link(peer_id)).await {
            Ok(Ok(link)) => Some(link),
            _ => None,
        }
    }

    /// 某个对端在成员表里的虚拟 IP。
    fn member_vip(&self, peer_id: &str) -> Option<Ipv4Addr> {
        self.manager
            .members()
            .into_iter()
            .find(|m| m.id == peer_id)
            .and_then(|m| m.vip)
    }

    /// 按当前活着的链路重算 MTU。
    fn refresh_mtu(&self) {
        let sizes: Vec<usize> = self
            .links
            .lock()
            .unwrap()
            .values()
            .filter_map(|link| link.conn.max_datagram_size())
            .collect();
        let mtu = ip::mtu_for(sizes);
        self.mtu.store(mtu, Ordering::Relaxed);
    }
}

/// 取 IPv4 包的目的地址。不是 IPv4（或者太短）就返回 `None`。
fn dst_vip(pkt: &[u8]) -> Option<Ipv4Addr> {
    if pkt.len() < 20 || pkt[0] >> 4 != 4 {
        return None;
    }
    Some(Ipv4Addr::new(pkt[16], pkt[17], pkt[18], pkt[19]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一个 IPv4 包：20 字节头 + 载荷。
    fn ipv4(src: Ipv4Addr, dst: Ipv4Addr, payload: &[u8]) -> Vec<u8> {
        let mut pkt = vec![0u8; 20];
        pkt[0] = 0x45;
        let total = (20 + payload.len()) as u16;
        pkt[2..4].copy_from_slice(&total.to_be_bytes());
        pkt[8] = 64;
        pkt[9] = 1;
        pkt[12..16].copy_from_slice(&src.octets());
        pkt[16..20].copy_from_slice(&dst.octets());
        pkt.extend_from_slice(payload);
        pkt
    }

    #[test]
    fn dst_vip_reads_the_destination_address() {
        let pkt = ipv4(
            Ipv4Addr::new(100, 66, 0, 1),
            Ipv4Addr::new(100, 66, 0, 2),
            b"x",
        );
        assert_eq!(dst_vip(&pkt), Some(Ipv4Addr::new(100, 66, 0, 2)));
    }

    #[test]
    fn dst_vip_rejects_non_ipv4_and_short_packets() {
        assert_eq!(dst_vip(&[]), None);
        assert_eq!(dst_vip(&[0x45; 19]), None);
        let mut pkt = ipv4(
            Ipv4Addr::new(100, 66, 0, 1),
            Ipv4Addr::new(100, 66, 0, 2),
            b"x",
        );
        pkt[0] = 0x60; // 版本 6
        assert_eq!(dst_vip(&pkt), None);
    }

    #[test]
    fn stats_start_at_zero() {
        let stats = MeshStats::default();
        assert_eq!(stats.rx, 0);
        assert_eq!(stats.tx, 0);
        assert_eq!(stats.dropped_no_link, 0);
        assert_eq!(stats.dropped_spoof, 0);
    }

    /// 泵停了之后 [`Mesh::alive`] 变 `false`。
    ///
    /// 安卓端靠这个信号发现「VPN 被系统断开」（界面不能还显示在线）。
    #[tokio::test]
    async fn alive_flips_to_false_after_stop() {
        use crate::link::manager::ManagerConfig;
        use meshlink_server::test_support::TestServer;

        let server = TestServer::start().await.unwrap();
        let manager = Manager::start(ManagerConfig {
            servers: server.rendezvous.clone(),
            relay: Some(server.relay_ports[0]),
            room: "alive-room".to_string(),
            // 账号体系：房间号由服务端下发、注册要带设备凭据；
            // 这个测试只测泵的生死，不进房间，所以两个都留空。
            room_id: None,
            credential: Vec::new(),
            id: "node.alive".to_string(),
            alias: "活着".to_string(),
            bind: "127.0.0.1:0".parse().unwrap(),
            budget: crate::link::control::Budget::DEFAULT,
            upgrade_window: Duration::from_secs(30),
            upgrade: true,
            stun: Vec::new(),
            nat_override: None,
            bind_v6: None,
            v6_override: None,
            extra_candidates: Vec::new(),
        })
        .await
        .unwrap();

        let (io, _tap) = crate::tun::MemoryIo::new();
        let mesh = Mesh::start(manager, io);
        assert!(mesh.alive(), "刚起的泵是活的");

        mesh.stop();
        assert!(!mesh.alive(), "停掉的泵不算活");
    }
}
