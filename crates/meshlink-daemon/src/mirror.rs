//! 客户端令牌镜像：把令牌写到**本机交互式用户**的数据目录里。
//!
//! **为什么要有这一套**（2026-11-30 Linux 真机踩坑）：
//!
//! 桌面端与 CLI 是**普通用户**跑的，它们找令牌的顺序是
//! 「提权目录 → 自己家目录里的非提权目录」（见 `core` 的
//! `api::config::find_api_token`）。也就是说，客户端要能在
//! **自己的家目录**里读到一份令牌。
//!
//! * Windows：守护进程是以**登录用户**身份跑的（不是 SYSTEM），
//!   `$APPDATA` 指着那个用户 → 镜像自然落在对的地方。
//!   守护进程以 SYSTEM 跑时另有 ACL 兜底（`token.rs` 的
//!   `grant_read_to_interactive_users`）。
//! * Linux / macOS：守护进程跑在 **systemd / launchd 里（root）**，
//!   `$HOME` 是 root 的家目录 → 镜像落到 `/root/...`，
//!   **桌面端永远找不到** → 界面报「找不到本地 API 令牌文件」，
//!   而服务明明在跑。
//!
//! **所以**：守护进程自己找出本机「交互式会话」的用户，
//! 把令牌镜像写进他们的数据目录（属主 = 那个用户，权限 `0600`）。
//!
//! **谁算「交互式用户」**：
//!
//! * Linux：`loginctl` 里 `Class=user` 且 `State=active` 的会话
//!   （本地图形 / 控制台会话；SSH 会话是 `Remote=yes`，不算）；
//! * macOS：控制台用户（`/dev/console` 的属主）。
//!
//! **风险**：拿到这份镜像 = 能调用守护进程的本地 API
//! = 能指挥这台机器上的 meshlink（与 Windows 那边给
//! `BUILTIN\Interactive Users` 授权是同一个取舍，见 `token.rs` 的说明）。
//! 权限是 `0600` + 属主是那个用户，别的用户读不到。
//!
//! **兜底**：组权限那套（`access` 模块 + 单元里的 `Group=meshlink`）
//! 仍然在 —— 它管的是**没有图形会话**的机器（NAS、SSH 登录）
//! 与**已经在跑**的旧会话（附加组要重新登录才生效）。

use std::path::PathBuf;
// 改属主 / 权限位只在 unix 上有（见 `set_owner` / `set_mode`）。
#[cfg(unix)]
use std::path::Path;

use meshlink_core::api;

/// 一次刷新间隔（秒）。
///
/// 会话列表很便宜（一次 `loginctl` 查询），但也不用太频繁 ——
/// 桌面端自己会重试连（几秒一次），镜像晚一分钟写也没关系。
pub const REFRESH_INTERVAL_SECS: u64 = 60;

/// 一个交互式用户的目标位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorTarget {
    /// 用户 id。
    pub uid: u32,
    /// 主组 id。
    pub gid: u32,
    /// 家目录。
    pub home: PathBuf,
    /// 客户端找令牌的那个目录（`<家目录>/.local/share/meshlink`）。
    pub data_dir: PathBuf,
}

/// 找出本机交互式用户（uid）。
///
/// 各平台不一样：
/// * Linux：`loginctl list-sessions` → 逐个 `show-session` 看 `Class` / `State`；
/// * macOS：控制台用户（`/dev/console` 的属主）；
/// * 其它：没有（返回空）。
pub fn interactive_user_uids() -> Vec<u32> {
    #[cfg(target_os = "linux")]
    {
        linux_session_uids()
    }
    #[cfg(target_os = "macos")]
    {
        macos_console_uid().into_iter().collect()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Vec::new()
    }
}

/// 本机交互式用户的镜像目标（去重、按 uid 排序）。
///
/// **只有 unix 有**（Windows 那边靠 ACL 给交互式用户授权，
/// 见 `token.rs` 的 `grant_read_to_interactive_users`）。
#[cfg(unix)]
pub fn mirror_targets() -> Vec<MirrorTarget> {
    let mut out: Vec<MirrorTarget> = Vec::new();
    for uid in interactive_user_uids() {
        if uid == 0 {
            // root 自己就是守护进程，不算。
            continue;
        }
        let Some((name, home)) = passwd_home(uid) else {
            continue;
        };
        let _ = name;
        let data_dir = api::paths::user_data_dir_in(&home);
        if out.iter().any(|t| t.uid == uid) {
            continue;
        }
        out.push(MirrorTarget {
            uid,
            gid: passwd_gid(uid).unwrap_or(uid),
            home,
            data_dir,
        });
    }
    out
}

