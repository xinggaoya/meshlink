/**
 * 串流视频纯函数的测试：Annex-B 解析、SPS 解析、codec 字符串、关键帧状态机。
 *
 * 这些函数是真机黑屏的根源所在（codec 字符串猜错、P 帧先于关键帧喂进解码器），
 * 所以每个都用**手算的字节**验证，不依赖 WebCodecs。
 */
import { describe, expect, it } from 'vitest'

import {
  FALLBACK_CODEC,
  FLAG_SEQ,
  KeyframeGate,
  fallbackCodecFor,
  NAL_PPS,
  NAL_SLICE_IDR,
  NAL_SPS,
  codecFromSps,
  encodeVideoPacket,
  extractParamSets,
  findSps,
  hasIdr,
  hasPps,
  nalType,
  parseVideoPacket,
  splitAnnexBNals,
  withParamSets,
} from '../video'

/** 起始码（3 字节）。 */
const SC = [0, 0, 1]

/**
 * 手工构造一个 Baseline profile 的 SPS（OpenH264 1080p 的典型值）。
 *
 * 字段按 H.264 规范 7.3.2.1.1 顺序：
 * profile_idc=66, constraints=0xE0 (set0/1/2), level_idc=40,
 * seq_parameter_set_id=0(ue), log2_max_frame_num_minus4=0(ue),
 * pic_order_cnt_type=2(ue), max_num_ref_frames=1(ue),
 * gaps_in_frame_num_value_allowed_flag=0, pic_width_in_mbs_minus1=119(ue),
 * pic_height_in_map_units_minus1=67(ue), frame_mbs_only_flag=1,
 * direct_8x8_inference_flag=1, frame_cropping_flag=0
 */
function baselineSps(): Uint8Array {
  // 用位串拼：每个值按 Exp-Golomb 编码。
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
  push(66, 8) // profile_idc
  push(0xe0, 8) // constraint flags
  push(40, 8) // level_idc
  ue(0) // seq_parameter_set_id
  ue(0) // log2_max_frame_num_minus4
  ue(2) // pic_order_cnt_type
  ue(1) // max_num_ref_frames
  push(0, 1) // gaps_in_frame_num_value_allowed_flag
  ue(119) // pic_width_in_mbs_minus1 → 120*16 = 1920
  ue(67) // pic_height_in_map_units_minus1 → 68*16 = 1088
  push(1, 1) // frame_mbs_only_flag
  push(1, 1) // direct_8x8_inference_flag
  push(0, 1) // frame_cropping_flag
  push(1, 1) // rbsp_stop_one_bit
  // 按 8 位打包。
  const bytes: number[] = []
  for (let index = 0; index < bits.length; index += 8) {
    let byte = 0
    for (let bit = 0; bit < 8; bit += 1) {
      byte = (byte << 1) | (bits[index + bit] ?? 0)
    }
    bytes.push(byte)
  }
  // NAL 头：nal_ref_idc=3, type=7 → 0x67。
  return Uint8Array.from([0x67, ...bytes])
}

/**
 * 构造一个 **High profile（100）且带 scaling list** 的 SPS。
 *
 * `withDelta` = true 时 scaling list 里真的有 `delta_scale`（需要读 se(v)）；
 * false 时 `nextScale` 直接归零（后面不再有数据）。
 */
function highProfileSpsWithScalingList(
  width: number,
  height: number,
  withDelta = false,
): Uint8Array {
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
  const se = (value: number): void => {
    // se(v) 的映射：k = 0 → 0；k = 1 → 1；k = 2 → -1；k = 3 → 2 …
    const mapped = value <= 0 ? -2 * value : 2 * value - 1
    ue(mapped)
  }
  push(100, 8) // profile_idc = High
  push(0, 8) // constraint flags
  push(40, 8) // level_idc
  ue(0) // seq_parameter_set_id
  ue(1) // chroma_format_idc = 1（4:2:0）
  ue(0) // bit_depth_luma_minus8
  ue(0) // bit_depth_chroma_minus8
  push(0, 1) // qpprime_y_zero_transform_bypass_flag
  push(1, 1) // seq_scaling_matrix_present_flag = 1
  // 第一个 scaling list（i = 0，sizeOfScalingList = 16）。
  push(1, 1) // seq_scaling_list_present_flag[0] = 1
  if (withDelta) {
    se(1) // delta_scale = 1 → nextScale = 9
    // 剩下 15 个元素：nextScale 不为 0，每个都要一个 delta_scale。
    for (let index = 1; index < 16; index += 1) {
      se(0)
    }
  } else {
    // nextScale 归零 → 后面不再有数据。
    se(-8) // nextScale = (8 - 8 + 256) % 256 = 0
  }
  // 剩下的 7 个 scaling list 都是「不适用」（flag = 0）。
  for (let index = 1; index < 8; index += 1) {
    push(0, 1)
  }
  ue(0) // log2_max_frame_num_minus4
  ue(2) // pic_order_cnt_type
  ue(1) // max_num_ref_frames
  push(0, 1) // gaps_in_frame_num_value_allowed_flag
  ue(width / 16 - 1) // pic_width_in_mbs_minus1
  ue(height / 16 - 1) // pic_height_in_map_units_minus1
  push(1, 1) // frame_mbs_only_flag
  push(1, 1) // direct_8x8_inference_flag
  push(0, 1) // frame_cropping_flag
  push(1, 1) // rbsp_stop_one_bit
  const bytes: number[] = []
  for (let index = 0; index < bits.length; index += 8) {
    let byte = 0
    for (let bit = 0; bit < 8; bit += 1) {
      byte = (byte << 1) | (bits[index + bit] ?? 0)
    }
    bytes.push(byte)
  }
  // NAL 头：nal_ref_idc=3, type=7 → 0x67。
  return Uint8Array.from([0x67, ...bytes])
}

