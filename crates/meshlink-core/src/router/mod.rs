//! 系统路由与主机路由。
//!
//! meshlink 在每台机器上开一块虚拟网卡（TUN），虚拟 IP 网段是 `100.66.0.0/16`。
//! 网卡建好之后要做两件事：
//!
//! 1. 给虚拟网段加**一条**路由指向本网卡。
//!    只加这一条，**绝不碰默认路由**——改默认路由等于接管用户整机的出口，
//!    那是事故，不是功能。
//! 2. 给会合服务器、中继、每个对端的公网地址加 **/32 主机路由**，指向**物理网关**。
//!    这一步是为了让自己的 QUIC 不被代理型 TUN（Clash / sing-box 之类）截走：
//!    那些 TUN 会抢默认路由，我们打洞的探测包全从它们出去，对端一个都收不到。
//!
//! 这里的函数全是**同步**的：内部拉起系统的命令
//! （Windows 的 `route` / PowerShell，Linux 的 `ip`，macOS 的 `route` / `netstat`）。
//! 失败一律返回 [`Error::Other`]，并带上命令的 **stderr 原文**——运维靠这个排查。
//!
//! 全部需要管理员 / root 权限。
//!
//! **Android 例外**：安卓的路由由 `VpnService` 接管（虚拟网段的路由是
//! `MeshVpnService` 建 TUN 时用 `addRoute` 建的），应用也没有改系统路由表的权限。
//! 所以安卓上这些动作全是**空操作**——详见 [`unix`]。
//!
//! ```text
//!   physical_gateway()    物理默认网关（忽略虚拟网卡）
//!   physical_gateway_v6()  IPv6 的物理默认网关（没有就是 None）
//!   on_link_nets()        本机**直连**的网段（各网卡地址的前缀）
//!   add_host_route_v6()   加 /128 的 IPv6 主机路由
//!   add_host_route()      加 /32 主机路由
//!   remove_host_route()   删主机路由
//!   add_cidr_route()      给虚拟网段加一条路由（指向本网卡）
//!   remove_cidr_route()   删那条网段路由（退出时收拾干净）
//!   route_owner()         某个地址的选中路由落在哪块网卡上
//! ```
//!
//! ## 命令拼装单独放
//!
//! 拼命令的纯函数在 [`cmd`] 里（`windows_add_cidr_args` 那一组）：
//! 拼命令不碰系统，能拿固定样例单测；执行命令在 [`windows`] / [`unix`] 里。
//! 加和删的写法放在一起对着看——删错了最多删不掉，
//! 加错了系统里就多一条来路不明的路由。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::error::Result;
// `Error` 只被下面那几个「只在有实现的平台上编译」的辅助函数用到。
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos", test))]
use crate::error::Error;

#[cfg(not(target_os = "windows"))]
mod unix;
#[cfg(target_os = "windows")]
mod windows;

// 命令拼装的纯函数：只在有实现的平台上编译
// （安卓不碰系统路由，用不着拼 `ip route` 那套命令）。
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos", test))]
mod cmd;

/// 命中即视为「虚拟网卡」的网卡名关键词（不区分大小写）。
///
/// * `tun` / `tap` / `wintun` / `utun`：常见的隧道网卡（含 Wintun、utun、WireGuard 之类）。
/// * `meshlink`：**我们自己**那块虚拟网卡。
pub(crate) const VIRTUAL_KEYWORDS: &[&str] = &["tun", "tap", "wintun", "utun", "meshlink"];

/// 网卡名（别名）是否像虚拟网卡。
///
/// 用来判断「某个地址的选中路由是不是被代理 TUN 抢走了」
/// （比如虚拟网段 `100.66.0.0/16` 被别的 VPN 占了）。
pub fn is_virtual_adapter(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    VIRTUAL_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

/// 物理默认网关：忽略虚拟网卡（名字含 tun/tap/wintun/utun/meshlink 的）。
///
/// 拿的是**物理**出口：默认路由可能落在代理 TUN 上（它的网关在 `10.x` 这种
/// 代理自己的网段里），拿它当主机路由的下一跳，QUIC 照样被代理截走。
pub fn physical_gateway() -> Result<Ipv4Addr> {
    #[cfg(target_os = "windows")]
    {
        windows::physical_gateway()
    }
    #[cfg(not(target_os = "windows"))]
    {
        unix::physical_gateway()
    }
}

/// IPv6 的物理默认网关。
///
/// 和 IPv4 的差别：IPv6 的网关几乎总是**链路本地地址**（`fe80::/10`），
/// 所以**必须连网卡一起记** —— 只记地址没有用（路由要指明走哪块网卡）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V6Gateway {
    /// 网关地址（通常是 `fe80::/10` 里的链路本地地址）。
    pub addr: Ipv6Addr,
    /// 网卡：Windows 是 **ifindex 数字串**，Unix 是**设备名**。
    pub iface: String,
}

