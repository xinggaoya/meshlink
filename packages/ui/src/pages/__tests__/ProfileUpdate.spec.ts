import { describe, expect, it } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import ProfilePage from '../ProfilePage.vue'
import { loggedInStatus } from '../../stores/__tests__/fakeBridge'
import { mountPage, pageButton } from '../../__tests__/pageHarness'

/** 有新版本时的检查结果。 */
const withUpdate = {
  version: '0.2.0',
  notes: '修了一堆东西',
  file: 'meshlink_0.2.0_x64-setup.exe',
  size: 12 * 1024 * 1024,
  ready: false,
}

/** 没有新版本时的检查结果。 */
const withoutUpdate = {
  version: null,
  notes: '',
  file: null,
  size: 0,
  ready: false,
}

describe('ProfilePage 的更新卡片', () => {
  it('平台不支持自动更新时不显示这一块', async () => {
    const { wrapper } = await mountPage(
      ProfilePage,
      { autoUpdate: false, getStatus: async () => loggedInStatus },
      '/me',
    )

    expect(wrapper.text()).not.toContain('检查更新')
  })

  it('已是最新时给一个检查按钮', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        checkUpdate: async () => withoutUpdate,
      },
      '/me',
    )

    expect(wrapper.text()).toContain('检查更新')
    expect(bridge.calls.checkUpdate).toBe(1)
  })

  it('有新版本时显示版本号并能下载', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        checkUpdate: async () => withUpdate,
      },
      '/me',
    )

    expect(wrapper.text()).toContain('0.2.0')
    expect(wrapper.text()).toContain('12.0 MB')

    const button = pageButton(wrapper, '下载更新')
    expect(button).toBeTruthy()

    await button?.trigger('click')
    await flushPromises()

    expect(bridge.calls.downloadUpdate).toBe(1)
  })

  it('下载完成后出现安装按钮', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        checkUpdate: async () => withUpdate,
      },
      '/me',
    )

    const download = pageButton(wrapper, '下载更新')
    await download?.trigger('click')
    await flushPromises()

    // 后端推来「下完了」的进度事件。
    bridge.emitUpdateProgress({
      downloaded: 12 * 1024 * 1024,
      total: 12 * 1024 * 1024,
      percent: 100,
      done: true,
    })
    await flushPromises()

    const install = pageButton(wrapper, '安装')
    expect(install).toBeTruthy()

    await install?.trigger('click')
    await flushPromises()

    expect(bridge.calls.installUpdate).toBe(1)
  })

  it('后端推来「发现了新版本」时亮出新版本', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        checkUpdate: async () => withoutUpdate,
      },
      '/me',
    )

    expect(wrapper.text()).not.toContain('0.3.0')

    bridge.emitUpdateAvailable({
      version: '0.3.0',
      notes: '',
      file: 'meshlink_0.3.0_x64-setup.exe',
      size: 1024,
      ready: false,
    })
    await flushPromises()

    expect(wrapper.text()).toContain('0.3.0')
    expect(pageButton(wrapper, '下载更新')).toBeTruthy()
  })
})
