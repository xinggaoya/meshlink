import { describe, expect, it } from 'vitest'

import {
  base64ToBytes,
  clampCursorPosition,
  CursorShapeCache,
  reconcileCursor,
  shapeDataUrl,
} from '../cursor'

describe('光标位置', () => {
  it('超出画面范围时要夹住', () => {
    const clamped = clampCursorPosition(
      { x: 9999, y: -5, shapeId: 1, visible: true },
      1920,
      1080,
    )
    expect(clamped.x).toBe(1919)
    expect(clamped.y).toBe(0)
  })

  it('画面尺寸未知时原样返回', () => {
    const state = { x: 100, y: 200, shapeId: 1, visible: true }
    expect(clampCursorPosition(state, 0, 0)).toEqual(state)
  })
})

describe('本地预测与远端校正', () => {
  it('偏差很小时就地校正', () => {
    const result = reconcileCursor({ x: 100, y: 200 }, { x: 103, y: 202 }, 8)
    expect(result.snapped).toBe(true)
    expect(result.x).toBe(103)
    expect(result.y).toBe(202)
  })

  it('偏差很大时保持本地预测不硬跳', () => {
    const result = reconcileCursor({ x: 100, y: 200 }, { x: 900, y: 900 }, 8)
    expect(result.snapped).toBe(false)
    expect(result.x).toBe(100)
    expect(result.y).toBe(200)
  })
})

describe('光标形状缓存', () => {
  it('按编号存取', () => {
    const cache = new CursorShapeCache()
    const shape = {
      shapeId: 3,
      width: 1,
      height: 1,
      hotX: 0,
      hotY: 0,
      rgba: new Uint8Array([1, 2, 3, 4]),
    }
    cache.put(shape)
    expect(cache.get(3)).toEqual(shape)
    expect(cache.get(4)).toBeNull()
  })

  it('清空后形状就没了', () => {
    const cache = new CursorShapeCache()
    cache.put({
      shapeId: 1,
      width: 1,
      height: 1,
      hotX: 0,
      hotY: 0,
      rgba: new Uint8Array([1, 2, 3, 4]),
    })
    cache.clear()
    expect(cache.get(1)).toBeNull()
  })
})

describe('形状转 data URL', () => {
  it('能生成 png 的 data URL', () => {
    const url = shapeDataUrl({
      shapeId: 1,
      width: 1,
      height: 1,
      hotX: 0,
      hotY: 0,
      rgba: new Uint8Array([255, 0, 0, 255]),
    })
    expect(url.startsWith('data:image/png;base64,')).toBe(true)
  })

  it('尺寸不对时不给 data URL', () => {
    expect(
      shapeDataUrl({
        shapeId: 1,
        width: 0,
        height: 0,
        hotX: 0,
        hotY: 0,
        rgba: new Uint8Array(),
      }),
    ).toBe('')
  })
})

describe('base64 与字节互转', () => {
  it('解出来的字节与原始一致', () => {
    const original = new Uint8Array([0, 1, 2, 250, 251, 252])
    // 用同一个编码器走一圈（base64 编码是内部函数，这里用已知的标准串验证解码）。
    expect(Array.from(base64ToBytes('AAEC+vv8'))).toEqual(Array.from(original))
  })

  it('空串解出空数组', () => {
    expect(base64ToBytes('').length).toBe(0)
  })
})
