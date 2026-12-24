//! 候选地址收集。
//!
//! 候选分两类：
//!
//! * **host 候选**：本机各网卡的地址。同一局域网时直接用，RTT 最小。
//! * **srflx 候选**：会合服务器看到的源地址，也就是本机 NAT 分配的公网映射，
//!   由服务器通过 `/Y` 回执和 `/P` 报文带回来，不在本模块里计算。
//!
//! 注意不能只取「默认路由那块网卡」的地址：开着 TUN 代理（sing-box / Clash）时
//! 默认出口是虚拟网卡，对端根本不可达。这里把所有网卡地址都收进来，让打洞去试。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// 虚拟网段（`100.66.0.0/16`）——**不能**当候选地址。
///
/// **为什么**：虚拟网卡上的地址（自己的虚拟 IP）只有**穿过隧道**才到得了对端。
/// 把它当「直连候选」的话，打洞逻辑会选它当直连路径 →
/// QUIC 数据报被塞进隧道 → 隧道里再套隧道（自己套自己）→
/// 包长超过隧道 MTU 被丢掉 → 直连既打不通，隧道也一起坏掉。
pub const VIRTUAL_CIDR: (Ipv4Addr, u8) = (Ipv4Addr::new(100, 66, 0, 0), 16);

/// IPv6 候选的上限。
///
/// 一台设备通常有 1～3 个公网 IPv6 地址；按网卡顺序取前几个就够。
/// 上限是为了让 `/P` 报文不至于太长（一条 `/P` 只描述一个成员，
/// 4 个 IPv6 候选约 210 字节，离收包缓冲的 2048 字节很远）。
pub const MAX_V6_CANDIDATES: usize = 4;

/// 本机候选地址集合。
#[derive(Debug, Clone, Default)]
pub struct Candidates {
    /// 本机各网卡的 `ip:port`。
    pub hosts: Vec<SocketAddr>,
}

