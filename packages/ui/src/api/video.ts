/**
 * 串流视频的纯函数工具：H.264 Annex-B 解析、WebCodecs 配置、关键帧状态机。
 *
 * 抽成纯函数是为了**能在 vitest 里测**：WebCodecs 在 jsdom 里不存在，
 * 但「从码流里解出 profile/level」「该不该喂这一帧给解码器」恰恰是真机黑屏的根源。
 */

/** H.264 的 NAL 单元类型。 */
export const NAL_SLICE_IDR = 5
export const NAL_SPS = 7
export const NAL_PPS = 8

/** 视频负载的头部长度：`[u64 pts][u8 flags]`。 */
export const VIDEO_HEADER = 9

/**
 * **视频负载里的「带序号」标志**（bit1）。
 *
 * **必须与后端一致**（`crates/meshlink-core/src/desktop/frame.rs` 的 `FLAG_SEQ`）。
 *
 * **为什么前端要知道它**：带序号时，负载的布局是
 * `[u64 pts][u8 flags][u32 seq][码流]` ——
 * **多出来的 4 字节序号必须在取码流之前跳过**，
 * 否则会把序号当成 H.264 数据的一部分 ⇒ **码流错位 ⇒ 解码失败**
 * （真机症状：送解码失败 + 分辨率变成乱七八糟的数字）。
 *
 * **老后端不带序号**（flags 里这个位是 0）⇒ 按老布局解析 ⇒ 向后兼容。
 */
export const FLAG_SEQ = 0x02

/** **序号占的字节数**。 */
const SEQ_BYTES = 4

/** 一帧视频负载（`[u64 pts][u8 flags][码流]`）。 */
export interface VideoPacket {
  /** 采集时间戳（微秒）。 */
  ptsUs: number
  /** 是否关键帧。 */
  keyframe: boolean
  /** H.264 Annex-B 码流。 */
  bitstream: Uint8Array
  /**
   * **帧序号**（`0` = 后端没带）。
   *
   * 后端带上序号时（`FLAG_SEQ`），负载里多 4 字节 —— 重组时要原样保留，
   * 否则「重组前后的布局」不一致 ⇒ 解析结果会漂。
   */
  seq?: number
}

/** 从 Annex-B 码流里切出所有 NAL 单元（不含起始码）。 */
export function splitAnnexBNals(data: Uint8Array): Uint8Array[] {
  const nals: Uint8Array[] = []
  let start = -1
  let index = 0
  while (index + 2 < data.length) {
    const isThreeByte = data[index] === 0 && data[index + 1] === 0 && data[index + 2] === 1
    const isFourByte =
      index + 3 < data.length &&
      data[index] === 0 &&
      data[index + 1] === 0 &&
      data[index + 2] === 0 &&
      data[index + 3] === 1
    if (isThreeByte || isFourByte) {
      if (start >= 0) {
        nals.push(data.subarray(start, index))
      }
      start = index + (isFourByte ? 4 : 3)
      index = start
      continue
    }
    index += 1
  }
  if (start >= 0) {
    nals.push(data.subarray(start))
  }
  return nals
}

/** NAL 单元类型（`byte & 0x1F`）。 */
export function nalType(nal: Uint8Array): number {
  return (nal[0] ?? 0) & 0x1f
}

/** SPS 里的关键字段。 */
export interface SpsInfo {
  /** profile_idc（66=Baseline，77=Main，100=High…）。 */
  profileIdc: number
  /** constraint_set 标志（第一个字节）。 */
  constraintFlags: number
  /** level_idc（10=Level 1.0，30=Level 3.0，40=Level 4.0…）。 */
  levelIdc: number
  /** 画面宽度（像素，已乘裁剪偏移）。 */
  width: number
  /** 画面高度（像素，已乘裁剪偏移）。 */
  height: number
}

/** 读 Exp-Golomb 编码的无符号整数（位读取器内部用）。 */
class BitReader {
  private byte = 0
  private bit = 0
  private position = 0
  constructor(private readonly data: Uint8Array, startByte: number) {
    this.position = startByte
  }

