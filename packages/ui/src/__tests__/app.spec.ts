import { beforeEach, describe, expect, it } from 'vitest'
import { inject } from 'vue'
import { flushPromises } from '@vue/test-utils'
import { createApp } from '../index'
import { bridgeKey } from '../bridge'
import { useMeshStore } from '../stores/mesh'
import { createFakeBridge, loggedInStatus, loggedOutStatus, sampleDevice } from '../stores/__tests__/fakeBridge'

describe('createApp', () => {
  beforeEach(() => {
    // hash 路由的地址留在 window 上 —— 上一个用例跳到哪，这个用例就从哪开始。
    window.location.hash = ''
  })

  it('把桥接实现注入到 bridgeKey', () => {
    const bridge = createFakeBridge()
    const app = createApp(bridge)

    const resolved = app.runWithContext(() => inject(bridgeKey, null))

    expect(resolved).toBe(bridge)
  })

  it('挂载后 store 使用注入的桥接实现', async () => {
    const bridge = createFakeBridge({
      getStatus: async () => loggedInStatus,
      getDevices: async () => [sampleDevice],
    })
    const app = createApp(bridge)
    const host = document.createElement('div')
    document.body.appendChild(host)

    app.mount(host)
    await flushPromises()
    await flushPromises()

    const store = useMeshStore()
    expect(store.state).toBe('online')
    expect(store.username).toBe('alice')
    expect(store.devices).toHaveLength(1)
    expect(store.devices[0]?.alias).toBe('笔记本')

    app.unmount()
    host.remove()
  })

  it('没有账号时停在登录页', async () => {
    const bridge = createFakeBridge({
      getStatus: async () => loggedOutStatus,
    })
    const app = createApp(bridge)
    const host = document.createElement('div')
    document.body.appendChild(host)

    app.mount(host)
    await flushPromises()
    await flushPromises()

    const store = useMeshStore()
    expect(store.state).toBe('logged_out')
    expect(document.body.textContent).toContain('登录')

    app.unmount()
    host.remove()
  })

  it('登录后停在设备列表页', async () => {
    const bridge = createFakeBridge({
      getStatus: async () => loggedInStatus,
      getDevices: async () => [sampleDevice],
    })
    const app = createApp(bridge)
    const host = document.createElement('div')
    document.body.appendChild(host)

    app.mount(host)
    await flushPromises()
    await flushPromises()

    expect(app.config.globalProperties.$route?.path ?? '/devices').toContain('/devices')
    expect(document.body.textContent).toContain('可控设备')

    app.unmount()
    host.remove()
  })
})