/// IPv6 的物理默认网关；**没有 IPv6 默认路由时是 `None`**（不是错误）。
///
/// 找不到就没法给对端的 IPv6 地址钉主机路由 —— 那就不钉，
/// IPv6 直连走系统默认路由（没有代理 TUN 抢路由时是对的）。
pub fn physical_gateway_v6() -> Result<Option<V6Gateway>> {
    #[cfg(target_os = "windows")]
    {
        windows::physical_gateway_v6()
    }
    #[cfg(not(target_os = "windows"))]
    {
        unix::physical_gateway_v6()
    }
}

/// 本机**直连**的网段（每个网卡地址的前缀）。
///
/// **为什么要知道它**：主机路由是把「某个地址钉到物理网关」的。
/// 但**直连网段里的地址本来就不该绕网关** —— 同网段的设备之间
/// 走网卡直连才是对的，钉到网关等于让路由器做 hairpin
/// （很多家用路由器根本不做，表现是「同一网段的两台机器连不上，只能走中继」）。
///
/// 网段按**网卡地址的前缀长度**算（`ip -j addr show` 里的 `prefixlen`）：
/// `192.168.8.124/24` → `192.168.8.0/24`；`240e::…/64` → `240e::/64`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnLinkNet {
    /// 网段地址（主机位可能不为 0，判断时按掩码比）。
    pub addr: IpAddr,
    /// 前缀长度。
    pub prefix: u8,
}

impl OnLinkNet {
    /// 这个地址是不是落在这个网段里。
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = v4_mask(self.prefix);
                (u32::from(net) & mask) == (u32::from(ip) & mask)
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = v6_mask(self.prefix);
                (u128::from(net) & mask) == (u128::from(ip) & mask)
            }
            // 两族不同：不在一个网段里。
            _ => false,
        }
    }
}

/// IPv4 的掩码（按前缀长度）。
fn v4_mask(prefix: u8) -> u32 {
    match prefix {
        0 => 0,
        p if p >= 32 => u32::MAX,
        p => u32::MAX << (32 - p),
    }
}

/// IPv6 的掩码（按前缀长度）。
fn v6_mask(prefix: u8) -> u128 {
    match prefix {
        0 => 0,
        p if p >= 128 => u128::MAX,
        p => u128::MAX << (128 - p),
    }
}

/// 本机**直连**的网段（两族）。
///
/// **目前只有 Linux 实现了**（`ip -j addr show`）；其它平台返回空列表，
/// 也就是「照旧全都钉到物理网关」—— 行为不变，但同网段直连的问题还在。
pub fn on_link_nets() -> Result<Vec<OnLinkNet>> {
    #[cfg(target_os = "linux")]
    {
        unix::on_link_nets()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(Vec::new())
    }
}

/// 地址是不是落在本机某个直连网段里（纯函数，便于单测）。
pub fn ip_in_on_link(ip: IpAddr, nets: &[OnLinkNet]) -> bool {
    nets.iter().any(|net| net.contains(ip))
}

/// 加一条 IPv6 `/128` 主机路由：`ip -> gw`。
///
/// 用来把「对端的公网 IPv6 地址」钉死在**物理网关**上 ——
/// 代理型 TUN 会抢 IPv6 的默认路由，不钉的话 IPv6 探测包全从它出去。
pub fn add_host_route_v6(ip: Ipv6Addr, gw: &V6Gateway) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::add_host_route_v6(ip, gw)
    }
    #[cfg(not(target_os = "windows"))]
    {
        unix::add_host_route_v6(ip, gw)
    }
}

