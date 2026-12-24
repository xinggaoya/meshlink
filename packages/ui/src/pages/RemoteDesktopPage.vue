<script setup lang="ts">
/**
 * 串流远程桌面的查看器页。
 *
 * ## 输入采集
 *
 * * 鼠标：`pointermove` / `pointerdown` / `pointerup` / `wheel`；
 * * 键盘：`keydown` / `keyup`（用 `event.code` → 语义键码）；
 *
 * **输入合并**：鼠标移动按帧合并（一拍最多发一条 `move`，取最后的位置）——
 * 60 Hz 的 `pointermove` 每条都跨一次 IPC 会把命令面打爆。
 *
 * **坐标换算**：画布是 letterbox 显示的，事件坐标要换算回**被控屏幕**的分辨率
 * （握手给的实际分辨率，不是猜的）。
 *
 * **失焦补发**：窗口失焦时把所有按下的键补发 `up` ——
 * 否则被控端会「卡住一个修饰键」。
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'

import AppShell from '../components/AppShell.vue'
import RemoteInfo from '../components/RemoteInfo.vue'
import RemoteSettings from '../components/RemoteSettings.vue'
import RemoteToolbar from '../components/RemoteToolbar.vue'
import RemoteUnlock from '../components/RemoteUnlock.vue'
import RemoteVideo from '../components/RemoteVideo.vue'
import { AdaptController, BITRATE_LADDER, SCALE_LADDER, type AdaptAction } from '../api/adapt'
import { fromBrowserCode, VK_ALT, VK_CTRL } from '../api/keys'
import { analyzeQuality, type QualityReport } from '../api/quality'
import {
  SCALE_PRESETS,
  ScaleHysteresis,
  snapToPreset,
  type FitMode,
  type RemoteScale,
  type ScalePreset,
} from '../api/scale'
import type { MonitorInfo, RemoteInputEvent } from '../api/types'
import { useMeshStore } from '../stores/mesh'
import { useRemoteStore } from '../stores/remote'

const route = useRoute()
const router = useRouter()
const mesh = useMeshStore()
const remote = useRemoteStore()

/** 舞台元素（坐标换算要用它的矩形）。 */
const stage = ref<HTMLElement | null>(null)
/**
 * 本地预测的光标位置（画面像素）。
 *
 * **不等网络**：本地鼠标一动就画上去，远端状态只做微调校正。
 */
const cursorLocal = ref<{ x: number; y: number } | null>(null)
/** 视频组件。 */
const video = ref<InstanceType<typeof RemoteVideo> | null>(null)
/** 正在断开。 */
const closing = ref(false)
/** 当前按下的键（失焦时补发 up）。 */
const pressedKeys = new Set<number>()
/** 选中的显示器（`null` = 被控端主屏）。 */
const monitor = ref<number | null>(null)
/**
 * 远端分辨率策略。
 *
 * - `viewer`：跟随主控窗口（尺寸吸附到标准档位）；
 * - `host`：跟随被控端屏幕；
 * - `preset`：用选中的预设档位。
 *
 * **分辨率是「远端编码尺寸」** —— 与本地画布怎么显示是两件事。
 */
const remoteScale = ref<RemoteScale>('viewer')
/** 本地显示适配（纯 CSS，不动编码器，零延迟）。 */
const fitMode = ref<FitMode>('fit')
/** 预设档位索引（`remoteScale = preset` 时用）。 */
const presetIndex = ref(1)
/** 档位迟滞判定（升档快、降档慢，避免反复重建编码器）。 */
const scaleHysteresis = new ScaleHysteresis({ riseMs: 300, fallMs: 1000 })
/** 当前吸附到的档位（`viewer` 策略下发给被控端的尺寸）。 */
const viewerPreset = ref<ScalePreset | null>(null)
/** 上次下发给被控端的分辨率策略（策略变了必须强制下发）。 */
let lastSentScaleMode = ''
/** 目标帧率。 */
const targetFps = ref(30)
/**
 * 选中的码率档位（千比特每秒；`0` = 自动）。
 *
 * **自动 = 0**：被控端按分辨率与帧率自己算（见 `applyDisplay`）。
 */
const targetBitrate = ref(0)
/** 被控端支持的最高帧率。 */
const maxFps = ref<number | null>(null)
/** 实际用的编码器。 */
const encoder = ref<string | null>(null)
/** 主控窗口的尺寸（本地纯 CSS 用；发给被控端的是吸附后的档位）。 */
let viewerSize = { w: 0, h: 0 }
/** 舞台尺寸的观察者。 */
let followObserver: ResizeObserver | null = null
/** 鼠标位置（待发；合并用）。 */
let pendingMove: { x: number; y: number } | null = null
/** 鼠标按键状态（离开舞台时补发 up）。 */
let pressedButtons = new Set<number>()
/** 待发的滚轮位移（一个时间窗里的多次滚轮累加起来再发）。 */
let pendingWheel = { dx: 0, dy: 0 }
/** 滚轮合并的定时器。 */
let wheelTimer: ReturnType<typeof setTimeout> | null = null
/** 押着还没发的修饰键（等下一个键确认不是页面自己的快捷键）。 */
let pendingModifiers: number[] = []
/** 每拍的定时器。 */
let flushTimer: ReturnType<typeof setTimeout> | null = null
/** 反馈上报的定时器。 */
let feedbackTimer: ReturnType<typeof setInterval> | null = null
/** 上次上报的累计接收数（算增量）。 */
let lastRecv = 0
/** 上次上报的累计丢帧数（算增量）。 */
let lastLost = 0
/** 上次上报的时刻（算窗口时长）。 */
let lastFeedbackAt = 0
/** 质量统计与归因（给状态条显示）。 */
const quality = ref<QualityReport | null>(null)
/**
 * 上次发给被控端的码率（用来判断「码率变了没」）。
 *
 * `-1` = 还没发过（**新会话的初始值**）：它跟任何档位都不相等，
 * 所以第一次下发不会被「码率没变」的短路吃掉。
 */
const BITRATE_NOT_SENT = -1
let lastSentBitrate = BITRATE_NOT_SENT

/**
 * 主控窗口能请求的最大编码尺寸：到 4K 为止。
 *
 * 被控端还会按软 / 硬编各自的安全上限再夹一次（软编 1080p30、硬编 4K，
 * 4K 档帧率封顶 30），并把**实际生效值**回给工具栏显示。
 */
const VIEWER_MAX_W = 3840
const VIEWER_MAX_H = 2160

/** 首帧看门狗：每隔这么久没画面就要一次关键帧。 */
const FIRST_FRAME_RETRY_MS = 3000
/**
 * 一拍的时长（毫秒）：鼠标移动与滚轮合并都用它。
 *
 * **16ms = 60fps 一帧** —— 与画面刷新同频，攒一拍发一次。
 */
