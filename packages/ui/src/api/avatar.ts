/**
 * 设备头像（渐变 + 首字）。
 *
 * **为什么不用缩略图**：后端的 `Device` 里没有图片字段，界面也不该为此加字段。
 * 这里按**设备 ID** 哈希出一组稳定渐变 —— 同一台设备在任何设备、任何时候
 * 都是同一个颜色，用户看一眼就知道「这台是上次那台」。
 *
 * 渐变表是手工挑的：两端的白字对比度都 ≥ 4.5:1（WCAG AA），
 * 换新配色时要重新验一遍。
 */

/** 一组渐变色。 */
export interface AvatarGradient {
  /** 起始色。 */
  from: string
  /** 结束色。 */
  to: string
}

/**
 * 预置渐变。
 *
 * 两端都满足「白字对比度 ≥ 4.5:1」，所以首字在哪儿都读得清。
 *
 * 暖色（梅红 / 砖红 / 赭黄）都压过一档 —— 界面整体是冷调的，
 * 太艳的色块会跳出来。
 */
export const AVATAR_GRADIENTS: AvatarGradient[] = [
  { from: '#1d4ed8', to: '#426de6' },
  { from: '#4338ca', to: '#6d64d6' },
  { from: '#6d28d9', to: '#8a53e1' },
  { from: '#9d3f63', to: '#ba537a' },
  { from: '#a84444', to: '#bb5757' },
  { from: '#a35a2e', to: '#af6131' },
  { from: '#0f766e', to: '#11847b' },
  { from: '#0e7490', to: '#0f7f9e' },
  { from: '#047857', to: '#04825e' },
  { from: '#334155', to: '#5d779b' },
]

/** 字符串的稳定哈希（FNV-1a 32 位）。 */
function hash(text: string): number {
  let value = 0x811c9dc5
  for (let index = 0; index < text.length; index += 1) {
    value ^= text.charCodeAt(index)
    // 乘 16777619，用移位代替乘法避免溢出成浮点。
    value = Math.imul(value, 0x01000193) >>> 0
  }
  return value >>> 0
}

/**
 * 取设备 ID 对应的渐变。
 *
 * 同一个 ID 永远返回同一组颜色；不同 ID 尽量分散到不同渐变上。
 */
export function avatarGradient(id: string): AvatarGradient {
  const index = hash(id) % AVATAR_GRADIENTS.length
  return AVATAR_GRADIENTS[index] ?? AVATAR_GRADIENTS[0]!
}

/**
 * 取别名的首字（头像里的文字）。
 *
 * 中文（汉字 / 全角）取**前两个字**，字母取**首字母并大写**；空别名回退成 `·`。
 */
export function avatarInitials(alias: string): string {
  const chars = Array.from(alias.trim())
  if (chars.length === 0) {
    return '·'
  }
  const first = chars[0]!
  // 中文 / 日文 / 韩文取第一个字，字母取首字母。
  const isWide = /[\u3000-\u9fff\uff00-\uffef]/.test(first)
  if (isWide) {
    return chars.slice(0, 2).join('')
  }
  return first.toUpperCase()
}
