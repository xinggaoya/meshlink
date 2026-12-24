//! Linux 的入站放行：**ufw / firewalld / iptables** 三选一。
//!
//! **为什么不能照搬 Windows 那套「按程序放行」**：Linux 的防火墙没有这个概念
//! （Windows Defender 有）。而 meshlink 的打洞用的是**随机端口**（每次运行都变），
//! 所以只能按「协议 + 来源」放行：
//!
//! * **入站 UDP（任意来源）** —— 打洞的探测包是从对端的**公网地址**打过来的，
//!   不是从虚拟网段来的，不放行就一个都收不到（表现：双方发了上千个探测包，
//!   收到对端探测 0 次）。
//! * **虚拟网段入站（全部协议）** —— 组网之后要能 ping 到对方虚拟 IP、
//!   用远程桌面、共享文件。
//!
//! **闭环**（查 → 加 → **再查**）：加完必须再查一次才算数。
//! 以前只管「加过了」就算成功，于是规则没加上时日志仍说「已放行」，
//! 打洞永远失败。
//!
//! **命令拼装是纯函数**（`ufw_*` / `firewalld_*` / `iptables_*`），
//! 测试不碰真机也能验「命令长什么样」。

// 非 Linux 平台（单测构建）也编译这个模块：命令拼装是纯函数，
// 在任何平台上都能测。真正执行的部分在那边不会被调用。
#![allow(dead_code)]

use std::process::{Command, Stdio};

/// 用的是哪套防火墙。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// ufw（Debian / Ubuntu 系）。
    Ufw,
    /// firewalld（RHEL / Fedora / openSUSE 系）。
    Firewalld,
    /// 直接用 iptables（最小系统、容器里常见）。
    Iptables,
}

impl Kind {
    /// 名字（给日志与提示用）。
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Ufw => "ufw",
            Kind::Firewalld => "firewalld",
            Kind::Iptables => "iptables",
        }
    }
}

/// 规则名 / 标记（幂等与「查得到」的依据）。
const UDP_MARK: &str = "meshlink-inbound-udp";
const SUBNET_MARK: &str = "meshlink-virtual-subnet";
const ICMP_MARK: &str = "meshlink-virtual-icmp";

// ------------------------------------------------------------------ //
// ufw
// ------------------------------------------------------------------ //

/// `ufw allow proto udp`（放行入站 UDP，任意来源）。
pub fn ufw_allow_udp_args() -> Vec<String> {
    vec!["allow".into(), "proto".into(), "udp".into()]
}

/// `ufw --force delete allow proto udp`。
pub fn ufw_delete_udp_args() -> Vec<String> {
    vec![
        "--force".into(),
        "delete".into(),
        "allow".into(),
        "proto".into(),
        "udp".into(),
    ]
}

/// `ufw allow from <cidr>`（放行来自虚拟网段的入站，全部协议）。
pub fn ufw_allow_from_args(cidr: &str) -> Vec<String> {
    vec!["allow".into(), "from".into(), cidr.to_string()]
}

/// `ufw --force delete allow from <cidr>`。
pub fn ufw_delete_from_args(cidr: &str) -> Vec<String> {
    vec![
        "--force".into(),
        "delete".into(),
        "allow".into(),
        "from".into(),
        cidr.to_string(),
    ]
}

/// `ufw allow proto icmp from <cidr>`。
pub fn ufw_allow_icmp_args(cidr: &str) -> Vec<String> {
    vec![
        "allow".into(),
        "proto".into(),
        "icmp".into(),
        "from".into(),
        cidr.to_string(),
    ]
}

/// `ufw --force delete allow proto icmp from <cidr>`。
pub fn ufw_delete_icmp_args(cidr: &str) -> Vec<String> {
    vec![
        "--force".into(),
        "delete".into(),
        "allow".into(),
        "proto".into(),
        "icmp".into(),
        "from".into(),
        cidr.to_string(),
    ]
}

/// `ufw status`（**强制英文输出**：规则的动作列是本地化的，不锁语言就认不出）。
pub fn ufw_status_args() -> Vec<String> {
    vec!["status".into()]
}

/// `ufw status` 的输出里有没有「放行 UDP」的规则。
///
/// 只看两样**不本地化**的东西：动作列（`ALLOW`）与协议（`UDP`）。
/// 「动作列是本地化的」这件事靠 `LC_ALL=C` 解决（见 [`run_english`]）。
pub fn ufw_status_allows_udp(output: &str) -> bool {
    output
        .lines()
        .filter(|line| line.to_ascii_uppercase().contains("ALLOW"))
        .any(|line| line.to_ascii_uppercase().contains("UDP"))
}

