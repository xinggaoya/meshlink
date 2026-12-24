/**
 * 别名规则（唯一实现处）。
 *
 * 规则：去首尾空白 → 按字符（Unicode 码点）截到 32 个 → 全空白非法。
 * 页面与 store 共用本模块，Rust 侧对应 `meshlink_core::api::config::clamp_alias`。
 */

/** 别名最大长度（按字符计）。 */
export const ALIAS_MAX_LENGTH = 32

/** 别名为空时的行内错误提示。 */
export const ALIAS_EMPTY_MESSAGE = '别名不能为空'

/** 别名校验结果。 */
export type AliasResult =
  | { ok: true; value: string }
  | { ok: false; error: string }

/** 按字符切分字符串（emoji 等代理对算 1 个字符）。 */
export function toChars(value: string): string[] {
  return Array.from(value)
}

/** 别名长度（按字符计）。 */
export function aliasLength(value: string): number {
  return toChars(value).length
}

/**
 * 规范化别名：去首尾空白并截断到 {@link ALIAS_MAX_LENGTH} 个字符。
 * 全空白视为非法。
 */
export function clampAlias(raw: string): AliasResult {
  const trimmed = raw.trim()
  if (trimmed.length === 0) {
    return { ok: false, error: ALIAS_EMPTY_MESSAGE }
  }
  const chars = toChars(trimmed)
  return {
    ok: true,
    value: chars.length > ALIAS_MAX_LENGTH ? chars.slice(0, ALIAS_MAX_LENGTH).join('') : trimmed,
  }
}
