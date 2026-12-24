//! meshlink 的安装器插件（安卓）。
//!
//! Rust 侧只是一层薄壳：把一个命令转给 Kotlin 的
//! `cn.meshlink.installer.InstallerPlugin`，由它起系统的 APK 安装界面。
//!
//! 命令（Rust → Kotlin）：
//!
//! | 命令 | 参数 | 返回 | 含义 |
//! |---|---|---|---|
//! | `install_apk` | `path` | – | 起系统安装界面装这个 APK（用户点确认） |
//!
//! 桌面上没有 Kotlin 实现，调用会返回「只在移动端可用」。
//!
//! ## 插件**不向前端暴露任何命令**
//!
//! 前端（WebView）调不到本插件的任何命令：插件的 `invoke_handler` 是空的，
//! 能力文件（`capabilities/default.json`）里也没有 `installer:*` 权限。
//! 「换个应用装上」这件事必须由用户在系统界面里点确认 ——
//! WebView 自己发起安装是静默换应用，正是不该有的能力。
//!
//! ## 线程模型
//!
//! `run_mobile_plugin` 是阻塞的（等 Kotlin 那边 resolve），
//! 但起安装界面本身很快，Rust 侧仍建议走 [`spawn_blocking`]。

use serde::{Deserialize, Serialize};
use tauri::{
    Runtime,
    plugin::{Builder, TauriPlugin},
};

// 桌面端没有 Kotlin 实现，用不到 manage()
#[cfg(mobile)]
use tauri::Manager;

/// Kotlin 插件的包名，必须与 `InstallerPlugin.kt` 的 package 一致。
#[cfg(mobile)]
const PLUGIN_IDENTIFIER: &str = "cn.meshlink.installer";

/// 插件句柄：Rust 侧通过它调用 Kotlin 的 `@Command` 方法。
pub struct Installer<R: Runtime> {
    #[cfg(mobile)]
    handle: tauri::plugin::PluginHandle<R>,
    #[cfg(not(mobile))]
    _marker: std::marker::PhantomData<fn() -> R>,
}

// 手写 Clone：derive 会额外要求 `R: Clone`，而 Runtime 并不保证。
impl<R: Runtime> Clone for Installer<R> {
    fn clone(&self) -> Self {
        #[cfg(mobile)]
        {
            Self {
                handle: self.handle.clone(),
            }
        }
        #[cfg(not(mobile))]
        {
            Self {
                _marker: std::marker::PhantomData,
            }
        }
    }
}

/// 安装参数。
#[derive(Debug, Serialize)]
struct InstallArgs {
    /// APK 的绝对路径（应用私有目录里）。
    path: String,
}

/// 空参数：Kotlin 侧 `invoke.parseArgs` 需要一个 JSON 对象，不能是 `null`。
#[derive(Debug, Serialize)]
struct NoArgs {}

#[derive(Debug, Deserialize)]
struct OkResponse {
    ok: bool,
}

impl<R: Runtime> Installer<R> {
    /// 插件在不在（安卓上 Kotlin 侧有没有这个类）。
    pub fn ping_blocking(&self) -> Result<bool, String> {
        let payload = serde_json::to_value(NoArgs {}).map_err(|e| e.to_string())?;
        let resp: OkResponse = self.call("ping", payload)?;
        Ok(resp.ok)
    }
}

impl<R: Runtime> Installer<R> {
    /// 调 Kotlin 的 `@Command` 方法，阻塞到对方 resolve。
    #[cfg(mobile)]
    fn call<T: serde::de::DeserializeOwned>(
        &self,
        command: &str,
        payload: serde_json::Value,
    ) -> Result<T, String> {
        self.handle
            .run_mobile_plugin(command, payload)
            .map_err(|e| e.to_string())
    }

    #[cfg(not(mobile))]
    fn call<T: serde::de::DeserializeOwned>(
        &self,
        _command: &str,
        _payload: serde_json::Value,
    ) -> Result<T, String> {
        Err("安装器插件只在移动端可用".to_string())
    }

    /// 起系统的安装界面装这个 APK。
    pub fn install_apk_blocking(&self, path: &str) -> Result<bool, String> {
        let payload = serde_json::to_value(InstallArgs {
            path: path.to_string(),
        })
        .map_err(|e| e.to_string())?;
        let resp: OkResponse = self.call("install_apk", payload)?;
        Ok(resp.ok)
    }

    /// 这个平台能不能装（桌面上不能）。
    pub fn supported(&self) -> bool {
        cfg!(mobile)
    }
}

/// 在后台线程上调 Kotlin，避免占着异步运行时的工作线程。
async fn blocking<T, F>(f: F) -> Result<T, String>
where
    F: FnOnce() -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}

/// 起系统的安装界面装这个 APK（用户在系统界面里点确认）。
pub async fn install_apk<R: Runtime>(
    installer: &Installer<R>,
    path: String,
) -> Result<bool, String> {
    let installer = Installer::clone(installer);
    blocking(move || installer.install_apk_blocking(&path)).await
}

/// 初始化插件。
///
/// **不注册任何 `#[tauri::command]`**：本插件的能力（换应用）绝不能开给 WebView。
/// Rust 侧走 `app.state::<Installer<R>>()` 直接调插件句柄。
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("installer")
        .setup(|app, api| {
            #[cfg(mobile)]
            {
                let handle = api.register_android_plugin(PLUGIN_IDENTIFIER, "InstallerPlugin")?;
                app.manage(Installer { handle });
            }
            #[cfg(not(mobile))]
            {
                let _ = (app, api);
            }
            Ok(())
        })
        .build()
}
