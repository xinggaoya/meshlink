import { describe, expect, it } from 'vitest'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'

/**
 * 设计令牌的**对比度**检查。
 *
 * 深色主题是新加的，配色一旦调偏（「深色」不等于「对比度低」）就很难看出来，
 * 所以这里把关键的颜色组合按 WCAG 的公式算一遍：正文至少 4.5:1，
 * 大字（标题、标签）至少 3:1。
 */
const here = dirname(fileURLToPath(import.meta.url))
const css = readFileSync(resolve(here, '..', 'tokens.css'), 'utf-8')

/** 取某个块里的变量（`:root` 或 `[data-theme='dark']`）。 */
function tokensOf(selector: string): Record<string, string> {
  const start = css.indexOf(selector)
  expect(start, `样式表里要有 ${selector}`).toBeGreaterThan(-1)
  const open = css.indexOf('{', start)
  const close = css.indexOf('}', open)
  const body = css.slice(open + 1, close)
  const tokens: Record<string, string> = {}
  for (const line of body.split('\n')) {
    const match = /^\s*(--[\w-]+):\s*(#[0-9a-fA-F]{3,8});\s*$/.exec(line)
    if (match) {
      tokens[match[1]] = match[2]
    }
  }
  return tokens
}

/** 相对亮度。 */
function luminance(color: string): number {
  const hex = color.replace('#', '')
  const full =
    hex.length === 3
      ? hex
          .split('')
          .map((c) => c + c)
          .join('')
      : hex
  const channels = [0, 2, 4].map((i) => parseInt(full.slice(i, i + 2), 16) / 255)
  const linear = channels.map((c) =>
    c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4),
  )
  return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]
}

/** 对比度（WCAG 2.x）。 */
function contrast(a: string, b: string): number {
  const la = luminance(a)
  const lb = luminance(b)
  const hi = Math.max(la, lb)
  const lo = Math.min(la, lb)
  return (hi + 0.05) / (lo + 0.05)
}

/** 关键的颜色组合：前景 / 背景。 */
const PAIRS: Array<[string, string, string]> = [
  ['正文', '--ml-color-text', '--ml-color-bg'],
  ['正文', '--ml-color-text', '--ml-color-surface'],
  ['次要文字', '--ml-color-text-muted', '--ml-color-surface'],
  ['主色', '--ml-color-primary', '--ml-color-surface'],
  ['主色', '--ml-color-primary-strong', '--ml-color-primary-soft'],
  ['成功', '--ml-color-success', '--ml-color-success-soft'],
  ['警告', '--ml-color-warning', '--ml-color-warning-soft'],
  ['危险', '--ml-color-danger', '--ml-color-danger-soft'],
]

describe('设计令牌', () => {
  const light = tokensOf(':root')
  const dark = tokensOf("[data-theme='dark']")

  it('浅色主题的关键组合够清楚', () => {
    for (const [name, fg, bg] of PAIRS) {
      const ratio = contrast(light[fg], light[bg])
      expect(ratio, `${name}（${fg} on ${bg}）只有 ${ratio.toFixed(2)}:1`).toBeGreaterThanOrEqual(
        4.5,
      )
    }
  })

  it('深色主题的关键组合够清楚', () => {
    for (const [name, fg, bg] of PAIRS) {
      const ratio = contrast(dark[fg], dark[bg])
      expect(ratio, `${name}（${fg} on ${bg}）只有 ${ratio.toFixed(2)}:1`).toBeGreaterThanOrEqual(
        4.5,
      )
    }
  })

  it('深色主题把两套主题的变量都覆盖了', () => {
    // 少一个变量就会退回浅色的值（深色下会「刺眼」）。
    const colorVars = Object.keys(light).filter((name) => name.startsWith('--ml-color-'))
    for (const name of colorVars) {
      expect(dark[name], `深色主题缺 ${name}`).toBeDefined()
      expect(dark[name], `深色主题的 ${name} 与浅色相同`).not.toBe(light[name])
    }
  })
})
