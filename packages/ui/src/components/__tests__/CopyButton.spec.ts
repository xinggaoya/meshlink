import { describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import CopyButton from '../CopyButton.vue'

function stubClipboard(impl: () => Promise<void> = () => Promise.resolve()) {
  const writeText = vi.fn().mockImplementation(impl)
  Object.defineProperty(navigator, 'clipboard', {
    value: { writeText },
    configurable: true,
  })
  return { writeText }
}

describe('CopyButton', () => {
  it('点击后写入剪贴板并抛出 copied 事件', async () => {
    const clipboard = stubClipboard()
    const wrapper = mount(CopyButton, {
      props: { value: '100.66.0.2', label: '复制 IP' },
    })

    await wrapper.find('button').trigger('click')
    await flushPromises()

    expect(clipboard.writeText).toHaveBeenCalledWith('100.66.0.2')
    expect(wrapper.emitted('copied')).toEqual([['100.66.0.2']])
    expect(wrapper.text()).toContain('已复制')
  })

  it('剪贴板不可用时抛出 failed 事件', async () => {
    stubClipboard(() => Promise.reject(new Error('denied')))
    const wrapper = mount(CopyButton, {
      props: { value: '100.66.0.2' },
    })

    await wrapper.find('button').trigger('click')
    await flushPromises()

    expect(wrapper.emitted('failed')).toEqual([['100.66.0.2']])
  })

  it('禁用时不触发复制', async () => {
    const clipboard = stubClipboard()
    const wrapper = mount(CopyButton, {
      props: { value: '100.66.0.2', disabled: true },
    })

    await wrapper.find('button').trigger('click')
    await flushPromises()

    expect(clipboard.writeText).not.toHaveBeenCalled()
    expect(wrapper.emitted('copied')).toBeUndefined()
  })
})
