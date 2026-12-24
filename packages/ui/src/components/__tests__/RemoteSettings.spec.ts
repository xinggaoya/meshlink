import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'

import RemoteSettings from '../RemoteSettings.vue'
import type { FitMode, RemoteScale } from '../../api/scale'
import type { MonitorInfo, RemoteDisplayMode } from '../../api/types'

/** 组件的默认 props。 */
const baseProps: {
  scaleMode: RemoteScale
  fitMode: FitMode
  presetIndex: number
  targetFps: number
  maxFps: number | null
  bitrate: number | null
  monitors: MonitorInfo[]
  monitor: number | null
  displayModes: RemoteDisplayMode[]
  privacy: boolean
} = {
  scaleMode: 'viewer',
  fitMode: 'fit',
  presetIndex: 1,
  targetFps: 30,
  maxFps: 60,
  bitrate: 0,
  monitors: [],
  monitor: null,
  displayModes: [],
  privacy: false,
}

/** 挂载组件（可覆盖 props）。 */
function mountSettings(overrides: Partial<typeof baseProps> = {}) {
  return mount(RemoteSettings, {
    props: { ...baseProps, ...overrides },
  })
}

/** 打开面板。 */
async function openPanel(wrapper: ReturnType<typeof mountSettings>) {
  await wrapper.find('.ml-settings__fab').trigger('click')
  return wrapper.find('.ml-settings__panel')
}

