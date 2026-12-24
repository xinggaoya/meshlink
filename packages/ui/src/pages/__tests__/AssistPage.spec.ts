import { describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import AssistPage from '../AssistPage.vue'
import { loggedInStatus, offlineDevice, sampleDevice } from '../../stores/__tests__/fakeBridge'
import { mountPage, pageButton, waitForPopupOption } from '../../__tests__/pageHarness'
import type { Forward } from '../../api/types'

/** 一条转发规则样本。 */
const rule: Forward = {
  listen: '0.0.0.0:3390',
  peer: 'peer-1',
  target: '127.0.0.1:3389',
  created: 1700000000,
}

/** 装一个假的剪贴板。 */
function stubClipboard(): { writeText: ReturnType<typeof vi.fn> } {
  const writeText = vi.fn().mockResolvedValue(undefined)
  Object.defineProperty(navigator, 'clipboard', {
    value: { writeText },
    configurable: true,
  })
  return { writeText }
}

describe('AssistPage', () => {
  it('列出在线对端与它的虚拟 IP', async () => {
    const { wrapper } = await mountPage(
      AssistPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice, offlineDevice],
      },
      '/assist',
    )

    expect(wrapper.text()).toContain('笔记本')
    expect(wrapper.text()).toContain('100.66.0.2')
  })

  it('离线对端不列出来', async () => {
    const { wrapper } = await mountPage(
      AssistPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice, offlineDevice],
      },
      '/assist',
    )

    expect(wrapper.text()).not.toContain('台式机')
  })

  it('每个对端都标出链路状态（在线 ≠ 连得上）', async () => {
    // 账号服务器看得见它，不等于本机跟它有链路 ——
    // 这一页的用处就是给人一个能连的地址，不标状态的话连不上都不知道为什么。
    const { wrapper } = await mountPage(
      AssistPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice, { ...sampleDevice, id: 'peer-9', alias: '断链的', path: null }],
      },
      '/assist',
    )

    expect(wrapper.text()).toContain('直连')
    expect(wrapper.text()).toContain('未连接')
  })

  it('复制按钮把「虚拟IP:端口」写进剪贴板', async () => {
    const clipboard = stubClipboard()
    const { wrapper } = await mountPage(
      AssistPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
      },
      '/assist',
    )

    const button = wrapper.findAll('.ml-assist__port').find((item) =>
      item.text().includes('远程桌面'),
    )
    expect(button).toBeTruthy()
    await button?.trigger('click')
    await flushPromises()

    expect(clipboard.writeText).toHaveBeenCalledWith('100.66.0.2:3389')
  })

  it('平台不支持端口转发时不显示端口转发区块', async () => {
    const { wrapper } = await mountPage(
      AssistPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
        portForwarding: false,
      },
      '/assist',
    )

    expect(wrapper.text()).not.toContain('端口转发')
    expect(pageButton(wrapper, '新建')).toBeFalsy()
  })

  it('支持端口转发时列出规则与「新建」', async () => {
    const { wrapper } = await mountPage(
      AssistPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
        listForwards: async () => [rule],
      },
      '/assist',
    )
    await flushPromises()

    expect(wrapper.text()).toContain('端口转发')
    expect(wrapper.text()).toContain('0.0.0.0:3390')
    expect(wrapper.text()).toContain('127.0.0.1:3389')
    expect(pageButton(wrapper, '新建')).toBeTruthy()
  })

  it('规则行上显示目标设备的别名与连接地址', async () => {
    const { wrapper } = await mountPage(
      AssistPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
        listForwards: async () => [rule],
      },
      '/assist',
    )
    await flushPromises()

    // 只看规则行 —— 别名在「直连地址」那几行里也有，不限定范围就测不到映射。
    const row = wrapper.find('.ml-assist__rule')
    expect(row.exists()).toBe(true)
    expect(row.text()).toContain('笔记本')
    expect(row.text()).not.toContain('peer-1')
    expect(row.text()).toContain('127.0.0.1:3390')
  })

  it('新建表单里离线对端是置灰的', async () => {
    const { wrapper } = await mountPage(
      AssistPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice, offlineDevice],
        listForwards: async () => [],
      },
      '/assist',
    )
    await flushPromises()

    await pageButton(wrapper, '新建')?.trigger('click')
    await flushPromises()

    // 打开设备下拉（选项是 teleport 到 body 的虚拟列表）。
    await wrapper.find('.n-base-selection').trigger('click')
    await flushPromises()

    // 设备下拉里两个对端都在，但离线那个 disabled。
    // 选项要等一帧才渲染出来（虚拟列表），所以用条件等待。
    await waitForPopupOption('台式机')
    const options = Array.from(document.querySelectorAll('.n-base-select-option'))
    expect(options.length).toBeGreaterThanOrEqual(2)
    const offline = options.find((item) => item.textContent?.includes('台式机'))
    expect(offline?.className).toContain('n-base-select-option--disabled')
  })

  it('监听地址不是 ip:port 时就地报错且不调桥接', async () => {
    const { wrapper, bridge } = await mountPage(
      AssistPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
        listForwards: async () => [],
      },
      '/assist',
    )
    await flushPromises()

    await pageButton(wrapper, '新建')?.trigger('click')
    await flushPromises()

    const listenInput = wrapper.find('input[placeholder="0.0.0.0:3390"]')
    expect(listenInput.exists()).toBe(true)
    await listenInput.setValue('example.com:3389')

    await pageButton(wrapper, '创建')?.trigger('click')
    await flushPromises()

    expect(wrapper.text()).toContain('需要填写 IP 地址')
    expect(bridge.calls.addForward).toHaveLength(0)
  })

  it('填对了就调后端建规则', async () => {
    const { wrapper, bridge } = await mountPage(
      AssistPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
        listForwards: async () => [],
      },
      '/assist',
    )
    await flushPromises()

    await pageButton(wrapper, '新建')?.trigger('click')
    await flushPromises()

    // 选目标设备。
    const select = wrapper.find('.n-base-selection')
    await select.trigger('click')
    await flushPromises()
    const option = await waitForPopupOption('笔记本')
    expect(option).toBeTruthy()
    option?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    await flushPromises()

    await pageButton(wrapper, '创建')?.trigger('click')
    await flushPromises()

    expect(bridge.calls.addForward).toHaveLength(1)
    expect(bridge.calls.addForward[0]?.listen).toBe('0.0.0.0:3390')
    expect(bridge.calls.addForward[0]?.target).toBe('127.0.0.1:3389')
    expect(bridge.calls.addForward[0]?.peer).toBe('peer-1')
  })

  it('删除规则时调后端', async () => {
    const { wrapper, bridge } = await mountPage(
      AssistPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
        listForwards: async () => [rule],
      },
      '/assist',
    )
    await flushPromises()

    await wrapper.find('.ml-assist__rule-remove').trigger('click')
    await flushPromises()

    expect(bridge.calls.removeForward).toEqual(['0.0.0.0:3390'])
  })

  it('写明规则存在守护进程内存里', async () => {
    const { wrapper } = await mountPage(
      AssistPage,
      {
        getStatus: async () => loggedInStatus,
        getDevices: async () => [sampleDevice],
        listForwards: async () => [rule],
      },
      '/assist',
    )
    await flushPromises()

    expect(wrapper.text()).toContain('重启后失效')
  })
})
