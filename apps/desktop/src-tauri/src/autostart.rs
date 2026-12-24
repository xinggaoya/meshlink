//! 开机自启：官方 `tauri-plugin-autostart` 的封装。
//!
//! **管的是桌面端 GUI 自己**（`MeshLink.exe` / `MeshLink.app` / AppImage）
//! 要不要随用户登录启动 —— 守护进程的服务化自启是另一套（见 `windows/hooks.nsh`）。
//!
//! 三平台落地位置（插件内部行为）：
//! - Windows：`HKLM/HKCU\Software\Microsoft\Windows\CurrentVersion\Run`（普通用户进程落 HKCU）
//! - macOS：`~/Library/LaunchAgents/MeshLink.plist`
//! - Linux：`~/.config/autostart/MeshLink.desktop`

use tauri::plugin::TauriPlugin;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_autostart::AutoLaunchManager;

use crate::error::BridgeError;

/// 自启条目名（注册表值名 / `.desktop` 文件名 / LaunchAgent plist 名）。
///
/// **卸载钩子要按这个名字删注册表**（见 `windows/hooks.nsh`）—— 改这里就要同步改那边。
pub const APP_NAME: &str = "MeshLink";

/// 自启启动时带的参数：用来判断「这次是被自启拉起来的」。
pub const AUTOSTART_ARG: &str = "--autostart";

/// 插件实例（注册到 Tauri 里）。
///
/// 条目名与启动参数写死在这儿 —— 三平台共用同一套语义。
pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    tauri_plugin_autostart::Builder::new()
        .app_name(APP_NAME)
        .arg(AUTOSTART_ARG)
        .build()
}

/// 这次启动是不是被自启拉起来的。
pub fn is_autostart_launch<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().any(|arg| arg.as_ref() == AUTOSTART_ARG)
}

/// 系统里当前是不是开着自启。
///
/// **每次都读系统** —— 用户在任务管理器里改了，这里要能看出。
pub fn is_enabled<R: Runtime>(app: &AppHandle<R>) -> Result<bool, BridgeError> {
    // 用 `try_state` 而不是插件的 `autolaunch()`：后者在插件没注册时会 panic。
    let manager = app
        .try_state::<AutoLaunchManager>()
        .ok_or_else(|| BridgeError::Api("开机自启插件没有初始化".to_string()))?;
    manager
        .is_enabled()
        .map_err(|err| BridgeError::Api(err.to_string()))
}

/// 开 / 关自启。
pub fn set_enabled<R: Runtime>(app: &AppHandle<R>, enabled: bool) -> Result<(), BridgeError> {
    let manager = app
        .try_state::<AutoLaunchManager>()
        .ok_or_else(|| BridgeError::Api("开机自启插件没有初始化".to_string()))?;
    let result = if enabled {
        manager.enable()
    } else {
        manager.disable()
    };
    result.map_err(|err| BridgeError::Api(err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 桌面端工程目录。
    fn crate_dir() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    /// 主窗口默认必须是不显示的 —— 否则每次开机自启都会闪一下窗口。
    #[test]
    fn 主窗口默认不显示() {
        let path = crate_dir().join("tauri.conf.json");
        let conf: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("读 {} 失败：{err}", path.display())),
        )
        .expect("tauri.conf.json 是合法 JSON");
        let windows = conf["app"]["windows"]
            .as_array()
            .expect("tauri.conf.json 里有 app.windows");
        let main = windows
            .iter()
            .find(|item| item["label"] == "main")
            .expect("有 label 为 main 的窗口");
        assert_eq!(main["visible"], serde_json::json!(false));
    }

    /// 自启启动时进程参数里有 `--autostart`。
    #[test]
    fn 自启启动能认出来() {
        assert!(is_autostart_launch(["meshlink.exe", "--autostart"]));
        assert!(!is_autostart_launch(["meshlink.exe"]));
        // 精确匹配：前缀相同但不是同一个参数不算。
        assert!(!is_autostart_launch(["meshlink.exe", "--autostart=1"]));
        assert!(!is_autostart_launch(["meshlink.exe", "-autostart"]));
    }

    /// 条目名固定为 MeshLink —— 卸载钩子要按这个名字删注册表。
    #[test]
    fn 自启条目名固定为_meshlink() {
        assert_eq!(APP_NAME, "MeshLink");
        assert_eq!(AUTOSTART_ARG, "--autostart");
    }

    /// 认参数时能用 `args_os` —— 非 UTF-8 的参数不能让程序崩。
    #[test]
    fn 参数用_args_os_认也不崩() {
        // 测试进程自己不会带 `--autostart`。
        assert!(!is_autostart_launch(
            std::env::args_os().map(|arg| arg.to_string_lossy().into_owned())
        ));
    }

    /// `setup()` 里显示主窗口前必须先判断是不是自启启动 ——
    /// 守卫被误删的话，每次登录都会弹窗。
    #[test]
    fn setup_里显示窗口前先判断是不是自启启动() {
        let path = crate_dir().join("src").join("lib.rs");
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("读 {} 失败：{err}", path.display()));
        let start = src.find(".setup(|app| {").expect("lib.rs 里有 setup 钩子");
        let block = &src[start..];
        let end = block.find("Ok(())").expect("setup 钩子有结尾");
        let block = &block[..end];
        let guard = block
            .find("is_autostart_launch")
            .expect("setup 里判断了是不是自启启动");
        let show = block.find("show_window").expect("setup 里显示主窗口");
        assert!(guard < show, "必须先判断自启，再决定显不显示主窗口");
        let line = block[..guard].lines().last().unwrap_or_default().trim();
        assert!(
            line.contains("if !"),
            "判断必须写在 if 里（现在：`{line}`）"
        );
    }

    /// 卸载钩子必须删掉自启条目 —— 否则卸载后还留着指向已删 exe 的自启项。
    #[test]
    fn 卸载钩子要删自启条目() {
        let path = crate_dir().join("windows").join("hooks.nsh");
        let nsh = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("读 {} 失败：{err}", path.display()));
        let start = nsh
            .find("!macro NSIS_HOOK_PREUNINSTALL")
            .expect("hooks.nsh 里有 NSIS_HOOK_PREUNINSTALL 宏");
        let block = &nsh[start..];
        let end = block.find("!macroend").expect("宏有闭合");
        let block = &block[..end];
        for root in ["HKCU", "HKLM"] {
            assert!(
                block.contains(&format!(
                    r#"DeleteRegValue {root} "Software\Microsoft\Windows\CurrentVersion\Run" "MeshLink""#
                )),
                "卸载钩子没删 {root} 的自启条目"
            );
        }
    }
}
