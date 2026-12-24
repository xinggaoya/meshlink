//! Windows 实现：拉起 helper（SYSTEM token 改会话）与命名管道 server。
//!
//! ## 这段代码为什么长这样
//!
//! 全部按**已实测的原型**写（2026-11-28 在本机验证过整条链路）：
//!
//! 1. `OpenProcessToken` 打开自己的令牌 —— **权限里必须有 `TOKEN_ADJUST_DEFAULT`**，
//!    缺了的话 `SetTokenInformation(TokenSessionId)` 会报 `0x80070005`（拒绝访问）。
//!    这是原型实测踩出来的（crossdesk 的 `CreateSessionSystemToken` 也带这个权限）。
//! 2. `DuplicateTokenEx` 复制成 **TokenPrimary**（`SecurityImpersonation` 级别）。
//! 3. `SetTokenInformation(TokenSessionId)` 把它搬到目标会话。
//! 4. `CreateProcessAsUser` + `STARTUPINFO.lpDesktop = "winsta0\\Winlogon"`
//!    —— helper 从诞生起就在安全桌面上。
//!
//! **不要**用 `WTSQueryUserToken`：那给的是登录用户的令牌，权限不足以进 Winlogon。

use std::ffi::c_void;

use meshlink_core::error::{Error, Result};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows::Win32::Security::{
    AdjustTokenPrivileges, DuplicateTokenEx, GetTokenInformation, ImpersonateLoggedOnUser,
    LookupPrivilegeValueW, RevertToSelf, LUID_AND_ATTRIBUTES, SECURITY_IMPERSONATION_LEVEL,
    SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_PRIVILEGES, TOKEN_ADJUST_SESSIONID,
    TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_PRIVILEGES, TOKEN_QUERY,
    TOKEN_TYPE,
};
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken, CREATE_NO_WINDOW,
    CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::System::WindowsProgramming::GetUserNameW;

use super::{helper_command_line, SecureHelperSpec};

/// `SECURITY_IMPERSONATION_LEVEL::SecurityImpersonation`（值 2）。
const SECURITY_IMPERSONATION: SECURITY_IMPERSONATION_LEVEL = SECURITY_IMPERSONATION_LEVEL(2);
/// `TOKEN_TYPE::TokenPrimary`（值 1）。
const TOKEN_PRIMARY: TOKEN_TYPE = TOKEN_TYPE(1);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// **Job Object 守卫**：持有期间 helper 正常跑；**本句柄关闭时**内核自动杀掉里面残留的 helper。
///
/// 之前在 `assign_to_kill_on_close_job` 里刚绑完就 `CloseHandle(job)` ——
/// 因为那是该 Job Object 的**唯一句柄**，关掉的瞬间内核立刻把刚拉起的 helper 杀死了！
/// 必须由会话（`SecureSession`）持有到会话结束（或守护进程退出由内核代关）。
pub struct HelperJob(HANDLE);

unsafe impl Send for HelperJob {}
unsafe impl Sync for HelperJob {}

impl Drop for HelperJob {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// 尝试开启当前进程令牌的 `SeTcbPrivilege`（跨会话改 `TokenSessionId` / `WTSQueryUserToken` 需要它）。
pub(crate) fn enable_tcb_privilege() {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
        .is_err()
        {
            return;
        }
        let name = wide("SeTcbPrivilege");
        let mut luid = windows::Win32::Foundation::LUID::default();
        if LookupPrivilegeValueW(None, PCWSTR(name.as_ptr()), &mut luid).is_ok() {
            let tp = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: SE_PRIVILEGE_ENABLED,
                }],
            };
            let _ = AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None);
        }
        let _ = CloseHandle(token);
    }
}

/// 拉起 helper：复制自己的（SYSTEM）令牌、改成目标会话、在 Winlogon 桌面上起进程。
///
/// **可执行文件必须是守护进程自己**（`spec.exe_path`）—— 它装在受保护路径下，
/// SYSTEM 绝不能加载用户可改写的代码。
///
/// 返回 [`HelperJob`] —— **调用方必须在会话存续期间一直持有它**。
pub fn spawn_helper(spec: &SecureHelperSpec) -> Result<Option<HelperJob>> {
    enable_tcb_privilege();
    unsafe {
        // 1) 打开自己的令牌（权限集里 `TOKEN_ADJUST_DEFAULT` 不能少）。
        let mut token = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ASSIGN_PRIMARY
                | TOKEN_DUPLICATE
                | TOKEN_QUERY
                | TOKEN_ADJUST_DEFAULT
                | TOKEN_ADJUST_SESSIONID,
            &mut token,
        )
        .map_err(|err| Error::Other(format!("打开进程令牌失败：{err}")))?;

        // 2) 复制成主令牌。
        let mut primary = HANDLE::default();
        let dup = DuplicateTokenEx(
            token,
            TOKEN_ASSIGN_PRIMARY
                | TOKEN_DUPLICATE
                | TOKEN_QUERY
                | TOKEN_ADJUST_DEFAULT
                | TOKEN_ADJUST_SESSIONID
                | TOKEN_IMPERSONATE,
            None,
            SECURITY_IMPERSONATION,
            TOKEN_PRIMARY,
            &mut primary,
        );
        let _ = CloseHandle(token);
        dup.map_err(|err| Error::Other(format!("复制主令牌失败：{err}")))?;

        // 3) 把令牌搬到目标会话。
        let sid = spec.session_id;
        let set = windows::Win32::Security::SetTokenInformation(
            primary,
            windows::Win32::Security::TokenSessionId,
            (&sid as *const u32).cast(),
            4,
        );
        if let Err(err) = set {
            let _ = CloseHandle(primary);
            return Err(Error::Other(format!(
                "设置令牌会话 ID 失败：{err}（会话 {sid}）"
            )));
        }

        // 4) 在 Winlogon 桌面上起进程（带 `CREATE_NO_WINDOW`，绝不在安全桌面上弹出黑框控制台）。
        let mut cmd = wide(&helper_command_line(spec));
        let desktop = wide(r"winsta0\Winlogon");
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_ptr() as *mut u16),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let created = CreateProcessAsUserW(
            Some(primary),
            PCWSTR::null(),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            None,
            None,
            &si,
            &mut pi,
        );
        let _ = CloseHandle(primary);
        match created {
            Ok(()) => {
                // **Job Object** —— 会话结束 drop `HelperJob` 或守护进程异常退出时，
                // 内核自动把 helper 一起收掉，杜绝孤儿特权进程。
                let job = match assign_to_kill_on_close_job(pi.hProcess) {
                    Ok(job) => Some(job),
                    Err(err) => {
                        tracing::warn!("helper 没能放进 Job Object：{err}");
                        None
                    }
                };
                let _ = CloseHandle(pi.hProcess);
                let _ = CloseHandle(pi.hThread);
                tracing::info!(
                    "安全桌面 helper 已拉起（pid={}，会话 {}，管道 {}）",
                    pi.dwProcessId,
                    spec.session_id,
                    spec.pipe_name
                );
                Ok(job)
            }
            Err(err) => Err(Error::Other(format!(
                "拉起安全桌面 helper 失败：{err}（会话 {}）",
                spec.session_id
            ))),
        }
    }
}

