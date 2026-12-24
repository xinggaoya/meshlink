import { describe, expect, it } from 'vitest'
import { DEFAULT_ACCOUNT_SERVER, normalizeServer } from '../defaults'

describe('客户端默认值', () => {
  it('默认账号服务器地址是 https 地址形式', () => {
    expect(DEFAULT_ACCOUNT_SERVER).toMatch(/^https:\/\/[a-z0-9.-]+(:\d+)?$/)
  })

  it('自建服务器地址可以带端口', () => {
    expect(normalizeServer('https://example.com:8443')).toBe('https://example.com:8443')
  })

  it('留空时归一化成空串（后端回落内置服务器）', () => {
    expect(normalizeServer('')).toBe('')
    expect(normalizeServer('   ')).toBe('')
  })

  it('填了地址时去首尾空白后原样传出', () => {
    expect(normalizeServer(' https://example.com:8443 ')).toBe('https://example.com:8443')
    expect(normalizeServer(DEFAULT_ACCOUNT_SERVER)).toBe(DEFAULT_ACCOUNT_SERVER)
  })
})
