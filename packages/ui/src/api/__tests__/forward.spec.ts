import { describe, expect, it } from 'vitest'
import { DEFAULT_LISTEN_ADDR, DEFAULT_TARGET_ADDR, parseSocketAddr } from '../forward'

describe('parseSocketAddr', () => {
  it('接受合法的 ip:port', () => {
    expect(parseSocketAddr('0.0.0.0:3390')).toEqual({ ok: true, value: '0.0.0.0:3390' })
    expect(parseSocketAddr('127.0.0.1:3389')).toEqual({ ok: true, value: '127.0.0.1:3389' })
    expect(parseSocketAddr(' 100.66.0.2:22 ')).toEqual({ ok: true, value: '100.66.0.2:22' })
  })

  it('空地址报错', () => {
    expect(parseSocketAddr('   ')).toEqual({ ok: false, error: '地址不能为空' })
  })

  it('缺端口报错', () => {
    expect(parseSocketAddr('127.0.0.1')).toEqual({ ok: false, error: '格式应为 ip:端口' })
    expect(parseSocketAddr('127.0.0.1:')).toEqual({ ok: false, error: '格式应为 ip:端口' })
  })

  it('主机名不行（后端只认 IP）', () => {
    expect(parseSocketAddr('example.com:80')).toEqual({ ok: false, error: '需要填写 IP 地址' })
  })

  it('IP 段超范围报错', () => {
    expect(parseSocketAddr('999.0.0.1:80')).toEqual({ ok: false, error: '需要填写 IP 地址' })
  })

  it('端口越界报错', () => {
    expect(parseSocketAddr('127.0.0.1:0')).toEqual({
      ok: false,
      error: '端口需要在 1-65535 之间',
    })
    expect(parseSocketAddr('127.0.0.1:70000')).toEqual({
      ok: false,
      error: '端口需要在 1-65535 之间',
    })
    expect(parseSocketAddr('127.0.0.1:abc')).toEqual({
      ok: false,
      error: '端口需要在 1-65535 之间',
    })
  })

  it('默认值本身合法', () => {
    expect(parseSocketAddr(DEFAULT_LISTEN_ADDR).ok).toBe(true)
    expect(parseSocketAddr(DEFAULT_TARGET_ADDR).ok).toBe(true)
  })
})
