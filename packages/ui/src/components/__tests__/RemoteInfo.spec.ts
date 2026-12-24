import { describe, expect, it } from 'vitest'

import { mount } from '@vue/test-utils'

import RemoteInfo from '../RemoteInfo.vue'

const props = {
  peerName: 'DESKTOP-NVIDIA',
  path: 'direct',
  width: 1920,
  height: 1080,
  fps: 58,
  encoder: 'hw-mft:nvidia',
  bitrate: 8000,
  actualBitrate: 7900,
  latencyMs: 42,
  lostFrames: 2,
  decMs: 3.2,
  queueMs: 1.1,
  verdict: '正常',
  open: true,
}

describe('会话信息面板', () => {
  it('展开时显示三组数据', () => {
    const wrapper = mount(RemoteInfo, { props })

    expect(wrapper.find('.ml-info').exists()).toBe(true)
    expect(wrapper.text()).toContain('DESKTOP-NVIDIA')
    expect(wrapper.text()).toContain('1920×1080')
    expect(wrapper.text()).toContain('42')
  })

  it('收起时不渲染内容', () => {
    const wrapper = mount(RemoteInfo, { props: { ...props, open: false } })

    expect(wrapper.find('.ml-info').exists()).toBe(false)
  })

  it('点折叠按钮发出 update:open', async () => {
    const wrapper = mount(RemoteInfo, { props })

    await wrapper.find('.ml-info__toggle').trigger('click')

    expect(wrapper.emitted('update:open')).toEqual([[false]])
  })

  it('延迟为 0 时不显示往返延迟', () => {
    const wrapper = mount(RemoteInfo, { props: { ...props, latencyMs: 0 } })

    expect(wrapper.text()).not.toContain('往返延迟')
  })

  it('硬件编码显示厂商', () => {
    const wrapper = mount(RemoteInfo, { props: { ...props, encoder: 'hw-mft:nvidia' } })

    expect(wrapper.text()).toContain('硬编 nvidia')
  })

  it('软件编码显示软编', () => {
    const wrapper = mount(RemoteInfo, { props: { ...props, encoder: 'openh264' } })

    expect(wrapper.text()).toContain('软编')
  })

  it('按链路状态给出中文标签', () => {
    const relay = mount(RemoteInfo, { props: { ...props, path: 'relay' } })
    const connecting = mount(RemoteInfo, { props: { ...props, path: 'connecting' } })
    const none = mount(RemoteInfo, { props: { ...props, path: null } })

    expect(relay.text()).toContain('中继')
    expect(connecting.text()).toContain('连接中')
    expect(none.text()).toContain('未连接')
  })

  it('码率显示实际生效值，没有就不显示', () => {
    const wrapper = mount(RemoteInfo, { props: { ...props, actualBitrate: 7900 } })
    const unknown = mount(RemoteInfo, { props: { ...props, actualBitrate: 0 } })

    expect(wrapper.text()).toContain('7.9 Mbps')
    expect(unknown.text()).not.toContain('Mbps')
  })

  it('画质归因异常时走告警色', () => {
    const normal = mount(RemoteInfo, { props: { ...props, verdict: '正常' } })
    const bad = mount(RemoteInfo, { props: { ...props, verdict: '带宽不足' } })

    expect(normal.find('.ml-info__verdict--bad').exists()).toBe(false)
    expect(bad.find('.ml-info__verdict--bad').exists()).toBe(true)
    expect(bad.text()).toContain('带宽不足')
  })

  it('解码耗时与队列延迟缺失时不显示，为 0 时显示', () => {
    const missing = mount(RemoteInfo, {
      props: { ...props, decMs: null, queueMs: null },
    })
    const zero = mount(RemoteInfo, { props: { ...props, decMs: 0, queueMs: 0 } })

    expect(missing.text()).not.toContain('解码耗时')
    expect(missing.text()).not.toContain('队列延迟')
    expect(zero.text()).toContain('解码耗时')
    expect(zero.text()).toContain('队列延迟')
  })
})
