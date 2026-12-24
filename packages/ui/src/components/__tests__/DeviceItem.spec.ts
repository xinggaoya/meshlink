import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import DeviceItem from '../DeviceItem.vue'
import type { Device } from '../../api/types'

const device: Device = {
  id: 'peer-1',
  alias: '笔记本',
  vip: '100.66.0.2',
  online: true,
  path: 'direct',
  is_self: false,
}

describe('DeviceItem', () => {
  it('展示别名、虚拟 IP、在线状态与链路状态', () => {
    const wrapper = mount(DeviceItem, { props: { device } })
    const text = wrapper.text()

    expect(text).toContain('笔记本')
    expect(text).toContain('100.66.0.2')
    expect(text).toContain('在线')
    expect(text).toContain('直连')
  })

  it('离线设备展示离线状态，连接状态单独显示', () => {
    const wrapper = mount(DeviceItem, {
      props: { device: { ...device, online: false, path: null } },
    })
    const text = wrapper.text()

    expect(text).toContain('离线')
    // **在线与连接是两回事**：不在线（服务器看不到它）也要说清连没连上。
    expect(text).toContain('未连接')
    expect(text).not.toContain('直连')
    expect(text).not.toContain('中继')
    expect(text).not.toContain('连接中')
  })

  it('在线但链路断了时显示未连接', () => {
    const wrapper = mount(DeviceItem, {
      props: { device: { ...device, online: true, path: null } },
    })
    const text = wrapper.text()

    expect(text).toContain('在线')
    expect(text).toContain('未连接')
  })

  it('本机没有链路时不显示链路标签', () => {
    // 本机不跟自己对连，没有链路，更不该显示「连接中」。
    const wrapper = mount(DeviceItem, {
      props: { device: { ...device, is_self: true, online: true, path: null } },
    })
    const text = wrapper.text()

    expect(text).toContain('本机')
    expect(text).toContain('在线')
    expect(text).not.toContain('连接中')
    expect(text).not.toContain('直连')
    expect(text).not.toContain('中继')
  })

  it('对端拨号中显示连接中', () => {
    const wrapper = mount(DeviceItem, {
      props: { device: { ...device, online: false, path: 'connecting' } },
    })
    const text = wrapper.text()

    expect(text).toContain('连接中')
    expect(text).toContain('离线')
  })

  it('中继链路展示中继', () => {
    const wrapper = mount(DeviceItem, { props: { device: { ...device, path: 'relay' } } })

    expect(wrapper.text()).toContain('中继')
  })

  it('切换后主标题显示虚拟 IP', () => {
    const wrapper = mount(DeviceItem, { props: { device, showIp: true } })

    expect(wrapper.find('.ml-device__title').text()).toBe('100.66.0.2')
    expect(wrapper.find('.ml-device__sub').text()).toBe('笔记本')
  })

  it('本机设备显示本机标记', () => {
    const wrapper = mount(DeviceItem, { props: { device: { ...device, is_self: true } } })

    expect(wrapper.text()).toContain('本机')
  })

  it('不给 manage 时没有重命名与移除入口', () => {
    const wrapper = mount(DeviceItem, { props: { device } })

    expect(wrapper.find('.ml-device__actions').exists()).toBe(false)
  })

  it('点整行抛 select', async () => {
    const wrapper = mount(DeviceItem, { props: { device } })

    await wrapper.find('.ml-device__main').trigger('click')

    expect(wrapper.emitted('select')).toHaveLength(1)
  })

  it('有延迟样本时显示延迟，没有时不显示', () => {
    const withRtt = mount(DeviceItem, { props: { device: { ...device, rtt_ms: 23 } } })
    expect(withRtt.text()).toContain('23 ms')

    const withoutRtt = mount(DeviceItem, { props: { device } })
    expect(withoutRtt.text()).not.toContain('ms')
  })

  it('本机不显示延迟', () => {
    const wrapper = mount(DeviceItem, {
      props: { device: { ...device, is_self: true, path: null, rtt_ms: 23 } },
    })

    expect(wrapper.text()).not.toContain('23 ms')
  })
})