const INPUT_MERGE_MS = 16
/** 要几次关键帧还没画面就停手、显示可重试的提示。 */
const FIRST_FRAME_RETRIES = 3

/** 把窗口尺寸夹到安全范围（偶数宽高）。 */
function clampViewerSize(width: number, height: number): { w: number; h: number } {
  if (width <= 0 || height <= 0) {
    return { w: 0, h: 0 }
  }
  const scale = Math.min(1, VIEWER_MAX_W / width, VIEWER_MAX_H / height)
  return {
    w: Math.max(2, Math.round(width * scale) & ~1),
    h: Math.max(2, Math.round(height * scale) & ~1),
  }
}

/** 按当前舞台（含高分屏物理像素）算一个安全的编码尺寸。 */
function measureViewerSize(): { w: number; h: number } {
  const element = stage.value
  const rect = element?.getBoundingClientRect()
  const ratio = window.devicePixelRatio || 1
  const width = Math.round((rect?.width ?? window.innerWidth) * ratio)
  const height = Math.round((rect?.height ?? window.innerHeight) * ratio)
  return clampViewerSize(width, height)
}

/** 对端设备。 */
const device = computed(() =>
  mesh.devices.find((item) => item.id === route.params.id),
)

/** 对端名字。 */
const peerName = computed(() => device.value?.alias || device.value?.vip || '远程设备')

/** 链路状态。 */
const path = computed(() => device.value?.path ?? null)

/** 握手拿到的显示器列表。 */
const monitors = computed<MonitorInfo[]>(() => remote.current?.monitors ?? [])

/**
 * 把当前的显示参数发给被控端。
 *
 * **尺寸跟着策略走**：
 * - `viewer`：主控窗口吸附到的档位；
 * - `host`：被控端当前生效的尺寸；
 * - `preset`：选中的预设档位。
 *
 * **码率**：`0` = 自动（被控端按分辨率与帧率算）；选了档位就发那个值。
 */
async function applyDisplay(force = false): Promise<void> {
  if (!remote.current) {
    return
  }
  const current = remote.current
  const preset = SCALE_PRESETS[presetIndex.value]
  const size =
    remoteScale.value === 'viewer'
      ? { w: viewerPreset.value?.w ?? 0, h: viewerPreset.value?.h ?? 0 }
      : remoteScale.value === 'preset'
        ? { w: preset?.w ?? 0, h: preset?.h ?? 0 }
        : { w: current.w ?? 0, h: current.h ?? 0 }
  // **尺寸没变就不发**：每次 SetDisplay 都会让被控端重建编码器，
  // 白重建一次就可能掉几秒画面。
  //
  // **码率变了要发**：改码率不改变尺寸，上面那条短路会把它吃掉。
  // 比的是「上次发出去的码率」—— 不是被控端回报的实际值
  // （它会按自己的上限夹下来，两者对不上是正常的）。
  //
  // **策略变了要发**：两个方向的生效尺寸可能恰好相等，
  // 不强制下发的话「跟随被控端 ↔ 跟随主控」点了没反应。
  const scaleModeChanged = remoteScale.value !== lastSentScaleMode
  if (
    !force &&
    !scaleModeChanged &&
    size.w > 0 &&
    size.h > 0 &&
    size.w === current.w &&
    size.h === current.h &&
    targetFps.value === current.fps &&
    targetBitrate.value === lastSentBitrate
  ) {
    return
  }
  lastSentScaleMode = remoteScale.value
  lastSentBitrate = targetBitrate.value
  await remote.setDisplay({
    scale_mode: remoteScale.value,
    w: size.w,
    h: size.h,
    fps: targetFps.value,
    bitrate_kbps: targetBitrate.value,
  })
}

/**
 * 切换码率档位。
 *
 * **用户手动选了档位 → 关掉自动降质**（用户的选择优先）。
 */
async function onBitrate(kbps: number): Promise<void> {
  targetBitrate.value = kbps
  if (kbps > 0) {
    // **用户手动选了 → 关掉自动降质并恢复原状**（用户的选择优先）。
    adaptEnabled.value = false
    adaptController.setManualBitrate(kbps)
    resetAdaptOrigin()
  } else {
    // 选「自动」→ 回到自动模式。
    adaptEnabled.value = true
    adaptController.clearManualBitrate()
  }
  await applyDisplay(true)
}

/** 切换分辨率策略。 */
async function onScaleMode(mode: RemoteScale): Promise<void> {
  remoteScale.value = mode
  await applyDisplay(true)
}

/**
 * 一键互换分辨率策略（跟随被控端 ↔ 跟随主控）。
 *
 * **切换时必须强制下发一次** —— 两个方向的生效尺寸可能恰好相等，
 * `applyDisplay()` 的短路逻辑会把它吃掉，用户点了没反应。
 */
async function onSwapScale(): Promise<void> {
  remoteScale.value = remoteScale.value === 'host' ? 'viewer' : 'host'
  await applyDisplay(true)
}

/** 切到某个预设档位。 */
async function onPreset(index: number): Promise<void> {
  // **用户手动选档位 → 恢复自适应改过的东西**（用户的选择优先）。
  resetAdaptOrigin()
  presetIndex.value = index
  remoteScale.value = 'preset'
  await applyDisplay(true)
}

/** 切换本地显示适配（纯 CSS，零延迟）。 */
function onFitMode(mode: FitMode): void {
  fitMode.value = mode
}

/** 切换帧率。 */
async function onTargetFps(fps: number): Promise<void> {
  const cap = maxFps.value ?? fps
  targetFps.value = Math.min(fps, cap)
  await applyDisplay()
}

/** 改被控端显示器的真实显示模式。 */
async function onDisplayMode(mode: { w: number; h: number; fps: number }): Promise<void> {
  await remote.setDisplayMode({ ...mode, restore: false })
}

/** 恢复被控端的原显示模式。 */
async function restoreDisplayMode(): Promise<void> {
  await remote.setDisplayMode({ w: 0, h: 0, fps: 0, restore: true })
}

/** 正在开会话 / 握手中。 */
const connecting = computed(() => remote.opening || (!!remote.current && !firstFrame))

/** 第一帧是否已经出来。 */
const firstFrame = ref(false)
/** 首帧看门狗：等了几次还没画面。 */
const frameWaitAttempts = ref(0)
/** 已经放弃等待（给用户一个重试入口，而不是一直黑着）。 */
const stalled = ref(false)
/** 首帧看门狗的定时器。 */
let firstFrameTimer: ReturnType<typeof setInterval> | null = null
/** 正在自动重连（会话被对方结束 / 帧流断了）。 */
const reconnecting = ref(false)
/** 重连的等待定时器。 */
let reconnectTimer: ReturnType<typeof setTimeout> | null = null
/** 最多重连几次、每次隔多久（被控端崩溃后守护进程约 2~5 秒把它拉回来）。 */
const RECONNECT_ATTEMPTS = 6
const RECONNECT_DELAY_MS = 2000

