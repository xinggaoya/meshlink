<script setup lang="ts">
/**
 * 串流画面：WebCodecs 解 H.264 → canvas。
 *
 * ## 帧格式
 *
 * 后端推来的是**视频负载**：`[u64 pts（8 字节，大端）][u8 flags][H.264 Annex-B]`。
 * `flags` 的 bit0 是「关键帧」。
 *
 * ## 解码器怎么配
 *
 * **codec 字符串从第一帧的 SPS 里解出来**（profile / constraints / level），
 * 不猜 —— 猜错了 Chromium 对每个 chunk 都报错，画面就永远黑着。
 * 尺寸同理：优先用 SPS 里的，其次用握手给的。
 *
 * ## 关键帧门
 *
 * 解码器只能从**带 SPS/PPS 的 IDR** 开始喂。见到之前丢掉一切（`KeyframeGate`）。
 *
 * ## 背压
 *
 * **有界队列**：满了就丢**非关键帧**，并请求一个关键帧。
 * 延迟一旦累积就再也追不回来 —— 宁可画面跳一下，也不能越来越滞后。
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'

import RemoteCursor from './RemoteCursor.vue'
import {
  fallbackCodecFor,
  KeyframeGate,
  type VideoPacket,
  codecFromSps,
  encodeVideoPacket,
  extractParamSets,
  findSps,
  parseVideoPacket,
  toTimestamp,
  withParamSets,
} from '../api/video'
import { fitModeFor, type FitMode } from '../api/scale'
import type { RemoteCursorShape, RemoteCursorState } from '../api/types'

/** 队列里最多留几帧。 */
const MAX_QUEUE = 3

/**
 * 队列里的一帧。
 *
 * **带上到达时刻**：解码队列的延迟（`queue_ms`）就是这么量的 ——
 * 从帧进队列到它被喂给解码器，中间隔了多久。
 */
interface QueuedFrame {
  /** 帧的字节。 */
  bytes: Uint8Array
  /** 到达本端的时刻（`performance.now()`）。 */
  at: number
}

/**
 * 已经喂给解码器、还没出画面的帧。
 *
 * **出画面时才知道它解码了多久**（`dec_ms`）—— 解码是异步的，
 * 只能在解码器的输出回调里量。
 */
interface PendingFrame {
  /** 喂给解码器的时刻。 */
  submittedAt: number
  /** 到达本端的时刻。 */
  arrivedAt: number
}

/** 解码队列超过这个数就降级（丢帧 + 要关键帧）。 */
const MAX_DECODE_QUEUE = 4

const props = defineProps<{
  /** 握手给的分辨率（SPS 里的优先）。 */
  width?: number | null
  height?: number | null
  /** 握手给的帧率（算 fallback codec 的 level 用）。 */
  fps?: number | null
  /** 请求关键帧（画面花屏或丢帧时）。 */
  onRequestKeyframe?: () => void
  /** 远端光标状态（`null` = 对端把光标烤在画面里，不画叠加层）。 */
  cursorState?: RemoteCursorState | null
  /** 远端光标形状（还没收到就不画图案）。 */
  cursorShape?: RemoteCursorShape | null
  /** 本地预测的光标位置（画面像素）。 */
  cursorLocal?: { x: number; y: number } | null
  /** 被控端屏幕宽（像素；远端光标坐标要用它换算）。 */
  hostWidth?: number
  /** 被控端屏幕高（像素）。 */
  hostHeight?: number
  /** 本地显示适配（纯 CSS，不动编码器）。 */
  fitMode?: FitMode
}>()

const emit = defineEmits<{
  /** 第一帧画面出来了。 */
  (event: 'first-frame'): void
  /** 解码出错（给页面显示）。 */
  (event: 'error', message: string): void
}>()

const canvas = ref<HTMLCanvasElement | null>(null)
/** 容器元素（显示适配要按它的尺寸算）。 */
const container = ref<HTMLElement | null>(null)
/** 容器尺寸（响应式）。 */
const containerSize = ref({ width: 0, height: 0 })
const supported = ref<boolean | null>(null)
const errorText = ref('')
/** 帧率（每秒）。 */
const fps = ref(0)

