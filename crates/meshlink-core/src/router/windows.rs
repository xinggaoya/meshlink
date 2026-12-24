//! Windows 实现。
//!
//! * 查物理网关：`route print -4` 解析（纯函数 [`parse_route_print`] 负责解析，可单测）。
//! * 加/删主机路由：`route add` / `route delete`。
//! * 加/删网段路由：`route add` / `route delete`（命令拼装见 [`crate::router::cmd`]）。
//! * 查路由归属：`Find-NetRoute -RemoteIPAddress`（取 `InterfaceAlias`）。
//!
//! `route.exe` 的界面文字跟着控制台代码页走，中文系统上默认是 GBK，
//! 解析前先把代码页切到 UTF-8（见 [`route_print_text`]）。

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::error::{Error, Result};
use crate::router::cmd;
use crate::router::{is_virtual_adapter, missing_route_is_ok, need_v4, run_cmd};

/// `route print -4` 里的一条默认路由。
#[derive(Debug, Clone, PartialEq, Eq)]
struct DefaultRoute {
    /// 下一跳（网关）。
    gateway: Ipv4Addr,
    /// 「接口」列：网卡名，或者网卡的 IPv4 地址（route print 给的一般是地址）。
    iface: String,
}

/// 解析 `route print -4` 的输出，取**第一条非虚拟网卡**的默认路由网关。
///
/// 纯函数：不执行任何命令，所以能直接拿固定样例文本单测。
///
/// 这里只按**网卡名**判断虚拟网卡（名字含 tun/tap/wintun/utun/meshlink 的）。
/// `route print` 的「接口」列给的通常是网卡**地址**而不是名字，
/// 那种排版要靠 [`strip_virtual_routes`] 把虚拟网卡的路由行剔掉再解析。
pub(crate) fn parse_route_print(text: &str) -> Option<Ipv4Addr> {
    candidate_gateways(text).into_iter().next()
}

/// 非虚拟网卡的候选默认路由网关（按出现顺序）。
fn candidate_gateways(text: &str) -> Vec<Ipv4Addr> {
    parse_default_routes(text)
        .into_iter()
        .filter(|r| !is_virtual_iface_name(&r.iface))
        .map(|r| r.gateway)
        .collect()
}

/// 抽出文本里所有默认路由（按出现顺序）。
fn parse_default_routes(text: &str) -> Vec<DefaultRoute> {
    text.lines().filter_map(parse_default_route).collect()
}

/// 认出**一行**是不是默认路由，是的话给出网关和接口。
///
/// 两种排版都认：
///
/// * 表格式（活动路由）：`0.0.0.0  0.0.0.0  192.168.1.1  192.168.0.138  35`
/// * 列表式（永久路由）：`源: 0.0.0.0/0 目标: 0.0.0.0/0 掩码: 0.0.0.0  网关: 192.168.1.1  接口: 192.168.0.138  跃点数: 35`
fn parse_default_route(line: &str) -> Option<DefaultRoute> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    if tokens.len() < 3 {
        return None;
    }

    // 表格式：头两个 token 就是「网络目标 0.0.0.0」+「网络掩码 0.0.0.0」。
    if tokens[0] == "0.0.0.0" && tokens[1] == "0.0.0.0" {
        let gateway = tokens[2].parse::<Ipv4Addr>().ok()?;
        if gateway.is_unspecified() {
            // 链路上（没有网关）的默认路由，当不了下一跳。
            return None;
        }
        return Some(DefaultRoute {
            gateway,
            iface: pick_iface(&tokens[3..]),
        });
    }

    // 列表式：找「掩码: 0.0.0.0」，紧跟着的下一个标签就是「网关:」。
    for (i, tok) in tokens.iter().enumerate() {
        if *tok != "0.0.0.0" {
            continue;
        }
        if i == 0 || !tokens[i - 1].ends_with(':') || i + 2 >= tokens.len() {
            continue;
        }
        if !tokens[i + 1].ends_with(':') {
            continue;
        }
        let gateway = tokens[i + 2].parse::<Ipv4Addr>().ok()?;
        if gateway.is_unspecified() {
            return None;
        }
        return Some(DefaultRoute {
            gateway,
            iface: pick_iface(&tokens[i + 3..]),
        });
    }

    None
}

