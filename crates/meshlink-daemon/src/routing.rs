//! 主机路由的「该加哪些、该删哪些」与网卡 MTU 的取值规则。
//!
//! 这一层是**纯函数**：只算集合，不碰系统。
//! 真正去加 / 删路由的是 [`crate::online`]。
//!
//! ## 为什么要主机路由
//!
//! 代理型 TUN（Clash / sing-box 之类）会抢默认路由，
//! 于是我们的打洞探测包全从它出去，对端一个都收不到 —— 打洞永远不成功。
//! 办法是把「会合服务器 / 中继 / 对端的公网地址」用 `/32` 主机路由
//! 钉死在**物理网关**上（[`meshlink_core::router::add_host_route`]）。
//!
//! ## 这一层算的是哪些地址
//!
//! | 来源 | 为什么 |
//! |---|---|
//! | 会合服务器地址 | 注册、打洞协商都要打它 |
//! | 链路的别名地址 | QUIC 眼里的对端（经中继时就是中继地址） |
//! | 链路的下一跳 | 切直连之后**真正发包**的地址（对端的直连命中地址） |
//! | 对端的 IP 集合 | 公网映射 + 候选地址（打洞命中就落在这些地址上） |
//! | 成员的公网映射与候选 | 链路还没建起来时也先钉上 |
//!
//! **虚拟网段里的地址一律不钉**：那是我们自己的网段，
//! 钉到物理网关上等于把整张网掐死。

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use meshlink_core::mesh::ip::mtu_for;

/// 虚拟网段（`100.66.0.0/16`）。
pub const VIRTUAL_CIDR: (Ipv4Addr, u8) = (Ipv4Addr::new(100, 66, 0, 0), 16);

/// 虚拟网段的文本形式（防火墙规则、状态描述用）。
pub const VIRTUAL_CIDR_TEXT: &str = "100.66.0.0/16";

/// 网卡 MTU 的保底值。
///
/// quinn 的 UDP 负载上限是 1340 → 数据报上限 1302 → 减去类型标记 1 字节与余量 20 字节 = **1281**。
///
/// 泵在没有链路时算出来的 MTU 是 0（「还没有能用的路径，别拿它配 TUN」），
/// 这时候就用这个保底值。
pub const DEFAULT_MTU: usize = 1281;

/// **网卡 MTU 的下限**（Windows 专用）。
///
/// Windows 不允许把虚拟网卡的 MTU 设成小于 1280 的值
/// （`SetIpForwardEntry2` 返回 `ERROR_INVALID_PARAMETER`，网卡直接建不出来）。
/// Android 的 `VpnService.Builder.setMtu` 同样要求 ≥ 1280。
///
/// 路径 MTU 受限时（比如探测包发不出去的窄路径），泵算出来的 MTU 可能只有 1141；
/// 这时候网卡仍然要按 1280 建（否则根本没有网卡），
/// 代价是大于 1141 字节的包会被泵丢掉。
pub const MIN_ADAPTER_MTU: usize = 1280;

/// 一条链路在「主机路由」这件事上提供的信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkRoute {
    /// QUIC 眼里的对端地址（经中继时是中继地址；切直连之后**仍然是它**）。
    pub alias: SocketAddr,
    /// 实际发包的下一跳（切直连之后是对端的直连命中地址）。
    pub next_hop: Option<SocketAddr>,
    /// 对端的 IP 集合（公网映射 + 候选地址）。
    pub peer_ips: Vec<IpAddr>,
}

/// 一个成员在「主机路由」这件事上提供的信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRoute {
    /// 公网映射地址。
    pub public: Option<SocketAddr>,
    /// 对端自报的候选地址。
    pub candidates: Vec<SocketAddr>,
}

