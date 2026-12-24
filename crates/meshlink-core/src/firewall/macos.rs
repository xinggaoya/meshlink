//! macOS 的入站放行：用**应用程序防火墙**（ALF，`socketfilterfw`）。
//!
//! macOS 有两套防火墙，各管各的：
//!
//! * **ALF**（应用程序防火墙）：按**程序**放行入站连接 —— 这正是我们要的：
//!   打洞的 UDP 探测包是**凭空打进来**的（不是任何出站流量的回包），
//!   ALF 默认会拦。放行了本程序，打洞才收得到探测包。
//! * **pf**（包过滤）：系统级规则。macOS 默认会挡掉一些服务（SMB / AFP 等），
//!   那些是**发往本机协议栈**的流量（不是发往某个应用），**ALF 管不着**。
//!   **本程序不碰 `pf.conf`** —— 改坏系统的防火墙配置后果太大；
//!   需要放行虚拟网段上的服务时，在「系统设置 → 网络 → 防火墙」里开对应服务。
//!
//! 与 Windows 一样，这里也是**闭环**：查 → 加 → **再查**
//! （加完不查等于没加：ALF 规则没加上时，探测包照样被拦）。

// 非 macOS 平台（单测构建）也编译这个模块：命令拼装与输出解析是纯函数，
// 在任何平台上都能测。真正执行的部分在那边不会被调用。
#![allow(dead_code)]

use std::process::{Command, Stdio};

/// ALF 的命令行工具（固定路径，macOS 自带）。
pub const SOCKETFILTERFW: &str = "/usr/libexec/ApplicationFirewall/socketfilterfw";

/// `socketfilterfw --listapps`（列出被允许入站的程序）。
pub fn listapps_args() -> Vec<String> {
    vec!["--listapps".to_string()]
}

/// `socketfilterfw --add <程序路径>`（放行这个程序的入站连接）。
pub fn add_args(program: &str) -> Vec<String> {
    vec!["--add".to_string(), program.to_string()]
}

/// `socketfilterfw --getglobalstate`（ALF 是不是开着）。
pub fn getglobalstate_args() -> Vec<String> {
    vec!["--getglobalstate".to_string()]
}

/// `socketfilterfw --setglobalstate off`（**不自动执行**，只备着）。
///
/// ALF 关着的时候入站根本不会被拦，不需要加规则。
pub fn setglobalstate_off_args() -> Vec<String> {
    vec!["--setglobalstate".to_string(), "off".to_string()]
}

/// `--listapps` 的输出里有没有我们这个程序。
///
/// 输出长这样（**英文**，用 `LC_ALL=C` 强制）：
///
/// ```text
/// ALF: total number of apps = 1
/// 1 : /usr/local/bin/meshlinkd (Allow incoming connections)
/// ```
///
/// 路径可能带引号（路径里有空格时），比之前先去掉引号。
pub fn listapps_contains(output: &str, program: &str) -> bool {
    output.lines().any(|line| {
        // 去掉两端的引号与空白。
        let cleaned = line.trim().trim_matches('"').trim();
        cleaned.contains(program)
    })
}

/// ALF 的全局状态是不是**关着**（关了就不用管入站）。
///
/// 输出是 `enabled` / `disabled`（也有 `Firewall is disabled.` 这种说法）。
pub fn globalstate_disabled(output: &str) -> bool {
    let text = output.trim().to_ascii_lowercase();
    text.contains("disabled") || text.contains("off")
}

/// ALF 的全局状态是不是**开着**。
pub fn globalstate_enabled(output: &str) -> bool {
    let text = output.trim().to_ascii_lowercase();
    text.contains("enabled") || text.contains("on")
}

/// 跑一条 ALF 命令（强制英文输出，输出要拿来解析）。
fn run(args: &[String]) -> std::io::Result<std::process::Output> {
    Command::new(SOCKETFILTERFW)
        .args(args)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .output()
}

/// ALF 的全局状态（`Some(true)` = 开着）。
pub fn alf_enabled() -> Option<bool> {
    let out = run(&getglobalstate_args()).ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    if globalstate_disabled(&text) {
        Some(false)
    } else if globalstate_enabled(&text) {
        Some(true)
    } else {
        None
    }
}

/// 入站 UDP 现在放行了没有（**只查不改**）。
///
/// * ALF 没开 → 入站根本不会被拦 → `Some(true)`；
/// * ALF 开着且列表里有本程序 → `Some(true)`；
/// * 否则 `Some(false)`。
pub fn inbound_allowed() -> Option<bool> {
    match alf_enabled() {
        Some(false) => Some(true),
        Some(true) => {
            let out = run(&listapps_args()).ok()?;
            let text = String::from_utf8_lossy(&out.stdout);
            Some(listapps_contains(&text, &program_path()))
        }
        None => None,
    }
}

