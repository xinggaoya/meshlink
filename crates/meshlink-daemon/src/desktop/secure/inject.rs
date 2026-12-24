//! 输入注入（Windows `SendInput`）。
//!
//! **与桌面端的注入是一份独立实现**：守护进程不能依赖桌面端 crate
//! （守护进程是独立二进制）。代价是少量重复，换来干净的边界。
//!
//! **口径必须与桌面端一致**（滚轮方向、坐标归一化）—— 同样的协议事件
//! 在两条注入路径上要有一致的效果。

use meshlink_core::desktop::frame::{decode_input, InputEvent, InputKind};
use meshlink_core::desktop::keys;
use meshlink_core::error::Result;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS,
    VIRTUAL_KEY,
};

/// 一个文本按键。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextInput {
    /// Unicode 码位（`KEYEVENTF_UNICODE` 时是字符码，不是虚拟键码）。
    pub scan: u16,
    /// 是松键还是按键。
    pub up: bool,
    /// 虚拟键码（**0 = 用 Unicode 码位**）。
    ///
    /// 回车 / 制表符要走虚拟键码：`KEYEVENTF_UNICODE` 送 0x0D 在某些
    /// 输入框里不生效（crossdesk 也是这么处理的）。
    pub vk: u16,
}

/// 文本 → `KEYEVENTF_UNICODE` 的按键序列（纯函数）。
///
/// **为什么要 Unicode 而不是扫描码**：扫描码依赖**被控端的键盘布局**，
/// 密码里的符号与大小写会打错。`KEYEVENTF_UNICODE` 直接送字符码，
/// 与布局无关 —— crossdesk 也是这么做的。
///
/// 每个字符产生 **down + up 两次**，成对构造、整批下发（绝不部分重放）。
pub fn text_inputs(text: &str) -> Vec<TextInput> {
    let mut out = Vec::with_capacity(text.chars().count() * 2);
    for ch in text.chars() {
        // 回车 / 制表符用虚拟键码，其余用 Unicode 码位。
        let (scan, vk) = match ch {
            '\r' | '\n' => (0, 0x0D),
            '\t' => (0, 0x09),
            other => (other as u16, 0),
        };
        out.push(TextInput {
            scan,
            up: false,
            vk,
        });
        out.push(TextInput { scan, up: true, vk });
    }
    out
}

/// 协议里的滚轮位移 → Windows `SendInput` 的 `mouseData`。
///
/// **方向约定**：协议里 `dy` **向下为正**（与浏览器 `WheelEvent.deltaY` 一致）；
/// Windows 的 `mouseData` **正数是向上滚**，一格 = `WHEEL_DELTA`（120）。
/// 所以这里**翻转符号**并按格数换算。
///
/// 真机踩过：直接透传 `deltaY` → 向下滚时页面往上走。
pub fn wheel_to_windows(dy: i16) -> i32 {
    // 浏览器一格 ≈ 100px（Chrome 默认）；Windows 一格 = 120。向下为正 → 取反。
    let notches = (f32::from(dy) / 100.0 * 120.0).round();
    (-notches) as i32
}

/// 桌面坐标 → `MOUSEEVENTF_ABSOLUTE` 的 0..65535 归一化坐标。
///
/// `virtual_rect` 是虚拟桌面矩形 `(左, 上, 宽, 高)`（可能是负坐标）。
pub fn normalize_to_virtual(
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

/// 虚拟桌面矩形（`GetSystemMetrics`）。
pub fn virtual_screen_rect() -> (i32, i32, i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// 主显示器矩形 `(0, 0, 宽, 高)`（安全桌面 `LogonUI` 与 `Consent` 始终画在主显示器上）。
pub fn primary_screen_rect() -> (i32, i32, i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN);
        let h = GetSystemMetrics(SM_CYSCREEN);
        if w > 0 && h > 0 {
            (0, 0, w, h)
        } else {
            virtual_screen_rect()
        }
    }
}

/// 串流坐标 `(x, y)` → 目标屏幕像素坐标（纯函数）。
///
/// * `capture_size` 非零时，主控端发来的 `(x, y)` 落在 `0..cw × 0..ch`，按比例映射到 `screen_rect`；
/// * `capture_size` 为 `(0, 0)` 时，视为原始像素偏移。
pub fn scale_stream_point(
    x: u16,
    y: u16,
    capture_size: (u32, u32),
    screen_rect: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (sx, sy, sw, sh) = screen_rect;
    let sw = sw.max(1) as i64;
    let sh = sh.max(1) as i64;
    let (cw, ch) = capture_size;
    if cw == 0 || ch == 0 {
        return (
            sx + (x as i64).clamp(0, sw - 1) as i32,
            sy + (y as i64).clamp(0, sh - 1) as i32,
        );
    }
    let cw = cw.max(1) as i64;
    let ch = ch.max(1) as i64;
    let cx = (x as i64).clamp(0, cw - 1);
    let cy = (y as i64).clamp(0, ch - 1);
    let dx = sx as i64 + (cx * sw) / cw;
    let dy = sy as i64 + (cy * sh) / ch;
    (dx as i32, dy as i32)
}