onMounted(async () => {
  const peer = String(route.params.id ?? '')
  if (!peer) {
    await router.replace('/devices')
    return
  }
  // **快捷键走捕获阶段** —— 输入捕获会 `preventDefault()` 掉能映射的键，
  // 快捷键要是排在它后面就永远触发不了。
  window.addEventListener('keydown', onGlobalKeyDown, true)
  window.addEventListener('pointermove', onPointerMoveGlobal)
  document.addEventListener('fullscreenchange', onPointerMoveGlobal)
  await openSession(peer)
})

onBeforeUnmount(async () => {
  detachInputs()
  stopFirstFrameWatch()
  if (reconnectTimer) {
    clearTimeout(reconnectTimer)
    reconnectTimer = null
  }
  followObserver?.disconnect()
  followObserver = null
  if (idleTimer !== null) {
    clearTimeout(idleTimer)
    idleTimer = null
  }
  window.removeEventListener('keydown', onGlobalKeyDown, true)
  window.removeEventListener('pointermove', onPointerMoveGlobal)
  document.removeEventListener('fullscreenchange', onPointerMoveGlobal)
  await remote.close()
})

/**
 * 把握手结果应用到工具栏 / 下一次请求。
 *
 * **帧率不会因为握手值变大而调高**：默认就是 30，60 要用户自己选。
 * 被控端协商不到 60 时（软编）把目标压回实际值。
 */
function applySession(session: {
  fps?: number
  max_fps?: number
  encoder?: string
}): void {
  maxFps.value = session.max_fps ?? null
  encoder.value = session.encoder ?? null
  const cap = session.fps ?? session.max_fps ?? 30
  targetFps.value = Math.max(1, Math.min(targetFps.value || 30, cap))
}

/** 开会话（首次进入与切换显示器 / 重试都走这里）。 */
async function openSession(peer: string): Promise<void> {
  firstFrame.value = false
  stalled.value = false
  stopFirstFrameWatch()
  video.value?.reset()
  // 重试 / 切显示器时重新量一次（窗口可能已经变了）。
  viewerSize = measureViewerSize()
  // **初始档位直接钉死**（不等迟滞）：迟滞是给「拖窗口时跨档」用的，
  // 进会话时的第一档必须立刻生效。
  viewerPreset.value = snapToPreset(viewerSize.w, viewerSize.h)
  scaleHysteresis.reset(viewerPreset.value)
  lastSentScaleMode = ''
  const session = await remote.open(
    {
      peer,
      monitor: monitor.value,
      max_fps: targetFps.value,
      // **码率交给被控端按尺寸算**：给一个固定 8 Mbps 会把 1440p 窗口
      // 夹回 1080p，握手后还得再改一次分辨率。
      bitrate_kbps: 0,
      scale_mode: remoteScale.value,
      // **握手就按档位给尺寸**（不是窗口的原始像素）——
      // 被控端会等比缩放到自己的屏幕里，档位尺寸才落得到标准分辨率上。
      viewer_w: viewerPreset.value?.w ?? viewerSize.w,
      viewer_h: viewerPreset.value?.h ?? viewerSize.h,
      prefer_hw: true,
    },
    (bytes) => {
      remote.receivedFrames += 1
      video.value?.receive(bytes)
    },
  )
  if (!session) {
    return
  }
  applySession(session)
  // **会话建好后要把用户选的码率档位补上**：握手永远是「自动」
  //（按尺寸与帧率算），档位是单独下发的 —— 换会话 / 重连后同理。
  lastSentBitrate = BITRATE_NOT_SENT
  if (targetBitrate.value > 0) {
    await applyDisplay()
  }
  attachInputs()
  startFeedbackLoop()
  startPingLoop()
  watchFollowSize()
  startFirstFrameWatch()
}

/** 首帧看门狗：定时要关键帧；几次都要不到就停手并显示重试。 */
function startFirstFrameWatch(): void {
  stopFirstFrameWatch()
  firstFrameTimer = setInterval(() => {
    if (firstFrame.value || !remote.current || closing.value) {
      stopFirstFrameWatch()
      return
    }
    frameWaitAttempts.value += 1
    if (frameWaitAttempts.value > FIRST_FRAME_RETRIES) {
      stopFirstFrameWatch()
      stalled.value = true
      return
    }
    void remote.requestKeyframe()
  }, FIRST_FRAME_RETRY_MS)
}

/** 停掉首帧看门狗。 */
function stopFirstFrameWatch(): void {
  if (firstFrameTimer !== null) {
    clearInterval(firstFrameTimer)
    firstFrameTimer = null
  }
  frameWaitAttempts.value = 0
}

/** 画面一直没来：关掉会话重开一次（相当于重新握手 + 重新要关键帧）。 */
async function retrySession(): Promise<void> {
  const peer = String(route.params.id ?? '')
  stalled.value = false
  await remote.close()
  await openSession(peer)
}

/**
 * `viewer` 策略下盯着画布尺寸。
 *
 * **只做两件事**：
 * 1. 更新本地画布尺寸（纯 CSS，零延迟）；
 * 2. 把窗口尺寸**吸附到最近的标准档**，跨档才下发（迟滞保护）。
 *
 * **不再每次尺寸变化都下发 SetDisplay** —— 那样会反复重建编码器，
 * 拖一次窗口黑几次。
 */
function watchFollowSize(): void {
  const element = stage.value
  if (!element || typeof ResizeObserver === 'undefined') {
    return
  }
  followObserver?.disconnect()
  let firstObservation = true
  const observer = new ResizeObserver(() => {
    if (remoteScale.value !== 'viewer' || !remote.current) {
      return
    }
    if (firstObservation) {
      firstObservation = false
      return
    }
    const size = measureViewerSize()
    if (size.w < 320 || size.h < 240) {
      return
    }
    // **本地尺寸立刻更新**（纯 CSS，零延迟）。
    viewerSize = size
    // **档位吸附 + 迟滞**：跨档才下发。
    const target = snapToPreset(size.w, size.h)
    const switched = scaleHysteresis.update(target)
    if (!switched) {
      return
    }
    viewerPreset.value = switched
    void applyDisplay()
  })
  observer.observe(element)
  followObserver = observer
}

