import { describe, expect, it } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createRouter, createMemoryHistory, type Router } from 'vue-router'
import AppNav from '../AppNav.vue'

/** 造一个只有路由的测试环境（AppNav 不需要别的 provider）。 */
async function mountNav(path: string): Promise<{
  wrapper: ReturnType<typeof mount>
  router: Router
}> {
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/devices', component: { render: () => null } },
      { path: '/devices/:id', component: { render: () => null } },
      { path: '/assist', component: { render: () => null } },
      { path: '/me', component: { render: () => null } },
    ],
  })
  await router.push(path)
  await router.isReady()
  const wrapper = mount(AppNav, { global: { plugins: [router] } })
  return { wrapper, router }
}

describe('AppNav', () => {
  it('三个入口都在', async () => {
    const { wrapper } = await mountNav('/devices')
    const text = wrapper.text()

    expect(text).toContain('我的设备')
    expect(text).toContain('远程协助')
    expect(text).toContain('我的')
  })

  it('当前页面所在的入口带 aria-current', async () => {
    const { wrapper } = await mountNav('/assist')

    const current = wrapper.findAll('[aria-current="page"]')
    expect(current).toHaveLength(1)
    expect(current[0]?.text()).toContain('远程协助')
  })

  it('设备详情页也算在「我的设备」上', async () => {
    const { wrapper } = await mountNav('/devices/node-1')

    const current = wrapper.findAll('[aria-current="page"]')
    expect(current).toHaveLength(1)
    expect(current[0]?.text()).toContain('我的设备')
  })

  it('入口能跳转', async () => {
    const { wrapper, router } = await mountNav('/devices')

    const link = wrapper.findAll('a').find((item) => item.text().includes('远程协助'))
    expect(link).toBeTruthy()
    await link?.trigger('click')
    await flushPromises()

    expect(router.currentRoute.value.path).toBe('/assist')
  })
})
