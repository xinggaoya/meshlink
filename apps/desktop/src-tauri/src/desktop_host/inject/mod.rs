//! 输入注入（把主控端发来的事件注入到本机）。
//!
//! **各平台一个实现文件**，这里是统一门面 + 跨平台坐标映射纯函数：
//!
//! * Windows —— [`windows`]（`SendInput`，支持虚拟桌面负坐标多显示器与高分屏缩放映射）
//! * Linux —— [`linux`]（X11 的 `XTest`）
//! * macOS —— [`macos`]（`CGEventPost`）

use meshlink_core::desktop::frame::{InputEvent, InputKind};
use meshlink_core::error::Result;

#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "macos")]
mod macos;

/// 键码表（core 里的那一份 —— 语义键码与各平台原生码的翻译）。
pub use meshlink_core::desktop::keys;

/// 被控会话的几何映射参数（串流分辨率 → 目标显示器在系统桌面中的坐标矩形）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InjectGeometry {
    /// 串流编码宽度（`HelloAck.w`）。
    pub stream_w: u32,
    /// 串流编码高度（`HelloAck.h`）。
    pub stream_h: u32,
    /// 被控显示器左上角在系统桌面中的 X。
    pub desktop_x: i32,
    /// 被控显示器左上角在系统桌面中的 Y。
    pub desktop_y: i32,
    /// 被控显示器在系统桌面中的宽。
    pub desktop_w: i32,
    /// 被控显示器在系统桌面中的高。
    pub desktop_h: i32,
}

/// 把串流画面坐标 `(x, y)` 映射为系统桌面坐标（纯函数）。
pub fn map_stream_to_desktop(x: u16, y: u16, geom: &InjectGeometry) -> (i32, i32) {
    let sw = geom.stream_w.max(1) as i64;
    let sh = geom.stream_h.max(1) as i64;
    let dw = geom.desktop_w.max(1) as i64;
    let dh = geom.desktop_h.max(1) as i64;
    let cx = (x as i64).clamp(0, sw - 1);
    let cy = (y as i64).clamp(0, sh - 1);
    let dx = geom.desktop_x as i64 + (cx * dw) / sw;
    let dy = geom.desktop_y as i64 + (cy * dh) / sh;
    (dx as i32, dy as i32)
}

/// 把系统桌面坐标归一化到 Win32 `SendInput` 所需的 `0..=65535` 虚拟桌面坐标（纯函数）。
///
/// `virtual_rect` 是 `(left, top, width, height)`（对应 `SM_XVIRTUALSCREEN` 等）。
pub fn normalize_virtual_screen(
    desktop_x: i32,
    desktop_y: i32,
    virtual_rect: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (vx, vy, vw, vh) = virtual_rect;
    let vw = vw.max(1) as i64;
    let vh = vh.max(1) as i64;
    let rel_x = (desktop_x as i64 - vx as i64).clamp(0, vw - 1);
    let rel_y = (desktop_y as i64 - vy as i64).clamp(0, vh - 1);
    // +1 防止整数截断使得鼠标稍微偏左上 1 像素。
    let nx = ((rel_x * 65535 + vw / 2) / vw).clamp(0, 65535) as i32;
    let ny = ((rel_y * 65535 + vh / 2) / vh).clamp(0, 65535) as i32;
    (nx, ny)
}

/// 协议里的滚轮位移 → Windows `SendInput` 的 `mouseData`。
///
/// **方向约定**：协议里 `dy` **向下为正**（与浏览器 `WheelEvent.deltaY` 一致，
/// 主控端不用翻转）；Windows 的 `mouseData` **正数是向上滚**（远离用户）、
/// 一格 = `WHEEL_DELTA`（120）。所以这里要**翻转符号**并按格数换算。
///
/// 真机踩过：直接透传 `deltaY` → 向下滚时页面往上走。
pub fn wheel_to_windows(dy: i16) -> i32 {
    // 浏览器一格 ≈ 100px（Chrome 默认）；Windows 一格 = 120。向下为正 → 取反。
    let notches = (f32::from(dy) / 100.0 * 120.0).round();
    (-notches) as i32
}

/// 协议里的滚轮位移 → X11 按钮号（4 = 向上、5 = 向下）。
pub fn wheel_to_x11_button(dy: i16) -> Option<u8> {
    if dy > 0 {
        Some(5)
    } else if dy < 0 {
        Some(4)
    } else {
        None
    }
}

/// 注入一个输入事件（无缩放上下文时直接按原始像素坐标注入）。
pub fn inject(event: &InputEvent) -> Result<()> {
    inject_with_geometry(event, None)
}

/// 按当前会话的屏幕几何参数注入一个输入事件。
pub fn inject_with_geometry(event: &InputEvent, geometry: Option<&InjectGeometry>) -> Result<()> {
    match event.kind {
        InputKind::MouseMove => {
            let (dx, dy) = match geometry {
                Some(geom) => map_stream_to_desktop(event.x, event.y, geom),
                None => (event.x as i32, event.y as i32),
            };
            move_mouse(dx, dy)
        }
        InputKind::MouseButton => mouse_button(event.button, event.down),
        InputKind::MouseWheel => mouse_wheel(event.dx, event.dy),
        InputKind::Key => key(event.vk, event.down, event.scancode),
        // SAS 与剪贴板是预留位，本期不实现。
        InputKind::Sas | InputKind::Clipboard => Ok(()),
        InputKind::Text => {
            for character in event.text.chars() {
                text_character(character)?;
            }
            Ok(())
        }
    }
}