/// 从网关后面的 token 里挑出「接口」标识。
///
/// 跳过标签（以 `:` 结尾）和纯数字（跃点数），
/// 剩下的第一个就是网卡名或者网卡的 IPv4 地址。
fn pick_iface(tokens: &[&str]) -> String {
    for tok in tokens {
        if tok.ends_with(':') {
            continue;
        }
        if tok.parse::<u32>().is_ok() {
            continue;
        }
        return (*tok).to_string();
    }
    String::new()
}

/// 「接口」列给的是**网卡名**时，这个名字像不像虚拟网卡。
///
/// 给的是网卡**地址**时返回 false（那种情况靠地址集合排除，见 [`strip_virtual_routes`]）。
fn is_virtual_iface_name(iface: &str) -> bool {
    if iface.is_empty() || iface.parse::<Ipv4Addr>().is_ok() {
        return false;
    }
    is_virtual_adapter(iface)
}

/// 把属于虚拟网卡的路由行从文本里剔掉。
///
/// `route print` 的「接口」列给的是网卡**地址**，光看名字认不出哪条是 TUN 的；
/// 这一步按虚拟网卡的地址集合把那些行去掉，剩下的再按名字挑。
fn strip_virtual_routes(text: &str, virtual_ips: &HashSet<Ipv4Addr>) -> String {
    if virtual_ips.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let belongs_to_virtual = match parse_default_route(line) {
            Some(route) => match route.iface.parse::<Ipv4Addr>() {
                Ok(ip) => virtual_ips.contains(&ip),
                Err(_) => false,
            },
            None => false,
        };
        if !belongs_to_virtual {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// 取 `route print -4` 的输出。
///
/// `route.exe` 按控制台代码页输出界面文字（中文系统默认 GBK，网卡名解出来是乱的）。
/// 先把代码页切到 UTF-8，输出就是纯 ASCII，解析稳得多；
/// 没有控制台（服务进程）时切不动，就退回直接跑——数字不受影响，照样能解析。
fn route_print_text() -> Result<String> {
    let out = std::process::Command::new("cmd")
        .args(["/c", "chcp 65001 >nul && route print -4"])
        .output()
        .map_err(|e| Error::Other(format!("执行 `route print -4` 失败：{e}")))?;
    if out.status.success() {
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        if !text.trim().is_empty() {
            return Ok(text);
        }
    }
    run_cmd("route", &["print", "-4"])
}

/// 虚拟网卡的 IPv4 地址集合（名字含 tun/tap/wintun/utun/meshlink 的）。
///
/// 查一次就缓存住：这一步要拉起 PowerShell，约 1 秒。
fn virtual_adapter_ips() -> &'static HashSet<Ipv4Addr> {
    static IPS: std::sync::OnceLock<HashSet<Ipv4Addr>> = std::sync::OnceLock::new();
    IPS.get_or_init(|| {
        const SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$bad = @(Get-NetAdapter | Where-Object {
    $_.Name -match '(?i)(tun|tap|wintun|utun|meshlink)' -or
    $_.InterfaceDescription -match '(?i)(tun|tap|wintun|utun|meshlink)'
} | ForEach-Object { $_.ifIndex })
if ($bad.Count -gt 0) {
    Get-NetIPAddress -AddressFamily IPv4 |
        Where-Object { $bad -contains $_.InterfaceIndex } |
        ForEach-Object { $_.IPAddress }
}
"#;
        match run_powershell(SCRIPT) {
            Ok(text) => text
                .lines()
                .filter_map(|l| l.trim().parse::<Ipv4Addr>().ok())
                .collect(),
            Err(e) => {
                tracing::warn!("查虚拟网卡地址失败，只按网卡名过滤：{e}");
                HashSet::new()
            }
        }
    })
}

/// 跑一段 PowerShell，输出按 UTF-8 解码。
///
/// 脚本里要先设 `[Console]::OutputEncoding=[Text.Encoding]::UTF8`，
/// 否则中文网卡名按本地代码页出来，这里解出来是花的。
fn run_powershell(script: &str) -> Result<String> {
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .map_err(|e| Error::Other(format!("执行 PowerShell 失败：{e}")))?;
    if !out.status.success() {
        return Err(Error::Other(format!(
            "PowerShell 执行失败（{}）：\n{}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim(),
            String::from_utf8_lossy(&out.stdout).trim(),
        )));
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !stderr.trim().is_empty() {
        tracing::debug!("PowerShell 有 stderr 输出：{}", stderr.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// 物理默认网关：忽略虚拟网卡。
pub(super) fn physical_gateway() -> Result<Ipv4Addr> {
    let text = route_print_text()?;
    let virtual_ips = virtual_adapter_ips();

    // 「接口」列给的是网卡地址时，先把虚拟网卡的路由行剔掉。
    let text = strip_virtual_routes(&text, virtual_ips);

    // 按网卡名挑出物理网关（TUN 网卡的名字里带 meshlink/tun）。
    let Some(gateway) = parse_route_print(&text) else {
        return Err(Error::Other(format!(
            "找不到物理默认网关：route print -4 里没有非虚拟网卡的默认路由。\n\
             （是不是默认路由全被代理 TUN 抢走了？）\n{text}"
        )));
    };

    // 交叉验证：到这个网关实际走哪块网卡？虚拟网卡上的网关要换下一个。
    match route_owner(gateway) {
        Ok(Some(alias)) if is_virtual_adapter(&alias) => {
            tracing::warn!("网关 {gateway} 落在虚拟网卡 {alias} 上，换下一个候选");
            for next in candidate_gateways(&text).into_iter().skip(1) {
                if let Ok(Some(a)) = route_owner(next) {
                    if is_virtual_adapter(&a) {
                        continue;
                    }
                }
                return Ok(next);
            }
            Err(Error::Other(format!(
                "网关 {gateway} 落在虚拟网卡 {alias} 上，没有别的物理网关可用。\n{text}"
            )))
        }
        Ok(_) => Ok(gateway),
        Err(e) => {
            // 验证不了就先认了：宁可返回一个可能不太对的网关，也别整个功能瘫掉。
            tracing::debug!("交叉验证网关 {gateway} 失败：{e}");
            Ok(gateway)
        }
    }
}

/// IPv6 的物理默认网关；没有 IPv6 默认路由时是 `None`。
pub(super) fn physical_gateway_v6() -> Result<Option<crate::router::V6Gateway>> {
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$bad = @(Get-NetAdapter | Where-Object {
    $_.Name -match '(?i)(tun|tap|wintun|utun|meshlink)' -or
    $_.InterfaceDescription -match '(?i)(tun|tap|wintun|utun|meshlink)'
} | ForEach-Object { $_.ifIndex })
Get-NetRoute -AddressFamily IPv6 -DestinationPrefix '::/0' -ErrorAction SilentlyContinue |
    Where-Object { $bad -notcontains $_.InterfaceIndex } |
    Sort-Object RouteMetric, InterfaceMetric |
    Select-Object -First 1 IfIndex, InterfaceAlias, NextHop |
    ConvertTo-Json -Compress
"#;
    let text = match run_powershell(SCRIPT) {
        Ok(text) => text,
        Err(err) => {
            tracing::debug!("查 IPv6 默认网关失败：{err}");
            return Ok(None);
        }
    };
    let gateway = match cmd::parse_v6_gateway_windows_json(&text) {
        Some(gw) => gw,
        None => {
            tracing::debug!("没有 IPv6 默认路由（输出：{text}）");
            return Ok(None);
        }
    };
    // 网关本身可能是虚拟网卡上的 —— 那就放弃（IPv6 直连走默认路由）。
    if is_virtual_iface_name(&gateway.iface) {
        tracing::debug!("IPv6 网关落在虚拟网卡 {} 上，不钉主机路由", gateway.iface);
        return Ok(None);
    }
    Ok(Some(gateway))
}

/// 加一条 IPv6 `/128` 主机路由：`netsh interface ipv6 add route <ip>/128 ...`。
pub(super) fn add_host_route_v6(ip: Ipv6Addr, gw: &crate::router::V6Gateway) -> Result<()> {
    let args = cmd::windows_add_host_route_v6_args(ip, gw, &gw.iface);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    match run_cmd("netsh", &argv) {
        Ok(_) => Ok(()),
        // 已经在 → 目标状态达成，按成功算（幂等）。
        Err(e) => crate::router::existing_route_is_ok(e),
    }
}

/// 删掉一条 IPv6 `/128` 主机路由。
pub(super) fn remove_host_route_v6(ip: Ipv6Addr, gw: &crate::router::V6Gateway) -> Result<()> {
    let args = cmd::windows_delete_host_route_v6_args(ip, gw, &gw.iface);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    run_cmd("netsh", &argv)?;
    Ok(())
}

/// 加一条 `/32` 主机路由：`route add <ip> mask 255.255.255.255 <gw> metric 1`。
pub(super) fn add_host_route(ip: IpAddr, gw: Ipv4Addr) -> Result<()> {
    let v4 = need_v4(ip)?;
    match run_cmd(
        "route",
        &[
            "add",
            &v4.to_string(),
            "mask",
            "255.255.255.255",
            &gw.to_string(),
            "metric",
            "1",
        ],
    ) {
        Ok(_) => Ok(()),
        // 已经在 → 目标状态达成，按成功算（幂等）。
        Err(e) => crate::router::existing_route_is_ok(e),
    }
}

/// 删掉一条主机路由：`route delete <ip>`。
pub(super) fn remove_host_route(ip: IpAddr) -> Result<()> {
    let v4 = need_v4(ip)?;
    run_cmd("route", &["delete", &v4.to_string()])?;
    Ok(())
}

/// 给虚拟网段加一条路由：`route add <net> mask <mask> <ifindex> metric 1`。
///
/// `iface` 传 **ifindex 数字串**（`route.exe` 在网关位置接受接口索引）。
pub(super) fn add_cidr_route(cidr: (Ipv4Addr, u8), iface: &str) -> Result<()> {
    let args = cmd::windows_add_cidr_args(cidr, iface);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    run_cmd("route", &argv)?;
    Ok(())
}

/// 删掉虚拟网段那条路由：`route delete <net> mask <mask> <ifindex>`。
///
/// **幂等**：这条路由本来就不在时按成功算（不报错）。
pub(super) fn remove_cidr_route(cidr: (Ipv4Addr, u8), iface: &str) -> Result<()> {
    let args = cmd::windows_delete_cidr_args(cidr, iface);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    match run_route_cmd(&argv) {
        Ok(_) => Ok(()),
        Err(e) => missing_route_is_ok(e),
    }
}

/// 跑一条 `route.exe` 命令，输出按 UTF-8 解码。
///
/// `route.exe` 按控制台代码页输出界面文字（中文系统默认 GBK）：
/// 先把代码页切到 UTF-8，报错文字就是 UTF-8，机器才认得出
/// 「路由本来就不在」这句话（不然幂等那一步认不出来）。
/// 没有控制台（服务进程）时切不动，就退回直接跑——错误信息里照样有原文。
fn run_route_cmd(args: &[&str]) -> Result<String> {
    let line = format!("chcp 65001 >nul && route {}", args.join(" "));
    let out = std::process::Command::new("cmd")
        .arg("/c")
        .arg(&line)
        .output()
        .map_err(|e| Error::Other(format!("执行 `route {}` 失败：{e}", args.join(" "))))?;

    if !out.status.success() {
        return Err(Error::Other(format!(
            "`route {}` 失败（{}）：\n{}\n{}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim(),
            String::from_utf8_lossy(&out.stdout).trim(),
        )));
    }

    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// 发往 `ip` 的选中路由落在哪块网卡上（网卡别名）。
///
/// 用 `Find-NetRoute -RemoteIPAddress`：它直接问系统「这个地址走哪块网卡」。
pub(super) fn route_owner(ip: Ipv4Addr) -> Result<Option<String>> {
    let script = format!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; \
         $r = Find-NetRoute -RemoteIPAddress {ip} -ErrorAction SilentlyContinue \
         | Select-Object -First 1; \
         if ($r -and $r.InterfaceAlias) {{ $r.InterfaceAlias }}"
    );
    let out = run_powershell(&script)?;
    Ok(out
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 样例一：网卡名直接出现在「接口」列里（TUN 与物理网卡各一条默认路由）。
    const SAMPLE_WITH_NAMES: &str = "\
===========================================================================
接口列表
  1...........................Software Loopback Interface 1
 12...9a 59 7a dc 31 b0 ......meshlink
 17...98 59 7a dc 31 b0 ......Intel(R) Wi-Fi 6E AX211 160MHz
===========================================================================

IPv4 路由表
===========================================================================
活动路由:
网络目标        网络掩码          网关       接口           跃点数
          0.0.0.0          0.0.0.0      10.250.0.1        1 meshlink
          0.0.0.0          0.0.0.0      192.168.1.1     25 以太网
        127.0.0.0        255.0.0.0            在链路上         127.0.0.1   331
      192.168.0.0    255.255.254.0            在链路上     192.168.0.138   291
";

    /// 样例二：真实 Windows 排版——「接口」列给的是网卡地址。
    const SAMPLE_WITH_IPS: &str = "\
===========================================================================
IPv4 路由表
===========================================================================
活动路由:
网络目标        网络掩码          网关       接口           跃点数
          0.0.0.0          0.0.0.0      10.250.0.1     10.250.0.2      1
          0.0.0.0          0.0.0.0      192.168.1.1  192.168.0.138     35
        127.0.0.0        255.0.0.0            在链路上         127.0.0.1   331
";

    /// 样例三：永久路由的列表式排版。
    const SAMPLE_LIST: &str = "\
永久路由:
  源: 0.0.0.0/0 目标: 0.0.0.0/0 掩码: 0.0.0.0  网关: 10.250.0.1  接口: meshlink  跃点数: 1
  源: 0.0.0.0/0 目标: 0.0.0.0/0 掩码: 0.0.0.0  网关: 192.168.1.1  接口: 以太网  跃点数: 35
";

    /// 样例四：只有 TUN 网卡的默认路由。
    const SAMPLE_ONLY_TUN: &str = "\
活动路由:
网络目标        网络掩码          网关       接口           跃点数
          0.0.0.0          0.0.0.0      10.250.0.1        1 meshlink
";

    #[test]
    fn parse_route_print_finds_physical_gateway() {
        // TUN 网卡（meshlink）的默认路由必须被忽略，取物理网卡的 192.168.1.1。
        assert_eq!(
            parse_route_print(SAMPLE_WITH_NAMES),
            Some(Ipv4Addr::new(192, 168, 1, 1))
        );
    }

    #[test]
    fn parse_route_print_only_tun_returns_none() {
        assert_eq!(parse_route_print(SAMPLE_ONLY_TUN), None);
    }

    #[test]
    fn parse_route_print_handles_list_layout() {
        assert_eq!(
            parse_route_print(SAMPLE_LIST),
            Some(Ipv4Addr::new(192, 168, 1, 1))
        );
    }

    #[test]
    fn parse_route_print_ignores_non_default_routes() {
        let text = "\
活动路由:
网络目标        网络掩码          网关       接口           跃点数
      192.168.0.0    255.255.254.0            在链路上     192.168.0.138   291
        224.0.0.0        240.0.0.0            在链路上         127.0.0.1   331
";
        assert_eq!(parse_route_print(text), None);
    }

    #[test]
    fn strip_virtual_routes_filters_tun_interface_ip() {
        // 「接口」列给的是网卡地址时，只能靠虚拟网卡的地址集合排除。
        let virtual_ips: HashSet<Ipv4Addr> = [Ipv4Addr::new(10, 250, 0, 2)].into_iter().collect();
        let stripped = strip_virtual_routes(SAMPLE_WITH_IPS, &virtual_ips);
        assert!(!stripped.contains("10.250.0.1"));
        assert_eq!(
            parse_route_print(&stripped),
            Some(Ipv4Addr::new(192, 168, 1, 1))
        );
        // 不给集合就剔不掉：「接口」列是地址，按名字认不出来。
        assert_eq!(
            parse_route_print(&strip_virtual_routes(SAMPLE_WITH_IPS, &HashSet::new())),
            Some(Ipv4Addr::new(10, 250, 0, 1))
        );
    }

    #[test]
    fn parse_default_route_reads_gateway_and_interface() {
        let r = parse_default_route(
            "          0.0.0.0          0.0.0.0      192.168.1.1  192.168.0.138     35",
        )
        .expect("应当认出默认路由");
        assert_eq!(r.gateway, Ipv4Addr::new(192, 168, 1, 1));
        assert_eq!(r.iface, "192.168.0.138");

        let r = parse_default_route(
            "          0.0.0.0          0.0.0.0      10.250.0.1        1 meshlink",
        )
        .expect("应当认出默认路由");
        assert_eq!(r.gateway, Ipv4Addr::new(10, 250, 0, 1));
        assert_eq!(r.iface, "meshlink");
    }

    #[test]
    fn parse_default_route_skips_on_link_default() {
        // 网关是 0.0.0.0（链路上）的默认路由当不了下一跳。
        assert!(parse_default_route(
            "          0.0.0.0          0.0.0.0          0.0.0.0     10.250.0.2      1"
        )
        .is_none());
    }

    #[test]
    fn 虚拟网卡地址不算网卡名() {
        assert!(!is_virtual_iface_name("192.168.0.138"));
        assert!(is_virtual_iface_name("meshlink"));
        assert!(is_virtual_iface_name("Wintun Userspace Tunnel"));
        assert!(!is_virtual_iface_name("以太网"));
    }
}
