import { describe, expect, it } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import LoginPage from '../LoginPage.vue'
import { DEFAULT_ACCOUNT_SERVER } from '../../api/defaults'
import { bridgeError, loggedInStatus } from '../../stores/__tests__/fakeBridge'
import { mountPage } from '../../__tests__/pageHarness'

/** 按 placeholder 找输入框。 */
function inputByPlaceholder(wrapper: VueWrapper, placeholder: string) {
  return wrapper.find(`input[placeholder="${placeholder}"]`)
}

/** 填某个输入框。 */
async function fill(wrapper: VueWrapper, placeholder: string, value: string): Promise<void> {
  const input = inputByPlaceholder(wrapper, placeholder)
  expect(input.exists(), `找不到 placeholder 为 ${placeholder} 的输入框`).toBeTruthy()
  await input.setValue(value)
}

/** 展开「自建服务器」折叠区。 */
async function expandServer(wrapper: VueWrapper): Promise<void> {
  const header = wrapper.find('.n-collapse-item__header-main')
  expect(header.exists(), '找不到折叠区标题').toBeTruthy()
  await header.trigger('click')
  await flushPromises()
}

/** 点模式切换里的某个按钮（登录 / 注册）。 */
async function switchMode(wrapper: VueWrapper, label: '登录' | '注册'): Promise<void> {
  const button = wrapper.findAll('.ml-switch button').find((item) => item.text() === label)
  expect(button, `找不到「${label}」切换按钮`).toBeTruthy()
  await button?.trigger('click')
  await flushPromises()
}

/** 点主按钮（登录 / 注册）。 */
async function submit(wrapper: VueWrapper): Promise<void> {
  const button = wrapper.find('.ml-submit')
  expect(button.exists(), '找不到主按钮').toBeTruthy()
  await button.trigger('click')
  await flushPromises()
}

