import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import { defineComponent, h } from 'vue'
import BrandMark from '../BrandMark.vue'

describe('BrandMark', () => {
  it('glyph 形态：只有图形，没有底板', () => {
    const wrapper = mount(BrandMark, { props: { variant: 'glyph' } })

    expect(wrapper.find('svg').exists()).toBe(true)
    // 标识是四个节点 + 三条连线。
    expect(wrapper.findAll('circle')).toHaveLength(4)
    expect(wrapper.findAll('path')).toHaveLength(3)
    expect(wrapper.find('rect').exists()).toBe(false)
  })

  it('tile 形态：带方形底板', () => {
    const wrapper = mount(BrandMark, { props: { variant: 'tile' } })

    expect(wrapper.find('rect').exists()).toBe(true)
    expect(wrapper.findAll('circle')).toHaveLength(4)
  })

  it('尺寸能改', () => {
    const wrapper = mount(BrandMark, { props: { size: 56, variant: 'tile' } })

    expect(wrapper.find('svg').attributes('width')).toBe('56')
    expect(wrapper.find('svg').attributes('height')).toBe('56')
  })

  it('是装饰性的（对读屏器隐藏）', () => {
    const wrapper = mount(BrandMark)

    expect(wrapper.find('svg').attributes('aria-hidden')).toBe('true')
  })

  it('同一页上的多个实例渐变 id 不一样（不会互相串色）', () => {
    // 同一个应用里挂两个 —— 这才是真实情况（磁贴 + 单色标识）。
    const Host = defineComponent({
      setup() {
        return () => h('div', [
          h(BrandMark, { variant: 'tile' }),
          h(BrandMark, { variant: 'glyph' }),
          h(BrandMark, { variant: 'tile' }),
        ])
      },
    })
    const wrapper = mount(Host)

    const ids = wrapper.findAll('linearGradient').map((node) => node.attributes('id') ?? '')
    expect(new Set(ids).size).toBe(ids.length)
    // 磁贴与单色标识也不能共用前景渐变（否则单色那个会拿到磁贴的白色）。
    expect(ids.filter((id) => id.endsWith('-fg')).length).toBe(3)
  })
})