/// 删掉一条 IPv6 主机路由。
pub fn remove_host_route_v6(ip: Ipv6Addr, gw: &V6Gateway) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::remove_host_route_v6(ip, gw)
    }
    #[cfg(not(target_os = "windows"))]
    {
        unix::remove_host_route_v6(ip, gw)
    }
}

/// 加一条 `/32` 主机路由：`ip -> gw`。
///
/// 用来把「会合服务器 / 中继 / 对端公网地址」钉死在物理网关上。
pub fn add_host_route(ip: IpAddr, gw: Ipv4Addr) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::add_host_route(ip, gw)
    }
    #[cfg(not(target_os = "windows"))]
    {
        unix::add_host_route(ip, gw)
    }
}

/// 删掉一条主机路由。
pub fn remove_host_route(ip: IpAddr) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::remove_host_route(ip)
    }
    #[cfg(not(target_os = "windows"))]
    {
        unix::remove_host_route(ip)
    }
}

/// 给虚拟网段加一条路由（指向本网卡）。
///
/// * Windows：`iface` 传 **ifindex 数字串**（如 `"12"`）。
/// * Unix：`iface` 传**设备名**（如 `"meshlink0"`）。
///
/// 只加这一条，不碰默认路由。
pub fn add_cidr_route(cidr: (Ipv4Addr, u8), iface: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::add_cidr_route(cidr, iface)
    }
    #[cfg(not(target_os = "windows"))]
    {
        unix::add_cidr_route(cidr, iface)
    }
}

/// 删掉虚拟网段那条路由（[`add_cidr_route`] 加的那条）。
///
/// 守护进程退出 / 换房间时调它：不然 `100.66.0.0/16` 会一直指向一块
/// 已经不存在的网卡，下次装上就冲突。
///
/// * Windows：`iface` 传 **ifindex 数字串**（如 `"12"`）。
/// * Unix：`iface` 传**设备名**（如 `"meshlink0"`）。
///
/// **幂等**：这条路由本来就不在时按成功算（不报错）——
/// 退出时删一次、装上再删一次是常事，报错只会刷日志。
/// 别的错照旧带出去，**stderr 原文**在里面，运维靠这个排查。
pub fn remove_cidr_route(cidr: (Ipv4Addr, u8), iface: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::remove_cidr_route(cidr, iface)
    }
    #[cfg(not(target_os = "windows"))]
    {
        unix::remove_cidr_route(cidr, iface)
    }
}

/// 发往 `ip` 的**选中路由**落在哪块网卡上（网卡别名）。
///
/// 查不到返回 `None`。
///
/// 用途：查 `100.66.x.x` 的选中路由落在谁身上——
/// 落在虚拟网卡上，说明这块虚拟网段被别的 VPN / 代理 TUN 占了。
pub fn route_owner(ip: Ipv4Addr) -> Result<Option<String>> {
    #[cfg(target_os = "windows")]
    {
        windows::route_owner(ip)
    }
    #[cfg(not(target_os = "windows"))]
    {
        unix::route_owner(ip)
    }
}