impl Candidates {
    /// 收集本机所有可用网卡的地址。
    ///
    /// IPv4 候选带 `v4_port`（打洞 socket 的本地端口），
    /// IPv6 候选带 `v6_port`（IPv6 通道的本地端口）。
    /// `v6_port` 是 `None` 时**不报 IPv6 候选** —— 报了对端也用不上
    /// （IPv6 候选要走 IPv6 通道，打 IPv4 通道的端口根本到不了）。
    pub fn local(v4_port: u16, v6_port: Option<u16>) -> Self {
        let mut ips = Vec::new();
        match if_addrs::get_if_addrs() {
            Ok(addrs) => {
                for addr in addrs {
                    let ip = match addr.addr {
                        if_addrs::IfAddr::V4(v4) => IpAddr::V4(v4.ip),
                        if_addrs::IfAddr::V6(v6) => IpAddr::V6(v6.ip),
                    };
                    ips.push(ip);
                }
            }
            Err(e) => {
                tracing::warn!("枚举网卡地址失败：{e}");
            }
        }
        let mut candidates = Self::from_ips(ips, v4_port, v6_port);
        // **IPv6 候选排序**：出网时真正在用的那个地址排最前。
        //
        // 为什么：对端拿到的就是这份列表，它挨个去探。
        // 手机/多网卡设备上 `if_addrs` 会把蜂窝、Wi-Fi、热点、
        // 甚至已经失效的临时地址全列出来 —— 谁排在前面，对端就先探谁。
        // 把「真正在用的那个」排到最前，对端第一轮就能探到能用的地址。
        candidates.promote_source_v6();
        // 回环兜底：至少有一个候选，才能在同机测试时打通
        if candidates.hosts.is_empty() {
            candidates
                .hosts
                .push(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), v4_port));
        }
        candidates
    }

    /// 把「出网时真正在用的那个 IPv6 地址」排到 IPv6 候选的最前面。
    ///
    /// 取法见 [`source_v6`]。取不到就保持原样（多网卡时顺序不定，
    /// 但对端会挨个探，顺序只影响命中快慢）。
    fn promote_source_v6(&mut self) {
        if let Some(src) = source_v6() {
            self.promote_v6(src);
        }
    }

    /// 把指定的那个 IPv6 地址排到 IPv6 候选的最前面。
    fn promote_v6(&mut self, src: Ipv6Addr) {
        let Some(pos) = self
            .hosts
            .iter()
            .position(|addr| addr.ip() == IpAddr::V6(src))
        else {
            return;
        };
        // 插到第一个 IPv6 候选之前（IPv4 候选留在前面：它们的用途不同）
        let first_v6 = self
            .hosts
            .iter()
            .position(|addr| addr.is_ipv6())
            .unwrap_or(self.hosts.len());
        let addr = self.hosts.remove(pos);
        let at = if pos < first_v6 {
            first_v6 - 1
        } else {
            first_v6
        };
        self.hosts.insert(at, addr);
    }

    /// 从一组 IP 地址算出候选集合（两族各带各的端口）。
    ///
    /// IPv4 一律按现有规则收（排除回环、链路本地、虚拟网段）；
    /// IPv6 只收 [`is_usable_v6`] 认可的全局单播，且要给了 `v6_port` 才收，
    /// 最多 [`MAX_V6_CANDIDATES`] 个（按输入顺序）。
    pub fn from_ips(
        ips: impl IntoIterator<Item = IpAddr>,
        v4_port: u16,
        v6_port: Option<u16>,
    ) -> Self {
        let mut hosts = Vec::new();
        let mut v6_count = 0usize;
        for ip in ips {
            if !is_usable(ip) {
                continue;
            }
            match ip {
                IpAddr::V4(v4) => {
                    hosts.push(SocketAddr::new(IpAddr::V4(v4), v4_port));
                }
                IpAddr::V6(v6) => {
                    let Some(port) = v6_port else {
                        continue;
                    };
                    if v6_count >= MAX_V6_CANDIDATES {
                        continue;
                    }
                    v6_count += 1;
                    hosts.push(SocketAddr::new(IpAddr::V6(v6), port));
                }
            }
        }
        Self { hosts }
    }

    /// 本机各网卡的地址（**只要地址，不要端口**）。
    ///
    /// 给「本机自己的地址」这类用途：路由计算要拿本机的地址集合，
    /// 但那些地址**不带端口**，也不该受「有没有 IPv6 通道」的影响
    /// （`local(port, None)` 会把 IPv6 地址全丢掉）。
    pub fn local_addrs() -> Vec<IpAddr> {
        let mut out = Vec::new();
        match if_addrs::get_if_addrs() {
            Ok(addrs) => {
                for addr in addrs {
                    let ip = match addr.addr {
                        if_addrs::IfAddr::V4(v4) => IpAddr::V4(v4.ip),
                        if_addrs::IfAddr::V6(v6) => IpAddr::V6(v6.ip),
                    };
                    if !is_usable(ip) {
                        continue;
                    }
                    out.push(ip);
                }
            }
            Err(e) => {
                tracing::warn!("枚举网卡地址失败：{e}");
            }
        }
        out
    }

    /// 编码成注册报文里的候选字段。
    pub fn encode(&self) -> String {
        crate::proto::encode_candidates(&self.hosts)
    }

    /// 解析候选字段。
    pub fn decode(raw: &str) -> Self {
        Self {
            hosts: crate::proto::parse_candidates(raw),
        }
    }
}

/// 地址是否值得作为候选：排除回环、链路本地、唯一本地地址、**虚拟网段**。
fn is_usable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_usable_v4(v4),
        IpAddr::V6(v6) => is_usable_v6(v6),
    }
}

/// IPv4 地址是否值得作为候选。
fn is_usable_v4(v4: Ipv4Addr) -> bool {
    !v4.is_loopback()
        && !v4.is_link_local()
        && !v4.is_unspecified()
        // 虚拟网段的地址要走隧道才到得了对端，不能当直连候选。
        && !in_virtual_cidr(v4)
}

/// 这个 IPv4 地址是不是**公网**地址（端口预测只对公网地址有意义）。
///
/// 局域网地址（10/8、172.16/12、192.168/16）、运营商 CGNAT（100.64/10）、
/// 组播等都不算 —— 它们的端口分配跟公网映射不是一回事，拿来推步长会带偏。
pub fn is_public_v4(ip: IpAddr) -> bool {
    let IpAddr::V4(v4) = ip else {
        return false;
    };
    let o = v4.octets();
    !(o[0] == 10
        || (o[0] == 172 && (16..32).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 100 && (64..128).contains(&o[1]))
        || o[0] == 127
        || o[0] == 0
        || o[0] >= 224
        || (o[0] == 169 && o[1] == 254))
}

