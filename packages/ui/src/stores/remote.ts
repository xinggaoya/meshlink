/**
 * 串流远程桌面的会话状态。
 *
 * **能做什么由平台决定**：界面用 `bridge.capabilities?.remoteDesktop` 判断
 * —— 桌面端是 `both`，安卓与 Web 控制台是 `view`。
 */
import { defineStore } from 'pinia'
import { computed, ref } from 'vue'

import type {
  RemoteCursorShape,
  RemoteCursorState,
  RemoteDesktopOpenInput,
  RemoteDesktopSetDisplayInput,
  RemoteDisplayMode,
  RemoteDesktopSession,
  RemoteFeedback,
  RemoteHostStats,
  RemoteInputEvent,
} from '../api/types'
import { errorMessageOf } from '../api/types'
import { CursorShapeCache } from '../api/cursor'
import { resolveBridge } from './mesh'

/**
 * 会话统计（会话信息面板那一组数字）。
 *
 * **实测值优先**：帧率与带宽都用主控端实际量到的，
 * 而不是协商出来的目标值（目标值与实际值差得很多时，
 * 显示目标值会误导用户）。
 */
export interface RemoteSessionStats {
  /** 实测帧率。 */
  fps: number | null
  /** 实测带宽（千比特每秒）。 */
  bitrateKbps: number | null
  /** 丢包率（百分比）。 */
  lossPercent: number | null
  /** 帧延时（毫秒）。 */
  frameDelayMs: number | null
  /** 被控端上报的统计。 */
  host: RemoteHostStats | null
}

