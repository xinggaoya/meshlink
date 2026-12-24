//! 命令拼装（纯函数）与「这条路由本来就不在」的判断。
//!
//! **拼命令和跑命令分开**：拼装是纯函数（不碰系统），能拿固定样例单测；
//! 执行那一半在 [`crate::router::windows`] / [`crate::router::unix`] 里。
//!
//! ## 加和删必须对称
//!
//! 删的写法错了，最多删不掉（路由留在系统里，下次装会冲突）；
//! 加的写法错了，系统里就多一条来路不明的路由。所以两种写法放在一起，
//! 单测里对着看：网段、掩码、接口三处必须一模一样。
//!
//! | 平台 | 加 | 删 |
//! |---|---|---|
//! | Windows | `route add <net> mask <mask> <ifindex> metric 1` | `route delete <net> mask <mask> <ifindex>` |
//! | Linux | `ip route add <net>/<prefix> dev <iface>` | `ip route del <net>/<prefix> dev <iface>` |
//! | macOS | `route -n add -net <net>/<prefix> -interface <iface>` | `route -n delete -net <net>/<prefix> -interface <iface>` |
//!
//! `iface` 的含义各平台不同（和 [`crate::router::add_cidr_route`] 一样）：
//! Windows 传 **ifindex 数字串**，Unix 传**设备名**。

use std::net::{Ipv4Addr, Ipv6Addr};

use super::V6Gateway;

/// 前缀长度 → 子网掩码。
///
/// 只在 Windows（`route.exe` 认掩码不认前缀）和单测里用得到。
#[cfg(any(target_os = "windows", test))]
pub(crate) fn prefix_to_mask(prefix: u8) -> Ipv4Addr {
    let prefix = prefix.min(32);
    let bits = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    Ipv4Addr::from(bits)
}

/// 网段串：`100.66.0.0/16`。
///
/// 只有 Linux / macOS 那边用得到（Windows 是「网段 + 掩码」两截，
/// Android 不碰系统路由，用不着）。
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn cidr_str(cidr: (Ipv4Addr, u8)) -> String {
    let (net, prefix) = cidr;
    format!("{net}/{prefix}")
}

// ── Windows ──────────────────────────────────────────────────────────────

/// Windows：加一条网段路由的命令参数。
///
/// `route add <net> mask <mask> <ifindex> metric 1`
#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_add_cidr_args(cidr: (Ipv4Addr, u8), iface: &str) -> Vec<String> {
    let (net, prefix) = cidr;
    vec![
        "add".to_string(),
        net.to_string(),
        "mask".to_string(),
        prefix_to_mask(prefix).to_string(),
        iface.to_string(),
        "metric".to_string(),
        "1".to_string(),
    ]
}

/// Windows：删一条网段路由的命令参数。
///
/// `route delete <net> mask <mask> <ifindex>`
#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_delete_cidr_args(cidr: (Ipv4Addr, u8), iface: &str) -> Vec<String> {
    let (net, prefix) = cidr;
    vec![
        "delete".to_string(),
        net.to_string(),
        "mask".to_string(),
        prefix_to_mask(prefix).to_string(),
        iface.to_string(),
    ]
}

// ── Linux ────────────────────────────────────────────────────────────────

/// Linux：加一条网段路由的命令参数。
///
/// `ip route add <net>/<prefix> dev <iface>`
#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_add_cidr_args(cidr: (Ipv4Addr, u8), iface: &str) -> Vec<String> {
    vec![
        "route".to_string(),
        "add".to_string(),
        cidr_str(cidr),
        "dev".to_string(),
        iface.to_string(),
    ]
}

/// Linux：删一条网段路由的命令参数。
///
/// `ip route del <net>/<prefix> dev <iface>`
#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_delete_cidr_args(cidr: (Ipv4Addr, u8), iface: &str) -> Vec<String> {
    vec![
        "route".to_string(),
        "del".to_string(),
        cidr_str(cidr),
        "dev".to_string(),
        iface.to_string(),
    ]
}

// ── macOS ────────────────────────────────────────────────────────────────

/// macOS：加一条网段路由的命令参数。
///
/// `route -n add -net <net>/<prefix> -interface <iface>`
#[cfg(any(target_os = "macos", test))]
pub(crate) fn macos_add_cidr_args(cidr: (Ipv4Addr, u8), iface: &str) -> Vec<String> {
    vec![
        "-n".to_string(),
        "add".to_string(),
        "-net".to_string(),
        cidr_str(cidr),
        "-interface".to_string(),
        iface.to_string(),
    ]
}