  /** 读一位（越界返回 0 —— 对应 RBSP 结尾的填充位）。 */
  readBit(): number {
    // **只有「当前字节已经用完」且「没有下一个字节」才是越界**：
    // `position` 在加载字节时就 +1 了，所以判越界要看 `bit` 还有没有剩余。
    // （真机抓到：最后一个字节的后几位被当成越界读成 0，SPS 尺寸解错。）
    if (this.bit === 0) {
      if (this.position >= this.data.length) {
        return 0
      }
      this.byte = this.data[this.position] ?? 0
      this.position += 1
      this.bit = 8
    }
    this.bit -= 1
    return (this.byte >> this.bit) & 1
  }

  /** 读 n 位（无符号）。 */
  readBits(count: number): number {
    let value = 0
    for (let index = 0; index < count; index += 1) {
      value = (value << 1) | this.readBit()
    }
    return value
  }

  /** 读一个 Exp-Golomb 无符号整数。 */
  readUe(): number {
    let zeros = 0
    while (this.readBit() === 0 && zeros < 32) {
      zeros += 1
    }
    return (1 << zeros) - 1 + this.readBits(zeros)
  }

  /** 读一个 Exp-Golomb 有符号整数。 */
  readSe(): number {
    const code = this.readUe()
    return code % 2 === 1 ? (code + 1) / 2 : -(code / 2)
  }
}

/**
 * 解析 SPS NAL 单元（去掉防竞争字节后按位读）。
 *
 * 只解析到画面尺寸为止 —— 编码器配置与画面尺寸才是我们要的。
 * 不认识（或者解析越界）就返回 `null`，调用方回退到保守的 codec 字符串。
 */
export function parseSps(nal: Uint8Array): SpsInfo | null {
  if (nalType(nal) !== NAL_SPS || nal.length < 8) {
    return null
  }
  // 去掉 NAL 头（1 字节）与防竞争字节（0x000003 → 0x0000）。
  const rbsp: number[] = []
  let zeros = 0
  for (let index = 1; index < nal.length; index += 1) {
    const byte = nal[index] ?? 0
    if (zeros === 2 && byte === 3) {
      zeros = 0
      continue
    }
    if (byte === 0) {
      zeros += 1
    } else {
      zeros = 0
    }
    rbsp.push(byte)
  }
  const reader = new BitReader(Uint8Array.from(rbsp), 0)
  try {
    const profileIdc = reader.readBits(8)
    const constraintFlags = reader.readBits(8)
    const levelIdc = reader.readBits(8)
    reader.readUe() // seq_parameter_set_id
    // **以下字段只有 High 及以上的 profile 才有**（H.264 规范 7.3.2.1.1）：
    // chroma_format_idc、bit_depth_*、qpprime、seq_scaling_matrix_present_flag。
    // Baseline / Main 的 SPS 在 seq_parameter_set_id 之后直接就是 log2_max_frame_num_minus4 ——
    // 无条件读这几十位会让后面所有字段全部错位（真机抓到：宽度解成 4352）。
    const highProfile =
      profileIdc === 100 || profileIdc === 110 || profileIdc === 122 || profileIdc === 244 ||
      profileIdc === 44 || profileIdc === 83 || profileIdc === 86 || profileIdc === 118 ||
      profileIdc === 128
    if (highProfile) {
      const chromaFormat = reader.readUe()
      if (chromaFormat === 3) {
        reader.readUe() // separate_colour_plane_flag
      }
      reader.readUe() // bit_depth_luma_minus8
      reader.readUe() // bit_depth_chroma_minus8
      reader.readBit() // qpprime_y_zero_transform_bypass_flag
      const seqScalingMatrixPresent = reader.readBit()
      if (seqScalingMatrixPresent === 1) {
        const count = chromaFormat === 3 ? 12 : 8
        for (let index = 0; index < count; index += 1) {
          if (reader.readBit() === 1) {
            // **按规范跳过 scaling list**（H.264 7.3.2.1.1.1）：
            // 每项先读一个 `delta_scale`（se(v)）；一旦 `nextScale` 归零，
            // 这个列表后面的元素全是 0，**不再有数据** —— 提前退出。
            //
            // 以前这里是直接 `return null`，遇到带 scaling list 的 SPS 就
            // 拿不到宽高，主控端只能回退到固定 codec（4K 直接黑屏）。
            skipScalingList(reader, index < 6 ? 16 : 64)
          }
        }
      }
    }
    const log2MaxFrameNumMinus4 = reader.readUe()
    const picOrderCntType = reader.readUe()
    if (picOrderCntType === 0) {
      reader.readUe()
    } else if (picOrderCntType === 1) {
      reader.readBit()
      reader.readSe()
      reader.readSe()
      const numRefFramesInPicOrderCntCycle = reader.readUe()
      for (let index = 0; index < numRefFramesInPicOrderCntCycle; index += 1) {
        reader.readSe()
      }
    }
    reader.readUe() // max_num_ref_frames
    reader.readBit() // gaps_in_frame_num_value_allowed_flag
    const picWidthInMbsMinus1 = reader.readUe()
    const picHeightInMapUnitsMinus1 = reader.readUe()
    const frameMbsOnlyFlag = reader.readBit()
    if (frameMbsOnlyFlag === 0) {
      reader.readBit()
    }
    reader.readBit() // direct_8x8_inference_flag
    const frameCroppingFlag = reader.readBit()
    let cropLeft = 0
    let cropRight = 0
    let cropTop = 0
    let cropBottom = 0
    if (frameCroppingFlag === 1) {
      cropLeft = reader.readUe()
      cropRight = reader.readUe()
      cropTop = reader.readUe()
      cropBottom = reader.readUe()
    }
    void log2MaxFrameNumMinus4
    const width = (picWidthInMbsMinus1 + 1) * 16 - (cropLeft + cropRight) * 2
    const height =
      (2 - frameMbsOnlyFlag) * (picHeightInMapUnitsMinus1 + 1) * 16 - (cropTop + cropBottom) * 2
    return { profileIdc, constraintFlags, levelIdc, width, height }
  } catch {
    return null
  }
}