/** 串流会话的 store。 */
export const useRemoteStore = defineStore('remote', () => {
  /** 当前会话（只有一个）。 */
  const current = ref<RemoteDesktopSession | null>(null)
  /** 正在开会话。 */
  const opening = ref(false)
  /** 出错了。 */
  const error = ref('')
  /** 累计收到的帧数。 */
  const receivedFrames = ref(0)
  /** 累计丢掉的帧数。 */
  const droppedFrames = ref(0)
  /** 被控端的输入被系统拦了（对方锁定 / 有提权窗口）：点了没反应，要告诉用户。 */
  const inputBlocked = ref(false)
  /**
   * 被控端的**安全桌面状态**：
   * `0` 正常桌面，`1` 锁屏画面，`2` 登录界面，`3` UAC 提权同意框。
   */
  const secureState = ref(0)
  /** 取消输入状态订阅。 */
  let unlistenInput: (() => void) | null = null
  /** 取消安全桌面状态订阅。 */
  let unlistenState: (() => void) | null = null
  /**
   * 被控端开了隐私模式（`true`）。
   *
   * 开了之后**真实画面一个字节都不出网** —— 界面只能看到占位遮罩。
   */
  const privacyOn = ref(false)
  /** 取消隐私状态订阅。 */
  let unlistenPrivacy: (() => void) | null = null
  /** 取消实际生效显示参数订阅。 */
  let unlistenDisplay: (() => void) | null = null
  /** 取消显示模式列表订阅。 */
  let unlistenDisplayModes: (() => void) | null = null
  /** 取消「会话被对方结束」订阅。 */
  let unlistenClosed: (() => void) | null = null
  /**
   * 会话**被对方结束 / 帧流断了**的原因（`null` = 还连着）。
   *
   * 不是用户自己断的 —— 页面据此自动重连。
   */
  const ended = ref<string | null>(null)
  /** 上一次开会话的参数与收帧回调（重连用）。 */
  let lastInput: RemoteDesktopOpenInput | null = null
  let lastOnFrame: ((bytes: Uint8Array) => void) | undefined
  /** 被控端支持的显示模式（为空 = 被控端没开放这个功能）。 */
  const displayModes = ref<RemoteDisplayMode[]>([])
  /**
   * 远端光标状态（`null` = 没收到）。
   *
   * **没收到就说明对端把光标烤在画面里** —— 这时界面不能画叠加层
   *（会与画面里的光标重影）。
   */
  const cursorState = ref<RemoteCursorState | null>(null)
  /** 远端光标形状缓存（按编号；形状变了才发一次）。 */
  const cursorShapes = new CursorShapeCache()
  /** 形状到货的计数（形状缓存不是响应式的，靠它触发重算）。 */
  const shapeVersion = ref(0)
  /** 取消光标状态订阅。 */
  let unlistenCursor: (() => void) | null = null
  /** 取消光标形状订阅。 */
  let unlistenCursorShape: (() => void) | null = null
  /** 取消延迟订阅。 */
  let unlistenLatency: (() => void) | null = null
  /** 往返延迟（毫秒；0 = 没测到）。 */
  const latencyMs = ref(0)
  /**
   * **会话统计**（会话信息面板）。
   *
   * **数据来自守护进程的 `desktop_status`** —— 那里有主控端数出来的
   * 实测帧率 / 带宽 / 丢包率 / 帧延时，以及被控端上报的
   * 系统 / 版本 / 采集方式 / 编码器。
   */
  const stats = ref<RemoteSessionStats | null>(null)
  /** 统计轮询的定时器句柄。 */
  let statsTimer: ReturnType<typeof setInterval> | null = null

  const bridge = resolveBridge()

  /** 平台支不支持串流。 */
  const supported = computed(() => {
    const capability = bridge.capabilities?.remoteDesktop
    return capability === 'view' || capability === 'both'
  })

  /** 能不能被控（本机有桌面端宿主）。 */
  const canHost = computed(() => bridge.capabilities?.remoteDesktop === 'both')

  /**
   * 当前远端光标的形状（按状态里的编号取）。
   *
   * 形状缓存是普通 Map（不是响应式）—— 形状到货时 `shapeVersion` 加一，
   * 这里跟着重算。
   */
  const cursorShape = computed<RemoteCursorShape | null>(() => {
    void shapeVersion.value
    const shapeId = cursorState.value?.shapeId ?? 0
    if (shapeId === 0) {
      return null
    }
    return cursorShapes.get(shapeId)
  })

  /**
   * 被控端**当前采集的那块屏幕**的像素尺寸。
   *
   * 光标坐标是**被控端屏幕像素** —— 画面可能是缩放过的，要靠它换算。
   */
  const hostSize = computed(() => {
    const monitors = current.value?.monitors
    if (!monitors || monitors.length === 0) {
      return { width: 0, height: 0 }
    }
    const requested = lastInput?.monitor ?? 0
    const index = Math.min(Math.max(requested, 0), monitors.length - 1)
    const monitor = monitors[index]
    return { width: monitor?.w ?? 0, height: monitor?.h ?? 0 }
  })

  /**
   * 开一个会话。
   *
   * `onFrame` 收到一帧的字节（`[u64 pts][u8 flags][码流]`）。
   */
  async function open(
    input: RemoteDesktopOpenInput,
    onFrame?: (bytes: Uint8Array) => void,
  ): Promise<RemoteDesktopSession | null> {
    // **平台不支持就不开**（界面也会据此隐藏入口，这里再挡一道）。
    if (!supported.value || !bridge.remoteDesktopOpen) {
      error.value = '当前平台不支持远程桌面'
      return null
    }
    opening.value = true
    error.value = ''
    ended.value = null
    lastInput = input
    lastOnFrame = onFrame
    try {
      const session = await bridge.remoteDesktopOpen(input, onFrame)
      current.value = session
      receivedFrames.value = 0
      droppedFrames.value = 0
      inputBlocked.value = false
      // 新会话：隐私状态从头算（等被控端报）。
      privacyOn.value = false
      // 被控端的输入状态（锁屏 / 提权窗口）走独立事件。
      unlistenInput = (await bridge.onRemoteInput?.((blocked) => {
        inputBlocked.value = blocked
      })) ?? null
      unlistenState = (await bridge.onRemoteState?.((state) => {
        secureState.value = state
        if (state !== 0) {
          inputBlocked.value = false
        }
      })) ?? null
      // 隐私模式：开了就盖住画面（真实画面已经不出网了）。
      unlistenPrivacy = (await bridge.onRemotePrivacy?.((enabled) => {
        privacyOn.value = enabled
      })) ?? null
      unlistenDisplay = (await bridge.onRemoteDisplay?.((info) => {
        // 被控端回报的实际生效值 —— 工具栏显示的是这个。
        if (current.value) {
          current.value = { ...current.value, ...info }
        }
      })) ?? null
      unlistenDisplayModes = (await bridge.onRemoteDisplayModes?.((modes) => {
        displayModes.value = modes
      })) ?? null
      unlistenClosed = (await bridge.onRemoteClosed?.((reason) => {
        // 自己关的不算（`close()` 已经把 `current` 清掉了）。
        if (current.value) {
          ended.value = reason
        }
      })) ?? null
      // 光标独立通道：没收到就说明对端把光标烤在画面里。
      unlistenCursor = (await bridge.onRemoteCursor?.((state) => {
        cursorState.value = state
      })) ?? null
      unlistenCursorShape = (await bridge.onRemoteCursorShape?.((shape) => {
        cursorShapes.put(shape)
        shapeVersion.value += 1
      })) ?? null
      unlistenLatency = (await bridge.onRemoteLatency?.((rttMs) => {
        latencyMs.value = rttMs
      })) ?? null
      // **会话统计轮询**（会话信息面板那一组数字）。
      //
      // **为什么轮询而不是订阅**：守护进程那边是**会话视图**里的字段，
      // 它本来就只在被拉取时更新（没有事件源）。
      startStatsPolling()
      return session
    } catch (err) {
      error.value = errorMessageOf(err) ?? '开会话失败'
      return null
    } finally {
      opening.value = false
    }
  }

  /** 关掉会话。 */
  async function close(): Promise<void> {
    const session = current.value
    current.value = null
    stopStatsPolling()
    unlistenInput?.()
    unlistenInput = null
    unlistenState?.()
    unlistenState = null
    unlistenPrivacy?.()
    unlistenPrivacy = null
    unlistenDisplay?.()
    unlistenDisplay = null
    unlistenDisplayModes?.()
    unlistenDisplayModes = null
    unlistenClosed?.()
    unlistenClosed = null
    unlistenCursor?.()
    unlistenCursor = null
    unlistenCursorShape?.()
    unlistenCursorShape = null
    unlistenLatency?.()
    unlistenLatency = null
    cursorState.value = null
    stats.value = null
    cursorShapes.clear()
    shapeVersion.value += 1
    latencyMs.value = 0
    displayModes.value = []
    inputBlocked.value = false
    secureState.value = 0
    privacyOn.value = false
    ended.value = null
    lastInput = null
    lastOnFrame = undefined
    if (!session || !bridge.remoteDesktopClose) {
      return
    }
    try {
      await bridge.remoteDesktopClose(session.session_id)
    } catch {
      // 关不掉也要把界面恢复（会话已经作废了）。
    }
  }

  /**
   * 断线重连：用上一次的参数再开一次（会话被对方结束 / 帧流断了之后）。
   *
   * 上一轮的订阅都还挂着，先摘掉 —— 上一轮的会话已经不存在了。
   */
  async function reopen(): Promise<RemoteDesktopSession | null> {
    const input = lastInput
    if (!input) {
      return null
    }
    current.value = null
    unlistenInput?.()
    unlistenInput = null
    unlistenState?.()
    unlistenState = null
    unlistenPrivacy?.()
    unlistenPrivacy = null
    unlistenDisplay?.()
    unlistenDisplay = null
    unlistenDisplayModes?.()
    unlistenDisplayModes = null
    unlistenClosed?.()
    unlistenClosed = null
    unlistenCursor?.()
    unlistenCursor = null
    unlistenCursorShape?.()
    unlistenCursorShape = null
    unlistenLatency?.()
    unlistenLatency = null
    stopStatsPolling()
    return open(input, lastOnFrame)
  }

  /**
   * 拉一次会话统计（守护进程的 `desktop_status`）。
   *
   * **拉不到不算错**（会话刚开时可能还没数据）——
   * 面板少几个数字比报错好。
   */
  async function refreshStats(): Promise<void> {
    const session = current.value
    if (!session || !bridge.remoteDesktopStatus) {
      return
    }
    try {
      const status = await bridge.remoteDesktopStatus()
      const view = status.sessions.find((item) => item.session_id === session.session_id)
      if (!view) {
        return
      }
      stats.value = {
        fps: view.fps_actual ?? null,
        bitrateKbps: view.bitrate_kbps_actual ?? null,
        lossPercent: view.loss_percent ?? null,
        frameDelayMs: view.frame_delay_ms ?? null,
        host: view.host_stats ?? null,
      }
    } catch {
      // 忽略（拉不到就保持旧值）。
    }
  }

  /** 开始轮询会话统计（每秒一次）。 */
  function startStatsPolling(): void {
    stopStatsPolling()
    void refreshStats()
    statsTimer = setInterval(() => {
      void refreshStats()
    }, 1000)
  }

  /** 停止轮询会话统计。 */
  function stopStatsPolling(): void {
    if (statsTimer !== null) {
      clearInterval(statsTimer)
      statsTimer = null
    }
  }

  /** 送一批输入事件。 */
  async function sendInput(events: RemoteInputEvent[]): Promise<void> {
    const session = current.value
    if (!session || !bridge.remoteDesktopInput || events.length === 0) {
      return
    }
    try {
      await bridge.remoteDesktopInput(session.session_id, events)
    } catch (err) {
      // 会话已经结束了就不报了（关闭时总有一两个在途的事件）。
      if (!current.value) {
        return
      }
      // **输入失败不打断画面**，但要让用户看到（而不是 [object Object]）。
      error.value = errorMessageOf(err) ?? '发送输入失败'
    }
  }

  /** 请求一个关键帧。 */
  async function requestKeyframe(): Promise<void> {
    const session = current.value
    if (!session || !bridge.remoteDesktopKeyframe) {
      return
    }
    try {
      await bridge.remoteDesktopKeyframe(session.session_id)
    } catch {
      // 忽略（下一帧也会是关键帧）。
    }
  }

  /** **改分辨率 / 帧率 / 码率**（会话中切换）。 */
  async function setDisplay(input: RemoteDesktopSetDisplayInput): Promise<void> {
    const session = current.value
    if (!session || !bridge.remoteDesktopSetDisplay) {
      return
    }
    // 记住最新参数：断线重连时用最后一组尺寸 / 帧率重开，不会退回旧值。
    if (lastInput) {
      lastInput = {
        ...lastInput,
        scale_mode: input.scale_mode,
        max_fps: input.fps,
        viewer_w: input.w,
        viewer_h: input.h,
      }
    }
    try {
      await bridge.remoteDesktopSetDisplay(session.session_id, input)
    } catch (err) {
      error.value = errorMessageOf(err) ?? '改显示参数失败'
    }
  }

  /** **改被控端显示器的真实显示模式**（或恢复原状）。 */
  async function setDisplayMode(mode: {
    w: number
    h: number
    fps: number
    restore: boolean
  }): Promise<void> {
    const session = current.value
    if (!session || !bridge.remoteDesktopSetDisplayMode) {
      return
    }
    try {
      await bridge.remoteDesktopSetDisplayMode(session.session_id, mode)
    } catch (err) {
      error.value = errorMessageOf(err) ?? '改显示模式失败'
    }
  }

  /**
   * 发起一次延迟探测（被控端回 pong，守护进程算出往返延迟）。
   *
   * 对端不支持就当没发生（不回错误）。
   */
  async function ping(): Promise<void> {
    const session = current.value
    if (!session || !bridge.remoteDesktopPing) {
      return
    }
    try {
      await bridge.remoteDesktopPing(session.session_id)
    } catch {
      // 忽略（对端不支持延迟探测）。
    }
  }

  /** 上报反馈。 */
  async function sendFeedback(feedback: RemoteFeedback): Promise<void> {
    const session = current.value
    if (!session || !bridge.remoteDesktopFeedback) {
      return
    }
    try {
      // **协议里的耗时是整数毫秒**（`u32`）——
      // 界面量到的是小数（`performance.now()` 的差），
      // 不取整的话守护进程会拒掉整条反馈（422），
      // 拥塞信号就送不到被控端（自适应也就没了依据）。
      await bridge.remoteDesktopFeedback(session.session_id, {
        ...feedback,
        recv_frames: Math.round(feedback.recv_frames),
        lost_frames: Math.round(feedback.lost_frames),
        dec_ms: Math.round(feedback.dec_ms),
        queue_ms: Math.round(feedback.queue_ms),
      })
    } catch {
      // 忽略（反馈丢了不影响画面）。
    }
  }

  return {
    current,
    opening,
    error,
    receivedFrames,
    droppedFrames,
    inputBlocked,
    secureState,
    privacyOn,
    displayModes,
    cursorState,
    cursorShape,
    hostSize,
    latencyMs,
    stats,
    supported,
    canHost,
    open,
    close,
    reopen,
    ended,
    sendInput,
    requestKeyframe,
    setDisplay,
    setDisplayMode,
    sendFeedback,
    ping,
  }
})

/** store 实例类型。 */
export type RemoteStore = ReturnType<typeof useRemoteStore>
