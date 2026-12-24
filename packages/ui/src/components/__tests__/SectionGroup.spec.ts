import { describe, expect, it } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import SectionGroup from '../SectionGroup.vue'

/**
 * 分组内容是不是收着的。
 *
 * 收起来时内容**从 DOM 里拿掉**（`v-if`），所以直接看它在不在。
 */
function isCollapsed(wrapper: VueWrapper): boolean {
  return wrapper.find('.ml-group__body').exists() === false
}

describe('SectionGroup', () => {
  it('标题里带计数', () => {
    const wrapper = mount(SectionGroup, {
      props: { title: '在线设备', count: 2 },
      slots: { default: '<p class="body">内容</p>' },
    })

    expect(wrapper.text()).toContain('在线设备')
    expect(wrapper.text()).toContain('2')
  })

  it('默认展开时内容可见', () => {
    const wrapper = mount(SectionGroup, {
      props: { title: '在线设备', count: 2 },
      slots: { default: '<p class="body">内容</p>' },
    })

    expect(isCollapsed(wrapper)).toBe(false)
    expect(wrapper.find('.ml-group__toggle').attributes('aria-expanded')).toBe('true')
  })

  it('点标题能折叠，折叠后 aria-expanded 为 false', async () => {
    const wrapper = mount(SectionGroup, {
      props: { title: '在线设备', count: 2 },
      slots: { default: '<p class="body">内容</p>' },
    })

    await wrapper.find('.ml-group__toggle').trigger('click')

    expect(isCollapsed(wrapper)).toBe(true)
    expect(wrapper.find('.ml-group__toggle').attributes('aria-expanded')).toBe('false')
  })

  it('defaultOpen 为 false 时一开始就是收起的', () => {
    const wrapper = mount(SectionGroup, {
      props: { title: '离线设备', count: 6, defaultOpen: false },
      slots: { default: '<p class="body">内容</p>' },
    })

    expect(isCollapsed(wrapper)).toBe(true)
    expect(wrapper.find('.ml-group__toggle').attributes('aria-expanded')).toBe('false')
  })

  it('折叠状态变化时抛出去', async () => {
    const wrapper = mount(SectionGroup, {
      props: { title: '在线设备', count: 2 },
      slots: { default: '<p class="body">内容</p>' },
    })

    await wrapper.find('.ml-group__toggle').trigger('click')

    expect(wrapper.emitted('update:open')).toEqual([[false]])
  })
})
