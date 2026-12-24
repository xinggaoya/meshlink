//! Unix 实现（Linux / macOS / Android）。
//!
//! * Linux：`ip route show default` / `ip route add|del` / `ip route get`。
//! * macOS：`route -n get default` / `route -n add -host` / `route -n get`。
//! * Android：**不碰系统路由** —— 安卓的路由由 `VpnService` 接管
//!   （虚拟网段 `100.66.0.0/16` 是 `MeshVpnService` 用 `addRoute` 建的），
//!   应用也没有改系统路由表的权限。所以这里的动作全是**空操作**。
//!
//! 全部需要 root 权限（Android 除外：它什么都不做）。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::error::{Error, Result};

// 下面这些只有 Linux / macOS 的实现用得到；Android 走空实现，用不到。
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::router::cmd;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::router::{is_virtual_adapter, missing_route_is_ok, need_v4, run_cmd};

/// 当前平台没实现时的报错（只有 BSD 之类才会走到）。
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android")))]
fn unsupported(what: &str) -> Error {
    Error::Other(format!("当前平台暂不支持 {what}（只实现了 Linux / macOS）"))
}

/// 物理默认网关：忽略虚拟网卡（名字含 tun/tap/wintun/utun 的）。
pub(super) fn physical_gateway() -> Result<Ipv4Addr> {
    #[cfg(target_os = "linux")]
    {
        linux::physical_gateway()
    }
    #[cfg(target_os = "macos")]
    {
        macos::physical_gateway()
    }
    #[cfg(target_os = "android")]
    {
        android::physical_gateway()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android")))]
    {
        Err(unsupported("查物理网关"))
    }
}

/// IPv6 的物理默认网关；没有 IPv6 默认路由时是 `None`。
pub(super) fn physical_gateway_v6() -> Result<Option<crate::router::V6Gateway>> {
    #[cfg(target_os = "macos")]
    {
        let out = match std::process::Command::new("route")
            .args(["-n", "get", "-inet6", "default"])
            .output()
        {
            Ok(out) => out,
            Err(err) => {
                tracing::debug!("跑 `route -n get -inet6 default` 失败：{err}");
                return Ok(None);
            }
        };
        if !out.status.success() {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let gateway = cmd::parse_v6_gateway_macos(&text);
        if gateway.is_none() {
            tracing::debug!("没有 IPv6 默认路由（输出：{text}）");
        }
        Ok(gateway)
    }
    #[cfg(target_os = "android")]
    {
        // 安卓的 TUN 只管 IPv4，没有 IPv6 主机路由要钉（见 docs/HANDOFF.md §1.2）。
        android::physical_gateway_v6()
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "android")))]
    {
        let out = match std::process::Command::new("ip")
            .args(["-6", "route", "show", "default"])
            .output()
        {
            Ok(out) => out,
            Err(err) => {
                tracing::debug!("跑 `ip -6 route show default` 失败：{err}");
                return Ok(None);
            }
        };
        if !out.status.success() {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let gateway = cmd::parse_v6_gateway_linux(&text);
        if gateway.is_none() {
            tracing::debug!("没有 IPv6 默认路由（输出：{text}）");
        }
        Ok(gateway)
    }
}

/// 加一条 IPv6 `/128` 主机路由。
pub(super) fn add_host_route_v6(ip: Ipv6Addr, gw: &crate::router::V6Gateway) -> Result<()> {
    #[cfg(target_os = "android")]
    {
        // 安卓不做系统路由：空操作。
        android::add_host_route_v6(ip, gw)
    }
    #[cfg(not(target_os = "android"))]
    {
        // **程序名要自己写**：`cmd::linux_add_host_route_v6_args` 的第一个元素
        // 是 `-6`（`ip` 的参数），不是可执行文件名。
        // 之前写成 `run_cmd(argv[0], &argv[1..])` —— 那等于去执行一个叫 `-6` 的程序，
        // 永远 ENOENT：**IPv6 的 /128 主机路由一条都没加上过**，
        // 而且每轮都失败一次（日志里刷屏）。
        #[cfg(target_os = "macos")]
        let (program, args) = (
            "route",
            cmd::macos_add_host_route_v6_args(ip, gw, &gw.iface),
        );
        #[cfg(not(target_os = "macos"))]
        let (program, args) = ("ip", cmd::linux_add_host_route_v6_args(ip, gw, &gw.iface));
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        run_cmd(program, &argv)?;
        Ok(())
    }
}

