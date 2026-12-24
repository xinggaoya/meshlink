/**
 * 会话质量诊断（延迟归因）。
 *
 * **纯函数**：输入一段窗口的反馈数据，输出实际帧率、丢帧数、解码耗时、
 * 队列延迟与一句话归因结论。可单测。
 *
 * ## 数据从哪来
 *
 * 主控端的 `startFeedbackLoop` 每 500 ms 往被控端发一次 `Feedback`：
 * `recv_frames` / `lost_frames` 是**累计值**，`dec_ms` / `queue_ms` 是
 * **本周期**的值。归因要用的是「这一段里掉了多少帧」—— 所以先算增量。
 *
 * ## 归因优先级
 *
 * 1. 队列延迟高且有丢帧 → 链路拥塞（网络）；
 * 2. 解码耗时高 → 主控端解码吃力（本机性能）；
 * 3. 实际帧率明显低于目标 → 被控端编码跟不上；
 * 4. 其余 → 正常。
 *
 * **第一个命中的就返回** —— 同时满足多个时，按上面的顺序取最靠前的那个。
 */

/** 反馈里的累计计数（与 `RemoteFeedback` 的前两个字段同形状）。 */
export interface FeedbackCounters {
  /** 累计收到的帧数。 */
  recv_frames: number
  /** 累计丢掉的帧数。 */
  lost_frames: number
}

/** 两次累计值之间的增量。 */
export interface FeedbackDelta {
  /** 这一段收到的帧数。 */
  recv_frames: number
  /** 这一段丢掉的帧数。 */
  lost_frames: number
}

/** 一段窗口的观测。 */
export interface QualityWindow {
  /** 窗口起点的累计值。 */
  prev: FeedbackCounters
  /** 窗口终点的累计值。 */
  curr: FeedbackCounters
  /** 窗口时长（毫秒）。 */
  durationMs: number
  /** 本周期解码一帧的耗时（毫秒）。 */
  decMs: number
  /** 本周期解码队列的延迟（毫秒）。 */
  queueMs: number
  /** 目标帧率。 */
  targetFps: number
  /**
   * **外部指定的实测帧率**（可选）。
   *
   * **为什么要有**：界面自己数的是「画到画布的帧率」——
   * 浏览器**后台标签页会把 `requestAnimationFrame` 降到每秒 1~3 帧**，
   * 拿它判断「被控端跟不上」⇒ **误判** ⇒ 白白触发自动降质。
   * 传「网络侧的真实收帧率」（守护进程统计的）就绕开了浏览器节流。
   */
  fpsOverride?: number
}

/** 归因结论。 */
export type QualityVerdict =
  | '链路拥塞'
  | '主控端解码吃力'
  | '被控端编码跟不上'
  | '正常'

/** 诊断结果。 */
export interface QualityReport {
  /** 实际帧率（这一段收到的帧 / 窗口时长）。 */
  fps: number
  /** 这一段丢掉的帧数。 */
  lostFrames: number
  /** 解码耗时（毫秒）。 */
  decMs: number
  /** 队列延迟（毫秒）。 */
  queueMs: number
  /** 归因结论。 */
  verdict: QualityVerdict
}

/** 队列延迟超过这个值（毫秒）就认为是链路堵了。 */
export const CONGESTED_QUEUE_MS = 150

/** 解码一帧超过这个值（毫秒）就认为是主控端解码吃力。 */
export const SLOW_DECODE_MS = 30

/** 实际帧率低于目标的这个比例就认为被控端跟不上。 */
export const LOW_FPS_RATIO = 0.7

/**
 * 累计值转增量。
 *
 * **计数回退时按 0 算**（重连后累计值从头开始）—— 负的增量会让帧率变成负数，
 * 归因也会跟着错。
 */
export function feedbackDelta(
  prev: FeedbackCounters,
  curr: FeedbackCounters,
): FeedbackDelta {
  return {
    recv_frames: Math.max(0, curr.recv_frames - prev.recv_frames),
    lost_frames: Math.max(0, curr.lost_frames - prev.lost_frames),
  }
}

/**
 * 给这一段窗口下归因结论。
 *
 * 参数是**已经算好增量**的数值（帧率、丢帧数、耗时）。
 */
export function attributeQuality(input: {
  /** 实际帧率。 */
  fps: number
  /** 这一段丢掉的帧数。 */
  lostFrames: number
  /** 解码耗时（毫秒）。 */
  decMs: number
  /** 队列延迟（毫秒）。 */
  queueMs: number
  /** 目标帧率。 */
  targetFps: number
  /**
   * **外部指定的实测帧率**（可选）。
   *
   * **为什么要有**：界面自己数的是「画到画布的帧率」——
   * 而浏览器的**后台标签页会把 `requestAnimationFrame` 降到每秒 1~3 帧**，
   * 拿它判断「被控端跟不上」⇒ **误判** ⇒ 白白触发自动降质。
   *
   * 传进来「网络侧的真实收帧率」（守护进程统计的）就绕开了浏览器节流。
   */
  fpsOverride?: number
}): QualityVerdict {
  // 链路堵了：队列堆着、还掉了帧 —— 这是网络的问题。
  if (input.queueMs > CONGESTED_QUEUE_MS && input.lostFrames > 0) {
    return '链路拥塞'
  }
  // 本机解码慢：画面在主控端就解不动了。
  if (input.decMs > SLOW_DECODE_MS) {
    return '主控端解码吃力'
  }
  // 帧率明显不够：被控端编码跟不上（目标帧率是 0 时无从比较）。
  //
  // **优先用外部给的实测帧率**（见 `fpsOverride`）—— 界面自己的计数
  // 会被浏览器的后台节流污染。
  const fps = input.fpsOverride ?? input.fps
  if (input.targetFps > 0 && fps < input.targetFps * LOW_FPS_RATIO) {
    return '被控端编码跟不上'
  }
  return '正常'
}

/**
 * 算一段窗口的质量报告。
 *
 * 帧率按「这一段收到的帧 / 窗口时长」算；窗口时长为 0 时帧率按 0 算
 * （除零会得到 `NaN`，那会让归因永远不命中）。
 */
export function analyzeQuality(window: QualityWindow): QualityReport {
  const delta = feedbackDelta(window.prev, window.curr)
  const seconds = window.durationMs / 1000
  const fps = seconds > 0 ? delta.recv_frames / seconds : 0
  return {
    fps: window.fpsOverride ?? fps,
    lostFrames: delta.lost_frames,
    decMs: window.decMs,
    queueMs: window.queueMs,
    verdict: attributeQuality({
      fps,
      fpsOverride: window.fpsOverride,
      lostFrames: delta.lost_frames,
      decMs: window.decMs,
      queueMs: window.queueMs,
      targetFps: window.targetFps,
    }),
  }
}
