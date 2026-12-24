//! 数据目录的「普通用户可读」权限（unix）。
//!
//! **为什么守护进程要管这件事**（2026-11-30 Linux 真机踩坑）：
//!
//! 桌面端与 CLI 是**普通用户**跑的，它们要读数据目录里的 `api-token`
//! 才能连上守护进程的本地 API。安装脚本把令牌做成「`meshlink` 组可读」
//! （见 `packaging/linux/install.sh` 的 `setup_access_group`），
//! 但 **systemd 的 `StateDirectory=` 会在每次启动时把状态目录 chown 回
//! `User=`/`Group=`（也就是 root:root）** —— 组权限就被抹掉了。
//!
//! 结果就是：服务明明在跑（`systemctl status meshlinkd` 是 active 的），
//! 桌面端却一直报「找不到本地 API 令牌文件」，
//! 普通用户跑 `meshlink devices` 也是 `Permission denied`。
//!
//! 所以：**守护进程启动时自己把组权限摆回去**（它跑在 root 上下文里，
//! chown / chmod 都能做）。组不存在就跳过（便携 / 开发模式），
//! 没提权也只记一条日志 —— 都不是致命错误。
//!
//! **Windows 没有这一套**：那边靠 ACL（见 `token.rs` 的
//! `grant_read_to_current_user` / `grant_read_to_interactive_users`）。

use std::path::Path;

/// 普通用户组的名字。
///
/// **与 `packaging/linux/install.sh` 里的 `ACCESS_GROUP` 一致** —— 两边必须同名，
/// 否则组读权限白设。
pub const ACCESS_GROUP: &str = "meshlink";

/// 数据目录该有的权限：组可读、其它人不可读。
pub const DIR_MODE: u32 = 0o750;

/// 令牌 / 日志 / 配置该有的权限：组可读、其它人不可读。
pub const FILE_MODE: u32 = 0o640;

/// 要摆成「组可读」的文件（相对数据目录）。
///
/// 不在列表里的文件（比如 `node-id`）保持 `0600` —— 它们不是客户端要读的。
pub const GROUP_READABLE_FILES: [&str; 3] = ["api-token", "meshlinkd.log", "config.json"];

/// 这个组在本机存不存在（存在 = 普通用户能通过它读令牌）。
pub fn group_exists(group: &str) -> bool {
    #[cfg(unix)]
    {
        lookup_gid(group).is_some()
    }
    #[cfg(not(unix))]
    {
        let _ = group;
        false
    }
}

/// 把数据目录与关键文件摆成「`meshlink` 组可读」。
///
/// **幂等**：每次守护进程启动都调一遍（systemd 每次启动都会重置状态目录的属主）。
///
/// 组不存在（便携 / 开发模式）→ 直接返回，什么都不改。
/// 不是 root → chown 失败，只记一条警告（不致命）。
pub fn ensure_group_readable(data_dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let Some(gid) = lookup_gid(ACCESS_GROUP) else {
            tracing::debug!(
                "本机没有 {ACCESS_GROUP} 组：数据目录 {} 的权限保持原样",
                data_dir.display()
            );
            return Ok(());
        };
        set_group(data_dir, gid);
        set_mode(data_dir, DIR_MODE)?;
        for name in GROUP_READABLE_FILES {
            let path = data_dir.join(name);
            if !path.is_file() {
                continue;
            }
            set_group(&path, gid);
            set_mode(&path, FILE_MODE)?;
        }
        tracing::info!(
            "数据目录 {} 已摆成 {ACCESS_GROUP} 组可读（组 {gid}）",
            data_dir.display()
        );
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = data_dir;
        // Windows 走 ACL（token.rs），这里什么都不做。
        Ok(())
    }
}

/// 查组名对应的 gid（查不到 = 组不存在）。
///
/// 用 `getgrnam` 而不是解析 `/etc/group` —— 组可能在 LDAP / NSS 里。
/// **只在启动时调一次**（`getgrnam` 返回的是静态缓冲区，不是线程安全的）。
#[cfg(unix)]
fn lookup_gid(group: &str) -> Option<u32> {
    let name = std::ffi::CString::new(group).ok()?;
    // SAFETY：`name` 是合法的 C 字符串，`getgrnam` 只读它。
    unsafe {
        let entry = libc::getgrnam(name.as_ptr());
        if entry.is_null() {
            None
        } else {
            Some((*entry).gr_gid as u32)
        }
    }
}

/// 把文件 / 目录的**组**改成 gid（属主不动）。
///
/// **失败不致命**：改组要么需要 CAP_CHOWN，要么需要「属主 + 自己是该组成员」。
/// 单元里的 `Group=meshlink` 让守护进程的主组就是那个组 —— 属主改组是允许的
/// （POSIX：属主可以把组改成自己所属的组）。
/// 两种条件都不满足时只记一条 debug 日志 —— 权限摆不平不该把守护进程带崩。
#[cfg(unix)]
fn set_group(path: &Path, gid: u32) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(raw) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    // SAFETY：`raw` 是合法的 C 字符串；uid 传 -1 表示「属主不动」。
    let rc = unsafe { libc::chown(raw.as_ptr(), u32::MAX as libc::uid_t, gid as libc::gid_t) };
    if rc != 0 {
        tracing::debug!(
            "改组失败（{} → {gid}）：{}",
            path.display(),
            std::io::Error::last_os_error()
        );
    }
}

/// 改权限位。
#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|err| format!("改权限失败（{} → {:o}）：{err}", path.display(), mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 组名与安装脚本一致() {
        // packaging/linux/install.sh 里的 ACCESS_GROUP。
        assert_eq!(ACCESS_GROUP, "meshlink");
    }

    #[test]
    fn 权限位不含其它人可读() {
        // 令牌 = 本机 meshlink 的控制权：其它人不该读到。
        assert_eq!(DIR_MODE & 0o007, 0);
        assert_eq!(FILE_MODE & 0o007, 0);
        // 组可读。
        assert_eq!(DIR_MODE & 0o040, 0o040);
        assert_eq!(FILE_MODE & 0o040, 0o040);
    }

    #[test]
    fn 要摆组权限的文件里有令牌() {
        assert!(GROUP_READABLE_FILES.contains(&"api-token"));
    }

    /// 查一个肯定不存在的组 → 查不到（不是报错，是「没有这个组」）。
    #[cfg(unix)]
    #[test]
    fn 不存在的组查不到() {
        assert!(lookup_gid("meshlink-group-that-does-not-exist").is_none());
    }

    /// 没提权 / 组不存在时不能把守护进程带崩。
    #[test]
    fn 摆权限不会把调用方带崩() {
        let dir = std::env::temp_dir().join("meshlink-access-test");
        // 目录不存在 → 结果是 Ok（组不存在就跳过）或 Err（改不了权限），
        // 但**不能 panic** —— 守护进程启动不能因为权限摆不平就起不来。
        let _ = ensure_group_readable(&dir.join("nope"));
    }
}
