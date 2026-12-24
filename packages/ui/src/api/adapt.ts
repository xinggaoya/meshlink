/**
 * 自适应画质的纯函数：拥塞判定与升降档决策。
 *
 * **抽成纯函数是为了能在 vitest 里测** —— 「网络差时降档、恢复时升档，
 * 且不震荡」这套逻辑最容易写出震荡 bug，必须能单独测。
 */

/** 一次评估的输入。 */
export interface AdaptInput {
  /** 本周期丢帧数。 */
  lostFrames: number
  /** 解码队列延迟（毫秒）。 */
  queueMs: number
  /** 解码耗时（毫秒）。 */
  decMs: number
  /** 往返延迟（毫秒；0 = 没测到）。 */
  rttMs: number
  /** 往返延迟基线（毫秒；0 = 没测到）。 */
  baselineRttMs: number
  /** 目标帧率。 */
  targetFps: number
  /** 实际帧率。 */
  actualFps: number
}

/** 一次评估的动作。 */
export type AdaptAction =
  | { kind: 'none' }
  /** 降一档码率。 */
  | { kind: 'lower-bitrate' }
  /** 降一档远端分辨率。 */
  | { kind: 'lower-scale' }
  /** 升一档。 */
  | { kind: 'raise' }

/**
 * 码率阶梯（千比特每秒，从高到低）。
 *
 * **与界面里手动选的档位一致** —— 自动降质降到的档位，用户手动也能选。
 */
export const BITRATE_LADDER: number[] = [20000, 12000, 8000, 4000, 2000]

/** 远端分辨率阶梯（宽，从高到低）。 */
export const SCALE_LADDER: number[] = [3840, 1920, 1600, 1280, 960, 854]

/** 队列积压超过这个值（毫秒）算拥塞。 */
export const QUEUE_CONGESTION_MS = 150

/** 往返延迟超过基线的这个倍数算拥塞。 */
export const RTT_CONGESTION_RATIO = 2

/** 实际帧率低于目标的这个比例算拥塞。 */
export const FPS_CONGESTION_RATIO = 0.7

/**
 * 降远端分辨率要连续拥塞多少个窗口才动。
 *
 * **降分辨率要重建编码器**，代价比改码率大得多；网络抖一下就降分辨率，
 * 画面会反复黑屏。所以比降码率更谨慎：得连着拥塞够久才动。
 */
export const SCALE_DEGRADE_WINDOWS = 2

/**
 * 判断当前是否拥塞。
 *
 * **只认网络与被控端的问题** —— 解码慢（`decMs` 大）是主控端性能问题，
 * 降码率降分辨率都救不了，不在这里判（留给上层做归因提示）。
 */
export function assessQuality(input: AdaptInput): AdaptAction {
  const lost = input.lostFrames > 0
  const queued = input.queueMs > QUEUE_CONGESTION_MS
  const rttHigh =
    input.rttMs > 0 &&
    input.baselineRttMs > 0 &&
    input.rttMs > input.baselineRttMs * RTT_CONGESTION_RATIO
  const fpsLow =
    input.targetFps > 0 && input.actualFps < input.targetFps * FPS_CONGESTION_RATIO

  if ((queued && lost) || rttHigh || fpsLow) {
    return { kind: 'lower-bitrate' }
  }
  return { kind: 'none' }
}

/** 控制器的选项。 */
export interface AdaptOptions {
  /** 码率阶梯（从高到低）。 */
  bitrates: number[]
  /** 分辨率阶梯（从高到低）。 */
  scales: number[]
  /** 连续多少个窗口正常才升档。 */
  riseWindows: number
}

/**
 * 阶梯的起始下标（取中段）。
 *
 * **控制器不知道上层当前用的是哪一档**（上层可能用的是「自动码率」），
 * 从中段起步：往下留够余量能一路降到阶梯底再改降分辨率，往上留够余量
 * 能在网络恢复后一路升回原档。
 */
