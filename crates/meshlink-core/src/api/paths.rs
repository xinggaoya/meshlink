//! 数据目录：守护进程、CLI、Tauri 三方都要找到**同一份**状态文件。
//!
//! 目录位置按「平台 + 是否提权」决定（提权前后环境变量可能不一样，
//! 例如 Windows 的 `%APPDATA%` 在服务账户下指向别的地方）：
//!
//! | 平台 | 提权（系统服务 / 管理员） | 未提权（桌面端 / CLI） |
//! |------|--------------------------|------------------------|
//! | Windows | `%ProgramData%\meshlink` | `%APPDATA%\meshlink` |
//! | Linux | `/var/lib/meshlink` | `~/.local/share/meshlink` |
//! | macOS | `/Library/Application Support/meshlink` | `~/Library/Application Support/meshlink` |
//!
//! 显式传 `override_dir` 时一律用它（测试、自定义安装目录、便携模式）。
//!
//! 目录里的文件：
//!
//! ```text
//! node-id       本机节点 ID（`node.<16 hex>`）
//! api-token     本地 API 的令牌（64 个 hex 字符）
//! config.json   组网参数（会合服务器 / 房间 / 别名）
//! ```

use std::path::{Path, PathBuf};

/// 节点 ID 文件名。
pub const NODE_ID_FILE: &str = "node-id";

/// API 令牌文件名。
pub const API_TOKEN_FILE: &str = "api-token";

/// 设备编码文件（`device-code`）—— 身份由它决定，不靠设备名。
pub const DEVICE_CODE_FILE: &str = "device-code";

/// 配置文件名。
pub const CONFIG_FILE: &str = "config.json";

/// 入站隧道目标许可策略的文件名。
///
/// **单独一个文件**（不塞进 `config.json`）：它是**本机**的安全设置
/// （本机允许对端连本机的哪些地址），与「组网参数」是两回事。
pub const FORWARD_POLICY_FILE: &str = "forward-policy";

/// 数据目录名。
///
/// 公开出来是为了让安卓端能自己拼出同一个目录
/// （安卓上的目录规则见 [`ANDROID_DATA_DIR_ENV`]）。
pub const APP_DIR: &str = "meshlink";

/// 安卓上数据目录的环境变量名（Android only）。
///
/// 安卓上「用户主目录」那套约定不可靠（`HOME` 常常没设，或是 `/`），
/// 所以约定一个专用变量：安卓端在启动时把应用私有目录
/// （`Context.getFilesDir()`，即 `/data/data/<包名>/files`）写进去，
/// [`platform_data_dir`] 靠它找配置。
///
/// 安卓端一般会**显式**传目录（`data_dir(_, Some(dir))`），
/// 这个变量是兼底（以及给将来别的调用方用）。
pub const ANDROID_DATA_DIR_ENV: &str = "MESHLINK_DATA_DIR";

/// 算数据目录。
///
/// * `elevated`：守护进程是不是提权跑的（Windows 服务 / root）。
/// * `override_dir`：显式指定目录，给了就用它（不看平台规则）。
pub fn data_dir(elevated: bool, override_dir: Option<&Path>) -> PathBuf {
    match override_dir {
        Some(dir) => dir.to_path_buf(),
        None => platform_data_dir(elevated),
    }
}

/// 候选数据目录（按优先级）。
///
/// 客户端（CLI / 桌面端）用它找守护进程的状态文件：
/// 先找提权目录（守护进程一般是提权跑的），再找未提权目录（开发模式跑在用户目录里）。
/// 显式指定目录时只看那一个。
pub fn candidate_dirs(override_dir: Option<&Path>) -> Vec<PathBuf> {
    match override_dir {
        Some(dir) => vec![dir.to_path_buf()],
        None => {
            let mut dirs = vec![platform_data_dir(true)];
            let unelevated = platform_data_dir(false);
            if unelevated != dirs[0] {
                dirs.push(unelevated);
            }
            dirs
        }
    }
}

/// 节点 ID 文件路径。
pub fn node_id_path(dir: &Path) -> PathBuf {
    dir.join(NODE_ID_FILE)
}

/// API 令牌文件路径。
pub fn api_token_path(dir: &Path) -> PathBuf {
    dir.join(API_TOKEN_FILE)
}

/// 设备编码文件路径。
pub fn device_code_path(dir: &Path) -> PathBuf {
    dir.join(DEVICE_CODE_FILE)
}

/// 配置文件路径。
pub fn config_path(dir: &Path) -> PathBuf {
    dir.join(CONFIG_FILE)
}

/// 入站隧道目标许可策略的文件路径。
pub fn forward_policy_path(dir: &Path) -> PathBuf {
    dir.join(FORWARD_POLICY_FILE)
}