/// IPv6 地址是否值得作为候选：**只收全局单播**。
///
/// 只收 `2000::/3`（全球单播），再排除几段「不是公网地址」的：
///
/// * `2001:db8::/32` —— 文档示例段；
/// * `3fff::/20` —— 文档示例段；
/// * `2001::/32` —— Teredo（隧道地址）；
/// * `2002::/16` —— 6to4（隧道地址）；
/// * `2001:10::/28`、`2001:20::/28` —— ORCHID（不可路由）。
///
/// 链路本地（`fe80::/10`）、唯一本地（`fc00::/7`）、回环、未指定
/// 都不在 `2000::/3` 里，第一道关就挡住了。
pub fn is_usable_v6(ip: Ipv6Addr) -> bool {
    // 只收全球单播 `2000::/3`。
    if (ip.segments()[0] & 0xe000) != 0x2000 {
        return false;
    }
    let s = ip.segments();
    // `2001:db8::/32` 文档示例段。
    if s[0] == 0x2001 && s[1] == 0x0db8 {
        return false;
    }
    // `3fff::/20` 文档示例段。
    if (s[0] & 0xfff0) == 0x3ff0 {
        return false;
    }
    // `2001::/32` Teredo。
    if s[0] == 0x2001 && s[1] == 0x0000 {
        return false;
    }
    // `2002::/16` 6to4。
    if s[0] == 0x2002 {
        return false;
    }
    // `2001:10::/28` 与 `2001:20::/28` ORCHID。
    if s[0] == 0x2001 && (s[1] & 0xfff0) == 0x0010 {
        return false;
    }
    if s[0] == 0x2001 && (s[1] & 0xfff0) == 0x0020 {
        return false;
    }
    true
}

/// 地址是不是在虚拟网段里。
fn in_virtual_cidr(ip: Ipv4Addr) -> bool {
    let (net, bits) = VIRTUAL_CIDR;
    let mask = u32::MAX << (32 - bits as u32);
    (u32::from(ip) & mask) == (u32::from(net) & mask)
}

/// 本机「出网时真正在用的」那个 IPv6 地址。
///
/// 取法：建一个 UDP socket 连到某个全球单播地址，读它的本地地址。
/// `connect` 在 UDP 上只做路由查找，**不会发包**。
///
/// 为什么需要它：`if_addrs` 把所有网卡的地址都列出来（蜂窝、Wi-Fi、热点、
/// 临时地址……），但发出去的包只有一个源地址 —— 默认路由那侧的。
/// 候选列表是给对端挨个探的，谁排在前面谁先被探；
/// 把「真正在用的那个」排到最前，对端第一轮就能探到能用的地址，
/// 也不会因为候选数超上限（[`MAX_V6_CANDIDATES`]）把它挤掉。
///
/// 取不到（没有 IPv6 路由、或绑不上）就返回 `None`：不影响别的逻辑。
pub fn source_v6() -> Option<Ipv6Addr> {
    use std::net::UdpSocket;
    // 任意一个全球单播地址即可：这里只用来查路由。
    const TARGET: &str = "[240e::1]:53";
    let target: SocketAddr = TARGET.parse().ok()?;
    let sock = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).ok()?;
    sock.connect(target).ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V6(v6) if is_usable_v6(v6) => Some(v6),
        _ => None,
    }
}

/// 生成一个随机 id：`<角色>.<8 位十六进制>`。
///
/// 角色前缀让会合服务器只把不同角色的两端配对（同一房间可以有多对同时存在），
/// 后缀随机避免同角色重名互相顶掉。
pub fn random_id(role: &str) -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let suffix: u32 = rng.gen();
    format!("{role}.{suffix:08x}")
}

/// 生成一个随机房间号（服务端可见、但推不回房间密钥）。
pub fn random_room() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let bytes: [u8; 12] = rng.gen();
    hex::encode(bytes)
}

/// IPv4 与 IPv6 的判断辅助（本模块内多处要用）。
pub fn is_v4(addr: &SocketAddr) -> bool {
    addr.is_ipv4()
}

