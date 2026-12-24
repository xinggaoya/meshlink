import { describe, expect, it } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import DevicesPage from '../DevicesPage.vue'
import { bridgeError, loggedInStatus, offlineDevice, sampleDevice } from '../../stores/__tests__/fakeBridge'
import { mountPage, pageButton } from '../../__tests__/pageHarness'

describe('DevicesPage', () => {
  it('在线设备在「在线设备」分组，离线设备在「离线设备」分组', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [sampleDevice, offlineDevice],
    })

    const groups = wrapper.findAll('.ml-group')
    expect(groups).toHaveLength(2)
    expect(groups[0]?.text()).toContain('在线设备')
    expect(groups[0]?.text()).toContain('笔记本')
    expect(groups[1]?.text()).toContain('离线设备')
    expect(groups[1]?.text()).toContain('台式机')
  })

  it('分组标题上带数量', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [sampleDevice, offlineDevice],
    })

    const groups = wrapper.findAll('.ml-group')
    expect(groups[0]?.text()).toContain('1')
    expect(groups[1]?.text()).toContain('1')
  })

  it('筛选成「仅在线」后看不到离线设备', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [sampleDevice, offlineDevice],
    })

    // 打开筛选菜单并选「仅在线」。
    // （下拉菜单是 teleport 到 body 的，所以在 document 里找。）
    await wrapper.find('.ml-pill').trigger('click')
    await flushPromises()
    const option = Array.from(document.querySelectorAll('.n-dropdown-option-body')).find(
      (item) => item.textContent?.includes('仅在线'),
    )
    expect(option).toBeTruthy()
    option?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    await flushPromises()

    expect(wrapper.text()).toContain('笔记本')
    expect(wrapper.text()).not.toContain('台式机')
  })

  it('筛选按钮上写着当前筛选', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [sampleDevice],
    })

    expect(wrapper.find('.ml-pill').text()).toContain('全部设备')
  })

  it('折叠状态记到 sessionStorage（刷新后还是收着的）', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [sampleDevice, offlineDevice],
    })

    // 收起「在线设备」那一组。
    await wrapper.findAll('.ml-group__toggle')[0]?.trigger('click')
    await flushPromises()

    const saved = sessionStorage.getItem('meshlink:device-groups')
    expect(saved).toBeTruthy()
    expect(JSON.parse(saved ?? '{}')).toMatchObject({ online: false })
  })

  it('读上次折叠的状态：收起的组一开始就是收起的', async () => {
    sessionStorage.setItem('meshlink:device-groups', JSON.stringify({ online: false, offline: true }))

    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [sampleDevice, offlineDevice],
    })

    const groups = wrapper.findAll('.ml-group')
    // 收起的组内容不在 DOM 里。
    expect(groups[0]?.find('.ml-group__body').exists()).toBe(false)
    expect(groups[1]?.find('.ml-group__body').exists()).toBe(true)

    sessionStorage.clear()
  })

  it('没有设备时显示空状态', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [],
    })

    expect(wrapper.find('.ml-empty-state').exists()).toBe(true)
  })

  it('守护进程不可达时显示未连接与重试', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => {
        throw bridgeError('daemon_down')
      },
    })

    expect(wrapper.text()).toContain('未连接')
    expect(wrapper.text()).not.toContain('需要管理员权限')
    expect(pageButton(wrapper, '重试')).toBeTruthy()
  })

  it('需要管理员权限时与未连接区分', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => {
        throw bridgeError('needs_admin')
      },
    })

    expect(wrapper.text()).toContain('需要管理员权限')
    expect(wrapper.text()).not.toContain('未连接')
  })

  it('未连接时显示后端给的错误描述', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => {
        throw bridgeError('daemon_down', '本地 API 令牌不对：守护进程拒绝了握手')
      },
    })

    expect(wrapper.text()).toContain('本地 API 令牌不对：守护进程拒绝了握手')
  })

  it('状态文案不暴露内部实现', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => {
        throw bridgeError('daemon_down', '守护进程没有运行')
      },
    })

    // **页面自己的文案**用用户语言。
    expect(wrapper.text()).toContain('未连接')
    expect(wrapper.text()).toContain('暂时连不上网络，请重试')
    expect(wrapper.text()).not.toContain('守护进程未运行')
    expect(wrapper.text()).not.toContain('无法启动守护进程')

    // 后端给的详细原因**原样带出来** —— 它常带着可执行的下一步
    // （例如「请以管理员身份安装一次」），藏起来反而帮不上忙。
    expect(wrapper.text()).toContain('守护进程没有运行')
  })

  it('已登录时显示设备列表', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [sampleDevice],
    })

    expect(wrapper.text()).toContain('笔记本')
    expect(wrapper.text()).toContain('100.66.0.2')
    expect(wrapper.text()).toContain('直连')
  })

  it('界面上没有网络名一类的说法', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [sampleDevice],
    })

    expect(wrapper.text()).not.toContain('网络名')
    expect(wrapper.text()).not.toContain('房间')
    expect(wrapper.text()).not.toContain('加入网络')
  })

  it('离线设备显示「离线」，在线直连的显示「直连」', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [sampleDevice, offlineDevice],
    })

    const cards = wrapper.findAll('.ml-device')
    expect(cards).toHaveLength(2)

    const offline = cards.find((card) => card.text().includes('台式机'))
    expect(offline?.text()).toContain('离线')
    expect(offline?.text()).not.toContain('连接中')

    const online = cards.find((card) => card.text().includes('笔记本'))
    expect(online?.text()).toContain('在线')
    expect(online?.text()).toContain('直连')
  })

  it('连接中的设备显示「连接中」', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [{ ...sampleDevice, online: false, path: 'connecting' }],
    })

    expect(wrapper.text()).toContain('连接中')
  })

  it('本机设备不显示管理按钮', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [{ ...sampleDevice, id: 'node-1', alias: '本机', is_self: true }],
    })

    expect(wrapper.find('.ml-device__actions').exists()).toBe(false)
  })

  it('点设备行进设备详情', async () => {
    const { wrapper, router } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [sampleDevice],
    })

    await wrapper.find('.ml-device__main').trigger('click')
    await flushPromises()

    expect(router.currentRoute.value.path).toBe('/devices/peer-1')
  })

  it('入站 UDP 没放行时给出授权入口', async () => {
    const { wrapper, bridge } = await mountPage(DevicesPage, {
      getStatus: async () => ({
        ...loggedInStatus,
        firewall: { mode: 'auto', configured: true, allowed: false, error: null, note: null },
      }),
    })

    expect(wrapper.text()).toContain('入站 UDP 未放行')
    const button = pageButton(wrapper, '授权放行')
    expect(button).toBeTruthy()

    await button?.trigger('click')
    await flushPromises()

    expect(bridge.calls.ensureFirewall).toBe(1)
  })

  it('本机没连上会合服务器时给出提示', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => ({ ...loggedInStatus, server_connected: false }),
    })

    expect(wrapper.text()).toContain('未连接到会合服务器')
  })

  it('连上会合服务器时不显示那条提示', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => ({ ...loggedInStatus, server_connected: true }),
    })

    expect(wrapper.text()).not.toContain('未连接到会合服务器')
  })

  it('入网被服务器拒绝时给出原因', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => ({
        ...loggedInStatus,
        join_rejected: '会合服务器拒绝了入网：房间密钥可能已过期，重新登录一次即可恢复',
      }),
    })

    expect(wrapper.text()).toContain('房间密钥')
    expect(wrapper.text()).toContain('重新登录')
  })

  it('没有被拒时不显示那条提示', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => ({ ...loggedInStatus, join_rejected: null }),
    })

    expect(wrapper.text()).not.toContain('重新登录')
  })

  it('放行成功时不再提醒', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => ({
        ...loggedInStatus,
        firewall: { mode: 'auto', configured: true, allowed: true, error: null, note: null },
      }),
    })

    expect(wrapper.text()).not.toContain('入站 UDP 未放行')
  })

  it('支持按名称或虚拟 IP 搜索设备并可重置筛选', async () => {
    const { wrapper } = await mountPage(DevicesPage, {
      getStatus: async () => loggedInStatus,
      getDevices: async () => [sampleDevice, offlineDevice],
    })

    const search = wrapper.find('.ml-search__input')
    expect(search.exists()).toBe(true)

    await search.setValue('100.66.0.2')
    await flushPromises()

    expect(wrapper.text()).toContain('笔记本')
    expect(wrapper.text()).not.toContain('台式机')

    await search.setValue('不存在的设备')
    await flushPromises()

    expect(wrapper.text()).toContain('没有匹配的设备')
    await pageButton(wrapper, '重置筛选')?.trigger('click')
    await flushPromises()

    expect(wrapper.text()).toContain('笔记本')
    expect(wrapper.text()).toContain('台式机')
  })
})
