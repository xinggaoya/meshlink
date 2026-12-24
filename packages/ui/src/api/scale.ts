/**
 * 串流分辨率的纯函数：档位表、吸附规则、迟滞判定、显示适配。
 *
 * **抽成纯函数是为了能在 vitest 里测** —— 拖窗口时的档位吸附与迟滞
 * 是「画面连续不黑屏」的关键，而这部分逻辑不该埋在组件里。
 */
import type { FitMode, RemoteScale } from './types'

export type { FitMode, RemoteScale }

/** 一个远端分辨率档位。 */
export interface ScalePreset {
  /** 显示名。 */
  label: string
  /** 宽（像素）。 */
  w: number
  /** 高（像素）。 */
  h: number
}

/**
 * 远端分辨率档位表（16:9）。
 *
 * **从大到小排** —— 吸附靠它找「第一个长边 ≥ 窗口长边」的档位。
 */
export const SCALE_PRESETS: ScalePreset[] = [
  { label: '超清', w: 3840, h: 2160 },
  { label: '高清', w: 1920, h: 1080 },
  { label: '中清', w: 1600, h: 900 },
  { label: '标准', w: 1280, h: 720 },
  { label: '低清', w: 960, h: 540 },
  { label: '流畅', w: 854, h: 480 },
]

/**
 * 把窗口尺寸吸附到最近的标准档位。
 *
 * **向上吸附**：取第一个长边 ≥ 窗口长边的档位 —— 画面比窗口略大，
 * 由本地缩放裁掉一点，而不是把小图放大（放大糊）。
 *
 * 返回 `null` = 尺寸非法（不是正数）。
 */
export function snapToPreset(width: number, height: number): ScalePreset | null {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
    return null
  }
  const long = Math.max(width, height)
  // 超过最大档 → 用最大档。
  const largest = SCALE_PRESETS[0]!
  if (long >= largest.w) {
    return largest
  }
  // 找**最小**的长边 ≥ 窗口长边的档位。
  //
  // **档位表是从大到小排的** —— 所以要从末尾往前找；
  // 从表头找会永远命中最大档（那是最差的结果）。
  for (let index = SCALE_PRESETS.length - 1; index >= 0; index -= 1) {
    const preset = SCALE_PRESETS[index]!
    if (preset.w >= long) {
      return preset
    }
  }
  // 比最小档还小 → 用最小档。
  return SCALE_PRESETS[SCALE_PRESETS.length - 1]!
}

/** 迟滞参数。 */
export interface HysteresisOptions {
  /** 升档要连续多久（毫秒）。 */
  riseMs: number
  /** 降档要连续多久（毫秒）。 */
  fallMs: number
}

/** 迟滞的默认参数：升档快、降档慢。 */
export const DEFAULT_HYSTERESIS: HysteresisOptions = { riseMs: 300, fallMs: 1000 }

/**
 * 档位切换的迟滞判定。
 *
 * **升档快（300ms）、降档慢（1000ms）** —— 窗口在档位边界来回抖时，
 * 慢的那一侧能把它拉住，不会反复重建编码器（画面反复黑屏）。
 */
export class ScaleHysteresis {
  private readonly options: HysteresisOptions
  /** 当前已生效的档位（`null` = 还没定）。 */
  private current: ScalePreset | null = null
  /** 候选档位。 */
  private candidate: ScalePreset | null = null
  /** 候选档位已经持续了多久（毫秒）。 */
  private held = 0
  /** 上一次的时刻（用来算增量）。 */
  private lastAt: number | null = null

  constructor(options: HysteresisOptions = DEFAULT_HYSTERESIS) {
    this.options = options
  }

  /**
   * 喂入当前窗口对应的目标档位。
   *
   * 返回 `null` = 本次不切换；返回档位 = 该切了。
   *
   * `now` 可以喂自己的时钟（测试用）—— 传了就按它算增量。
   */
  update(target: ScalePreset | null, now?: number): ScalePreset | null {
    const at = now ?? Date.now()
    if (this.lastAt !== null) {
      const delta = at - this.lastAt
      if (delta > 0) {
        this.held += delta
      }
    }
    this.lastAt = at
    if (!target) {
      this.candidate = null
      this.held = 0
      return null
    }
    // 已经是这一档了 → 清掉候选，什么都不做。
    if (this.current && target.w === this.current.w && target.h === this.current.h) {
      this.candidate = null
      this.held = 0
      return null
    }
    // 候选变了 → 重新计时。
    if (!this.candidate || target.w !== this.candidate.w || target.h !== this.candidate.h) {
      this.candidate = target
      this.held = 0
      return null
    }
    // 升档要快，降档要慢。
    const rising = this.current === null || target.w > this.current.w
    const need = rising ? this.options.riseMs : this.options.fallMs
    if (this.held < need) {
      return null
    }
    this.current = target
    this.candidate = null
    this.held = 0
    return target
  }

  /** 当前已生效的档位。 */
  currentPreset(): ScalePreset | null {
    return this.current
  }

  /**
   * 重新开始（换会话 / 换策略时调用）。
   *
   * **直接钉死当前档位** —— 后面的迟滞从「这一档」开始算，
   * 不用再等一次「升档迟滞」才认它。
   */
  reset(preset: ScalePreset | null): void {
    this.current = preset
    this.candidate = null
    this.held = 0
    this.lastAt = null
  }
}

/**
 * 显示适配的画布尺寸。
 *
 * - `fit`：完整显示（保持宽高比，letterbox）；
 * - `fill`：铺满（保持宽高比，裁掉超出部分）；
 * - `actual`：1:1 原始像素；
 * - number：按百分比缩放。
 */
export function fitModeFor(
  mode: FitMode,
  canvasW: number,
  canvasH: number,
  videoW: number,
  videoH: number,
): { width: number; height: number } {
  if (videoW <= 0 || videoH <= 0 || canvasW <= 0 || canvasH <= 0) {
    return { width: canvasW, height: canvasH }
  }
  if (mode === 'actual') {
    return { width: videoW, height: videoH }
  }
  if (typeof mode === 'number') {
    return {
      width: Math.round(videoW * mode),
      height: Math.round(videoH * mode),
    }
  }
  if (mode === 'fill') {
    // 铺满：取最大缩放比（会裁掉超出部分）。
    const fillScale = Math.max(canvasW / videoW, canvasH / videoH)
    return {
      width: Math.round(videoW * fillScale),
      height: Math.round(videoH * fillScale),
    }
  }
  // 完整显示：取最小缩放比（letterbox）。
  const scale = Math.min(canvasW / videoW, canvasH / videoH)
  return {
    width: Math.round(videoW * scale),
    height: Math.round(videoH * scale),
  }
}
