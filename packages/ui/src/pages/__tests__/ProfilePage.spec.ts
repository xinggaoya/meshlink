import { describe, expect, it } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import ProfilePage from '../ProfilePage.vue'
import { loggedInStatus, sampleNetwork, bridgeError } from '../../stores/__tests__/fakeBridge'
import { mountPage, pageButton } from '../../__tests__/pageHarness'

describe('ProfilePage', () => {
  it('显示账号名、设备名、虚拟 IP 与节点 ID', async () => {
    const { wrapper } = await mountPage(
      ProfilePage,
      { getStatus: async () => loggedInStatus },
      '/me',
    )

    expect(wrapper.text()).toContain('alice')
    expect(wrapper.text()).toContain('本机')
    expect(wrapper.text()).toContain('100.66.0.1')
    expect(wrapper.text()).toContain('node-1')
  })

  it('显示版本号', async () => {
    const { wrapper } = await mountPage(
      ProfilePage,
      { getStatus: async () => loggedInStatus },
      '/me',
    )

    expect(wrapper.text()).toContain('0.1.0')
  })

  it('防火墙未放行时给出授权入口', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => ({
          ...loggedInStatus,
          firewall: { mode: 'auto', configured: true, allowed: false, error: null, note: null },
        }),
      },
      '/me',
    )

    expect(wrapper.text()).toContain('入站 UDP 未放行')
    const button = pageButton(wrapper, '授权放行')
    expect(button).toBeTruthy()

    await button?.trigger('click')
    await flushPromises()

    expect(bridge.calls.ensureFirewall).toBe(1)
  })

  it('防火墙已放行时不提醒', async () => {
    const { wrapper } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => ({
          ...loggedInStatus,
          firewall: { mode: 'auto', configured: true, allowed: true, error: null, note: null },
        }),
      },
      '/me',
    )

    expect(wrapper.text()).not.toContain('入站 UDP 未放行')
  })

  it('有深色模式开关，切一下就生效', async () => {
    const { wrapper } = await mountPage(
      ProfilePage,
      { getStatus: async () => loggedInStatus },
      '/me',
    )

    expect(wrapper.text()).toContain('深色模式')
    const toggle = wrapper.find('.n-switch')
    expect(toggle.exists()).toBe(true)

    await toggle.trigger('click')
    await flushPromises()

    expect(document.documentElement.getAttribute('data-theme')).toBe('dark')
  })

  it('退出登录后回到登录页', async () => {
    const { wrapper, router, bridge } = await mountPage(
      ProfilePage,
      { getStatus: async () => loggedInStatus },
      '/me',
    )

    await pageButton(wrapper, '退出登录')?.trigger('click')
    await flushPromises()

    expect(bridge.calls.logout).toBe(1)
    expect(router.currentRoute.value.path).toBe('/login')
  })

  it('列出我加入的共享网络', async () => {
    const { wrapper } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        networks: async () => [sampleNetwork],
      },
      '/me',
    )

    expect(wrapper.text()).toContain('共享网络')
    expect(wrapper.text()).toContain('家里')
    expect(wrapper.text()).toContain('加入口令 join-key-1')
  })

  it('点「进入」就切到那个网络', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        networks: async () => [sampleNetwork],
      },
      '/me',
    )

    await pageButton(wrapper, '进入')?.trigger('click')
    await flushPromises()

    expect(bridge.calls.switchNetwork).toEqual([sampleNetwork.id])
  })

  it('点「退出」就退出那个网络', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        networks: async () => [sampleNetwork],
      },
      '/me',
    )

    await pageButton(wrapper, '退出')?.trigger('click')
    await flushPromises()

    expect(bridge.calls.leaveNetwork).toEqual([sampleNetwork.id])
  })

  it('在共享网络里时能「回到个人网络」', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        // 当前在共享网络里（状态里报着 network_id）。
        getStatus: async () => ({ ...loggedInStatus, network_id: sampleNetwork.id }),
        networks: async () => [sampleNetwork],
      },
      '/me',
    )

    expect(wrapper.text()).toContain('回到个人网络')
    await pageButton(wrapper, '回到个人网络')?.trigger('click')
    await flushPromises()

    expect(bridge.calls.switchToPersonalRoom).toBe(1)
  })

  it('在个人网络里时不显示「回到个人网络」', async () => {
    const { wrapper } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        networks: async () => [sampleNetwork],
      },
      '/me',
    )

    // 当前网络是个人网络（没有 network_id）。
    expect(wrapper.text()).toContain('个人网络')
    expect(pageButton(wrapper, '回到个人网络')).toBeFalsy()
  })

  it('切换账号时也退出登录并回到登录页', async () => {
    const { wrapper, router, bridge } = await mountPage(
      ProfilePage,
      { getStatus: async () => loggedInStatus },
      '/me',
    )

    await pageButton(wrapper, '切换账号')?.trigger('click')
    await flushPromises()

    expect(bridge.calls.logout).toBe(1)
    expect(router.currentRoute.value.path).toBe('/login')
  })

  it('支持浅色、深色、跟随系统三态主题方案切换', async () => {
    const { wrapper } = await mountPage(
      ProfilePage,
      { getStatus: async () => loggedInStatus },
      '/me',
    )

    await pageButton(wrapper, '深色')?.trigger('click')
    await flushPromises()
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark')

    await pageButton(wrapper, '浅色')?.trigger('click')
    await flushPromises()
    expect(document.documentElement.getAttribute('data-theme')).toBeNull()
  })

  it('平台不支持自启时不显示开关', async () => {
    const { wrapper } = await mountPage(
      ProfilePage,
      { getStatus: async () => loggedInStatus },
      '/me',
    )

    expect(wrapper.text()).not.toContain('开机自启')
  })

  it('平台支持时显示开关，并显示当前状态', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        autostart: true,
        autostartStatus: async () => true,
      },
      '/me',
    )

    expect(wrapper.text()).toContain('开机自启')
    const toggle = wrapper.find('.ml-autostart__switch')
    expect(toggle.exists()).toBe(true)
    // Naive UI 的开关：选中时根元素带 `n-switch--active`（没有 `n-switch--checked`）。
    expect(toggle.classes()).toContain('n-switch--active')
    // 状态是**进页面时从系统读的**（每次进页面都重读，不缓存）。
    expect(bridge.calls.autostartStatus).toBe(1)
  })

  it('拨动开关就改系统的自启状态', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        autostart: true,
        autostartStatus: async () => false,
      },
      '/me',
    )

    await wrapper.find('.ml-autostart__switch').trigger('click')
    await flushPromises()

    expect(bridge.calls.setAutostart).toEqual([true])
  })

  it('设置失败时开关回滚', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        autostart: true,
        autostartStatus: async () => false,
        setAutostart: async () => {
          throw new Error('写系统自启项失败')
        },
      },
      '/me',
    )

    await wrapper.find('.ml-autostart__switch').trigger('click')
    await flushPromises()

    // 开关要回到「关」—— 不能显示成已开而系统里其实没开。
    const toggle = wrapper.find('.ml-autostart__switch')
    expect(toggle.classes()).not.toContain('n-switch--active')
    expect(bridge.calls.setAutostart).toEqual([true])
  })

  it('读状态失败时不显示开关（不能谎报「关」）', async () => {
    const { wrapper } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        autostart: true,
        autostartStatus: async () => {
          throw new Error('读不到注册表')
        },
      },
      '/me',
    )

    // 读不到系统状态时，开关根本不该出现 ——
    // 显示成「关」等于谎报（系统里可能就是开着的）。
    expect(wrapper.find('.ml-autostart__switch').exists()).toBe(false)
    expect(wrapper.text()).toContain('未知')
  })

  it('设置失败时把后端给的原因显示出来', async () => {
    const { wrapper } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        autostart: true,
        autostartStatus: async () => false,
        setAutostart: async () => {
          throw bridgeError('api', '写注册表失败：拒绝访问')
        },
      },
      '/me',
    )

    await wrapper.find('.ml-autostart__switch').trigger('click')
    await flushPromises()

    // 后端给的原因要原样显示 —— 通用文案等于把原因吞了。
    expect(document.body.textContent).toContain('写注册表失败：拒绝访问')
  })

  it('写成功后重新读一次系统状态', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        autostart: true,
        autostartStatus: async () => false,
      },
      '/me',
    )

    await wrapper.find('.ml-autostart__switch').trigger('click')
    await flushPromises()

    // 进页面读一次 + 写完再读一次（写成功不等于系统里就是那个状态）。
    expect(bridge.calls.autostartStatus).toBe(2)
  })
})
