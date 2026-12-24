//! 跨平台的**语义键码表**与各平台的原生键码翻译。
//!
//! ## 为什么需要这一层
//!
//! 浏览器的 `KeyboardEvent.code` 是**物理键位**（`KeyA` / `Digit1` / `ShiftLeft`），
//! Windows 用**虚拟键码**（VK_*），X11 用 **keysym**，macOS 用**虚拟键码**（ANSI 布局）。
//! 四套编号互不相同，所以协议里走一套**自己的语义键码**，
//! 由本模块翻译成各平台的原生码。
//!
//! ## 为什么翻译是纯函数
//!
//! 三个平台的键码表都在这里，**Windows CI 上就能测** Linux / macOS 的翻译** ——
//! 不用为了测一张表去装一台 Linux 或 macOS。

// 键码常量用 `VK_` 前缀是行业惯例（与 Windows 的 `VK_*` 对齐），
// 但 Rust 的 `non_upper_case_globals` 会盯上 `VK_F5` 里的那个小写 f。
#![allow(non_upper_case_globals)]

/// 字母 A 的语义键码（字母是连续的 ASCII 值）。
pub const VK_A: u16 = 0x41;
/// 字母 Z 的语义键码。
pub const VK_Z: u16 = 0x5A;
/// 数字 0 的语义键码。
pub const VK_0: u16 = 0x30;
/// 数字 9 的语义键码。
pub const VK_9: u16 = 0x39;
/// 数字 1 的语义键码。
pub const VK_1: u16 = 0x31;
/// 功能键 F1 的语义键码（F1–F12 连续）。
pub const VK_F1: u16 = 0x70;
/// 功能键 F2 的语义键码。
pub const VK_F2: u16 = 0x71;
/// 功能键 F3 的语义键码。
pub const VK_F3: u16 = 0x72;
/// 功能键 F4 的语义键码。
pub const VK_F4: u16 = 0x73;
/// 功能键 F5 的语义键码。
pub const VK_F5: u16 = 0x74;
/// 功能键 F6 的语义键码。
pub const VK_F6: u16 = 0x75;
/// 功能键 F7 的语义键码。
pub const VK_F7: u16 = 0x76;
/// 功能键 F8 的语义键码。
pub const VK_F8: u16 = 0x77;
/// 功能键 F9 的语义键码。
pub const VK_F9: u16 = 0x78;
/// 功能键 F10 的语义键码。
pub const VK_F10: u16 = 0x79;
/// 功能键 F11 的语义键码。
pub const VK_F11: u16 = 0x7A;
/// 功能键 F12 的语义键码。
pub const VK_F12: u16 = 0x7B;
/// Shift 键。
pub const VK_SHIFT: u16 = 0x100;
/// Control 键。
pub const VK_CTRL: u16 = 0x101;
/// Alt 键。
pub const VK_ALT: u16 = 0x102;
/// Meta / Win / Command 键。
pub const VK_META: u16 = 0x103;
/// 回车键。
pub const VK_ENTER: u16 = 0x104;
/// Esc 键。
pub const VK_ESC: u16 = 0x105;
/// 退格键。
pub const VK_BACKSPACE: u16 = 0x106;
/// Tab 键。
pub const VK_TAB: u16 = 0x107;
/// 空格键。
pub const VK_SPACE: u16 = 0x108;
/// 左方向键。
pub const VK_LEFT: u16 = 0x109;
/// 右方向键。
pub const VK_RIGHT: u16 = 0x10A;
/// 上方向键。
pub const VK_UP: u16 = 0x10B;
/// 下方向键。
pub const VK_DOWN: u16 = 0x10C;
/// Delete 键。
pub const VK_DELETE: u16 = 0x10D;
/// Home 键。
pub const VK_HOME: u16 = 0x10E;
/// End 键。
pub const VK_END: u16 = 0x10F;
/// Page Up 键。
pub const VK_PAGE_UP: u16 = 0x110;
/// Page Down 键。
pub const VK_PAGE_DOWN: u16 = 0x111;
/// 分号 `;`。
pub const VK_SEMICOLON: u16 = 0x112;
/// 逗号 `,`。
pub const VK_COMMA: u16 = 0x113;
/// 句点 `.`。
pub const VK_PERIOD: u16 = 0x114;
/// 斜杠 `/`。
pub const VK_SLASH: u16 = 0x115;
/// 反斜杠 `\`。
pub const VK_BACKSLASH: u16 = 0x116;
/// 单引号 `'`。
pub const VK_QUOTE: u16 = 0x117;
/// 左方括号 `[`。
pub const VK_BRACKET_LEFT: u16 = 0x118;
/// 右方括号 `]`。
pub const VK_BRACKET_RIGHT: u16 = 0x119;
/// 减号 `-`。
pub const VK_MINUS: u16 = 0x11A;
/// 等号 `=`。
pub const VK_EQUAL: u16 = 0x11B;
/// 反引号 `` ` ``。
pub const VK_BACKQUOTE: u16 = 0x11C;

