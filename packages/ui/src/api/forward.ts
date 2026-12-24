/**
 * 端口转发的地址规则（唯一实现处）。
 *
 * 后端（Rust 的 `SocketAddr`）只认 `ip:port`，**不接受主机名**：
 * 监听地址与目标地址都要先在这里校验，格式错就别发请求。
 */

/** 校验结果。 */
export type SocketAddrResult =
  | { ok: true; value: string }
  | { ok: false; error: string }

/** IPv4 的四段，每段 0–255。 */
const IPV4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/

/** 判断是不是合法 IPv4。 */
function isIpv4(host: string): boolean {
  const matched = IPV4.exec(host)
  if (matched === null) {
    return false
  }
  return matched.slice(1).every((part) => {
    const value = Number(part)
    return Number.isInteger(value) && value >= 0 && value <= 255
  })
}

/**
 * 校验并归一化一个 `ip:port` 地址。
 *
 * 规则：
 * - 空 → 「地址不能为空」
 * - 不是一个 `host:port` → 「格式应为 ip:端口」
 * - host 不是 IPv4 → 「需要填写 IP 地址」
 * - 端口不是 1–65535 的整数 → 「端口需要在 1-65535 之间」
 */
export function parseSocketAddr(text: string): SocketAddrResult {
  const trimmed = text.trim()
  if (trimmed.length === 0) {
    return { ok: false, error: '地址不能为空' }
  }

  const separator = trimmed.lastIndexOf(':')
  if (separator <= 0 || separator === trimmed.length - 1) {
    return { ok: false, error: '格式应为 ip:端口' }
  }

  const host = trimmed.slice(0, separator)
  const portText = trimmed.slice(separator + 1)

  if (!isIpv4(host)) {
    return { ok: false, error: '需要填写 IP 地址' }
  }

  if (!/^\d+$/.test(portText)) {
    return { ok: false, error: '端口需要在 1-65535 之间' }
  }
  const port = Number(portText)
  if (!Number.isInteger(port) || port < 1 || port > 65535) {
    return { ok: false, error: '端口需要在 1-65535 之间' }
  }

  return { ok: true, value: `${host}:${port}` }
}

/** 新建转发规则时的默认监听地址（监听所有网卡）。 */
export const DEFAULT_LISTEN_ADDR = '0.0.0.0:3390'

/** 新建转发规则时的默认目标地址（对端本机的远程桌面）。 */
export const DEFAULT_TARGET_ADDR = '127.0.0.1:3389'