/** 解码器。 */
let decoder: VideoDecoder | null = null
/** 解码器当前的 codec + 尺寸（变了要重新配置）。 */
let decoderKey = ''
/** 解码器刚建好 / 刚重配：下一帧必须是关键帧（WebCodecs 硬性要求）。 */
let needKeyframe = true
/** 正在进行的配置（去重：配置是异步的，期间来的帧不能各自再起一次）。 */
let configuring: Promise<boolean> | null = null
/**
 * **期望的解码器 key**（`codec:WxH`）。
 *
 * 配置是异步的 —— 配的过程中可能又来一个分辨率不同的关键帧。
 * 配置完成后要拿它核对，对不上就再配一次（见 `ensureConfigured`）。
 */
let desiredKey = ''
/** 关键帧门。 */
let gate = new KeyframeGate()
/**
 * 缓存的 SPS/PPS（最近一次关键帧里带的）。
 *
 * 硬编 MFT **不保证每个 IDR 都重复参数集**；解码器重建 / 换编码器之后，
 * 一个不带 SPS/PPS 的 IDR 会让码流永远起不来。
 */
let paramSets: Uint8Array | null = null
/**
 * **缓存的参数集对应的分辨率**。
 *
 * **为什么要记**：换分辨率后码流里的**新 SPS** 可能不带 PPS，
 * 而 PPS 里含「帧编号 / 初始 QP」——**新 SPS 配旧 PPS 会花屏**。
 * 补参数集时必须确认分辨率一致。
 */
let paramSetsSize: { width: number; height: number } | null = null
/** 队列里的帧（等解码器有空时再喂）。 */
let queue: QueuedFrame[] = []
/** 已喂给解码器、还没出画面的帧。 */
let pending: PendingFrame[] = []
/** 最近一次量到的解码耗时（毫秒）。 */
let decMs = 0
/** 最近一次量到的解码队列延迟（毫秒）。 */
let queueMs = 0
/** 累计收到的帧数。 */
let received = 0
/** 累计丢掉的帧数。 */
let dropped = 0
/** 最近 1 秒内画到画布的时间戳（算 fps：滚动窗口计数，不是「两帧间隔的倒数」）。 */
let paintTimes: number[] = []
/** 画布的宽高（视频尺寸）。 */
let canvasWidth = 0
let canvasHeight = 0
/** 画布尺寸（响应式 —— 叠加层的位置要跟着它算）。 */
const canvasSize = ref({ width: 0, height: 0 })
/** 光标叠加层元素。 */
const overlay = ref<HTMLElement | null>(null)
/** 监听容器 / 画布尺寸变化（用来重新对齐叠加层）。 */
let overlayObserver: ResizeObserver | null = null
/** 监听容器尺寸变化（显示适配要跟着它重算）。 */
let containerObserver: ResizeObserver | null = null
/** 已经报过第一帧了。 */
let firstFrameEmitted = false

/**
 * 画面的显示尺寸（按显示适配算）。
 *
 * **纯 CSS 变换** —— 不重新编码、不重建编码器，零延迟。
 */
const frameStyle = computed(() => {
  const size = fitModeFor(
    props.fitMode ?? 'fit',
    containerSize.value.width,
    containerSize.value.height,
    canvasSize.value.width,
    canvasSize.value.height,
  )
  return { width: `${size.width}px`, height: `${size.height}px` }
})

/**
 * 容器的溢出策略。
 *
 * **`fill`（铺满）要裁掉超出部分** —— 不能出滚动条；
 * 其余模式放大后超出容器，允许滚动查看。
 */
const containerStyle = computed(() => ({
  overflow: props.fitMode === 'fill' ? 'hidden' : 'auto',
}))

/**
 * 把光标叠加层对齐到画布的**绘制矩形**。
 *
 * 画布是 letterbox 显示的（`max-width: 100%`），容器与画布不是一个尺寸 ——
 * 叠加层必须按画布的实际矩形摆，否则光标会偏。
 */