/// 一轮计算的输入。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteInputs {
    /// 会合服务器地址。
    pub servers: Vec<SocketAddr>,
    /// 各条链路。
    pub links: Vec<LinkRoute>,
    /// 房间里的成员。
    pub members: Vec<MemberRoute>,
    /// **本机自己的**网卡地址。
    ///
    /// 这些地址一律不钉到物理网关：会合服务器如果是本机的 LAN 地址
    /// （自己跑服务端、或内网部署），钉过去等于把自己的流量也导走，链路会自己打死自己。
    pub local_ips: Vec<Ipv4Addr>,
    /// **本机自己的** IPv6 网卡地址（同样不钉）。
    pub local_ips_v6: Vec<Ipv6Addr>,
    /// 本机**直连**的网段（各网卡地址的前缀）。
    ///
    /// 这些网段里的地址**不钉**到物理网关：它们本来就该直接走网卡。
    /// 钉过去等于让同网段的设备绕路由器一圈（很多家用路由器不做 hairpin），
    /// 表现是「同一网段的两台机器连不上，只能走中继」。
    pub on_link: Vec<meshlink_core::router::OnLinkNet>,
}

/// 该加 `/32` 主机路由的地址集合（纯函数）。
///
/// 同一个 IP 只出现一次；虚拟网段里的地址被跳过。
pub fn desired_host_routes(inputs: &RouteInputs) -> BTreeSet<Ipv4Addr> {
    let mut out = BTreeSet::new();
    let local: BTreeSet<Ipv4Addr> = inputs.local_ips.iter().copied().collect();

    for server in &inputs.servers {
        push_socket(&mut out, *server, &local, &inputs.on_link);
    }
    for link in &inputs.links {
        push_socket(&mut out, link.alias, &local, &inputs.on_link);
        if let Some(next_hop) = link.next_hop {
            push_socket(&mut out, next_hop, &local, &inputs.on_link);
        }
        for ip in &link.peer_ips {
            push_ip(&mut out, *ip, &local, &inputs.on_link);
        }
    }
    for member in &inputs.members {
        if let Some(public) = member.public {
            push_socket(&mut out, public, &local, &inputs.on_link);
        }
        for candidate in &member.candidates {
            push_socket(&mut out, *candidate, &local, &inputs.on_link);
        }
    }

    out
}

/// 该加 `/128` IPv6 主机路由的地址集合（纯函数）。
///
/// 只收**对端**的 IPv6 地址（链路的下一跳、候选、成员的候选）：
/// 会合服务器与中继走 IPv4 就够了（服务端是纯 IPv4 的）。
///
/// 本机的 IPv6 地址一律不钉 —— 钉过去等于把自己的流量也导走。
pub fn desired_host_routes_v6(inputs: &RouteInputs) -> BTreeSet<Ipv6Addr> {
    let mut out = BTreeSet::new();
    let local: BTreeSet<Ipv6Addr> = inputs.local_ips_v6.iter().copied().collect();

    for link in &inputs.links {
        if let Some(next_hop) = link.next_hop {
            push_socket_v6(&mut out, next_hop, &local, &inputs.on_link);
        }
        for ip in &link.peer_ips {
            if let IpAddr::V6(v6) = ip {
                push_ip_v6(&mut out, *v6, &local, &inputs.on_link);
            }
        }
    }
    for member in &inputs.members {
        for candidate in &member.candidates {
            push_socket_v6(&mut out, *candidate, &local, &inputs.on_link);
        }
    }

    out
}

/// 把一个 IPv6 地址收进集合（回环的、本机自己的、直连网段里的都不收）。
fn push_ip_v6(
    set: &mut BTreeSet<Ipv6Addr>,
    ip: Ipv6Addr,
    local: &BTreeSet<Ipv6Addr>,
    on_link: &[meshlink_core::router::OnLinkNet],
) {
    if ip.is_loopback() || ip.is_unspecified() {
        // 回环地址本来就只在本地走，钉到物理网关反而断了。
        return;
    }
    if local.contains(&ip) {
        // 本机自己的网卡地址：钉过去等于把自己的流量也导走。
        return;
    }
    if meshlink_core::router::ip_in_on_link(IpAddr::V6(ip), on_link) {
        // 直连网段里的地址（比如同一个 /64 里的对端）：
        // 本来就该直接走网卡，钉到网关等于让路由器做 hairpin。
        return;
    }
    set.insert(ip);
}

