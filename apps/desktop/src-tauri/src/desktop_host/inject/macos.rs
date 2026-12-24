//! macOS 的输入注入（`CGEventPost`）。
//!
//! **需要 TCC「辅助功能」授权**（按 bundle 授予）——
//! 未签名的包要用户手动在「系统设置 → 隐私与安全性 → 辅助功能」里勾。
//! 这是仓库已知的缺口（见 `docs/HANDOFF.md`）。

use core_graphics::event::{CGEvent, CGEventTapLocation, CGEventType, CGKeyCode, CGMouseButton};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;
use meshlink_core::error::{Error, Result};

/// 事件源（系统 HID 状态）。
///
/// core-graphics 0.25 的构造函数**要一个源**（0.26 才是 `Option`）。
fn source() -> Result<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::HIDSystemState)
        .map_err(|_| Error::Other("造事件源失败".to_string()))
}

pub fn move_mouse(x: f64, y: f64) -> Result<()> {
    let event = CGEvent::new_mouse_event(
        source()?,
        CGEventType::MouseMoved,
        CGPoint::new(x, y),
        CGMouseButton::Left,
    )
    .map_err(|_| Error::Other("造鼠标事件失败".to_string()))?;
    event.post(CGEventTapLocation::HID);
    Ok(())
}

/// 发一个鼠标按键。
pub fn mouse_button(button: u8, down: bool) -> Result<()> {
    let (kind, cg_button) = match (button, down) {
        (0, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left),
        (0, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left),
        (1, true) => (CGEventType::OtherMouseDown, CGMouseButton::Center),
        (1, false) => (CGEventType::OtherMouseUp, CGMouseButton::Center),
        (2, true) => (CGEventType::RightMouseDown, CGMouseButton::Right),
        (2, false) => (CGEventType::RightMouseUp, CGMouseButton::Right),
        _ => {
            return Err(Error::Other(format!(
                "这个按键不注入（只支持左中右）：{button}"
            )));
        }
    };
    let event = CGEvent::new_mouse_event(source()?, kind, CGPoint::new(0.0, 0.0), cg_button)
        .map_err(|_| Error::Other("造鼠标事件失败".to_string()))?;
    event.post(CGEventTapLocation::HID);
    Ok(())
}

/// 发一个键盘按键（`keycode` 是 macOS 的虚拟键码）。
pub fn key(keycode: u16, down: bool) -> Result<()> {
    let event = CGEvent::new_keyboard_event(source()?, CGKeyCode::from(keycode as u8), down)
        .map_err(|_| Error::Other("造键盘事件失败".to_string()))?;
    event.post(CGEventTapLocation::HID);
    Ok(())
}

/// 发一个滚轮。
pub fn mouse_wheel(dx: i16, dy: i16) -> Result<()> {
    // macOS 的轴值正数是向上 / 向右（与 Windows 同），协议向下为正 → 翻转。
    //
    // core-graphics 0.25 的滚轮事件是「按轴分开传的」：
    // `wheel1` 是**纵向**（轴 1），`wheel2` 是**横向**（轴 2）。
    let event = CGEvent::new_scroll_event(
        source()?,
        core_graphics::event::ScrollEventUnit::LINE,
        2,
        i32::from(-dy),
        i32::from(-dx),
        0,
    )
    .map_err(|_| Error::Other("造滚轮事件失败".to_string()))?;
    event.post(CGEventTapLocation::HID);
    Ok(())
}

/// 注入一个字符。
pub fn text_character(character: char) -> Result<()> {
    // **macOS 没有直接的 Unicode 注入** —— 只能用按键码。
    // 这里找对应的按键码；找不到就跳过。
    let Some(keycode) = char_keycode(character) else {
        return Ok(());
    };
    key(keycode, true)?;
    key(keycode, false)
}

/// 字符 → macOS 的虚拟键码（只覆盖 ASCII 可打印字符）。
fn char_keycode(character: char) -> Option<u16> {
    // ANSI 布局：空格 49、`-` 27、`=` 24、`[` 33、`]` 30、`\` 42、`;` 41、
    // `'` 39、`` ` `` 50、`,` 43、`.` 47、`/` 44。
    let code = match character {
        ' ' => 49,
        '-' => 27,
        '=' => 24,
        '[' => 33,
        ']' => 30,
        '\\' => 42,
        ';' => 41,
        '\'' => 39,
        '`' => 50,
        ',' => 43,
        '.' => 47,
        '/' => 44,
        _ => {
            if character.is_ascii_uppercase() {
                // A–Z 在 ANSI 布局里是 0–25。
                (character as u16) - ('A' as u16)
            } else if character.is_ascii_digit() {
                // 0–9 在 ANSI 布局里是 29–38。
                29 + (character as u16) - ('0' as u16)
            } else {
                return None;
            }
        }
    };
    Some(code)
}