function syncOverlay(): void {
  const element = overlay.value
  const canvasElement = canvas.value
  const parent = element?.parentElement
  if (!element || !canvasElement || !parent) {
    return
  }
  const canvasRect = canvasElement.getBoundingClientRect()
  const parentRect = parent.getBoundingClientRect()
  element.style.left = `${canvasRect.left - parentRect.left}px`
  element.style.top = `${canvasRect.top - parentRect.top}px`
  element.style.width = `${canvasRect.width}px`
  element.style.height = `${canvasRect.height}px`
}

/** 能不能用 WebCodecs。 */
function checkSupport(): boolean {
  return typeof window !== 'undefined' && 'VideoDecoder' in window
}

/** 把一帧画到画布上。 */
function drawFrame(frame: VideoFrame): void {
  const element = canvas.value
  if (!element) {
    return
  }
  if (canvasWidth !== frame.displayWidth || canvasHeight !== frame.displayHeight) {
    canvasWidth = frame.displayWidth
    canvasHeight = frame.displayHeight
    element.width = canvasWidth
    element.height = canvasHeight
    canvasSize.value = { width: canvasWidth, height: canvasHeight }
    // 换了分辨率：画布的显示尺寸也变了，叠加层要重新对齐。
    syncOverlay()
  }
  const context = element.getContext('2d')
  if (!context) {
    return
  }
  context.drawImage(frame, 0, 0, canvasWidth, canvasHeight)
  if (!firstFrameEmitted) {
    firstFrameEmitted = true
    emit('first-frame')
  }
  // **滚动窗口**：最近 1 秒内画了几帧。按「两帧间隔的倒数」算会在静止后突然来几帧时
  // 飙到几百（真机截图里出现过 302 fps）。
  const now = performance.now()
  paintTimes.push(now)
  while (paintTimes.length > 0 && now - paintTimes[0]! > 1000) {
    paintTimes.shift()
  }
  fps.value = paintTimes.length
}

/**
 * 建解码器：`codec` 与尺寸来自 SPS（拿不到就回退）。
 *
 * 返回 `false` = 环境不支持。
 */
async function ensureDecoder(packet: VideoPacket): Promise<boolean> {
  // **环境不支持就别试**（jsdom / 老 WebView 里 `VideoDecoder` 根本不存在）。
  if (!checkSupport()) {
    supported.value = false
    return false
  }
  const sps = findSps(packet.bitstream)
  const width = sps?.width ?? props.width ?? 0
  const height = sps?.height ?? props.height ?? 0
  // **拿不到 SPS 时按分辨率选 level** —— 固定的 Level 3.0 解不了 1080p / 4K
  //（WebCodecs 直接拒 → 黑屏）。
  const fallback = fallbackCodecFor(width, height, props.fps ?? 30)
  const codec = sps ? codecFromSps(sps) : fallback
  const key = `${codec}:${width}x${height}`
  // **没变就用现成的**。
  if (decoder && decoder.state === 'configured' && decoderKey === key) {
    return true
  }
  if (decoder && decoder.state !== 'closed') {
    decoder.close()
    decoder = null
  }
  let config: VideoDecoderConfig = {
    codec,
    // 尺寸拿不到就不填（让解码器自己从码流里读）。
    ...(width > 0 && height > 0 ? { codedWidth: width, codedHeight: height } : {}),
    // **类型断言**：lib.dom.d.ts 里 `VideoDecoderConfig` 还没有 `avc` 字段。
    avc: { format: 'annexb' },
    optimizeForLatency: true,
    // **色彩空间**：被控端的像素转换用的是 **BT.601 limited range**
    // （定点系数 66/129/25，limited range 黑=16 白=235）。
    //
    // **为什么要显式声明**：不声明时解码器按「未指定」处理，
    // 而规范说 1080p 及以上按 **BT.709** 解 ⇒ **颜色偏饱和**（真机症状）。
    //
    // `smpte170m` 就是 BT.601（WebCodecs 的命名）。
    colorSpace: {
      primaries: 'bt709',
      transfer: 'bt709',
      matrix: 'smpte170m',
      fullRange: false,
    },
  } as VideoDecoderConfig
  try {
    const probe = await VideoDecoder.isConfigSupported(config)
    if (!probe.supported) {
      // 带 High profile 的配置某些环境不认 → 回退到 Baseline 再试一次。
      if (codec !== fallback) {
        config = { ...config, codec: fallback } as VideoDecoderConfig
        const retry = await VideoDecoder.isConfigSupported(config)
        if (!retry.supported) {
          errorText.value = '当前环境不支持 H.264 解码'
          supported.value = false
          return false
        }
      } else {
        errorText.value = '当前环境不支持 H.264 解码'
        supported.value = false
        return false
      }
    }
  } catch {
    // 探测本身出错（老 WebView）：直接试配。
  }
  decoder = new VideoDecoder({
    output: (frame) => {
      // **解码耗时**：从喂进去到出画面的时间。
      // 解码是异步的 —— 只有这里才知道它解码了多久。
      const done = pending.shift()
      if (done) {
        decMs = Math.max(0, performance.now() - done.submittedAt)
        // **队列延迟**：帧在队列里等了多久（进队列 → 喂给解码器）。
        queueMs = Math.max(0, done.submittedAt - done.arrivedAt)
      }
      drawFrame(frame)
      // **帧用完要 close** —— 不关会一直占着内存。
      frame.close()
    },
    error: (err) => {
      errorText.value = `解码出错：${err.message}`
      emit('error', errorText.value)
      // 解码器坏了：丢掉它、重新等关键帧。
      decoder = null
      decoderKey = ''
      desiredKey = ''
      needKeyframe = true
      gate.reset()
      queue = []
      pending = []
      props.onRequestKeyframe?.()
    },
  })
  try {
    decoder.configure(config)
  } catch (err) {
    errorText.value = `配置解码器失败：${err instanceof Error ? err.message : String(err)}`
    emit('error', errorText.value)
    supported.value = false
    return false
  }
  decoderKey = key
  needKeyframe = true
  return true
}