// 会话被对方结束 / 帧流断了（不是自己断的）：自动重连。
// 典型场景是被控端的桌面端崩了 —— 守护进程几秒内会把它拉回来，重连就能接上。
watch(
  () => remote.ended,
  async (reason) => {
    if (reason === null || closing.value) {
      return
    }
    await reconnectLoop()
  },
)

async function reconnectLoop(): Promise<void> {
  if (reconnecting.value) {
    return
  }
  reconnecting.value = true
  firstFrame.value = false
  stalled.value = false
  stopFirstFrameWatch()
  video.value?.reset()
  for (let attempt = 1; attempt <= RECONNECT_ATTEMPTS; attempt++) {
    await new Promise<void>((resolve) => {
      reconnectTimer = setTimeout(resolve, RECONNECT_DELAY_MS)
    })
    reconnectTimer = null
    if (closing.value) {
      return
    }
    const session = await remote.reopen()
    if (session) {
      applySession(session)
      // 重连后同样要把码率档位补上（新会话的握手还是「自动」）。
      lastSentBitrate = BITRATE_NOT_SENT
      if (targetBitrate.value > 0) {
        await applyDisplay()
      }
      remote.error = ''
      reconnecting.value = false
      startFirstFrameWatch()
      return
    }
  }
  reconnecting.value = false
  remote.error = '连接已断开'
}

/** 切换显示器：关掉当前会话、带着 monitor 重新开。 */
async function switchMonitor(): Promise<void> {
  const peer = String(route.params.id ?? '')
  await remote.close()
  await openSession(peer)
}

watch(monitor, () => {
  if (remote.current) {
    void switchMonitor()
  }
})

/** 挂输入监听。 */
function attachInputs(): void {
  window.addEventListener('keydown', onKeyDown)
  window.addEventListener('keyup', onKeyUp)
  window.addEventListener('blur', onBlur)
}

/** 摘输入监听 + 停定时器。 */
function detachInputs(): void {
  window.removeEventListener('keydown', onKeyDown)
  window.removeEventListener('keyup', onKeyUp)
  window.removeEventListener('blur', onBlur)
  stopPingLoop()
  if (flushTimer !== null) {
    clearTimeout(flushTimer)
    flushTimer = null
  }
  if (wheelTimer !== null) {
    clearTimeout(wheelTimer)
    wheelTimer = null
  }
  pendingModifiers = []
  if (feedbackTimer !== null) {
    clearInterval(feedbackTimer)
    feedbackTimer = null
  }
}

/**
 * 画布显示区 → 被控屏幕坐标。
 *
 * **用画面元素自己的矩形**（不是舞台的）：全屏 / 窗口缩放时舞台与画面的 letterbox
 * 关系会变，拿舞台矩形再自己算居中容易偏（真机踩过：全屏后点击不准）。
 * 画面元素的矩形就是它真正绘制的位置，直接按比例映射。
 */
function toRemotePoint(event: PointerEvent): { x: number; y: number } {
  const element = video.value?.element() ?? stage.value
  // 画面的像素尺寸：优先解码帧的实际尺寸，其次握手给的。
  const size =
    video.value?.videoSize() ?? {
      width: remote.current?.w ?? 0,
      height: remote.current?.h ?? 0,
    }
  const width = size.width
  const height = size.height
  if (!element || width <= 0 || height <= 0) {
    return { x: 0, y: 0 }
  }
  const rect = element.getBoundingClientRect()
  if (rect.width <= 0 || rect.height <= 0) {
    return { x: 0, y: 0 }
  }
  // 画面是等比缩放的：横纵比例一样，但为了防 subpixel 误差各算各的。
  const x = ((event.clientX - rect.left) / rect.width) * width
  const y = ((event.clientY - rect.top) / rect.height) * height
  return {
    x: Math.max(0, Math.min(width - 1, Math.floor(x))),
    y: Math.max(0, Math.min(height - 1, Math.floor(y))),
  }
}

/** 鼠标移动：合并到下一拍。 */
function onPointerMove(event: PointerEvent): void {
  const point = toRemotePoint(event)
  // 本地预测：不等网络就把光标画上去（体感延迟 0）。
  cursorLocal.value = point
  pendingMove = point
  if (flushTimer === null) {
    // 16ms 一拍：与 60fps 对齐，一拍只发最后的位置。
    flushTimer = setTimeout(flushInputs, INPUT_MERGE_MS)
  }
}

/** 把这一拍攒的输入发出去。 */
function flushInputs(): void {
  flushTimer = null
  if (pendingMove) {
    void remote.sendInput([{ kind: 'move', x: pendingMove.x, y: pendingMove.y }])
    pendingMove = null
  }
}

/** 鼠标按键。 */
function onPointerDown(event: PointerEvent): void {
  const point = toRemotePoint(event)
  const button = event.button === 1 ? 1 : event.button === 2 ? 2 : 0
  pressedButtons.add(button)
  void remote.sendInput([
    { kind: 'move', x: point.x, y: point.y },
    { kind: 'button', button, down: true },
  ])
}

/** 鼠标抬起。 */
function onPointerUp(event: PointerEvent): void {
  const button = event.button === 1 ? 1 : event.button === 2 ? 2 : 0
  pressedButtons.delete(button)
  void remote.sendInput([{ kind: 'button', button, down: false }])
}

/** 鼠标离开舞台：把按着的键补发 up。 */
function onPointerLeave(): void {
  if (pressedButtons.size === 0) {
    return
  }
  const events: RemoteInputEvent[] = [...pressedButtons].map((button) => ({
    kind: 'button',
    button,
    down: false,
  }))
  pressedButtons.clear()
  void remote.sendInput(events)
}

/**
 * 滚轮。
 *
 * **为什么要合并**：触控板 / 滚轮高速滚动时每秒能打上百个事件，
 * 每条都跨一次 IPC 会把命令面打爆、放大延迟。
 * 一个时间窗（16ms，与鼠标移动的一拍一致）里的位移累加起来只发一条。
 */
function onWheel(event: WheelEvent): void {
  event.preventDefault()
  pendingWheel.dx += Math.round(event.deltaX)
  pendingWheel.dy += Math.round(event.deltaY)
  if (wheelTimer === null) {
    wheelTimer = setTimeout(flushWheel, INPUT_MERGE_MS)
  }
}

/** 把这个时间窗攒的滚轮位移发出去。 */
function flushWheel(): void {
  wheelTimer = null
  const { dx, dy } = pendingWheel
  if (dx === 0 && dy === 0) {
    return
  }
  pendingWheel = { dx: 0, dy: 0 }
  void remote.sendInput([{ kind: 'wheel', dx, dy }])
}

/** 判断键盘事件是否来自表单输入控件（密码框 / 下拉框），避免与远端画面按键冲突。 */
function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) {
    return false
  }
  const tag = target.tagName
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target.isContentEditable
}

