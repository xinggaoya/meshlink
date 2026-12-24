//! Windows：提权启动一个程序（弹 UAC 同意框）。
//!
//! ## 为什么需要它
//!
//! 桌面端的 NSIS 安装包按 `installMode = "perMachine"` 打，
//! Tauri 的 NSIS 模板在 perMachine 下写的是 `RequestExecutionLevel admin`
//! → 安装包的清单里是 **`requireAdministrator`**。
//!
//! 桌面端本身是**普通用户进程**（见 `docs/deploy.md` · 权限模型：界面永远不提权）。
//! 用 `CreateProcess`（也就是 `std::process::Command`）直接启动这种 exe，
//! Windows 会返回 `ERROR_ELEVATION_REQUIRED`（740，「请求的操作需要提升」）——
//! 这是设计使然，不是偶发故障。
//!
//! ## 怎么解决
//!
//! 用 `ShellExecuteEx` + **`runas`** 动词：系统弹 UAC 同意框，
//! 用户点「是」之后安装器以管理员身份跑在**用户自己的会话**里
//! （界面可见；不是 session 0 那种看不见的黑窗）。
//! 提权的只有安装器进程，桌面端自己仍然不提权。
//!
//! 用户点「否」→ `ShellExecuteEx` 返回 `ERROR_CANCELLED`（1223），
//! 这里翻译成一句人话（见 [`describe_error`]）。

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::UI::Shell::{SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{Error, HRESULT, PCWSTR};

/// 提权启动一个程序（Windows 会弹 UAC 同意框）。
///
/// 成功 = **安装器已经起来了**（用户还要在安装器里自己点下一步）；
/// 用户拒绝 UAC、文件不存在等失败会返回一句人话。
pub fn spawn_elevated(path: &Path) -> Result<(), String> {
    let file = wide_os(path);
    let verb = wide_str("runas");
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY：`SHELLEXECUTEINFOW` 按 Windows 文档填好了必填字段
    // （`cbSize` / `lpVerb` / `lpFile` / `nShow`），宽字符串都在调用期间有效。
    unsafe { ShellExecuteExW(&mut info) }.map_err(|err| describe_error(&err))
}

/// 把系统错误翻译成人话。
fn describe_error(err: &Error) -> String {
    // 用户在 UAC 同意框上点了「否」：不是故障，是用户的选择。
    if err.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
        return "已取消安装（没有同意管理员权限提示）".to_string();
    }
    format!("{err}")
}

/// 路径转 UTF-16（带结尾的 0）。
///
/// 用 `OsStr` 而不是 `to_str`：路径里有非 UTF-8 字节时也不能启动失败。
fn wide_os(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 字符串转 UTF-16（带结尾的 0）。
fn wide_str(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 用户拒绝_uac_时给的是人话而不是错误码() {
        let err = Error::from_hresult(HRESULT::from_win32(ERROR_CANCELLED.0));
        let msg = describe_error(&err);
        assert!(msg.contains("已取消"), "实际是：{msg}");
        assert!(!msg.contains("1223"), "不该把错误码甩给用户：{msg}");
    }

    #[test]
    fn 别的错误照原样带出来() {
        let err = Error::from_hresult(HRESULT::from_win32(2u32));
        let msg = describe_error(&err);
        assert!(!msg.contains("已取消"), "实际是：{msg}");
    }

    #[test]
    fn 宽字符串带结尾的零() {
        let w = wide_str("runas");
        assert_eq!(w.last(), Some(&0));
        assert_eq!(String::from_utf16_lossy(&w[..w.len() - 1]), "runas");
    }

    #[test]
    fn 路径转宽字符串保留非_ascii_字符() {
        let w = wide_os(Path::new(r"C:\Users\小王\setup.exe"));
        assert_eq!(w.last(), Some(&0));
        assert_eq!(
            String::from_utf16_lossy(&w[..w.len() - 1]),
            r"C:\Users\小王\setup.exe"
        );
    }
}