/** 把队列里的帧喂给解码器。 */
function drain(): void {
  if (!decoder || decoder.state !== 'configured') {
    return
  }
  // **刚 configure 完：丢掉关键帧之前的一切**（否则 WebCodecs 直接报错）。
  if (needKeyframe) {
    while (queue.length > 0 && !parseVideoPacket(queue[0]?.bytes ?? new Uint8Array())?.keyframe) {
      queue.shift()
      dropped += 1
    }
    if (queue.length === 0) {
      props.onRequestKeyframe?.()
      return
    }
    needKeyframe = false
  }
  while (queue.length > 0) {
    // **解码器自己也积压了** → 丢掉这一帧（非关键帧优先丢）。
    if (decoder.decodeQueueSize > MAX_DECODE_QUEUE) {
      const index = queue.findIndex((item) => ((item.bytes[8] ?? 0) & 0x01) === 0)
      if (index >= 0) {
        queue.splice(index, 1)
      } else {
        queue.shift()
      }
      dropped += 1
      props.onRequestKeyframe?.()
      continue
    }
    const item = queue.shift()
    if (!item) {
      break
    }
    const packet = parseVideoPacket(item.bytes)
    if (!packet) {
      continue
    }
    // **记下喂进去的时刻**：出画面时才知道它解码了多久。
    pending.push({ submittedAt: performance.now(), arrivedAt: item.at })
    try {
      decoder.decode(
        new EncodedVideoChunk({
          type: packet.keyframe ? 'key' : 'delta',
          timestamp: toTimestamp(packet.ptsUs),
          data: packet.bitstream,
        }),
      )
    } catch (err) {
      // 送不进去的帧不会有输出回调 —— 把它的记账撤掉（否则后面的计时会错位）。
      pending.pop()
      errorText.value = `送解码失败：${err instanceof Error ? err.message : String(err)}`
      emit('error', errorText.value)
      // **解码器状态已经不对了**（刚 configure 就撞上 P 帧、或者解码器内部报错）：
      // 只 `break` 的话，队列里剩下的帧会**一直喂给一个坏掉的解码器**，
      // 每帧都失败 ⇒ **画面永久卡住**。
      //
      // 所以这里把解码器**整个丢掉**：下一帧关键帧到达时重新配置。
      decoder?.close()
      decoder = null
      decoderKey = ''
      desiredKey = ''
      needKeyframe = true
      queue = []
      pending = []
      props.onRequestKeyframe?.()
      break
    }
  }
}