/// 本机交互式用户的镜像目标（Windows 上没有这套机制）。
#[cfg(not(unix))]
pub fn mirror_targets() -> Vec<MirrorTarget> {
    Vec::new()
}

/// 读出本机守护进程数据目录里的令牌。
pub fn read_token() -> Option<String> {
    let dir = api::paths::data_dir(crate::elevate::is_elevated(), None);
    api::config::api_token(&dir).ok()
}

/// 刷新令牌镜像（**要有能写别人家目录的权限**）。
///
/// * Linux：守护进程跑在 systemd 里，能力集被砍到只剩 `CAP_NET_ADMIN`
///   —— **没有 `CAP_DAC_OVERRIDE`**，写不进用户的家目录（`0700`）。
///   所以请 systemd 拉起一个**全权的临时单元**来写（见 [`spawn_privileged_refresh`]）。
/// * macOS：launchd 的守护进程本来就是全权 root → 直接写。
///
/// 没有 systemd（容器里）→ 尽力直接写（成功与否看权限）。
pub fn refresh_user_mirrors() {
    #[cfg(target_os = "linux")]
    {
        if spawn_privileged_refresh() {
            return;
        }
        // systemd-run 不可用 → 尽力直接写（没权限就失败，无所谓）。
    }
    let Some(token) = read_token() else {
        tracing::warn!("读不到本机令牌，刷新不了镜像");
        return;
    };
    ensure_user_mirrors(&token);
}

/// 请 systemd 拉起一个**全权的临时单元**去写镜像。
///
/// **为什么要这样绕**：systemd 里跑着的守护进程能力集只有 `CAP_NET_ADMIN`
/// （见 `packaging/linux/meshlinkd.service`），写不进别人 `0700` 的家目录。
/// 而 `systemd-run` 起的临时单元由 **systemd 自己**拉起 —— 跑的是全权 root，
/// 能写进去。
///
/// （这个套路与 `service::linux` 的 `spawn_reinstall_job` 一样：
/// 「守护进程给自己装服务」必须交给脱离本进程的东西去做。）
///
/// 返回 true = 临时单元起起来了（写没写成由它自己负责）。
pub fn spawn_privileged_refresh() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let output = std::process::Command::new("systemd-run")
        .args(["--unit=meshlinkd-mirror", "--collect", "--quiet"])
        .arg(&exe)
        .arg("mirror")
        .output();
    match output {
        Ok(out) if out.status.success() => {
            tracing::debug!("已让临时单元去写令牌镜像");
            true
        }
        Ok(out) => {
            tracing::debug!(
                "起临时单元失败：{}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
            false
        }
        Err(err) => {
            tracing::debug!("跑 systemd-run 失败（容器里没有 systemd？）：{err}");
            false
        }
    }
}

/// 把令牌镜像写到每个交互式用户的数据目录里（Windows 上没有这套机制）。
#[cfg(not(unix))]
pub fn ensure_user_mirrors(_token: &str) -> usize {
    0
}

/// 把令牌镜像写到每个交互式用户的数据目录里。
///
/// **幂等**：内容一样就不重写（免得每分钟改一次 mtime）。
/// 单个用户失败**不影响别人**（只记一条日志）。
#[cfg(unix)]
pub fn ensure_user_mirrors(token: &str) -> usize {
    let targets = mirror_targets();
    if targets.is_empty() {
        tracing::debug!("本机没有交互式用户：不用写令牌镜像");
        return 0;
    }
    let mut written = 0usize;
    for target in targets {
        match write_mirror(&target, token) {
            Ok(true) => {
                written += 1;
                tracing::info!(
                    "令牌镜像已写到 {}（用户 uid {}）",
                    target.data_dir.display(),
                    target.uid
                );
            }
            Ok(false) => {}
            Err(err) => tracing::warn!(
                "给 uid {} 写令牌镜像失败（那个用户的客户端可能连不上守护进程）：{err}",
                target.uid
            ),
        }
    }
    written
}

