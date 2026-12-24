//! Windows 防火墙放行。
//!
//! 打洞全靠**入站** UDP：对端的探测包是凭空打进来的，不属于任何出站流量的回包，
//! 而 Windows Defender 防火墙默认策略是「入站阻止」。
//! 于是会出现一个很有迷惑性的现象：
//!
//! * 会合服务器推过来的 `/Y`、`/P` 能收到（它们是出站流量的回包，防火墙自动放行）；
//! * 对端发来的 `/PP` 一个都收不到（纯入站，被拦）。
//!
//! 表现就是「双方都发了几千个探测包，收到对端探测 0 次」。
//!
//! 本模块在启动时给当前程序加一条**按程序**的入站 UDP 放行规则
//! （按程序而不是按端口：端口每次运行都变，按端口会留下一堆垃圾规则）。
//! 需要管理员权限时走一次 UAC 提权。

/// 防火墙处理策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirewallMode {
    /// 需要时自动放行（默认）。
    Auto,
    /// 总是检查并放行。
    On,
    /// 完全不碰防火墙。
    Off,
}

impl FirewallMode {
    /// 解析命令行取值。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "auto" => Some(FirewallMode::Auto),
            "on" => Some(FirewallMode::On),
            "off" => Some(FirewallMode::Off),
            _ => None,
        }
    }

    /// 命令行取值。
    pub fn as_str(self) -> &'static str {
        match self {
            FirewallMode::Auto => "auto",
            FirewallMode::On => "on",
            FirewallMode::Off => "off",
        }
    }
}

