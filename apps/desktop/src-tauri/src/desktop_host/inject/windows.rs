//! Windows 的输入注入（`SendInput`）。
//!
//! ## 权限
//!
//! **普通用户就能用** —— `SendInput` 不需要管理员。
//! 但注入不到 **UAC 安全桌面**（那是 SYSTEM 会话的界面）。
//!
//! ## 为什么用 `SendInput`
//!
//! `keybd_event` / `mouse_event` 是老接口（已被标记为不推荐），
//! `SendInput` 能被更多应用正确识别（游戏、Electron 应用都认它）。

use meshlink_core::error::{Error, Result};

use crate::desktop_host::inject::keys;

/// 注入一个键（按下或抬起）。
///
/// `vk` 是**语义键码**（见 [`super::keys`]），这里先翻译成 Windows 虚拟键码。
pub fn key(vk: u16, down: bool, scancode: u16) -> Result<()> {
    let virtual_key = keys::windows_vk(vk)
        .ok_or_else(|| Error::Other(format!("这个键不注入（没有 Windows 虚拟键码）：{vk:#x}")))?;
    let flags = if down {
        windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(0)
    } else {
        windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_KEYUP
    };
    let input = windows::Win32::UI::Input::KeyboardAndMouse::INPUT {
        r#type: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_KEYBOARD,
        Anonymous: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_0 {
            ki: windows::Win32::UI::Input::KeyboardAndMouse::KEYBDINPUT {
                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(virtual_key as u16),
                wScan: scancode,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    send_inputs(&[input])
}

/// 把鼠标移到屏幕上的某个位置（虚拟桌面坐标）。
pub fn move_mouse(x: i32, y: i32) -> Result<()> {
    // **绝对坐标**：0–65535 对应整个虚拟桌面（必须带 `MOUSEEVENTF_VIRTUALDESK`，支持副屏负坐标）。
    let (virtual_x, virtual_y) = to_absolute(x, y)?;
    let input = windows::Win32::UI::Input::KeyboardAndMouse::INPUT {
        r#type: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_MOUSE,
        Anonymous: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_0 {
            mi: windows::Win32::UI::Input::KeyboardAndMouse::MOUSEINPUT {
                dx: virtual_x,
                dy: virtual_y,
                mouseData: 0,
                dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_ABSOLUTE
                    | windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_VIRTUALDESK
                    | windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    send_inputs(&[input])
}

/// 发一个鼠标按键。
pub fn mouse_button(button: u8, down: bool) -> Result<()> {
    let flag = match (button, down) {
        (0, true) => windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_LEFTDOWN,
        (0, false) => windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_LEFTUP,
        (1, true) => windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_MIDDLEDOWN,
        (1, false) => windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_MIDDLEUP,
        (2, true) => windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_RIGHTDOWN,
        (2, false) => windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_RIGHTUP,
        _ => {
            return Err(Error::Other(format!(
                "这个按键不注入（只支持左中右）：{button}"
            )));
        }
    };
    let input = windows::Win32::UI::Input::KeyboardAndMouse::INPUT {
        r#type: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_MOUSE,
        Anonymous: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_0 {
            mi: windows::Win32::UI::Input::KeyboardAndMouse::MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flag,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    send_inputs(&[input])
}

/// 发一个滚轮。
pub fn mouse_wheel(dx: i16, dy: i16) -> Result<()> {
    let mut batch = Vec::with_capacity(2);
    // **翻转符号 + 按格换算**：协议向下为正，Windows 向上为正、一格 120。
    let vertical = super::wheel_to_windows(dy);
    let horizontal = super::wheel_to_windows(dx);
    if vertical != 0 {
        batch.push(windows::Win32::UI::Input::KeyboardAndMouse::INPUT {
            r#type: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_MOUSE,
            Anonymous: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_0 {
                mi: windows::Win32::UI::Input::KeyboardAndMouse::MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: vertical as u32,
                    dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    if horizontal != 0 {
        batch.push(windows::Win32::UI::Input::KeyboardAndMouse::INPUT {
            r#type: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_MOUSE,
            Anonymous: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_0 {
                mi: windows::Win32::UI::Input::KeyboardAndMouse::MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: horizontal as u32,
                    dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_HWHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    if batch.is_empty() {
        return Ok(());
    }
    send_inputs(&batch)
}

/// 把屏幕坐标换成 `SendInput` 用的 0–65535 绝对坐标。
fn to_absolute(x: i32, y: i32) -> Result<(i32, i32)> {
    let rect = virtual_screen_rect()?;
    Ok(super::normalize_virtual_screen(x, y, rect))
}

/// 虚拟桌面的原点与尺寸 `(left, top, width, height)`。
fn virtual_screen_rect() -> Result<(i32, i32, i32, i32)> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if width <= 0 || height <= 0 {
            return Err(Error::Other("拿不到屏幕尺寸".to_string()));
        }
        Ok((left, top, width, height))
    }
}

/// 注入一个字符（`KEYEVENTF_UNICODE`）。
///
/// **Windows 直接支持 Unicode 输入** —— 不需要查键盘布局。
pub fn text_character(character: char) -> Result<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    };
    // **Unicode 字符走 UTF-16**：高字节在前。
    let mut units = [0u16; 2];
    for unit in character.encode_utf16(&mut units) {
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0),
                    wScan: *unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        send_inputs(&[input])?;
        // 抬起也要发一次（否则会当成按住）。
        let up = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0),
                    wScan: *unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        send_inputs(&[up])?;
    }
    Ok(())
}

/// 发一批输入事件。
fn send_inputs(inputs: &[windows::Win32::UI::Input::KeyboardAndMouse::INPUT]) -> Result<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::SendInput;
    let sent = unsafe {
        SendInput(
            inputs,
            std::mem::size_of::<windows::Win32::UI::Input::KeyboardAndMouse::INPUT>() as i32,
        )
    };
    if sent as usize != inputs.len() {
        return Err(Error::Other(format!(
            "注入输入失败（发了 {sent} / {} 个）",
            inputs.len()
        )));
    }
    Ok(())
}
