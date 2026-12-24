/**
 * 串流光标的纯函数：位置校正、形状缓存、形状转图片。
 *
 * **抽成纯函数是为了能在 vitest 里测** —— WebCodecs 与画布在 jsdom 里
 * 都不存在，但「本地预测与远端校正怎么合并」恰恰是光标跟不跟手的关键。
 */
import type { RemoteCursorShape, RemoteCursorState } from './types'

export type { RemoteCursorShape, RemoteCursorState }

/**
 * 把光标位置夹进画面范围。
 *
 * 画面尺寸未知（还没解出第一帧）时原样返回。
 */
export function clampCursorPosition(
  state: RemoteCursorState,
  width: number,
  height: number,
): RemoteCursorState {
  if (width <= 0 || height <= 0) {
    return state
  }
  return {
    ...state,
    x: Math.max(0, Math.min(width - 1, Math.floor(state.x))),
    y: Math.max(0, Math.min(height - 1, Math.floor(state.y))),
  }
}

/**
 * 本地预测位置与远端校正的合并。
 *
 * **偏差小**：就地校正（远端位置才是真的）。
 * **偏差大**：保持本地预测 —— 远端位置可能是刚被别的程序挪过的，
 * 或者本地收到一个远端还没追上的旧位置；硬跳会让光标抽搐。
 */
export function reconcileCursor(
  local: { x: number; y: number },
  remote: { x: number; y: number },
  maxDrift: number,
): { x: number; y: number; snapped: boolean } {
  const drift = Math.max(Math.abs(remote.x - local.x), Math.abs(remote.y - local.y))
  if (drift <= maxDrift) {
    return { x: remote.x, y: remote.y, snapped: true }
  }
  return { x: local.x, y: local.y, snapped: false }
}

/** 光标形状缓存（按编号）。 */
export class CursorShapeCache {
  private readonly shapes = new Map<number, RemoteCursorShape>()

  /** 取形状（没有返回 `null`）。 */
  get(shapeId: number): RemoteCursorShape | null {
    return this.shapes.get(shapeId) ?? null
  }

  /** 存形状。 */
  put(shape: RemoteCursorShape): void {
    this.shapes.set(shape.shapeId, shape)
  }

  /** 清空（换会话时调）。 */
  clear(): void {
    this.shapes.clear()
  }
}

/**
 * 把 RGBA 像素画成 PNG 的 data URL（给叠加层的 `<img>` 用）。
 *
 * **手写 PNG 编码**：不引第三方依赖（仓库约定），而且只需要
 * 8 位 RGBA 非隔行 —— 几十行就够。
 */
export function shapeDataUrl(shape: RemoteCursorShape): string {
  if (shape.width <= 0 || shape.height <= 0) {
    return ''
  }
  return `data:image/png;base64,${encodePng(shape.width, shape.height, shape.rgba)}`
}

/** CRC32 表（PNG 用）。 */
const crcTable = (() => {
  const table = new Uint32Array(256)
  for (let n = 0; n < 256; n += 1) {
    let c = n
    for (let k = 0; k < 8; k += 1) {
      c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1
    }
    table[n] = c >>> 0
  }
  return table
})()

/** CRC32。 */
function crc32(bytes: Uint8Array): number {
  let c = 0xffffffff
  for (const byte of bytes) {
    c = crcTable[(c ^ byte) & 0xff]! ^ (c >>> 8)
  }
  return (c ^ 0xffffffff) >>> 0
}

/** 大端写入 u32。 */
function pushU32(out: number[], value: number): void {
  out.push((value >>> 24) & 0xff, (value >>> 16) & 0xff, (value >>> 8) & 0xff, value & 0xff)
}

/** Adler-32（zlib 用）。 */
function adler32(bytes: Uint8Array): number {
  let a = 1
  let b = 0
  for (const byte of bytes) {
    a = (a + byte) % 65521
    b = (b + a) % 65521
  }
  return ((b << 16) | a) >>> 0
}

/** 把字节数组拼到输出后面。 */
function appendBytes(out: number[], bytes: Uint8Array): void {
  for (const byte of bytes) {
    out.push(byte)
  }
}

/** 拼一个 PNG 块（长度 + 类型 + 数据 + CRC）。 */
function pngChunk(type: string, data: Uint8Array): number[] {
  const out: number[] = []
  pushU32(out, data.length)
  const typeBytes = [...type].map((c) => c.charCodeAt(0))
  for (const byte of typeBytes) {
    out.push(byte)
  }
  appendBytes(out, data)
  const crcInput = new Uint8Array(typeBytes.length + data.length)
  crcInput.set(typeBytes, 0)
  crcInput.set(data, typeBytes.length)
  pushU32(out, crc32(crcInput))
  return out
}

