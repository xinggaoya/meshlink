import { describe, expect, it, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import AppIcon from '../AppIcon.vue'
import { ICON_PATHS } from '../icons'

describe('AppIcon', () => {
  it('认得的图标名渲染出 svg 与 path', () => {
    const wrapper = mount(AppIcon, { props: { name: 'devices' } })

    const svg = wrapper.find('svg')
    expect(svg.exists()).toBe(true)
    expect(svg.attributes('aria-hidden')).toBe('true')
    expect(svg.attributes('viewBox')).toBe('0 0 24 24')
    expect(wrapper.findAll('path').length).toBe(ICON_PATHS.devices.length)
  })

  it('尺寸能改', () => {
    const wrapper = mount(AppIcon, { props: { name: 'user', size: 32 } })

    expect(wrapper.find('svg').attributes('width')).toBe('32')
    expect(wrapper.find('svg').attributes('height')).toBe('32')
  })

  it('不认得的图标名渲染空并提醒一声（不报错）', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})

    // 名字不在联合类型里，只能靠强制转换绕过去 —— 这正是要测的情况。
    const wrapper = mount(AppIcon, {
      props: { name: 'not-a-real-icon' as never },
    })

    expect(wrapper.find('svg').exists()).toBe(true)
    expect(wrapper.findAll('path')).toHaveLength(0)
    expect(warn).toHaveBeenCalled()
  })

  it('图标表里的每个图标都有 path', () => {
    for (const [name, paths] of Object.entries(ICON_PATHS)) {
      expect(paths.length, `${name} 没有 path`).toBeGreaterThan(0)
      for (const path of paths) {
        // 绝对（`M`）与相对（`m`）的 moveto 都合法。
        expect(
          /^[Mm]/.test(path),
          `${name} 的 path 不合法（应以 M/m 开头）：${path}`,
        ).toBe(true)
      }
    }
  })
})