/** 收到一帧（父组件调用）。 */
function receive(bytes: Uint8Array): void {
  const parsed = parseVideoPacket(bytes)
  if (!parsed) {
    return
  }
  received += 1
  // 关键帧里带了参数集就更新缓存；没带就补上缓存的那份。
  let packet: VideoPacket = parsed
  if (packet.keyframe) {
    const sets = extractParamSets(packet.bitstream)
    if (sets) {
      // **参数集按分辨率归档**。
      //
      // **为什么要按分辨率分开**：换分辨率后码流里的**新 SPS** 可能不带 PPS
      // （硬编 MFT 不保证每个 IDR 都重复参数集）。
      // 而 PPS 里含「帧编号 / 初始 QP」这类参数，
      // **新 SPS 配旧 PPS** ⇒ 解码器按旧参数解 ⇒ **花屏**。
      //
      // 所以缓存时记下它对应的是哪个分辨率，
      // 补参数集时只补**同分辨率**的那份。
      paramSets = sets
      paramSetsSize = spsSize(packet.bitstream)
    } else if (paramSets && sameSize(paramSetsSize, spsSize(packet.bitstream))) {
      packet = { ...packet, bitstream: withParamSets(packet.bitstream, paramSets) }
    } else {
      // **分辨率对不上** ⇒ 这份缓存作废（宁可不补，也不要补错的）。
      paramSets = null
      paramSetsSize = null
    }
  }
  // **关键帧门**：没见到可解码的起点之前全丢。
  if (!gate.accept(packet)) {
    return
  }
  // 补过参数集的帧要按补过的码流入队 / 缓存（否则解码器看到的还是缺 SPS 的那份）。
  const wire = packet === parsed ? bytes : encodeVideoPacket(packet)
  // 队列满了：丢**非关键帧**（关键帧留着，它能让解码器恢复）。
  if (queue.length >= MAX_QUEUE) {
    const index = queue.findIndex((item) => ((item.bytes[8] ?? 0) & 0x01) === 0)
    if (index >= 0) {
      queue.splice(index, 1)
      dropped += 1
    } else {
      queue.shift()
      dropped += 1
    }
    props.onRequestKeyframe?.()
  }
  // **只有关键帧能触发重配**：P 帧里没有 SPS，按它算出来的 key 永远是回退值，
  // 会和当前解码器的 key 不一致 → 每帧都重配 → 解码器刚 configure 就撞上 P 帧
  // （真机报错：A key frame is required after configure() or flush()）。
  const needsReconfigure =
    packet.keyframe && findSps(packet.bitstream) && decoderKey !== keyForPacket(packet)
  if (needsReconfigure) {
    // 换解码器 = 从头来：清掉旧队列，这一帧（关键帧）成为新队列的头。
    queue = [{ bytes: wire, at: performance.now() }]
    pending = []
    gate = new KeyframeGate()
    gate.accept(packet)
    // **记下「要配成什么样」** —— 配置是异步的，
    // 期间可能又来一个分辨率不同的关键帧（切分辨率）。
    // 配置完要拿它核对，配错了要再配一次（见 `ensureConfigured`）。
    desiredKey = keyForPacket(packet)
  }
  if (!needsReconfigure && decoder && decoder.state === 'configured') {
    queue.push({ bytes: wire, at: performance.now() })
    drain()
    return
  }
  ensureConfigured(packet)
}