/// macOS：删一条网段路由的命令参数。
///
/// `route -n delete -net <net>/<prefix> -interface <iface>`
#[cfg(any(target_os = "macos", test))]
pub(crate) fn macos_delete_cidr_args(cidr: (Ipv4Addr, u8), iface: &str) -> Vec<String> {
    vec![
        "-n".to_string(),
        "delete".to_string(),
        "-net".to_string(),
        cidr_str(cidr),
        "-interface".to_string(),
        iface.to_string(),
    ]
}

// ── IPv6 主机路由 ────────────────────────────────────────────────────────

/// Windows：加一条 IPv6 `/128` 主机路由的命令参数。
///
/// `netsh interface ipv6 add route <ip>/128 interface=<idx> nexthop=<gw>`
///
/// `iface` 传 **ifindex 数字串**（`netsh` 的 `interface=` 接受接口索引）。
#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_add_host_route_v6_args(
    ip: Ipv6Addr,
    gw: &V6Gateway,
    iface: &str,
) -> Vec<String> {
    vec![
        "interface".to_string(),
        "ipv6".to_string(),
        "add".to_string(),
        "route".to_string(),
        format!("{ip}/128"),
        format!("interface={iface}"),
        format!("nexthop={}", gw.addr),
    ]
}

/// Windows：删一条 IPv6 `/128` 主机路由的命令参数。
#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_delete_host_route_v6_args(
    ip: Ipv6Addr,
    gw: &V6Gateway,
    iface: &str,
) -> Vec<String> {
    vec![
        "interface".to_string(),
        "ipv6".to_string(),
        "delete".to_string(),
        "route".to_string(),
        format!("{ip}/128"),
        format!("interface={iface}"),
        format!("nexthop={}", gw.addr),
    ]
}

/// Linux：加一条 IPv6 `/128` 主机路由的命令参数。
///
/// `ip -6 route add <ip>/128 via <gw> dev <iface>`
#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_add_host_route_v6_args(
    ip: Ipv6Addr,
    gw: &V6Gateway,
    iface: &str,
) -> Vec<String> {
    vec![
        "-6".to_string(),
        "route".to_string(),
        "add".to_string(),
        format!("{ip}/128"),
        "via".to_string(),
        gw.addr.to_string(),
        "dev".to_string(),
        iface.to_string(),
    ]
}

/// Linux：删一条 IPv6 `/128` 主机路由的命令参数。
#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_delete_host_route_v6_args(
    ip: Ipv6Addr,
    gw: &V6Gateway,
    iface: &str,
) -> Vec<String> {
    vec![
        "-6".to_string(),
        "route".to_string(),
        "del".to_string(),
        format!("{ip}/128"),
        "via".to_string(),
        gw.addr.to_string(),
        "dev".to_string(),
        iface.to_string(),
    ]
}

/// macOS：加一条 IPv6 `/128` 主机路由的命令参数。
///
/// `route -n add -inet6 -host <ip> <gw>`
#[cfg(any(target_os = "macos", test))]
pub(crate) fn macos_add_host_route_v6_args(
    ip: Ipv6Addr,
    gw: &V6Gateway,
    _iface: &str,
) -> Vec<String> {
    vec![
        "-n".to_string(),
        "add".to_string(),
        "-inet6".to_string(),
        "-host".to_string(),
        ip.to_string(),
        gw.addr.to_string(),
    ]
}

/// macOS：删一条 IPv6 `/128` 主机路由的命令参数。
#[cfg(any(target_os = "macos", test))]
pub(crate) fn macos_delete_host_route_v6_args(
    ip: Ipv6Addr,
    gw: &V6Gateway,
    _iface: &str,
) -> Vec<String> {
    vec![
        "-n".to_string(),
        "delete".to_string(),
        "-inet6".to_string(),
        "-host".to_string(),
        ip.to_string(),
        gw.addr.to_string(),
    ]
}

// ── 认出本机直连的网段 ────────────────────────────────────────────────────

