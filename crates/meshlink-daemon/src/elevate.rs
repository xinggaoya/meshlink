//! 判断当前进程是不是**提权**跑的。
//!
//! 数据目录按「提权与否」分家（Windows：提权是 `%ProgramData%\meshlink`，
//! 未提权是 `%APPDATA%\meshlink`），所以守护进程启动时得先知道自己是谁。
//!
//! ## Windows：走访问令牌的 `TokenElevation`
//!
//! **不要靠 `whoami /groups` 的输出**：那玩意儿跟着系统语言走，
//! 中文系统上匹配不到英文的 "deny only"，于是**没提权也被判成已提权** ——
//! 结果配置与令牌被写进了 `%ProgramData%`（普通用户读不到，界面连不上）。
//!
//! 现在走 Windows API：`OpenProcessToken` + `GetTokenInformation(TokenElevation)`，
//! 与语言无关，中英文系统都对得上。
//! 万一令牌拿不到（极少见），退到 `whoami` 的文本解析，
//! **匹配不到任何已知标记就按未提权算**（保守：数据目录落在用户目录里，肯定能写）。
//!
//! Unix 上看 `id -u` 是不是 0。

/// Administrators 组的 SID（Windows）。
pub const ADMIN_SID: &str = "S-1-5-32-544";

/// 「只用于拒绝」的标记（英文 + 中文）。
///
/// Windows 上未提权的管理员用户，Administrators 组会被标成
/// 「Deny only」（英文）/「仅拒绝」（中文）。
const DENY_MARKERS: &[&str] = &["deny only", "仅拒绝", "拒绝"];

/// 当前进程是不是提权跑的（Windows 管理员 / Unix root）。
pub fn is_elevated() -> bool {
    #[cfg(target_os = "windows")]
    {
        windows::is_elevated()
    }
    #[cfg(not(target_os = "windows"))]
    {
        unix::is_elevated()
    }
}

/// 从 `whoami /groups` 的输出里判断是不是提权跑的（纯函数，测试用；也是令牌查询失败时的兜底）。
///
/// 规则：找到 Administrators 组那一行 —— 里面有「只用于拒绝」的标记就是**没**提权
/// （未提权的管理员用户也是这个组的成员），否则就是提权了。
///
/// **匹配不到任何已知标记时按未提权算**（保守）。
pub fn parse_elevated(output: &str) -> bool {
    for line in output.lines() {
        if line.contains(ADMIN_SID) {
            let lower = line.to_ascii_lowercase();
            return !DENY_MARKERS
                .iter()
                .any(|marker| lower.contains(&marker.to_ascii_lowercase()));
        }
    }
    false
}

/// 从 `id -u` 的输出里判断是不是 root（纯函数，测试用）。
pub fn parse_uid(output: &str) -> bool {
    output.trim() == "0"
}

#[cfg(target_os = "windows")]
mod windows {
    use std::ffi::c_void;

    type Handle = *mut c_void;

    /// `TOKEN_QUERY`。
    const TOKEN_QUERY: u32 = 0x0008;
    /// `TokenElevation`（`TOKEN_INFORMATION_CLASS`）。
    ///
    /// 实测确认（`GetTokenInformation` 用 4 字节缓冲能一次成功、
    /// 返回的就是 `TOKEN_ELEVATION.TokenIsElevated`）。
    const TOKEN_ELEVATION: i32 = 20;

    unsafe extern "system" {
        fn GetCurrentProcess() -> Handle;
        fn OpenProcessToken(process: Handle, desired_access: u32, token: *mut Handle) -> i32;
        fn GetTokenInformation(
            token: Handle,
            info_class: i32,
            info: *mut c_void,
            info_len: u32,
            return_len: *mut u32,
        ) -> i32;
        fn CloseHandle(object: Handle) -> i32;
    }

    /// 当前进程是不是管理员（访问令牌是**完整**的管理员令牌）。
    ///
    /// 查不到令牌 → `None`（交给上层退到 `whoami` 解析）。
    pub(super) fn token_elevated() -> Option<bool> {
        unsafe {
            let mut token: Handle = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let mut elevation: u32 = 0;
            let mut returned: u32 = 0;
            let ok = GetTokenInformation(
                token,
                TOKEN_ELEVATION,
                (&mut elevation as *mut u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
                &mut returned,
            );
            CloseHandle(token);
            if ok == 0 {
                return None;
            }
            Some(elevation != 0)
        }
    }

    /// 提权与否：先问令牌，问不到再退到 `whoami`。
    pub(super) fn is_elevated() -> bool {
        match token_elevated() {
            Some(elevated) => elevated,
            None => {
                tracing::debug!("查访问令牌失败，退到 whoami /groups 的文本解析");
                whoami_elevated()
            }
        }
    }

    /// `whoami /groups` 的文本解析（兜底）。
    fn whoami_elevated() -> bool {
        let Ok(out) = std::process::Command::new("whoami")
            .args(["/groups"])
            .output()
        else {
            return false;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        super::parse_elevated(&text)
    }
}

#[cfg(not(target_os = "windows"))]
mod unix {
    use std::process::Command;

    pub(super) fn is_elevated() -> bool {
        let Ok(out) = Command::new("id").arg("-u").output() else {
            return false;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        super::parse_uid(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ELEVATED_OUTPUT: &str = "\
GROUP INFORMATION
------------------
BUILTIN\\Administrators  Alias  S-1-5-32-544  Mandatory group, Enabled by default, Group owner, Enable group
Everyone  Well-known group, Enabled by default, Mandatory group
";

    const NOT_ELEVATED_OUTPUT: &str = "\
GROUP INFORMATION
------------------
BUILTIN\\Administrators  Alias  S-1-5-32-544  Mandatory group, Group used for deny only
Everyone  Well-known group, Enabled by default, Mandatory group
";

    /// 中文 Windows 上 `whoami /groups` 的样子（Administrators 组被标成「仅拒绝」）。
    const NOT_ELEVATED_OUTPUT_ZH: &str = "\
组信息
------------------
BUILTIN\\Administrators  别名  S-1-5-32-544  强制组, 仅拒绝
Everyone  众所周知组, 已启用, 强制组
";

    #[test]
    fn elevated_group_line_means_elevated() {
        assert!(parse_elevated(ELEVATED_OUTPUT));
    }

    #[test]
    fn deny_only_means_not_elevated() {
        assert!(!parse_elevated(NOT_ELEVATED_OUTPUT));
    }

    /// 中文系统上的「仅拒绝」也要认出来（不然会误判成已提权）。
    #[test]
    fn 中文系统的仅拒绝也认得出来() {
        assert!(!parse_elevated(NOT_ELEVATED_OUTPUT_ZH));
    }

    #[test]
    fn unknown_output_means_not_elevated() {
        assert!(!parse_elevated(""));
        assert!(!parse_elevated("some other output"));
    }

    #[test]
    fn uid_zero_means_elevated() {
        assert!(parse_uid("0\n"));
        assert!(parse_uid(" 0 "));
        assert!(!parse_uid("1000\n"));
        assert!(!parse_uid(""));
    }

    /// Windows：令牌查询要能给出结论（不是 `None`）。
    ///
    /// 顺带守住 `TokenElevation` 的取值：类号错了的话
    /// `GetTokenInformation` 会因为缓冲不够而失败（返回 `None`）。
    #[cfg(target_os = "windows")]
    #[test]
    fn windows_token_elevation_is_readable() {
        let elevated = super::windows::token_elevated();
        assert!(
            elevated.is_some(),
            "查不到访问令牌：GetTokenInformation 的类号或调用方式不对"
        );
    }
}