/** 编码 8 位 RGBA 的 PNG（无隔行）。 */
function encodePng(width: number, height: number, rgba: Uint8Array): string {
  const w = Math.max(1, Math.floor(width))
  const h = Math.max(1, Math.floor(height))
  // 每行前面加一个过滤器字节（0 = None）。
  const raw = new Uint8Array(h * (w * 4 + 1))
  for (let y = 0; y < h; y += 1) {
    const rowStart = y * (w * 4 + 1)
    raw[rowStart] = 0
    const from = y * w * 4
    const available = Math.max(0, Math.min(w * 4, rgba.length - from))
    if (available > 0) {
      raw.set(rgba.subarray(from, from + available), rowStart + 1)
    }
  }
  // zlib：用 stored（不压缩）块，够用且不用引 zlib 库。
  const zlib: number[] = [0x78, 0x01]
  const maxBlock = 65535
  for (let offset = 0; offset < raw.length; offset += maxBlock) {
    const block = raw.subarray(offset, Math.min(offset + maxBlock, raw.length))
    const last = offset + maxBlock >= raw.length ? 1 : 0
    zlib.push(last, block.length & 0xff, (block.length >>> 8) & 0xff)
    zlib.push(~block.length & 0xff, (~block.length >>> 8) & 0xff)
    appendBytes(zlib, block)
  }
  pushU32(zlib, adler32(raw))

  const ihdr = new Uint8Array(13)
  ihdr[0] = (w >>> 24) & 0xff
  ihdr[1] = (w >>> 16) & 0xff
  ihdr[2] = (w >>> 8) & 0xff
  ihdr[3] = w & 0xff
  ihdr[4] = (h >>> 24) & 0xff
  ihdr[5] = (h >>> 16) & 0xff
  ihdr[6] = (h >>> 8) & 0xff
  ihdr[7] = h & 0xff
  ihdr[8] = 8 // 位深
  ihdr[9] = 6 // 颜色类型 6 = RGBA
  ihdr[10] = 0
  ihdr[11] = 0
  ihdr[12] = 0

  const bytes: number[] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
  for (const byte of pngChunk('IHDR', ihdr)) {
    bytes.push(byte)
  }
  for (const byte of pngChunk('IDAT', new Uint8Array(zlib))) {
    bytes.push(byte)
  }
  for (const byte of pngChunk('IEND', new Uint8Array(0))) {
    bytes.push(byte)
  }

  return bytesToBase64(new Uint8Array(bytes))
}

/** 字节数组转 base64（手写，避免环境差异）。 */
function bytesToBase64(bytes: Uint8Array): string {
  const chars = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/'
  let out = ''
  for (let i = 0; i < bytes.length; i += 3) {
    const b0 = bytes[i]!
    const b1 = bytes[i + 1] ?? 0
    const b2 = bytes[i + 2] ?? 0
    const triple = (b0 << 16) | (b1 << 8) | b2
    out += chars[(triple >>> 18) & 0x63]
    out += chars[(triple >>> 12) & 0x63]
    out += i + 1 < bytes.length ? chars[(triple >>> 6) & 0x63] : '='
    out += i + 2 < bytes.length ? chars[triple & 0x63] : '='
  }
  return out
}

/** base64 字符的数值。 */
function base64Value(code: number): number {
  if (code >= 65 && code <= 90) {
    return code - 65
  }
  if (code >= 97 && code <= 122) {
    return code - 71
  }
  if (code >= 48 && code <= 57) {
    return code + 4
  }
  if (code === 43) {
    return 62
  }
  if (code === 47) {
    return 63
  }
  return 0
}

/**
 * base64 文本转字节。
 *
 * 平台桥接把光标形状的像素传过来时用（Rust 侧发的是 base64 字符串 ——
 * 32×32 的光标是 4 KB 原始像素，序列化成 JSON 数组会有几万个数字）。
 */
export function base64ToBytes(text: string): Uint8Array {
  const clean = text.replace(/[^A-Za-z0-9+/]/g, '')
  const out = new Uint8Array(Math.floor((clean.length * 3) / 4))
  let index = 0
  for (let i = 0; i < clean.length; i += 4) {
    const triple =
      (base64Value(clean.charCodeAt(i)) << 18) |
      (base64Value(clean.charCodeAt(i + 1)) << 12) |
      (base64Value(clean.charCodeAt(i + 2)) << 6) |
      base64Value(clean.charCodeAt(i + 3))
    out[index] = (triple >>> 16) & 0xff
    index += 1
    if (index < out.length) {
      out[index] = (triple >>> 8) & 0xff
      index += 1
    }
    if (index < out.length) {
      out[index] = triple & 0xff
      index += 1
    }
  }
  return out
}