/** 从一帧码流里找 SPS（没有就 `null`）。 */
/**
 * 跳过一个 `scaling_list`。
 *
 * 规范（H.264 7.3.2.1.1.1）：
 *
 * ```text
 * lastScale = 8; nextScale = 8;
 * for (j = 0; j < sizeOfScalingList; j++) {
 *   if (nextScale != 0) { delta_scale = se(v); nextScale = (lastScale + delta_scale + 256) % 256; }
 *   if (nextScale != 0) lastScale = nextScale;
 * }
 * ```
 *
 * **`nextScale == 0` 时后面没有数据**（全是 0），所以要提前退出。
 */
function skipScalingList(reader: BitReader, size: number): void {
  let lastScale = 8
  let nextScale = 8
  for (let index = 0; index < size; index += 1) {
    if (nextScale !== 0) {
      const delta = reader.readSe()
      nextScale = (lastScale + delta + 256) % 256
    }
    if (nextScale === 0) {
      // 后面的元素全是 0 —— 没有数据可读。
      return
    }
    lastScale = nextScale
  }
}

export function findSps(bitstream: Uint8Array): SpsInfo | null {
  for (const nal of splitAnnexBNals(bitstream)) {
    if (nalType(nal) === NAL_SPS) {
      return parseSps(nal)
    }
  }
  return null
}

/** 这一帧里有没有 PPS。 */
export function hasPps(bitstream: Uint8Array): boolean {
  return splitAnnexBNals(bitstream).some((nal) => nalType(nal) === NAL_PPS)
}

/**
 * 从码流里提取 **SPS + PPS**（用 4 字节起始码串起来）。
 *
 * 用途：编码器（尤其是硬编 MFT）**不一定在每个 IDR 前都重复参数集**。
 * 主控端在解码器重建 / 换编码器之后拿到一个不带 SPS/PPS 的 IDR 时，
 * 只靠码流本身永远起不来。缓存一份、需要时补上。
 */
export function extractParamSets(bitstream: Uint8Array): Uint8Array | null {
  let sps: Uint8Array | null = null
  let pps: Uint8Array | null = null
  for (const nal of splitAnnexBNals(bitstream)) {
    const type = nalType(nal)
    if (type === NAL_SPS && !sps) {
      sps = nal
    } else if (type === NAL_PPS && !pps) {
      pps = nal
    }
  }
  if (!sps || !pps) {
    return null
  }
  const out = new Uint8Array(4 + sps.length + 4 + pps.length)
  out.set([0, 0, 0, 1], 0)
  out.set(sps, 4)
  out.set([0, 0, 0, 1], 4 + sps.length)
  out.set(pps, 4 + sps.length + 4)
  return out
}