/**
 * 页面自己消费的快捷键（`Ctrl+Alt` + 键）。
 *
 * **这张表是「页面消费」的唯一真相**：全局快捷键处理器与输入转发过滤
 * 都读它 —— 两边各写一份的话，改了一处忘了另一处，
 * 快捷键就会又漏到远端（远端弹出菜单、触发它自己的快捷键）。
 *
 * **裸数字键不在里面**：预设档位那组快捷键要带着 `Ctrl+Alt` 才算，
 * 裸数字键照常转发给远端（用户要在远端输入数字）。
 */
const CONSUMED_SHORTCUT_KEYS = new Set([
  'f',
  'd',
  'm',
  's',
  'k',
  'h',
  '1',
  '2',
  '3',
  '4',
  '5',
  '6',
])

/**
 * 这个组合是不是「页面自己消费掉的快捷键」。
 *
 * **必须带 `Ctrl+Alt` 才算** —— 否则裸数字键、裸字母键都要转发给远端。
 */
function isConsumedShortcut(event: KeyboardEvent): boolean {
  if (!event.ctrlKey || !event.altKey) {
    return false
  }
  return CONSUMED_SHORTCUT_KEYS.has(event.key.toLowerCase())
}

/** 把押着的修饰键发出去（确认后面跟的不是页面自己的快捷键）。 */
function flushPendingModifiers(): void {
  if (pendingModifiers.length === 0) {
    return
  }
  const events: RemoteInputEvent[] = pendingModifiers.map((vk) => ({
    kind: 'key',
    vk,
    down: true,
  }))
  for (const vk of pendingModifiers) {
    pressedKeys.add(vk)
  }
  pendingModifiers = []
  void remote.sendInput(events)
}

/** 键盘按下。 */
function onKeyDown(event: KeyboardEvent): void {
  if (isEditableTarget(event.target)) {
    return
  }
  // **页面自己消费掉的快捷键不转发** —— 连修饰键一起丢掉：
  // 只丢掉最后一个键的话，远端还是会收到 Ctrl / Alt（可能弹出菜单）。
  if (isConsumedShortcut(event)) {
    event.preventDefault()
    pendingModifiers = []
    return
  }
  const vk = fromBrowserCode(event.code)
  if (vk === null) {
    return
  }
  // **在画布上时拦下**（否则会触发浏览器的快捷键）。
  event.preventDefault()
  if (vk === VK_CTRL || vk === VK_ALT) {
    // **修饰键押后不发**：还不知道后面跟的是不是页面自己的快捷键。
    if (!pendingModifiers.includes(vk)) {
      pendingModifiers.push(vk)
    }
    return
  }
  // 普通键：押着的修饰键确认要发了，一并带上。
  flushPendingModifiers()
  pressedKeys.add(vk)
  void remote.sendInput([{ kind: 'key', vk, down: true }])
}

/** 提交密码（发 `Text` 事件 —— Unicode，不依赖被控端的键盘布局）。 */
function submitPassword(value: string): void {
  // 回车也走 `Text`（末尾带 `\r`）—— 避免与修饰键状态冲突。
  void remote.sendInput([{ kind: 'text', text: `${value}\r` }])
}

/** 键盘抬起。 */
function onKeyUp(event: KeyboardEvent): void {
  if (isEditableTarget(event.target)) {
    return
  }
  if (isConsumedShortcut(event)) {
    return
  }
  const vk = fromBrowserCode(event.code)
  if (vk === null) {
    return
  }
  event.preventDefault()
  if (vk === VK_CTRL || vk === VK_ALT) {
    // **押着没发出去的修饰键**：直接丢掉（远端从头到尾没见过它）。
    const index = pendingModifiers.indexOf(vk)
    if (index >= 0) {
      pendingModifiers.splice(index, 1)
      return
    }
  }
  // 只抬起**真的按下去过**的键 —— 没发出去的按下不许补抬起。
  if (!pressedKeys.has(vk)) {
    return
  }
  pressedKeys.delete(vk)
  void remote.sendInput([{ kind: 'key', vk, down: false }])
}

/** 窗口失焦：把按下的键全补发 `up`。 */
function onBlur(): void {
  // 押着没发的修饰键就此作废（远端从头到尾没见过它）。
  pendingModifiers = []
  if (pressedKeys.size === 0) {
    return
  }
  const events: RemoteInputEvent[] = []
  for (const vk of pressedKeys) {
    events.push({ kind: 'key', vk, down: false })
  }
  pressedKeys.clear()
  void remote.sendInput(events)
  onPointerLeave()
}

/** 延迟探测的定时器。 */
let pingTimer: ReturnType<typeof setInterval> | null = null
/** 延迟探测的间隔（毫秒）。 */
const PING_INTERVAL_MS = 2000

/** 每隔一会儿探一次延迟。 */
function startPingLoop(): void {
  stopPingLoop()
  pingTimer = setInterval(() => {
    void remote.ping()
  }, PING_INTERVAL_MS)
}

/** 停掉延迟探测。 */
function stopPingLoop(): void {
  if (pingTimer !== null) {
    clearInterval(pingTimer)
    pingTimer = null
  }
}

/**
 * 每 500ms 上报一次接收情况（驱动被控端调码率），顺便算一段的质量统计。
 *
 * **反馈里的累计值**：`recv_frames` / `lost_frames` 都是累计的，
 * 归因要的是「这一段掉了多少帧」—— 所以先记上一轮的数，算增量。
 */
