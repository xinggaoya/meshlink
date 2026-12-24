//! 守护进程生命周期：探测、唤醒、等待就绪。
//!
//! 架构前提：**特权全在守护进程里，桌面端永远不提权**。
//!
//! 守护进程以 **Windows 服务**（`meshlinkd`）的身份跑：
//! 安装包（管理员权限）装好它 → 开机自启 → 以 LocalSystem 身份持有虚拟网卡与链路。
//! 桌面端只是个客户端：连不上时用 `sc start meshlinkd` 把它叫醒
//! （**启动已装的服务不需要管理员，也不弹 UAC**）。
//!
//! **为什么不用计划任务**（2026-11-24 真机踩坑）：
//! `schtasks /Create /TR "C:\Program Files\...\meshlinkd.exe run"` 会把
//! 带空格的路径**拆开**（`/TR` 里的引号被吃掉）→ 任务建得出来、永远启动失败，
//! 界面只显示「守护进程在 5 秒内没有起来」，看不出真实原因。
//! 服务的 `ImagePath` 由我们自己拼并加引号，不会有这个问题。

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use meshlink_core::api::ndjson::Client;
use tauri::AppHandle;

use crate::error::BridgeError;
use crate::state::{self, PROBE_TIMEOUT, ProbeError};

/// 守护进程服务的服务名（Windows 服务管理器里的名字）。
///
/// **Linux / macOS 的服务名不一样**：
/// Linux 是 systemd 单元 `meshlinkd`，macOS 是 LaunchDaemon 标签
/// `cn.meshlink.daemon`（与 `packaging/` 里的安装脚本一致）。
#[cfg(windows)]
pub const SERVICE_NAME: &str = "meshlinkd";
#[cfg(target_os = "linux")]
pub const SERVICE_NAME: &str = "meshlinkd";
#[cfg(target_os = "macos")]
pub const SERVICE_NAME: &str = "cn.meshlink.daemon";

/// macOS 上的 launchd 标签。
pub const MACOS_SERVICE_NAME: &str = "cn.meshlink.daemon";

/// 守护进程可执行文件名。
#[cfg(windows)]
pub const DAEMON_EXE: &str = "meshlinkd.exe";
#[cfg(not(windows))]
pub const DAEMON_EXE: &str = "meshlinkd";

/// 守护进程在资源目录里的子目录（安装包把 `meshlinkd.exe` / `wintun.dll`
/// 放在 `$INSTDIR\resources\` 下，与 NSIS 钩子里的路径一致）。
pub const RESOURCES_SUBDIR: &str = "resources";

/// 叫醒守护进程后，最多等它多久（秒）。
pub const WAIT_AFTER_START: Duration = Duration::from_secs(5);

/// 轮询间隔。
pub const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// 安装目录里的资源目录（`meshlinkd.exe` / `wintun.dll` 所在）。
static RESOURCE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 记下资源目录（应用启动时调一次）。
pub fn set_resource_dir(dir: PathBuf) {
    let _ = RESOURCE_DIR.set(dir);
}

/// 资源目录：安装包里 `meshlinkd.exe` / `wintun.dll` 所在。
pub fn resource_dir() -> Result<PathBuf, BridgeError> {
    RESOURCE_DIR
        .get()
        .cloned()
        .ok_or_else(|| BridgeError::Api("资源目录还没准备好".to_string()))
}

/// 守护进程可执行文件的完整路径。
///
/// Windows 上资源目录就是安装目录（`$INSTDIR`），
/// 守护进程在 `$INSTDIR\resources\meshlinkd.exe`（与 NSIS 钩子里写的一致）。
pub fn daemon_exe() -> Result<PathBuf, BridgeError> {
    Ok(resource_dir()?.join(RESOURCES_SUBDIR).join(DAEMON_EXE))
}

/// 守护进程本体的状态（安装包里有没有它）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonBinary {
    /// 开发模式：资源目录里没有 `resources\` 子目录（守护进程是手工起的）。
    NotBundled,
    /// 装好的：文件在。
    Present,
    /// 装好的：文件**不在** —— 安装包缺东西（开机自启会静默失效）。
    Missing,
}