/**
 * 关键帧缺 SPS/PPS 时补上缓存的参数集（缺哪个补哪个，已有的不覆盖）。
 *
 * **不能整段用旧参数覆盖**：换分辨率时码流里的新 SPS 必须优先于缓存里的旧 SPS，
 * 否则解码器按旧尺寸配置、画面花屏。
 */
export function withParamSets(
  bitstream: Uint8Array,
  paramSets: Uint8Array | null,
): Uint8Array {
  if (!paramSets) {
    return bitstream
  }
  const nals = splitAnnexBNals(bitstream)
  const hasSps = nals.some((nal) => nalType(nal) === NAL_SPS)
  const hasPpss = nals.some((nal) => nalType(nal) === NAL_PPS)
  if (hasSps && hasPpss) {
    return bitstream
  }
  const prefix: number[] = []
  for (const nal of splitAnnexBNals(paramSets)) {
    const type = nalType(nal)
    if (type === NAL_SPS && !hasSps) {
      prefix.push(0, 0, 0, 1, ...nal)
    } else if (type === NAL_PPS && !hasPpss) {
      prefix.push(0, 0, 0, 1, ...nal)
    }
  }
  if (prefix.length === 0) {
    return bitstream
  }
  const out = new Uint8Array(prefix.length + bitstream.length)
  out.set(prefix, 0)
  out.set(bitstream, prefix.length)
  return out
}

/** 这一帧里有没有 IDR 片。 */
export function hasIdr(bitstream: Uint8Array): boolean {
  return splitAnnexBNals(bitstream).some((nal) => nalType(nal) === NAL_SLICE_IDR)
}

/** 十进制 → 两位十六进制（大写）。 */
function hex2(value: number): string {
  return value.toString(16).toUpperCase().padStart(2, '0')
}

/**
 * 由 SPS 拼出 WebCodecs 的 `codec` 字符串：`avc1.PPCCLL`。
 *
 * `PP` = profile_idc，`CC` = constraint_set 字节，`LL` = level_idc。
 * 这是 Chromium 识别 H.264 配置的**唯一可靠方式** —— 猜一个 `avc1.64002A`
 * 与码流对不上时，解码器对每个 chunk 都报错。
 */
export function codecFromSps(sps: SpsInfo): string {
  return `avc1.${hex2(sps.profileIdc)}${hex2(sps.constraintFlags)}${hex2(sps.levelIdc)}`
}

/** 没拿到 SPS 时的保守 codec（Baseline 3.0，所有解码器都认）。 */
export const FALLBACK_CODEC = 'avc1.42E01E'

/**
 * 没拿到 SPS 时，按分辨率挑一个**够用**的 codec。
 *
 * 固定的 `avc1.42E01E`（Level 3.0）只支持到 720×576@25 —— 用它解 1080p / 4K
 * 会被 WebCodecs 直接拒掉（表现是黑屏）。所以要按分辨率选 level。
 *
 * Level 表（H.264 表 A-1）：`[level_idc, 最大宽, 最大高, 最大帧率]`。
 */
export function fallbackCodecFor(width: number, height: number, fps = 30): string {
  const LEVELS: Array<[number, number, number, number]> = [
    [30, 720, 576, 25],
    [31, 1280, 720, 30],
    [32, 1760, 1440, 30],
    [40, 2048, 1152, 30],
    [42, 2048, 1152, 60],
    [50, 4096, 2160, 30],
    [51, 4096, 2160, 30],
    [52, 4096, 2160, 60],
  ]
  if (width <= 0 || height <= 0) {
    return FALLBACK_CODEC
  }
  const fpsValue = Math.max(1, fps)
  // **取最小够用的 level**（兼容性最好）—— LEVELS 是升序，第一个满足的就是它。
  let level = LEVELS[LEVELS.length - 1]?.[0] ?? 30
  for (const [levelIdc, maxW, maxH, maxFps] of LEVELS) {
    if (width <= maxW && height <= maxH && fpsValue <= maxFps) {
      level = levelIdc
      break
    }
  }
  // Baseline（0x42）+ constraint flags（0xE0）。
  return `avc1.42E0${level.toString(16).toUpperCase().padStart(2, '0')}`
}