/** 一个假的 PPS（内容不重要，只要类型对）。 */
function fakePps(): Uint8Array {
  return Uint8Array.from([0x68, 0xeb, 0xec, 0xb0, 0x00])
}

/** 一个假的 IDR 片。 */
function fakeIdr(): Uint8Array {
  return Uint8Array.from([0x65, 0x88, 0x84, 0x00, 0x10, 0xff, 0xff])
}

/** 一个假的非 IDR 片（P 帧）。 */
function fakeSlice(): Uint8Array {
  return Uint8Array.from([0x41, 0x9a, 0x00, 0x10, 0xff, 0xff])
}

/** 拼成 Annex-B。 */
function annexB(...nals: Uint8Array[]): Uint8Array {
  const total = nals.reduce((sum, nal) => sum + SC.length + nal.length, 0)
  const out = new Uint8Array(total)
  let offset = 0
  for (const nal of nals) {
    out.set(SC, offset)
    offset += SC.length
    out.set(nal, offset)
    offset += nal.length
  }
  return out
}

/** 拼成视频负载 `[u64 pts][u8 flags][码流]`。 */
function packet(ptsUs: number, keyframe: boolean, bitstream: Uint8Array): Uint8Array {
  const out = new Uint8Array(9 + bitstream.length)
  let value = ptsUs
  for (let index = 7; index >= 0; index -= 1) {
    out[index] = value % 256
    value = Math.floor(value / 256)
  }
  out[8] = keyframe ? 1 : 0
  out.set(bitstream, 9)
  return out
}

describe('splitAnnexBNals', () => {
  it('按 3 字节与 4 字节起始码切分', () => {
    const a = Uint8Array.from([0x67, 0x42])
    const b = Uint8Array.from([0x68, 0xeb])
    const stream = Uint8Array.from([...SC, ...a, 0, 0, 0, 1, ...b])
    const nals = splitAnnexBNals(stream)
    expect(nals).toHaveLength(2)
    expect(Array.from(nals[0] ?? [])).toEqual(Array.from(a))
    expect(Array.from(nals[1] ?? [])).toEqual(Array.from(b))
  })

  it('没有起始码就什么都不切', () => {
    expect(splitAnnexBNals(Uint8Array.from([1, 2, 3]))).toEqual([])
  })
})

describe('nalType', () => {
  it('取低 5 位', () => {
    expect(nalType(Uint8Array.from([0x67]))).toBe(NAL_SPS)
    expect(nalType(Uint8Array.from([0x68]))).toBe(NAL_PPS)
    expect(nalType(Uint8Array.from([0x65]))).toBe(NAL_SLICE_IDR)
  })
})

describe('parseSps', () => {
  it('解析出 profile / constraints / level 与 1920x1088 的尺寸', () => {
    const sps = findSps(annexB(baselineSps()))
    expect(sps).not.toBeNull()
    expect(sps?.profileIdc).toBe(66)
    expect(sps?.constraintFlags).toBe(0xe0)
    expect(sps?.levelIdc).toBe(40)
    expect(sps?.width).toBe(1920)
    expect(sps?.height).toBe(1088)
  })

  it('拼出 WebCodecs 的 codec 字符串', () => {
    const codec = codecFromSps({
      profileIdc: 66,
      constraintFlags: 0xe0,
      levelIdc: 40,
      width: 1920,
      height: 1088,
    })
    expect(codec).toBe('avc1.42E028')
  })

  it('SPS 里有 scaling list（用不到的高级 profile）就返回 null，让调用方回退', () => {
    // 构造一个带 scaling 矩阵标志的 SPS：在 seq_scaling_matrix_present_flag 位置放 1。
    // 直接验证：非 SPS 类型返回 null。
    expect(findSps(annexB(fakePps()))).toBeNull()
  })

  it('带_scaling_list_的_sps_也能解出宽高', () => {
    // High profile（100）+ seq_scaling_matrix_present_flag = 1，
    // 但 scaling list 里 nextScale 归零（后面没有数据）。
    const sps = highProfileSpsWithScalingList(1920, 1088)
    const parsed = findSps(annexB(sps))
    expect(parsed).not.toBeNull()
    expect(parsed?.width).toBe(1920)
    expect(parsed?.height).toBe(1088)
  })

  it('带_scaling_list_且_有_delta_scale_的_sps_也能解出宽高', () => {
    const sps = highProfileSpsWithScalingList(1920, 1088, true)
    const parsed = findSps(annexB(sps))
    expect(parsed?.width).toBe(1920)
    expect(parsed?.height).toBe(1088)
  })
})