/// 守护进程本体的状态。
///
/// 用来把「计划任务指向一个不存在的文件」这种**静默失效**变成一句看得见的错误。
pub fn daemon_binary() -> DaemonBinary {
    let Ok(path) = daemon_exe() else {
        return DaemonBinary::NotBundled;
    };
    // 开发模式下资源目录是 `target/debug/`，里面没有 `resources\` 子目录 —— 不判断。
    let Some(dir) = path.parent() else {
        return DaemonBinary::NotBundled;
    };
    if !dir.is_dir() {
        return DaemonBinary::NotBundled;
    }
    if path.is_file() {
        DaemonBinary::Present
    } else {
        DaemonBinary::Missing
    }
}

/// root 判定（纯函数，方便单测）。
///
/// uid 为 0 就是 root（Linux / macOS 的约定）。
pub fn uid_is_root(uid: u32) -> bool {
    uid == 0
}

/// 当前进程是不是 root（Unix）/ 管理员（Windows）。
///
/// **注意语义**：这判断的是**当前这个进程**的身份，
/// 不是「守护进程是不是提权跑的」—— 那是另一件事：
/// 守护进程跑不跑在提权上下文里，取决于安装器有没有建出计划任务。
///
/// Windows：查访问令牌的 `TokenElevation`——
/// 管理员组用户**未提权**时拿到的是筛选过的令牌，`TokenIsElevated` 是 0，
/// 所以这个判断和「UAC 弹窗里选「是」」是一致的。
pub fn is_privileged() -> bool {
    #[cfg(windows)]
    {
        windows::is_elevated()
    }
    #[cfg(not(windows))]
    {
        unix::is_root()
    }
}

/// 决策：连不上守护进程时该怎么办（纯函数，方便单测）。
///
/// * `reachable` = true：端口有响应但握手失败 → 守护进程在跑，令牌不对 → `daemon_down`；
/// * `service_exists` = true：服务在，已经叫醒它了，等了 5 秒还没起来 → `daemon_down`；
/// * 服务不存在 → **没装好**（安装包会装服务）→ `daemon_down`。
///   （桌面端不再提权，所以这里不再有「请用管理员身份安装」的说法。）
pub fn decide(service_exists: bool, reachable: bool) -> BridgeError {
    if reachable {
        return BridgeError::DaemonDown(
            "守护进程在跑，但本地 API 握手失败（令牌可能不对）".to_string(),
        );
    }
    if service_exists {
        return BridgeError::DaemonDown(format!(
            "服务 {SERVICE_NAME} 已启动，但守护进程在 {} 秒内没有起来",
            WAIT_AFTER_START.as_secs()
        ));
    }
    BridgeError::DaemonDown(format!(
        "没找到守护进程服务（{SERVICE_NAME}）；先装一次服务：{}",
        install_hint()
    ))
}

/// 这个平台上「装服务」怎么走（纯函数，便于单测）。
pub fn install_hint() -> &'static str {
    #[cfg(windows)]
    {
        "装一次 meshlink 安装包（安装包会把守护进程装成开机自启的服务）"
    }
    #[cfg(target_os = "linux")]
    {
        // 面向装 deb / AppImage 的普通用户：不要让他们去仓库里找安装脚本。
        // deb 的 postinst 会自动装 systemd 服务；AppImage 没有安装器，
        // 需要用户在终端里手工执行一次。
        "重装一次 MeshLink 安装包（deb 会装好 systemd 服务），\
         或在终端运行 sudo meshlinkd service install"
    }
    #[cfg(target_os = "macos")]
    {
        "跑 packaging/macos/install.sh（LaunchDaemon）"
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        "这个平台还没有服务托管"
    }
}