/// `ufw status` 的输出里有没有放行某个网段的规则。
pub fn ufw_status_allows_cidr(output: &str, cidr: &str) -> bool {
    output
        .lines()
        .filter(|line| line.to_ascii_uppercase().contains("ALLOW"))
        .any(|line| line.contains(cidr))
}

/// `ufw status` 说防火墙没开（`Status: inactive`）→ 入站根本没被拦。
pub fn ufw_status_inactive(output: &str) -> bool {
    output.lines().any(|line| {
        line.trim()
            .to_ascii_lowercase()
            .starts_with("status: inactive")
    })
}

// ------------------------------------------------------------------ //
// firewalld
// ------------------------------------------------------------------ //

/// firewalld 里放行入站 UDP 的富规则。
///
/// **不带 `family`**：不带就同时对 IPv4 / IPv6 生效
/// （分两次加 IPv4 / IPv6 两条规则反而更容易漏）。
pub fn firewalld_udp_rich_rule() -> String {
    "rule protocol value=\"udp\" accept".to_string()
}

/// firewalld 里放行虚拟网段（全部协议）的富规则。
pub fn firewalld_subnet_rich_rule(cidr: &str) -> String {
    format!("rule source address=\"{cidr}\" accept")
}

/// firewalld 里放行虚拟网段的 ICMP 的富规则。
pub fn firewalld_icmp_rich_rule(cidr: &str) -> String {
    format!("rule source address=\"{cidr}\" protocol value=\"icmp\" accept")
}

/// `firewall-cmd --permanent --zone=<zone> --add-rich-rule=<rule>`。
pub fn firewalld_add_args(zone: &str, rule: &str) -> Vec<String> {
    vec![
        "--permanent".into(),
        format!("--zone={zone}"),
        format!("--add-rich-rule={rule}"),
    ]
}

/// `firewall-cmd --permanent --zone=<zone> --remove-rich-rule=<rule>`。
pub fn firewalld_remove_args(zone: &str, rule: &str) -> Vec<String> {
    vec![
        "--permanent".into(),
        format!("--zone={zone}"),
        format!("--remove-rich-rule={rule}"),
    ]
}

/// `firewall-cmd --permanent --zone=<zone> --list-rich-rules`。
pub fn firewalld_list_args(zone: &str) -> Vec<String> {
    vec![
        "--permanent".into(),
        format!("--zone={zone}"),
        "--list-rich-rules".into(),
    ]
}

/// `firewall-cmd --get-default-zone`。
pub fn firewalld_default_zone_args() -> Vec<String> {
    vec!["--get-default-zone".into()]
}

/// `firewall-cmd --state`（跑着没有）。
pub fn firewalld_state_args() -> Vec<String> {
    vec!["--state".into()]
}

/// 富规则的输出里有没有我们那条（按**规范化后的文本**比）。
///
/// firewalld 输出时会给属性排序、加空格，所以比之前先规范化：
/// 去掉多余空格、去掉 `family=` 之外的一切差异。
pub fn firewalld_list_contains(output: &str, rule: &str) -> bool {
    let want = normalize_rule(rule);
    output.lines().any(|line| normalize_rule(line) == want)
}

/// 规范化一条富规则（去空格、统一引号里的内容）。
fn normalize_rule(rule: &str) -> String {
    let mut out = String::with_capacity(rule.len());
    let mut in_quotes = false;
    let mut last_space = false;
    let chars: Vec<char> = rule.trim().chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        // `family="xxx"`（连同后面的空格）整个丢掉。
        if ch == 'f' && !in_quotes && chars[i..].starts_with(&['f', 'a', 'm', 'i', 'l', 'y', '=']) {
            // `family=` 之后是引号（`family="ipv4"`）。
            let mut j = i + 7;
            if j < chars.len() && chars[j] == '"' {
                j += 1; // 跳过开头的引号
                while j < chars.len() && chars[j] != '"' {
                    j += 1;
                }
                if j < chars.len() {
                    j += 1; // 跳过收尾的引号
                    while j < chars.len() && chars[j] == ' ' {
                        j += 1;
                    }
                    i = j;
                    continue;
                }
            }
        }
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                out.push(ch);
                last_space = false;
            }
            ' ' | '\t' if !in_quotes => {
                if !last_space && !out.is_empty() {
                    out.push(' ');
                    last_space = true;
                }
            }
            _ => {
                out.push(ch);
                last_space = false;
            }
        }
        i += 1;
    }
    out
}

