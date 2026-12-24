import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import DeviceAvatar from '../DeviceAvatar.vue'
import { avatarGradient } from '../../api/avatar'
import type { Device } from '../../api/types'

const device: Device = {
  id: 'peer-1',
  alias: '笔记本',
  vip: '100.66.0.2',
  online: true,
  path: 'direct',
  is_self: false,
}

describe('DeviceAvatar', () => {
  it('显示别名的首字', () => {
    const wrapper = mount(DeviceAvatar, { props: { device } })

    expect(wrapper.text()).toContain('笔记')
  })

  it('在线设备有绿点，离线的没有', () => {
    const online = mount(DeviceAvatar, { props: { device } })
    const offline = mount(DeviceAvatar, {
      props: { device: { ...device, online: false } },
    })

    expect(online.find('.ml-avatar__dot').exists()).toBe(true)
    expect(offline.find('.ml-avatar__dot').exists()).toBe(false)
  })

  it('本机显示本机角标', () => {
    const wrapper = mount(DeviceAvatar, {
      props: { device: { ...device, is_self: true } },
    })

    expect(wrapper.find('.ml-avatar__self').exists()).toBe(true)
    expect(wrapper.text()).toContain('本机')
  })

  it('渐变按设备 ID 稳定', () => {
    // jsdom 会把 `#rrggbb` 归一化成 `rgb(...)`，所以比「两处一样」而不是比字面量。
    const first = mount(DeviceAvatar, { props: { device } })
    const second = mount(DeviceAvatar, { props: { device } })

    const style = first.find('.ml-avatar').attributes('style') ?? ''
    expect(style).toContain('linear-gradient')
    expect(second.find('.ml-avatar').attributes('style')).toBe(style)
    expect(avatarGradient(device.id).from).toMatch(/^#[0-9a-f]{6}$/)
  })

  it('不同设备的渐变不同', () => {
    const one = mount(DeviceAvatar, { props: { device } })
    const two = mount(DeviceAvatar, {
      props: { device: { ...device, id: 'peer-9' } },
    })

    expect(one.find('.ml-avatar').attributes('style')).not.toBe(
      two.find('.ml-avatar').attributes('style'),
    )
  })
})
