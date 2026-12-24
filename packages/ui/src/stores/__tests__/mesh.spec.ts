import { beforeEach, describe, expect, it } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { useMeshStore } from '../mesh'
import {
  bridgeError,
  createFakeBridge,
  loggedInStatus,
  loggedOutStatus,
  sampleDevice,
} from './fakeBridge'

describe('mesh store', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
  })

  it('没有账号时是 logged_out（不再有 not_joined）', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    await store.refresh()

    expect(store.state).toBe('logged_out')
    expect(store.isLoggedOut).toBe(true)
    expect(store.devices).toHaveLength(0)
  })

  it('登录成功后是 online，设备列表可用', async () => {
    const bridge = createFakeBridge({
      getDevices: async () => [sampleDevice],
    })
    const store = useMeshStore(bridge)

    await store.refresh()
    expect(store.state).toBe('logged_out')

    const result = await store.login({ username: 'alice', password: 'secret' })

    expect(result.ok).toBe(true)
    expect(store.state).toBe('online')
    expect(store.username).toBe('alice')
    expect(store.devices).toHaveLength(1)
    expect(store.devices[0]?.alias).toBe('笔记本')
  })

  it('登录时账号名去空白、服务器地址归一化，密码原样传', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    await store.login({
      username: '  alice  ',
      password: ' secret ',
      device_name: '  客厅PC  ',
      server: '  https://example.com:8443  ',
    })

    expect(bridge.calls.login).toHaveLength(1)
    expect(bridge.calls.login[0]).toEqual({
      username: 'alice',
      password: ' secret ',
      device_name: '客厅PC',
      server: 'https://example.com:8443',
    })
  })

  it('设备名留空时传空串（后端取本机名）', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    await store.login({ username: 'alice', password: 'secret', device_name: '   ' })

    expect(bridge.calls.login[0]?.device_name).toBe('')
  })

  it('不填服务器地址时传空串（后端回落内置服务器）', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    await store.login({ username: 'alice', password: 'secret' })

    expect(bridge.calls.login[0]?.server).toBe('')
  })

  it('注册走 register 而不是 login', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    const result = await store.register({ username: 'bob', password: 'secret' })

    expect(result.ok).toBe(true)
    expect(bridge.calls.register).toHaveLength(1)
    expect(bridge.calls.login).toHaveLength(0)
    expect(store.state).toBe('online')
  })

  it('登录失败时返回失败并把后端的描述带出来，状态仍是 logged_out', async () => {
    const bridge = createFakeBridge({
      login: async () => {
        throw bridgeError('api', '账号或密码不对')
      },
    })
    const store = useMeshStore(bridge)

    await store.refresh()
    const result = await store.login({ username: 'alice', password: 'wrong' })

    expect(result.ok).toBe(false)
    expect(result.error).toBe('账号或密码不对')
    expect(store.error).toBe('账号或密码不对')
    expect(store.state).toBe('logged_out')
  })

  it('注册失败（账号已存在）时把后端的描述带出来', async () => {
    const bridge = createFakeBridge({
      register: async () => {
        throw bridgeError('api', '账号已存在')
      },
    })
    const store = useMeshStore(bridge)

    await store.refresh()
    const result = await store.register({ username: 'alice', password: 'secret' })

    expect(result.ok).toBe(false)
    expect(result.error).toBe('账号已存在')
  })

  it('退出登录后回到 logged_out', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    await store.login({ username: 'alice', password: 'secret' })
    expect(store.state).toBe('online')

    const result = await store.logout()

    expect(result.ok).toBe(true)
    expect(bridge.calls.logout).toBe(1)
    expect(store.state).toBe('logged_out')
    expect(store.devices).toHaveLength(0)
  })

  it('退出登录时记住账号名（给「切换账号」预填）', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    await store.login({ username: 'alice', password: 'secret' })
    await store.logout()

    expect(store.lastUsername).toBe('alice')

    store.clearLastUsername()
    expect(store.lastUsername).toBe('')
  })

  it('退出登录失败时返回失败并记下原因', async () => {
    const bridge = createFakeBridge({
      logout: async () => {
        throw bridgeError('api', '退出登录失败：令牌过期')
      },
    })
    const store = useMeshStore(bridge)

    await store.login({ username: 'alice', password: 'secret' })
    const result = await store.logout()

    expect(result.ok).toBe(false)
    expect(result.error).toBe('退出登录失败：令牌过期')
  })

  it('needs_admin 与 offline 是不同状态', async () => {
    const bridge = createFakeBridge({
      getStatus: async () => {
        throw bridgeError('needs_admin')
      },
    })
    const store = useMeshStore(bridge)

    await store.refresh()
    expect(store.state).toBe('needs_admin')
    expect(store.state).not.toBe('offline')
  })

  it('守护进程不可达时为 offline，重试后恢复 online', async () => {
    const bridge = createFakeBridge({
      getStatus: async () => {
        throw bridgeError('daemon_down')
      },
    })
    const store = useMeshStore(bridge)

    await store.refresh()
    expect(store.state).toBe('offline')
    expect(bridge.calls.startDaemon).toBe(0)

    bridge.getStatus = async () => loggedInStatus
    await store.retry()

    expect(bridge.calls.startDaemon).toBe(1)
    expect(store.state).toBe('online')
    expect(store.status?.vip).toBe('100.66.0.1')
  })

  it('拉起守护进程即报 needs_admin 时保持 needs_admin', async () => {
    const bridge = createFakeBridge({
      getStatus: async () => {
        throw bridgeError('daemon_down')
      },
      startDaemon: async () => {
        throw bridgeError('needs_admin')
      },
    })
    const store = useMeshStore(bridge)

    await store.retry()
    expect(store.state).toBe('needs_admin')
  })

  it('后端回 not_joined 时按「没账号」处理', async () => {
    const bridge = createFakeBridge({
      getStatus: async () => {
        throw bridgeError('not_joined')
      },
    })
    const store = useMeshStore(bridge)

    await store.refresh()

    expect(store.state).toBe('logged_out')
    expect(store.devices).toHaveLength(0)
  })

  it('设备改名调后端并刷新设备列表', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    await store.login({ username: 'alice', password: 'secret' })
    const result = await store.renameDevice('peer-1', '  台式机  ')

    expect(result.ok).toBe(true)
    expect(bridge.calls.renameDevice).toEqual([{ id: 'peer-1', name: '台式机' }])
  })

  it('改名失败时返回失败并把后端的描述带出来', async () => {
    const bridge = createFakeBridge({
      renameDevice: async () => {
        throw bridgeError('api', '后端未实现')
      },
    })
    const store = useMeshStore(bridge)

    await store.login({ username: 'alice', password: 'secret' })
    const result = await store.renameDevice('peer-1', '台式机')

    expect(result.ok).toBe(false)
    expect(result.error).toBe('后端未实现')
  })

  it('移除设备调后端', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    await store.login({ username: 'alice', password: 'secret' })
    const result = await store.removeDevice('peer-1')

    expect(result.ok).toBe(true)
    expect(bridge.calls.removeDevice).toEqual(['peer-1'])
  })

  it('移除失败时返回失败并把后端的描述带出来', async () => {
    const bridge = createFakeBridge({
      removeDevice: async () => {
        throw bridgeError('api', '后端未实现')
      },
    })
    const store = useMeshStore(bridge)

    await store.login({ username: 'alice', password: 'secret' })
    const result = await store.removeDevice('peer-1')

    expect(result.ok).toBe(false)
    expect(result.error).toBe('后端未实现')
  })

  it('读账号走 account 命令', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    await store.login({ username: 'alice', password: 'secret' })
    const result = await store.loadAccount()

    expect(result.ok).toBe(true)
    expect(bridge.calls.account).toBe(1)
    expect(store.account?.username).toBe('alice')
  })

  it('设置别名为空白时不提交并给出错误', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    const result = await store.setAlias('   ')

    expect(result.ok).toBe(false)
    expect(result.error).toBe('别名不能为空')
    expect(bridge.calls.setAlias).toHaveLength(0)
  })

  it('设置别名成功后更新本机别名', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    await store.refresh()
    const result = await store.setAlias('  台式机  ')

    expect(result.ok).toBe(true)
    expect(bridge.calls.setAlias).toEqual(['台式机'])
    expect(store.selfAlias).toBe('台式机')
  })

  it('设置别名失败时返回失败并记下原因', async () => {
    const bridge = createFakeBridge({
      setAlias: async () => {
        throw bridgeError('api', '别名不合法')
      },
    })
    const store = useMeshStore(bridge)

    await store.refresh()
    const result = await store.setAlias('台式机')

    expect(result.ok).toBe(false)
    expect(result.error).toBe('别名不合法')
    expect(store.error).toBe('别名不合法')
  })

  it('设备事件到达后更新设备列表', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    await store.refresh()
    await Promise.resolve()
    // 先确认初始是空的：否则「长度是 1」分不清是初始值还是事件推上来的。
    expect(store.devices).toHaveLength(0)

    bridge.emitDevices([sampleDevice])

    expect(store.devices).toHaveLength(1)
    expect(store.devices[0]?.alias).toBe('笔记本')
  })

  it('状态事件到达后切换状态', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    await store.refresh()
    await Promise.resolve()
    bridge.emitStatus(loggedOutStatus)

    expect(store.state).toBe('logged_out')
  })

  it('状态事件推送已登录时进 online', async () => {
    const bridge = createFakeBridge()
    const store = useMeshStore(bridge)

    await store.refresh()
    await Promise.resolve()
    bridge.emitStatus(loggedInStatus)

    expect(store.state).toBe('online')
    expect(store.username).toBe('alice')
  })

  it('入站 UDP 没放行时要提醒用户', async () => {
    const bridge = createFakeBridge({
      getStatus: async () => ({
        ...loggedInStatus,
        firewall: { mode: 'auto', configured: true, allowed: false, error: null, note: null },
      }),
    })
    const store = useMeshStore(bridge)

    await store.refresh()

    expect(store.firewallBlocked).toBe(true)
    expect(store.firewall?.allowed).toBe(false)
  })

  it('申请放行后状态里变成已放行', async () => {
    let allowed = false
    const bridge = createFakeBridge({
      getStatus: async () => ({
        ...loggedInStatus,
        firewall: { mode: 'auto', configured: true, allowed, error: null, note: null },
      }),
      ensureFirewall: async () => {
        allowed = true
        return { mode: 'auto', configured: true, allowed: true, error: null, note: null }
      },
    })
    const store = useMeshStore(bridge)

    await store.refresh()
    expect(store.firewallBlocked).toBe(true)

    const result = await store.ensureFirewall()

    expect(result.ok).toBe(true)
    expect(bridge.calls.ensureFirewall).toBe(1)
    expect(store.firewallBlocked).toBe(false)
  })

  it('放行失败时把原因带出来', async () => {
    const bridge = createFakeBridge({
      ensureFirewall: async () => ({
        mode: 'auto',
        configured: false,
        allowed: false,
        error: '没能加上入站 UDP 放行规则',
        note: null,
      }),
    })
    const store = useMeshStore(bridge)

    const result = await store.ensureFirewall()

    expect(result.ok).toBe(false)
    expect(result.error).toContain('没能加上')
  })
})