/// 把一个 IPv6 地址收进集合（只看地址部分）。
fn push_socket_v6(
    set: &mut BTreeSet<Ipv6Addr>,
    addr: SocketAddr,
    local: &BTreeSet<Ipv6Addr>,
    on_link: &[meshlink_core::router::OnLinkNet],
) {
    if let IpAddr::V6(v6) = addr.ip() {
        push_ip_v6(set, v6, local, on_link);
    }
}

/// 这一轮要加的、这一轮要删的（纯函数）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteDiff<T = Ipv4Addr> {
    /// 要新加的地址。
    pub add: Vec<T>,
    /// 要删掉的地址（上一轮加过、这一轮不需要了）。
    pub remove: Vec<T>,
}

/// 算这一轮的差异（纯函数）。
///
/// * `previous`：上一轮**已经加过**的地址；
/// * `desired`：这一轮应该有的地址。
///
/// 网关变了的时候，调用方把 `previous` 当成空的来算，
/// 再配合「先删后加」把旧网关的路由清掉（`route add` 不幂等，
/// 直接加会报「路由已存在」）。
pub fn diff_host_routes<T: Ord + Copy>(
    previous: &BTreeSet<T>,
    desired: &BTreeSet<T>,
) -> RouteDiff<T> {
    RouteDiff {
        add: desired.difference(previous).copied().collect(),
        remove: previous.difference(desired).copied().collect(),
    }
}

/// 网卡 MTU 的取值规则（纯函数）。
///
/// * `mesh_mtu` 是泵算出来的 MTU（各条链路数据报上限的最小值 − 标记 − 余量）；
/// * 没有链路时它是 0 —— 那时候还没有能用的路径，用保底值 [`DEFAULT_MTU`]；
/// * 再套一层下限 [`MIN_ADAPTER_MTU`]：Windows 不允许网卡 MTU 小于 1280，
///   低于下限的话网卡根本建不出来。
pub fn resolve_mtu(mesh_mtu: usize) -> usize {
    let base = if mesh_mtu == 0 { DEFAULT_MTU } else { mesh_mtu };
    base.max(MIN_ADAPTER_MTU)
}

/// 从链路的数据报上限算网卡 MTU（与泵内部同一套算法）。
///
/// `sizes` 是各条链路的 `max_datagram_size()`；空集合（没有链路）
/// 会落到保底值。
pub fn mtu_for_links(sizes: impl IntoIterator<Item = usize>) -> usize {
    resolve_mtu(mtu_for(sizes))
}

/// 地址是不是在虚拟网段里。
pub fn in_virtual_cidr(ip: Ipv4Addr) -> bool {
    let (net, prefix) = VIRTUAL_CIDR;
    let mask = u32::MAX << (32 - prefix as u32);
    (u32::from(ip) & mask) == (u32::from(net) & mask)
}

/// 把一个 socket 地址的 IP 收进集合。
fn push_socket(
    set: &mut BTreeSet<Ipv4Addr>,
    addr: SocketAddr,
    local: &BTreeSet<Ipv4Addr>,
    on_link: &[meshlink_core::router::OnLinkNet],
) {
    push_ip(set, addr.ip(), local, on_link);
}

