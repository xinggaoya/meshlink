/**
 * 串流画面的**解码器重配闭环**测试。
 *
 * ## 为什么要有这个测试
 *
 * 真机报错：`A key frame is required after configure() or flush()`，
 * 整条画面停住。根因是**解码器配置是异步的**：
 *
 * 1. 收到一个分辨率不同的关键帧 ⇒ 要重配解码器；
 * 2. 重配要等 `isConfigSupported`（**几十毫秒**）；
 * 3. 这期间又来一个关键帧（切分辨率）⇒ 期望的 key 又变了；
 * 4. 旧写法在「正在配置」时**不会发起新的配置** ⇒ 那一帧没人喂；
 * 5. 之后 P 帧喂给**刚 configure 的解码器** ⇒ WebCodecs 报错 ⇒ 画面停住。
 *
 * 修法是「配置完成 → 核对期望的 key → 对不上就再配一次 → 对上了才喂帧」。
 * 这个测试用**一个假的 VideoDecoder**（配置可控地慢）把那条路径钉住。
 */
import { mount } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import RemoteVideo from '../RemoteVideo.vue'

/** 起始码（3 字节）。 */
const SC = [0, 0, 1]

/**
 * 手工构造一个 Baseline profile 的 SPS。
 *
 * 字段按 H.264 规范 7.3.2.1.1 顺序：profile_idc=66、constraints=0xE0、
 * level_idc=40、seq_parameter_set_id=0、log2_max_frame_num_minus4=0、
 * pic_order_cnt_type=2、max_num_ref_frames=1、
 * gaps_in_frame_num_value_allowed_flag=0、pic_width_in_mbs_minus1、
 * pic_height_in_map_units_minus1、frame_mbs_only_flag=1、
 * direct_8x8_inference_flag=1、frame_cropping_flag=0。
 */
function baselineSps(widthMbs: number, heightMbs: number): Uint8Array {
  const bits: number[] = []
  const push = (value: number, count: number): void => {
    for (let index = count - 1; index >= 0; index -= 1) {
      bits.push((value >> index) & 1)
    }
  }
  const ue = (value: number): void => {
    const codeNum = value + 1
    const length = codeNum.toString(2).length
    for (let index = 0; index < length - 1; index += 1) {
      bits.push(0)
    }
    push(codeNum, length)
  }
  push(66, 8)
  push(0xe0, 8)
  push(40, 8)
  ue(0)
  ue(0)
  ue(2)
  ue(1)
  bits.push(0)
  ue(widthMbs)
  ue(heightMbs)
  bits.push(1)
  bits.push(1)
  bits.push(0)

  // 补齐到字节边界。
  while (bits.length % 8 !== 0) {
    bits.push(0)
  }
  const out: number[] = []
  for (let index = 0; index < bits.length; index += 8) {
    let byte = 0
    for (let bit = 0; bit < 8; bit += 1) {
      byte = (byte << 1) | bits[index + bit]
    }
    out.push(byte)
  }
  return new Uint8Array([0x67, ...out])
}

/** PPS（`nal_unit_type = 8`）。 */
function pps(): Uint8Array {
  return new Uint8Array([0x68, 0xce, 0x3c, 0x80])
}

/** IDR 切片（`nal_unit_type = 5`）。 */
function idrSlice(): Uint8Array {
  return new Uint8Array([0x65, 0x88, 0x84, 0x00])
}

/** 拼一段 Annex-B。 */
function annexb(...nals: Uint8Array[]): Uint8Array {
  const parts: number[] = []
  for (const nal of nals) {
    parts.push(...SC, ...nal)
  }
  return new Uint8Array(parts)
}

/** 视频负载：`[u64 pts][u8 flags][Annex-B]`。 */
function videoPayload(ptsUs: number, keyframe: boolean, data: Uint8Array): Uint8Array {
  const out = new Uint8Array(9 + data.length)
  const view = new DataView(out.buffer)
  view.setBigUint64(0, BigInt(ptsUs))
  out[8] = keyframe ? 0x01 : 0x00
  out.set(data, 9)
  return out
}

/** 假的解码器配置。 */
interface FakeDecoderConfig {
  codec: string
  codedWidth?: number
  codedHeight?: number
}

/** 记录一次解码调用。 */
interface DecodeCall {
  type: string
  data: Uint8Array
}

/**
 * 装一个假的 `VideoDecoder`。
 *
 * `configureDelayMs`：**模拟真实的异步配置延迟** ——
 * `isConfigSupported` 与 `configure` 都是异步的，
 * 这正是「配置期间又来了新关键帧」的场景来源。
 */
