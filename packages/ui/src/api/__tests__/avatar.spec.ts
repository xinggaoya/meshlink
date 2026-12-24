import { describe, expect, it } from 'vitest'
import { AVATAR_GRADIENTS, avatarGradient, avatarInitials } from '../avatar'

describe('avatarGradient', () => {
  it('同一个设备 ID 永远得到同一组颜色', () => {
    expect(avatarGradient('node-abc')).toEqual(avatarGradient('node-abc'))
  })

  it('不同设备 ID 分散到不同的渐变上', () => {
    const ids = ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l']
    const used = new Set(ids.map((id) => avatarGradient(id).from))
    // 12 个设备应该落在多于 1 种渐变上（哈希没有退化到常量）。
    expect(used.size).toBeGreaterThan(1)
  })

  it('只用预置渐变，不返回表外的颜色', () => {
    const known = new Set(AVATAR_GRADIENTS.map((item) => item.from))
    for (const id of ['x1', 'x2', 'x3', 'x4', 'x5', 'x6', 'x7', 'x8', 'x9', 'x10']) {
      expect(known.has(avatarGradient(id).from)).toBe(true)
    }
  })

  it('空 ID 也能拿到渐变（不崩）', () => {
    expect(avatarGradient('').from).toMatch(/^#[0-9a-f]{6}$/)
  })
})

describe('avatarInitials', () => {
  it('中文别名取前两个字（微信风格）', () => {
    expect(avatarInitials('笔记本')).toBe('笔记')
    expect(avatarInitials('客厅')).toBe('客厅')
  })

  it('英文别名取首字母并大写', () => {
    expect(avatarInitials('PC-01')).toBe('P')
    expect(avatarInitials('macbook')).toBe('M')
  })

  it('最多取两个字符', () => {
    expect(avatarInitials('客厅电视')).toBe('客厅')
  })

  it('空别名回退成通用标记', () => {
    expect(avatarInitials('   ')).toBe('·')
  })
})
