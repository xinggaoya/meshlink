import { describe, expect, it } from 'vitest'
import {
  LINK_LABELS,
  formatBytes,
  linkLabelOf,
  linkStateOf,
  rttLabelOf,
  sortDevices,
} from '../device'
import type { Device } from '../types'

/** 造一台设备（只关心 path 的用例改 path 就行）。 */
function device(path: string | null, overrides: Partial<Device> = {}): Device {
  return {
    id: 'peer-1',
    alias: '对端',
    vip: '100.66.0.2',
    online: true,
    path,
    is_self: false,
    ...overrides,
  }
}

describe('linkStateOf', () => {
  it('path 为空时没有链路（不是「连接中」）', () => {
    expect(linkStateOf(device(null))).toBeNull()
    expect(linkStateOf(device(''))).toBeNull()
    expect(linkStateOf(device('   '))).toBeNull()
  })

  it('本机（path 为 null）算不出链路状态', () => {
    // 后端对本机给 path = null / online = true。
    expect(linkStateOf(device(null, { is_self: true, online: true }))).toBeNull()
  })

  it('后端的三个字面量都能识别', () => {
    expect(linkStateOf(device('direct'))).toBe('direct')
    expect(linkStateOf(device('relay'))).toBe('relay')
    expect(linkStateOf(device('connecting'))).toBe('connecting')
  })

  it('大小写与首尾空白不影响判断', () => {
    expect(linkStateOf(device('Direct'))).toBe('direct')
    expect(linkStateOf(device(' relay '))).toBe('relay')
  })

  it('精确匹配：indirect 不会被当成 direct', () => {
    // includes('direct') 会把 'indirect' 误判成「直连」。
    expect(linkStateOf(device('indirect'))).not.toBe('direct')
  })
})

describe('linkLabelOf', () => {
  it('按状态给标签文本', () => {
    expect(linkLabelOf(device('direct'))).toBe(LINK_LABELS.direct)
    expect(linkLabelOf(device('relay'))).toBe(LINK_LABELS.relay)
    expect(linkLabelOf(device('connecting'))).toBe(LINK_LABELS.connecting)
  })

  it('没有链路时显示「未连接」', () => {
    // 链路断了要**说出来**：以前返回空串 → 界面上只剩「在线」，
    // 看着一切正常，实际 ping 不通。
    expect(linkLabelOf(device(null))).toBe('未连接')
  })
})

describe('rttLabelOf', () => {
  it('有样本时给出延迟文本', () => {
    expect(rttLabelOf(device('direct', { rtt_ms: 23 }))).toBe('23 ms')
    expect(rttLabelOf(device('direct', { rtt_ms: 0 }))).toBe('0 ms')
  })

  it('没有样本时不显示（不能拿「0 ms」代替「没测到」）', () => {
    expect(rttLabelOf(device('direct'))).toBeNull()
    expect(rttLabelOf(device('direct', { rtt_ms: null }))).toBeNull()
  })

  it('本机没有对端链路，不显示延迟', () => {
    expect(rttLabelOf(device(null, { is_self: true, rtt_ms: 5 }))).toBeNull()
  })
})

describe('formatBytes', () => {
  it('小于 1 KB 用字节', () => {
    expect(formatBytes(0)).toBe('0 B')
    expect(formatBytes(512)).toBe('512 B')
    expect(formatBytes(1023)).toBe('1023 B')
  })

  it('往上取单位并保留一位小数', () => {
    expect(formatBytes(1024)).toBe('1.0 KB')
    expect(formatBytes(1536)).toBe('1.5 KB')
    expect(formatBytes(1024 * 1024)).toBe('1.0 MB')
    expect(formatBytes(1024 * 1024 * 1024)).toBe('1.0 GB')
  })

  it('缺失的数值当成 0', () => {
    expect(formatBytes(undefined)).toBe('0 B')
  })
})

describe('sortDevices', () => {
  it('本机排第一，其余按别名排', () => {
    const list = [
      device('direct', { id: 'b', alias: '笔记本' }),
      device('direct', { id: 'c', alias: '工作站' }),
      device(null, { id: 'a', alias: '本机', is_self: true }),
    ]

    const sorted = sortDevices(list)

    expect(sorted[0]?.is_self).toBe(true)
    // 其余按别名升序（具体顺序跟 ICU 的中文排序有关，不写死）。
    const rest = sorted.slice(1).map((item) => item.alias)
    expect(rest).toEqual([...rest].sort((a, b) => a.localeCompare(b, 'zh-Hans-CN')))
  })

  it('不改动原数组', () => {
    const list = [device('direct', { id: 'b', alias: 'b' }), device('direct', { id: 'a', alias: 'a' })]
    const before = list.map((item) => item.id)

    sortDevices(list)

    expect(list.map((item) => item.id)).toEqual(before)
  })
})