function startIndex(length: number): number {
  if (length <= 0) {
    return 0
  }
  return Math.floor((length - 1) / 2)
}

/**
 * 自适应控制器（有状态）。
 *
 * **降档快、升档慢** —— 降档 1 个窗口就降，升档要连续 `riseWindows` 个
 * 窗口都正常才升。否则网络抖动时会来回切档，画面反复重建。
 */
export class AdaptController {
  private readonly options: AdaptOptions
  /** 当前码率在阶梯里的下标（0 = 最高档）。 */
  private bitrateIndex: number
  /** 当前分辨率在阶梯里的下标（0 = 最高档）。 */
  private scaleIndex = 0
  /** 连续正常窗口数（用来判断能不能升档）。 */
  private goodWindows = 0
  /** 连续拥塞窗口数（降分辨率比降码率谨慎，要连着拥塞才动）。 */
  private congestedWindows = 0
  /** 用户手动设的码率（`-1` = 没设）。 */
  private manualBitrate = -1

  constructor(options: AdaptOptions) {
    this.options = options
    this.bitrateIndex = startIndex(options.bitrates.length)
  }

  /**
   * 用户手动设了码率（关掉自动码率调整）。
   *
   * **分辨率仍然自动调** —— 用户固定的是码率，不是画面尺寸。
   */
  setManualBitrate(kbps: number): void {
    this.manualBitrate = kbps > 0 ? kbps : -1
  }

  /** 用户手动选了「自动」（回到自动模式）。 */
  clearManualBitrate(): void {
    this.manualBitrate = -1
  }

  /** 当前生效的码率（千比特每秒）。 */
  currentBitrate(): number {
    if (this.manualBitrate >= 0) {
      return this.manualBitrate
    }
    return this.options.bitrates[this.bitrateIndex] ?? 0
  }

  /** 当前远端分辨率档位的宽。 */
  currentScale(): number {
    return this.options.scales[this.scaleIndex] ?? 0
  }

  /** 当前远端分辨率在阶梯里的下标（0 = 最高档）。 */
  currentScaleIndex(): number {
    return this.scaleIndex
  }

  /**
   * 评估一次并给出动作。
   *
   * **返回的 `lower-bitrate` / `lower-scale` 需要调用方真正下发**；
   * 控制器只负责决策与状态推进。
   */
  update(input: AdaptInput): AdaptAction {
    const assessed = assessQuality(input)
    if (assessed.kind === 'lower-bitrate') {
      // 拥塞：正常窗口的计数清零，连续拥塞的计数 +1。
      this.goodWindows = 0
      this.congestedWindows += 1
      // **先降码率** —— 改码率不用重建编码器，代价最小。
      if (this.manualBitrate < 0 && this.bitrateIndex < this.options.bitrates.length - 1) {
        this.bitrateIndex += 1
        return { kind: 'lower-bitrate' }
      }
      // **码率到底了（或用户手动固定了码率）→ 改降远端分辨率**。
      if (
        this.scaleIndex < this.options.scales.length - 1 &&
        this.congestedWindows >= SCALE_DEGRADE_WINDOWS
      ) {
        this.scaleIndex += 1
        return { kind: 'lower-scale' }
      }
      return { kind: 'none' }
    }

    // 不拥塞：连着正常的窗口数 +1，拥塞计数清零。
    this.goodWindows += 1
    this.congestedWindows = 0
    if (this.goodWindows < this.options.riseWindows) {
      return { kind: 'none' }
    }
    // 升一档后重新计数 —— 否则会连着升好几档。
    this.goodWindows = 0
    // **升档先升分辨率；分辨率已在最高才升码率**。
    if (this.scaleIndex > 0) {
      this.scaleIndex -= 1
      return { kind: 'raise' }
    }
    if (this.manualBitrate < 0 && this.bitrateIndex > 0) {
      this.bitrateIndex -= 1
      return { kind: 'raise' }
    }
    return { kind: 'none' }
  }
}
