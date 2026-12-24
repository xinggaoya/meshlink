/**
 * 浏览器 `KeyboardEvent.code` → 语义键码。
 *
 * **与 core 的 `desktop::keys` 保持一致**（两边是同一张表）：
 * 字母与数字用 ASCII 值，功能键从 `0x70` 起，修饰键与编辑键从 `0x100` 起，
 * 标点键从 `0x112` 起。
 *
 * **不支持的键返回 `null`** —— 前端据此不发送该键
 * （而不是发一个错位的键）。
 */

/** 字母 A。 */
export const VK_A = 0x41
/** 字母 Z。 */
export const VK_Z = 0x5a
/** 数字 0。 */
export const VK_0 = 0x30
/** 数字 9。 */
export const VK_9 = 0x39
/** 数字 1。 */
export const VK_1 = 0x31
/** 功能键 F1。 */
export const VK_F1 = 0x70
/** 功能键 F12。 */
export const VK_F12 = 0x7b
/** Shift。 */
export const VK_SHIFT = 0x100
/** Control。 */
export const VK_CTRL = 0x101
/** Alt。 */
export const VK_ALT = 0x102
/** Meta / Win / Command。 */
export const VK_META = 0x103
/** 回车。 */
export const VK_ENTER = 0x104
/** Esc。 */
export const VK_ESC = 0x105
/** 退格。 */
export const VK_BACKSPACE = 0x106
/** Tab。 */
export const VK_TAB = 0x107
/** 空格。 */
export const VK_SPACE = 0x108
/** 左方向键。 */
export const VK_LEFT = 0x109
/** 右方向键。 */
export const VK_RIGHT = 0x10a
/** 上方向键。 */
export const VK_UP = 0x10b
/** 下方向键。 */
export const VK_DOWN = 0x10c
/** Delete。 */
export const VK_DELETE = 0x10d
/** Home。 */
export const VK_HOME = 0x10e
/** End。 */
export const VK_END = 0x10f
/** Page Up。 */
export const VK_PAGE_UP = 0x110
/** Page Down。 */
export const VK_PAGE_DOWN = 0x111
/** 分号 `;`。 */
export const VK_SEMICOLON = 0x112
/** 逗号 `,`。 */
export const VK_COMMA = 0x113
/** 句点 `.`。 */
export const VK_PERIOD = 0x114
/** 斜杠 `/`。 */
export const VK_SLASH = 0x115
/** 反斜杠 `\`。 */
export const VK_BACKSLASH = 0x116
/** 单引号 `'`。 */
export const VK_QUOTE = 0x117
/** 左方括号 `[`。 */
export const VK_BRACKET_LEFT = 0x118
/** 右方括号 `]`。 */
export const VK_BRACKET_RIGHT = 0x119
/** 减号 `-`。 */
export const VK_MINUS = 0x11a
/** 等号 `=`。 */
export const VK_EQUAL = 0x11b
/** 反引号 `` ` ``。 */
export const VK_BACKQUOTE = 0x11c

/** 具名键 → 语义键码。 */
const NAMED: Record<string, number> = {
  ShiftLeft: VK_SHIFT,
  ShiftRight: VK_SHIFT,
  ControlLeft: VK_CTRL,
  ControlRight: VK_CTRL,
  AltLeft: VK_ALT,
  AltRight: VK_ALT,
  MetaLeft: VK_META,
  MetaRight: VK_META,
  OSLeft: VK_META,
  OSRight: VK_META,
  Enter: VK_ENTER,
  Escape: VK_ESC,
  Backspace: VK_BACKSPACE,
  Tab: VK_TAB,
  Space: VK_SPACE,
  ArrowLeft: VK_LEFT,
  ArrowRight: VK_RIGHT,
  ArrowUp: VK_UP,
  ArrowDown: VK_DOWN,
  Delete: VK_DELETE,
  Home: VK_HOME,
  End: VK_END,
  PageUp: VK_PAGE_UP,
  PageDown: VK_PAGE_DOWN,
  // 标点键（美式布局的物理键位）。
  Semicolon: VK_SEMICOLON,
  Comma: VK_COMMA,
  Period: VK_PERIOD,
  Slash: VK_SLASH,
  Backslash: VK_BACKSLASH,
  Quote: VK_QUOTE,
  BracketLeft: VK_BRACKET_LEFT,
  BracketRight: VK_BRACKET_RIGHT,
  Minus: VK_MINUS,
  Equal: VK_EQUAL,
  Backquote: VK_BACKQUOTE,
}

/**
 * 浏览器键名 → 语义键码。
 *
 * 返回 `null` 表示这个键**不支持**（各平台布局相关的键）。
 *
 * **标点键为什么也能映射**：浏览器的 `code` 是**物理键位**（`Semicolon` /
 * `Comma` / `Slash` …），跟被控端的键盘布局无关；语义键码再由被控端翻译成
 * 各平台的原生码，注入时才按那边的布局出字符。
 */
export function fromBrowserCode(code: string): number | null {
  const named = NAMED[code]
  if (named !== undefined) {
    return named
  }
  // 字母：KeyA – KeyZ。
  if (code.startsWith('Key')) {
    const letter = code.slice(3)
    if (letter.length === 1) {
      const upper = letter.toUpperCase()
      if (upper >= 'A' && upper <= 'Z') {
        return upper.charCodeAt(0)
      }
    }
    return null
  }
  // 数字：Digit0 – Digit9。
  if (code.startsWith('Digit')) {
    const digit = code.slice(5)
    if (digit.length === 1 && digit >= '0' && digit <= '9') {
      return digit.charCodeAt(0)
    }
    return null
  }
  // 功能键：F1 – F12。
  if (/^F\d{1,2}$/.test(code)) {
    const number = Number(code.slice(1))
    if (number >= 1 && number <= 12) {
      return VK_F1 + number - 1
    }
    return null
  }
  return null
}