/// 删掉一条 IPv6 `/128` 主机路由。
pub(super) fn remove_host_route_v6(ip: Ipv6Addr, gw: &crate::router::V6Gateway) -> Result<()> {
    #[cfg(target_os = "android")]
    {
        // 安卓不做系统路由：空操作。
        android::remove_host_route_v6(ip, gw)
    }
    #[cfg(not(target_os = "android"))]
    {
        // 程序名自己写（见上面 `add_host_route_v6` 的说明）。
        #[cfg(target_os = "macos")]
        let (program, args) = (
            "route",
            cmd::macos_delete_host_route_v6_args(ip, gw, &gw.iface),
        );
        #[cfg(not(target_os = "macos"))]
        let (program, args) = (
            "ip",
            cmd::linux_delete_host_route_v6_args(ip, gw, &gw.iface),
        );
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        run_cmd(program, &argv)?;
        Ok(())
    }
}

/// 本机**直连**的网段（Linux：靠 `ip -j addr show`）。
///
/// 解析在 [`cmd::parse_on_link_nets`]（纯函数，能单测）。
#[cfg(target_os = "linux")]
pub(super) fn on_link_nets() -> Result<Vec<crate::router::OnLinkNet>> {
    let out = std::process::Command::new("ip")
        .args(["-j", "addr", "show"])
        .output()
        .map_err(|err| Error::Other(format!("跑 `ip -j addr show` 失败：{err}")))?;
    if !out.status.success() {
        return Err(Error::Other(format!(
            "`ip -j addr show` 失败（{}）：{}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    Ok(cmd::parse_on_link_nets(&text))
}

/// 加一条 `/32` 主机路由。
pub(super) fn add_host_route(ip: IpAddr, gw: Ipv4Addr) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::add_host_route(ip, gw)
    }
    #[cfg(target_os = "macos")]
    {
        macos::add_host_route(ip, gw)
    }
    #[cfg(target_os = "android")]
    {
        android::add_host_route(ip, gw)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android")))]
    {
        let _ = (ip, gw);
        Err(unsupported("加主机路由"))
    }
}

/// 删掉一条主机路由。
pub(super) fn remove_host_route(ip: IpAddr) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::remove_host_route(ip)
    }
    #[cfg(target_os = "macos")]
    {
        macos::remove_host_route(ip)
    }
    #[cfg(target_os = "android")]
    {
        android::remove_host_route(ip)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android")))]
    {
        let _ = ip;
        Err(unsupported("删主机路由"))
    }
}

/// 给虚拟网段加一条路由（指向本网卡）。`iface` 传**设备名**（如 `meshlink0`）。
pub(super) fn add_cidr_route(cidr: (Ipv4Addr, u8), iface: &str) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::add_cidr_route(cidr, iface)
    }
    #[cfg(target_os = "macos")]
    {
        macos::add_cidr_route(cidr, iface)
    }
    #[cfg(target_os = "android")]
    {
        android::add_cidr_route(cidr, iface)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android")))]
    {
        let _ = (cidr, iface);
        Err(unsupported("加网段路由"))
    }
}

/// 删掉虚拟网段那条路由。`iface` 传**设备名**（如 `meshlink0`）。
///
/// **幂等**：这条路由本来就不在时按成功算（不报错）。
pub(super) fn remove_cidr_route(cidr: (Ipv4Addr, u8), iface: &str) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::remove_cidr_route(cidr, iface)
    }
    #[cfg(target_os = "macos")]
    {
        macos::remove_cidr_route(cidr, iface)
    }
    #[cfg(target_os = "android")]
    {
        android::remove_cidr_route(cidr, iface)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android")))]
    {
        let _ = (cidr, iface);
        Err(unsupported("删网段路由"))
    }
}

