//! 托盘：常驻图标 + 菜单。
//!
//! 菜单三项：**显示主窗口** / **复制虚拟 IP** / **退出**。
//! 提示文字随守护进程状态变化：未连接 / 未加入 / 在线 · 虚拟 IP。
//!
//! 关窗口**不是退出** —— 窗口只是隐藏到托盘（见 `lib.rs` 里的
//! `WindowEvent::CloseRequested` 处理）。

use meshlink_core::api::Status;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

use crate::state::AppState;

/// 托盘图标 id。
pub const TRAY_ID: &str = "meshlink-tray";

/// 菜单项 id：显示主窗口。
const MENU_SHOW: &str = "show-window";
/// 菜单项 id：复制虚拟 IP。
const MENU_COPY_VIP: &str = "copy-vip";
/// 菜单项 id：退出。
const MENU_QUIT: &str = "quit";

/// 主窗口的 label（`tauri.conf.json` 里的第一个窗口）。
const MAIN_WINDOW: &str = "main";

/// 托盘提示文字。
///
/// * 还没连上守护进程 → 「MeshLink — 未连接」
/// * 连上了但没加入网络 → 「MeshLink — 未加入」
/// * 在线 → 「MeshLink — 在线 · 虚拟 IP」
pub fn tooltip_for(status: Option<&Status>) -> String {
    match status {
        None => "MeshLink — 未连接".to_string(),
        Some(status) if !status.joined => "MeshLink — 未加入".to_string(),
        Some(status) => match status.vip {
            Some(vip) => format!("MeshLink — 在线 · {vip}"),
            None => "MeshLink — 在线".to_string(),
        },
    }
}

/// 建托盘图标和菜单。
pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, MENU_SHOW, "显示主窗口", true, None::<&str>)?;
    let copy = MenuItem::with_id(app, MENU_COPY_VIP, "复制虚拟 IP", true, None::<&str>)?;
    // **「退出」用普通菜单项，不用 `PredefinedMenuItem::quit`**：
    // muda 在 GTK（Linux）上把「不支持的预置菜单项」**渲染成灰的**（`set_sensitive(false)`）——
    // Quit 正好不在 GTK 的支持名单里，于是菜单里的「退出」点不动。
    // 自己处理退出反而更可控（见 [`quit_app`]）。
    let quit = MenuItem::with_id(app, MENU_QUIT, "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &copy, &quit])?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip(tooltip_for(None))
        .menu(&menu)
        // 左键点图标 = 显示主窗口；菜单走右键。
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            MENU_SHOW => show_window(app),
            MENU_COPY_VIP => copy_vip(app),
            MENU_QUIT => quit_app(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

/// 把主窗口叫出来。
pub fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// 退出应用。
///
/// **走 `app.exit(0)` 而不是 `std::process::exit`**：
/// 它会先发 `RunEvent::ExitRequested` —— `lib.rs` 在那里调
/// `desktop_host::register::announce_exit()`，
/// 告诉守护进程「这次是我自己走的」，不然它会把连接断开当成崩溃、
/// 又把桌面端拉起来（见 `lib.rs` 的 `run` 回调）。
pub fn quit_app(app: &AppHandle) {
    tracing::info!("托盘里点了「退出」");
    app.exit(0);
}

/// 复制虚拟 IP 到剪贴板。
fn copy_vip(app: &AppHandle) {
    let vip = app
        .state::<AppState>()
        .last_status()
        .and_then(|status| status.vip);
    match vip {
        Some(vip) => {
            let text = vip.to_string();
            if clipboard::copy(&text) {
                tracing::info!("已复制虚拟 IP 到剪贴板：{text}");
            } else {
                tracing::warn!("复制虚拟 IP 到剪贴板失败：{text}");
            }
        }
        None => tracing::warn!("还没有虚拟 IP 可复制"),
    }
}

/// 按当前状态刷新托盘提示文字。
pub fn refresh_tooltip(app: &AppHandle) {
    let status = app.state::<AppState>().last_status();
    let text = tooltip_for(status.as_ref());
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(text));
    }
}

// ------------------------------------------------------------------ //
// 剪贴板
// ------------------------------------------------------------------ //

#[cfg(windows)]
mod clipboard {
    //! Windows 剪贴板：直接调 Win32，不引第三方依赖。

    use std::ffi::c_void;

    type Handle = *mut c_void;

    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;

    unsafe extern "system" {
        fn OpenClipboard(owner: Handle) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, data: Handle) -> Handle;
        fn GlobalAlloc(flags: u32, bytes: usize) -> Handle;
        fn GlobalLock(mem: Handle) -> *mut u8;
        fn GlobalUnlock(mem: Handle) -> i32;
    }

    /// 把文本放进剪贴板。
    pub fn copy(text: &str) -> bool {
        // UTF-16，末尾补一个 NUL。
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                return false;
            }
            EmptyClipboard();
            let handle = GlobalAlloc(GMEM_MOVEABLE, wide.len() * size_of::<u16>());
            if handle.is_null() {
                CloseClipboard();
                return false;
            }
            let dst = GlobalLock(handle);
            if dst.is_null() {
                CloseClipboard();
                return false;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), dst.cast::<u16>(), wide.len());
            GlobalUnlock(handle);
            // 交出去之后内存归系统管，不要再 free。
            SetClipboardData(CF_UNICODETEXT, handle);
            CloseClipboard();
        }
        true
    }
}

#[cfg(not(windows))]
mod clipboard {
    //! 其它平台先留桩（P5 再补）。

    pub fn copy(_text: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn status(joined: bool, vip: Option<&str>) -> Status {
        Status {
            joined,
            room: None,
            node_id: "node.0123456789abcdef".to_string(),
            alias: "客厅 PC".to_string(),
            vip: vip.map(|addr| addr.parse::<Ipv4Addr>().unwrap()),
            public: None,
            tun: None,
            conflict: None,
            version: "0.1.0".to_string(),
            logged_in: false,
            account: None,
            firewall: None,
            join_rejected: None,
            network_id: None,
            server_connected: None,
        }
    }

    #[test]
    fn tooltip_reflects_state() {
        assert_eq!(tooltip_for(None), "MeshLink — 未连接");
        assert_eq!(tooltip_for(Some(&status(false, None))), "MeshLink — 未加入");
        assert_eq!(
            tooltip_for(Some(&status(true, Some("100.66.0.2")))),
            "MeshLink — 在线 · 100.66.0.2"
        );
        // 在线但还没有网卡（虚拟 IP 还没分到）。
        assert_eq!(tooltip_for(Some(&status(true, None))), "MeshLink — 在线");
    }

    /// 菜单项的 id 要互不相同（重名会让 `on_menu_event` 分不清）。
    #[test]
    fn 菜单项的_id_互不相同() {
        let mut ids = vec![MENU_SHOW, MENU_COPY_VIP, MENU_QUIT];
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 3);
    }
}