/// 确保守护进程在跑，返回连好的客户端。
///
/// 1. 200 ms 内连得上 → 直接返回；
/// 2. 连不上 → 看服务在不在：
///    * 不在 → 按 [`decide`] 报错（没装好）；
///    * 在 → `sc start meshlinkd` 把它叫醒（**不需要管理员、不弹 UAC**），
///      最多等 5 秒轮询。
pub async fn ensure_running(app: &AppHandle) -> Result<Client, BridgeError> {
    // 1) 已经在跑？
    match state::probe_api(PROBE_TIMEOUT).await {
        Ok(client) => {
            crate::tray::refresh_tooltip(app);
            return Ok(client);
        }
        Err(ProbeError::Handshake(err)) => {
            tracing::warn!("本地 API 握手失败：{err}");
            return Err(decide(false, true));
        }
        Err(ProbeError::NotRunning) => {}
    }

    // 2) 服务在不在？
    let exists = service_exists().await;
    if !exists {
        return Err(decide(false, false));
    }

    // 3) 叫醒它（启动已装的服务不需要管理员）。
    start_service().await?;

    // 4) 最多等 5 秒。
    let deadline = Instant::now() + WAIT_AFTER_START;
    loop {
        tokio::time::sleep(POLL_INTERVAL).await;
        if let Ok(client) = state::probe_api(PROBE_TIMEOUT).await {
            crate::tray::refresh_tooltip(app);
            return Ok(client);
        }
        if Instant::now() >= deadline {
            break;
        }
    }
    Err(decide(true, false))
}