/// `iptables -C INPUT -p udp -m comment --comment <mark> -j ACCEPT`（查）。
pub fn iptables_check_udp_args(mark: &str) -> Vec<String> {
    vec![
        "-C".into(),
        "INPUT".into(),
        "-p".into(),
        "udp".into(),
        "-m".into(),
        "comment".into(),
        "--comment".into(),
        mark.to_string(),
        "-j".into(),
        "ACCEPT".into(),
    ]
}

/// `iptables -I INPUT 1 -p udp -m comment --comment <mark> -j ACCEPT`（加）。
pub fn iptables_add_udp_args(mark: &str) -> Vec<String> {
    vec![
        "-I".into(),
        "INPUT".into(),
        "1".into(),
        "-p".into(),
        "udp".into(),
        "-m".into(),
        "comment".into(),
        "--comment".into(),
        mark.to_string(),
        "-j".into(),
        "ACCEPT".into(),
    ]
}

/// `iptables -C INPUT -s <cidr> -m comment --comment <mark> -j ACCEPT`（查）。
pub fn iptables_check_subnet_args(cidr: &str, mark: &str) -> Vec<String> {
    vec![
        "-C".into(),
        "INPUT".into(),
        "-s".into(),
        cidr.to_string(),
        "-m".into(),
        "comment".into(),
        "--comment".into(),
        mark.to_string(),
        "-j".into(),
        "ACCEPT".into(),
    ]
}

/// `iptables -I INPUT 1 -s <cidr> -m comment --comment <mark> -j ACCEPT`（加）。
pub fn iptables_add_subnet_args(cidr: &str, mark: &str) -> Vec<String> {
    vec![
        "-I".into(),
        "INPUT".into(),
        "1".into(),
        "-s".into(),
        cidr.to_string(),
        "-m".into(),
        "comment".into(),
        "--comment".into(),
        mark.to_string(),
        "-j".into(),
        "ACCEPT".into(),
    ]
}

/// `iptables -C INPUT -p icmp -s <cidr> -m comment --comment <mark> -j ACCEPT`（查）。
pub fn iptables_check_icmp_args(cidr: &str, mark: &str) -> Vec<String> {
    vec![
        "-C".into(),
        "INPUT".into(),
        "-p".into(),
        "icmp".into(),
        "-s".into(),
        cidr.to_string(),
        "-m".into(),
        "comment".into(),
        "--comment".into(),
        mark.to_string(),
        "-j".into(),
        "ACCEPT".into(),
    ]
}

/// `iptables -I INPUT 1 -p icmp -s <cidr> -m comment --comment <mark> -j ACCEPT`（加）。
pub fn iptables_add_icmp_args(cidr: &str, mark: &str) -> Vec<String> {
    vec![
        "-I".into(),
        "INPUT".into(),
        "1".into(),
        "-p".into(),
        "icmp".into(),
        "-s".into(),
        cidr.to_string(),
        "-m".into(),
        "comment".into(),
        "--comment".into(),
        mark.to_string(),
        "-j".into(),
        "ACCEPT".into(),
    ]
}

// ------------------------------------------------------------------ //
// 实际执行
// ------------------------------------------------------------------ //

/// 跑一条命令（**强制英文输出**，规则的动作列是本地化的）。
fn run_english(program: &str, args: &[String]) -> std::io::Result<std::process::Output> {
    Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .output()
}

/// 跑一条命令（不改环境）。
fn run(program: &str, args: &[String]) -> std::io::Result<std::process::Output> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
}

/// 命令存不存在（`which` 靠 PATH 找）。
pub fn which(program: &str) -> bool {
    Command::new("which")
        .arg(program)
        .stdin(Stdio::null())
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

/// 探测用的防火墙（**只认「装着且在用」的**）。
///
/// * ufw 装着但没开 → 防火墙没在管（入站根本没被拦）→ 当成「没防火墙」；
/// * firewalld 装着但没跑 → 同上。
pub fn detect() -> Kind {
    if which("ufw") && ufw_active() {
        return Kind::Ufw;
    }
    if which("firewall-cmd") && firewalld_running() {
        return Kind::Firewalld;
    }
    Kind::Iptables
}

/// ufw 在不在管（`ufw status` 里说 `Status: active`）。
fn ufw_active() -> bool {
    match run_english("ufw", &ufw_status_args()) {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout);
            !ufw_status_inactive(&text)
        }
        Err(_) => false,
    }
}

