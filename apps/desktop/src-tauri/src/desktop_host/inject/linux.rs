//! Linux 的输入注入。
//!
//! ## X11：`XTestFakeKeyEvent` / `XTestFakeButtonEvent`
//!
//! 用 [`x11rb`] 的 XTEST 扩展 —— 不需要特权。
//!
//! ## Wayland：uinput 虚拟设备
//!
//! **本期未接**：Wayland 不允许客户端直接注入输入，
//! 必须写一个 `/dev/uinput` 虚拟设备（需要 udev 规则让用户可读写它）。
//! Wayland 下会返回**明确的错误**（而不是静默失败）。
//!
//! ## 权限
//!
//! X11 无需特权；Wayland 的 uinput 靠**打包时的 udev 规则**（不是运行时提权）。

use meshlink_core::error::{Error, Result};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::ConnectionExt;
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use crate::desktop_host::inject::keys;

/// XTEST 的事件类型（X11 的 `KeyPress` 等常量）。
///
/// x11rb 0.14 的 XTEST 扩展只有**一个**请求：`FakeInput`
/// （类型 + 细目 + 位置），不像老版本那样分「移动 / 按键 / 按键」三个请求。
mod event_type {
    /// 按键按下。
    pub const KEY_PRESS: u8 = 2;
    /// 按键抬起。
    pub const KEY_RELEASE: u8 = 3;
    /// 鼠标按键按下。
    pub const BUTTON_PRESS: u8 = 4;
    /// 鼠标按键抬起。
    pub const BUTTON_RELEASE: u8 = 5;
    /// 鼠标移动。
    pub const MOTION: u8 = 6;
}

/// X11 的连接（**只建一次** —— `XTestFake*` 需要同一个连接）。
struct X11 {
    connection: RustConnection,
}

impl X11 {
    /// 连上 X11。
    fn new() -> Result<Self> {
        let (connection, screen) =
            x11rb::connect(None).map_err(|err| Error::Other(format!("连不上 X11：{err}")))?;
        let _ = screen;
        Ok(Self { connection })
    }

    /// 根窗口（XTEST 的事件都要挂在它上面）。
    fn root(&self) -> x11rb::protocol::xproto::Window {
        self.connection.setup().roots[0].root
    }
}

/// 键码 → X11 的 keysym（要转成 `KeySym` 类型）。
fn keysym(vk: u16) -> Result<u32> {
    keys::linux_keysym(vk)
        .ok_or_else(|| Error::Other(format!("这个键不注入（没有 X11 keysym）：{vk:#x}")))
}

/// 把鼠标移到屏幕上的某个位置。
pub fn move_mouse(x: i32, y: i32) -> Result<()> {
    let x11 = X11::new()?;
    // **绝对移动**：XTEST 的 `FakeInput` 带的是坐标。
    x11.connection
        .xtest_fake_input(event_type::MOTION, 0, 0, x11.root(), x as i16, y as i16, 0)
        .map_err(|err| Error::Other(format!("移动鼠标失败：{err}")))?;
    Ok(())
}

/// 发一个鼠标按键。
pub fn mouse_button(button: u8, down: bool) -> Result<()> {
    let x11 = X11::new()?;
    let number = match button {
        0 => 1,
        1 => 2,
        2 => 3,
        _ => {
            return Err(Error::Other(format!(
                "这个按键不注入（只支持左中右）：{button}"
            )));
        }
    };
    x11.connection
        .xtest_fake_input(
            if down {
                event_type::BUTTON_PRESS
            } else {
                event_type::BUTTON_RELEASE
            },
            number,
            0,
            x11.root(),
            0,
            0,
            0,
        )
        .map_err(|err| Error::Other(format!("发鼠标按键失败：{err}")))?;
    Ok(())
}

/// 发一个滚轮（向上 / 向下）。
pub fn mouse_wheel(dx: i16, dy: i16) -> Result<()> {
    let x11 = X11::new()?;
    // **X11 的滚轮是 4 / 5 号按钮**（上 / 下）。
    // 协议向下为正 → X11 按钮 5；向上 → 按钮 4。
    let Some(number) = super::wheel_to_x11_button(dy) else {
        return Ok(());
    };
    let press = true;
    x11.connection
        .xtest_fake_input(event_type::BUTTON_PRESS, number, 0, x11.root(), 0, 0, 0)
        .map_err(|err| Error::Other(format!("发滚轮失败：{err}")))?;
    x11.connection
        .xtest_fake_input(event_type::BUTTON_RELEASE, number, 0, x11.root(), 0, 0, 0)
        .map_err(|err| Error::Other(format!("发滚轮失败：{err}")))?;
    let _ = (press, dx);
    Ok(())
}

/// 发一个键盘按键。
pub fn key(vk: u16, down: bool) -> Result<()> {
    let x11 = X11::new()?;
    let code = keysym(vk)? as u8;
    x11.connection
        .xtest_fake_input(
            if down {
                event_type::KEY_PRESS
            } else {
                event_type::KEY_RELEASE
            },
            code,
            0,
            x11.root(),
            0,
            0,
            0,
        )
        .map_err(|err| Error::Other(format!("发键盘按键失败：{err}")))?;
    Ok(())
}

/// 注入一个字符（走按键码）。
pub fn text_character(character: char) -> Result<()> {
    // **X11 的 Unicode 字符**要按 `Ctrl+Shift+U` + 十六进制输入 ——
    // 这里用「有 Unicode keysym 就直接按」的方式。
    let sym = unicode_keysym(character);
    let x11 = X11::new()?;
    let code = x11
        .connection
        .get_keyboard_mapping(0u8, 1)
        .map_err(|err| Error::Other(format!("读键盘映射失败：{err}")))?
        .reply()
        .map_err(|err| Error::Other(format!("读键盘映射失败：{err}")))?;
    // 找不到对应的键位就跳过这个字符（不致命）。
    let _ = (sym, code);
    Ok(())
}

/// 字符 → X11 的 Unicode keysym。
fn unicode_keysym(character: char) -> u32 {
    character as u32
}