/// 把一个 IP 收进集合（虚拟网段里的、IPv6 的、回环的、本机自己的、直连网段里的都不收）。
fn push_ip(
    set: &mut BTreeSet<Ipv4Addr>,
    ip: IpAddr,
    local: &BTreeSet<Ipv4Addr>,
    on_link: &[meshlink_core::router::OnLinkNet],
) {
    let IpAddr::V4(v4) = ip else {
        // IPv6 的主机路由现在不支持（core 的 router 直接挡下来了）。
        return;
    };
    if in_virtual_cidr(v4) {
        // 我们自己的网段：钉到物理网关上会把整张网掐死。
        return;
    }
    if v4.is_loopback() {
        // 回环地址本来就只在本地走，钉到物理网关反而断了。
        return;
    }
    if local.contains(&v4) {
        // 本机自己的网卡地址：会合服务器如果是本机的 LAN 地址，
        // 钉到物理网关等于把自己的流量也导走，链路会自己打死自己。
        return;
    }
    if meshlink_core::router::ip_in_on_link(IpAddr::V4(v4), on_link) {
        // **直连网段里的地址不钉**：同一网段的设备之间本来就该直接走网卡，
        // 钉到网关等于让路由器做 hairpin（很多家用路由器不做）——
        // 表现是「同一网段的两台机器连不上，只能走中继」。
        return;
    }
    set.insert(v4);
}

#[cfg(test)]
mod tests {
    /// IPv6 主机路由只收对端的地址，且不收本机自己的。
    #[test]
    fn ipv6_主机路由只收对端的_ipv6_地址() {
        let inputs = RouteInputs {
            servers: vec![],
            links: vec![],
            local_ips: vec![],
            local_ips_v6: vec!["240e:ffff::1".parse().unwrap()],
            on_link: vec![],
            members: vec![MemberRoute {
                public: Some("1.2.3.4:5".parse().unwrap()),
                candidates: vec![
                    "[240e:1::9]:40000".parse().unwrap(),
                    "[240e:ffff::1]:40000".parse().unwrap(),
                ],
            }],
        };
        let want = BTreeSet::from(["240e:1::9".parse::<Ipv6Addr>().unwrap()]);
        assert_eq!(desired_host_routes_v6(&inputs), want);
    }

    use super::*;

    /// 造一个输入：会合服务器 + 一条经中继的链路 + 一个成员。
    fn sample_inputs() -> RouteInputs {
        RouteInputs {
            servers: vec!["1.2.3.4:7000".parse().unwrap()],
            links: vec![LinkRoute {
                alias: "1.2.3.4:7001".parse().unwrap(),
                next_hop: None,
                peer_ips: vec!["5.6.7.8".parse().unwrap()],
            }],
            members: vec![MemberRoute {
                public: Some("5.6.7.8:12345".parse().unwrap()),
                candidates: vec!["192.168.1.20:9000".parse().unwrap()],
            }],
            local_ips: Vec::new(),
            local_ips_v6: Vec::new(),
            on_link: Vec::new(),
        }
    }

    #[test]
    fn 回环与本机自己的地址不被钉住() {
        let mut inputs = sample_inputs();
        // 会合服务器配成本机的 LAN 地址（自己跑服务端 / 内网部署）
        inputs.servers.push("192.168.1.5:7000".parse().unwrap());
        inputs.local_ips = vec![Ipv4Addr::new(192, 168, 1, 5)];
        // 再塞一个回环地址
        inputs.links.push(LinkRoute {
            alias: "127.0.0.1:7001".parse().unwrap(),
            next_hop: Some("127.0.0.1:7002".parse().unwrap()),
            peer_ips: vec![],
        });

        let routes = desired_host_routes(&inputs);
        assert!(
            !routes.contains(&Ipv4Addr::new(192, 168, 1, 5)),
            "本机自己的地址不能钉到物理网关，否则链路会自己打死自己"
        );
        assert!(
            !routes.contains(&Ipv4Addr::new(127, 0, 0, 1)),
            "回环地址本来就在本地走，不该钉"
        );
        assert!(
            routes.contains(&Ipv4Addr::new(1, 2, 3, 4)),
            "远端地址照旧要钉"
        );
    }