/// 用户主目录。
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

/// **某个用户的**「非提权数据目录」（客户端读令牌的那一份）。
///
/// **为什么要单独一个函数**：客户端在自己家目录里找令牌，
/// 而守护进程**以 root 跑**（systemd / launchd）时 `$HOME` 是 root 的家目录 ——
/// 守护进程要给别的用户写令牌镜像时，必须按**那个用户的家目录**算，
/// 不能用当前进程的 `$HOME`（否则镜像落到 `/root` 下面，客户端找不到）。
///
/// 平台规则与 [`platform_data_dir`] 的非提权分支一致（改一处两边都跟着变）。
pub fn user_data_dir_in(home: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        home.join("AppData").join("Roaming").join(APP_DIR)
    }
    #[cfg(target_os = "macos")]
    {
        home.join("Library")
            .join("Application Support")
            .join(APP_DIR)
    }
    // 安卓与其它 unix 一样（`platform_data_dir` 的安卓分支也是这个规则）。
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        home.join(".local").join("share").join(APP_DIR)
    }
    #[cfg(not(any(windows, unix)))]
    {
        home.join(".local").join("share").join(APP_DIR)
    }
}

/// 当前平台的目录规则。
#[cfg(windows)]
fn platform_data_dir(elevated: bool) -> PathBuf {
    if elevated {
        // 服务账户的 %ProgramData% 就是全机器共享的那个。
        std::env::var_os("ProgramData")
            .map(|p| PathBuf::from(p).join(APP_DIR))
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData").join(APP_DIR))
    } else {
        std::env::var_os("APPDATA")
            .map(|p| PathBuf::from(p).join(APP_DIR))
            .or_else(|| home_dir().map(|h| user_data_dir_in(&h)))
            .unwrap_or_else(|| PathBuf::from(APP_DIR))
    }
}

/// 当前平台的目录规则。
#[cfg(target_os = "macos")]
fn platform_data_dir(elevated: bool) -> PathBuf {
    if elevated {
        PathBuf::from("/Library/Application Support").join(APP_DIR)
    } else {
        let home = home_dir().unwrap_or_else(|| PathBuf::from("."));
        user_data_dir_in(&home)
    }
}

/// 当前平台的目录规则。
#[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
fn platform_data_dir(elevated: bool) -> PathBuf {
    if elevated {
        PathBuf::from("/var/lib").join(APP_DIR)
    } else {
        let home = home_dir().unwrap_or_else(|| PathBuf::from("."));
        user_data_dir_in(&home)
    }
}

/// 当前平台的目录规则（Android）。
///
/// 安卓上没有「提权」这回事（没有守护进程），所以 `elevated` 忽略。
///
/// 目录位置的优先级：
///
/// 1. [`ANDROID_DATA_DIR_ENV`] 环境变量（安卓端启动时写进去，内容是应用私有目录
///    `Context.getFilesDir()`，即 `/data/data/<包名>/files`）；
/// 2. `HOME`（部分 ROM 会把它指到应用私有目录）；
/// 3. `/data/data`（拿不到包名时的兼底）。
#[cfg(target_os = "android")]
fn platform_data_dir(_elevated: bool) -> PathBuf {
    if let Some(dir) = std::env::var_os(ANDROID_DATA_DIR_ENV) {
        return PathBuf::from(dir).join(APP_DIR);
    }
    if let Some(home) = home_dir() {
        if home.as_os_str() != "/" {
            return home.join(".local").join("share").join(APP_DIR);
        }
    }
    PathBuf::from("/data/data").join(APP_DIR)
}

/// 当前平台的目录规则（其它 Unix，例如 BSD）。
#[cfg(not(any(windows, target_os = "macos", unix)))]
fn platform_data_dir(elevated: bool) -> PathBuf {
    if elevated {
        PathBuf::from("/var/lib").join(APP_DIR)
    } else {
        home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local")
            .join("share")
            .join(APP_DIR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_dir_wins() {
        let dir = Path::new("/tmp/meshlink-override");
        assert_eq!(data_dir(true, Some(dir)), dir);
        assert_eq!(data_dir(false, Some(dir)), dir);
    }

    #[test]
    fn platform_dir_ends_with_app_name() {
        let dir = data_dir(false, None);
        assert!(dir.ends_with(APP_DIR));
        assert!(dir.is_absolute());
    }

    #[test]
    fn file_paths_live_in_dir() {
        let dir = Path::new("/tmp/meshlink-x");
        assert_eq!(node_id_path(dir), dir.join("node-id"));
        assert_eq!(api_token_path(dir), dir.join("api-token"));
        assert_eq!(config_path(dir), dir.join("config.json"));
    }
}
