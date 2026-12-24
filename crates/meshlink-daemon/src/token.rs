//! 令牌的两目录方案。
//!
//! **问题**：守护进程跑在**提权**目录（Windows `%ProgramData%\meshlink`），
//! 而桌面端 / CLI 跑在**非提权**目录（Windows `%APPDATA%\meshlink`）——
//! 两个目录**不是同一个**，令牌只写一边的话，界面永远连不上守护进程。
//!
//! **做法**：守护进程启动时把令牌写**两份**：
//!
//! * 主目录：守护进程自己的数据目录（提权目录，或 `--data-dir` 指定的目录）；
//! * 镜像：当前用户的非提权目录（客户端读的那份，权限 `0600` / 仅当前用户可读）。
//!
//! 客户端按 core 的 [`meshlink_core::api::config::find_api_token`] 顺序找
//! （先提权目录后非提权目录），两边内容一样���随便哪边先找到都对。
//!
//! Windows 上还要给主目录那份加一条「当前用户可读」的 ACL
//! （`icacls <file> /grant "<user>:(R)"`）——`ProgramData` 里由管理员创建的文件
//! 不一定对普通用户可读。失败只记日志，不致命。
//!
//! **当前用户是谁**：Windows 上守护进程是以**当前用户**身份跑的（不是 SYSTEM），
//! 所以 `APPDATA` / `HOME` 指的就是那个用户 —— 直接用环境变量就行。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use meshlink_core::api;

use crate::error::Result;

/// 令牌安装的结果。
#[derive(Debug, Clone)]
pub struct Installed {
    /// 主目录（守护进程自己的数据目录）。
    pub primary_dir: PathBuf,
    /// 令牌（64 个 hex 字符）。
    pub token: String,
    /// 镜像目录（当前用户的非提权目录）；不需要镜像时是 `None`。
    pub mirror_dir: Option<PathBuf>,
    /// 镜像被跳过了（那儿已经有别人的令牌，没覆盖）。
    pub mirror_skipped: bool,
}

/// 把令牌装到两个目录。
///
/// * `primary_dir`：守护进程自己的数据目录（没有令牌就生成一份）。
/// * `user_dir`：当前用户的非提权目录（客户端读的那份）。
/// * `overwrite_mirror`：镜像目录里已经有**别的**令牌时要不要覆盖。
///   守护进程跑在默认（系统）模式下时覆盖 —— 它才是权威的那一份；
///   用了 `--data-dir` 的「便携 / 开发」实例不覆盖，免得把系统守护进程的
///   客户端令牌顶掉。
pub fn install(primary_dir: &Path, user_dir: &Path, overwrite_mirror: bool) -> Result<Installed> {
    fs::create_dir_all(primary_dir)?;
    // 没有就生成一份并写回（core 负责生成规则与 Unix 下的 0600 权限）。
    let token = api::config::api_token(primary_dir)?;
    let primary_path = api::paths::api_token_path(primary_dir);
    grant_read_to_current_user(&primary_path);
    // **以服务（SYSTEM）身份跑的时候**，「当前用户」就是 SYSTEM ——
    // 给它授权没有意义，桌面端（普通用户）就读不到令牌了。
    // 所以服务模式下额外给「本机交互式用户」读权限（令牌只在本机 127.0.0.1 的
    // 本地 API 上用，不对外网开放）。
    if running_as_system() {
        grant_read_to_interactive_users(&primary_path);
    }

    let mut mirror_skipped = false;
    let mirror_dir = if user_dir == primary_dir {
        None
    } else {
        Some(user_dir.to_path_buf())
    };

    if let Some(mirror) = &mirror_dir {
        fs::create_dir_all(mirror)?;
        let path = api::paths::api_token_path(mirror);
        let existing = fs::read_to_string(&path)
            .ok()
            .map(|text| text.trim().to_string());
        match existing.as_deref() {
            // 已经是同一份令牌：什么都不用做。
            Some(old) if old == token => {}
            // 别人的令牌：默认模式下覆盖，便携模式下不覆盖。
            Some(_) if !overwrite_mirror => {
                tracing::warn!(
                    "镜像目录 {} 里已经是另一份令牌，没覆盖（守护进程用的是 {}）",
                    mirror.display(),
                    primary_dir.display()
                );
                mirror_skipped = true;
            }
            _ => {
                write_private(&path, &token)?;
                grant_read_to_current_user(&path);
                tracing::info!("令牌已写到用户目录 {}", path.display());
            }
        }
    }

    Ok(Installed {
        primary_dir: primary_dir.to_path_buf(),
        token,
        mirror_dir,
        mirror_skipped,
    })
}