/// 跑一条命令；失败时把 **stderr 原文**带回来。
///
/// 错误信息里带上完整命令行和 stderr：运维拿到这条信息就能直接复现，
/// 不用再去猜「到底哪条命令失败了」。
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos", test))]
pub(crate) fn run_cmd(cmd: &str, args: &[&str]) -> Result<String> {
    let out = std::process::Command::new(cmd)
        .args(args)
        .output()
        .map_err(|e| Error::Other(format!("执行 `{cmd} {}` 失败：{e}", args.join(" "))))?;

    if !out.status.success() {
        // route.exe 之类的工具有的把错误写 stdout、有的写 stderr，两个都带上。
        return Err(Error::Other(format!(
            "`{cmd} {}` 失败（{}）：\n{}\n{}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim(),
            String::from_utf8_lossy(&out.stdout).trim(),
        )));
    }

    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// IPv6 目前不支持（主机路由只对 IPv4 做）。
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos", test))]
pub(crate) fn need_v4(ip: IpAddr) -> Result<Ipv4Addr> {
    match ip {
        IpAddr::V4(v4) => Ok(v4),
        IpAddr::V6(v6) => Err(Error::Other(format!("暂不支持 IPv6 的路由操作：{v6}"))),
    }
}

/// 删路由的失败归一化：**这条路由本来就不在** → 按成功算（幂等）。
///
/// 别的错原样带出去（stderr 原文在里面）。
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos", test))]
pub(crate) fn missing_route_is_ok(err: Error) -> Result<()> {
    if cmd::is_missing_route(&err.to_string()) {
        tracing::debug!("这条路由本来就不在，删路由按成功算：{err}");
        Ok(())
    } else {
        Err(err)
    }
}

/// 加路由的失败归一化：**这条路由已经在** → 按成功算（幂等）。
///
/// 目标状态是「这几条路由在」，不是「这几条路由是这一轮刚加的」。
/// 撞上「对象已存在」说明目标状态已经达成，不该当错。
///
/// **只有 Windows 的 `route add` 会撞上这个** —— 非 Windows 上不编译它
/// （不然就是没人调用的死代码）。
#[cfg(target_os = "windows")]
pub(crate) fn existing_route_is_ok(err: Error) -> Result<()> {
    if cmd::is_existing_route(&err.to_string()) {
        tracing::debug!("这条路由已经在，加路由按成功算：{err}");
        Ok(())
    } else {
        Err(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 直连网段的判断：同网段算命中，别的网段不算。
    #[test]
    fn 直连网段的判断() {
        let nets = vec![
            OnLinkNet {
                addr: "192.168.8.0".parse().unwrap(),
                prefix: 24,
            },
            OnLinkNet {
                addr: "2001:db8:1:2::".parse().unwrap(),
                prefix: 64,
            },
        ];
        // 同网段 → 命中（不该被钉到网关）
        assert!(ip_in_on_link("192.168.8.100".parse().unwrap(), &nets));
        assert!(ip_in_on_link("2001:db8:1:2:9c7::1".parse().unwrap(), &nets));
        // 别的网段 → 不命中（照旧要钉到网关）
        assert!(!ip_in_on_link("192.168.1.20".parse().unwrap(), &nets));
        assert!(!ip_in_on_link("2001:db8:1:3::1".parse().unwrap(), &nets));
        // 两族不通用
        assert!(!ip_in_on_link("192.168.8.100".parse().unwrap(), &nets[1..]));
    }

    /// 掩码按前缀长度算（/0、/24、/32、/64、/128）。
    #[test]
    fn 掩码按前缀长度算() {
        assert_eq!(v4_mask(0), 0);
        assert_eq!(v4_mask(24), 0xffffff00);
        assert_eq!(v4_mask(32), u32::MAX);
        assert_eq!(v4_mask(40), u32::MAX);
        assert_eq!(v6_mask(0), 0);
        assert_eq!(v6_mask(64), u128::MAX << 64);
        assert_eq!(v6_mask(128), u128::MAX);
    }

    #[test]
    fn 虚拟网卡识别() {
        assert!(is_virtual_adapter("meshlink"));
        assert!(is_virtual_adapter("Wintun Userspace Tunnel"));
        assert!(is_virtual_adapter("utun3"));
        assert!(is_virtual_adapter("TAP-Windows Adapter V9"));
        assert!(!is_virtual_adapter("以太网"));
        assert!(!is_virtual_adapter("WLAN"));
        assert!(!is_virtual_adapter("Intel(R) Wi-Fi 6E AX211 160MHz"));
    }

    #[test]
    fn ipv6_主机路由被挡下来() {
        let err = need_v4(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)).unwrap_err();
        assert!(err.to_string().contains("IPv6"));
    }

    /// 路由本来就不在 → 删路由按成功算（幂等）。
    #[test]
    fn 路由不在时删路由算成功() {
        let err = Error::Other(
            "`route delete 100.66.0.0 mask 255.255.0.0 12` 失败：\nThe route was not found in the route table."
                .to_string(),
        );
        assert!(missing_route_is_ok(err).is_ok());
    }

    /// 别的错不能被吞掉（要带原文出去）。
    #[test]
    fn 别的错照旧报出去() {
        let err = Error::Other("需要管理员权限。".to_string());
        let err = missing_route_is_ok(err).expect_err("别的错不能吞");
        assert!(err.to_string().contains("管理员"));
    }
}