/// 把鼠标移到屏幕上的某个位置（系统桌面坐标）。
pub fn move_mouse(x: i32, y: i32) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::move_mouse(x, y)
    }
    #[cfg(target_os = "linux")]
    {
        linux::move_mouse(x, y)
    }
    #[cfg(target_os = "macos")]
    {
        macos::move_mouse(x as f64, y as f64)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = (x, y);
        Err(meshlink_core::error::Error::Other(
            "这个平台还没有输入注入".to_string(),
        ))
    }
}

/// 发一个鼠标按键。
pub fn mouse_button(button: u8, down: bool) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::mouse_button(button, down)
    }
    #[cfg(target_os = "linux")]
    {
        linux::mouse_button(button, down)
    }
    #[cfg(target_os = "macos")]
    {
        macos::mouse_button(button, down)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = (button, down);
        Err(meshlink_core::error::Error::Other(
            "这个平台还没有输入注入".to_string(),
        ))
    }
}

/// 发一个滚轮。
pub fn mouse_wheel(dx: i16, dy: i16) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::mouse_wheel(dx, dy)
    }
    #[cfg(target_os = "linux")]
    {
        linux::mouse_wheel(dx, dy)
    }
    #[cfg(target_os = "macos")]
    {
        macos::mouse_wheel(dx, dy)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = (dx, dy);
        Err(meshlink_core::error::Error::Other(
            "这个平台还没有输入注入".to_string(),
        ))
    }
}

/// 发一个键盘按键（`vk` 是语义键码）。
pub fn key(vk: u16, down: bool, scancode: u16) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::key(vk, down, scancode)
    }
    #[cfg(target_os = "linux")]
    {
        let _ = scancode;
        linux::key(vk, down)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = scancode;
        // **语义键码 → macOS 虚拟键码**（必须换算）。
        //
        // **为什么不直接传**：语义键码是我们自己的表（字母用 ASCII、
        // 编辑键从 `0x100` 起），而 macOS 的 `CGKeyCode` 是**硬件位置编号**
        //（ANSI 布局：字母 0~25、`;` 是 41、`/` 是 44……）——
        // 两套编号**完全不对应**。直接传过去 ⇒ 敲出来的键全是错的。
        //
        // （Windows 走 `windows_vk`、Linux 走 `linux_keysym`，
        // 以前只有 macOS 漏了这一步。）
        let keycode = meshlink_core::desktop::keys::mac_keycode(vk).ok_or_else(|| {
            meshlink_core::error::Error::Other(format!("这个键在 macOS 上没有对应键码：{vk}"))
        })?;
        macos::key(keycode, down)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = (vk, down, scancode);
        Err(meshlink_core::error::Error::Other(
            "这个平台还没有输入注入".to_string(),
        ))
    }
}

/// 注入一个字符（文本输入的兜底路径）。
fn text_character(character: char) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::text_character(character)
    }
    #[cfg(target_os = "linux")]
    {
        linux::text_character(character)
    }
    #[cfg(target_os = "macos")]
    {
        macos::text_character(character)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = character;
        Err(meshlink_core::error::Error::Other(
            "这个平台还没有输入注入".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 滚轮方向_向下滚动在被控端也是向下() {
        // 浏览器 deltaY=+100（向下滚）→ Windows mouseData 为负（向下）。
        assert!(wheel_to_windows(100) < 0);
        // 浏览器 deltaY=-100（向上滚）→ Windows mouseData 为正（向上）。
        assert!(wheel_to_windows(-100) > 0);
        // 一格 ≈ 120（WHEEL_DELTA）。
        assert_eq!(wheel_to_windows(100), -120);
        assert_eq!(wheel_to_windows(0), 0);
        // X11：向下 = 按钮 5，向上 = 按钮 4。
        assert_eq!(wheel_to_x11_button(100), Some(5));
        assert_eq!(wheel_to_x11_button(-100), Some(4));
        assert_eq!(wheel_to_x11_button(0), None);
    }

    #[test]
    fn 缩放流坐标能精确映射到负坐标副屏与虚拟桌面归一化坐标() {
        let ctx = InjectGeometry {
            stream_w: 1920,
            stream_h: 1080,
            desktop_x: -3840,
            desktop_y: 0,
            desktop_w: 3840,
            desktop_h: 2160,
        };
        let (dx, dy) = map_stream_to_desktop(960, 540, &ctx);
        assert_eq!((dx, dy), (-1920, 1080));

        let (nx, ny) = normalize_virtual_screen(dx, dy, (-3840, 0, 5760, 2160));
        assert!((21840..=21850).contains(&nx), "nx={nx}");
        assert!((32760..=32775).contains(&ny), "ny={ny}");
    }
}
