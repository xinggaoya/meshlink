//! 删虚拟网段路由。
//!
//! **为什么在这里补一份**：守护进程退出时要把自己加的那条网段路由删掉，
//! 否则 `100.66.0.0/16` 会一直指向一块已经不存在的网卡。
//! core 的 `router` 模块只有 `add_cidr_route`，没有对应的「删」，
//! 而 core 这一轮是定稿的（不能改），所以这里按 core 里 `add_cidr_route`
//! 的**同一条命令**镜像一份（参数顺序、掩码算法都一样）。
//!
//! | 平台 | 命令 |
//! |---|---|
//! | Windows | `route delete <net> mask <mask> <ifindex>` |
//! | Linux | `ip route del <net>/<prefix> dev <iface>` |
//! | macOS | `route -n delete -net <net>/<prefix> -interface <iface>` |
//!
//! **建议**：把这一对函数合进 `meshlink-core::router`
//! （见报告的「需要他人改动」清单）。

use std::net::Ipv4Addr;

use crate::error::{Error, Result};

/// 删掉一条网段路由（`iface` 的含义与 `router::add_cidr_route` 一样：
/// Windows 传 ifindex 数字串，Unix 传设备名）。
pub fn remove_cidr_route(cidr: (Ipv4Addr, u8), iface: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let (net, prefix) = cidr;
        let mask = prefix_to_mask(prefix);
        run_cmd(
            "route",
            &["delete", &net.to_string(), "mask", &mask.to_string(), iface],
        )
    }
    #[cfg(target_os = "linux")]
    {
        let (net, prefix) = cidr;
        run_cmd(
            "ip",
            &["route", "del", &format!("{net}/{prefix}"), "dev", iface],
        )
    }
    #[cfg(target_os = "macos")]
    {
        let (net, prefix) = cidr;
        run_cmd(
            "route",
            &[
                "-n",
                "delete",
                "-net",
                &format!("{net}/{prefix}"),
                "-interface",
                iface,
            ],
        )
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = (cidr, iface);
        Err(Error::Other("这个平台还不支持删网段路由".to_string()))
    }
}

/// 前缀长度 → 子网掩码（与 core 的 `router::windows::prefix_to_mask` 一样）。
#[cfg(target_os = "windows")]
fn prefix_to_mask(prefix: u8) -> Ipv4Addr {
    let prefix = prefix.min(32);
    let bits = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    Ipv4Addr::from(bits)
}

/// 跑一条命令；失败时把 **stderr 原文**带回来（与 core 的 `router::run_cmd` 一样）。
fn run_cmd(cmd: &str, args: &[&str]) -> Result<()> {
    let out = std::process::Command::new(cmd)
        .args(args)
        .output()
        .map_err(|err| Error::Other(format!("执行 `{cmd} {}` 失败：{err}", args.join(" "))))?;

    if !out.status.success() {
        return Err(Error::Other(format!(
            "`{cmd} {}` 失败（{}）：\n{}\n{}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim(),
            String::from_utf8_lossy(&out.stdout).trim(),
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    // 这个模块的测试只在 Windows 上有意义（掩码转换是 `route.exe` 那套）。
    // 非 Windows 上 `use super::*` 没人用 → unused import 告警。
    #[cfg(target_os = "windows")]
    use super::*;

    #[test]
    #[cfg(target_os = "windows")]
    fn 前缀转掩码() {
        assert_eq!(prefix_to_mask(16), Ipv4Addr::new(255, 255, 0, 0));
        assert_eq!(prefix_to_mask(32), Ipv4Addr::new(255, 255, 255, 255));
        assert_eq!(prefix_to_mask(0), Ipv4Addr::UNSPECIFIED);
    }
}
