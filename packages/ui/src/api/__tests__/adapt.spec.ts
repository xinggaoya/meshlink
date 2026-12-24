import { describe, expect, it } from 'vitest'

import {
  AdaptController,
  type AdaptInput,
  assessQuality,
  BITRATE_LADDER,
} from '../adapt'

/** 拥塞的窗口：队列积压且丢帧。 */
const CONGESTED: AdaptInput = {
  lostFrames: 5,
  queueMs: 200,
  decMs: 3,
  rttMs: 40,
  baselineRttMs: 40,
  targetFps: 30,
  actualFps: 30,
}

/** 一切正常的窗口。 */
const GOOD: AdaptInput = {
  lostFrames: 0,
  queueMs: 5,
  decMs: 3,
  rttMs: 40,
  baselineRttMs: 40,
  targetFps: 30,
  actualFps: 30,
}

/** 造一个控制器（阶梯与计划一致）。 */
function makeController(): AdaptController {
  return new AdaptController({
    bitrates: BITRATE_LADDER,
    scales: [1920, 1280, 960],
    riseWindows: 5,
  })
}

describe('拥塞判定', () => {
  it('队列积压且丢帧就是拥塞', () => {
    const action = assessQuality({
      lostFrames: 5,
      queueMs: 200,
      decMs: 3,
      rttMs: 40,
      baselineRttMs: 40,
      targetFps: 30,
      actualFps: 30,
    })
    expect(action.kind).toBe('lower-bitrate')
  })

  it('解码慢不是网络问题（降分辨率没用，要提示）', () => {
    const action = assessQuality({
      lostFrames: 0,
      queueMs: 10,
      decMs: 60,
      rttMs: 40,
      baselineRttMs: 40,
      targetFps: 30,
      actualFps: 30,
    })
    expect(action.kind).toBe('none')
  })

  it('RTT 暴涨也算拥塞', () => {
    const action = assessQuality({
      lostFrames: 0,
      queueMs: 10,
      decMs: 3,
      rttMs: 300,
      baselineRttMs: 40,
      targetFps: 30,
      actualFps: 30,
    })
    expect(action.kind).toBe('lower-bitrate')
  })

  it('一切正常时不动作', () => {
    const action = assessQuality({
      lostFrames: 0,
      queueMs: 5,
      decMs: 3,
      rttMs: 40,
      baselineRttMs: 40,
      targetFps: 30,
      actualFps: 30,
    })
    expect(action.kind).toBe('none')
  })

  it('只有丢帧、没有队列积压不算拥塞', () => {
    const action = assessQuality({ ...GOOD, lostFrames: 3 })
    expect(action.kind).toBe('none')
  })

  it('只有队列积压、没有丢帧不算拥塞', () => {
    const action = assessQuality({ ...GOOD, queueMs: 400 })
    expect(action.kind).toBe('none')
  })

  it('实际帧率明显低于目标算拥塞', () => {
    const action = assessQuality({ ...GOOD, actualFps: 12 })
    expect(action.kind).toBe('lower-bitrate')
  })

  it('RTT 基线为 0 时不因 RTT 判拥塞', () => {
    const action = assessQuality({ ...GOOD, rttMs: 300, baselineRttMs: 0 })
    expect(action.kind).toBe('none')
  })

  it('RTT 正好等于基线的两倍不算拥塞', () => {
    const action = assessQuality({ ...GOOD, rttMs: 80, baselineRttMs: 40 })
    expect(action.kind).toBe('none')
  })
})

describe('自适应控制器', () => {
  it('码率到最低后改降分辨率', () => {
    const controller = makeController()
    // 连续降码率直到最低。
    let action = controller.update(CONGESTED)
    expect(action.kind).toBe('lower-bitrate')
    action = controller.update(CONGESTED)
    expect(action.kind).toBe('lower-bitrate')
    // 已经最低了 → 降分辨率。
    action = controller.update(CONGESTED)
    expect(action.kind).toBe('lower-scale')
  })

  it('恢复要连续多个窗口才升', () => {
    const controller = makeController()
    // 连续 4 个窗口不升。
    for (let i = 0; i < 4; i += 1) {
      expect(controller.update(GOOD).kind).toBe('none')
    }
    // 第 5 个才升。
    expect(controller.update(GOOD).kind).toBe('raise')
  })

  it('手动设了码率就不自动调', () => {
    const controller = makeController()
    controller.setManualBitrate(8000)
    const action = controller.update(CONGESTED)
    // 用户选了档位，自动降质不碰码率。
    expect(action.kind).not.toBe('lower-bitrate')
    expect(action.kind).toBe('none')
  })

  it('手动设了码率后仍可降分辨率', () => {
    const controller = makeController()
    controller.setManualBitrate(8000)
    // 第一个拥塞窗口不动（降分辨率要重建编码器，得连着拥塞才动）。
    expect(controller.update(CONGESTED).kind).toBe('none')
    // 连着拥塞 → 降分辨率。
    expect(controller.update(CONGESTED).kind).toBe('lower-scale')
    expect(controller.currentScale()).toBe(1280)
  })

  it('手动模式下 currentBitrate 返回手动值', () => {
    const controller = makeController()
    controller.setManualBitrate(6000)
    expect(controller.currentBitrate()).toBe(6000)
    // 选回「自动」→ 回到阶梯当前档位。
    controller.clearManualBitrate()
    expect(controller.currentBitrate()).toBe(BITRATE_LADDER[2])
  })

  it('选回自动后恢复自动调码率', () => {
    const controller = makeController()
    controller.setManualBitrate(8000)
    expect(controller.update(CONGESTED).kind).not.toBe('lower-bitrate')
    controller.clearManualBitrate()
    expect(controller.update(CONGESTED).kind).toBe('lower-bitrate')
  })

  it('降分辨率后 currentScale 跟着变', () => {
    const controller = makeController()
    expect(controller.currentScale()).toBe(1920)
    controller.update(CONGESTED)
    controller.update(CONGESTED)
    controller.update(CONGESTED)
    expect(controller.currentScale()).toBe(1280)
  })

  it('升档先升分辨率，分辨率在最高才升码率', () => {
    const controller = makeController()
    // 先把码率降到最低、分辨率降一档。
    controller.update(CONGESTED)
    controller.update(CONGESTED)
    controller.update(CONGESTED)
    expect(controller.currentScale()).toBe(1280)
    const bitrateBefore = controller.currentBitrate()
    // 连续 5 个正常窗口 → 先升分辨率。
    for (let i = 0; i < 4; i += 1) {
      expect(controller.update(GOOD).kind).toBe('none')
    }
    expect(controller.update(GOOD).kind).toBe('raise')
    expect(controller.currentScale()).toBe(1920)
    expect(controller.currentBitrate()).toBe(bitrateBefore)
    // 再来一轮 → 分辨率已在最高，改升码率。
    for (let i = 0; i < 4; i += 1) {
      expect(controller.update(GOOD).kind).toBe('none')
    }
    expect(controller.update(GOOD).kind).toBe('raise')
    expect(controller.currentBitrate()).toBe(BITRATE_LADDER[3])
  })

  it('RTT 基线为 0 时控制器不降档', () => {
    const controller = makeController()
    const action = controller.update({ ...GOOD, rttMs: 300, baselineRttMs: 0 })
    expect(action.kind).toBe('none')
  })

  it('解码慢不触发降档', () => {
    const controller = makeController()
    const action = controller.update({ ...GOOD, decMs: 60 })
    expect(action.kind).toBe('none')
  })
})
