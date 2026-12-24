import { describe, expect, it } from 'vitest'
import { ALIAS_EMPTY_MESSAGE, ALIAS_MAX_LENGTH, aliasLength, clampAlias } from '../alias'

describe('clampAlias', () => {
  it('去掉首尾空白', () => {
    const result = clampAlias('  laptop  ')
    expect(result).toEqual({ ok: true, value: 'laptop' })
  })

  it('按字符截断到 32 个', () => {
    const result = clampAlias('a'.repeat(40))
    expect(result.ok).toBe(true)
    if (result.ok) {
      expect(result.value).toBe('a'.repeat(ALIAS_MAX_LENGTH))
      expect(result.value.length).toBe(32)
    }
  })

  it('全空白非法', () => {
    const result = clampAlias('   \t\n  ')
    expect(result.ok).toBe(false)
    if (!result.ok) {
      expect(result.error).toBe(ALIAS_EMPTY_MESSAGE)
    }
  })

  it('空字符串非法', () => {
    expect(clampAlias('').ok).toBe(false)
  })

  it('emoji 按字符计', () => {
    const result = clampAlias('😀'.repeat(40))
    expect(result.ok).toBe(true)
    if (result.ok) {
      expect(Array.from(result.value)).toHaveLength(32)
      expect(result.value).toBe('😀'.repeat(32))
    }
  })

  it('中英文混排按字符计', () => {
    const source = '设备😀'.repeat(12)
    const result = clampAlias(source)
    expect(result.ok).toBe(true)
    if (result.ok) {
      expect(aliasLength(result.value)).toBe(32)
      expect(result.value).toBe(Array.from(source).slice(0, 32).join(''))
    }
  })

  it('恰好 32 个字符不截断', () => {
    const source = 'x'.repeat(32)
    const result = clampAlias(source)
    expect(result.ok).toBe(true)
    if (result.ok) {
      expect(result.value).toBe(source)
    }
  })
})