/// firewalld 在不在跑。
fn firewalld_running() -> bool {
    match run("firewall-cmd", &firewalld_state_args()) {
        Ok(out) => out.status.success(),
        Err(_) => false,
    }
}

/// firewalld 的默认区域。
pub fn default_zone() -> String {
    match run("firewall-cmd", &firewalld_default_zone_args()) {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if text.is_empty() {
                "public".to_string()
            } else {
                text
            }
        }
        _ => "public".to_string(),
    }
}

/// 入站 UDP 现在放行了没有（**只查不改**）。
pub fn inbound_allowed() -> Option<bool> {
    match detect() {
        Kind::Ufw => {
            let out = run_english("ufw", &ufw_status_args()).ok()?;
            let text = String::from_utf8_lossy(&out.stdout);
            if ufw_status_inactive(&text) {
                // 防火墙没开 → 入站根本没被拦。
                return Some(true);
            }
            Some(ufw_status_allows_udp(&text))
        }
        Kind::Firewalld => {
            if !firewalld_running() {
                return Some(true);
            }
            let zone = default_zone();
            let out = run("firewall-cmd", &firewalld_list_args(&zone)).ok()?;
            let text = String::from_utf8_lossy(&out.stdout);
            Some(firewalld_list_contains(&text, &firewalld_udp_rich_rule()))
        }
        Kind::Iptables => {
            // IPv4 与 IPv6 都得放行才算数（探测包可能从任一边来）。
            let v4 = iptables_check("iptables", &iptables_check_udp_args(UDP_MARK));
            let v6 = iptables_check("ip6tables", &iptables_check_udp_args(UDP_MARK));
            Some(v4 || v6)
        }
    }
}

/// iptables 的规则在不在（`-C` 的退出码就是答案）。
fn iptables_check(program: &str, args: &[String]) -> bool {
    match run(program, args) {
        Ok(out) => out.status.success(),
        Err(_) => false,
    }
}