/// 本程序（守护进程）的路径。
fn program_path() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "/usr/local/bin/meshlinkd".to_string())
}

/// 放行入站 UDP（闭环：查 → 加 → 再查）。
pub fn ensure_inbound_udp(elevated: bool) -> Result<(), String> {
    // ALF 没开 → 不用动。
    if alf_enabled() == Some(false) {
        return Ok(());
    }
    // 已经放行了 → 不用动。
    if let Ok(out) = run(&listapps_args()) {
        let text = String::from_utf8_lossy(&out.stdout);
        if listapps_contains(&text, &program_path()) {
            return Ok(());
        }
    }
    if !elevated {
        return Err("加 macOS 防火墙放行规则需要管理员权限（root）。\n\
             请用管理员身份执行一次：\n  \
             sudo /usr/libexec/ApplicationFirewall/socketfilterfw --add <守护进程路径>"
            .to_string());
    }
    let out = run(&add_args(&program_path())).map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "加 macOS 防火墙放行规则失败：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    // 再查一次（闭环）。
    match inbound_allowed() {
        Some(true) => Ok(()),
        Some(false) => Err("加完规则后复查，macOS 防火墙里仍然没有放行本程序".to_string()),
        None => Err("复查 macOS 防火墙规则失败".to_string()),
    }
}

/// 放行来自虚拟网段的入站流量。
///
/// **macOS 上做不到**（那要改 `pf.conf`，本程序不碰系统防火墙配置）。
/// 返回 `Ok` 但**什么也没做** —— 调用方会照常记日志。
pub fn allow_subnet_from(cidr: &str) -> Result<(), String> {
    tracing::info!("macOS：虚拟网段 {cidr} 的入站流量由系统防火墙管（不开 pf 规则）");
    Ok(())
}

/// 放行来自虚拟网段的 ICMP（同上，macOS 上什么也不做）。
pub fn allow_icmp_from(cidr: &str) -> Result<(), String> {
    tracing::info!("macOS：虚拟网段 {cidr} 的 ICMP 由系统防火墙管（不开 pf 规则）");
    Ok(())
}

/// 打印当前状态（`--firewall-status` 用）。
pub fn print_status() {
    println!("macOS 应用程序防火墙（ALF）：");
    match alf_enabled() {
        Some(false) => println!("全局状态：关闭（入站不会被拦）"),
        Some(true) => println!("全局状态：开启"),
        None => println!("全局状态：查不到"),
    }
    if let Ok(out) = run(&listapps_args()) {
        print!("{}", String::from_utf8_lossy(&out.stdout));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 放行规则：按程序路径加。
    #[test]
    fn 加规则的参数是_按程序路径() {
        assert_eq!(
            add_args("/usr/local/bin/meshlinkd"),
            vec!["--add", "/usr/local/bin/meshlinkd"]
        );
    }

    /// 列出被放行的程序。
    #[test]
    fn 列出程序的参数() {
        assert_eq!(listapps_args(), vec!["--listapps"]);
        assert_eq!(getglobalstate_args(), vec!["--getglobalstate"]);
    }

    /// 输出里认得出自己的程序。
    #[test]
    fn 列表_认得出_本程序() {
        let output = "ALF: total number of apps = 2\n\
                      1 : /usr/local/bin/other (Allow incoming connections)\n\
                      2 : /usr/local/bin/meshlinkd (Allow incoming connections)\n";
        assert!(listapps_contains(output, "/usr/local/bin/meshlinkd"));
        assert!(!listapps_contains(output, "/usr/local/bin/meshlinkdx"));
    }

    /// 路径带引号（路径里有空格）也要认得出。
    #[test]
    fn 列表_认得出_带引号的路径() {
        let output = "ALF: total number of apps = 1\n\
                      1 : \"/Applications/Mesh Link.app/meshlinkd\" (Allow incoming connections)\n";
        assert!(listapps_contains(
            output,
            "/Applications/Mesh Link.app/meshlinkd"
        ));
    }

    /// 全局状态：开 / 关。
    #[test]
    fn 全局状态_认得出_开关() {
        assert!(globalstate_disabled("disabled\n"));
        assert!(globalstate_enabled("enabled\n"));
        assert!(!globalstate_disabled("enabled\n"));
        assert!(globalstate_disabled("Firewall is disabled.\n"));
    }
}