/// 从 `ip -j addr show` 的输出里认出本机**直连**的网段（纯函数）。
///
/// 输入形如：
///
/// ```json
/// [{"ifname":"ens18","addr_info":[
///   {"family":"inet","local":"192.168.8.124","prefixlen":24},
///   {"family":"inet6","local":"2001:db8:1:2:3:4:5:6","prefixlen":64}]}]
/// ```
///
/// 认出的是「网卡地址 + 前缀长度」这一对（主机位不清零）——
/// 判断地址在不在网段里时按掩码比，所以主机位无所谓。
///
/// **为什么需要它**：直连网段里的地址**不该**被钉到物理网关。
/// 钉过去等于让同网段的设备绕路由器一圈（很多家用路由器不做 hairpin），
/// 表现是「同一网段的两台机器连不上，只能走中继」。
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_on_link_nets(text: &str) -> Vec<crate::router::OnLinkNet> {
    use std::net::IpAddr;

    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let Some(ifaces) = value.as_array() else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for iface in ifaces {
        let Some(infos) = iface.get("addr_info").and_then(|v| v.as_array()) else {
            continue;
        };
        for info in infos {
            let Some(local) = info.get("local").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(prefix) = info.get("prefixlen").and_then(|v| v.as_u64()) else {
                continue;
            };
            let Ok(addr) = local.parse::<IpAddr>() else {
                continue;
            };
            let prefix = u8::try_from(prefix).unwrap_or(0);
            // 前缀长度不合法（大于该地址族的上限）就当没有。
            let max = if addr.is_ipv4() { 32 } else { 128 };
            if prefix > max {
                continue;
            }
            out.push(crate::router::OnLinkNet { addr, prefix });
        }
    }
    out
}

// ── 认出 IPv6 的物理网关 ──────────────────────────────────────────────────

/// 从 Windows PowerShell 的 JSON 输出里认出 IPv6 默认网关。
///
/// 认不出来（没有 IPv6 默认路由 / 输出坏了）就返回 `None` —— 那就不加 IPv6 路由。
///
/// **只在 Windows 上用**（PowerShell 的输出格式）—— 非 Windows 上编译它
/// 就是一段没人调用的死代码（clippy 会报 dead_code）。
#[cfg(any(target_os = "windows", test))]
pub(crate) fn parse_v6_gateway_windows_json(text: &str) -> Option<V6Gateway> {
    let value: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    // PowerShell 的 `Select-Object` 可能给单个对象，也可能给数组（只有一个元素）。
    let item = match value {
        serde_json::Value::Array(items) => items.first()?.clone(),
        other => other,
    };
    let next_hop = item.get("NextHop")?.as_str()?.trim();
    let addr: Ipv6Addr = next_hop.parse().ok()?;
    let iface = item
        .get("IfIndex")
        .and_then(|v| v.as_i64())
        .map(|v| v.to_string())
        .or_else(|| {
            item.get("InterfaceAlias")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })?;
    Some(V6Gateway { addr, iface })
}

/// 从 `ip -6 route show default` 的输出里认出 IPv6 默认网关。
///
/// 认的是 `default via <网关> dev <网卡>` 那一行。
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_v6_gateway_linux(text: &str) -> Option<V6Gateway> {
    for line in text.lines() {
        let mut tokens = line.split_whitespace();
        if tokens.next()? != "default" {
            continue;
        }
        let mut addr = None;
        let mut iface = None;
        let mut rest = tokens;
        while let Some(token) = rest.next() {
            match token {
                "via" => addr = rest.next().and_then(|v| v.parse::<Ipv6Addr>().ok()),
                "dev" => iface = rest.next().map(str::to_string),
                _ => {}
            }
        }
        if let (Some(addr), Some(iface)) = (addr, iface) {
            return Some(V6Gateway { addr, iface });
        }
    }
    None
}

/// 从 macOS `route -n get -inet6 default` 的输出里认出 IPv6 默认网关。
///
/// 输出是 `key: value` 一行一行：认 `gateway:` 与 `interface:` 两行。
#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_v6_gateway_macos(text: &str) -> Option<V6Gateway> {
    let mut addr = None;
    let mut iface = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "gateway" => addr = value.trim().parse::<Ipv6Addr>().ok(),
            "interface" => iface = Some(value.trim().to_string()),
            _ => {}
        }
    }
    Some(V6Gateway {
        addr: addr?,
        iface: iface?,
    })
}

// ── 「路由本来就不在」 ───────────────────────────────────────────────────

