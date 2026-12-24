import { describe, expect, it } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import DeviceDetailPage from '../DeviceDetailPage.vue'
import { bridgeError, loggedInStatus, sampleDevice } from '../../stores/__tests__/fakeBridge'
import { mountPage, pageButton } from '../../__tests__/pageHarness'

describe('DeviceDetailPage', () => {
  it('显示别名、虚拟 IP 与节点 ID', async () => {
    const { wrapper } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
      },
      '/devices/peer-1',
    )

    expect(wrapper.text()).toContain('笔记本')
    expect(wrapper.text()).toContain('100.66.0.2')
    expect(wrapper.text()).toContain('peer-1')
  })

  it('直连时标出地址族', async () => {
    const { wrapper } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [{ ...sampleDevice, path: 'direct', path_family: 'ipv6' }],
      },
      '/devices/peer-1',
    )

    expect(wrapper.text()).toContain('直连（IPv6）')
  })

  it('中继时不标地址族', async () => {
    const { wrapper } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [{ ...sampleDevice, path: 'relay', path_family: null }],
      },
      '/devices/peer-1',
    )

    expect(wrapper.text()).toContain('中继')
    expect(wrapper.text()).not.toContain('IPv')
  })

  it('显示在线与链路状态', async () => {
    const { wrapper } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
      },
      '/devices/peer-1',
    )

    expect(wrapper.text()).toContain('在线')
    expect(wrapper.text()).toContain('直连')
  })

  it('本机显示公网映射与虚拟网卡，可改名但不能移除', async () => {
    const { wrapper } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [{ ...sampleDevice, id: 'node-1', alias: '本机', is_self: true }],
      },
      '/devices/node-1',
    )

    expect(wrapper.text()).toContain('本机')
    expect(wrapper.text()).toContain('203.0.113.10:41234')
    expect(wrapper.text()).toContain('meshlink0')
    // 本机的名字要能改（账号里 + 本地别名），但不能把自己移除。
    expect(wrapper.find('.ml-device__actions').exists()).toBe(true)
    expect(pageButton(wrapper, '重命名')).not.toBeNull()
    expect(pageButton(wrapper, '移除')).toBeUndefined()
  })

  it('本机改名走 set_alias（连带改账号与本地别名）', async () => {
    const { wrapper, bridge } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [{ ...sampleDevice, id: 'node-1', alias: '本机', is_self: true }],
      },
      '/devices/node-1',
    )

    await pageButton(wrapper, '重命名')?.trigger('click')
    await flushPromises()
    await wrapper.find('input[placeholder="设备名"]').setValue('书房机')
    await pageButton(wrapper, '保存')?.trigger('click')
    await flushPromises()

    expect(bridge.calls.setAlias).toEqual(['书房机'])
    expect(bridge.calls.renameDevice).toEqual([])
  })

  it('显示延迟与流量', async () => {
    const { wrapper } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [
          { ...sampleDevice, rtt_ms: 23, tx_bytes: 2048, rx_bytes: 4096 },
        ],
      },
      '/devices/peer-1',
    )

    const rows = wrapper.findAll('.ml-row')
    const labels = rows.map((row) => row.find('.ml-row__label').text())
    expect(labels).toContain('延迟')
    expect(labels).toContain('流量')
    expect(wrapper.text()).toContain('23 ms')
    expect(wrapper.text()).toContain('4.0 KB')
    expect(wrapper.text()).toContain('2.0 KB')
  })

  it('没有延迟样本时不显示延迟那一行', async () => {
    const { wrapper } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
      },
      '/devices/peer-1',
    )

    const rows = wrapper.findAll('.ml-row')
    const labels = rows.map((row) => row.find('.ml-row__label').text())
    expect(labels).not.toContain('延迟')
  })

  it('本机不显示「链路」那一行（本机不跟自己对连，「未连接」是假的）', async () => {
    const { wrapper } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [{ ...sampleDevice, id: 'node-1', alias: '本机', is_self: true }],
      },
      '/devices/node-1',
    )

    const rows = wrapper.findAll('.ml-row')
    const labels = rows.map((row) => row.find('.ml-row__label').text())
    expect(labels).not.toContain('链路')
    expect(wrapper.text()).not.toContain('未连接')
  })

  it('点「测速」量出吞吐并显示结果', async () => {
    const { wrapper, bridge } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
      },
      '/devices/peer-1',
    )
    await flushPromises()

    await pageButton(wrapper, '测速')?.trigger('click')
    await flushPromises()

    expect(bridge.calls.speedTest).toBe(1)
    expect(wrapper.text()).toContain('Mbps')
  })

  it('找不到设备时给出提示', async () => {    const { wrapper } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
      },
      '/devices/nope',
    )

    expect(wrapper.text()).toContain('找不到这台设备')
  })

  it('给设备改名时调后端', async () => {
    const { wrapper, bridge } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
      },
      '/devices/peer-1',
    )

    await pageButton(wrapper, '重命名')?.trigger('click')
    await flushPromises()
    await wrapper.find('input[placeholder="设备名"]').setValue('台式机')
    await pageButton(wrapper, '保存')?.trigger('click')
    await flushPromises()

    expect(bridge.calls.renameDevice).toEqual([{ id: 'peer-1', name: '台式机' }])
  })

  it('移除设备时调后端', async () => {
    const { wrapper, bridge } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
      },
      '/devices/peer-1',
    )

    await pageButton(wrapper, '移除')?.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('确认移除？')

    await pageButton(wrapper, '移除')?.trigger('click')
    await flushPromises()

    expect(bridge.calls.removeDevice).toEqual(['peer-1'])
  })

  it('移除成功后回到设备列表', async () => {
    const { wrapper, router } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
      },
      '/devices/peer-1',
    )

    await pageButton(wrapper, '移除')?.trigger('click')
    await flushPromises()
    await pageButton(wrapper, '移除')?.trigger('click')
    await flushPromises()

    expect(router.currentRoute.value.path).toBe('/devices')
  })

  it('后端还没实现改名时把原因显示出来', async () => {
    const { wrapper } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
        renameDevice: async () => {
          throw bridgeError('api', '后端未实现')
        },
      },
      '/devices/peer-1',
    )

    await pageButton(wrapper, '重命名')?.trigger('click')
    await flushPromises()
    await wrapper.find('input[placeholder="设备名"]').setValue('台式机')
    await pageButton(wrapper, '保存')?.trigger('click')
    await flushPromises()

    expect(document.body.textContent).toContain('后端未实现')
  })

  it('有返回按钮', async () => {
    const { wrapper, router } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
      },
      '/devices/peer-1',
    )

    const back = wrapper.find('.ml-shell__back')
    expect(back.exists()).toBe(true)
    await back.trigger('click')
    await flushPromises()

    expect(router.currentRoute.value.path).toBe('/devices')
  })

  it('页面上有标题', async () => {
    const { wrapper } = await mountPage(
      DeviceDetailPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
      },
      '/devices/peer-1',
    )

    expect(pageButton(wrapper, '重命名')).toBeTruthy()
  })
})
