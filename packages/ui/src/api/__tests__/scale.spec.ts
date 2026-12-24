import { describe, expect, it } from 'vitest'

import {
  fitModeFor,
  ScaleHysteresis,
  SCALE_PRESETS,
  snapToPreset,
} from '../scale'

describe('档位吸附', () => {
  it('向上吸附到不低于窗口的最小档', () => {
    // 1900 → 1920×1080
    const preset = snapToPreset(1900, 1069)
    expect(preset?.w).toBe(1920)
    expect(preset?.h).toBe(1080)
  })

  it('1000 → 1280×720', () => {
    const preset = snapToPreset(1000, 563)
    expect(preset?.w).toBe(1280)
    expect(preset?.h).toBe(720)
  })

  it('超过最大档时返回最大档', () => {
    const preset = snapToPreset(5000, 3000)
    expect(preset?.w).toBe(3840)
    expect(preset?.h).toBe(2160)
  })

  it('尺寸太小（低于最小档）时返回最小档', () => {
    const preset = snapToPreset(100, 60)
    expect(preset?.w).toBe(854)
    expect(preset?.h).toBe(480)
  })

  it('尺寸非法时返回 null', () => {
    expect(snapToPreset(0, 0)).toBeNull()
  })
})

describe('档位迟滞', () => {
  it('连续在高档位才升档', () => {
    const hysteresis = new ScaleHysteresis({ riseMs: 300, fallMs: 1000 })
    const target = SCALE_PRESETS[1]!
    // 第一次只记着，不立刻升。
    expect(hysteresis.update(target)).toBeNull()
    // 时间没到也不升。
    expect(hysteresis.update(target, 100)).toBeNull()
    // 时间到了才升。
    expect(hysteresis.update(target, 400)).toEqual(target)
  })

  it('降档要更久', () => {
    const hysteresis = new ScaleHysteresis({ riseMs: 300, fallMs: 1000 })
    const high = SCALE_PRESETS[1]!
    const low = SCALE_PRESETS[3]!
    hysteresis.update(high, 0)
    // 降档：400ms 不够。
    expect(hysteresis.update(low, 400)).toBeNull()
    // 1200ms 才降。
    expect(hysteresis.update(low, 1200)).toEqual(low)
  })

  it('目标来回抖动时不切换', () => {
    const hysteresis = new ScaleHysteresis({ riseMs: 300, fallMs: 1000 })
    const high = SCALE_PRESETS[1]!
    const low = SCALE_PRESETS[3]!
    hysteresis.update(high, 0)
    expect(hysteresis.update(low, 100)).toBeNull()
    expect(hysteresis.update(high, 200)).toBeNull()
    expect(hysteresis.update(low, 300)).toBeNull()
  })
})

describe('档位迟滞的重置', () => {
  it('重置后新档位立刻生效', () => {
    const hysteresis = new ScaleHysteresis({ riseMs: 300, fallMs: 1000 })
    const high = SCALE_PRESETS[1]!
    const low = SCALE_PRESETS[3]!
    hysteresis.reset(high)
    expect(hysteresis.currentPreset()).toEqual(high)
    // 重置后降档仍然要等够时间。
    expect(hysteresis.update(low, 0)).toBeNull()
    expect(hysteresis.update(low, 1200)).toEqual(low)
  })

  it('重置为 null 后第一次只记着候选', () => {
    const hysteresis = new ScaleHysteresis({ riseMs: 300, fallMs: 1000 })
    hysteresis.reset(null)
    const target = SCALE_PRESETS[1]!
    expect(hysteresis.update(target, 0)).toBeNull()
    expect(hysteresis.update(target, 400)).toEqual(target)
  })
})

describe('显示适配', () => {
  it('完整显示时保持宽高比', () => {
    const size = fitModeFor('fit', 1600, 900, 1920, 1080)
    expect(size.width).toBe(1600)
    expect(size.height).toBe(900)
  })

  it('1:1 时用原始像素', () => {
    const size = fitModeFor('actual', 1600, 900, 1920, 1080)
    expect(size.width).toBe(1920)
    expect(size.height).toBe(1080)
  })

  it('缩放百分比按比例放大', () => {
    const size = fitModeFor(1.5, 1600, 900, 1920, 1080)
    expect(size.width).toBe(2880)
    expect(size.height).toBe(1620)
  })
})