/**
 * 确保解码器**按 `desiredKey` 配好**。
 *
 * **为什么要有这个闭环**（真机报错 `A key frame is required after configure()`）：
 * 配置是**异步**的（要等 `isConfigSupported`）。
 * 在这期间可能发生两件事：
 *
 * 1. 又来一个**分辨率不同**的关键帧 ⇒ 期望的 key 变了；
 * 2. 之前的配置**还没完成** ⇒ 不能重复发起。
 *
 * 旧写法只在「`configuring` 为空」时发起配置，于是：
 * 分辨率切换时那一帧被丢弃（没人喂）⇒ 之后 P 帧喂给**刚 configure 的解码器**
 * ⇒ WebCodecs 报「configure 后必须先喂关键帧」⇒ **整条画面停住**。
 *
 * 现在：配置完成后**核对 `desiredKey`**，对不上就再配一次；
 * 对上了才 `drain()`（喂帧）。
 */
function ensureConfigured(packet: VideoPacket): void {
  if (!desiredKey) {
    desiredKey = keyForPacket(packet)
  }
  // **已经在配**：等它配完，由下面的回调核对。
  if (configuring) {
    return
  }
  configuring = ensureDecoder(packet).finally(() => {
    configuring = null
  })
  void configuring.then((ok) => {
    if (!ok) {
      return
    }
    // **核对**：配置期间期望的 key 可能又变了（切分辨率）。
    if (desiredKey && desiredKey !== decoderKey) {
      // 队列头是关键帧（`needsReconfigure` 时重置过）⇒ 用它再配一次。
      const head = queue[0]
      if (!head) {
        return
      }
      const headPacket = parseVideoPacket(head.bytes)
      if (headPacket) {
        ensureConfigured(headPacket)
        return
      }
    }
    drain()
  })
}

/** 这一帧对应的解码器 key（`codec:WxH`，尺寸优先用 SPS 里的）。 */
function keyForPacket(packet: VideoPacket): string {
  const sps = findSps(packet.bitstream)
  const width = sps?.width ?? props.width ?? 0
  const height = sps?.height ?? props.height ?? 0
  const codec = sps ? codecFromSps(sps) : fallbackCodecFor(width, height, props.fps ?? 30)
  return `${codec}:${width}x${height}`
}

/** 从码流里取 SPS 的尺寸（`null` = 没取到）。 */
function spsSize(bitstream: Uint8Array): { width: number; height: number } | null {
  const sps = findSps(bitstream)
  return sps ? { width: sps.width, height: sps.height } : null
}

/** 两个尺寸是不是同一个（`null` 视为「不知道」⇒ 不算同一个）。 */
function sameSize(
  a: { width: number; height: number } | null,
  b: { width: number; height: number } | null,
): boolean {
  if (!a || !b) {
    return false
  }
  return a.width === b.width && a.height === b.height
}

/** 重置（会话切换 / 重新连）。 */
function reset(): void {
  decoder?.close()
  decoder = null
  decoderKey = ''
  // **期望的 key 也要清** —— 否则新会话会拿旧会话的 key 去核对，
  // 配好了也不喂帧（画面一直不出来）。
  desiredKey = ''
  needKeyframe = true
  gate = new KeyframeGate()
  // 新会话：参数集也要重新等（新编码器的 SPS/PPS 可能不同）。
  paramSets = null
  paramSetsSize = null
  queue = []
  pending = []
  received = 0
  dropped = 0
  decMs = 0
  queueMs = 0
  fps.value = 0
  paintTimes = []
  errorText.value = ''
  firstFrameEmitted = false
  canvasWidth = 0
  canvasHeight = 0
}

/** 初始化。 */
watch(
  () => props.width + ':' + props.height,
  () => {
    if (supported.value === null) {
      supported.value = checkSupport()
    }
  },
  { immediate: true },
)

onMounted(() => {
  const parent = overlay.value?.parentElement
  const canvasElement = canvas.value
  if (parent && typeof ResizeObserver !== 'undefined') {
    // 容器与画布都要看：容器变了画布会挪位置，画布换了分辨率尺寸会变。
    overlayObserver = new ResizeObserver(() => syncOverlay())
    overlayObserver.observe(parent)
    if (canvasElement) {
      overlayObserver.observe(canvasElement)
    }
  }
  // **容器尺寸要单独观察**：显示适配按它算画面显示多大。
  if (container.value && typeof ResizeObserver !== 'undefined') {
    const measure = (): void => {
      const rect = container.value?.getBoundingClientRect()
      if (!rect) {
        return
      }
      containerSize.value = { width: rect.width, height: rect.height }
    }
    measure()
    containerObserver = new ResizeObserver(measure)
    containerObserver.observe(container.value)
  }
  window.addEventListener('resize', syncOverlay)
  syncOverlay()
})