    #[test]
    fn 会合服务器与链路别名都会被钉住() {
        let routes = desired_host_routes(&sample_inputs());
        assert!(routes.contains(&Ipv4Addr::new(1, 2, 3, 4)));
        assert!(routes.contains(&Ipv4Addr::new(5, 6, 7, 8)));
        assert!(routes.contains(&Ipv4Addr::new(192, 168, 1, 20)));
    }

    #[test]
    fn 切直连后的命中地址会被钉住() {
        let mut inputs = sample_inputs();
        inputs.links[0].next_hop = Some("9.10.11.12:40000".parse().unwrap());
        let routes = desired_host_routes(&inputs);
        assert!(
            routes.contains(&Ipv4Addr::new(9, 10, 11, 12)),
            "直连命中地址必须钉在物理网关上：{routes:?}"
        );
    }

    #[test]
    fn 同一个_ip_只留一份() {
        let mut inputs = sample_inputs();
        // 链路别名与下一跳是同一个地址。
        inputs.links[0].next_hop = Some("1.2.3.4:7001".parse().unwrap());
        let routes = desired_host_routes(&inputs);
        assert_eq!(
            routes
                .iter()
                .filter(|ip| **ip == Ipv4Addr::new(1, 2, 3, 4))
                .count(),
            1
        );
    }

    /// **直连网段里的地址不钉到网关**（同网段的设备之间该直接走网卡）。
    ///
    /// 钉过去等于让路由器做 hairpin —— 很多家用路由器不做，
    /// 表现是「同一网段的两台机器连不上，只能走中继」。
    #[test]
    fn 直连网段里的地址不钉到网关() {
        let mut inputs = sample_inputs();
        // 本机在 192.168.8.0/24（网卡地址 192.168.8.124/24）
        inputs.on_link = vec![meshlink_core::router::OnLinkNet {
            addr: "192.168.8.0".parse().unwrap(),
            prefix: 24,
        }];
        // 对端在同一网段（它自报的局域网候选）
        inputs.members[0].candidates = vec!["192.168.8.100:57211".parse().unwrap()];
        // 对端在同一个 /64 的 IPv6
        inputs.members[0]
            .candidates
            .push("[2001:db8:1:2:9c7::1]:57212".parse().unwrap());
        inputs.on_link.push(meshlink_core::router::OnLinkNet {
            addr: "2001:db8:1:2::".parse().unwrap(),
            prefix: 64,
        });

        let routes = desired_host_routes(&inputs);
        assert!(
            !routes.contains(&Ipv4Addr::new(192, 168, 8, 100)),
            "同网段的对端不该被钉到网关（那会让同网段的直连走路由器 hairpin）：{routes:?}"
        );
        let routes_v6 = desired_host_routes_v6(&inputs);
        assert!(
            !routes_v6.contains(&"2001:db8:1:2:9c7::1".parse::<Ipv6Addr>().unwrap()),
            "同一个 /64 里的对端 IPv6 不该被钉到网关：{routes_v6:?}"
        );
        // 远端地址照旧要钉（代理型 TUN 会抢默认路由）。
        assert!(routes.contains(&Ipv4Addr::new(1, 2, 3, 4)));
    }

    #[test]
    fn 虚拟网段里的地址不钉() {
        let mut inputs = sample_inputs();
        inputs.members[0].public = Some("100.66.0.9:1234".parse().unwrap());
        inputs.links[0].peer_ips = vec!["100.66.0.10".parse().unwrap()];
        let routes = desired_host_routes(&inputs);
        assert!(
            !routes.contains(&Ipv4Addr::new(100, 66, 0, 9)),
            "自己的网段不能钉到物理网关上：{routes:?}"
        );
        assert!(!routes.contains(&Ipv4Addr::new(100, 66, 0, 10)));
    }

