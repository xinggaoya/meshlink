//! 自动更新（桌面端）：查版本、下载安装包、把安装包交给用户。
//!
//! ## 分工
//!
//! * 「有没有新版本」「版本号谁新谁旧」「下载 + 校验」在
//!   [`meshlink_core::updater`] 里（桌面端与安卓端共用）；
//! * 这里只管**桌面端特有的两件事**：
//!   1. 下载到哪个目录、进度怎么报；
//!   2. **下载完之后怎么装**（各平台不一样）。
//!
//! ## 安装怎么做
//!
//! 没有签名，也**不做静默替换**：下载完的是**普通安装包**
//! （Windows 的 NSIS `.exe`、macOS 的 `.dmg`、Linux 的 `.deb` / `.AppImage`），
//! 桌面端只负责**把它跑起来**，用户在安装器里自己点下一步。
//!
//! | 平台 | 动作 |
//! | --- | --- |
//! | Windows | **`runas` 提权启动**那个 `.exe`（NSIS 安装器，弹 UAC，用户点是） |
//! | macOS | `open` 那个 `.dmg`（用户把 app 拖进「应用程序」） |
//! | Linux | `.deb` 交给系统的软件安装器；`.AppImage` 覆盖当前运行的那个文件 |
//!
//! 为什么要用户点一下：替换正在运行的 exe 要先退出自己、
//! 要处理文件被占用、要管理员权限 —— 那是一整套「静默更新」的活，
//! 而走安装器这些事安装器自己会做。
//!
//! **各平台怎么装**在 [`crate::install`]，这里只管「下载 + 记路径」。
//!
//! ## Windows 上的提权
//!
//! 安装包按 `installMode = "perMachine"` 打，清单里是 `requireAdministrator`；
//! 桌面端是普通用户进程，直接 `CreateProcess` 启动它会拿到
//! `ERROR_ELEVATION_REQUIRED`（740）。所以走 `ShellExecuteEx` + `runas`
//! （见 [`crate::elevate`]）：系统弹 UAC 同意框，安装器以管理员身份跑起来。

use std::path::{Path, PathBuf};

use meshlink_core::updater::{self, UpdateCandidate, UpdateInfo, UpdateProgress};
use tauri::{AppHandle, Emitter, Manager};

use crate::error::BridgeError;
use crate::state::AppState;

/// 下载进度事件名（载荷 [`UpdateProgress`]）。
pub const EVENT_UPDATE_PROGRESS: &str = "meshlink://update-progress";

/// 「发现了新版本」事件名（载荷 [`UpdateInfo`]）。
///
/// 启动后的静默检查命中时推 —— 界面据此在「我的」页亮出更新入口，
/// **不弹窗**（不打断使用）。
pub const EVENT_UPDATE_AVAILABLE: &str = "meshlink://update-available";

/// 下载目录名（在数据目录下面）。
const UPDATE_SUBDIR: &str = "updates";

/// 自动更新的状态。
///
/// 挂在 [`AppState`] 上：下载好的安装包路径要留下来，
/// 「安装」那一步才知道该跑哪个文件。
#[derive(Debug, Default)]
pub struct UpdateState {
    /// 查到的新版本（`None` = 还没查，或已是最新）。
    pub candidate: std::sync::RwLock<Option<UpdateCandidate>>,
    /// 下载好的安装包（`None` = 还没下好）。
    pub package: std::sync::RwLock<Option<PathBuf>>,
}

/// 下载目录（`<数据目录>/updates`）。
///
/// 用守护进程那套数据目录（`api::paths::data_dir`）：桌面端**不提权**，
/// 落在这里不需要管理员权限。
pub fn update_dir() -> PathBuf {
    meshlink_core::api::paths::data_dir(false, None).join(UPDATE_SUBDIR)
}

/// 查有没有新版本。
///
/// 结果写进状态（`candidate`），并返回给界面。
pub async fn check(app: &AppHandle, state: &AppState) -> Result<UpdateInfo, BridgeError> {
    let key = updater::current_asset_key()
        .ok_or_else(|| BridgeError::Api("这个平台没有自动更新".to_string()))?;
    let version = app_version(app);
    let candidate = updater::check(&version, key)
        .await
        .map_err(|err| BridgeError::Api(err.to_string()))?;

    let info = match &candidate {
        Some(candidate) => UpdateInfo::from_candidate(candidate),
        None => UpdateInfo::default(),
    };
    *state.update.candidate.write().unwrap() = candidate;
    if info.version.is_some() {
        let _ = app.emit(EVENT_UPDATE_AVAILABLE, &info);
    }
    Ok(info)
}

/// 本机版本号（来自 `tauri.conf.json`）。
pub fn app_version(app: &AppHandle) -> String {
    app.package_info().version.to_string()
}

