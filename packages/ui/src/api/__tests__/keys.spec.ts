import { describe, expect, it } from 'vitest'

import {
  fromBrowserCode,
  VK_BACKQUOTE,
  VK_BACKSLASH,
  VK_BRACKET_LEFT,
  VK_BRACKET_RIGHT,
  VK_COMMA,
  VK_EQUAL,
  VK_MINUS,
  VK_PERIOD,
  VK_QUOTE,
  VK_SEMICOLON,
  VK_SLASH,
} from '../keys'

/**
 * 标点键的完整对照表（浏览器 code → 语义键码 → 三个平台的原生码）。
 *
 * **必须与 `crates/meshlink-core/src/desktop/keys.rs` 逐字对应** ——
 * 两边各改一处的话，那个平台的标点键就静默地打不出来了
 * （漏了哪个平台，哪边就打不出 `,` `.` `/` 这些符号）。
 */
const 标点键对照表: {
  code: string
  vk: number
  windows: number
  linux: number
  mac: number
}[] = [
  // (浏览器 code, 语义键码, Windows VK, X11 keysym, macOS keycode)
  { code: 'Semicolon', vk: VK_SEMICOLON, windows: 0xba, linux: 0x3b, mac: 41 },
  { code: 'Comma', vk: VK_COMMA, windows: 0xbc, linux: 0x2c, mac: 43 },
  { code: 'Period', vk: VK_PERIOD, windows: 0xbe, linux: 0x2e, mac: 47 },
  { code: 'Slash', vk: VK_SLASH, windows: 0xbf, linux: 0x2f, mac: 44 },
  { code: 'Backslash', vk: VK_BACKSLASH, windows: 0xdc, linux: 0x5c, mac: 42 },
  { code: 'Quote', vk: VK_QUOTE, windows: 0xde, linux: 0x27, mac: 39 },
  { code: 'BracketLeft', vk: VK_BRACKET_LEFT, windows: 0xdb, linux: 0x5b, mac: 33 },
  { code: 'BracketRight', vk: VK_BRACKET_RIGHT, windows: 0xdd, linux: 0x5d, mac: 30 },
  { code: 'Minus', vk: VK_MINUS, windows: 0xbd, linux: 0x2d, mac: 27 },
  { code: 'Equal', vk: VK_EQUAL, windows: 0xbb, linux: 0x3d, mac: 24 },
  { code: 'Backquote', vk: VK_BACKQUOTE, windows: 0xc0, linux: 0x60, mac: 50 },
]

describe('键码表', () => {
  it('标点键都能翻译成语义键码', () => {
    for (const item of 标点键对照表) {
      expect(fromBrowserCode(item.code), item.code).toBe(item.vk)
    }
  })

  it('标点键的语义键码从 0x112 起排且不与已有区间撞车', () => {
    expect(VK_SEMICOLON).toBe(0x112)
    expect(VK_BACKQUOTE).toBe(VK_SEMICOLON + 10)
    // 不能落回 ASCII 区（那边是字母与数字）。
    expect(VK_SEMICOLON).toBeGreaterThan(0x5a)
  })

  it('字母、数字、功能键、编辑键照旧能翻译', () => {
    expect(fromBrowserCode('KeyA')).toBe(0x41)
    expect(fromBrowserCode('Digit1')).toBe(0x31)
    expect(fromBrowserCode('F5')).toBe(0x74)
    expect(fromBrowserCode('ArrowLeft')).toBe(0x109)
    expect(fromBrowserCode('PageDown')).toBe(0x111)
  })

  it('不支持的键返回 null（前端据此不发送）', () => {
    expect(fromBrowserCode('IntlBackslash')).toBeNull()
    expect(fromBrowserCode('NumpadAdd')).toBeNull()
    expect(fromBrowserCode('')).toBeNull()
  })
})