/// 写一份镜像；返回 true = 这次真的写了。
#[cfg(unix)]
fn write_mirror(target: &MirrorTarget, token: &str) -> Result<bool, String> {
    // 目录：属主 = 那个用户，0700（别人的家目录里，不给别人进）。
    if !target.data_dir.is_dir() {
        std::fs::create_dir_all(&target.data_dir)
            .map_err(|err| format!("建目录 {} 失败：{err}", target.data_dir.display()))?;
        set_owner(&target.data_dir, target.uid, target.gid)?;
        set_mode(&target.data_dir, 0o700)?;
    }
    let path = target.data_dir.join(api::paths::API_TOKEN_FILE);
    // 已经是同一份令牌 → 什么都不用做。
    if let Ok(old) = std::fs::read_to_string(&path) {
        if old.trim() == token.trim() {
            return Ok(false);
        }
    }
    std::fs::write(&path, token.trim())
        .map_err(|err| format!("写 {} 失败：{err}", path.display()))?;
    set_owner(&path, target.uid, target.gid)?;
    set_mode(&path, 0o600)?;
    Ok(true)
}

/// 查用户的家目录与用户名（`getpwuid`）。
#[cfg(unix)]
fn passwd_home(uid: u32) -> Option<(String, PathBuf)> {
    use std::ffi::CStr;
    // SAFETY：指针只读；返回的静态缓冲区我们立刻拷走。
    unsafe {
        let pw = libc::getpwuid(uid as libc::uid_t);
        if pw.is_null() {
            return None;
        }
        let name = CStr::from_ptr((*pw).pw_name).to_string_lossy().to_string();
        let dir = CStr::from_ptr((*pw).pw_dir).to_string_lossy().to_string();
        if dir.is_empty() {
            return None;
        }
        Some((name, PathBuf::from(dir)))
    }
}

/// 查用户的主组 id。
#[cfg(unix)]
fn passwd_gid(uid: u32) -> Option<u32> {
    // SAFETY：指针只读。
    unsafe {
        let pw = libc::getpwuid(uid as libc::uid_t);
        if pw.is_null() {
            None
        } else {
            Some((*pw).pw_gid as u32)
        }
    }
}

/// 改属主（uid + gid）。
#[cfg(unix)]
fn set_owner(path: &Path, uid: u32, gid: u32) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let raw = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("路径里有 NUL：{}", path.display()))?;
    // SAFETY：`raw` 是合法的 C 字符串。
    let rc = unsafe { libc::chown(raw.as_ptr(), uid as libc::uid_t, gid as libc::gid_t) };
    if rc != 0 {
        return Err(format!(
            "改属主失败（{} → {uid}:{gid}）：{}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// 改权限位。
#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|err| format!("改权限失败（{} → {mode:o}）：{err}", path.display()))
}

// ------------------------------------------------------------------ //
// Linux：loginctl
// ------------------------------------------------------------------ //

#[cfg(target_os = "linux")]
mod linux {
    //! 用 `loginctl` 找「本机交互式会话」的用户。

    /// 列出所有会话 id（`loginctl list-sessions` 的第一列）。
    pub fn session_ids(output: &str) -> Vec<String> {
        output
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                if line.is_empty() {
                    return None;
                }
                let first = line.split_whitespace().next()?;
                // 表头（`SESSION UID …`）跳过。
                if first.eq_ignore_ascii_case("session") {
                    return None;
                }
                Some(first.to_string())
            })
            .collect()
    }

    /// 解析 `loginctl show-session` 的输出 → (Class, State, uid)。
    ///
    /// 输出形如：
    /// ```text
    /// Class=user
    /// Remote=yes
    /// State=active
    /// User=1000
    /// ```
    pub fn parse_session_props(output: &str) -> (String, String, Option<u32>) {
        let mut class = String::new();
        let mut state = String::new();
        let mut uid = None;
        for line in output.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "Class" => class = value.trim().to_string(),
                "State" => state = value.trim().to_string(),
                "User" => uid = value.trim().parse::<u32>().ok(),
                _ => {}
            }
        }
        (class, state, uid)
    }

    /// 是不是「交互式用户的会话」。
    ///
    /// `Class=user` = 用户的登录会话（本地图形 / 控制台）；
    /// `State=active` = 还在跑（关掉的会话会被 logind 摘掉）。
    pub fn is_interactive_session(class: &str, state: &str) -> bool {
        class.eq_ignore_ascii_case("user") && state.eq_ignore_ascii_case("active")
    }
}