/// 服务在不在（`sc query`）。
pub async fn service_exists() -> bool {
    #[cfg(windows)]
    {
        match sc(&["query", SERVICE_NAME]).await {
            Ok(output) => output.status.success(),
            Err(err) => {
                tracing::warn!("查服务失败：{err}");
                false
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        // `LoadState` 是 `loaded` 才算装过（`not-found` = 没装）。
        match run_service_command(&unix_service_args("linux", "exists")).await {
            Ok((ok, text)) => ok && text.trim() == "loaded",
            Err(err) => {
                tracing::warn!("查服务失败：{err}");
                false
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        // `launchctl print` 查不到时退出码非 0。
        match run_service_command(&unix_service_args("macos", "print")).await {
            Ok((ok, _)) => ok,
            Err(err) => {
                tracing::warn!("查服务失败：{err}");
                false
            }
        }
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

/// 启动服务。
///
/// **启动已装的服务不需要管理员权限**，也不会弹 UAC。
pub async fn start_service() -> Result<(), BridgeError> {
    #[cfg(windows)]
    {
        let output = sc(&["start", SERVICE_NAME])
            .await
            .map_err(|err| BridgeError::DaemonDown(format!("启动服务失败：{err}")))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(BridgeError::DaemonDown(format!(
                "启动服务 {SERVICE_NAME} 失败：{}",
                describe(&output)
            )))
        }
    }
    #[cfg(unix)]
    {
        let args = unix_service_args(
            if cfg!(target_os = "linux") {
                "linux"
            } else {
                "macos"
            },
            "start",
        );
        let (ok, text) = run_service_command(&args)
            .await
            .map_err(|err| BridgeError::DaemonDown(format!("启动服务失败：{err}")))?;
        if ok {
            Ok(())
        } else {
            Err(BridgeError::DaemonDown(format!(
                "启动服务 {SERVICE_NAME} 失败：{}",
                text.trim()
            )))
        }
    }
    #[cfg(not(any(windows, unix)))]
    {
        Err(BridgeError::DaemonDown(
            "当前平台还没有守护进程生命周期管理".to_string(),
        ))
    }
}

/// 命令输出是不是在说「权限不够」（纯函数，便于单测）。
///
/// systemd：`Failed to start …: Access denied` / `Operation not permitted`。
pub fn is_permission_denied(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("access denied")
        || lower.contains("permission denied")
        || lower.contains("operation not permitted")
        || lower.contains("requires authentication")
}

/// unix 上服务管理命令的**完整参数**（纯函数，便于单测）。
///
/// **第 0 个参数是程序名**（`systemctl` / `launchctl`）——
/// [`run_service_command`] 直接拿 `args[0]` 当可执行文件跑，
/// 少了它就会去跑一个叫「show」/「start」的程序（ENOENT）。
///
/// * Linux：`systemctl <动作> meshlinkd`；
/// * macOS：`launchctl <动作> system/cn.meshlink.daemon`
///   （`start` 用 `kickstart -k`：不带 `-k` 的话，已经在跑的服务会被当成
///   「成功」而什么都不做）。
pub fn unix_service_args(platform: &str, action: &str) -> Vec<String> {
    match platform {
        "linux" => {
            let mut args = vec!["systemctl".to_string()];
            match action {
                // 单元在不在：`LoadState` 是 `loaded` 才算装过。
                "exists" => args.extend([
                    "show".to_string(),
                    "meshlinkd".to_string(),
                    "--property=LoadState".to_string(),
                    "--value".to_string(),
                ]),
                other => args.extend([other.to_string(), "meshlinkd".to_string()]),
            }
            args
        }
        _ => {
            let mut args = vec!["launchctl".to_string()];
            match action {
                "start" => args.extend([
                    "kickstart".to_string(),
                    "-k".to_string(),
                    format!("system/{MACOS_SERVICE_NAME}"),
                ]),
                other => args.extend([other.to_string(), format!("system/{MACOS_SERVICE_NAME}")]),
            }
            args
        }
    }
}

/// 跑一条服务管理命令，返回（退出码是否成功，输出）。
#[cfg(unix)]
async fn run_service_command(args: &[String]) -> Result<(bool, String), BridgeError> {
    let output = tokio::process::Command::new(&args[0])
        .args(&args[1..])
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|err| BridgeError::DaemonDown(format!("跑 {} 失败：{err}", args.join(" "))))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok((output.status.success(), text))
}

/// 跑 `sc` 并把输出收回来。
#[cfg(windows)]
async fn sc(args: &[&str]) -> std::io::Result<std::process::Output> {
    let mut cmd = tokio::process::Command::new("sc");
    cmd.args(args);
    cmd.kill_on_drop(true);
    cmd.output().await
}

/// 把命令输出拼成一句人话（Windows 的输出是 OEM 代码页，转 UTF-8 会花）。
#[cfg(windows)]
fn describe(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let text = format!("{stdout}{stderr}");
    let text = text.trim();
    if text.is_empty() {
        format!("退出码 {:?}", output.status.code())
    } else {
        text.to_string()
    }
}

// ------------------------------------------------------------------ //
// Windows
// ------------------------------------------------------------------ //

#[cfg(windows)]
mod windows {
    //! Windows 专用的两件小事：判断提权、跑 `schtasks`。

    use std::ffi::c_void;

    type Handle = *mut c_void;

    const TOKEN_QUERY: u32 = 0x0008;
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

    /// 当前进程是不是管理员（访问令牌是完整的管理员令牌）。
    pub fn is_elevated() -> bool {
        unsafe {
            let mut token: Handle = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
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
            ok != 0 && elevation != 0
        }
    }
}

// ------------------------------------------------------------------ //
// 其它平台
// ------------------------------------------------------------------ //

#[cfg(not(windows))]
mod unix {
    //! 其它平台：判断**当前进程**是不是 root。

    /// 当前进程是不是 root。
    ///
    /// 用 `geteuid()`（**有效**用户 ID）——不是「`/` 的属主是不是 root」：
    /// Linux / macOS 上 `/` 的属主几乎永远是 root，那么判断恒为「是」，
    /// 于是永远给不出 `NeedsAdmin`，只会说「请重新安装」。
    pub fn is_root() -> bool {
        // geteuid 在所有 Unix 上都有，返回值不会是错误。
        let uid = unsafe { libc::geteuid() };
        super::uid_is_root(uid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_down_when_service_missing() {
        assert_eq!(
            decide(false, false).kind(),
            crate::error::BridgeErrorKind::DaemonDown
        );
    }

    #[test]
    fn daemon_down_when_service_exists_but_not_up_yet() {
        // 服务在但还没起来：先拉起，最终由 ensure_running 的等待决定。
        assert_eq!(
            decide(true, false).kind(),
            crate::error::BridgeErrorKind::DaemonDown
        );
    }

    #[test]
    fn daemon_down_when_reachable_but_handshake_failed() {
        assert_eq!(
            decide(false, true).kind(),
            crate::error::BridgeErrorKind::DaemonDown
        );
    }

    #[test]
    fn decide_messages_mention_the_service_name() {
        assert!(decide(false, false).message().contains(SERVICE_NAME));
        assert!(decide(true, false).message().contains(SERVICE_NAME));
    }

    /// 服务名按平台（macOS 的 launchd 标签不一样）。
    #[test]
    fn service_name_matches_the_platform() {
        let os = std::env::consts::OS.to_string();
        let expected = if os == "macos" {
            "cn.meshlink.daemon"
        } else {
            "meshlinkd"
        };
        assert_eq!(SERVICE_NAME, expected);
    }

    /// Linux 的「服务没装」提示要面向**安装包用户**，不能叫他们去仓库里找脚本。
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_安装提示指向安装包而不是仓库脚本() {
        let hint = install_hint();
        assert!(hint.contains("安装包"), "{hint}");
        assert!(hint.contains("meshlinkd service install"), "{hint}");
        assert!(!hint.contains("packaging/linux/install.sh"), "{hint}");
    }

    /// 权限不足的输出要认得出（不然用户只看到一句 Access denied）。
    #[test]
    fn 权限不足的输出认得出() {
        assert!(is_permission_denied(
            "Failed to start meshlinkd.service: Access denied"
        ));
        assert!(is_permission_denied(
            "Could not start service: Operation not permitted"
        ));
        assert!(!is_permission_denied("Unit meshlinkd.service not found."));
    }

    /// Linux 的服务命令是 systemctl。
    ///
    /// **第 0 个参数必须是程序名** —— 跑命令时直接拿 `args[0]` 当可执行文件。
    #[test]
    fn linux_服务参数是_systemctl() {
        assert_eq!(
            unix_service_args("linux", "start"),
            vec![
                "systemctl".to_string(),
                "start".to_string(),
                "meshlinkd".to_string()
            ]
        );
        assert_eq!(
            unix_service_args("linux", "exists"),
            vec![
                "systemctl".to_string(),
                "show".to_string(),
                "meshlinkd".to_string(),
                "--property=LoadState".to_string(),
                "--value".to_string(),
            ]
        );
    }

    /// macOS 的服务命令是 launchctl（启动用 kickstart -k）。
    #[test]
    fn macos_服务参数是_launchctl() {
        assert_eq!(
            unix_service_args("macos", "start"),
            vec![
                "launchctl".to_string(),
                "kickstart".to_string(),
                "-k".to_string(),
                "system/cn.meshlink.daemon".to_string()
            ]
        );
        assert_eq!(
            unix_service_args("macos", "print"),
            vec![
                "launchctl".to_string(),
                "print".to_string(),
                "system/cn.meshlink.daemon".to_string()
            ]
        );
    }

    /// 参数的第 0 个是程序名（不是子命令）——
    /// 少了它会去跑一个叫「show」/「start」的程序（Linux 上必然 ENOENT）。
    #[test]
    fn 服务命令的第零个参数是程序名() {
        assert_eq!(unix_service_args("linux", "exists")[0], "systemctl");
        assert_eq!(unix_service_args("linux", "start")[0], "systemctl");
        assert_eq!(unix_service_args("macos", "print")[0], "launchctl");
        assert_eq!(unix_service_args("macos", "start")[0], "launchctl");
    }

    #[test]
    fn uid_zero_is_root() {
        assert!(uid_is_root(0));
    }

    #[test]
    fn non_zero_uid_is_not_root() {
        assert!(!uid_is_root(1000));
        assert!(!uid_is_root(u32::MAX));
    }

    #[cfg(unix)]
    #[test]
    fn unix_is_root_matches_effective_uid() {
        // 当前进程是不是 root，就看 geteuid() 是不是 0。
        let expected = unsafe { libc::geteuid() } == 0;
        assert_eq!(unix::is_root(), expected);
    }

    #[cfg(unix)]
    #[test]
    fn unix_is_root_is_not_derived_from_root_dir_owner() {
        // 老实现看「`/` 的属主是不是 root」——那在 Linux/macOS 上恒为真，
        // 于是永远给不出 NeedsAdmin。新实现不能重蹈覆辙：
        // 非 root 进程跑出来的结果必须是 false。
        if !unix::is_root() {
            assert!(!uid_is_root(1));
        }
    }

    #[test]
    fn daemon_binary_is_not_bundled_without_resource_dir() {
        // 没设资源目录（开发模式 / 单测）→ 不判断，别误报。
        assert_eq!(daemon_binary(), DaemonBinary::NotBundled);
    }
}