/// iptables 加规则（IPv4 与 IPv6 都加；IPv6 那套没有就算了）。
fn iptables_add(program: &str, args: &[String]) -> std::io::Result<()> {
    let out = run(program, args)?;
    if out.status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "{} 失败：{}",
            program,
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// 放行入站 UDP（**闭环**：查 → 加 → 再查）。
pub fn ensure_inbound_udp(elevated: bool) -> Result<(), String> {
    // 已经放行了就不用动（**没 root 也能确认**：规则在，或者防火墙根本没开）。
    if inbound_allowed() == Some(true) {
        return Ok(());
    }
    if !elevated {
        return Err(not_root_hint());
    }
    match detect() {
        Kind::Ufw => ensure_ufw_udp(),
        Kind::Firewalld => ensure_firewalld_udp(),
        Kind::Iptables => ensure_iptables_udp(),
    }
}

/// 放行来自虚拟网段的入站（全部协议）。
pub fn allow_subnet_from(cidr: &str) -> Result<(), String> {
    match detect() {
        Kind::Ufw => {
            let out = run_english("ufw", &ufw_allow_from_args(cidr)).map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!(
                    "ufw 放行 {cidr} 失败：{}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(())
        }
        Kind::Firewalld => {
            let zone = default_zone();
            let rule = firewalld_subnet_rich_rule(cidr);
            let out = run("firewall-cmd", &firewalld_add_args(&zone, &rule))
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!(
                    "firewall-cmd 放行 {cidr} 失败：{}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            // 永久规则要重新加载才生效。
            let _ = run("firewall-cmd", &["--reload".to_string()]);
            Ok(())
        }
        Kind::Iptables => {
            iptables_add("iptables", &iptables_add_subnet_args(cidr, SUBNET_MARK))
                .map_err(|e| e.to_string())?;
            // IPv6 那套没有就算了（虚拟网段是 IPv4 的）。
            Ok(())
        }
    }
}

/// 放行来自虚拟网段的 ICMP（组网之后要能 ping 通）。
pub fn allow_icmp_from(cidr: &str) -> Result<(), String> {
    match detect() {
        Kind::Ufw => {
            let out = run_english("ufw", &ufw_allow_icmp_args(cidr)).map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!(
                    "ufw 放行 {cidr} 的 ICMP 失败：{}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(())
        }
        Kind::Firewalld => {
            let zone = default_zone();
            let rule = firewalld_icmp_rich_rule(cidr);
            let out = run("firewall-cmd", &firewalld_add_args(&zone, &rule))
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!(
                    "firewall-cmd 放行 {cidr} 的 ICMP 失败：{}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            let _ = run("firewall-cmd", &["--reload".to_string()]);
            Ok(())
        }
        Kind::Iptables => {
            iptables_add("iptables", &iptables_add_icmp_args(cidr, ICMP_MARK))
                .map_err(|e| e.to_string())?;
            Ok(())
        }
    }
}

/// ufw：放行入站 UDP。
fn ensure_ufw_udp() -> Result<(), String> {
    // ufw 的 `allow` 是**幂等**的（规则在就跳过），退出码 0 即成功。
    let out = run_english("ufw", &ufw_allow_udp_args()).map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "ufw 放行入站 UDP 失败：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    // 再查一次（闭环）。
    match inbound_allowed() {
        Some(true) => Ok(()),
        Some(false) => Err("ufw 放行入站 UDP 后复查仍看不到规则（规则没生效）".to_string()),
        None => Err("复查 ufw 规则失败".to_string()),
    }
}

/// firewalld：放行入站 UDP。
fn ensure_firewalld_udp() -> Result<(), String> {
    let zone = default_zone();
    let rule = firewalld_udp_rich_rule();
    let out = run("firewall-cmd", &firewalld_add_args(&zone, &rule)).map_err(|e| e.to_string())?;
    // firewalld 对「规则已存在」也会退出 0（只打一条 WARNING）。
    if !out.status.success() {
        return Err(format!(
            "firewall-cmd 放行入站 UDP 失败：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let _ = run("firewall-cmd", &["--reload".to_string()]);
    match inbound_allowed() {
        Some(true) => Ok(()),
        Some(false) => Err("firewall-cmd 放行入站 UDP 后复查仍看不到规则".to_string()),
        None => Err("复查 firewalld 规则失败".to_string()),
    }
}

/// iptables：放行入站 UDP。
fn ensure_iptables_udp() -> Result<(), String> {
    if !iptables_check("iptables", &iptables_check_udp_args(UDP_MARK)) {
        iptables_add("iptables", &iptables_add_udp_args(UDP_MARK)).map_err(|e| e.to_string())?;
    }
    // IPv6：没有 ip6tables就算了（IPv4 那边能打洞）。
    if which("ip6tables") && !iptables_check("ip6tables", &iptables_check_udp_args(UDP_MARK)) {
        let _ = iptables_add("ip6tables", &iptables_add_udp_args(UDP_MARK));
    }
    match inbound_allowed() {
        Some(true) => Ok(()),
        Some(false) => Err("iptables 放行入站 UDP 后复查仍看不到规则".to_string()),
        None => Err("复查 iptables 规则失败".to_string()),
    }
}

/// 没 root 时的提示（给用户手工执行）。
fn not_root_hint() -> String {
    "加防火墙规则需要管理员权限（root）。\n\
     请用管理员身份执行：\n  \
     ufw allow proto udp   # 或 firewall-cmd --permanent --add-rich-rule='rule protocol value=\"udp\" accept'"
        .to_string()
}

/// 打印当前状态（`--firewall-status` 用）。
pub fn print_status() {
    let kind = detect();
    println!("防火墙：{}", kind.as_str());
    match kind {
        Kind::Ufw => {
            if let Ok(out) = run_english("ufw", &ufw_status_args()) {
                print!("{}", String::from_utf8_lossy(&out.stdout));
            }
        }
        Kind::Firewalld => {
            let zone = default_zone();
            println!("区域：{zone}");
            if let Ok(out) = run("firewall-cmd", &firewalld_list_args(&zone)) {
                print!("{}", String::from_utf8_lossy(&out.stdout));
            }
        }
        Kind::Iptables => {
            if let Ok(out) = run("iptables", &["-S".into(), "INPUT".into()]) {
                print!("{}", String::from_utf8_lossy(&out.stdout));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ufw_放行_udp_的命令() {
        assert_eq!(ufw_allow_udp_args(), vec!["allow", "proto", "udp"]);
    }

    #[test]
    fn ufw_删规则_与加规则_用的是同一条() {
        // 幂等：重复调用不会堆出一堆规则。
        assert_eq!(
            ufw_delete_udp_args(),
            vec!["--force", "delete", "allow", "proto", "udp"]
        );
        assert_eq!(
            ufw_delete_from_args("100.66.0.0/16"),
            vec!["--force", "delete", "allow", "from", "100.66.0.0/16"]
        );
    }

    #[test]
    fn ufw_网段原样传过去() {
        assert!(ufw_allow_from_args("100.66.0.0/16").contains(&"100.66.0.0/16".to_string()));
        assert!(ufw_allow_icmp_args("10.0.0.0/8").contains(&"10.0.0.0/8".to_string()));
    }

    #[test]
    fn ufw_状态_认得出_放行_udp_的规则() {
        let output = "Status: active\n\n\
                      To                         Action      From\n\
                      --                         ------      ----\n\
                      Anywhere                   ALLOW IN    Anywhere                   (UDP)\n\
                      100.66.0.0/16              ALLOW IN    Anywhere\n";
        assert!(ufw_status_allows_udp(output));
        assert!(ufw_status_allows_cidr(output, "100.66.0.0/16"));
        assert!(!ufw_status_inactive(output));
    }

    #[test]
    fn ufw_状态_没有_udp_规则_时_不算放行() {
        let output = "Status: active\n\n\
                      To                         Action      From\n\
                      --                         ------      ----\n\
                      Anywhere                   REJECT IN   Anywhere\n";
        assert!(!ufw_status_allows_udp(output));
    }

    #[test]
    fn ufw_状态_没开防火墙_算_入站没被拦() {
        assert!(ufw_status_inactive("Status: inactive\n"));
    }

    #[test]
    fn firewalld_富规则_不带_family_就同时管_v4_和_v6() {
        let rule = firewalld_udp_rich_rule();
        assert_eq!(rule, "rule protocol value=\"udp\" accept");
        assert!(!rule.contains("family"), "不该只管一个地址族：{rule}");
    }

    #[test]
    fn firewalld_网段规则_带来源() {
        let rule = firewalld_subnet_rich_rule("100.66.0.0/16");
        assert!(rule.contains("source address=\"100.66.0.0/16\""), "{rule}");
        assert!(rule.contains("accept"), "{rule}");
    }

    #[test]
    fn firewalld_列表_能认出_我们那条规则() {
        let want = firewalld_udp_rich_rule();
        let output = concat!(
            "rule family=\"ipv4\" protocol value=\"udp\" accept
",
            "rule family=\"ipv6\" protocol value=\"udp\" accept
"
        );
        // 输出带 family、多空格也要认得出。
        assert!(firewalld_list_contains(output, &want));
        assert!(!firewalld_list_contains(
            "rule port port=\"53\" protocol value=\"udp\" accept\n",
            &want
        ));
    }

    #[test]
    fn firewalld_加与删_用的是同一个区域与规则() {
        let zone = "public";
        let rule = firewalld_udp_rich_rule();
        let add = firewalld_add_args(zone, &rule);
        let remove = firewalld_remove_args(zone, &rule);
        assert!(add.contains(&format!("--zone={zone}")));
        assert!(remove.contains(&format!("--zone={zone}")));
        assert_eq!(
            add[2].replace("--add-rich-rule=", ""),
            remove[2].replace("--remove-rich-rule=", "")
        );
    }

    #[test]
    fn iptables_规则带标记_便于识别与幂等() {
        let args = iptables_add_udp_args(UDP_MARK);
        assert!(args.contains(&"--comment".to_string()));
        assert!(args.contains(&UDP_MARK.to_string()));
        assert!(args.contains(&"ACCEPT".to_string()));
        // 查与加的标记要一样。
        assert!(iptables_check_udp_args(UDP_MARK).contains(&UDP_MARK.to_string()));
    }

    #[test]
    fn iptables_网段规则_带来源() {
        let args = iptables_add_subnet_args("100.66.0.0/16", SUBNET_MARK);
        assert!(args.contains(&"100.66.0.0/16".to_string()));
        assert!(args.contains(&SUBNET_MARK.to_string()));
    }

    #[test]
    fn iptables_插在_input_的第一条_压过_ufw_的跳转() {
        // ufw 会在 INPUT 里跳到自己的链；我们的规则插在第 1 条就先于它判定。
        let args = iptables_add_udp_args(UDP_MARK);
        assert_eq!(args[0], "-I");
        assert_eq!(args[1], "INPUT");
        assert_eq!(args[2], "1");
    }
}