describe('悬浮设置面板', () => {
  it('默认收起，只显示设置按钮', () => {
    const wrapper = mountSettings()

    expect(wrapper.find('.ml-settings__panel').exists()).toBe(false)
    expect(wrapper.find('.ml-settings__fab').exists()).toBe(true)
  })

  it('点开按钮后面板出现，再点收起', async () => {
    const wrapper = mountSettings()

    await wrapper.find('.ml-settings__fab').trigger('click')
    expect(wrapper.find('.ml-settings__panel').exists()).toBe(true)

    await wrapper.find('.ml-settings__fab').trigger('click')
    expect(wrapper.find('.ml-settings__panel').exists()).toBe(false)
  })

  it('点「⇄」发出互换分辨率策略的事件', async () => {
    const wrapper = mountSettings()

    await openPanel(wrapper)
    await wrapper.find('.ml-settings__swap').trigger('click')

    expect(wrapper.emitted('swap-scale')).toBeTruthy()
  })

  it('互换按钮上显示的是目标策略', async () => {
    const wrapper = mountSettings({ scaleMode: 'host' })
    await openPanel(wrapper)
    expect(wrapper.find('.ml-settings__swap').text()).toContain('跟随主控')

    const other = mountSettings({ scaleMode: 'viewer' })
    await openPanel(other)
    expect(other.find('.ml-settings__swap').text()).toContain('跟随被控端')
  })

  it('选显示适配发出 update:fit-mode', async () => {
    const wrapper = mountSettings()

    await openPanel(wrapper)
    await wrapper.find('select.ml-settings__fit').setValue('fill')

    expect(wrapper.emitted('update:fit-mode')).toEqual([['fill']])
  })

  it('选百分比显示适配时带出数值', async () => {
    const wrapper = mountSettings()

    await openPanel(wrapper)
    await wrapper.find('select.ml-settings__fit').setValue('0.5')

    expect(wrapper.emitted('update:fit-mode')).toEqual([[0.5]])
  })

  it('点远端档位发出 update:preset-index', async () => {
    const wrapper = mountSettings()

    await openPanel(wrapper)
    const presets = wrapper.findAll('.ml-settings__preset')
    expect(presets.length).toBe(6)

    await presets[2]!.trigger('click')

    expect(wrapper.emitted('update:preset-index')).toEqual([[2]])
  })

  it('当前档位带高亮类', async () => {
    const wrapper = mountSettings({ presetIndex: 2 })

    await openPanel(wrapper)
    const presets = wrapper.findAll('.ml-settings__preset')

    expect(presets[2]!.classes()).toContain('ml-settings__preset--active')
    expect(presets[0]!.classes()).not.toContain('ml-settings__preset--active')
  })

  it('displayModes 为空时不渲染显示模式区段', async () => {
    const wrapper = mountSettings({ displayModes: [] })

    await openPanel(wrapper)

    expect(wrapper.find('.ml-settings__display-modes').exists()).toBe(false)
    expect(wrapper.find('select.ml-settings__display-mode').exists()).toBe(false)
  })

  it('displayModes 非空时渲染显示模式与恢复显示', async () => {
    const wrapper = mountSettings({
      displayModes: [
        { w: 1920, h: 1080, fps: 60 },
        { w: 1280, h: 720, fps: 30 },
      ],
    })

    await openPanel(wrapper)

    expect(wrapper.find('.ml-settings__display-modes').exists()).toBe(true)
    expect(wrapper.find('select.ml-settings__display-mode').exists()).toBe(true)
    expect(wrapper.find('.ml-settings__action').text()).toContain('恢复显示')
  })

  it('选显示模式发出 set-display-mode', async () => {
    const wrapper = mountSettings({
      displayModes: [{ w: 1920, h: 1080, fps: 60 }],
    })

    await openPanel(wrapper)
    await wrapper.find('select.ml-settings__display-mode').setValue('1920x1080@60')

    expect(wrapper.emitted('set-display-mode')).toEqual([
      [{ w: 1920, h: 1080, fps: 60 }],
    ])
  })

  it('点恢复显示发出 restore-display-mode', async () => {
    const wrapper = mountSettings({
      displayModes: [{ w: 1920, h: 1080, fps: 60 }],
    })

    await openPanel(wrapper)
    await wrapper.find('.ml-settings__action').trigger('click')

    expect(wrapper.emitted('restore-display-mode')).toBeTruthy()
  })

  it('选帧率发出 update:fps', async () => {
    const wrapper = mountSettings()

    await openPanel(wrapper)
    await wrapper.find('select.ml-settings__fps').setValue('15')

    expect(wrapper.emitted('update:fps')).toEqual([[15]])
  })

  it('超过最高帧率的档位置灰', async () => {
    const wrapper = mountSettings({ maxFps: 30 })

    await openPanel(wrapper)
    const options = wrapper.findAll('select.ml-settings__fps option')

    expect(options[0]!.attributes('disabled')).toBeUndefined()
    expect(options[2]!.attributes('disabled')).toBeDefined()
  })

  it('选画质发出 update:bitrate', async () => {
    const wrapper = mountSettings()

    await openPanel(wrapper)
    await wrapper.find('select.ml-settings__bitrate').setValue('8000')

    expect(wrapper.emitted('update:bitrate')).toEqual([[8000]])
  })

  it('多块显示器时才渲染显示器下拉', async () => {
    const single = mountSettings({
      monitors: [{ id: 0, x: 0, y: 0, w: 1920, h: 1080 }],
    })
    await openPanel(single)
    expect(single.find('select.ml-settings__monitor').exists()).toBe(false)

    const multi = mountSettings({
      monitors: [
        { id: 0, x: 0, y: 0, w: 1920, h: 1080 },
        { id: 1, x: 1920, y: 0, w: 2560, h: 1440 },
      ],
    })
    await openPanel(multi)
    expect(multi.find('select.ml-settings__monitor').exists()).toBe(true)
  })

  it('切换显示器发出 switch-monitor', async () => {
    const wrapper = mountSettings({
      monitors: [
        { id: 0, x: 0, y: 0, w: 1920, h: 1080 },
        { id: 1, x: 1920, y: 0, w: 2560, h: 1440 },
      ],
    })

    await openPanel(wrapper)
    await wrapper.find('select.ml-settings__monitor').setValue('1')

    expect(wrapper.emitted('switch-monitor')).toEqual([[1]])
  })

  it('隐私模式只读展示状态', async () => {
    const on = mountSettings({ privacy: true })
    await openPanel(on)
    expect(on.find('.ml-settings__panel').text()).toContain('开启')

    const off = mountSettings({ privacy: false })
    await openPanel(off)
    expect(off.find('.ml-settings__panel').text()).toContain('关闭')
  })
})
