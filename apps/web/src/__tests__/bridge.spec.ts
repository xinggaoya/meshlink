import { describe, expect, it, vi } from 'vitest'
import { createWebBridge } from '../bridge'

/** 造一个 JSON 响应。 */
function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  })
}

/**
 * 造一帧心跳（`0x08`）。
 *
 * 负载是 `[u64 ts][u8 input_state]`（`1` = 输入被系统拦了），
 * 帧格式是 `[u32 len][u8 type][负载]`，`len` 含类型字节。
 */
function heartbeatFrame(inputState: number): Uint8Array {
  const payload = new Uint8Array(9)
  payload[8] = inputState
  const out = new Uint8Array(5 + payload.length)
  new DataView(out.buffer).setUint32(0, payload.length + 1, false)
  out[4] = 0x08
  out.set(payload, 5)
  return out
}

describe('Web 桥接', () => {
  it('查询状态走 POST /api，并带上令牌', async () => {
    const fetchMock = vi.fn(async () =>
      jsonResponse({ type: 'ok', result: { logged_in: true, node_id: 'node.0123456789abcdef' } }),
    )
    vi.stubGlobal('fetch', fetchMock)

    const bridge = createWebBridge({ baseUrl: 'http://127.0.0.1:47831', token: 't' })
    const status = await bridge.getStatus()

    expect(status.logged_in).toBe(true)
    expect(fetchMock).toHaveBeenCalledTimes(1)
    const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit]
    expect(url).toBe('http://127.0.0.1:47831/api')
    expect(init.method).toBe('POST')
    const headers = init.headers as Record<string, string>
    expect(headers['X-Meshlink-Token']).toBe('t')
    expect(JSON.parse(init.body as string)).toEqual({ method: 'status' })
  })

  it('令牌不对时抛错（提示重新取地址）', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response('{}', { status: 401 })))

    const bridge = createWebBridge({ baseUrl: 'http://127.0.0.1:47831', token: 'bad' })
    await expect(bridge.getStatus()).rejects.toThrow(/令牌/)
  })

  it('守护进程回业务错误时把原因带出来', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => jsonResponse({ type: 'err', code: 'not_joined', message: '还没有加入网络' })),
    )

    const bridge = createWebBridge({ baseUrl: 'http://127.0.0.1:47831', token: 't' })
    await expect(bridge.getStatus()).rejects.toMatchObject({
      code: 'not_joined',
      message: '还没有加入网络',
    })
  })

  it('连不上守护进程时报「连不上」', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => {
        throw new TypeError('fetch failed')
      }),
    )

    const bridge = createWebBridge({ baseUrl: 'http://127.0.0.1:47831', token: 't' })
    await expect(bridge.getStatus()).rejects.toMatchObject({ kind: 'daemon_down' })
  })

  it('列端口转发时取 forwards 数组', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => jsonResponse({ type: 'ok', result: { forwards: [{ listen: '0.0.0.0:9000' }] } })),
    )

    const bridge = createWebBridge({ baseUrl: 'http://127.0.0.1:47831', token: 't' })
    const forwards = await bridge.listForwards()

    expect(forwards).toHaveLength(1)
    expect(forwards[0].listen).toBe('0.0.0.0:9000')
  })

  it('URL 上的新令牌优先于 sessionStorage 里的旧令牌', async () => {
    // 场景：守护进程重装过，sessionStorage 里的令牌作废了，
    // 用户按提示用 `meshlink web url` 取了一个新的（URL 上带着）。
    window.sessionStorage.setItem('meshlink.web.token', 'old-token')
    window.history.replaceState(null, '', '/?token=new-token')

    const fetchMock = vi.fn(async () => jsonResponse({ type: 'ok', result: {} }))
    vi.stubGlobal('fetch', fetchMock)

    const bridge = createWebBridge({ baseUrl: 'http://127.0.0.1:47831' })
    await bridge.getStatus()

    const [, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit]
    const headers = init.headers as Record<string, string>
    expect(headers['X-Meshlink-Token']).toBe('new-token')
    // 新令牌要覆盖写回 sessionStorage。
    expect(window.sessionStorage.getItem('meshlink.web.token')).toBe('new-token')
  })

  it('登录时不发空的 network_id', async () => {
    const fetchMock = vi.fn(async () => jsonResponse({ type: 'ok', result: {} }))
    vi.stubGlobal('fetch', fetchMock)

    const bridge = createWebBridge({ baseUrl: 'http://127.0.0.1:47831', token: 't' })
    await bridge.login({ username: 'alice', password: 'pw' })

    const [, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit]
    const body = JSON.parse(init.body as string)
    expect(body.method).toBe('login')
    expect(body.params.network_id).toBeNull()
  })

  it('不传 baseUrl 时走页面自己的来源（换端口启动的控制台也能用）', async () => {
    const fetchMock = vi.fn(async () => jsonResponse({ type: 'ok', result: {} }))
    vi.stubGlobal('fetch', fetchMock)

    const bridge = createWebBridge({ token: 't' })
    await bridge.getStatus()

    const [url] = fetchMock.mock.calls[0] as unknown as [string, RequestInit]
    expect(url.startsWith(window.location.origin)).toBe(true)
    expect(url.endsWith('/api')).toBe(true)
  })

  it('守护进程回的不是 JSON 时给出可读的原因（不抛 JSON 解析错误）', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response('Failed to deserialize the JSON body', { status: 422 })),
    )

    const bridge = createWebBridge({ baseUrl: 'http://127.0.0.1:47831', token: 't' })
    await expect(bridge.getStatus()).rejects.toMatchObject({
      kind: 'api',
      message: expect.stringContaining('Failed to deserialize'),
    })
  })

  it('心跳里的输入状态能通知界面（对方锁屏时给「无法操作」横幅）', async () => {
    const stream = new ReadableStream({
      start(controller) {
        // 两条同样状态的心跳 + 一条恢复正常的 —— 界面只该被通知**变化**。
        controller.enqueue(heartbeatFrame(1))
        controller.enqueue(heartbeatFrame(1))
        controller.enqueue(heartbeatFrame(0))
        controller.close()
      },
    })
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: string) => {
        if (String(url).includes('/frames')) {
          return new Response(stream, { status: 200 })
        }
        return jsonResponse({
          type: 'ok',
          result: { session_id: 'ds.1', w: 1920, h: 1080, fps: 30 },
        })
      }),
    )

    const bridge = createWebBridge({ baseUrl: 'http://127.0.0.1:47831', token: 't' })
    const seen: boolean[] = []
    await bridge.onRemoteInput?.((blocked) => {
      seen.push(blocked)
    })
    await bridge.remoteDesktopOpen?.({ peer: 'node.1' }, () => undefined)
    // 等帧泵把心跳读完。
    await new Promise((resolve) => setTimeout(resolve, 50))

    // **状态没变就不通知**（心跳很密，全推会把横幅刷爆）。
    expect(seen).toEqual([true, false])
  })
})