function startFeedbackLoop(): void {
  if (feedbackTimer !== null) {
    clearInterval(feedbackTimer)
  }
  lastRecv = remote.receivedFrames
  lastLost = video.value?.droppedCount() ?? 0
  lastFeedbackAt = performance.now()
  feedbackTimer = setInterval(() => {
    const recv = remote.receivedFrames
    const lost = video.value?.droppedCount() ?? 0
    const now = performance.now()
    const timing = video.value?.timing() ?? { decMs: 0, queueMs: 0 }
    void remote.sendFeedback({
      recv_frames: recv,
      lost_frames: lost,
      dec_ms: timing.decMs,
      queue_ms: timing.queueMs,
      // **往返延迟**：守护进程测的（这里只是把它带上）。
      rtt_us: Math.round(remote.latencyMs * 1000),
      jitter_us: 0,
    })
    // 这一段的统计与归因（纯函数，见 api/quality.ts）。
    //
    // **帧率用「守护进程统计的实收帧率」，不用界面自己画的帧率** ——
    // 界面的绘制帧率会被**浏览器的后台标签页节流**污染
    // （`requestAnimationFrame` 在后台被降到每秒 1~3 帧），
    // 拿它去判断「被控端跟不上」⇒ **误判** ⇒
    // 白白触发自动降质（画面被降糊，而被控端其实一点问题都没有）。
    //
    // 守护进程那边是**网络侧的真实收帧率**（它数的是收到的帧），
    // 不受浏览器节流影响 ⇒ 归因才准。
    const measuredFps = remote.stats?.fps ?? null
    quality.value = analyzeQuality({
      prev: { recv_frames: lastRecv, lost_frames: lastLost },
      curr: { recv_frames: recv, lost_frames: lost },
      durationMs: now - lastFeedbackAt,
      decMs: timing.decMs,
      queueMs: timing.queueMs,
      targetFps: targetFps.value,
      // **没有实测值就退回界面自己的计数**（守护进程拉不到时的兜底）。
      fpsOverride: measuredFps !== null && measuredFps > 0 ? measuredFps : undefined,
    })
    // **自适应画质**（网络差时自动降质，恢复后升回）。
    recordRtt(remote.latencyMs)
    adaptWarmup += 1
    // **先热身几个窗口** —— 刚进会话时帧率还没稳，
    // 那会儿的「帧率低」是假信号，判了就开始乱降。
    if (adaptEnabled.value && adaptWarmup > ADAPT_WARMUP_WINDOWS) {
      const actualFps = quality.value?.fps ?? 0
      const action = adaptController.update({
        lostFrames: Math.max(0, lost - lastLost),
        queueMs: timing.queueMs,
        decMs: timing.decMs,
        rttMs: currentRttMs.value,
        baselineRttMs: baselineRttMs.value,
        targetFps: targetFps.value,
        // **没测到帧率时按目标算** —— 0 会被当成「帧率掉到零」。
        actualFps: actualFps > 0 ? actualFps : targetFps.value,
      })
      void applyAdaptAction(action)
    }
    lastRecv = recv
    lastLost = lost
    lastFeedbackAt = now
  }, 500)
}

/** 第一帧出来了。 */
function onFirstFrame(): void {
  firstFrame.value = true
  stalled.value = false
  stopFirstFrameWatch()
}

/** 断开并返回。 */
async function disconnect(): Promise<void> {
  closing.value = true
  stopFirstFrameWatch()
  detachInputs()
  await remote.close()
  await router.push(`/devices/${route.params.id}`)
}

/**
 * 全屏。
 *
 * **对整页容器调用**，不是画面区 ——
 * 工具栏、诊断条、错误条都是画面的兄弟节点，
 * 只让画面进全屏会让它们全部消失（用户没法断开连接）。
 */
function toggleFullscreen(): void {
  const element = root.value
  if (!element) {
    return
  }
  if (document.fullscreenElement) {
    void document.exitFullscreen()
  } else {
    void element.requestFullscreen()
  }
}

/** 远程页容器（全屏的目标）。 */
const root = ref<HTMLElement | null>(null)
/** 会话信息面板是否展开。 */
const infoOpen = ref(true)
/** 工具栏是否隐藏（全屏 + 鼠标静止时）。 */
const toolbarHidden = ref(false)
/** 鼠标不动的定时器。 */
let idleTimer: ReturnType<typeof setTimeout> | null = null
/** 鼠标不动的判定时长（毫秒）。 */
const TOOLBAR_IDLE_MS = 3000

/** 自动降质是否开启（用户手动选档位时关掉）。 */
const adaptEnabled = ref(true)
/** 当前是否正在降质（比用户选的档位低）。 */
const adaptActive = ref(false)
/**
 * 自适应控制器。
 *
 * **降档快、升档慢** —— 网络抖动时来回切档会让画面反复重建。
 */
const adaptController = new AdaptController({
  bitrates: BITRATE_LADDER,
  scales: SCALE_LADDER,
  riseWindows: 5,
})
/** 往返延迟基线（毫秒）。 */
const baselineRttMs = ref(0)
/** 最近的往返延迟（毫秒）。 */
const currentRttMs = ref(0)
/**
 * 控制器起始档位的码率（千比特每秒）。
 *
 * **回到这一档就算「恢复原状」** —— 上面的一律当自动码率处理，
 * 不把用户没选过的码率硬塞给被控端。
 */
const ADAPT_BASE_BITRATE = adaptController.currentBitrate()
/** 自适应实际下发的码率（0 = 没降过 / 已恢复自动）。 */
const adaptBitrate = ref(0)
/**
 * 自适应降分辨率前，用户原来的策略与档位（恢复时用）。
 *
 * `null` = 没降过分辨率。
 */
const adaptOrigin = ref<{ scale: RemoteScale; preset: number } | null>(null)
/** 自适应的热身窗口数（刚进会话时不做判定）。 */
const ADAPT_WARMUP_WINDOWS = 4
let adaptWarmup = 0

/** 当前是不是全屏。 */
function isFullscreen(): boolean {
  return !!document.fullscreenElement
}

/**
 * 鼠标移动：显示工具栏，重置静止计时。
 *
 * **只有全屏时才淡出** —— 窗口模式下工具栏是唯一的操作入口。
 */
function onPointerMoveGlobal(): void {
  toolbarHidden.value = false
  if (!isFullscreen()) {
    return
  }
  if (idleTimer !== null) {
    clearTimeout(idleTimer)
  }
  idleTimer = setTimeout(() => {
    toolbarHidden.value = true
  }, TOOLBAR_IDLE_MS)
}

/**
 * 全局快捷键。
 *
 * **必须在输入捕获之前拦截** —— `onKeyDown` 会 `preventDefault()`
 * 掉所有能映射的键，快捷键要是排在它后面就永远触发不了。
 */
function onGlobalKeyDown(event: KeyboardEvent): void {
  if (!event.ctrlKey || !event.altKey) {
    return
  }
  const key = event.key.toLowerCase()
  // **只认表里的键** —— 表与输入转发过滤共用同一份，
  // 改了一处忘了另一处，快捷键就会又漏到远端。
  if (!CONSUMED_SHORTCUT_KEYS.has(key)) {
    return
  }
  event.preventDefault()
  switch (key) {
    case 'f':
      toggleFullscreen()
      return
    case 'd':
      void disconnect()
      return
    case 'm':
      cycleMonitor()
      return
    case 's':
      void onSwapScale()
      return
    case 'k':
      void remote.requestKeyframe()
      return
    case 'h':
      infoOpen.value = !infoOpen.value
      return
    default:
      break
  }
  // 数字键 1..6 → 预设档位。
  const index = Number(key) - 1
  if (Number.isInteger(index) && index >= 0 && index < SCALE_PRESETS.length) {
    void onPreset(index)
  }
}