/** 解视频负载 `[u64 pts][u8 flags][码流]`（太短返回 `null`）。 */
export function parseVideoPacket(bytes: Uint8Array): VideoPacket | null {
  if (bytes.length < VIDEO_HEADER) {
    return null
  }
  let ptsUs = 0
  for (let index = 0; index < 8; index += 1) {
    ptsUs = ptsUs * 256 + (bytes[index] ?? 0)
  }
  // WebCodecs 的 timestamp 是微秒，但 JS number 在 2^53 内精确；pts 用 Number 安全。
  const flags = bytes[8] ?? 0
  // **带序号时多 4 字节**（`[u32 seq]`）—— 取码流前必须跳过。
  const hasSeq = (flags & FLAG_SEQ) !== 0
  const codeStart = hasSeq ? VIDEO_HEADER + SEQ_BYTES : VIDEO_HEADER
  if (bytes.length < codeStart) {
    return null
  }
  let seq = 0
  if (hasSeq) {
    for (let index = VIDEO_HEADER; index < codeStart; index += 1) {
      seq = seq * 256 + (bytes[index] ?? 0)
    }
  }
  return {
    ptsUs,
    keyframe: (flags & 0x01) !== 0,
    bitstream: bytes.subarray(codeStart),
    seq,
  }
}

/** WebCodecs 的 `timestamp` 要求整数微秒。 */
export function toTimestamp(ptsUs: number): number {
  return Math.floor(ptsUs)
}

/**
 * 把一帧重新编回负载 `[u64 pts][u8 flags][（可选 u32 seq）][码流]`
 * （补过参数集后要用）。
 *
 * **序号要原样保留** —— 否则「重组前后的布局」不一致，
 * 同一个包在重组前后解析出来的结果会不一样（码流错位）。
 */
export function encodeVideoPacket(packet: VideoPacket): Uint8Array {
  const hasSeq = (packet.seq ?? 0) > 0
  const headerLen = hasSeq ? VIDEO_HEADER + SEQ_BYTES : VIDEO_HEADER
  const out = new Uint8Array(headerLen + packet.bitstream.length)
  let pts = packet.ptsUs
  for (let index = 7; index >= 0; index -= 1) {
    out[index] = pts % 256
    pts = Math.floor(pts / 256)
  }
  out[8] = (packet.keyframe ? 0x01 : 0) | (hasSeq ? FLAG_SEQ : 0)
  if (hasSeq) {
    let seq = packet.seq ?? 0
    for (let index = VIDEO_HEADER + SEQ_BYTES - 1; index >= VIDEO_HEADER; index -= 1) {
      out[index] = seq % 256
      seq = Math.floor(seq / 256)
    }
  }
  out.set(packet.bitstream, headerLen)
  return out
}

/**
 * 关键帧状态机：解码器只能从**带 SPS/PPS 的关键帧**开始喂。
 *
 * * `waiting`：还没见到可解码的起点，丢掉一切；
 * * `ready`：可以喂帧了。
 *
 * 真机黑屏的一大原因：解码器刚建好就把先到的 P 帧喂进去（或者关键帧里没有
 * SPS/PPS），解码器报错后进入不可恢复状态。
 */
export class KeyframeGate {
  private ready_ = false
  private sawSps = false
  private sawPps = false

  /** 当前能不能喂帧。 */
  get ready(): boolean {
    return this.ready_
  }

  /** 见到关键帧（且带 SPS/PPS）之前的所有帧都丢；见到之后放行。 */
  accept(packet: VideoPacket): boolean {
    if (this.ready_) {
      return true
    }
    if (packet.keyframe) {
      if (findSps(packet.bitstream)) {
        this.sawSps = true
      }
      if (hasPps(packet.bitstream)) {
        this.sawPps = true
      }
      // 关键帧必须同时带 SPS 与 PPS 才能开局（OpenH264 的 IDR 一定带）。
      if (this.sawSps && this.sawPps && hasIdr(packet.bitstream)) {
        this.ready_ = true
        return true
      }
    }
    return false
  }

  /** 解码器重建之后要重新等关键帧。 */
  reset(): void {
    this.ready_ = false
    this.sawSps = false
    this.sawPps = false
  }
}
