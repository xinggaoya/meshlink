//! 自动更新（安卓端）：查版本、下载 APK、起系统的安装界面。
//!
//! ## 分工
//!
//! * 「有没有新版本」「版本号谁新谁旧」「下载 + 校验」在
//!   [`meshlink_core::updater`] 里（桌面端与安卓端共用）；
//! * 这里只管**安卓特有的两件事**：
//!   1. 下载到哪个目录、进度怎么报；
//!   2. **起系统的安装界面**（通过 `installer` 插件，Kotlin 侧发 `ACTION_VIEW`）。
//!
//! ## 安装怎么做
//!
//! 没有签名，也**不做静默安装**：下载完的是**普通 APK**，
//! 安卓端只负责**把系统的安装界面叫起来**，用户在那边点「安装」。
//!
//! 两条要注意的：
//!
//! * APK 用 `content://` 给（`FileProvider`）—— API 24 起 `file://` 跨应用会抛异常；
//! * 需要 `REQUEST_INSTALL_PACKAGES` 权限（写在 app manifest 里）。
//!
//! 顺带说一句：调试证书签的包**装不上正式签名的包**（签名不一致），
//! 将来换正式证书时用户得先卸载 —— 这条要写进发版说明里。

use std::path::{Path, PathBuf};

use meshlink_core::updater::{self, UpdateCandidate, UpdateInfo, UpdateProgress};
use tauri::{AppHandle, Emitter, Manager, Runtime};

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
/// 单独 manage（不塞进 [`AppState`] 的内部锁）：这里的数据不参与组网状态机，
/// 单独一份锁更省心。
#[derive(Debug, Default)]
pub struct UpdateState {
    /// 查到的新版本（`None` = 还没查，或已是最新）。
    pub candidate: std::sync::RwLock<Option<UpdateCandidate>>,
    /// 下载好的 APK（`None` = 还没下好）。
    pub package: std::sync::RwLock<Option<PathBuf>>,
}

/// 下载目录（`<数据目录>/updates`）。
pub fn update_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(UPDATE_SUBDIR)
}

/// 查有没有新版本。
pub async fn check<R: Runtime>(
    app: &AppHandle<R>,
    state: &UpdateState,
) -> Result<UpdateInfo, BridgeError> {
    let key = updater::current_asset_key()
        .ok_or_else(|| BridgeError::api("这个平台没有自动更新".to_string()))?;
    let version = app_version(app);
    let candidate = updater::check(&version, key)
        .await
        .map_err(|err| BridgeError::api(err.to_string()))?;

    let info = match &candidate {
        Some(candidate) => UpdateInfo::from_candidate(candidate),
        None => UpdateInfo::default(),
    };
    *state.candidate.write().unwrap() = candidate;
    if info.version.is_some() {
        let _ = app.emit(EVENT_UPDATE_AVAILABLE, &info);
    }
    Ok(info)
}

/// 本机版本号（来自 `tauri.conf.json`）。
pub fn app_version<R: Runtime>(app: &AppHandle<R>) -> String {
    app.package_info().version.to_string()
}

/// 开始下载（后台跑，进度走事件）。
pub async fn download<R: Runtime>(
    app: &AppHandle<R>,
    state: &UpdateState,
    data_dir: &Path,
) -> Result<(), BridgeError> {
    let candidate = state
        .candidate
        .read()
        .unwrap()
        .clone()
        .ok_or_else(|| BridgeError::api("没有可下载的新版本".to_string()))?;

    let handle = app.clone();
    let dir = update_dir(data_dir);
    tauri::async_runtime::spawn(async move {
        if let Err(err) = download_inner(&handle, &candidate, &dir).await {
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
async fn download_inner<R: Runtime>(
    app: &AppHandle<R>,
    candidate: &UpdateCandidate,
    dir: &Path,
) -> Result<(), BridgeError> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|err| BridgeError::api(format!("建下载目录失败：{err}")))?;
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
    .map_err(|err| BridgeError::api(err.to_string()))?;

    // 记下下载好的文件，「安装」那一步要用。
    if let Some(state) = app.try_state::<UpdateState>() {
        *state.package.write().unwrap() = Some(dest);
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

/// 起系统的安装界面装下载好的 APK（用户在系统界面点「安装」）。
pub async fn install<R: Runtime>(
    app: &AppHandle<R>,
    state: &UpdateState,
) -> Result<(), BridgeError> {
    let package = state
        .package
        .read()
        .unwrap()
        .clone()
        .ok_or_else(|| BridgeError::api("还没下载好更新包".to_string()))?;

    #[cfg(mobile)]
    {
        use tauri::Manager;
        let installer = app.state::<installer::Installer<R>>();
        installer::install_apk(&installer, package.to_string_lossy().to_string())
            .await
            .map_err(|err| BridgeError::api(format!("起系统安装界面失败：{err}")))?;
        Ok(())
    }
    #[cfg(not(mobile))]
    {
        let _ = (app, state, package);
        Err(BridgeError::api("安卓端才有系统安装界面".to_string()))
    }
}

/// 数据目录（安卓上是应用私有目录）。
pub fn data_dir(state: &AppState) -> PathBuf {
    state.dir().to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 下载目录在数据目录下面() {
        let dir = update_dir(Path::new("/data/data/cn.meshlink.android/files/meshlink"));
        assert!(dir.ends_with("updates"));
    }

    #[test]
    fn 没有候选时更新信息是空的() {
        let info = UpdateInfo::default();
        assert!(info.version.is_none());
        assert!(!info.ready);
    }
}
