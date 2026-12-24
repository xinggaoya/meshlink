//! 把**虚拟网卡**的 DNS 指到本机的 mesh DNS 应答器。
//!
//! 有了这个，用户就能直接用**名字**访问对端
//! （`书房机.meshlink` / `书房机`），不用记 `100.66.0.7`。
//!
//! ## 各平台怎么做
//!
//! | 平台 | 命令 |
//! |---|---|
//! | Windows | `netsh interface ipv4 set dnsservers name="<网卡>" static 127.0.0.1` |
//! | Linux | `resolvectl dns <网卡> 127.0.0.1`（systemd-resolved） |
//! | macOS | `networksetup -setdnsservers <服务> 127.0.0.1` |
//!
//! **搜索后缀**（`.meshlink`）也一并设上：这样用户只打 `书房机` 就行
//! （解析器会自动补后缀）。
//!
//! **命令拼装是纯函数**（`*_args`），测试不碰真机也能验「命令长什么样」。

use std::process::Command;

use crate::error::{Error, Result};

/// 本机 DNS 应答器监听的地址。
pub const LOCAL_DNS: &str = "127.0.0.1";

/// DNS 的标准端口。
///
/// **系统解析器只会问 53 端口** —— 应答器不在 53 上就不能把系统的 DNS 指过去
/// （指过去会让那个适配器的 DNS 全超时）。
pub const DNS_PORT: u16 = 53;

/// mesh 的域名后缀。
pub const MESH_DOMAIN: &str = "meshlink";

/// Windows：`netsh interface ipv4 set dnsservers name=<网卡> static <DNS>`。
pub fn windows_set_dns_args(iface: &str, server: &str) -> Vec<String> {
    vec![
        "interface".into(),
        "ipv4".into(),
        "set".into(),
        "dnsservers".into(),
        format!("name={iface}"),
        "static".into(),
        server.to_string(),
    ]
}

/// Windows：`netsh interface ipv4 set dnssuffix name=<网卡> <后缀>`。
pub fn windows_set_suffix_args(iface: &str, domain: &str) -> Vec<String> {
    vec![
        "interface".into(),
        "ipv4".into(),
        "set".into(),
        "dnssuffix".into(),
        format!("name={iface}"),
        domain.to_string(),
    ]
}

/// Linux：`resolvectl dns <网卡> <DNS>`。
pub fn linux_set_dns_args(iface: &str, server: &str) -> Vec<String> {
    vec!["dns".into(), iface.to_string(), server.to_string()]
}

/// Linux：`resolvectl domain <网卡> <后缀>`。
pub fn linux_set_suffix_args(iface: &str, domain: &str) -> Vec<String> {
    vec!["domain".into(), iface.to_string(), domain.to_string()]
}

/// macOS：`networksetup -setdnsservers <服务> <DNS>`。
pub fn macos_set_dns_args(service: &str, server: &str) -> Vec<String> {
    vec![
        "-setdnsservers".into(),
        service.to_string(),
        server.to_string(),
    ]
}

/// macOS：`networksetup -setsearchdomains <服务> <后缀>`。
pub fn macos_set_suffix_args(service: &str, domain: &str) -> Vec<String> {
    vec![
        "-setsearchdomains".into(),
        service.to_string(),
        domain.to_string(),
    ]
}

/// 把 `iface` 这块网卡的 DNS 指到 `server`。
///
/// * Windows：`iface` 是**网卡名**（如 `meshlink0`）。
/// * Linux：`iface` 是**设备名**（如 `meshlink0`）。
/// * macOS：`service` 是**网络服务名**（如 `meshlink0`）。
///
/// 失败不算致命（返回 `Err` 让调用方记日志）：
/// 没有 DNS 解析一样能用 IP 访问。
pub fn set_dns(iface: &str, server: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        run_netsh(&windows_set_dns_args(iface, server))
    }
    #[cfg(target_os = "linux")]
    {
        run("resolvectl", &linux_set_dns_args(iface, server))
    }
    #[cfg(target_os = "macos")]
    {
        run("networksetup", &macos_set_dns_args(iface, server))
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = (iface, server);
        Ok(())
    }
}

/// 给 `iface` 加一个搜索后缀（用户只打名字的一部分就行）。
pub fn set_search_domain(iface: &str, domain: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        run_netsh(&windows_set_suffix_args(iface, domain))
    }
    #[cfg(target_os = "linux")]
    {
        run("resolvectl", &linux_set_suffix_args(iface, domain))
    }
    #[cfg(target_os = "macos")]
    {
        run("networksetup", &macos_set_suffix_args(iface, domain))
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = (iface, domain);
        Ok(())
    }
}

/// 跑一条命令（Windows / Unix 通吃）。
fn run(program: &str, args: &[String]) -> Result<()> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|err| Error::Other(format!("跑 {program} 失败：{err}")))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(Error::Other(format!(
            "{program} 失败：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// 跑 `netsh`（Windows）。
#[cfg(target_os = "windows")]
fn run_netsh(args: &[String]) -> Result<()> {
    run("netsh", args)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows：DNS 服务器指到本机。
    #[test]
    fn windows_指_dns_的命令() {
        let args = windows_set_dns_args("meshlink0", LOCAL_DNS);
        let joined = args.join(" ");
        assert!(joined.contains("set dnsservers"), "{joined}");
        assert!(joined.contains("name=meshlink0"), "{joined}");
        assert!(joined.contains("static 127.0.0.1"), "{joined}");
    }

    /// Windows：搜索后缀。
    #[test]
    fn windows_搜索后缀的命令() {
        let args = windows_set_suffix_args("meshlink0", MESH_DOMAIN);
        let joined = args.join(" ");
        assert!(joined.contains("set dnssuffix"), "{joined}");
        assert!(joined.contains("meshlink"), "{joined}");
    }

    /// Linux：resolvectl。
    #[test]
    fn linux_的命令() {
        assert_eq!(
            linux_set_dns_args("meshlink0", LOCAL_DNS),
            vec!["dns", "meshlink0", "127.0.0.1"]
        );
        assert_eq!(
            linux_set_suffix_args("meshlink0", MESH_DOMAIN),
            vec!["domain", "meshlink0", "meshlink"]
        );
    }

    /// macOS：networksetup。
    #[test]
    fn macos_的命令() {
        assert_eq!(
            macos_set_dns_args("meshlink0", LOCAL_DNS),
            vec!["-setdnsservers", "meshlink0", "127.0.0.1"]
        );
        assert_eq!(
            macos_set_suffix_args("meshlink0", MESH_DOMAIN),
            vec!["-setsearchdomains", "meshlink0", "meshlink"]
        );
    }
}