/// 发往 `ip` 的选中路由落在哪块网卡上（设备名 / 别名）。
pub(super) fn route_owner(ip: Ipv4Addr) -> Result<Option<String>> {
    #[cfg(target_os = "linux")]
    {
        linux::route_owner(ip)
    }
    #[cfg(target_os = "macos")]
    {
        macos::route_owner(ip)
    }
    #[cfg(target_os = "android")]
    {
        android::route_owner(ip)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android")))]
    {
        let _ = ip;
        Err(unsupported("查路由归属"))
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    /// 物理默认网关。
    ///
    /// `ip route show default` 一行一条，形如
    /// `default via 192.168.1.1 dev eth0 proto dhcp src 192.168.0.138 metric 100`。
    pub(super) fn physical_gateway() -> Result<Ipv4Addr> {
        let out = run_cmd("ip", &["route", "show", "default"])?;
        for line in out.lines() {
            let Some(gw) = token_after(line, "via") else {
                continue;
            };
            let Some(dev) = token_after(line, "dev") else {
                continue;
            };
            if is_virtual_adapter(dev) {
                continue;
            }
            if let Ok(ip) = gw.parse::<Ipv4Addr>() {
                return Ok(ip);
            }
        }
        Err(Error::Other(
            "找不到物理默认网关：ip route show default 里没有非虚拟网卡的条目".to_string(),
        ))
    }

    /// 加一条 `/32` 主机路由：`ip route add <ip>/32 via <gw> dev <iface>`。
    pub(super) fn add_host_route(ip: IpAddr, gw: Ipv4Addr) -> Result<()> {
        let v4 = need_v4(ip)?;
        let dev = device_for_gateway(gw)?;
        run_cmd(
            "ip",
            &[
                "route",
                "add",
                &host_cidr(v4),
                "via",
                &gw.to_string(),
                "dev",
                &dev,
            ],
        )?;
        Ok(())
    }

    /// 删掉一条主机路由：`ip route del <ip>/32`。
    pub(super) fn remove_host_route(ip: IpAddr) -> Result<()> {
        let v4 = need_v4(ip)?;
        run_cmd("ip", &["route", "del", &host_cidr(v4)])?;
        Ok(())
    }

    /// 给虚拟网段加一条路由：`ip route add <net>/<prefix> dev <iface>`。
    pub(super) fn add_cidr_route(cidr: (Ipv4Addr, u8), iface: &str) -> Result<()> {
        let args = cmd::linux_add_cidr_args(cidr, iface);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        run_cmd("ip", &argv)?;
        Ok(())
    }

    /// 删掉虚拟网段那条路由：`ip route del <net>/<prefix> dev <iface>`。
    ///
    /// **幂等**：这条路由本来就不在时按成功算（不报错）。
    pub(super) fn remove_cidr_route(cidr: (Ipv4Addr, u8), iface: &str) -> Result<()> {
        let args = cmd::linux_delete_cidr_args(cidr, iface);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        match run_cmd("ip", &argv) {
            Ok(_) => Ok(()),
            Err(e) => missing_route_is_ok(e),
        }
    }

    /// 选中路由落在哪块网卡上：`ip route get <ip>` 里的 `dev`。
    pub(super) fn route_owner(ip: Ipv4Addr) -> Result<Option<String>> {
        let out = run_cmd("ip", &["route", "get", &ip.to_string()])?;
        Ok(token_after(&out, "dev").map(|dev| dev.to_string()))
    }

    /// 网关对应的网卡名。
    ///
    /// 先在 `ip route show default` 里找 `via <gw>` 的那条（它就是物理出口那一条）；
    /// 找不到再问内核 `ip route get <gw>`。
    fn device_for_gateway(gw: Ipv4Addr) -> Result<String> {
        let out = run_cmd("ip", &["route", "show", "default"])?;
        for line in out.lines() {
            let Some(via) = token_after(line, "via") else {
                continue;
            };
            if via.parse::<Ipv4Addr>().ok() != Some(gw) {
                continue;
            }
            if let Some(dev) = token_after(line, "dev") {
                return Ok(dev.to_string());
            }
        }

        let out = run_cmd("ip", &["route", "get", &gw.to_string()])?;
        if let Some(dev) = token_after(&out, "dev") {
            return Ok(dev.to_string());
        }

        Err(Error::Other(format!(
            "找不到网关 {gw} 对应的网卡：ip route show default 里没有 via {gw} 的条目"
        )))
    }

    /// 取某个关键字后面的那个 token。
    ///
    /// `ip route` 的行是 `default via 192.168.1.1 dev eth0 proto dhcp metric 100` 这种，
    /// 按关键字取下一个 token 就够用了。
    fn token_after<'a>(line: &'a str, key: &str) -> Option<&'a str> {
        let mut it = line.split_whitespace();
        while let Some(tok) = it.next() {
            if tok == key {
                return it.next();
            }
        }
        None
    }

    /// IPv4 → `a.b.c.d/32` 形式的网段串。
    fn host_cidr(ip: Ipv4Addr) -> String {
        format!("{ip}/32")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn token_after_reads_keyword() {
            let line = "default via 192.168.1.1 dev eth0 proto dhcp src 192.168.0.138 metric 100";
            assert_eq!(token_after(line, "via"), Some("192.168.1.1"));
            assert_eq!(token_after(line, "dev"), Some("eth0"));
            assert_eq!(token_after(line, "src"), Some("192.168.0.138"));
            assert_eq!(token_after(line, "nope"), None);
        }

        #[test]
        fn 主机路由写法是三十二位掩码() {
            assert_eq!(host_cidr(Ipv4Addr::new(10, 250, 0, 1)), "10.250.0.1/32");
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;

    /// 物理默认网关。
    ///
    /// `route -n get default` 的输出里有 `gateway:` 和 `interface:`；
    /// 默认路由落在 utun（VPN）上时，去 `netstat -rn` 里找一条物理网卡的。
    pub(super) fn physical_gateway() -> Result<Ipv4Addr> {
        let out = run_cmd("route", &["-n", "get", "default"])?;
        let gw = field(&out, "gateway:").and_then(|v| v.parse::<Ipv4Addr>().ok());
        let iface = field(&out, "interface:").map(|v| v.to_string());
        if let (Some(gw), Some(iface)) = (gw, iface) {
            if !is_virtual_adapter(&iface) {
                return Ok(gw);
            }
        }

        if let Some(gw) = default_from_netstat() {
            return Ok(gw);
        }

        Err(Error::Other(
            "找不到物理默认网关：route -n get default 的接口是虚拟网卡，netstat 里也没有物理默认路由"
                .to_string(),
        ))
    }

    /// 加一条 `/32` 主机路由：`route -n add -host <ip> <gw>`。
    pub(super) fn add_host_route(ip: IpAddr, gw: Ipv4Addr) -> Result<()> {
        let v4 = need_v4(ip)?;
        run_cmd(
            "route",
            &["-n", "add", "-host", &v4.to_string(), &gw.to_string()],
        )?;
        Ok(())
    }

    /// 删掉一条主机路由：`route -n delete -host <ip>`。
    pub(super) fn remove_host_route(ip: IpAddr) -> Result<()> {
        let v4 = need_v4(ip)?;
        run_cmd("route", &["-n", "delete", "-host", &v4.to_string()])?;
        Ok(())
    }

    /// 给虚拟网段加一条路由：`route -n add -net <net>/<prefix> -interface <iface>`。
    pub(super) fn add_cidr_route(cidr: (Ipv4Addr, u8), iface: &str) -> Result<()> {
        let args = cmd::macos_add_cidr_args(cidr, iface);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        run_cmd("route", &argv)?;
        Ok(())
    }

    /// 删掉虚拟网段那条路由：`route -n delete -net <net>/<prefix> -interface <iface>`。
    ///
    /// **幂等**：这条路由本来就不在时按成功算（不报错）。
    pub(super) fn remove_cidr_route(cidr: (Ipv4Addr, u8), iface: &str) -> Result<()> {
        let args = cmd::macos_delete_cidr_args(cidr, iface);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        match run_cmd("route", &argv) {
            Ok(_) => Ok(()),
            Err(e) => missing_route_is_ok(e),
        }
    }

    /// 选中路由落在哪块网卡上：`route -n get <ip>` 里的 `interface:`。
    pub(super) fn route_owner(ip: Ipv4Addr) -> Result<Option<String>> {
        let out = run_cmd("route", &["-n", "get", &ip.to_string()])?;
        Ok(field(&out, "interface:").map(|v| v.to_string()))
    }

    /// `netstat -rn -f inet` 里找一条走物理网卡的默认路由。
    fn default_from_netstat() -> Option<Ipv4Addr> {
        let out = run_cmd("netstat", &["-rn", "-f", "inet"]).ok()?;
        for line in out.lines() {
            let mut it = line.split_whitespace();
            let dest = it.next()?;
            let gw = it.next()?;
            if dest != "default" {
                continue;
            }
            let Some(iface) = it.last() else {
                continue;
            };
            if is_virtual_adapter(iface) {
                continue;
            }
            if let Ok(ip) = gw.parse::<Ipv4Addr>() {
                return Some(ip);
            }
        }
        None
    }

    /// 取 `前缀: 值` 这种行里的值（macOS 的 `route -n get` 输出）。
    fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
        text.lines()
            .find_map(|line| line.trim().strip_prefix(key))
            .map(|v| v.trim())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn field_reads_macos_route_output() {
            let text = "\
   route to: 1.1.1.1
destination: 1.1.1.1
       mask: 255.255.255.255
    gateway: 192.168.1.1
  interface: en0
";
            assert_eq!(field(text, "gateway:"), Some("192.168.1.1"));
            assert_eq!(field(text, "interface:"), Some("en0"));
            assert_eq!(field(text, "nope:"), None);
        }
    }
}

/// Android：**不碰系统路由**。
///
/// 安卓的路由由 `VpnService` 接管：虚拟网段 `100.66.0.0/16` 是
/// `MeshVpnService` 建 TUN 时用 `addRoute` 指向 TUN 的，
/// 应用也没有改系统路由表的权限（改不了就是改不了，不是没配好）。
///
/// 所以这里的动作全是**空操作**：加删路由一律按成功算，
/// 免得上层把「安卓没这个概念」当成真故障往上报。
#[cfg(target_os = "android")]
mod android {
    use super::*;

    /// 物理默认网关：安卓没有这个概念（出口是移动网络，VpnService 自己知道）→ 报错。
    pub(super) fn physical_gateway() -> Result<Ipv4Addr> {
        Err(Error::Other(
            "安卓上没有「物理网关」这回事：系统路由由 VpnService 接管".to_string(),
        ))
    }

    /// IPv6 的物理默认网关：安卓的 TUN 只管 IPv4 → 没有。
    pub(super) fn physical_gateway_v6() -> Result<Option<crate::router::V6Gateway>> {
        Ok(None)
    }

    /// 加 IPv6 主机路由：空操作。
    pub(super) fn add_host_route_v6(ip: Ipv6Addr, gw: &crate::router::V6Gateway) -> Result<()> {
        let _ = (ip, gw);
        Ok(())
    }

    /// 删 IPv6 主机路由：空操作。
    pub(super) fn remove_host_route_v6(ip: Ipv6Addr, gw: &crate::router::V6Gateway) -> Result<()> {
        let _ = (ip, gw);
        Ok(())
    }

    /// 加主机路由：空操作。
    pub(super) fn add_host_route(ip: IpAddr, gw: Ipv4Addr) -> Result<()> {
        let _ = (ip, gw);
        Ok(())
    }

    /// 删主机路由：空操作。
    pub(super) fn remove_host_route(ip: IpAddr) -> Result<()> {
        let _ = ip;
        Ok(())
    }

    /// 加虚拟网段路由：空操作（VpnService 建 TUN 时已经建好了）。
    pub(super) fn add_cidr_route(cidr: (Ipv4Addr, u8), iface: &str) -> Result<()> {
        let _ = (cidr, iface);
        Ok(())
    }

    /// 删虚拟网段路由：空操作。
    pub(super) fn remove_cidr_route(cidr: (Ipv4Addr, u8), iface: &str) -> Result<()> {
        let _ = (cidr, iface);
        Ok(())
    }

    /// 查路由归属：安卓没有 `/32` 主机路由的概念 → 查不到。
    pub(super) fn route_owner(ip: Ipv4Addr) -> Result<Option<String>> {
        let _ = ip;
        Ok(None)
    }
}