/// 开始下载（后台跑，进度走事件）。
///
/// 命令**立刻返回** —— 下载几十 MB 不能把界面卡住；
/// 进度通过 [`EVENT_UPDATE_PROGRESS`] 事件推给前端。
pub async fn download(app: &AppHandle, state: &AppState) -> Result<(), BridgeError> {
    let candidate = state
        .update
        .candidate
        .read()
        .unwrap()
        .clone()
        .ok_or_else(|| BridgeError::Api("没有可下载的新版本".to_string()))?;

    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(err) = download_inner(&handle, &candidate).await {
            tracing::warn!("下载更新失败：{err}");
            let _ = handle.emit(
                EVENT_UPDATE_PROGRESS,
                UpdateProgress {
                    done: false,
                    ..Default::default()
                },
            );
        }
    });
    Ok(())
}

/// 下载本体（跑在后台任务里）。
async fn download_inner(app: &AppHandle, candidate: &UpdateCandidate) -> Result<(), BridgeError> {
    let dir = update_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|err| BridgeError::Api(format!("建下载目录失败：{err}")))?;
    let dest = dir.join(&candidate.asset.file);

    let handle = app.clone();
    let expected = candidate.asset.sha256.clone();
    updater::download_asset(&candidate.asset, &dest, Some(&expected), |progress| {
        let _ = handle.emit(
            EVENT_UPDATE_PROGRESS,
            UpdateProgress::from_progress(progress, false),
        );
    })
    .await
    .map_err(|err| BridgeError::Api(err.to_string()))?;

    // 记下下载好的文件，「安装」那一步要用。
    if let Some(state) = app.try_state::<AppState>() {
        *state.update.package.write().unwrap() = Some(dest);
    }
    let _ = app.emit(
        EVENT_UPDATE_PROGRESS,
        UpdateProgress {
            downloaded: candidate.asset.size,
            total: candidate.asset.size,
            percent: 100,
            done: true,
        },
    );
    Ok(())
}

/// 已下载好的安装包（`None` = 还没下好）。
///
/// 「安装」那一步要用它 —— 命令层先把路径取出来（`State` 不能进后台线程），
/// 再交给 [`install_package`]。
pub fn downloaded_package(state: &AppState) -> Option<PathBuf> {
    state.update.package.read().unwrap().clone()
}

/// 把下载好的安装包装上去（各平台不一样，见 [`crate::install`]）。
///
/// 返回一句给用户看的话（界面显示在提示条里）。
pub fn install_package(package: &Path) -> Result<String, BridgeError> {
    crate::install::install(package).map_err(BridgeError::Api)
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshlink_core::updater::UpdateAsset;
    use std::collections::BTreeMap;

    fn candidate(file: &str) -> UpdateCandidate {
        UpdateCandidate {
            version: "0.2.0".to_string(),
            notes: String::new(),
            asset: UpdateAsset {
                file: file.to_string(),
                url: "https://example.invalid/x".to_string(),
                sha256: "00".repeat(32),
                size: 1024,
            },
        }
    }

    #[test]
    fn 更新信息由候选构造() {
        let info = UpdateInfo::from_candidate(&candidate("meshlink_0.2.0_x64-setup.exe"));
        assert_eq!(info.version.as_deref(), Some("0.2.0"));
        assert_eq!(info.file.as_deref(), Some("meshlink_0.2.0_x64-setup.exe"));
        assert_eq!(info.size, 1024);
        // 刚查到，还没下载。
        assert!(!info.ready);
    }

    #[test]
    fn 下载目录在数据目录下面() {
        let dir = update_dir();
        assert!(
            dir.ends_with("updates"),
            "下载目录应该在数据目录的 updates 下"
        );
    }

    #[test]
    fn 进度转事件载荷() {
        let progress = UpdateProgress::from_progress(
            updater::Progress {
                downloaded: 50,
                total: 100,
            },
            false,
        );
        assert_eq!(progress.percent, 50);
        assert!(!progress.done);
    }

    #[test]
    fn 没有候选时更新信息是空的() {
        let info = UpdateInfo::default();
        assert!(info.version.is_none());
        assert!(info.file.is_none());
        assert!(!info.ready);
        let _ = BTreeMap::<String, u8>::new();
    }

    #[test]
    fn 安装包按机器安装_所以启动必须提权() {
        // 契约：perMachine → NSIS 模板写 `RequestExecutionLevel admin`
        // → 安装包清单是 `requireAdministrator`
        // → 桌面端（普通用户进程）必须用 `runas` 提权启动，否则 CreateProcess 报 740。
        //
        // 改成 currentUser 会让安装包不再要求管理员，但 `windows/hooks.nsh`
        // 要用管理员装 Windows 服务（开机自启），那样就装不上了。
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json"))
            .expect("tauri.conf.json 要能解析");
        assert_eq!(
            conf["bundle"]["windows"]["nsis"]["installMode"], "perMachine",
            "installMode 变了，安装包的提权要求也变了，install.rs 要跟着改"
        );
    }
}