/// 仅用于测试：构造一个 IPv6 环回地址。
#[allow(dead_code)]
pub fn loopback_v6(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 排除不可用地址() {
        assert!(!is_usable(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(!is_usable(IpAddr::V4(Ipv4Addr::new(169, 254, 1, 1))));
        assert!(is_usable(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))));
        assert!(!is_usable(IpAddr::V6(Ipv6Addr::new(
            0xfe80, 0, 0, 0, 0, 0, 0, 1
        ))));
        assert!(is_usable(IpAddr::V6(Ipv6Addr::new(
            0x2400, 0, 0, 0, 0, 0, 0, 1
        ))));
    }

    #[test]
    fn 随机_id_带角色前缀() {
        let id = random_id("host");
        assert!(id.starts_with("host."));
        assert_ne!(id, random_id("host"));
    }

    #[test]
    fn ipv6_只收全局单播() {
        assert!(is_usable_v6("240e:1:2:3:4:5:6:7".parse().unwrap()));
        for bad in [
            "fe80::1",
            "fc00::1",
            "::1",
            "::",
            "2001:db8::1",
            "3fff::1",
            "2001::1",
            "2002::1",
            "2001:10::1",
            "2001:20::1",
            "::ffff:1.2.3.4",
        ] {
            assert!(!is_usable_v6(bad.parse().unwrap()), "{bad} 不该当候选");
        }
    }

    #[test]
    fn 两族的端口各归各的() {
        let ips = ["192.168.1.10", "240e::1", "240e::2"].map(|s| s.parse::<IpAddr>().unwrap());
        let c = Candidates::from_ips(ips, 40000, Some(41000));
        assert_eq!(
            c.hosts,
            vec![
                "192.168.1.10:40000".parse().unwrap(),
                "[240e::1]:41000".parse().unwrap(),
                "[240e::2]:41000".parse().unwrap(),
            ]
        );

        let ips = ["192.168.1.10", "240e::1", "240e::2"].map(|s| s.parse::<IpAddr>().unwrap());
        let c = Candidates::from_ips(ips, 40000, None);
        assert_eq!(
            c.hosts,
            vec!["192.168.1.10:40000".parse().unwrap()],
            "没有 IPv6 通道就不报 IPv6 候选"
        );
    }

    #[test]
    fn ipv6_候选最多四个() {
        let ips = (0..8u16).map(|i| IpAddr::V6(Ipv6Addr::new(0x240e, 1, 2, 3, 4, 5, 6, i)));
        let c = Candidates::from_ips(ips, 1, Some(2));
        assert_eq!(
            c.hosts.iter().filter(|a| a.is_ipv6()).count(),
            MAX_V6_CANDIDATES
        );
    }

    #[test]
    fn 出网在用的_ipv6_地址排最前() {
        // 候选顺序很重要：对端挨个探，排在最前的先探。
        let ips = [
            IpAddr::V6(Ipv6Addr::new(0x240e, 1, 1, 1, 1, 1, 1, 1)),
            IpAddr::V6(Ipv6Addr::new(0x240e, 2, 2, 2, 2, 2, 2, 2)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
        ];
        let mut c = Candidates::from_ips(ips, 40000, Some(41000));
        // 「出网在用的」是第二个地址
        c.promote_v6(Ipv6Addr::new(0x240e, 2, 2, 2, 2, 2, 2, 2));
        assert_eq!(
            c.hosts.iter().find(|a| a.is_ipv6()).unwrap(),
            &"[240e:2:2:2:2:2:2:2]:41000".parse::<SocketAddr>().unwrap(),
            "出网在用的 IPv6 地址要排到 IPv6 候选最前"
        );
    }

    #[test]
    fn 候选里没有那个地址就不动() {
        let ips = [IpAddr::V6(Ipv6Addr::new(0x240e, 1, 1, 1, 1, 1, 1, 1))];
        let mut c = Candidates::from_ips(ips, 40000, Some(41000));
        let before = c.hosts.clone();
        c.promote_v6(Ipv6Addr::new(0x240e, 9, 9, 9, 9, 9, 9, 9));
        assert_eq!(c.hosts, before, "候选里没有就不动");
    }
}

#[cfg(test)]
mod virtual_cidr_tests {
    use super::*;

    #[test]
    fn 虚拟网段的地址不当候选() {
        assert!(in_virtual_cidr(Ipv4Addr::new(100, 66, 0, 1)));
        assert!(in_virtual_cidr(Ipv4Addr::new(100, 66, 255, 254)));
        assert!(!in_virtual_cidr(Ipv4Addr::new(100, 65, 255, 255)));
        assert!(!in_virtual_cidr(Ipv4Addr::new(100, 67, 0, 1)));
        assert!(!in_virtual_cidr(Ipv4Addr::new(171, 36, 251, 86)));
    }

    #[test]
    fn 虚拟网段的地址不算可用() {
        assert!(!is_usable(IpAddr::V4(Ipv4Addr::new(100, 66, 0, 2))));
        assert!(is_usable(IpAddr::V4(Ipv4Addr::new(171, 36, 251, 86))));
    }
}