#[cfg(target_os = "linux")]
fn linux_session_uids() -> Vec<u32> {
    let Ok(output) = std::process::Command::new("loginctl")
        .args(["list-sessions", "--no-legend"])
        .output()
    else {
        tracing::debug!("跑 loginctl 失败：没有 loginctl（容器里常见）");
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let mut uids = Vec::new();
    for session in linux::session_ids(&text) {
        let Ok(out) = std::process::Command::new("loginctl")
            .args([
                "show-session",
                &session,
                "-p",
                "Class",
                "-p",
                "State",
                "-p",
                "User",
            ])
            .output()
        else {
            continue;
        };
        let props = String::from_utf8_lossy(&out.stdout).to_string();
        let (class, state, uid) = linux::parse_session_props(&props);
        if !linux::is_interactive_session(&class, &state) {
            continue;
        }
        if let Some(uid) = uid {
            uids.push(uid);
        }
    }
    uids
}

// ------------------------------------------------------------------ //
// macOS：控制台用户
// ------------------------------------------------------------------ //

#[cfg(target_os = "macos")]
fn macos_console_uid() -> Option<u32> {
    // `/dev/console` 的属主 = 坐在机器前面的那个用户
    //（没人登录时属主是 root）。
    let Ok(out) = std::process::Command::new("stat")
        .args(["-f%u", "/dev/console"])
        .output()
    else {
        return None;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim().parse::<u32>().ok().filter(|uid| *uid != 0)
}

/// Linux 的 `loginctl` 解析。
///
/// 模块本身按平台门禁，测试也要跟上 —— 否则 Windows / macOS 上
/// `--all-targets` 编译不过（`linux` 模块根本不存在）。
#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use super::linux;

    #[test]
    fn 会话列表的第一列就是会话_id() {
        let out = "SESSION   UID USER        SEAT  LEADER CLASS         TTY  IDLE SINCE\n      1 60578 gdm-greeter -     904    manager-early -    no   -\n      4  1000 alice       -     4038   user          -    no   -\n";
        let ids = linux::session_ids(out);
        assert_eq!(ids, vec!["1".to_string(), "4".to_string()]);
    }

    #[test]
    fn 会话列表要跳过表头() {
        let ids = linux::session_ids("SESSION UID USER\n");
        assert!(ids.is_empty());
    }

    #[test]
    fn 会话属性能解析出_class_状态与_uid() {
        let props = "Class=user\nRemote=yes\nState=active\nUser=1000\n";
        let (class, state, uid) = linux::parse_session_props(props);
        assert_eq!(class, "user");
        assert_eq!(state, "active");
        assert_eq!(uid, Some(1000));
    }

    #[test]
    fn 只有用户的活动会话才算交互式() {
        assert!(linux::is_interactive_session("user", "active"));
        // 登录界面（greeter）不算 —— 它是系统账号。
        assert!(!linux::is_interactive_session("greeter", "active"));
        // 会话管理员不算。
        assert!(!linux::is_interactive_session("manager", "active"));
        // 关掉的会话不算。
        assert!(!linux::is_interactive_session("user", "closing"));
    }
}

/// 客户端找令牌的目录规则：`<家目录>/.local/share/meshlink`（Linux）。
#[cfg(all(test, unix, not(any(target_os = "macos", target_os = "android"))))]
mod path_tests {
    use super::*;

    #[test]
    fn 镜像目录与客户端找令牌的目录一致() {
        let dir = api::paths::user_data_dir_in(Path::new("/home/alice"));
        assert_eq!(dir, PathBuf::from("/home/alice/.local/share/meshlink"));
    }
}