/// 协议鼠标按键编号（`0` 左 / `1` 中 / `2` 右）→ Win32 标志（纯函数，与桌面端口径一致）。
pub fn mouse_button_flags(button: u8, down: bool) -> Option<MOUSE_EVENT_FLAGS> {
    Some(match (button, down) {
        (0, true) => MOUSEEVENTF_LEFTDOWN,
        (0, false) => MOUSEEVENTF_LEFTUP,
        (1, true) => MOUSEEVENTF_MIDDLEDOWN,
        (1, false) => MOUSEEVENTF_MIDDLEUP,
        (2, true) => MOUSEEVENTF_RIGHTDOWN,
        (2, false) => MOUSEEVENTF_RIGHTUP,
        _ => return None,
    })
}

/// 协议语义键码 → Windows 虚拟键码（纯函数，与桌面端口径一致）。
pub fn key_vk_for(semantic_vk: u16) -> Option<u16> {
    keys::windows_vk(semantic_vk).map(|vk| vk as u16)
}

/// 是否属于需要加 `KEYEVENTF_EXTENDEDKEY` 的扩展键（方向键、翻页、Home/End/Delete、Win）。
fn is_extended_vk(win_vk: u16) -> bool {
    matches!(win_vk, 0x21..=0x28 | 0x2D | 0x2E | 0x5B | 0x5C)
}

/// 注入一个输入事件（负载是协议里的 Input 帧负载）。
pub fn inject_payload(payload: &[u8]) -> Result<()> {
    inject_payload_with_size(payload, (0, 0))
}

/// 按当前抓屏尺寸映射并注入一个输入事件。
pub fn inject_payload_with_size(payload: &[u8], capture_size: (u32, u32)) -> Result<()> {
    let event = decode_input(payload)?;
    inject_event_with_size(&event, capture_size)
}

/// 注入一个输入事件（无缩放尺寸时按原始像素注入）。
pub fn inject_event(event: &InputEvent) -> Result<()> {
    inject_event_with_size(event, (0, 0))
}