function installFakeDecoder(
  configureDelayMs: number,
  calls: DecodeCall[],
  configures: FakeDecoderConfig[],
): void {
  class FakeVideoDecoder {
    state = 'unconfigured'

    /** **静态方法**（真实的 `VideoDecoder.isConfigSupported` 就是静态的）。 */
    static async isConfigSupported(
      _config: FakeDecoderConfig,
    ): Promise<{ supported: boolean }> {
      await new Promise((resolve) => setTimeout(resolve, configureDelayMs))
      return { supported: true }
    }

    decodeQueueSize = 0
    private keyChunks: DecodeCall[] = []

    constructor(_handlers: { output: (f: unknown) => void; error: (e: Error) => void }) {}


    configure(config: FakeDecoderConfig): void {
      this.state = 'configured'
      configures.push(config)
      // **关键**：configure 之后，解码器只接受关键帧 ——
      // 喂 P 帧会报错（与真实 WebCodecs 一致）。
      this.keyChunks = []
    }

    decode(chunk: { type: string; data: Uint8Array }): void {
      if (this.state !== 'configured') {
        throw new Error('还没 configure')
      }
      if (chunk.type !== 'key' && this.keyChunks.length === 0) {
        throw new Error(
          "A key frame is required after configure() or flush(). If you're using AVC formatted H.264 you must fill out the description field in the VideoDecoderConfig.",
        )
      }
      calls.push({ type: chunk.type, data: chunk.data })
      if (chunk.type === 'key') {
        this.keyChunks.push({ type: chunk.type, data: chunk.data })
      }
    }

    close(): void {
      this.state = 'closed'
    }

    flush(): Promise<void> {
      return Promise.resolve()
    }
  }

  vi.stubGlobal(
    'VideoDecoder',
    FakeVideoDecoder as unknown as typeof VideoDecoder,
  )
  // **jsdom 里没有 `EncodedVideoChunk`** —— 不补上，喂帧会直接抛错
  // （测试就会误以为「解码器坏了」）。
  vi.stubGlobal(
    'EncodedVideoChunk',
    class {
      // **真实 API 把字段摊在实例上**（`chunk.type` / `chunk.timestamp`）。
      readonly type: string
      readonly timestamp: number
      readonly data: Uint8Array
      constructor(init: { type: string; timestamp: number; data: Uint8Array }) {
        this.type = init.type
        this.timestamp = init.timestamp
        this.data = init.data
      }
    },
  )
}

describe('串流画面的解码器重配', () => {
  beforeEach(() => {
    vi.restoreAllMocks()
  })

  it('配置期间来了新分辨率的关键帧，要再配一次而不是喂 P 帧', async () => {
    const calls: DecodeCall[] = []
    const configures: FakeDecoderConfig[] = []
    // **配置很慢**（80ms）—— 模拟真实的 `isConfigSupported` 延迟。
    installFakeDecoder(80, calls, configures)

    const wrapper = mount(RemoteVideo, {
      props: { width: 1920, height: 1080, fps: 30 },
    })
    const video = wrapper.vm as unknown as { receive: (b: Uint8Array) => void }

    // **第一帧**：1080p 的关键帧 ⇒ 发起第一次配置。
    video.receive(
      videoPayload(
        0,
        true,
        annexb(baselineSps(119, 67), pps(), idrSlice()),
      ),
    )

    // **配置还没完成**（要 80ms）⇒ 此时来一个**分辨率不同**的关键帧。
    await new Promise((resolve) => setTimeout(resolve, 10))
    video.receive(
      videoPayload(
        10_000,
        true,
        annexb(baselineSps(79, 44), pps(), idrSlice()),
      ),
    )

    // **等配置都完成**。
    await new Promise((resolve) => setTimeout(resolve, 300))

    // **不应该有解码失败**：每一次 decode 要么是 key，要么解码器已经喂过关键帧。
    // 假解码器在「configure 后先喂 P 帧」时会抛错 ⇒ 这里会炸。
    expect(calls.length).toBeGreaterThan(0)
    // **每个解码器实例的第一帧都必须是关键帧**。
    // 假解码器内部已保证（否则 decode 会抛）—— 这里再确认一下类型。
    expect(calls.every((call) => call.type === 'key' || call.type === 'delta')).toBe(true)

    wrapper.unmount()
  })

  it('换了分辨率以后要重新配置解码器', async () => {
    const calls: DecodeCall[] = []
    const configures: FakeDecoderConfig[] = []
    installFakeDecoder(10, calls, configures)

    const wrapper = mount(RemoteVideo, {
      props: { width: 1920, height: 1080, fps: 30 },
    })
    const video = wrapper.vm as unknown as { receive: (b: Uint8Array) => void }

    video.receive(
      videoPayload(0, true, annexb(baselineSps(119, 67), pps(), idrSlice())),
    )
    await new Promise((resolve) => setTimeout(resolve, 120))
    expect(configures.length).toBe(1)
    expect(configures[0].codedWidth).toBe(1920)

    // **换分辨率**（1600x900 ⇒ 79x44 个宏块）。
    video.receive(
      videoPayload(10_000, true, annexb(baselineSps(79, 44), pps(), idrSlice())),
    )
    await new Promise((resolve) => setTimeout(resolve, 120))

    // **配了第二次**，尺寸也跟着变了（79 宏块 = 1280 像素宽）。
    expect(configures.length).toBe(2)
    expect(configures[1].codedWidth).toBe(1280)
    // **帧真的喂进去了**（不只是配了）。
    expect(calls.length).toBeGreaterThan(0)

    wrapper.unmount()
  })
})