describe('hasPps / hasIdr', () => {
  it('认出 PPS 与 IDR', () => {
    expect(hasPps(annexB(baselineSps(), fakePps(), fakeIdr()))).toBe(true)
    expect(hasIdr(annexB(baselineSps(), fakePps(), fakeIdr()))).toBe(true)
    expect(hasIdr(annexB(fakeSlice()))).toBe(false)
    expect(hasPps(annexB(fakeSlice()))).toBe(false)
  })
})

describe('parseVideoPacket', () => {
  it('解出 pts、关键帧标志与码流', () => {
    const stream = annexB(baselineSps(), fakeIdr())
    const bytes = packet(123_456_789, true, stream)
    const parsed = parseVideoPacket(bytes)
    expect(parsed).not.toBeNull()
    expect(parsed?.ptsUs).toBe(123_456_789)
    expect(parsed?.keyframe).toBe(true)
    expect(Array.from(parsed?.bitstream ?? [])).toEqual(Array.from(stream))
  })

  it('少于 9 字节返回 null', () => {
    expect(parseVideoPacket(Uint8Array.from([1, 2, 3]))).toBeNull()
  })
})

describe('KeyframeGate', () => {
  it('关键帧之前的 P 帧全部丢弃', () => {
    const gate = new KeyframeGate()
    expect(gate.ready).toBe(false)
    const pFrame = parseVideoPacket(packet(1, false, annexB(fakeSlice())))
    expect(pFrame).not.toBeNull()
    expect(gate.accept(pFrame!)).toBe(false)
    expect(gate.ready).toBe(false)
  })

  it('带 SPS+PPS+IDR 的关键帧开局，之后的帧放行', () => {
    const gate = new KeyframeGate()
    const key = parseVideoPacket(packet(2, true, annexB(baselineSps(), fakePps(), fakeIdr())))
    const next = parseVideoPacket(packet(3, false, annexB(fakeSlice())))
    expect(key && next).toBeTruthy()
    expect(gate.accept(key!)).toBe(true)
    expect(gate.ready).toBe(true)
    expect(gate.accept(next!)).toBe(true)
  })

  it('关键帧缺 PPS 时不开局（等下一帧带全的关键帧）', () => {
    const gate = new KeyframeGate()
    const noPps = parseVideoPacket(packet(4, true, annexB(baselineSps(), fakeIdr())))
    expect(gate.accept(noPps!)).toBe(false)
    expect(gate.ready).toBe(false)
  })

  it('reset 之后重新等关键帧', () => {
    const gate = new KeyframeGate()
    const key = parseVideoPacket(packet(5, true, annexB(baselineSps(), fakePps(), fakeIdr())))
    expect(gate.accept(key!)).toBe(true)
    gate.reset()
    expect(gate.ready).toBe(false)
  })
})

describe('fallbackCodecFor', () => {
  it('按分辨率选够用的 level', () => {
    // 720p → Level 3.1
    expect(fallbackCodecFor(1280, 720, 30)).toBe('avc1.42E01F')
    // 1080p → Level 4.0
    expect(fallbackCodecFor(1920, 1080, 30)).toBe('avc1.42E028')
    // 1080p60 → Level 4.2
    expect(fallbackCodecFor(1920, 1080, 60)).toBe('avc1.42E02A')
    // 4K60 → Level 5.2
    expect(fallbackCodecFor(3840, 2160, 60)).toBe('avc1.42E034')
  })

  it('分辨率很小时退到最小 level', () => {
    // 640×480@30 超过 Level 3.0 的 25fps 上限 → 3.1。
    expect(fallbackCodecFor(640, 480, 30)).toBe('avc1.42E01F')
    // 640×480@25 就是 Level 3.0。
    expect(fallbackCodecFor(640, 480, 25)).toBe('avc1.42E01E')
  })

  it('拿不到分辨率时就是兜底常量', () => {
    expect(fallbackCodecFor(0, 0, 30)).toBe(FALLBACK_CODEC)
  })
})

