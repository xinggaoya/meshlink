/**
 * 页面测试的公共脚手架。
 *
 * 每个页面测试都要：装 pinia、装路由、注入假桥接实现、套上 Naive 的
 * message provider —— 这里统一做一遍，测试文件里只写「这个页面要什么」。
 */
import { defineComponent, h, type Component } from 'vue'
import { afterEach } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia, type Pinia } from 'pinia'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'
import { NMessageProvider } from 'naive-ui'
import { useMeshStore } from '../stores/mesh'
import { createFakeBridge, type FakeBridge, type FakeBridgeOptions } from '../stores/__tests__/fakeBridge'

/** 本次运行挂载过的页面（用例结束后要拆掉）。 */
const mounted: VueWrapper[] = []

/**
 * 收尾：拆掉挂载的页面，并清掉传送到 body 上的弹层。
 *
 * Naive UI 的下拉 / 气泡 / 消息都 teleport 到 body 上的共享容器里；
 * 不拆页面、不清容器的话，后一个用例会看到上一个用例留下的残留
 * （实测：上一个用例挂着的应用会让下一个用例的下拉渲染不出选项）。
 */
afterEach(() => {
  while (mounted.length > 0) {
    const wrapper = mounted.pop()
    wrapper?.unmount()
  }
  document.querySelectorAll('.v-binder-follower-container').forEach((el) => {
    el.innerHTML = ''
  })
})

/**
 * jsdom 没实现 `Element.scrollTo`，而 Naive UI 的下拉列表会调它。
 */
if (typeof Element.prototype.scrollTo !== 'function') {
  Element.prototype.scrollTo = function scrollTo(): void {}
}

/**
 * jsdom 里所有元素的高度都是 0，而 Naive UI 的下拉列表是**虚拟列表** ——
 * 它按容器高度算可见条数，高度为 0 就一条都不渲染。
 * 给一个假的高度，选项才出得来。
 */
for (const [prop, value] of [
  ['offsetHeight', 120],
  ['offsetWidth', 240],
] as const) {
  Object.defineProperty(HTMLElement.prototype, prop, {
    configurable: true,
    get() {
      return value
    },
  })
}

/** 页面测试的结果。 */
export interface PageHarness {
  wrapper: VueWrapper
  router: Router
  bridge: FakeBridge
  pinia: Pinia
}

/**
 * jsdom 没实现 `matchMedia`，而 Naive UI 的下拉 / 弹出层要用它。
 * 不补上就会抛 `window.matchMedia is not a function`。
 */
if (typeof window.matchMedia !== 'function') {
  Object.defineProperty(window, 'matchMedia', {
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => {},
      removeListener: () => {},
      addEventListener: () => {},
      removeEventListener: () => {},
      dispatchEvent: () => false,
    }),
  })
}

/** 默认路由表（覆盖界面层用到的全部路径）。 */
export function createTestRouter(): Router {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', redirect: '/devices' },
      { path: '/devices', name: 'devices', component: { render: () => h('div') } },
      { path: '/devices/:id', name: 'device', component: { render: () => h('div') } },
      {
        path: '/devices/:id/remote',
        name: 'remote',
        component: { render: () => h('div') },
      },
      { path: '/assist', name: 'assist', component: { render: () => h('div') } },
      { path: '/me', name: 'me', component: { render: () => h('div') } },
      { path: '/diagnostics', name: 'diagnostics', component: { render: () => h('div') } },
      { path: '/login', name: 'login', component: { render: () => h('div') } },
    ],
  })
}

/** 装一个页面。 */
export async function mountPage(
  component: Component,
  options: FakeBridgeOptions = {},
  startAt = '/devices',
): Promise<PageHarness> {
  const pinia = createPinia()
  setActivePinia(pinia)
  const bridge = createFakeBridge(options)
  useMeshStore(bridge)
  const router = createTestRouter()
  await router.push(startAt)
  await router.isReady()

  const Host = defineComponent({
    setup() {
      return () => h(NMessageProvider, null, { default: () => h(component) })
    },
  })

  const wrapper = mount(Host, {
    global: { plugins: [pinia, router] },
  })
  mounted.push(wrapper)
  await flushPromises()
  return { wrapper, router, bridge, pinia }
}

/** 找页面上的按钮（不限位置）。 */
export function pageButton(wrapper: VueWrapper, label: string) {
  return wrapper.findAll('button').find((item) => item.text() === label)
}

/** 找设备条目里的按钮。 */
export function deviceButton(wrapper: VueWrapper, label: string) {
  return wrapper.findAll('.ml-device button').find((item) => item.text() === label)
}

/**
 * 找弹出层里的选项。
 *
 * 下拉 / 下拉菜单是 teleport 到 `body` 的 —— 不在 wrapper 里，要到 document 找。
 */
export function popupOption(text: string): HTMLElement | undefined {
  return Array.from(document.querySelectorAll<HTMLElement>('.n-base-select-option')).find(
    (item) => item.textContent?.includes(text),
  )
}

/**
 * 等下拉菜单里的某个选项**渲染出来**。
 *
 * **为什么要等**：Naive UI 的下拉是**虚拟列表** —— 选项不是打开菜单那一刻就有的，
 * 要等下一帧（`requestAnimationFrame`）才测量容器高度、才渲染出可见项。
 * `flushPromises()` 只冲微任务队列，**冲不到那一帧**，
 * 于是断言经常赶在选项出现之前（表现为「偶尔找不到选项」）。
 *
 * **用条件等待，不用固定 sleep**：固定等多少都不稳 —— 快的时候白等，
 * 慢的时候还是赶不上。
 */
export async function waitForPopupOption(
  text: string,
  timeout = 2000,
): Promise<HTMLElement | undefined> {
  const deadline = Date.now() + timeout
  for (;;) {
    const found = popupOption(text)
    if (found) {
      return found
    }
    if (Date.now() >= deadline) {
      return undefined
    }
    await new Promise((resolve) => setTimeout(resolve, 20))
  }
}