/** 在多个显示器之间轮换。 */
function cycleMonitor(): void {
  const list = monitors.value
  if (list.length <= 1) {
    return
  }
  const current = monitor.value ?? 0
  monitor.value = (current + 1) % list.length
}

/**
 * 记一次 RTT，并维护基线。
 *
 * **基线 = 见过的最小 RTT** —— 网络延迟的下限。
 * RTT 涨到基线的两倍才算拥塞。
 */
function recordRtt(rttMs: number): void {
  if (rttMs <= 0) {
    return
  }
  currentRttMs.value = rttMs
  if (baselineRttMs.value <= 0 || rttMs < baselineRttMs.value) {
    baselineRttMs.value = rttMs
  }
}

/**
 * 恢复自适应改动前的策略与档位（**只改状态，不下发**）。
 *
 * 用户手动接管时调用 —— 用户的选择优先于自动降质。
 */
function resetAdaptOrigin(): void {
  const origin = adaptOrigin.value
  adaptOrigin.value = null
  adaptBitrate.value = 0
  if (origin) {
    remoteScale.value = origin.scale
    presetIndex.value = origin.preset
  }
}

/**
 * 执行自适应动作。
 *
 * **降档快、升档慢**（控制器内部决定节奏），
 * 这里只负责把动作真正下发出去，并记清「降过什么」以便恢复。
 */
async function applyAdaptAction(action: AdaptAction): Promise<void> {
  if (action.kind === 'none') {
    adaptActive.value = adaptBitrate.value > 0 || adaptOrigin.value !== null
    return
  }
  if (action.kind === 'lower-bitrate') {
    // **先降码率** —— 改码率不用重建编码器，代价最小。
    adaptBitrate.value = adaptController.currentBitrate()
    targetBitrate.value = adaptBitrate.value
    await applyDisplay()
    adaptActive.value = true
    return
  }
  if (action.kind === 'lower-scale') {
    // **降远端分辨率**：找到不超过当前档位的下一个预设。
    const width = adaptController.currentScale()
    const index = SCALE_PRESETS.findIndex((preset) => preset.w <= width)
    if (index >= 0) {
      // **先记住用户原来的策略**（恢复时用）。
      if (!adaptOrigin.value) {
        adaptOrigin.value = { scale: remoteScale.value, preset: presetIndex.value }
      }
      presetIndex.value = index
      remoteScale.value = 'preset'
      await applyDisplay(true)
    }
    adaptActive.value = true
    return
  }
  // **升档**：先升分辨率，再升码率。
  if (adaptOrigin.value && adaptController.currentScaleIndex() === 0) {
    // **分辨率回到最高档** → 恢复用户原来的策略与档位。
    const origin = adaptOrigin.value
    adaptOrigin.value = null
    remoteScale.value = origin.scale
    presetIndex.value = origin.preset
    await applyDisplay(true)
  } else if (adaptBitrate.value > 0) {
    const bitrate = adaptController.currentBitrate()
    // **回到起始档（或更高）就恢复「自动码率」** ——
    // 不把用户没选过的码率硬塞给被控端。
    adaptBitrate.value = bitrate < ADAPT_BASE_BITRATE ? bitrate : 0
    targetBitrate.value = adaptBitrate.value
    await applyDisplay()
  }
  adaptActive.value = adaptBitrate.value > 0 || adaptOrigin.value !== null
}
</script>

<template>
  <AppShell headless :nav="false" :title="peerName">
    <div ref="root" class="ml-remote">
      <RemoteToolbar
        :class="{ 'ml-toolbar--hidden': toolbarHidden }"
        :peer-name="peerName"
        :path="path"
        :width="remote.current?.w ?? null"
        :height="remote.current?.h ?? null"
        :fps="remote.current?.fps ?? null"
        :closing="closing"
        @close="disconnect"
        @keyframe="remote.requestKeyframe()"
        @fullscreen="toggleFullscreen"
      />

      <RemoteInfo
        :peer-name="peerName"
        :path="path"
        :width="remote.current?.w ?? null"
        :height="remote.current?.h ?? null"
        :fps="remote.current?.fps ?? null"
        :encoder="encoder"
        :actual-bitrate="remote.current?.bitrate_kbps ?? null"
        :latency-ms="remote.latencyMs"
        :lost-frames="quality?.lostFrames ?? 0"
        :dec-ms="quality?.decMs ?? null"
        :queue-ms="quality?.queueMs ?? null"
        :verdict="quality?.verdict"
        :open="infoOpen"
        :actual-fps="remote.stats?.fps ?? null"
        :actual-bitrate-kbps="remote.stats?.bitrateKbps ?? null"
        :loss-percent="remote.stats?.lossPercent ?? null"
        :frame-delay-ms="remote.stats?.frameDelayMs ?? null"
        :host-stats="remote.stats?.host ?? null"
        :peer-ip="device?.vip ?? null"
        :self-ip="mesh.selfVip"
        @update:open="infoOpen = $event"
      />

      <RemoteSettings
        :scale-mode="remoteScale"
        :fit-mode="fitMode"
        :preset-index="presetIndex"
        :target-fps="targetFps"
        :max-fps="maxFps"
        :bitrate="targetBitrate"
        :monitors="monitors"
        :monitor="monitor"
        :display-modes="remote.displayModes"
        :privacy="remote.privacyOn"
        @swap-scale="onSwapScale"
        @update:scale-mode="onScaleMode"
        @update:fit-mode="onFitMode"
        @update:preset-index="onPreset"
        @update:fps="onTargetFps"
        @update:bitrate="onBitrate"
        @switch-monitor="monitor = $event"
        @set-display-mode="onDisplayMode"
        @restore-display-mode="restoreDisplayMode"
      />

      <div
        ref="stage"
        class="ml-remote__stage"
        :class="{ 'ml-remote__stage--waiting': !firstFrame }"
        tabindex="0"
        @pointermove="onPointerMove"
        @pointerdown="onPointerDown"
        @pointerup="onPointerUp"
        @pointerleave="onPointerLeave"
        @wheel="onWheel"
      >
        <RemoteUnlock
          v-if="remote.secureState === 2 || remote.secureState === 3"
          :state="remote.secureState"
          @submit="submitPassword"
        />

        <RemoteVideo
          ref="video"
          :width="remote.current?.w ?? null"
          :height="remote.current?.h ?? null"
          :fps="remote.current?.fps ?? null"
          :cursor-state="remote.cursorState"
          :cursor-shape="remote.cursorShape"
          :cursor-local="cursorLocal"
          :host-width="remote.hostSize.width"
          :host-height="remote.hostSize.height"
          :fit-mode="fitMode"
          :on-request-keyframe="() => remote.requestKeyframe()"
          @first-frame="onFirstFrame"
        />
        <!--
          **隐私模式**：对方开了隐私屏之后，真实画面一个字节都不出网 ——
          这里盖住**最后一帧**（不能透出来），只留一个占位。
        -->
        <div v-if="remote.privacyOn" class="ml-remote__privacy">
          <div class="ml-remote__privacy-box">
            <svg
              class="ml-remote__privacy-icon"
              viewBox="0 0 24 24"
              aria-hidden="true"
              focusable="false"
            >
              <path
                d="M12 3a5 5 0 0 0-5 5v3H6a1 1 0 0 0-1 1v8a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-8a1 1 0 0 0-1-1h-1V8a5 5 0 0 0-5-5Zm-3 8V8a3 3 0 1 1 6 0v3H9Z"
                fill="currentColor"
              />
            </svg>
            <span>对方已开启隐私模式</span>
          </div>
        </div>
        <div v-if="reconnecting && !closing" class="ml-remote__state">
          连接已断开，正在重连…
        </div>
        <div v-else-if="stalled && !remote.error" class="ml-remote__state ml-remote__state--retry">
          <span>尚未收到画面</span>
          <button class="ml-remote__retry" type="button" @click="retrySession">重试</button>
        </div>
        <div v-else-if="connecting && !remote.error" class="ml-remote__state">连接中</div>
      </div>

      <div v-if="remote.inputBlocked && remote.secureState === 0 && !closing" class="ml-remote__banner">
        对方已锁定或存在提权窗口，暂无法操作
      </div>

      <!--
        **质量诊断**：实时帧率、丢帧、解码耗时、队列延迟与归因结论。
        只放数据与结论，不写解释性说明。
      -->
      <div v-if="quality" class="ml-remote__quality">
        <span class="ml-remote__quality-item">{{ quality.fps.toFixed(1) }} fps</span>
        <span class="ml-remote__quality-item">丢帧 {{ quality.lostFrames }}</span>
        <span class="ml-remote__quality-item">解码 {{ quality.decMs.toFixed(1) }} ms</span>
        <span class="ml-remote__quality-item">队列 {{ quality.queueMs.toFixed(1) }} ms</span>
        <span v-if="remote.latencyMs > 0" class="ml-remote__quality-item">
          延迟 {{ remote.latencyMs.toFixed(0) }} ms
        </span>
        <span v-if="adaptActive" class="ml-remote__quality-item ml-remote__quality-adapt">
          自动调质中
        </span>
        <span
          class="ml-remote__quality-item ml-remote__quality-verdict"
          :class="{ 'ml-remote__quality-verdict--bad': quality.verdict !== '正常' }"
        >
          {{ quality.verdict }}
        </span>
      </div>

      <div v-if="remote.error && !reconnecting" class="ml-remote__error">{{ remote.error }}</div>
    </div>
  </AppShell>