/// 确保当前程序的入站 UDP 不被防火墙拦截。
///
/// **这是个闭环**：查 → 加 → **再查**。加完必须再查一次才算数
/// （以前只管「加过了」就算成功，还靠一个本地标记文件记住 ——
/// 标记文件会把「没真加上」记成「加上了」，于是日志一直说「已放行」，
/// 而系统里根本没有规则，对端的探测包全被拦掉，打洞永远失败）。
///
/// `elevated` = 当前进程是不是提权的：
///
/// * **提权**（Windows 服务 / 管理员进程）→ 直接加规则，
///   **不弹 UAC**（服务跑在会话 0，根本没有桌面可以弹）；
/// * **未提权** → 先试直接加，不行再弹一次 UAC（**等结果**）。
///
/// 失败不致命（程序照样能跑，只是打不通），返回一句给人看的说明。
pub fn ensure_inbound_udp(mode: FirewallMode, elevated: bool) -> Result<(), String> {
    if mode == FirewallMode::Off {
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    {
        windows::ensure(mode, elevated)
    }
    #[cfg(target_os = "linux")]
    {
        linux::ensure_inbound_udp(elevated)
    }
    #[cfg(target_os = "macos")]
    {
        macos::ensure_inbound_udp(elevated)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = elevated;
        Ok(())
    }
}

/// 当前程序的入站 UDP 是否已被防火墙放行（查系统的**真实**规则）。
///
/// * `Some(true / false)` —— 查到了（Windows）。
/// * `None` —— **这个平台没有「按程序放行」这回事**（Linux / macOS）。
///
/// **`None` 不是「没放行」，也不是「已放行」**：非 Windows 上我们根本
/// 没有「按程序放行」的能力，查不出规则的真实状态。以前这里直接返回
/// `true`，界面于是显示「防火墙：已放行」——用户以为打不通是别的问题，
/// 实际上 Linux / macOS 上得手工放行入站 UDP。
///
/// 所以调用方要**保留原值**（[`crate::api::FirewallInfo::allowed`]），
/// 别拿 `false` 当答案（会误报「没放行」），也别拿 `true` 当答案
/// （会误报「已放行」）。
///
/// **不缓存**：COM 接口查一次只要 ~140 毫秒，缓存反而会给出过期的答案。
pub fn inbound_allowed() -> Option<bool> {
    #[cfg(target_os = "windows")]
    {
        Some(windows::rule_exists(&windows::exe_path()))
    }
    #[cfg(target_os = "linux")]
    {
        linux::inbound_allowed()
    }
    #[cfg(target_os = "macos")]
    {
        macos::inbound_allowed()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// 这个平台支不支持「按程序自动放行入站」。
///
/// * Windows：支持（[`ensure_inbound_udp`] 真的会加规则）。
/// * 其它：**不支持** —— [`ensure_inbound_udp`] 是空实现，
///   入站放行得用户自己按平台做（nftables / ufw / pf）。
pub fn supported() -> bool {
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    {
        true
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

/// 放行来自 `cidr` 的**全部入站流量**（Windows）。
///
/// 远程桌面（3389）、文件共享、SMB……都靠这条 —— 否则「能 ping 通、
/// 但连不上服务」。
///
/// 规则名固定为 [`SUBNET_RULE_NAME`]，**幂等**（先删同名再加）。
pub fn allow_subnet_from(cidr: &str) -> crate::error::Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::allow_subnet_from(cidr).map_err(crate::error::Error::Other)
    }
    #[cfg(target_os = "linux")]
    {
        linux::allow_subnet_from(cidr).map_err(crate::error::Error::Other)
    }
    #[cfg(target_os = "macos")]
    {
        macos::allow_subnet_from(cidr).map_err(crate::error::Error::Other)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = cidr;
        Ok(())
    }
}

/// 放行来自 `cidr` 的 ICMP 入站流量（Windows）。
///
/// 组网之后要能 `ping` 到对方的虚拟 IP，而 ICMP 是**入站**新连接，
/// Windows 防火墙默认策略是「入站阻止」——所以要专门开一条口子。
///
/// 规则名固定为 [`ICMP_RULE_NAME`]，**幂等**：先删同名规则（不存在就忽略），
/// 再加一条 —— 重复调用不会堆出一堆重复规则。
///
/// 非 Windows 平台返回 `Ok(())`（占位：Linux / macOS 以后再写）。
pub fn allow_icmp_from(cidr: &str) -> crate::error::Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::allow_icmp_from(cidr).map_err(crate::error::Error::Other)
    }
    #[cfg(target_os = "linux")]
    {
        linux::allow_icmp_from(cidr).map_err(crate::error::Error::Other)
    }
    #[cfg(target_os = "macos")]
    {
        macos::allow_icmp_from(cidr).map_err(crate::error::Error::Other)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = cidr;
        Ok(())
    }
}

/// ICMP 放行规则的名字（固定名，重复调用时覆盖而不是堆叠）。
pub const ICMP_RULE_NAME: &str = "meshlink-icmp";

/// 放行「虚拟网段入站（全部协议）」的规则名。
///
/// **为什么需要**：Windows 防火墙默认「入站阻止」。
/// 虚拟网卡通常被归到「公用网络」→ 从对方虚拟 IP 过来的流量（远程桌面 3389、
/// 文件共享、SMB……）全被拦掉 —— 表现是「能 ping 通但连不上服务」。
/// ICMP 那条规则只放行 ping，所以要另加一条放行整个网段的。
pub const SUBNET_RULE_NAME: &str = "meshlink-subnet";

/// `netsh` 命令的拼装（**纯函数**：测试里不真跑）。
///
/// 单独拆出来是为了能测「命令长什么样」而不去改真机的防火墙。
///
/// 放行虚拟网段入站（全部协议）的 netsh 参数（纯函数，测试用）。
#[cfg(any(target_os = "windows", test))]
pub(crate) mod subnet {
    /// 规则名。
    pub const RULE_NAME: &str = super::SUBNET_RULE_NAME;

    /// `netsh advfirewall firewall delete rule name=meshlink-subnet`
    pub fn delete_args() -> Vec<String> {
        vec![
            "advfirewall".to_string(),
            "firewall".to_string(),
            "delete".to_string(),
            "rule".to_string(),
            format!("name={RULE_NAME}"),
        ]
    }

    /// `netsh advfirewall firewall add rule name=meshlink-subnet dir=in
    /// action=allow remoteip=<cidr> profile=any`
    pub fn add_args(cidr: &str) -> Vec<String> {
        vec![
            "advfirewall".to_string(),
            "firewall".to_string(),
            "add".to_string(),
            "rule".to_string(),
            format!("name={RULE_NAME}"),
            "dir=in".to_string(),
            "action=allow".to_string(),
            format!("remoteip={cidr}"),
            "profile=any".to_string(),
        ]
    }
}

/// 注意：这里不带引号 —— 我们不走 shell，`Command::args` 直接把
/// `name=meshlink-icmp` 交给 `netsh`；带引号反而会让规则名字面上多两个引号。
#[cfg(any(target_os = "windows", test))]
pub(crate) mod icmp {
    /// 规则名。
    pub const RULE_NAME: &str = super::ICMP_RULE_NAME;

    /// `netsh advfirewall firewall delete rule name=meshlink-icmp`
    pub fn delete_args() -> Vec<String> {
        vec![
            "advfirewall".to_string(),
            "firewall".to_string(),
            "delete".to_string(),
            "rule".to_string(),
            format!("name={RULE_NAME}"),
        ]
    }

    /// `netsh advfirewall firewall add rule name=meshlink-icmp dir=in action=allow
    /// protocol=ICMPv4 remoteip=<cidr> profile=any`
    pub fn add_args(cidr: &str) -> Vec<String> {
        vec![
            "advfirewall".to_string(),
            "firewall".to_string(),
            "add".to_string(),
            "rule".to_string(),
            format!("name={RULE_NAME}"),
            "dir=in".to_string(),
            "action=allow".to_string(),
            "protocol=ICMPv4".to_string(),
            format!("remoteip={cidr}"),
            "profile=any".to_string(),
        ]
    }
}

/// 本平台**自动放行之外**还要提醒用户的事（`None` = 没有）。
///
/// macOS 上自动放行只管**发往本程序**的入站（打洞的探测包）；
/// **发往本机协议栈**的虚拟网段流量（文件共享、远程桌面之类）由系统的
/// pf 规则管 —— 那部分要用户在「系统设置 → 网络 → 防火墙」里开对应服务。
pub fn platform_note() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        Some(
            "macOS 上自动放行只管**发往本程序**的入站（打洞的探测包）；             虚拟网段上的服务（文件共享、远程桌面等）由系统的 pf 规则管，             需要的话在「系统设置 → 网络 → 防火墙」里开启对应服务。"
                .to_string(),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// 本平台**没法自动放行**时，给用户的手工指引。
///
/// * macOS：用 `pf`（本程序不碰 `pf.conf` —— 改坏系统的防火墙配置后果太大）；
/// * 其它平台：给个通用的说法。
pub fn manual_hint() -> String {
    #[cfg(target_os = "macos")]
    {
        // 用原始字符串：里面的引号不用转义。
        r#"macOS 上自动放行失败时，可以手工执行一次：
  sudo /usr/libexec/ApplicationFirewall/socketfilterfw --add <守护进程路径>

（虚拟网段上的服务另说：那些由 pf 规则管，在「系统设置 → 网络 → 防火墙」里开。）"#
            .to_string()
    }
    #[cfg(not(target_os = "macos"))]
    {
        "本平台没有「按程序放行」这回事：入站 UDP 得自己按平台放行\
         （Linux：ufw / firewall-cmd / nftables；macOS：pf），否则打不通直连（只能走中继）"
            .to_string()
    }
}

/// 打印防火墙放行状态（`--firewall-status` 用）。
pub fn print_status() {
    #[cfg(target_os = "windows")]
    {
        let path = windows::exe_path();
        println!("程序路径：{}", path.display());
        println!(
            "入站 UDP 放行：{}",
            if windows::rule_exists(&path) {
                "是"
            } else {
                "否（探测包会被拦掉，打洞必然失败）"
            }
        );
        windows::print_matching_rules(&path);
    }
    #[cfg(target_os = "linux")]
    {
        linux::print_status();
    }
    #[cfg(target_os = "macos")]
    {
        macos::print_status();
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        println!("本平台没有自动放行入站的能力，得自己按平台放行（nftables 等）。");
    }
}

#[cfg(any(target_os = "linux", test))]
mod linux;

#[cfg(any(target_os = "macos", test))]
mod macos;

#[cfg(target_os = "windows")]
mod windows {
    use super::*;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Command;

    /// 放行来自 `cidr` 的 ICMP 入站流量。
    ///
    /// 先删同名规则（不存在就忽略：删规则失败不是错误），
    /// 再加一条 —— 重复调用不会堆出一堆重复规则。
    pub(super) fn allow_icmp_from(cidr: &str) -> std::result::Result<(), String> {
        let deleted = Command::new("netsh").args(icmp::delete_args()).output();
        match &deleted {
            Ok(out) if !out.status.success() => {
                // 「规则不存在」是正常情况，不当错误。
                tracing::debug!(
                    "删防火墙规则 {} 没成功（可能本来就没有）：{}",
                    icmp::RULE_NAME,
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Err(err) => {
                tracing::debug!("删防火墙规则 {} 失败：{err}", icmp::RULE_NAME);
            }
            Ok(_) => {}
        }

        let out = Command::new("netsh")
            .args(icmp::add_args(cidr))
            .output()
            .map_err(|err| format!("跑 netsh 失败：{err}"))?;
        if out.status.success() {
            tracing::info!(
                "已放行来自 {cidr} 的 ICMP 入站流量（规则名 {}）",
                icmp::RULE_NAME
            );
            Ok(())
        } else {
            Err(format!(
                "加防火墙规则失败：{}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }

    /// 放行来自 `cidr` 的全部入站流量（先删同名规则再加，幂等）。
    pub(super) fn allow_subnet_from(cidr: &str) -> std::result::Result<(), String> {
        let deleted = Command::new("netsh").args(subnet::delete_args()).output();
        match &deleted {
            Ok(out) if !out.status.success() => {
                tracing::debug!(
                    "删防火墙规则 {} 没成功（可能本来就没有）：{}",
                    subnet::RULE_NAME,
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Err(err) => {
                tracing::debug!("删防火墙规则 {} 失败：{err}", subnet::RULE_NAME);
            }
            Ok(_) => {}
        }

        let out = Command::new("netsh")
            .args(subnet::add_args(cidr))
            .output()
            .map_err(|err| format!("跑 netsh 失败：{err}"))?;
        if out.status.success() {
            tracing::info!(
                "已放行来自 {cidr} 的入站流量（规则名 {}）",
                subnet::RULE_NAME
            );
            Ok(())
        } else {
            Err(format!(
                "加防火墙规则失败：{}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }

    /// 当前可执行文件路径（防火墙规则按它匹配）。
    pub(super) fn exe_path() -> PathBuf {
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("meshlinkd.exe"))
    }

    /// 已放行过的程序清单**不再需要**：现在每次都查系统的真实规则。
    ///
    /// （以前靠一个本地标记文件记住「加过了」—— 那个文件会把
    /// 「UAC 弹窗没被确认、规则其实没加上」记成「加上了」，
    /// 于是日志一直说「已放行」，而系统里根本没有规则。）
    ///
    /// 规则名：按文件名区分被控端 / 控制端。
    fn rule_name(path: &Path) -> String {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "meshlink".to_string());
        format!("meshlink {stem} UDP 入站放行")
    }

    /// 查系统里是否已经有针对本程序路径的入站放行规则。
    ///
    /// 这是**真实检测**（COM 接口，~140 毫秒）：
    /// 用户手动加过规则、或者换了 exe 路径，都能如实反映出来。
    pub(super) fn rule_exists(path: &Path) -> bool {
        let script = super::inbound_check_script(&path.display().to_string());
        Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .map(|out| {
                let text = String::from_utf8_lossy(&out.stdout);
                text.contains("ML_FW_ALLOWED")
            })
            .unwrap_or(false)
    }

    /// 打印系统里针对本程序的入站放行规则。
    pub(super) fn print_matching_rules(path: &Path) {
        let target = path.display();
        let script = format!(
            "$t = '{target}'; \
             Get-NetFirewallRule -Direction Inbound -Enabled True -ErrorAction SilentlyContinue \
             | Get-NetFirewallApplicationFilter -ErrorAction SilentlyContinue \
             | Where-Object {{ $_.Program -and ($_.Program -ieq $t) }} \
             | ForEach-Object {{ $_.InstanceID }} \
             | ForEach-Object {{ \
                 Get-NetFirewallRule -InstanceID $_ -ErrorAction SilentlyContinue \
                 | Select-Object DisplayName, Action, Profile \
                 | Format-Table -AutoSize | Out-String -Width 120 }}"
        );
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output();
        match out {
            Ok(out) => {
                let text = String::from_utf8_lossy(&out.stdout);
                if text.trim().is_empty() {
                    println!("（系统里没有针对本程序的入站规则）");
                } else {
                    println!("{text}");
                }
            }
            Err(e) => println!("查询规则失败：{e}"),
        }
    }

    /// 直接用 netsh 加规则（非提权；提权身份下也走这条）。
    ///
    /// **参数里不带内层引号**（见 [`super::inbound_add_args`]）。
    fn add_rule_direct(path: &Path, name: &str) -> bool {
        let args = super::inbound_add_args(name, &path.display().to_string());
        Command::new("netsh")
            .args(&args)
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    /// 通过 UAC 提权加规则：**等结果**。
    ///
    /// 以前是「拉起进程就算成功」，于是用户没点「是」时规则根本没加上，
    /// 程序却以为加好了 —— 防火墙把对端的探测包全拦掉，打洞永远失败。
    ///
    /// 提权身份下**不走这里**（见 [`super::needs_elevation`]）：
    /// Windows 服务跑在会话 0，**没有桌面可以弹 UAC**。
    fn add_rule_elevated(path: &Path, name: &str) -> bool {
        let script = super::inbound_add_elevated_script(name, &path.display().to_string());
        Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    /// 放行入站 UDP（闭环：查 → 加 → 再查）。
    pub(super) fn ensure(mode: FirewallMode, elevated: bool) -> Result<(), String> {
        if mode == FirewallMode::Off {
            return Ok(());
        }
        let path = exe_path();
        let name = rule_name(&path);

        // 1) 查系统的真实规则（用户可能已经手动加过）。
        if rule_exists(&path) {
            tracing::info!("防火墙已放行本程序的入站 UDP");
            return Ok(());
        }

        // 2) 直接加（提权身份下必成；未提权时有时也成）。
        if add_rule_direct(&path, &name) && rule_exists(&path) {
            tracing::info!("已为 {} 添加防火墙入站 UDP 放行规则", path.display());
            return Ok(());
        }

        // 3) 没成 → 弹一次 UAC 再试（**只有未提权时**）。
        if super::needs_elevation(elevated) {
            tracing::warn!("正在以管理员身份添加防火墙放行规则（会弹一次 UAC），请点「是」。");
            if add_rule_elevated(&path, &name) && rule_exists(&path) {
                tracing::info!(
                    "已为 {} 添加防火墙入站 UDP 放行规则（管理员授权）",
                    path.display()
                );
                return Ok(());
            }
        }

        // 4) 还是不行 → 说清楚，并给出手动执行的命令。
        Err(format!(
            "没能加上入站 UDP 放行规则，对端发来的探测包会被拦掉（打不通直连，只能走中继）。\n\
             请以管理员身份执行一次：\n  \
             netsh advfirewall firewall add rule name=\"{name}\" dir=in action=allow \
             program=\"{path}\" protocol=UDP localport=any enable=yes profile=any",
            name = name,
            path = path.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::icmp;
    /// 删规则的命令：固定名，重复调用时不会堆出一堆同名规则。
    #[test]
    fn icmp_delete_command_is_fixed_name() {
        assert_eq!(
            icmp::delete_args(),
            vec![
                "advfirewall",
                "firewall",
                "delete",
                "rule",
                "name=meshlink-icmp",
            ]
        );
    }

    /// 加规则的命令：入站、允许、ICMPv4、只对给定的网段开、任意配置文件。
    #[test]
    fn icmp_add_command_targets_cidr() {
        assert_eq!(
            icmp::add_args("100.66.0.0/16"),
            vec![
                "advfirewall",
                "firewall",
                "add",
                "rule",
                "name=meshlink-icmp",
                "dir=in",
                "action=allow",
                "protocol=ICMPv4",
                "remoteip=100.66.0.0/16",
                "profile=any",
            ]
        );
    }

    /// 幂等性：删命令与加命令用的是**同一个规则名**，
    /// 所以「先删后加」重复多少遍，系统里都只有一条规则。
    #[test]
    fn icmp_commands_share_the_same_rule_name() {
        let delete = icmp::delete_args();
        let add = icmp::add_args("0.0.0.0/0");
        let name = format!("name={}", icmp::RULE_NAME);
        assert!(delete.contains(&name), "删命令必须带规则名：{delete:?}");
        assert!(add.contains(&name), "加命令必须带规则名：{add:?}");
        assert_eq!(icmp::RULE_NAME, "meshlink-icmp");
    }

    /// 网段原样传给 netsh（不 trim、不改写）。
    #[test]
    fn icmp_cidr_is_passed_through() {
        assert!(icmp::add_args("100.66.0.0/16").contains(&"remoteip=100.66.0.0/16".to_string()));
        assert!(icmp::add_args("10.0.0.5").contains(&"remoteip=10.0.0.5".to_string()));
    }
}

#[cfg(test)]
mod subnet_rule_tests {
    use super::subnet;

    #[test]
    fn 放行整个网段的规则参数() {
        let args = subnet::add_args("100.66.0.0/16");
        let joined = args.join(" ");
        assert!(joined.contains("name=meshlink-subnet"), "{joined}");
        assert!(joined.contains("dir=in"), "{joined}");
        assert!(joined.contains("action=allow"), "{joined}");
        assert!(joined.contains("remoteip=100.66.0.0/16"), "{joined}");
        assert!(joined.contains("profile=any"), "{joined}");
    }

    #[test]
    fn 删规则的名字要对() {
        assert!(subnet::delete_args().contains(&"name=meshlink-subnet".to_string()));
    }
}

// ------------------------------------------------------------------ //
// 入站 UDP 放行（按程序）
// ------------------------------------------------------------------ //

/// 入站 UDP 放行规则的参数拼装（纯函数，好测）。
///
/// **值里有空格也不能加内层引号**。
///
/// 以前这里是 `program="C:\Program Files\...\meshlinkd.exe"`，
/// 而 Rust 的 `Command::args` 会把参数里的引号转义成 `\"` ——
/// netsh 不认这个转义，直接报「指定的 IP 地址或地址关键字无效」，
/// **规则根本没加上**（开发时路径无空格，所以一直没暴露）。
///
/// 正确做法：把整个 `key=value` 当作**一个**参数传过去
/// （Rust 会替含空格的参数加外层引号，netsh 收到的是一个完整的值）。
#[cfg(any(target_os = "windows", test))]
pub(crate) fn inbound_add_args(name: &str, program: &str) -> Vec<String> {
    vec![
        "advfirewall".to_string(),
        "firewall".to_string(),
        "add".to_string(),
        "rule".to_string(),
        format!("name={name}"),
        "dir=in".to_string(),
        "action=allow".to_string(),
        format!("program={program}"),
        "protocol=UDP".to_string(),
        "localport=any".to_string(),
        "enable=yes".to_string(),
        "profile=any".to_string(),
    ]
}

/// 提权加规则的 PowerShell 脚本（弹 UAC，**等结果**）。
///
/// **值里有空格时要加内层引号**：`Start-Process -ArgumentList` 会用空格
/// 把参数拼成一条命令行，不加引号就会被拆成好几个参数。
/// 内层引号在这里是**对的**（这是人手敲 netsh 时的写法），netsh 认。
#[cfg(any(target_os = "windows", test))]
pub(crate) fn inbound_add_elevated_script(name: &str, program: &str) -> String {
    let args = inbound_add_args(name, program)
        .iter()
        .map(|arg| {
            let quoted = if arg.contains(' ') {
                format!("\"{arg}\"")
            } else {
                arg.clone()
            };
            format!("'{}'", quoted.replace('\'', "''"))
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "$p = Start-Process -FilePath netsh -ArgumentList @({args}) -Verb RunAs -Wait -PassThru; \
         exit $p.ExitCode"
    )
}

/// 查规则的 PowerShell 脚本（**用 COM 接口**，快）。
///
/// **为什么不用 `Get-NetFirewallRule`**：那条管道要加载 NetSecurity 模块
/// 并枚举全部规则，在这台机器上要 37~185 秒（守护进程启动时同步查一次
/// 会把启动堵住）；COM 接口（`HNetCfg.FwPolicy2`）只要 ~140 毫秒。
///
/// 路径作为 PowerShell 的字符串字面量（单引号）传进去，空格不是问题。
#[cfg(any(target_os = "windows", test))]
pub(crate) fn inbound_check_script(program: &str) -> String {
    format!(
        "$t = {program}; \
         $pol = New-Object -ComObject HNetCfg.FwPolicy2; \
         $hit = $null; \
         foreach ($r in $pol.Rules) {{ \
           if ($r.Direction -eq 1 -and $r.Action -eq 1 -and $r.Enabled -and \
               $r.ApplicationName -and ($r.ApplicationName -ieq $t) -and \
               ($r.Protocol -eq 0 -or $r.Protocol -eq 17)) {{ $hit = $r; break }} \
         }}; \
         if ($hit) {{ 'ML_FW_ALLOWED' }} else {{ 'ML_FW_BLOCKED' }}",
        program = ps_string(program),
    )
}

/// PowerShell 的字符串字面量（单引号；里面的单引号写成两个）。
#[cfg(any(target_os = "windows", test))]
pub(crate) fn ps_string(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// 要不要弹 UAC（纯函数，好测）。
///
/// **提权身份下不弹**：Windows 服务跑在会话 0，**没有桌面可以弹**，
/// 而且本来就有权限 —— 直接加规则就行。
/// 未提权 → 先试直接加（有时也成），不行再弹。
pub fn needs_elevation(elevated: bool) -> bool {
    !elevated
}

#[cfg(test)]
mod inbound_rule_tests {
    use super::{inbound_add_args, inbound_add_elevated_script, inbound_check_script, ps_string};

    /// 加规则的参数：程序路径是**一个**参数，且不带内层引号。
    ///
    /// 带内层引号时 Rust 的 `Command::args` 会把它们转义成 `\"`，
    /// netsh 不认 → 报「指定的 IP 地址或地址关键字无效」，规则根本没加上。
    #[test]
    fn 加规则的参数不带内层引号() {
        let args = inbound_add_args(
            "meshlink meshlinkd UDP 入站放行",
            r"C:\Program Files\meshlink\resources\meshlinkd.exe",
        );
        let program = args
            .iter()
            .find(|a| a.starts_with("program="))
            .expect("有 program 参数");
        assert_eq!(
            program,
            r"program=C:\Program Files\meshlink\resources\meshlinkd.exe"
        );
        assert!(!program.contains('"'), "不能带内层引号：{program}");
        let name = args
            .iter()
            .find(|a| a.starts_with("name="))
            .expect("有 name 参数");
        assert_eq!(name, "name=meshlink meshlinkd UDP 入站放行");
        assert!(!name.contains('"'), "不能带内层引号：{name}");
    }

    /// 提权脚本：含空格的值要加引号（`Start-Process` 用空格拼命令行）。
    #[test]
    fn 提权脚本给含空格的值加引号() {
        let script = inbound_add_elevated_script(
            "meshlink meshlinkd UDP 入站放行",
            r"C:\Program Files\meshlink\resources\meshlinkd.exe",
        );
        assert!(
            script.contains(r#""name=meshlink meshlinkd UDP 入站放行""#),
            "{script}"
        );
        assert!(
            script.contains(r#""program=C:\Program Files\meshlink\resources\meshlinkd.exe""#),
            "{script}"
        );
        assert!(script.contains("-Verb RunAs"), "{script}");
        assert!(script.contains("-Wait"), "要等 UAC 的结果：{script}");
    }

    /// 检查脚本：路径当字符串字面量（单引号，单引号要转义）。
    #[test]
    fn 检查脚本把路径当字符串字面量() {
        let script = inbound_check_script(r"C:\Program Files\meshlinkd.exe");
        assert!(
            script.contains(r"'C:\Program Files\meshlinkd.exe'"),
            "{script}"
        );
        assert!(
            inbound_check_script(r"C:\a'b.exe").contains(r"'C:\a''b.exe'"),
            "单引号要转义"
        );
    }

    /// PowerShell 字符串字面量的转义。
    #[test]
    fn 字符串字面量里的单引号要写成两个() {
        assert_eq!(ps_string("abc"), "'abc'");
        assert_eq!(ps_string("a'b"), "'a''b'");
    }

    /// 提权决策：提权身份下不弹 UAC（服务在会话 0，没有桌面可弹）。
    #[test]
    fn 提权身份不弹_uac() {
        assert!(!super::needs_elevation(true));
        assert!(super::needs_elevation(false));
    }
}