onBeforeUnmount(() => {
  decoder?.close()
  decoder = null
  queue = []
  overlayObserver?.disconnect()
  overlayObserver = null
  containerObserver?.disconnect()
  containerObserver = null
  window.removeEventListener('resize', syncOverlay)
})

defineExpose({
  receive,
  reset,
  /** 丢掉的帧数。 */
  droppedCount: () => dropped,
  /** 收到的帧数。 */
  receivedCount: () => received,
  /**
   * 本周期的解码耗时与队列延迟（毫秒）。
   *
   * 给主控端的反馈用 —— 也用来给用户判断「卡在哪一环」。
   */
  timing: (): { decMs: number; queueMs: number } => ({ decMs, queueMs }),
  /** 画面元素（坐标换算要用它的实际矩形）。 */
  element: () => canvas.value,
  /** 画面的像素尺寸（解码帧的尺寸；还没解出来时是 `null`）。 */
  videoSize: (): { width: number; height: number } | null =>
    canvasWidth > 0 && canvasHeight > 0 ? { width: canvasWidth, height: canvasHeight } : null,
})
</script>

<template>
  <div ref="container" class="ml-video" :style="containerStyle">
    <!--
      **画面框**：尺寸由显示适配决定。
      画布与光标叠加层都挂在它里面 —— 叠加层跟着画布走，
      放大后滚动也不会错位。
    -->
    <div class="ml-video__frame" :style="frameStyle">
      <canvas ref="canvas" class="ml-video__canvas" />
      <!-- 光标叠加层：盖在画面上，不吃指针事件。 -->
      <div ref="overlay" class="ml-video__overlay">
        <RemoteCursor
          :state="cursorState ?? null"
          :local="cursorLocal ?? null"
          :shape="cursorShape ?? null"
          :video-width="canvasSize.width"
          :video-height="canvasSize.height"
          :host-width="hostWidth ?? 0"
          :host-height="hostHeight ?? 0"
        />
      </div>
    </div>
    <div v-if="supported === false" class="ml-video__notice">
      {{ errorText || '当前环境不支持远程桌面' }}
    </div>
    <div v-else-if="errorText" class="ml-video__notice ml-video__notice--warn">
      {{ errorText }}
    </div>
    <div v-if="fps > 0" class="ml-video__stat">{{ fps }} fps</div>
  </div>
</template>

<style scoped>
.ml-video {
  position: relative;
  width: 100%;
  height: 100%;
  background: var(--ml-color-surface-sunken);
  display: flex;
}

.ml-video__frame {
  position: relative;
  flex: 0 0 auto;
  /* 用 margin 居中 —— justify-content 在内容溢出时会把内容裁掉。 */
  margin: auto;
}

.ml-video__canvas {
  width: 100%;
  height: 100%;
  display: block;
  /* 画面不糊：按比例缩放。 */
  image-rendering: auto;
}

/* 光标叠加层：盖在画面上，不吃指针事件。 */
.ml-video__overlay {
  position: absolute;
  inset: 0;
  pointer-events: none;
}

.ml-video__notice {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: var(--ml-space-6);
  text-align: center;
  font-size: var(--ml-size-body);
  color: var(--ml-color-text-muted);
}

.ml-video__notice--warn {
  color: var(--ml-color-warning);
}

.ml-video__stat {
  position: absolute;
  right: var(--ml-space-3);
  bottom: var(--ml-space-3);
  padding: 2px var(--ml-space-2);
  border-radius: var(--ml-radius-xs);
  background: var(--ml-color-surface-elevated);
  color: var(--ml-color-text-muted);
  font-family: var(--ml-font-mono);
  font-size: var(--ml-size-caption);
}
</style>