/// 平台。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Windows。
    Windows,
    /// Linux（X11）。
    Linux,
    /// macOS。
    MacOs,
}

/// 浏览器 `KeyboardEvent.code` → 语义键码。
///
/// **支持有明确物理位置的键**（字母、数字、功能键、修饰键、方向键、编辑键、
/// 以及美式布局上的标点键）。
///
/// **不支持的键返回 `None`** —— 前端据此不发送该键
/// （而不是发一个错位的键）。
///
/// **为什么标点键也映射**：浏览器给的 `code` 是**物理键位**（`Semicolon` /
/// `Comma` / `Slash` …），跟被控端的键盘布局无关；语义键码再翻译成各平台的
/// 原生码，注入时才按被控端的布局出字符。少了这一步，远端就打不出
/// `,` `.` `/` `;` 这些写代码、填表必用的符号。
pub fn from_browser_code(code: &str) -> Option<u16> {
    // 字母：KeyA – KeyZ。
    if let Some(rest) = code.strip_prefix("Key") {
        let mut chars = rest.chars();
        let letter = chars.next()?;
        if chars.next().is_some() || !letter.is_ascii_uppercase() {
            return None;
        }
        return Some(VK_A + (letter as u16 - 'A' as u16));
    }
    // 数字：Digit0 – Digit9。
    if let Some(rest) = code.strip_prefix("Digit") {
        let mut chars = rest.chars();
        let digit = chars.next()?;
        if chars.next().is_some() || !digit.is_ascii_digit() {
            return None;
        }
        return Some(VK_0 + (digit as u16 - '0' as u16));
    }
    // 功能键：F1 – F12。
    if let Some(rest) = code.strip_prefix('F') {
        if let Ok(number) = rest.parse::<u16>() {
            if (1..=12).contains(&number) {
                return Some(VK_F1 + number - 1);
            }
        }
        return None;
    }
    // 具名键。
    Some(match code {
        "ShiftLeft" | "ShiftRight" => VK_SHIFT,
        "ControlLeft" | "ControlRight" => VK_CTRL,
        "AltLeft" | "AltRight" => VK_ALT,
        "MetaLeft" | "MetaRight" | "OSLeft" | "OSRight" => VK_META,
        "Enter" => VK_ENTER,
        "Escape" => VK_ESC,
        "Backspace" => VK_BACKSPACE,
        "Tab" => VK_TAB,
        "Space" => VK_SPACE,
        "ArrowLeft" => VK_LEFT,
        "ArrowRight" => VK_RIGHT,
        "ArrowUp" => VK_UP,
        "ArrowDown" => VK_DOWN,
        "Delete" => VK_DELETE,
        "Home" => VK_HOME,
        "End" => VK_END,
        "PageUp" => VK_PAGE_UP,
        "PageDown" => VK_PAGE_DOWN,
        // 标点键（美式布局的物理键位）。
        "Semicolon" => VK_SEMICOLON,
        "Comma" => VK_COMMA,
        "Period" => VK_PERIOD,
        "Slash" => VK_SLASH,
        "Backslash" => VK_BACKSLASH,
        "Quote" => VK_QUOTE,
        "BracketLeft" => VK_BRACKET_LEFT,
        "BracketRight" => VK_BRACKET_RIGHT,
        "Minus" => VK_MINUS,
        "Equal" => VK_EQUAL,
        "Backquote" => VK_BACKQUOTE,
        _ => return None,
    })
}

/// 语义键码 → Windows 虚拟键码。
pub fn windows_vk(vk: u16) -> Option<u32> {
    // 字母与数字：ASCII 就是虚拟键码。
    if (VK_0..=VK_9).contains(&vk) || (VK_A..=VK_Z).contains(&vk) {
        return Some(vk as u32);
    }
    Some(match vk {
        VK_F1..=VK_F12 => 0x70 + u32::from(vk - VK_F1),
        VK_SHIFT => 0x10,
        VK_CTRL => 0x11,
        VK_ALT => 0x12,
        VK_META => 0x5B,
        VK_ENTER => 0x0D,
        VK_ESC => 0x1B,
        VK_BACKSPACE => 0x08,
        VK_TAB => 0x09,
        VK_SPACE => 0x20,
        VK_LEFT => 0x25,
        VK_UP => 0x26,
        VK_RIGHT => 0x27,
        VK_DOWN => 0x28,
        VK_DELETE => 0x2E,
        VK_HOME => 0x24,
        VK_END => 0x23,
        VK_PAGE_UP => 0x21,
        VK_PAGE_DOWN => 0x22,
        // 标点键：Windows 用 `VK_OEM_*`（美式布局上的符号键）。
        VK_SEMICOLON => 0xBA,     // VK_OEM_1
        VK_EQUAL => 0xBB,         // VK_OEM_PLUS
        VK_COMMA => 0xBC,         // VK_OEM_COMMA
        VK_MINUS => 0xBD,         // VK_OEM_MINUS
        VK_PERIOD => 0xBE,        // VK_OEM_PERIOD
        VK_SLASH => 0xBF,         // VK_OEM_2
        VK_BACKQUOTE => 0xC0,     // VK_OEM_3
        VK_BRACKET_LEFT => 0xDB,  // VK_OEM_4
        VK_BACKSLASH => 0xDC,     // VK_OEM_5
        VK_BRACKET_RIGHT => 0xDD, // VK_OEM_6
        VK_QUOTE => 0xDE,         // VK_OEM_7
        _ => return None,
    })
}