/// 报错里有没有「这条路由本来就不在」的口气。
///
/// 平台的报错是**本地化**的，所以只能靠特征串认：
///
/// * Windows（英文）：`The route was not found in the route table.`
/// * Windows（中文，UTF-8）：`在路由表中找不到该路由。` /
///   `没有找到与指定参数匹配的路由。`
/// * Linux：`RTNETLINK answers: No such process`
/// * macOS：`route: writing to routing socket: not in table`
///
/// 认出来就**按成功算**（删路由是幂等的）：
/// 守护进程退出时删一次，下次装上再删一次是常事，
/// 报错只会刷日志、掩盖真正的问题。
pub(crate) fn is_missing_route(text: &str) -> bool {
    let lower = text.to_lowercase();
    const MARKERS: &[&str] = &[
        "not found",
        "no such process",
        "not in table",
        "cannot find",
        "does not exist",
        "找不到",
        "没有找到",
        "未找到",
        "不存在",
        "无路由",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

/// 这条路由**已经在**了吗（加路由时撞上了已有的一条）。
///
/// **为什么要当成成功**：主机路由是幂等的 —— 目标状态是「这几条路由在」，
/// 而不是「这几条路由是这一轮刚加的」。上一轮加过、这一轮再加撞上
/// 「对象已存在」，说明目标状态**已经达成**，按成功算。
/// 不当成功的话，每次重启/换网关都会刷一堆吓人的 WARN。
///
/// **只有 Windows 的 `route add` 会撞上这个**（别的平台报错文案不同）——
/// 所以只在 Windows 上编译。
#[cfg(target_os = "windows")]
pub(crate) fn is_existing_route(text: &str) -> bool {
    let lower = text.to_lowercase();
    const MARKERS: &[&str] = &[
        "already exists",
        "object already exists",
        "exists already",
        "对象已存在",
        "已存在",
        "已经存在",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 虚拟网段的样例。
    const CIDR: (Ipv4Addr, u8) = (Ipv4Addr::new(100, 66, 0, 0), 16);

    /// `ip -j addr show` 的输出 → 本机直连的网段。
    #[test]
    fn 解析直连网段() {
        let json = r#"[
          {"ifname":"lo","addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8}]},
          {"ifname":"ens18","addr_info":[
            {"family":"inet","local":"192.168.8.124","prefixlen":24},
            {"family":"inet6","local":"2001:db8:1:2:3:4:5:6","prefixlen":64},
            {"family":"inet6","local":"fe80::1","prefixlen":64}]}
        ]"#;
        let nets = parse_on_link_nets(json);
        assert_eq!(nets.len(), 4);
        assert!(nets
            .iter()
            .any(|n| n.addr.to_string() == "192.168.8.124" && n.prefix == 24));
        assert!(nets
            .iter()
            .any(|n| n.addr.to_string() == "2001:db8:1:2:3:4:5:6" && n.prefix == 64));
    }

    /// 输出坏了就当没有直连网段（退回旧行为，不猜）。
    #[test]
    fn 解析直连网段_输出坏了当没有() {
        assert!(parse_on_link_nets("not json").is_empty());
        assert!(parse_on_link_nets("{}").is_empty());
        assert!(parse_on_link_nets("[]").is_empty());
    }

    #[test]
    fn 前缀转掩码() {
        assert_eq!(prefix_to_mask(32), Ipv4Addr::new(255, 255, 255, 255));
        assert_eq!(prefix_to_mask(16), Ipv4Addr::new(255, 255, 0, 0));
        assert_eq!(prefix_to_mask(8), Ipv4Addr::new(255, 0, 0, 0));
        assert_eq!(prefix_to_mask(0), Ipv4Addr::UNSPECIFIED);
        assert_eq!(prefix_to_mask(40), Ipv4Addr::new(255, 255, 255, 255));
    }

    /// Windows：加和删的写法要对齐（网段、掩码、接口三处一样）。
    #[test]
    fn windows_加和删对称() {
        assert_eq!(
            windows_add_cidr_args(CIDR, "12"),
            vec![
                "add",
                "100.66.0.0",
                "mask",
                "255.255.0.0",
                "12",
                "metric",
                "1"
            ]
        );
        assert_eq!(
            windows_delete_cidr_args(CIDR, "12"),
            vec!["delete", "100.66.0.0", "mask", "255.255.0.0", "12"]
        );
    }

    /// Linux：加和删的写法要对齐。
    #[test]
    fn linux_加和删对称() {
        assert_eq!(
            linux_add_cidr_args(CIDR, "meshlink0"),
            vec!["route", "add", "100.66.0.0/16", "dev", "meshlink0"]
        );
        assert_eq!(
            linux_delete_cidr_args(CIDR, "meshlink0"),
            vec!["route", "del", "100.66.0.0/16", "dev", "meshlink0"]
        );
    }

    /// macOS：加和删的写法要对齐。
    #[test]
    fn macos_加和删对称() {
        assert_eq!(
            macos_add_cidr_args(CIDR, "utun0"),
            vec!["-n", "add", "-net", "100.66.0.0/16", "-interface", "utun0"]
        );
        assert_eq!(
            macos_delete_cidr_args(CIDR, "utun0"),
            vec![
                "-n",
                "delete",
                "-net",
                "100.66.0.0/16",
                "-interface",
                "utun0"
            ]
        );
    }

    /// 各平台认得出「这条路由本来就不在」。
    #[test]
    fn 认得出路由不在() {
        assert!(is_missing_route(
            "`route delete 100.66.0.0 mask 255.255.0.0 12` 失败：\nThe route was not found in the route table."
        ));
        assert!(is_missing_route(
            "`ip route del 100.66.0.0/16 dev meshlink0` 失败：\nRTNETLINK answers: No such process"
        ));
        assert!(is_missing_route(
            "`route -n delete -net 100.66.0.0/16 -interface utun0` 失败：\nroute: writing to routing socket: not in table"
        ));
        assert!(is_missing_route("在路由表中找不到该路由。"));
        assert!(is_missing_route("没有找到与指定参数匹配的路由。"));
    }

    /// IPv6 主机路由：加和删的写法要对齐。
    #[test]
    fn ipv6_主机路由命令拼装() {
        let ip: Ipv6Addr = "240e:1:2:3::9".parse().unwrap();
        let gw = V6Gateway {
            addr: "fe80::1".parse().unwrap(),
            iface: "12".into(),
        };
        assert_eq!(
            windows_add_host_route_v6_args(ip, &gw, "12"),
            [
                "interface",
                "ipv6",
                "add",
                "route",
                "240e:1:2:3::9/128",
                "interface=12",
                "nexthop=fe80::1"
            ]
            .map(String::from)
        );
        assert_eq!(
            windows_delete_host_route_v6_args(ip, &gw, "12"),
            [
                "interface",
                "ipv6",
                "delete",
                "route",
                "240e:1:2:3::9/128",
                "interface=12",
                "nexthop=fe80::1"
            ]
            .map(String::from)
        );
        assert_eq!(
            linux_add_host_route_v6_args(ip, &gw, "eth0"),
            [
                "-6",
                "route",
                "add",
                "240e:1:2:3::9/128",
                "via",
                "fe80::1",
                "dev",
                "eth0"
            ]
            .map(String::from)
        );
        assert_eq!(
            linux_delete_host_route_v6_args(ip, &gw, "eth0"),
            [
                "-6",
                "route",
                "del",
                "240e:1:2:3::9/128",
                "via",
                "fe80::1",
                "dev",
                "eth0"
            ]
            .map(String::from)
        );
        assert_eq!(
            macos_add_host_route_v6_args(ip, &gw, "en0"),
            ["-n", "add", "-inet6", "-host", "240e:1:2:3::9", "fe80::1"].map(String::from)
        );
        assert_eq!(
            macos_delete_host_route_v6_args(ip, &gw, "en0"),
            [
                "-n",
                "delete",
                "-inet6",
                "-host",
                "240e:1:2:3::9",
                "fe80::1"
            ]
            .map(String::from)
        );
    }

    /// 从系统输出里认出 IPv6 的物理网关。
    #[test]
    fn 从系统输出里认出_ipv6_物理网关() {
        let want = |gw: &str, iface: &str| V6Gateway {
            addr: gw.parse().unwrap(),
            iface: iface.into(),
        };
        let win = r#"{"IfIndex":12,"InterfaceAlias":"以太网","NextHop":"fe80::1"}"#;
        assert_eq!(
            parse_v6_gateway_windows_json(win),
            Some(want("fe80::1", "12"))
        );
        assert_eq!(
            parse_v6_gateway_windows_json(""),
            None,
            "没有 IPv6 默认路由"
        );
        let linux = "default via fe80::1 dev eth0 proto ra metric 100 pref medium\n";
        assert_eq!(parse_v6_gateway_linux(linux), Some(want("fe80::1", "eth0")));
        let macos = "route to: default\ndestination: default\nmask: default\ngateway: fe80::1\ninterface: en0\n";
        assert_eq!(parse_v6_gateway_macos(macos), Some(want("fe80::1", "en0")));
    }

    /// 别的错误不能当成「路由不在」（不然真正的失败会被吞掉）。
    #[test]
    fn 别的错误不当成路由不在() {
        assert!(!is_missing_route("需要管理员权限。"));
        assert!(!is_missing_route("The parameter is incorrect."));
        assert!(!is_missing_route("无法解析主机名"));
        assert!(!is_missing_route(""));
    }
}
