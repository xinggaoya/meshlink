import { beforeEach, describe, expect, it, vi } from 'vitest'

const { invokeMock, listenMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  listenMock: vi.fn(),
}))

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
  /** 帧通道（测试里只要能构造出来就行）。 */
  Channel: class {
    onmessage: ((message: ArrayBuffer) => void) | null = null
  },
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: listenMock,
}))

import { createDesktopBridge } from '../bridge'

const status = {
  logged_in: true,
  account: {
    account_id: 'acct-1',
    username: 'alice',
    device_id: 'node-1',
    device_name: '本机',
  },
  node_id: 'node-1',
  alias: '本机',
  vip: '100.66.0.1',
  public: null,
  tun: null,
  conflict: null,
  network_id: null,
  version: '0.1.0',
}

describe('桌面端桥接实现', () => {
  beforeEach(() => {
    invokeMock.mockReset()
    listenMock.mockReset()
  })

  it('命令名与后端契约一致', async () => {
    invokeMock.mockResolvedValue(undefined)
    const bridge = createDesktopBridge()

    await bridge.getStatus()
    await bridge.getDevices()
    await bridge.logout()
    await bridge.account()
    await bridge.startDaemon()

    expect(invokeMock.mock.calls.map((call) => call[0])).toEqual([
      'get_status',
      'get_devices',
      'logout',
      'account',
      'start_daemon',
    ])
  })

  it('串流远程桌面的命令名与后端契约一致', async () => {
    invokeMock.mockResolvedValue({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 })
    const bridge = createDesktopBridge()

    await bridge.remoteDesktopOpen?.({ peer: 'node.2' })
    await bridge.remoteDesktopInput?.('ds.1', [{ kind: 'move', x: 1, y: 2 }])
    await bridge.remoteDesktopKeyframe?.('ds.1')
    await bridge.remoteDesktopFeedback?.('ds.1', {
      recv_frames: 10,
      lost_frames: 0,
      dec_ms: 5,
      queue_ms: 5,
    })
    await bridge.remoteDesktopClose?.('ds.1')

    expect(invokeMock.mock.calls.map((call) => call[0])).toEqual([
      'remote_desktop_open',
      'remote_desktop_input',
      'remote_desktop_keyframe',
      'remote_desktop_feedback',
      'remote_desktop_close',
    ])
  })

  it('开机自启走 autostart_status / autostart_set', async () => {
    invokeMock.mockResolvedValue(true)
    const bridge = createDesktopBridge()

    await bridge.autostartStatus?.()
    await bridge.setAutostart?.(true)

    expect(invokeMock.mock.calls.map((call) => call[0])).toEqual([
      'autostart_status',
      'autostart_set',
    ])
    expect(invokeMock).toHaveBeenCalledWith('autostart_set', { enabled: true })
  })

  it('getStatus 返回后端负载', async () => {
    invokeMock.mockResolvedValue(status)
    const bridge = createDesktopBridge()

    await expect(bridge.getStatus()).resolves.toEqual(status)
  })

  it('login 传 username / password / device_name / server', async () => {
    invokeMock.mockResolvedValue(undefined)
    const bridge = createDesktopBridge()

    await bridge.login({
      username: 'alice',
      password: 'secret',
      device_name: '客厅PC',
      server: 'https://example.com:8443',
    })

    expect(invokeMock).toHaveBeenCalledWith('login', {
      username: 'alice',
      password: 'secret',
      device_name: '客厅PC',
      deviceName: '客厅PC',
      server: 'https://example.com:8443',
      // 不选网络 = `null`（账号自己的房间）。
      // **不能是空串**：守护进程会把它当成「一个 id 为空的网络」，
      // 登录直接报「参数不合法：没有这个共享网络（）」。
      network_id: null,
      networkId: null,
    })
  })

  it('点名了共享网络就原样传下去', async () => {
    invokeMock.mockResolvedValue(undefined)
    const bridge = createDesktopBridge()

    await bridge.login({
      username: 'alice',
      password: 'secret',
      network_id: 'net.0123456789abcdef',
    })

    expect(invokeMock).toHaveBeenCalledWith('login', {
      username: 'alice',
      password: 'secret',
      device_name: '',
      deviceName: '',
      server: '',
      network_id: 'net.0123456789abcdef',
      networkId: 'net.0123456789abcdef',
    })
  })

  it('register 传同样的参数', async () => {
    invokeMock.mockResolvedValue(undefined)
    const bridge = createDesktopBridge()

    await bridge.register({ username: 'alice', password: 'secret' })

    expect(invokeMock).toHaveBeenCalledWith('register', {
      username: 'alice',
      password: 'secret',
      device_name: '',
      deviceName: '',
      server: '',
      network_id: null,
      networkId: null,
    })
  })

  it('account 返回后端负载', async () => {
    invokeMock.mockResolvedValue(status.account)
    const bridge = createDesktopBridge()

    await expect(bridge.account()).resolves.toEqual(status.account)
  })

  it('renameDevice 传 id 与 name', async () => {
    invokeMock.mockResolvedValue(undefined)
    const bridge = createDesktopBridge()

    await bridge.renameDevice('peer-1', '台式机')

    expect(invokeMock).toHaveBeenCalledWith('rename_device', { id: 'peer-1', name: '台式机' })
  })

  it('removeDevice 传 id', async () => {
    invokeMock.mockResolvedValue(undefined)
    const bridge = createDesktopBridge()

    await bridge.removeDevice('peer-1')

    expect(invokeMock).toHaveBeenCalledWith('remove_device', { id: 'peer-1' })
  })

  it('setAlias 传递 alias', async () => {
    invokeMock.mockResolvedValue(undefined)
    const bridge = createDesktopBridge()

    await bridge.setAlias('台式机')

    expect(invokeMock).toHaveBeenCalledWith('set_alias', { alias: '台式机' })
  })

  it('后端错误归一化为 { kind, message }', async () => {
    invokeMock.mockRejectedValue({ kind: 'needs_admin', message: '需要管理员权限' })
    const bridge = createDesktopBridge()

    await expect(bridge.getStatus()).rejects.toEqual({
      kind: 'needs_admin',
      message: '需要管理员权限',
    })
  })

  it('未知错误归一化为 daemon_down 并保留原描述', async () => {
    invokeMock.mockRejectedValue(new Error('boom'))
    const bridge = createDesktopBridge()

    await expect(bridge.getStatus()).rejects.toEqual({ kind: 'daemon_down', message: 'boom' })
  })

  it('订阅 meshlink://devices 事件并转发负载', async () => {
    const unlisten = vi.fn()
    listenMock.mockResolvedValue(unlisten)
    const bridge = createDesktopBridge()
    const received: unknown[] = []

    const off = await bridge.onDevices((devices) => received.push(devices))
    const handler = listenMock.mock.calls[0]?.[1] as (event: { payload: unknown }) => void
    handler({ payload: [{ id: 'peer-1' }] })

    expect(listenMock.mock.calls[0]?.[0]).toBe('meshlink://devices')
    expect(received).toEqual([[{ id: 'peer-1' }]])
    expect(off).toBe(unlisten)
  })

  it('订阅 meshlink://status 事件', async () => {
    const unlisten = vi.fn()
    listenMock.mockResolvedValue(unlisten)
    const bridge = createDesktopBridge()

    await bridge.onStatus(() => {})

    expect(listenMock.mock.calls[0]?.[0]).toBe('meshlink://status')
  })
})
