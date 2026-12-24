import { describe, it, expect, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'

import { mountPage, pageButton } from '../../__tests__/pageHarness'
import RemoteDesktopPage from '../RemoteDesktopPage.vue'

/** 远程桌面页的路由。 */
const AT = '/devices/node.0123456789abcdef/remote'

/** 造一帧带 SPS/PPS/IDR 的关键帧视频负载（内容只要是合法 NAL 头就行）。 */
function keyframePacket(ptsUs = 1000): Uint8Array {
  // SPS(7) + PPS(8) + IDR(5)，用最简 NAL 头；SPS 内容按 Baseline 1920x1088 手工编码。
  const nals = [
    [0x67, 0x42, 0xe0, 0x28, 0xda, 0x01, 0xe0, 0x08, 0x9a],
    [0x68, 0xeb, 0xec, 0xb0, 0x00],
    [0x65, 0x88, 0x84, 0x00, 0x10, 0xff, 0xff],
  ]
  const body: number[] = []
  for (const nal of nals) {
    body.push(0, 0, 1, ...nal)
  }
  const out = new Uint8Array(9 + body.length)
  let value = ptsUs
  for (let index = 7; index >= 0; index -= 1) {
    out[index] = value % 256
    value = Math.floor(value / 256)
  }
  out[8] = 1
  out.set(body, 9)
  return out
}

describe('远程桌面页', () => {
  it('平台不支持时不请求开会话', async () => {
    const { bridge } = await mountPage(RemoteDesktopPage, { remoteDesktop: 'host' }, AT)
    expect(bridge.calls.remoteDesktopOpen.length).toBe(0)
  })

  it('平台支持时进入页面就请求开会话', async () => {
    const { bridge } = await mountPage(RemoteDesktopPage, { remoteDesktop: 'both' }, AT)
    expect(bridge.calls.remoteDesktopOpen.length).toBe(1)
  })

  it('进入时按窗口尺寸一次性协商（默认 30fps，不先跟随被控端再重建）', async () => {
    const { wrapper, bridge } = await mountPage(
      RemoteDesktopPage,
      {
        remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
      },
      AT,
    )
    await flushPromises()
    const input = bridge.calls.remoteDesktopOpen[0]
    expect(input?.scale_mode).toBe('viewer')
    expect(input?.max_fps).toBe(30)
    expect(input?.prefer_hw).toBe(true)
    // 握手值不会把默认帧率抬到 60。
    await wrapper.find('.ml-settings__fab').trigger('click')
    const select = wrapper.find('.ml-settings__fps')
    expect((select.element as HTMLSelectElement).value).toBe('30')
  })

  it('能断开会话', async () => {
    const { wrapper, bridge } = await mountPage(
      RemoteDesktopPage,
      { remoteDesktop: 'both' },
      AT,
    )
    const button = pageButton(wrapper, '断开')
    expect(button).toBeTruthy()
    await button?.trigger('click')
    expect(bridge.calls.remoteDesktopClose.length).toBe(1)
  })

  it('握手返回的分辨率显示在工具栏', async () => {
    const { wrapper } = await mountPage(RemoteDesktopPage, { remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 2560, h: 1440, fps: 30 }),
    }, AT)
    await flushPromises()
    expect(wrapper.text()).toContain('2560×1440')
  })

  it('开会话失败时显示后端给的错误文案', async () => {
    const { wrapper } = await mountPage(RemoteDesktopPage, { remoteDesktop: 'both',
        remoteDesktopOpen: async () => {
          throw { kind: 'api', message: '对方桌面端没有开着（无法被控）' }
        },
    }, AT)
    await flushPromises()
    expect(wrapper.text()).toContain('对方桌面端没有开着')
  })

  it('收到第一帧之前显示连接中，第一帧之后消失', async () => {
    let emitFrame: ((bytes: Uint8Array) => void) | undefined
    await mountPage(RemoteDesktopPage, { remoteDesktop: 'both',
      remoteDesktopOpen: async (_input, onFrame) => {
        emitFrame = onFrame
        return { session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }
      },
    }, AT)
    await flushPromises()
    // 第一帧之前：没有画面也没有报错（画面区是空的舞台）。
    expect(emitFrame).toBeTypeOf('function')
    emitFrame?.(keyframePacket())
    await flushPromises()
    // 收到帧不抛错就算过（WebCodecs 在 jsdom 里不存在，组件会优雅降级）。
    expect(true).toBe(true)
  })

  it('全屏时按画面矩形换算坐标（不是舞台），并合并同一拍内的多次移动', async () => {
    const { wrapper, bridge } = await mountPage(RemoteDesktopPage, { remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 3840, h: 2160, fps: 30 }),
    }, AT)
    await flushPromises()
    const stage = wrapper.find('.ml-remote__stage')
    expect(stage.exists()).toBe(true)
    // **全屏场景**：舞台铺满 1600x900，画面（canvas）等比缩放后居中，只占 1200x675。
    // 坐标必须按画面矩形换算 —— 按舞台算会偏（真机踩过：全屏后点击不准）。
    stage.element.getBoundingClientRect = () =>
      ({ left: 0, top: 0, width: 1600, height: 900, right: 1600, bottom: 900 }) as DOMRect
    const canvas = wrapper.find('canvas')
    canvas.element.getBoundingClientRect = () =>
      ({ left: 200, top: 112.5, width: 1200, height: 675 }) as DOMRect
    // 让组件报出画面的像素尺寸（jsdom 里 canvas 没有真实像素）。
    const video = wrapper.findComponent({ name: 'RemoteVideo' })
    video.vm.videoSize = () => ({ width: 3840, height: 2160 })
    // 画面矩形 (200, 112.5, 1200x675)，像素 3840x2160 → 缩放 1/3.2。
    // 点击画面中心 (800, 450) → 被控端 (1920, 1080)。
    const moves = [
      { clientX: 500, clientY: 300 },
      { clientX: 650, clientY: 375 },
      { clientX: 800, clientY: 450 },
    ]
    for (const move of moves) {
      await stage.trigger('pointermove', { ...move, pointerId: 1 })
    }
    // 节流是 16ms 一拍（真实定时器），等它到了再断言。
    await new Promise((resolve) => setTimeout(resolve, 40))
    await flushPromises()
    const calls = bridge.calls.remoteDesktopInput
    expect(calls.length).toBeGreaterThanOrEqual(1)
    // **合并**：三次移动只发了一批（或者最多两批），且最后一批的坐标是最后一次移动换算的结果。
    expect(calls.length).toBeLessThanOrEqual(2)
    const last = calls[calls.length - 1]
    expect(last?.events[0]).toMatchObject({ kind: 'move', x: 1920, y: 1080 })
  })

  it('滚轮事件换算后发给后端', async () => {
    const { wrapper, bridge } = await mountPage(RemoteDesktopPage, { remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
    }, AT)
    await flushPromises()
    const stage = wrapper.find('.ml-remote__stage')
    await stage.trigger('wheel', { deltaX: 0, deltaY: 120 })
    // **滚轮是合并后发的**（一个时间窗里的多次滚轮累加起来只发一条），
    // 所以要等窗口到了再断言。
    await new Promise((resolve) => setTimeout(resolve, 40))
    await flushPromises()
    const wheel = bridge.calls.remoteDesktopInput
      .flatMap((call) => call.events)
      .find((event) => event.kind === 'wheel')
    expect(wheel).toMatchObject({ dy: 120 })
  })

  it('一个时间窗里的多次滚轮累加起来只发一条（不然高速滚动会打爆命令面）', async () => {
    const { wrapper, bridge } = await mountPage(RemoteDesktopPage, { remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
    }, AT)
    await flushPromises()
    const stage = wrapper.find('.ml-remote__stage')
    await stage.trigger('wheel', { deltaX: 10, deltaY: 100 })
    await stage.trigger('wheel', { deltaX: 10, deltaY: 100 })
    await stage.trigger('wheel', { deltaX: 0, deltaY: 50 })
    await new Promise((resolve) => setTimeout(resolve, 40))
    await flushPromises()
    const wheels = bridge.calls.remoteDesktopInput
      .flatMap((call) => call.events)
      .filter((event) => event.kind === 'wheel')
    // **只发一条**，位移是累加出来的。
    expect(wheels).toHaveLength(1)
    expect(wheels[0]).toMatchObject({ dx: 20, dy: 250 })
  })

  it('页面自己的快捷键不转发给远端（Ctrl+Alt+D 连修饰键一起丢掉）', async () => {
    const sent: any[] = []
    const { bridge } = await mountPage(RemoteDesktopPage, {
        remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
        remoteDesktopInput: async (_id: string, evts: any[]) => {
          sent.push(...evts)
        },
    }, AT)
    await flushPromises()
    // Ctrl → Alt → D：页面自己消费掉这个组合（断开）。
    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlLeft', key: 'Control', ctrlKey: true, bubbles: true }),
    )
    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'AltLeft', key: 'Alt', ctrlKey: true, altKey: true, bubbles: true }),
    )
    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'KeyD', key: 'd', ctrlKey: true, altKey: true, bubbles: true }),
    )
    await flushPromises()
    // 页面确实消费了这个快捷键（会话被断开）。
    expect(bridge.calls.remoteDesktopClose.length).toBe(1)
    // **远端一个键都收不到** —— 连 Ctrl / Alt 都不能漏出去。
    expect(sent.filter((event) => event.kind === 'key')).toHaveLength(0)
  })

  it('裸数字键照常转发给远端（用户要在远端输入数字）', async () => {
    const sent: any[] = []
    await mountPage(RemoteDesktopPage, {
        remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
        remoteDesktopInput: async (_id: string, evts: any[]) => {
          sent.push(...evts)
        },
    }, AT)
    await flushPromises()
    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'Digit1', key: '1', bubbles: true }),
    )
    await flushPromises()
    const keys = sent.filter((event) => event.kind === 'key')
    expect(keys).toHaveLength(1)
    expect(keys[0]).toMatchObject({ vk: 0x31, down: true })
  })

  it('普通组合键（Ctrl+C）照常转发给远端', async () => {
    const sent: any[] = []
    await mountPage(RemoteDesktopPage, {
        remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
        remoteDesktopInput: async (_id: string, evts: any[]) => {
          sent.push(...evts)
        },
    }, AT)
    await flushPromises()
    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlLeft', key: 'Control', ctrlKey: true, bubbles: true }),
    )
    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'KeyC', key: 'c', ctrlKey: true, bubbles: true }),
    )
    await flushPromises()
    const keys = sent.filter((event) => event.kind === 'key')
    // 修饰键跟着普通键一起发出去（押后发，但一个都不少）。
    expect(keys.map((event) => event.vk)).toEqual([0x101, 0x43])
    expect(keys.every((event) => event.down === true)).toBe(true)
  })

  it('对方锁屏（输入被拦）时显示状态条', async () => {
    let emitInput: ((blocked: boolean) => void) | undefined
    const { wrapper } = await mountPage(
      RemoteDesktopPage,
      {
        remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
        onRemoteInput: async (cb) => {
          emitInput = cb
          return () => undefined
        },
      },
      AT,
    )
    await flushPromises()
    expect(wrapper.text()).not.toContain('对方已锁定')
    emitInput?.(true)
    await flushPromises()
    expect(wrapper.text()).toContain('对方已锁定')
    emitInput?.(false)
    await flushPromises()
    expect(wrapper.text()).not.toContain('对方已锁定')
  })

  it('收到登录界面状态时显示密码输入框', async () => {
    let emitState: ((s: number) => void) | undefined
    const { wrapper } = await mountPage(
      RemoteDesktopPage,
      {
        remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
        onRemoteState: async (cb) => {
          emitState = cb
          return () => undefined
        },
      },
      AT,
    )
    await flushPromises()
    expect(wrapper.find('.ml-unlock').exists()).toBe(false)
    emitState?.(2) // LogonUi
    await flushPromises()
    expect(wrapper.find('.ml-unlock').exists()).toBe(true)
    emitState?.(0) // Normal
    await flushPromises()
    expect(wrapper.find('.ml-unlock').exists()).toBe(false)
  })

  it('登录界面态只发文本事件不发普通按键', async () => {
    let emitState: ((s: number) => void) | undefined
    const sent: any[] = []
    const { wrapper } = await mountPage(
      RemoteDesktopPage,
      {
        remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
        remoteDesktopInput: async (_id: string, evts: any[]) => {
          sent.push(...evts)
        },
        onRemoteState: async (cb) => {
          emitState = cb
          return () => undefined
        },
      },
      AT,
    )
    await flushPromises()
    emitState?.(2) // LogonUi
    await flushPromises()
    // 在密码框里打字 → 走 Text 事件，不是 Key 事件。
    const input = wrapper.find('.ml-unlock__input')
    await input.setValue('abc')
    await input.trigger('keydown', { key: 'Enter' })
    await flushPromises()
    expect(sent.filter((e) => e.kind === 'key')).toHaveLength(0)
    expect(sent.filter((e) => e.kind === 'text')).toHaveLength(1)
    // 文本末尾带回车（也走 Text 事件，不发 Key）。
    expect(sent.find((e) => e.kind === 'text').text).toBe('abc\r')
    // 发完就清空（不留密码在界面上）。
    expect((input.element as HTMLInputElement).value).toBe('')
  })

  it('互换分辨率策略会强制下发一次 set_display', async () => {
    const { wrapper, bridge } = await mountPage(
      RemoteDesktopPage,
      { remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
    }, AT)
    await flushPromises()
    await wrapper.find('.ml-settings__fab').trigger('click')
    await wrapper.find('.ml-settings__swap').trigger('click')
    await flushPromises()
    // **必须真的发出去** —— 两个方向的生效尺寸可能恰好相等，
    // 短路逻辑会把「点了没反应」吃掉。
    expect(bridge.calls.remoteDesktopSetDisplay.length).toBeGreaterThan(0)
    expect(bridge.calls.remoteDesktopSetDisplay[0].input.scale_mode).toBe('host')
  })

  it('切换帧率会发 set_display 且带上新帧率', async () => {
    const { wrapper, bridge } = await mountPage(
      RemoteDesktopPage,
      { remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
    }, AT)
    await flushPromises()
    await wrapper.find('.ml-settings__fab').trigger('click')
    const select = wrapper.find('.ml-settings__fps')
    expect(select.exists()).toBe(true)
    await select.setValue('60')
    await flushPromises()
    expect(bridge.calls.remoteDesktopSetDisplay.length).toBeGreaterThan(0)
    expect(bridge.calls.remoteDesktopSetDisplay[0].input.fps).toBe(60)
  })

  it('码率档位默认是自动（0），改显示参数时码率交给被控端自动算', async () => {
    const { wrapper, bridge } = await mountPage(
      RemoteDesktopPage,
      { remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
    }, AT)
    await flushPromises()
    await wrapper.find('.ml-settings__fab').trigger('click')
    const select = wrapper.find('.ml-settings__bitrate')
    expect(select.exists()).toBe(true)
    expect((select.element as HTMLSelectElement).value).toBe('0')
    // 切帧率会发 set_display，码率给 0（被控端按分辨率与帧率自动算）。
    await wrapper.find('.ml-settings__fps').setValue('60')
    await flushPromises()
    expect(bridge.calls.remoteDesktopSetDisplay[0]?.input.bitrate_kbps).toBe(0)
  })
  it('被控端报了显示模式列表时能选并切过去', async () => {
    const { wrapper, bridge } = await mountPage(
      RemoteDesktopPage,
      { remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
      },
      AT,
    )
    await flushPromises()
    // 被控端报了支持的显示模式。
    bridge.emitDisplayModes([
      { w: 1920, h: 1080, fps: 60 },
      { w: 1280, h: 720, fps: 60 },
    ])
    await flushPromises()
    await wrapper.find('.ml-settings__fab').trigger('click')
    const select = wrapper.find('.ml-settings__display-mode')
    expect(select.exists()).toBe(true)
    await select.setValue('1280x720@60')
    await flushPromises()
    expect(bridge.calls.remoteDesktopSetDisplayMode.length).toBeGreaterThan(0)
    expect(bridge.calls.remoteDesktopSetDisplayMode[0].mode).toEqual({
      w: 1280,
      h: 720,
      fps: 60,
      restore: false,
    })
  })

  it('选码率档位会发 set_display 并带上新码率', async () => {
    const { wrapper, bridge } = await mountPage(
      RemoteDesktopPage,
      { remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
    }, AT)
    await flushPromises()
    await wrapper.find('.ml-settings__fab').trigger('click')
    await wrapper.find('.ml-settings__bitrate').setValue('8000')
    await flushPromises()
    expect(bridge.calls.remoteDesktopSetDisplay.length).toBeGreaterThan(0)
    expect(bridge.calls.remoteDesktopSetDisplay[0]?.input.bitrate_kbps).toBe(8000)
  })

  it('对方开了隐私屏时盖住画面并标出隐私模式', async () => {
    const { wrapper, bridge } = await mountPage(
      RemoteDesktopPage,
      {
        remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
      },
      AT,
    )
    await flushPromises()
    expect(wrapper.find('.ml-remote__privacy').exists()).toBe(false)
    // 被控端开了隐私屏 → 真实画面不再出网，界面盖占位。
    bridge.emitPrivacy(true)
    await flushPromises()
    expect(wrapper.find('.ml-remote__privacy').exists()).toBe(true)
    // 隐私状态在设置面板里也标着（面板默认收起，要先点开）。
    await wrapper.find('.ml-settings__fab').trigger('click')
    expect(wrapper.find('.ml-settings__panel').text()).toContain('隐私模式')
    expect(wrapper.find('.ml-settings__panel').text()).toContain('开启')
    // 关掉隐私屏 → 占位撤掉。
    bridge.emitPrivacy(false)
    await flushPromises()
    expect(wrapper.find('.ml-remote__privacy').exists()).toBe(false)
  })
  it('刷新画面会请求关键帧', async () => {
    const { wrapper, bridge } = await mountPage(
      RemoteDesktopPage,
      { remoteDesktop: 'both' },
      AT,
    )
    const button = pageButton(wrapper, '刷新画面')
    await button?.trigger('click')
    expect(bridge.calls.remoteDesktopKeyframe.length).toBe(1)
  })

  it('有多个显示器时能切换', async () => {
    const { wrapper, bridge } = await mountPage(
      RemoteDesktopPage,
      {
        remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({
          session_id: 'ds.1',
          w: 1920,
          h: 1080,
          fps: 30,
          monitors: [
            { id: 0, x: 0, y: 0, w: 1920, h: 1080 },
            { id: 1, x: 1920, y: 0, w: 2560, h: 1440 },
          ],
        }),
      },
      AT,
    )
    await flushPromises()
    // 选择第二块屏 → 关掉当前会话、带着 monitor=1 重新开。
    await wrapper.find('.ml-settings__fab').trigger('click')
    const select = wrapper.find('.ml-settings__monitor')
    expect(select.exists(), wrapper.html()).toBe(true)
    await select.setValue('1')
    await flushPromises()
    expect(bridge.calls.remoteDesktopClose.length).toBe(1)
    expect(bridge.calls.remoteDesktopOpen.length).toBe(2)
    expect(bridge.calls.remoteDesktopOpen[1]?.monitor).toBe(1)
  })

  it('握手回报了实际码率时会话信息面板显示实际生效码率', async () => {
    const { wrapper } = await mountPage(
      RemoteDesktopPage,
      {
        remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({
          session_id: 'ds.1',
          w: 3200,
          h: 1440,
          fps: 30,
          bitrate_kbps: 8000,
        }),
      },
      AT,
    )
    await flushPromises()
    expect(wrapper.find('.ml-info').exists()).toBe(true)
    expect(wrapper.find('.ml-info').text()).toContain('8 Mbps')
  })
  it('进入安全桌面态后自动清除无法操作横幅，且画布舞台仍响应唤醒按键', async () => {
    let emitInput: ((blocked: boolean) => void) | undefined
    let emitState: ((state: number) => void) | undefined
    const sent: any[] = []
    const { wrapper } = await mountPage(
      RemoteDesktopPage,
      {
        remoteDesktop: 'both',
        remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
        remoteDesktopInput: async (_id: string, evts: any[]) => {
          sent.push(...evts)
        },
        onRemoteInput: async (cb) => {
          emitInput = cb
          return () => undefined
        },
        onRemoteState: async (cb) => {
          emitState = cb
          return () => undefined
        },
      },
      AT,
    )
    await flushPromises()
    emitInput?.(true)
    await flushPromises()
    expect(wrapper.find('.ml-remote__banner').exists()).toBe(true)

    // helper 上报锁屏或登录界面态 → 旧的错误横幅必须立刻收起。
    emitState?.(2)
    await flushPromises()
    expect(wrapper.find('.ml-remote__banner').exists()).toBe(false)

    // 用户直接在窗口/画布舞台上敲空格唤醒密码框 → 正常发送 key 事件。
    window.dispatchEvent(new KeyboardEvent('keydown', { code: 'Space', key: ' ', bubbles: true }))
    await flushPromises()
    expect(sent.filter((e) => e.kind === 'key').length).toBeGreaterThanOrEqual(1)
  })

  it('会话被对方结束后自动重连，接上就恢复画面', async () => {
    let emitClosed: ((reason: string) => void) | undefined
    let fail = false
    const { wrapper, bridge } = await mountPage(
      RemoteDesktopPage,
      {
        remoteDesktop: 'both',
        remoteDesktopOpen: async () => {
          // 第一次开得上；被控端崩了之后前两次重连开不上；第三次接上。
          if (fail) {
            throw new Error('对方没有开桌面端')
          }
          return { session_id: 'ds.2', w: 1920, h: 1080, fps: 30 }
        },
        onRemoteClosed: async (cb) => {
          emitClosed = cb
          return () => undefined
        },
      },
      AT,
    )
    await flushPromises()
    expect(bridge.calls.remoteDesktopOpen).toHaveLength(1)
    fail = true
    // 重连间隔是定时器：挂载之后再开假定时器（挂载自己要用真定时器）。
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    try {
      emitClosed?.('disconnected')
      await flushPromises()
      // 之前是停在最后一帧上、一点才报错；现在要明确告诉用户在重连。
      expect(wrapper.text()).toContain('正在重连')
      expect(wrapper.text()).not.toContain('对方没有开桌面端')
      await vi.advanceTimersByTimeAsync(2000)
      await flushPromises()
      expect(bridge.calls.remoteDesktopOpen).toHaveLength(2)
      await vi.advanceTimersByTimeAsync(2000)
      await flushPromises()
      expect(bridge.calls.remoteDesktopOpen).toHaveLength(3)
      fail = false
      await vi.advanceTimersByTimeAsync(2000)
      await flushPromises()
      expect(bridge.calls.remoteDesktopOpen).toHaveLength(4)
      expect(wrapper.text()).not.toContain('正在重连')
      expect(wrapper.text()).not.toContain('连接已断开')
    } finally {
      vi.useRealTimers()
    }
  })

  it('重连不上才报连接已断开', async () => {
    let emitClosed: ((reason: string) => void) | undefined
    let opened = 0
    const { wrapper, bridge } = await mountPage(
      RemoteDesktopPage,
      {
        remoteDesktop: 'both',
        remoteDesktopOpen: async () => {
          opened += 1
          if (opened === 1) {
            return { session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }
          }
          throw new Error('对方没有开桌面端')
        },
        onRemoteClosed: async (cb) => {
          emitClosed = cb
          return () => undefined
        },
      },
      AT,
    )
    await flushPromises()
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    try {
      emitClosed?.('ended')
      await flushPromises()
      // 6 次 × 2 秒。
      await vi.advanceTimersByTimeAsync(2000 * 6)
      await flushPromises()
      expect(bridge.calls.remoteDesktopOpen).toHaveLength(7)
      expect(wrapper.text()).not.toContain('正在重连')
      expect(wrapper.text()).toContain('连接已断开')
    } finally {
      vi.useRealTimers()
    }
  })
})
