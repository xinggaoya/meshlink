import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'

const { invokeMock, listenMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  listenMock: vi.fn(),
}))

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: listenMock,
}))

import { createApp } from '@meshlink/ui'
import { createDesktopBridge } from '../bridge'

describe('桌面端装配', () => {
  beforeEach(() => {
    invokeMock.mockReset()
    listenMock.mockReset()
    listenMock.mockResolvedValue(() => {})
  })

  it('挂载 @meshlink/ui 后渲染界面并落到未连接状态', async () => {
    invokeMock.mockRejectedValue({ kind: 'daemon_down' })

    const app = createApp(createDesktopBridge())
    const host = document.createElement('div')
    host.id = 'app'
    document.body.appendChild(host)

    app.mount(host)
    await flushPromises()
    await flushPromises()

    expect(document.body.textContent).toContain('可控设备')
    expect(document.body.textContent).toContain('未连接')

    app.unmount()
    host.remove()
  })
})
