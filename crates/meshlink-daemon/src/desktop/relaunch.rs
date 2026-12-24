//! **桌面端崩溃后由守护进程把它拉起来**（被控端不能因为一次崩溃就失联）。
//!
//! 桌面端是「被控」的唯一入口：它一崩，守护进程手里的宿主登记随之消失，主控端就再也连不上，
//! 除非有人走到那台机器跟前手动再打开。守护进程是 SYSTEM 服务，有资格（也有责任）兜这一底：
//!
//! * 桌面端**登记时**上报自己的可执行文件路径（`DesktopHostRegister.exe_path`）；
//! * 桌面端**主动退出**前调一次 `DesktopHostUnregister` —— 守护进程据此区分「自己走的」和「崩了」；
//! * 控制连接断开、又没有注销 → 等 2 秒（给注销留出先后手的余地）→ 按限频策略拉起。
//!
//! ## 安全边界
//!
//! * **只拉「安装包里的那一份」**：上报的路径必须与守护进程自己的位置对得上（见
//!   [`expected_desktop_exe`]），别的路径（开发目录、临时文件）一律不拉；
//! * **以登录用户自己的身份起**（`WTSQueryUserToken` + 用户环境块 + `winsta0\Default` 桌面），
//!   不提权、不换成 SYSTEM —— 崩溃前后是同一个进程身份；
//! * **限频**（[`RelaunchPolicy`]）：拉了又崩也不能变成无限重启。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use meshlink_core::error::{Error, Result};

/// 桌面端的文件名（安装包把它放在安装目录的根下）。
const DESKTOP_EXE: &str = "meshlink-desktop.exe";

/// 重启限频：这么长的窗口里最多拉几次。
#[derive(Debug)]
pub struct RelaunchPolicy {
    attempts: VecDeque<Instant>,
    /// 窗口内最多几次。
    pub max: usize,
    /// 窗口长度。
    pub window: Duration,
    /// 两次之间至少隔多久。
    pub min_gap: Duration,
}

impl Default for RelaunchPolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl RelaunchPolicy {
    /// 默认策略：10 分钟内最多 3 次，两次之间至少隔 5 秒。
    pub fn new() -> Self {
        Self {
            attempts: VecDeque::new(),
            max: 3,
            window: Duration::from_secs(600),
            min_gap: Duration::from_secs(5),
        }
    }

    /// 这次能不能拉；能就记一笔。窗口内次数用完、或距上一次太近 → 不拉。
    pub fn admit(&mut self, now: Instant) -> bool {
        while let Some(first) = self.attempts.front() {
            if now.duration_since(*first) > self.window {
                self.attempts.pop_front();
            } else {
                break;
            }
        }
        if self.attempts.len() >= self.max {
            return false;
        }
        let too_soon = self
            .attempts
            .back()
            .is_some_and(|last| now.duration_since(*last) < self.min_gap);
        if too_soon {
            return false;
        }
        self.attempts.push_back(now);
        true
    }
}

/// 守护进程旁边应有的桌面端路径。
///
/// 安装包的布局是 `<安装目录>/meshlink-desktop.exe` + `<安装目录>/resources/meshlinkd.exe`
/// （服务跑的是后者）；也兼容两个 exe 平级放在一起。
pub fn expected_desktop_exe(daemon_exe: &Path) -> Option<PathBuf> {
    let dir = daemon_exe.parent()?;
    let flat = dir.join(DESKTOP_EXE);
    if flat.is_file() {
        return Some(flat);
    }
    let nested = dir.parent()?.join(DESKTOP_EXE);
    nested.is_file().then_some(nested)
}

/// 桌面端上报的路径是不是「安装包里的那一份」。
///
/// 两边都取规范路径再比（大小写不敏感：Windows 路径不分大小写）。
pub fn is_expected_desktop_exe(reported: &str, daemon_exe: &Path) -> bool {
    let Some(expected) = expected_desktop_exe(daemon_exe) else {
        return false;
    };
    let Ok(reported) = std::fs::canonicalize(reported) else {
        return false;
    };
    let Ok(expected) = std::fs::canonicalize(expected) else {
        return false;
    };
    reported
        .to_string_lossy()
        .eq_ignore_ascii_case(&expected.to_string_lossy())
}

