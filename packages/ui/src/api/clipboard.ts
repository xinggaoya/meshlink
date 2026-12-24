/**
 * 剪贴板复制辅助函数。
 */

/**
 * 把文本写入系统剪贴板。
 *
 * 返回是否成功（部分老旧 WebView 或未授权上下文会失败，由调用方提示手动复制）。
 */
export async function copyText(text: string): Promise<boolean> {
  if (!text) {
    return false
  }
  try {
    if (typeof navigator === 'undefined' || navigator.clipboard === undefined) {
      return false
    }
    await navigator.clipboard.writeText(text)
    return true
  } catch {
    return false
  }
}
