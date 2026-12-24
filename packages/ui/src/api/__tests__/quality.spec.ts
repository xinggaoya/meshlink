/**
 * 会话质量归因的单元测试。
 *
 * **纯函数**：不碰界面、不碰桥接 —— 输入一段窗口的数据，输出结论。
 */
import { describe, expect, it } from 'vitest'

import {
  attributeQuality,
  analyzeQuality,
  feedbackDelta,
  type QualityWindow,
} from '../quality'

/** 造一段窗口（默认值给的是「一切正常」的情形）。 */
function windowOf(overrides: Partial<QualityWindow> = {}): QualityWindow {
  return {
    prev: { recv_frames: 0, lost_frames: 0 },
    curr: { recv_frames: 30, lost_frames: 0 },
    durationMs: 1000,
    decMs: 8,
    queueMs: 20,
    targetFps: 30,
    ...overrides,
  }
}

describe('会话质量归因', () => {
  it('累计值转增量', () => {
    const delta = feedbackDelta(
      { recv_frames: 100, lost_frames: 5 },
      { recv_frames: 130, lost_frames: 7 },
    )
    expect(delta).toEqual({ recv_frames: 30, lost_frames: 2 })
  })

  it('累计值回退时增量按 0 算（重连后计数从头开始）', () => {
    const delta = feedbackDelta(
      { recv_frames: 100, lost_frames: 5 },
      { recv_frames: 3, lost_frames: 0 },
    )
    expect(delta).toEqual({ recv_frames: 0, lost_frames: 0 })
  })

  it('队列延迟高且有丢帧 → 链路拥塞', () => {
    const report = analyzeQuality(
      windowOf({
        curr: { recv_frames: 30, lost_frames: 4 },
        queueMs: 200,
        decMs: 8,
      }),
    )
    expect(report.verdict).toBe('链路拥塞')
    expect(report.lostFrames).toBe(4)
  })

  it('队列延迟高但没丢帧 → 不算链路拥塞', () => {
    const report = analyzeQuality(windowOf({ queueMs: 200, decMs: 8 }))
    expect(report.verdict).not.toBe('链路拥塞')
  })

  it('解码耗时高 → 主控端解码吃力', () => {
    const report = analyzeQuality(windowOf({ decMs: 40, queueMs: 10 }))
    expect(report.verdict).toBe('主控端解码吃力')
  })

  it('实际帧率明显低于目标 → 被控端编码跟不上', () => {
    // 目标 30 fps，实际只到 10 fps（低于目标的 70%）。
    const report = analyzeQuality(
      windowOf({
        curr: { recv_frames: 10, lost_frames: 0 },
        durationMs: 1000,
        decMs: 8,
        queueMs: 10,
      }),
    )
    expect(report.fps).toBe(10)
    expect(report.verdict).toBe('被控端编码跟不上')
  })

  it('一切正常 → 正常', () => {
    const report = analyzeQuality(windowOf())
    expect(report.fps).toBe(30)
    expect(report.lostFrames).toBe(0)
    expect(report.decMs).toBe(8)
    expect(report.queueMs).toBe(20)
    expect(report.verdict).toBe('正常')
  })

  it('归因按优先级取第一个命中的', () => {
    // 三个条件同时命中 → 取最靠前的「链路拥塞」。
    expect(
      attributeQuality({
        fps: 1,
        lostFrames: 3,
        decMs: 90,
        queueMs: 300,
        targetFps: 30,
      }),
    ).toBe('链路拥塞')
    // 队列与丢帧都没命中，但解码慢 → 取「主控端解码吃力」。
    expect(
      attributeQuality({
        fps: 1,
        lostFrames: 0,
        decMs: 90,
        queueMs: 10,
        targetFps: 30,
      }),
    ).toBe('主控端解码吃力')
  })

  it('窗口时长为 0 时帧率按 0 算（不产生 NaN）', () => {
    const report = analyzeQuality(windowOf({ durationMs: 0 }))
    expect(report.fps).toBe(0)
    expect(Number.isNaN(report.fps)).toBe(false)
  })
})


describe('实测帧率可以外部指定', () => {
  /**
   * **浏览器后台标签页会把绘制帧率降到每秒 1~3 帧** ——
   * 拿它判断「被控端跟不上」会**误判**，白白触发自动降质。
   * 所以归因要用「网络侧的真实收帧率」。
   */
  it('外部给了实测帧率就以它为准', () => {
    const verdict = attributeQuality({
      // **界面自己数的帧率**：被浏览器节流到 2 fps。
      fps: 2,
      lostFrames: 0,
      decMs: 1,
      queueMs: 0,
      targetFps: 30,
      // **网络侧的真实帧率**：30 fps。
      fpsOverride: 30,
    })
    expect(verdict).toBe('正常')
  })

  it('没有外部帧率时退回自己的计数', () => {
    const verdict = attributeQuality({
      fps: 2,
      lostFrames: 0,
      decMs: 1,
      queueMs: 0,
      targetFps: 30,
    })
    expect(verdict).toBe('被控端编码跟不上')
  })

  it('分析报告里的帧率也用外部值', () => {
    const report = analyzeQuality({
      prev: { recv_frames: 0, lost_frames: 0 },
      curr: { recv_frames: 6, lost_frames: 0 },
      durationMs: 500,
      decMs: 1,
      queueMs: 0,
      targetFps: 30,
      fpsOverride: 30,
    })
    expect(report.fps).toBe(30)
    expect(report.verdict).toBe('正常')
  })
})