    #[test]
    fn ipv6_不钉() {
        let mut inputs = sample_inputs();
        inputs.members[0]
            .candidates
            .push("[fe80::1]:9000".parse().unwrap());
        let routes = desired_host_routes(&inputs);
        assert_eq!(routes.len(), 3, "IPv6 不该进集合：{routes:?}");
        assert!(routes.contains(&Ipv4Addr::new(192, 168, 1, 20)));
    }

    #[test]
    fn 差异_加新的删旧的() {
        let mut previous = BTreeSet::new();
        previous.insert(Ipv4Addr::new(1, 2, 3, 4));
        previous.insert(Ipv4Addr::new(5, 6, 7, 8));

        let mut desired = BTreeSet::new();
        desired.insert(Ipv4Addr::new(1, 2, 3, 4));
        desired.insert(Ipv4Addr::new(9, 10, 11, 12));

        let diff = diff_host_routes(&previous, &desired);
        assert_eq!(diff.add, vec![Ipv4Addr::new(9, 10, 11, 12)]);
        assert_eq!(diff.remove, vec![Ipv4Addr::new(5, 6, 7, 8)]);
    }

    #[test]
    fn 差异_没变就什么都不做() {
        let previous: BTreeSet<Ipv4Addr> = [Ipv4Addr::new(1, 2, 3, 4)].into_iter().collect();
        let diff = diff_host_routes(&previous, &previous);
        assert!(diff.add.is_empty());
        assert!(diff.remove.is_empty());
    }

    #[test]
    fn 网关变了就全部重来() {
        // 网关变了的时候，调用方把「上一轮加过的」当成空的：
        // 于是所有地址都要重新加一遍（旧的先删掉）。
        let desired: BTreeSet<Ipv4Addr> = [Ipv4Addr::new(1, 2, 3, 4)].into_iter().collect();
        let diff = diff_host_routes(&BTreeSet::new(), &desired);
        assert_eq!(diff.add, vec![Ipv4Addr::new(1, 2, 3, 4)]);
        assert!(diff.remove.is_empty());
    }

    #[test]
    fn mtu_没有链路时用默认值() {
        assert_eq!(resolve_mtu(0), DEFAULT_MTU);
        assert_eq!(resolve_mtu(0), DEFAULT_MTU, "没有链路时用保底值");
    }

    #[test]
    fn mtu_有链路时用泵算出来的值() {
        // 正常路径：泵算出 1281 → 网卡也用 1281（两边一致，TCP 正常）。
        assert_eq!(resolve_mtu(1281), 1281);
        // 路径受限：泵算出 1219 / 1141 → 网卡仍按 1280 建
        // （Windows 不许更小，否则网卡根本建不出来）。
        // 代价：大于泵上限的包会被丢掉，TCP 受影响。
        assert_eq!(resolve_mtu(1219), MIN_ADAPTER_MTU);
        assert_eq!(resolve_mtu(1141), MIN_ADAPTER_MTU);
    }

    #[test]
    fn mtu_按链路的数据报上限算() {
        // 与泵内部同一套算法：1302 − 1 − 20 = 1281
        assert_eq!(mtu_for_links([1302]), 1281);
        // 多条链路取最小的那条；低于 Windows 下限时按 1280 建网卡。
        assert_eq!(mtu_for_links([1302, 1240]), MIN_ADAPTER_MTU);
        // 一条链路都没有 → 保底值。
        assert_eq!(mtu_for_links([]), DEFAULT_MTU);
    }

    #[test]
    fn 虚拟网段判断() {
        assert!(in_virtual_cidr(Ipv4Addr::new(100, 66, 0, 0)));
        assert!(in_virtual_cidr(Ipv4Addr::new(100, 66, 255, 255)));
        assert!(!in_virtual_cidr(Ipv4Addr::new(100, 67, 0, 0)));
        assert!(!in_virtual_cidr(Ipv4Addr::new(192, 168, 1, 1)));
    }
}