/// 把进程放进一个「**最后一个句柄关闭就杀光成员**」的 Job Object，并返回该句柄守卫。
pub fn assign_to_kill_on_close_job(process: HANDLE) -> Result<HelperJob> {
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null())
            .map_err(|err| Error::Other(format!("建 Job Object 失败：{err}")))?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if let Err(err) = ok {
            let _ = CloseHandle(job);
            return Err(Error::Other(format!("设置 Job Object 限制失败：{err}")));
        }
        if let Err(err) = AssignProcessToJobObject(job, process) {
            let _ = CloseHandle(job);
            return Err(Error::Other(format!(
                "把 helper 放进 Job Object 失败：{err}"
            )));
        }
        // **不能在这里关句柄**：谁持有 `HelperJob`，helper 就跟谁同生共死。
        Ok(HelperJob(job))
    }
}

/// 当前活动控制台会话 ID。
pub fn active_console_session() -> u32 {
    unsafe { WTSGetActiveConsoleSessionId() }
}

/// 当前进程的用户名（诊断用）。
pub fn current_user() -> String {
    unsafe {
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        if GetUserNameW(Some(PWSTR(buf.as_mut_ptr())), &mut len).is_ok() {
            String::from_utf16_lossy(&buf[..len as usize - 1])
        } else {
            "?".into()
        }
    }
}

/// 临时以某个登录用户的身份跑一段代码（给「以用户身份改显示设置」这类操作用）。
///
/// 守护进程本体在 Session 0，直接调用户态 API 会被拒；impersonate 之后
/// 就能以那个用户的身份调。
pub fn with_user_token<T>(session_id: u32, f: impl FnOnce() -> T) -> Result<T> {
    unsafe {
        let mut token = HANDLE::default();
        windows::Win32::System::RemoteDesktop::WTSQueryUserToken(session_id, &mut token)
            .map_err(|err| Error::Other(format!("取会话 {session_id} 的用户令牌失败：{err}")))?;
        let impersonated = ImpersonateLoggedOnUser(token);
        let _ = windows::Win32::Foundation::CloseHandle(token);
        if impersonated.is_err() {
            return Err(Error::Other(format!("模拟会话 {session_id} 的用户失败")));
        }
        let result = f();
        let _ = RevertToSelf();
        Ok(result)
    }
}

/// 释放一个由 COM / Win32 分配的内存块（`LocalFree` 的薄封装）。
pub fn free_local(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(ptr)));
        }
    }
}

/// 读一个令牌里的会话 ID（诊断用）。
pub fn token_session_id(token: HANDLE) -> u32 {
    unsafe {
        let mut sid = 0u32;
        let mut ret = 0u32;
        let _ = GetTokenInformation(
            token,
            windows::Win32::Security::TokenSessionId,
            Some((&mut sid as *mut u32).cast()),
            4,
            &mut ret,
        );
        sid
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use windows::Win32::Foundation::WAIT_TIMEOUT;
    use windows::Win32::System::Threading::WaitForSingleObject;

    /// **回归测试：`HelperJob` 持有期间子进程存活，`drop` 后子进程立即被内核终止**。
    ///
    /// 之前 `assign_to_kill_on_close_job` 里刚绑完就 `CloseHandle(job)`，
    /// 导致 helper 刚拉起微秒级就被内核杀掉，永远连不上命名管道。
    #[test]
    fn job_句柄持有期间子进程存活_释放后子进程被终止() {
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("拉起测试子进程");
        let raw = HANDLE(child.as_raw_handle());
        let job = assign_to_kill_on_close_job(raw).expect("绑定 Job Object");

        // 持有 `job` 期间，子进程必须仍然活着（等待 120ms 应超时）。
        let state_while_held = unsafe { WaitForSingleObject(raw, 120) };
        assert_eq!(
            state_while_held, WAIT_TIMEOUT,
            "持有 HelperJob 期间子进程不应被提前杀死"
        );

        // 释放 `job` → 内核关闭最后一个 Job 句柄 → 子进程应立即被杀。
        drop(job);
        let state_after_drop = unsafe { WaitForSingleObject(raw, 3_000) };
        assert_eq!(
            state_after_drop.0, 0,
            "释放 HelperJob 后子进程应被内核立即终止"
        );
        let _ = child.wait();
    }
}