/// 按当前抓屏尺寸映射并注入一个输入事件。
pub fn inject_event_with_size(event: &InputEvent, capture_size: (u32, u32)) -> Result<()> {
    match event.kind {
        InputKind::MouseMove => {
            let (dx, dy) =
                scale_stream_point(event.x, event.y, capture_size, primary_screen_rect());
            let (nx, ny) = normalize_to_virtual(dx, dy, virtual_screen_rect());
            send(&[mouse_input(
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                nx,
                ny,
                0,
            )])?;
        }
        InputKind::MouseButton => {
            let Some(flags) = mouse_button_flags(event.button, event.down) else {
                return Ok(());
            };
            send(&[mouse_input(flags, 0, 0, 0)])?;
        }
        InputKind::MouseWheel => {
            if event.dx != 0 {
                send(&[mouse_input(
                    MOUSEEVENTF_HWHEEL,
                    0,
                    0,
                    wheel_to_windows(event.dx),
                )])?;
            }
            if event.dy != 0 {
                send(&[mouse_input(
                    MOUSEEVENTF_WHEEL,
                    0,
                    0,
                    wheel_to_windows(event.dy),
                )])?;
            }
        }
        InputKind::Key => {
            let Some(win_vk) = key_vk_for(event.vk) else {
                return Ok(());
            };
            let scan = if event.scancode != 0 {
                event.scancode
            } else {
                unsafe { MapVirtualKeyW(u32::from(win_vk), MAPVK_VK_TO_VSC) as u16 }
            };
            let mut flags = if event.down {
                KEYBD_EVENT_FLAGS(0)
            } else {
                KEYEVENTF_KEYUP
            };
            if is_extended_vk(win_vk) {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            send(&[keyboard_input(VIRTUAL_KEY(win_vk), scan, flags)])?;
        }
        InputKind::Text => {
            let inputs: Vec<INPUT> = text_inputs(&event.text)
                .into_iter()
                .map(|item| {
                    if item.vk != 0 {
                        // 虚拟键码（回车 / 制表符）。
                        keyboard_input(
                            VIRTUAL_KEY(item.vk),
                            0,
                            if item.up {
                                KEYEVENTF_KEYUP
                            } else {
                                KEYBD_EVENT_FLAGS(0)
                            },
                        )
                    } else {
                        // Unicode 码位（与键盘布局无关）。
                        keyboard_input(
                            VIRTUAL_KEY(0),
                            item.scan,
                            if item.up {
                                KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                            } else {
                                KEYEVENTF_UNICODE
                            },
                        )
                    }
                })
                .collect();
            if !inputs.is_empty() {
                send(&inputs)?;
            }
        }
        // SAS 与剪贴板不实现。
        InputKind::Sas | InputKind::Clipboard => {}
    }
    Ok(())
}

fn mouse_input(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn keyboard_input(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// 下发一批输入。
///
/// **返回 0 就是被系统拦了**（锁屏 / UAC 安全桌面 / 比本进程完整级别高的窗口）。
fn send(inputs: &[INPUT]) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    unsafe {
        let sent = SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
        if sent as usize != inputs.len() {
            return Err(meshlink_core::error::Error::Other(format!(
                "注入输入失败（发了 {sent} / {} 个）",
                inputs.len()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 文本每个字符产生按下与松开两次() {
        let inputs = text_inputs("ab");
        assert_eq!(inputs.len(), 4);
        assert_eq!(
            inputs[0],
            TextInput {
                scan: 'a' as u16,
                up: false,
                vk: 0
            }
        );
        assert_eq!(
            inputs[1],
            TextInput {
                scan: 'a' as u16,
                up: true,
                vk: 0
            }
        );
        assert_eq!(
            inputs[2],
            TextInput {
                scan: 'b' as u16,
                up: false,
                vk: 0
            }
        );
        assert_eq!(
            inputs[3],
            TextInput {
                scan: 'b' as u16,
                up: true,
                vk: 0
            }
        );
    }

    #[test]
    fn 回车用虚拟键码而不是_unicode_码位() {
        // `KEYEVENTF_UNICODE` 送 0x0D 在密码框里不生效 —— 回车要走 VK_RETURN。
        let inputs = text_inputs("a\r");
        assert_eq!(inputs.len(), 4);
        assert_eq!(inputs[0].vk, 0, "普通字符用 Unicode 码位");
        assert_eq!(inputs[2].vk, 0x0D, "回车用虚拟键码");
        assert_eq!(inputs[2].scan, 0);
    }

    #[test]
    fn 文本用_unicode_码位而不是虚拟键码() {
        // 密码里的符号在美式布局上没有对应虚拟键码，必须走 Unicode。
        let inputs = text_inputs("@");
        assert_eq!(inputs[0].scan, '@' as u16);
    }

    #[test]
    fn 空文本不产生按键() {
        assert!(text_inputs("").is_empty());
    }

    #[test]
    fn 非_ascii_字符也能编码() {
        let inputs = text_inputs("密");
        assert_eq!(inputs[0].scan, '密' as u16);
    }

    #[test]
    fn 滚轮方向与桌面端一致() {
        // 协议向下为正 → Windows mouseData 为负（向下）。
        assert!(wheel_to_windows(100) < 0);
        assert!(wheel_to_windows(-100) > 0);
        // 一格 ≈ 120（WHEEL_DELTA）。
        assert_eq!(wheel_to_windows(100), -120);
        assert_eq!(wheel_to_windows(0), 0);
    }

    #[test]
    fn 坐标按虚拟桌面归一化() {
        // 虚拟桌面横跨 -3840..1920（左边一块副屏），原点 (-3840, 0) 是左上角。
        let (nx, ny) = normalize_to_virtual(-3840, 0, (-3840, 0, 5760, 2160));
        assert!((0..=5).contains(&nx), "nx={nx}");
        assert!((0..=5).contains(&ny), "ny={ny}");
        // 与一期桌面端同一组输入 → 同一组输出（口径必须一致）。
        let (nx, ny) = normalize_to_virtual(-1920, 1080, (-3840, 0, 5760, 2160));
        assert!((21840..=21850).contains(&nx), "nx={nx}");
        assert!((32760..=32775).contains(&ny), "ny={ny}");
    }

    #[test]
    fn 负坐标副屏也能归一化() {
        // 副屏在左边（-1920..0），正中间是 (-960, 540) → 归一化后约 32768。
        let (nx, ny) = normalize_to_virtual(-960, 540, (-1920, 0, 1920, 1080));
        assert!((32760..=32775).contains(&nx), "nx={nx}");
        assert!((32760..=32775).contains(&ny), "ny={ny}");
    }

    #[test]
    fn 鼠标按键编号与协议一致_0左_1中_2右() {
        assert_eq!(mouse_button_flags(0, true), Some(MOUSEEVENTF_LEFTDOWN));
        assert_eq!(mouse_button_flags(0, false), Some(MOUSEEVENTF_LEFTUP));
        assert_eq!(mouse_button_flags(1, true), Some(MOUSEEVENTF_MIDDLEDOWN));
        assert_eq!(mouse_button_flags(2, true), Some(MOUSEEVENTF_RIGHTDOWN));
        assert_eq!(mouse_button_flags(9, true), None);
    }

    #[test]
    fn 语义键码会先翻译成_windows_虚拟键码() {
        assert_eq!(key_vk_for(keys::VK_ENTER), Some(0x0D));
        assert_eq!(key_vk_for(keys::VK_SPACE), Some(0x20));
        assert_eq!(key_vk_for(keys::VK_BACKSPACE), Some(0x08));
        assert_eq!(key_vk_for(keys::VK_A), Some(0x41));
        assert_eq!(key_vk_for(0xFFFF), None);
    }

    #[test]
    fn 串流坐标按抓屏尺寸等比映射到目标屏幕() {
        // 3200x1440 的屏幕按 1920x864 串流时，画面中心 (960, 432) 映射到物理屏幕中心 (1600, 720)。
        let (dx, dy) = scale_stream_point(960, 432, (1920, 864), (0, 0, 3200, 1440));
        assert_eq!((dx, dy), (1600, 720));
    }
}