/// 语义键码 → X11 keysym。
pub fn linux_keysym(vk: u16) -> Option<u32> {
    // 数字：ASCII。
    if (VK_0..=VK_9).contains(&vk) {
        return Some(vk as u32);
    }
    // 字母：小写字母的 keysym 就是 ASCII；大写要减 0x20。
    if (VK_A..=VK_Z).contains(&vk) {
        return Some((vk as u32) - 0x20);
    }
    Some(match vk {
        VK_F1..=VK_F12 => 0xFFBE + u32::from(vk - VK_F1),
        VK_SHIFT => 0xFFE1,
        VK_CTRL => 0xFFE3,
        VK_ALT => 0xFFE9,
        VK_META => 0xFFEB,
        VK_ENTER => 0xFF0D,
        VK_ESC => 0xFF1B,
        VK_BACKSPACE => 0xFF08,
        VK_TAB => 0xFF09,
        VK_SPACE => 0x20,
        VK_LEFT => 0xFF51,
        VK_UP => 0xFF52,
        VK_RIGHT => 0xFF53,
        VK_DOWN => 0xFF54,
        VK_DELETE => 0xFFFF,
        VK_HOME => 0xFF50,
        VK_END => 0xFF57,
        VK_PAGE_UP => 0xFF55,
        VK_PAGE_DOWN => 0xFF56,
        // 标点键：X11 的 keysym 就是字符本身（ASCII）。
        VK_SEMICOLON => 0x3B,
        VK_COMMA => 0x2C,
        VK_PERIOD => 0x2E,
        VK_SLASH => 0x2F,
        VK_BACKSLASH => 0x5C,
        VK_QUOTE => 0x27,
        VK_BRACKET_LEFT => 0x5B,
        VK_BRACKET_RIGHT => 0x5D,
        VK_MINUS => 0x2D,
        VK_EQUAL => 0x3D,
        VK_BACKQUOTE => 0x60,
        _ => return None,
    })
}