/// 写一个「只有当前用户能读」的文件。
fn write_private(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(content.as_bytes())?;
    file.flush()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// `icacls <file> /grant "<user>:(R)"` 的参数（纯函数，测试用）。
///
/// 不带引号：我们不走 shell，`Command` 会自动给带空格的参数加引号。
pub fn icacls_args(file: &Path, user: &str) -> Vec<String> {
    vec![
        file.to_string_lossy().into_owned(),
        "/grant".to_string(),
        format!("{user}:(R)"),
    ]
}

/// 当前用户名（`whoami` 的输出，例如 `DESKTOP\alice`）。
pub fn current_user() -> Option<String> {
    let out = std::process::Command::new("whoami").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// 给文件加一条「当前用户可读」的 ACL（Windows）。
///
/// 失败**不致命**（顶多客户端读不到令牌，日志里会说）。
#[cfg(target_os = "windows")]
fn grant_read_to_current_user(path: &Path) {
    let Some(user) = current_user() else {
        tracing::warn!("查不到当前用户名，没能给 {} 加读权限", path.display());
        return;
    };
    let args = icacls_args(path, &user);
    match std::process::Command::new("icacls").args(&args).output() {
        Ok(out) if out.status.success() => {
            tracing::debug!("已给 {} 授权当前用户 {} 可读", path.display(), user);
        }
        Ok(out) => {
            tracing::warn!(
                "给 {} 授权当前用户可读失败（不致命）：{}",
                path.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Err(err) => {
            tracing::warn!("跑 icacls 失败（不致命）：{err}");
        }
    }
}

/// 非 Windows：文件权限靠 `0600` 就够了。
#[cfg(not(target_os = "windows"))]
fn grant_read_to_current_user(path: &Path) {
    let _ = path;
}

/// 当前进程是不是 **SYSTEM**（Windows 服务的身份）。
///
/// 服务模式下「当前用户」= SYSTEM → 给它加 ACL 没用，
/// 要给**本机的交互式用户**加（桌面端就是普通用户跑）。
#[cfg(target_os = "windows")]
fn running_as_system() -> bool {
    current_user()
        .map(|user| user.to_ascii_lowercase().contains("system"))
        .unwrap_or(false)
}

#[cfg(not(target_os = "windows"))]
fn running_as_system() -> bool {
    false
}

/// 给文件加一条「本机交互式用户可读」的 ACL
/// （`icacls <file> /grant "BUILTIN\Interactive Users:(R)"`）。
///
/// **什么时候用**：守护进程以 **SYSTEM** 身份跑（Windows 服务）时，
/// 「当前用户」就是 SYSTEM —— 只给它授权的话，桌面端（普通用户）读不到令牌，
/// 界面永远连不上。
///
/// **为什么是「交互式用户」而不是「所有用户」**：
/// `BUILTIN\Users` 里包含**所有**本机账号 —— 网络登录的账号、跑服务的账号
/// 都在里面。令牌能干什么？它能调用守护进程的本地 API（提权的那一半）——
/// 于是「能读到令牌」等于「能指挥一个 SYSTEM 权限的进程」。
///
/// `BUILTIN\Interactive Users` 只包含**本机交互登录**的用户：
/// 域账号走网络登录（RDP / 域登录）时不在里面，服务账号也不在。
///
/// **剩余风险**（还没根治）：本机上任何交互登录的用户都能读到令牌。
/// 彻底解决要按 SID 单独授权（或者干脆换成**命名管道** + 按用户 ACL），
/// 那需要 Windows 专用的会话枚举 —— 见 `docs/HANDOFF.md`。
#[cfg(target_os = "windows")]
fn grant_read_to_interactive_users(path: &Path) {
    let args = icacls_args(path, r"BUILTIN\Interactive Users");
    match std::process::Command::new("icacls").args(&args).output() {
        Ok(out) if out.status.success() => {
            tracing::debug!("已给 {} 授权本机交互式用户可读", path.display());
        }
        Ok(out) => {
            tracing::warn!(
                "给 {} 授权交互式用户可读失败（不致命）：{}",
                path.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Err(err) => {
            tracing::warn!("跑 icacls 失败（不致命）：{err}");
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn grant_read_to_interactive_users(path: &Path) {
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 令牌写两份：主目录 + 用户目录，内容一样。
    #[test]
    fn token_is_written_to_both_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join("primary");
        let user = dir.path().join("user");

        let installed = install(&primary, &user, true).unwrap();

        assert_eq!(installed.token.len(), 64, "令牌必须是 64 个 hex 字符");
        assert!(installed.token.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(installed.mirror_dir.as_deref(), Some(user.as_path()));
        assert!(!installed.mirror_skipped);

        let primary_text = fs::read_to_string(api::paths::api_token_path(&primary)).unwrap();
        let user_text = fs::read_to_string(api::paths::api_token_path(&user)).unwrap();
        assert_eq!(primary_text.trim(), installed.token);
        assert_eq!(user_text.trim(), installed.token, "两边必须是同一份令牌");
    }

    /// 重复调用不会换令牌（也不会多写一份不一样的）。
    #[test]
    fn install_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join("primary");
        let user = dir.path().join("user");

        let first = install(&primary, &user, true).unwrap();
        let second = install(&primary, &user, true).unwrap();
        assert_eq!(first.token, second.token);
    }

    /// 便携模式（`--data-dir`）：不覆盖用户目录里别人的令牌。
    #[test]
    fn portable_mode_does_not_overwrite_a_foreign_token() {
        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join("primary");
        let user = dir.path().join("user");
        fs::create_dir_all(&user).unwrap();
        fs::write(api::paths::api_token_path(&user), "a".repeat(64)).unwrap();

        let installed = install(&primary, &user, false).unwrap();
        assert!(installed.mirror_skipped);
        assert_eq!(
            fs::read_to_string(api::paths::api_token_path(&user)).unwrap(),
            "a".repeat(64),
            "别人的令牌不能被覆盖"
        );
        assert_eq!(
            fs::read_to_string(api::paths::api_token_path(&primary)).unwrap(),
            installed.token
        );
    }

    /// 系统模式：用户目录里的旧令牌会被换成守护进程这份。
    #[test]
    fn system_mode_overwrites_a_stale_token() {
        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join("primary");
        let user = dir.path().join("user");
        fs::create_dir_all(&user).unwrap();
        fs::write(api::paths::api_token_path(&user), "a".repeat(64)).unwrap();

        let installed = install(&primary, &user, true).unwrap();
        assert!(!installed.mirror_skipped);
        assert_eq!(
            fs::read_to_string(api::paths::api_token_path(&user)).unwrap(),
            installed.token
        );
    }

    /// 主目录和用户目录是同一个时不用镜像。
    #[test]
    fn same_dir_needs_no_mirror() {
        let dir = tempfile::tempdir().unwrap();
        let installed = install(dir.path(), dir.path(), true).unwrap();
        assert!(installed.mirror_dir.is_none());
    }

    /// `icacls` 的参数拼装（不真跑）。
    #[test]
    fn icacls_args_are_stable() {
        let args = icacls_args(
            Path::new(r"C:\ProgramData\meshlink\api-token"),
            "DESKTOP\\alice",
        );
        assert_eq!(
            args,
            vec![
                r"C:\ProgramData\meshlink\api-token".to_string(),
                "/grant".to_string(),
                "DESKTOP\\alice:(R)".to_string(),
            ]
        );
    }
}
