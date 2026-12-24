//! 桌面状态探测（Windows）。
//!
//! **为什么在 helper 里探测**：守护进程跑在 Session 0，
//! `OpenInputDesktop` 拿到的是 **Session 0 自己的**输入桌面，看不到用户会话的
//! `Winlogon`。跨会话唯一可靠的信号是 WTS 会话状态；输入桌面名只能在
//! **用户会话内**的进程（helper）里查。

use meshlink_core::desktop::secure::{classify, SecureState};
use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::RemoteDesktop::{
    WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW, WTS_CURRENT_SERVER_HANDLE,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_READOBJECTS, UOI_NAME,
};

/// 一次探测的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesktopProbe {
    /// 当前输入桌面的名字（`Default` / `Winlogon` / …）。
    /// `None` = **读不到**（`OpenInputDesktop` 被拒 —— 安全桌面活跃时的典型现象）。
    pub input_desktop: Option<String>,
    /// WTS 报会话是否锁定（`None` = 查不到）。
    pub wts_locked: Option<bool>,
    /// 会话里有没有 `LogonUI.exe`。
    pub logonui_running: bool,
    /// 会话里有没有 `Consent.exe`（UAC 同意框）。
    pub consent_running: bool,
}

impl DesktopProbe {
    /// 判定成安全桌面状态（`None` = 保持上一状态）。
    pub fn state(&self) -> Option<SecureState> {
        classify(
            self.input_desktop.as_deref(),
            self.wts_locked,
            self.logonui_running,
            self.consent_running,
        )
    }
}

/// 探测一次桌面状态。
pub fn probe(session_id: u32) -> DesktopProbe {
    DesktopProbe {
        input_desktop: input_desktop_name(),
        wts_locked: wts_locked(session_id),
        logonui_running: process_running("LogonUI.exe"),
        consent_running: process_running("Consent.exe"),
    }
}

/// 当前输入桌面的名字。
///
/// 读不到（安全桌面活跃时 `OpenInputDesktop` 会返回 `ERROR_ACCESS_DENIED`）
/// 时返回 `None`。
pub fn input_desktop_name() -> Option<String> {
    unsafe {
        let desk = OpenInputDesktop(
            windows::Win32::System::StationsAndDesktops::DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_READOBJECTS,
        )
        .ok()?;
        let mut buf = [0u16; 256];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 2) as u32,
            Some(&mut needed),
        )
        .is_ok();
        let _ = CloseDesktop(desk);
        if !ok {
            return None;
        }
        let len = ((needed as usize / 2).min(buf.len())).saturating_sub(1);
        let name = String::from_utf16_lossy(&buf[..len])
            .trim_end_matches('\0')
            .to_string();
        if name.is_empty() {
            None
        } else {
            Some(name)
        }
    }
}

/// WTS 报会话是否锁定。
///
/// `WTS_SESSIONSTATE_LOCK` = 0，`WTS_SESSIONSTATE_UNLOCK` = 1。
pub fn wts_locked(session_id: u32) -> Option<bool> {
    unsafe {
        let mut buf = windows::core::PWSTR::null();
        let mut bytes = 0u32;
        let ok = WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session_id,
            WTSSessionInfoEx,
            &mut buf,
            &mut bytes,
        )
        .is_ok();
        if !ok || buf.is_null() {
            return None;
        }
        let info = &*(buf.0 as *const WTSINFOEXW);
        let flags = info.Data.WTSInfoExLevel1.SessionFlags;
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(
            buf.0 as *mut _,
        )));
        Some(flags == 0)
    }
}

/// 有没有某个进程在跑（按可执行文件名，不区分大小写）。
pub fn process_running(name: &str) -> bool {
    unsafe {
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let snapshot = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            Ok(handle) => handle,
            Err(_) => return false,
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = false;
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let exe: String = entry
                    .szExeFile
                    .iter()
                    .take_while(|c| **c != 0)
                    .map(|c| *c as u8 as char)
                    .collect();
                if exe.eq_ignore_ascii_case(name) {
                    found = true;
                    break;
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(snapshot);
        found
    }
}

/// 拼一个 `PCWSTR`（临时）。
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 桌面名的常量（便于调用方比较）。
pub mod desktop_names {
    /// 普通桌面（锁屏画面 LockApp 也在这里）。
    pub const DEFAULT: &str = "Default";
    /// 安全桌面（LogonUI 的密码框、UAC 同意框）。
    pub const WINLOGON: &str = "Winlogon";
}

/// 判断某个桌面名是不是安全桌面（纯函数，便于测试）。
pub fn is_secure_desktop(name: &str) -> bool {
    name.eq_ignore_ascii_case(desktop_names::WINLOGON)
}

/// 桌面名 → `PCWSTR`（诊断用）。
pub fn desktop_name_pcwstr(name: &str) -> PCWSTR {
    PCWSTR(wide(name).as_ptr())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 探测结果能判定出登录界面() {
        let probe = DesktopProbe {
            input_desktop: Some("Winlogon".into()),
            wts_locked: Some(true),
            logonui_running: true,
            consent_running: false,
        };
        assert_eq!(probe.state(), Some(SecureState::LogonUi));
    }

    #[test]
    fn 探测结果能判定出锁屏画面() {
        let probe = DesktopProbe {
            input_desktop: Some("Default".into()),
            wts_locked: Some(true),
            ..Default::default()
        };
        assert_eq!(probe.state(), Some(SecureState::LockApp));
    }

    #[test]
    fn 读不到输入桌面时保持上一状态() {
        let probe = DesktopProbe {
            input_desktop: None,
            wts_locked: Some(true),
            ..Default::default()
        };
        assert_eq!(probe.state(), None);
    }

    #[test]
    fn 安全桌面名判断不区分大小写() {
        assert!(is_secure_desktop("Winlogon"));
        assert!(is_secure_desktop("winlogon"));
        assert!(!is_secure_desktop("Default"));
    }

    #[test]
    fn 本机能探测出输入桌面() {
        // 本机此刻是什么桌面不重要 —— 只要能读到（或者明确读不到）就行。
        let name = input_desktop_name();
        eprintln!("当前输入桌面：{name:?}");
        let probe = probe(1);
        eprintln!("探测结果：{probe:?}");
    }
}