describe('LoginPage', () => {
  it('默认显示「登录」', async () => {
    const { wrapper } = await mountPage(LoginPage, {}, '/login')

    expect(wrapper.find('.ml-submit').text()).toBe('登录')
    expect(wrapper.text()).toContain('账号')
    expect(wrapper.text()).toContain('密码')
  })

  it('登录页不显示主导航', async () => {
    const { wrapper } = await mountPage(LoginPage, {}, '/login')

    expect(wrapper.find('.ml-nav').exists()).toBe(false)
  })

  it('界面上没有房间口令一类的输入项', async () => {
    const { wrapper } = await mountPage(LoginPage, {}, '/login')

    expect(wrapper.text()).not.toContain('房间')
    expect(wrapper.text()).not.toContain('口令')
    expect(wrapper.findAll('input')).toHaveLength(3)
  })

  it('切到「注册」后主按钮变成注册，提交走 register', async () => {
    const { wrapper, bridge } = await mountPage(LoginPage, {}, '/login')

    await switchMode(wrapper, '注册')
    expect(wrapper.find('.ml-submit').text()).toBe('注册')

    await fill(wrapper, '用户名', 'alice')
    await fill(wrapper, '密码', 'secret')
    await submit(wrapper)

    expect(bridge.calls.register).toHaveLength(1)
    expect(bridge.calls.login).toHaveLength(0)
    expect(bridge.calls.register[0]?.username).toBe('alice')
  })

  it('提交登录时调 bridge.login，参数带账号、密码与服务器地址', async () => {
    const { wrapper, bridge, router } = await mountPage(LoginPage, {}, '/login')

    await fill(wrapper, '用户名', ' alice ')
    await fill(wrapper, '密码', 'secret')
    await submit(wrapper)

    expect(bridge.calls.login).toHaveLength(1)
    expect(bridge.calls.login[0]).toEqual({
      username: 'alice',
      password: 'secret',
      device_name: '',
      server: DEFAULT_ACCOUNT_SERVER,
    })
    expect(router.currentRoute.value.path).toBe('/devices')
  })

  it('设备名填了就带上', async () => {
    const { wrapper, bridge } = await mountPage(LoginPage, {}, '/login')

    await fill(wrapper, '用户名', 'alice')
    await fill(wrapper, '密码', 'secret')
    await fill(wrapper, '留空自动命名', '客厅PC')
    await submit(wrapper)

    expect(bridge.calls.login[0]?.device_name).toBe('客厅PC')
  })

  it('密码不回显，也不进 localStorage / sessionStorage', async () => {
    const { wrapper } = await mountPage(LoginPage, {}, '/login')

    const input = inputByPlaceholder(wrapper, '密码')
    expect(input.exists()).toBe(true)
    expect(input.attributes('type')).toBe('password')

    await fill(wrapper, '用户名', 'alice')
    await fill(wrapper, '密码', 'secret')
    await submit(wrapper)

    const stored = `${JSON.stringify(localStorage)}${JSON.stringify(sessionStorage)}`
    expect(stored).not.toContain('secret')
  })

  it('账号或密码为空时逐项报错且不提交', async () => {
    const { wrapper, bridge } = await mountPage(LoginPage, {}, '/login')

    await submit(wrapper)

    expect(wrapper.text()).toContain('请输入账号')
    expect(wrapper.text()).toContain('请输入密码')
    expect(bridge.calls.login).toHaveLength(0)
  })

  it('登录失败时把后端的描述显示出来', async () => {
    const { wrapper } = await mountPage(
      LoginPage,
      {
        login: async () => {
          throw bridgeError('api', '账号或密码不对')
        },
      },
      '/login',
    )

    await fill(wrapper, '用户名', 'alice')
    await fill(wrapper, '密码', 'wrong')
    await submit(wrapper)

    expect(wrapper.text()).toContain('账号或密码不对')
  })

  it('注册失败时把后端的描述显示出来', async () => {
    const { wrapper } = await mountPage(
      LoginPage,
      {
        register: async () => {
          throw bridgeError('api', '账号已存在')
        },
      },
      '/login',
    )

    await switchMode(wrapper, '注册')
    await fill(wrapper, '用户名', 'alice')
    await fill(wrapper, '密码', 'secret')
    await submit(wrapper)

    expect(wrapper.text()).toContain('账号已存在')
  })

  it('服务器地址默认收起，展开后是内置账号服务器地址', async () => {
    const { wrapper } = await mountPage(LoginPage, {}, '/login')

    expect(inputByPlaceholder(wrapper, 'https://host:port').exists()).toBe(false)
    expect(wrapper.text()).toContain('自建服务器')

    await expandServer(wrapper)

    const input = inputByPlaceholder(wrapper, 'https://host:port')
    expect(input.exists()).toBe(true)
    expect((input.element as HTMLInputElement).value).toBe(DEFAULT_ACCOUNT_SERVER)
  })

  it('清空折叠区里的地址后提交时传空串（后端回落内置服务器）', async () => {
    const { wrapper, bridge } = await mountPage(LoginPage, {}, '/login')

    await expandServer(wrapper)
    await fill(wrapper, 'https://host:port', '   ')
    await fill(wrapper, '用户名', 'alice')
    await fill(wrapper, '密码', 'secret')
    await submit(wrapper)

    expect(bridge.calls.login).toHaveLength(1)
    expect(bridge.calls.login[0]?.server).toBe('')
  })

  it('填了自建服务器地址时传的是填的值', async () => {
    const { wrapper, bridge } = await mountPage(LoginPage, {}, '/login')

    await expandServer(wrapper)
    await fill(wrapper, 'https://host:port', ' https://example.com:8443 ')
    await fill(wrapper, '用户名', 'alice')
    await fill(wrapper, '密码', 'secret')
    await submit(wrapper)

    expect(bridge.calls.login[0]?.server).toBe('https://example.com:8443')
  })

  it('已登录时显示「已登录」而不是表单', async () => {
    const { wrapper } = await mountPage(
      LoginPage,
      { getStatus: async () => loggedInStatus },
      '/login',
    )

    expect(wrapper.text()).toContain('已登录')
    expect(inputByPlaceholder(wrapper, '用户名').exists()).toBe(false)
  })
})