/// 语义键码 → macOS 虚拟键码（ANSI 布局）。
pub fn mac_keycode(vk: u16) -> Option<u16> {
    // 数字：0–9 在 ANSI 布局里是 29–38。
    if (VK_0..=VK_9).contains(&vk) {
        return Some(29 + (vk - VK_0));
    }
    // 字母：A–Z 在 ANSI 布局里是 0–25。
    if (VK_A..=VK_Z).contains(&vk) {
        return Some(vk - VK_A);
    }
    Some(match vk {
        // macOS 的 F 键码**不是连续的**（键盘布局的遗产），所以逐个列。
        VK_F1 => 122,
        VK_F2 => 120,
        VK_F3 => 99,
        VK_F4 => 118,
        VK_F5 => 96,
        VK_F6 => 97,
        VK_F7 => 98,
        VK_F8 => 100,
        VK_F9 => 101,
        VK_F10 => 109,
        VK_F11 => 103,
        VK_F12 => 111,
        VK_SHIFT => 56,
        VK_CTRL => 59,
        VK_ALT => 58,
        VK_META => 55,
        VK_ENTER => 36,
        VK_ESC => 53,
        VK_BACKSPACE => 51,
        VK_TAB => 48,
        VK_SPACE => 49,
        VK_LEFT => 123,
        VK_RIGHT => 124,
        VK_UP => 126,
        VK_DOWN => 125,
        // macOS 的「删除」分两个：退格 51、前向删除 117。
        VK_DELETE => 117,
        VK_HOME => 115,
        VK_END => 119,
        VK_PAGE_UP => 116,
        VK_PAGE_DOWN => 121,
        // 标点键：ANSI 布局的虚拟键码（跟 `inject/macos.rs` 的字符表一致）。
        VK_SEMICOLON => 41,
        VK_COMMA => 43,
        VK_PERIOD => 47,
        VK_SLASH => 44,
        VK_BACKSLASH => 42,
        VK_QUOTE => 39,
        VK_BRACKET_LEFT => 33,
        VK_BRACKET_RIGHT => 30,
        VK_MINUS => 27,
        VK_EQUAL => 24,
        VK_BACKQUOTE => 50,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 浏览器键名能翻译成语义键码() {
        assert_eq!(from_browser_code("KeyA"), Some(VK_A));
        assert_eq!(from_browser_code("Digit1"), Some(VK_1));
        assert_eq!(from_browser_code("ShiftLeft"), Some(VK_SHIFT));
        assert_eq!(from_browser_code("F5"), Some(VK_F5));
        assert_eq!(from_browser_code("ArrowLeft"), Some(VK_LEFT));
    }

    #[test]
    fn 未知键名返回空() {
        assert_eq!(from_browser_code("Foo"), None);
        assert_eq!(from_browser_code(""), None);
    }

    #[test]
    fn 三平台翻译都有值() {
        for vk in [
            VK_A, VK_1, VK_F5, VK_SHIFT, VK_LEFT, VK_ENTER, VK_ESC, VK_SPACE, VK_DELETE,
        ] {
            assert!(windows_vk(vk).is_some(), "windows 缺 {vk:#x}");
            assert!(linux_keysym(vk).is_some(), "linux 缺 {vk:#x}");
            assert!(mac_keycode(vk).is_some(), "mac 缺 {vk:#x}");
        }
    }

    #[test]
    fn 三平台对同一个语义键给出不同原生码() {
        // 语义键码是跨平台的，原生码各自不同 —— 这正是要翻译的原因。
        assert_ne!(windows_vk(VK_A), linux_keysym(VK_A));
    }

    #[test]
    fn 字母在字母表末尾不会越界() {
        assert_eq!(from_browser_code("KeyZ"), Some(VK_Z));
        // KeyAA 不是合法的键名。
        assert_eq!(from_browser_code("KeyAA"), None);
    }

    #[test]
    fn 功能键超出范围返回空() {
        assert_eq!(from_browser_code("F13"), None);
        assert_eq!(from_browser_code("F0"), None);
    }

    /// 标点键的完整对照表（浏览器 code → 语义键码 → 三个平台的原生码）。
    ///
    /// **必须与前端 `packages/ui/src/api/keys.ts` 逐字对应** ——
    /// 两边各改一处的话，那个平台的标点键就静默地打不出来了。
    const 标点键对照表: [(&str, u16, u32, u32, u16); 11] = [
        // (浏览器 code, 语义键码, Windows VK, X11 keysym, macOS keycode)
        ("Semicolon", VK_SEMICOLON, 0xBA, 0x3B, 41),
        ("Comma", VK_COMMA, 0xBC, 0x2C, 43),
        ("Period", VK_PERIOD, 0xBE, 0x2E, 47),
        ("Slash", VK_SLASH, 0xBF, 0x2F, 44),
        ("Backslash", VK_BACKSLASH, 0xDC, 0x5C, 42),
        ("Quote", VK_QUOTE, 0xDE, 0x27, 39),
        ("BracketLeft", VK_BRACKET_LEFT, 0xDB, 0x5B, 33),
        ("BracketRight", VK_BRACKET_RIGHT, 0xDD, 0x5D, 30),
        ("Minus", VK_MINUS, 0xBD, 0x2D, 27),
        ("Equal", VK_EQUAL, 0xBB, 0x3D, 24),
        ("Backquote", VK_BACKQUOTE, 0xC0, 0x60, 50),
    ];

    #[test]
    fn 标点键三平台都有映射且值一致() {
        for (code, vk, win, linux, mac) in 标点键对照表 {
            assert_eq!(
                from_browser_code(code),
                Some(vk),
                "{code} 翻译成语义键码不对"
            );
            assert_eq!(windows_vk(vk), Some(win), "{code} 的 Windows 虚拟键码不对");
            assert_eq!(linux_keysym(vk), Some(linux), "{code} 的 X11 keysym 不对");
            assert_eq!(mac_keycode(vk), Some(mac), "{code} 的 macOS 虚拟键码不对");
        }
    }

    #[test]
    fn 标点键码不与已有区间撞车() {
        // 标点键从 `0x112` 往后排，不能盖住已有的编辑键区间，
        // 也不能落回 ASCII 区（那边是字母与数字）。
        let codes: Vec<u16> = 标点键对照表.iter().map(|item| item.1).collect();
        assert_eq!(codes[0], 0x112);
        for code in codes {
            assert!(code > VK_PAGE_DOWN, "{code:#x} 盖住了编辑键区间");
            assert!(code > VK_Z, "{code:#x} 落回 ASCII 区了");
        }
    }
}
