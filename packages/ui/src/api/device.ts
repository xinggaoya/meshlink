/**
 * 设备展示规则（链路状态、排序）。
 */
import type { Device } from './types'

/** 链路状态。 */
export type LinkState = 'direct' | 'relay' | 'connecting'

/** 链路状态标签。 */
export const LINK_LABELS: Record<LinkState, string> = {
  direct: '直连',
  relay: '中继',
  connecting: '连接中',
}

/** 没有链路时的标签。 */
export const NO_LINK_LABEL = '未连接'

/** 在线状态标签。 */
export const ONLINE_LABEL = '在线'
/** 离线状态标签。 */
export const OFFLINE_LABEL = '离线'

/**
 * 由后端 `path` 字段推导链路状态。
 *
 * 后端只发三个字面量：`direct` / `relay` / `connecting`；
 * **没有链路时 `path` 是 `null`**（本机就是这种情况 —— 它不跟自己对连）。
 *
 * 两条规则：
 *
 * 1. `path` 为空 → 返回 `null`（「没有链路」），**不能**当成「连接中」：
 *    本机没有链路，显示「连接中」是错的；对端拨号中（`path = "connecting"`）
 *    才该显示「连接中」。
 * 2. 匹配用**精确相等**，不用 `includes`：
 *    `includes('direct')` 会把将来的 `indirect` 误判成「直连」。
 */
export function linkStateOf(device: Device): LinkState | null {
  const path = (device.path ?? '').trim().toLowerCase()
  switch (path) {
    case 'direct':
    case '直连':
      return 'direct'
    case 'relay':
    case '中继':
      return 'relay'
    case 'connecting':
    case '连接中':
      return 'connecting'
    case '':
      // 没有链路（本机）：不是「连接中」。
      return null
    default:
      // 认不出来的字面量：链路确实存在，只是还没定型，按「连接中」显示。
      return 'connecting'
  }
}

/**
 * 链路状态标签文本。
 *
 * 没有链路时返回「未连接」—— **不能返回空串**：
 * 链路断了以后如果什么都不显示，界面上就只剩「在线」，
 * 看着一切正常，实际 ping 不通（「在线」和「连得上」是两件事）。
 */
export function linkLabelOf(device: Device): string {
  const state = linkStateOf(device)
  return state === null ? NO_LINK_LABEL : LINK_LABELS[state]
}

/**
 * 直连路径的地址族标签。
 *
 * 只有**直连**才有地址族（中继走的是中继服务器，跟 IPv4 / IPv6 都无关），
 * 所以不是直连时返回 `null`。
 */
export function pathFamilyLabel(device: Device): 'IPv4' | 'IPv6' | null {
  if (linkStateOf(device) !== 'direct') {
    return null
  }
  const family = (device.path_family ?? '').trim().toLowerCase()
  if (family === 'ipv6') {
    return 'IPv6'
  }
  if (family === 'ipv4') {
    return 'IPv4'
  }
  return null
}

/** 本机排在首位，其余按别名排序。 */
export function sortDevices(list: Device[]): Device[] {
  return [...list].sort((a, b) => {
    if (a.is_self !== b.is_self) {
      return a.is_self ? -1 : 1
    }
    return a.alias.localeCompare(b.alias, 'zh-Hans-CN')
  })
}

/**
 * 往返延迟的标签文本。
 *
 * 没有样本时返回 `null`（**不是「0 ms」**—— 那会把「没测到」说成
 * 「快得离谱」）。本机没有对端链路，也没有延迟。
 */
export function rttLabelOf(device: Device): string | null {
  if (device.is_self) {
    return null
  }
  const rtt = device.rtt_ms
  if (rtt === null || rtt === undefined) {
    return null
  }
  return `${rtt} ms`
}

/** 字节数的可读文本（`1.2 MB` 这种）。 */
export function formatBytes(bytes: number | undefined): string {
  const value = bytes ?? 0
  if (value < 1024) {
    return `${value} B`
  }
  const units = ['KB', 'MB', 'GB', 'TB']
  let scaled = value / 1024
  let unit = 0
  while (scaled >= 1024 && unit < units.length - 1) {
    scaled /= 1024
    unit += 1
  }
  return `${scaled.toFixed(1)} ${units[unit]}`
}