/// 把桌面端拉进指定会话（以登录用户的身份、在 `Default` 桌面上）。
#[cfg(windows)]
pub fn relaunch(exe: &Path, session_id: u32) -> Result<()> {
    use std::ffi::c_void;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows::Win32::System::RemoteDesktop::WTSQueryUserToken;
    use windows::Win32::System::Threading::{
        CreateProcessAsUserW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
    };

    /// 用完要关的句柄 / 要销毁的环境块（早退也不漏）。
    struct OwnedToken(HANDLE);
    impl Drop for OwnedToken {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    struct OwnedEnv(*mut c_void);
    impl Drop for OwnedEnv {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyEnvironmentBlock(self.0);
            }
        }
    }

    // `WTSQueryUserToken` 要 SeTcbPrivilege（SYSTEM 默认持有但未必启用）。
    crate::desktop::secure::windows_impl::enable_tcb_privilege();
    let exe_text = exe.to_string_lossy().to_string();
    let cwd = exe
        .parent()
        .map(|dir| dir.to_string_lossy().to_string())
        .unwrap_or_default();
    unsafe {
        let mut token = HANDLE::default();
        WTSQueryUserToken(session_id, &mut token).map_err(|err| {
            Error::Other(format!(
                "拿不到会话 {session_id} 的用户令牌（没人登录？）：{err}"
            ))
        })?;
        let token = OwnedToken(token);

        let mut env: *mut c_void = std::ptr::null_mut();
        CreateEnvironmentBlock(&mut env, Some(token.0), false)
            .map_err(|err| Error::Other(format!("建用户环境块失败：{err}")))?;
        let env = OwnedEnv(env);

        let exe_w = wide(&exe_text);
        let cwd_w = wide(&cwd);
        let desktop = wide(r"winsta0\Default");
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            // 普通桌面：桌面端是用户自己的程序，不是安全桌面 helper。
            lpDesktop: windows::core::PWSTR(desktop.as_ptr() as *mut u16),
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        let created = CreateProcessAsUserW(
            Some(token.0),
            PCWSTR(exe_w.as_ptr()),
            None,
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            Some(env.0),
            PCWSTR(cwd_w.as_ptr()),
            &startup,
            &mut process,
        );
        match created {
            Ok(()) => {
                let _ = CloseHandle(process.hProcess);
                let _ = CloseHandle(process.hThread);
                Ok(())
            }
            Err(err) => Err(Error::Other(format!("拉起桌面端失败：{err}"))),
        }
    }
}

/// 非 Windows：没有「会话 + 令牌」这套东西，明确说不支持。
#[cfg(not(windows))]
pub fn relaunch(_exe: &Path, _session_id: u32) -> Result<()> {
    Err(Error::Other("本平台不支持自动拉起桌面端".to_string()))
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 限频_窗口内次数用完就不拉() {
        let mut policy = RelaunchPolicy::new();
        let t0 = Instant::now();
        assert!(policy.admit(t0));
        assert!(policy.admit(t0 + Duration::from_secs(10)));
        assert!(policy.admit(t0 + Duration::from_secs(20)));
        // 第 4 次：窗口（10 分钟）内已经 3 次了。
        assert!(!policy.admit(t0 + Duration::from_secs(30)));
    }

    #[test]
    fn 限频_离上一次太近也不拉() {
        let mut policy = RelaunchPolicy::new();
        let t0 = Instant::now();
        assert!(policy.admit(t0));
        assert!(!policy.admit(t0 + Duration::from_secs(1)));
        assert!(policy.admit(t0 + Duration::from_secs(6)));
    }

    #[test]
    fn 限频_出了窗口次数清零() {
        let mut policy = RelaunchPolicy::new();
        let t0 = Instant::now();
        for second in [0u64, 10, 20] {
            assert!(policy.admit(t0 + Duration::from_secs(second)));
        }
        assert!(!policy.admit(t0 + Duration::from_secs(30)));
        // 最早那次出了窗口 → 又能拉了。
        assert!(policy.admit(t0 + Duration::from_secs(601)));
    }

    #[test]
    fn 期望路径按安装包布局算() {
        // 服务跑的是 <安装目录>/resources/meshlinkd.exe → 桌面端在上一级。
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path().join("meshlink");
        let resources = install.join("resources");
        std::fs::create_dir_all(&resources).unwrap();
        let daemon = resources.join("meshlinkd.exe");
        std::fs::write(&daemon, b"").unwrap();
        assert_eq!(
            expected_desktop_exe(&daemon),
            None,
            "桌面端不存在时不算（开发目录就是这样）"
        );
        let desktop = install.join(DESKTOP_EXE);
        std::fs::write(&desktop, b"").unwrap();
        assert_eq!(expected_desktop_exe(&daemon), Some(desktop.clone()));
        assert!(is_expected_desktop_exe(&desktop.to_string_lossy(), &daemon));
        // 大小写：**Windows 的路径不分大小写**，所以上报成大写也算同一个。
        //
        // 别的平台看文件系统 —— Linux 的默认文件系统**分**大小写，
        // 大写路径根本不存在（`canonicalize` 直接失败），自然不算。
        // 这条断言只对 Windows 成立（macOS 的 APFS 默认不分大小写，
        // 但也能被格式化成「分大小写」，写死会飘）。
        #[cfg(windows)]
        {
            let upper = desktop.to_string_lossy().to_uppercase();
            assert!(is_expected_desktop_exe(&upper, &daemon));
        }
        // 别处的同名程序不认。
        let elsewhere = dir.path().join("elsewhere").join(DESKTOP_EXE);
        std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        std::fs::write(&elsewhere, b"").unwrap();
        assert!(!is_expected_desktop_exe(
            &elsewhere.to_string_lossy(),
            &daemon
        ));
    }

    #[test]
    fn 两个_exe_平级放也认() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = dir.path().join("meshlinkd.exe");
        let desktop = dir.path().join(DESKTOP_EXE);
        std::fs::write(&daemon, b"").unwrap();
        std::fs::write(&desktop, b"").unwrap();
        assert_eq!(expected_desktop_exe(&daemon), Some(desktop.clone()));
    }
}