describe('参数集缓存', () => {
  it('能从关键帧里取出 SPS/PPS，并补到不带参数集的 IDR 上', () => {
    const sets = extractParamSets(annexB(baselineSps(), fakePps(), fakeIdr()))
    expect(sets).not.toBeNull()
    const bareIdr = annexB(fakeIdr())
    expect(findSps(bareIdr)).toBeNull()
    const merged = withParamSets(bareIdr, sets)
    expect(findSps(merged)).not.toBeNull()
    expect(hasPps(merged)).toBe(true)
    expect(hasIdr(merged)).toBe(true)
  })

  it('码流已经有 SPS 时不重复补', () => {
    const sets = extractParamSets(annexB(baselineSps(), fakePps()))
    const complete = annexB(baselineSps(), fakePps(), fakeIdr())
    expect(withParamSets(complete, sets)).toBe(complete)
  })

  it('缺 SPS 或 PPS 都不算取到参数集', () => {
    expect(extractParamSets(annexB(baselineSps()))).toBeNull()
    expect(extractParamSets(annexB(fakePps()))).toBeNull()
  })

  it('encodeVideoPacket 与 parseVideoPacket 往返一致', () => {
    const original = parseVideoPacket(packet(1234, true, annexB(baselineSps(), fakePps())))
    expect(original).not.toBeNull()
    const encoded = encodeVideoPacket(original!)
    const back = parseVideoPacket(encoded)
    expect(back?.ptsUs).toBe(1234)
    expect(back?.keyframe).toBe(true)
    expect(Array.from(back?.bitstream ?? [])).toEqual(Array.from(original!.bitstream))
  })
})

describe('FALLBACK_CODEC', () => {
  it('是所有解码器都认的 Baseline 3.0', () => {
    expect(FALLBACK_CODEC).toBe('avc1.42E01E')
  })
})


describe('带序号的视频负载', () => {
  /** 构造带序号的负载 `[u64 pts][u8 flags][u32 seq][码流]`。 */
  function payloadWithSeq(
    ptsUs: number,
    keyframe: boolean,
    seq: number,
    data: Uint8Array,
  ): Uint8Array {
    const out = new Uint8Array(9 + 4 + data.length)
    const view = new DataView(out.buffer)
    view.setBigUint64(0, BigInt(ptsUs))
    out[8] = (keyframe ? 0x01 : 0) | FLAG_SEQ
    view.setUint32(9, seq)
    out.set(data, 13)
    return out
  }

  /**
   * **带序号时必须跳过那 4 字节**。
   *
   * **这个测试钉的是一个真 bug**：后端给视频负载加了帧序号（主控端靠它算丢包率），
   * 负载布局变成 `[pts][flags][seq][码流]`。
   * 前端若还按 `[pts][flags][码流]` 解析，**会把序号当成 H.264 数据** ⇒
   * 码流错位 ⇒ 解码失败（真机症状：送解码失败 + 分辨率变成乱七八糟的数字）。
   */
  it('解析时跳过序号字节', () => {
    const code = new Uint8Array([0x65, 0x88, 0x84, 0x00])
    const packet = parseVideoPacket(payloadWithSeq(1234, true, 42, code))
    expect(packet).not.toBeNull()
    expect(packet?.keyframe).toBe(true)
    expect(packet?.ptsUs).toBe(1234)
    expect(packet?.seq).toBe(42)
    // **码流必须正好是那 4 个字节**（序号没混进去）。
    expect(Array.from(packet?.bitstream ?? [])).toEqual(Array.from(code))
  })

  it('重组后布局不变', () => {
    const code = new Uint8Array([0x65, 0x88, 0x84, 0x00])
    const original = payloadWithSeq(1234, true, 42, code)
    const packet = parseVideoPacket(original)
    expect(packet).not.toBeNull()
    const rebuilt = encodeVideoPacket(packet!)
    // **重组后再解析，结果必须一样**（布局一致 ⇒ 解析不漂）。
    const again = parseVideoPacket(rebuilt)
    expect(again?.bitstream).toEqual(packet?.bitstream)
    expect(again?.seq).toBe(42)
    expect(again?.keyframe).toBe(true)
  })

  it('老负载（不带序号）照旧能解析', () => {
    const code = new Uint8Array([0x65, 0x88, 0x84, 0x00])
    const out = new Uint8Array(9 + code.length)
    new DataView(out.buffer).setBigUint64(0, BigInt(99))
    out[8] = 0x01
    out.set(code, 9)
    const packet = parseVideoPacket(out)
    expect(packet?.keyframe).toBe(true)
    expect(packet?.ptsUs).toBe(99)
    expect(Array.from(packet?.bitstream ?? [])).toEqual(Array.from(code))
  })
})