</template>

<style scoped>
.ml-remote {
  position: fixed;
  inset: 0;
  width: 100%;
  height: 100%;
  background: var(--ml-color-surface-sunken);
}

.ml-remote__stage {
  width: 100%;
  height: 100%;
  outline: none;
  /* **本地指针隐藏**：被控端的指针已经画进画面里了（形状随远端变）。
     画面出来之前显示 crosshair，让用户知道这块能点。 */
  cursor: none;
}

.ml-remote__stage--waiting {
  cursor: crosshair;
}

.ml-remote__state {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: var(--ml-size-body);
  color: var(--ml-color-text-muted);
  pointer-events: none;
}

.ml-remote__state--retry {
  flex-direction: column;
  gap: var(--ml-space-3);
  pointer-events: auto;
}

.ml-remote__retry {
  padding: var(--ml-space-2) var(--ml-space-4);
  border: 1px solid var(--ml-color-border);
  border-radius: var(--ml-radius-sm);
  background: var(--ml-color-surface);
  color: var(--ml-color-text);
  font-size: var(--ml-size-body);
  cursor: pointer;
}

.ml-remote__retry:hover {
  background: var(--ml-color-surface-sunken);
}

.ml-remote__banner {
  position: absolute;
  /* 工具栏在顶部（space-3 + 工具栏高度 + 间距），状态条放它下面。 */
  top: calc(var(--ml-space-8) + var(--ml-space-6));
  left: 50%;
  transform: translateX(-50%);
  padding: var(--ml-space-2) var(--ml-space-4);
  border-radius: var(--ml-radius-sm);
  background: var(--ml-color-warning-soft);
  color: var(--ml-color-warning);
  font-size: var(--ml-size-body);
  pointer-events: none;
}

.ml-remote__error {
  position: absolute;
  left: 50%;
  bottom: var(--ml-space-6);
  transform: translateX(-50%);
  padding: var(--ml-space-2) var(--ml-space-4);
  border-radius: var(--ml-radius-sm);
  background: var(--ml-color-danger-soft);
  color: var(--ml-color-danger);
  font-size: var(--ml-size-body);
}

/*
 * 隐私模式的占位遮罩。
 *
 * **必须完全不透明**：对方开了隐私屏之后真实画面已经不出网了，
 * 这里盖住的是**最后一帧** —— 透出一点就等于泄露。
 */
.ml-remote__privacy {
  position: absolute;
  inset: 0;
  z-index: 4;
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--ml-color-surface-sunken);
}

.ml-remote__privacy-box {
  display: flex;
  align-items: center;
  gap: var(--ml-space-2);
  padding: var(--ml-space-2) var(--ml-space-4);
  border-radius: var(--ml-radius-md);
  background: var(--ml-color-surface);
  box-shadow: var(--ml-shadow-float);
  color: var(--ml-color-text-muted);
  font-size: var(--ml-size-body);
}

.ml-remote__privacy-icon {
  width: 18px;
  height: 18px;
  flex: none;
  color: var(--ml-color-text-muted);
}

/* 质量诊断状态条（画面左下角）。 */
.ml-remote__quality {
  position: absolute;
  left: var(--ml-space-3);
  bottom: var(--ml-space-3);
  display: flex;
  align-items: center;
  gap: var(--ml-space-3);
  padding: var(--ml-space-1) var(--ml-space-3);
  border-radius: var(--ml-radius-sm);
  background: var(--ml-color-surface);
  border: 1px solid var(--ml-color-border);
  box-shadow: var(--ml-shadow-card);
  font-family: var(--ml-font-mono);
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
  pointer-events: none;
  white-space: nowrap;
}

.ml-remote__quality-verdict {
  font-family: var(--ml-font-sans);
  font-weight: var(--ml-weight-medium);
  color: var(--ml-color-success);
}

/* 有问题时用警告色（不是错误色 —— 画面还在，只是卡）。 */
.ml-remote__quality-verdict--bad {
  color: var(--ml-color-warning);
}
</style>
