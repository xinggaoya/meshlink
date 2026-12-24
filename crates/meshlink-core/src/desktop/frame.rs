//! 串流远程桌面的**帧协议**（两端各一份，必须逐字节一致）。
//!
//! 一条 QUIC 双向流（流类型 [`crate::stream::TAG_DESKTOP`] = 0x04）承载整个会话：
//! 控制与帧走同一条流，用帧类型区分。
//!
//! ```text
//! 帧：[u32 len（大端，含类型字节）][u8 frame_type][payload]
//! ```
//!
//! **约定**：所有多字节整数**大端**；`pts_us` 是被控端单调时钟的微秒数；
//! `flags` 的保留位**必须为 0**（非零即协议错误）。

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{Error, Result};

/// 帧长度上限（16 MiB）：超过即视为协议错误。
///
/// **为什么要有上限**：帧长是长度前缀里的数，如果不校验，
/// 一个坏包就能让对端按它分配几 GB 的内存。
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

/// 视频帧的「关键帧」标志位（其余位保留，必须为 0）。
pub const FLAG_KEYFRAME: u8 = 0x01;

/// 视频负载里带**帧序号**的标志位。
///
/// **为什么需要**：主控端要显示**丢包率**，
/// 就得知道「我应该收到哪些帧、实际收到了哪些」。
/// 只靠时间戳算不出来（时间戳不是连续序号，丢一帧看不出来）。
///
/// **向后兼容**：老对端的视频负载里没有序号 ⇒ 解出来是 0，
/// 主控端拿不到序号时**不显示丢包率**（其余功能不受影响）。
pub const FLAG_SEQ: u8 = 0x02;

/// 能力位：**主控端 / 被控端互相声明**「我懂哪些二期扩展」。
///
/// **为什么必须有能力协商**：一期的 [`FrameType::from_u8`] 对未知类型是
/// `Err`（fail-closed），老对端收到新帧类型会**直接拆掉会话**（不是回
/// `End`）。所以新帧类型只允许在**双方都声明支持**之后才出现在流上。
///
/// `caps = 0` 就是一期对端 —— 行为必须与一期逐字节一致。
pub mod caps {
    /// 支持安全桌面（锁屏画面 / 登录界面 / UAC 同意框）。
    pub const SECURE_DESKTOP: u32 = 0x01;
    /// 支持会话中改分辨率 / 帧率 / 码率。
    pub const SET_DISPLAY: u32 = 0x02;
    /// 支持改被控端显示器的真实显示模式。
    pub const DISPLAY_MODE: u32 = 0x04;
    /// 支持**隐私屏**（被控端一键遮挡画面，真实画面不出网）。
    ///
    /// **需要能力位**的原因同前：老对端收到 `PrivacyState` 会直接拆会话。
    pub const PRIVACY_SCREEN: u32 = 0x08;

    /// **光标独立通道**（被控端把光标从画面里剥离，单独发）。
    ///
    /// **需要能力位**的原因同前：老对端收到 `CursorState` 会直接拆会话。
    pub const CURSOR_CHANNEL: u32 = 0x10;
    /// **延迟探测**（Ping / Pong）—— 阶段 C 自适应画质的前提。
    ///
    /// **需要能力位**的原因同前。
    pub const LATENCY_PROBE: u32 = 0x20;

    /// **控制通道**（2026-12-02 加）：控制帧走单独一条 QUIC 流。
    ///
    /// **与前两个能力位的区别**：这个位**不涉及新帧类型**，
    /// 只是「控制帧走哪条流」的约定 ⇒ **守护进程可以自己声明**
    /// （主控端 / 被控端不用改界面就能用上）。
    ///
    /// 老对端不认识这个位会**忽略**它（能力位是位掩码），
    /// 于是老对端那边控制帧仍然走主流 —— 行为与今天一致。
    pub const CONTROL_CHANNEL: u32 = 0x40;

    /// **被控端统计上报**（2026-12-02 加）：被控端定期发 [`FrameType::HostStats`]。
    ///
    /// **这个位必须由主控端自己声明**（不能进 [`ALL`]）——
    /// 它引入了**新帧类型**，老主控端收到会直接拆会话
    /// （`FrameType::from_u8` 是 fail-closed）。
    ///
    /// 主控端声明了它，被控端才会发；没声明就一个字节都不多发。
    pub const HOST_STATS: u32 = 0x80;

    /// 全部能力位。
    ///
    /// **注意**：这里只含一期到三期那四个位。
    /// 新能力位（光标通道 / 延迟探测）由各端在握手时**显式声明**，
    /// 不能塞进来 —— 塞进来会让主控端向一期对端宣称支持它不认识的帧类型，
    /// 而且会破坏「一期对端的能力位必须是 0」这条断言。
    pub const ALL: u32 = SECURE_DESKTOP | SET_DISPLAY | DISPLAY_MODE | PRIVACY_SCREEN;
}

/// 帧类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    /// 主控端 → 被控端：能力与期望（JSON）。
    Hello = 0x01,
    /// 被控端 → 主控端：实际参数（JSON）。
    HelloAck = 0x02,
    /// 被控端 → 主控端：一帧视频（编码后的码流）。
    Video = 0x03,
    /// 主控端 → 被控端：请求一个关键帧。
    KeyframeReq = 0x04,
    /// 主控端 → 被控端：一个键鼠事件。
    Input = 0x05,
    /// 主控端 → 被控端：接收情况（驱动发送端调码率）。
    Feedback = 0x06,
    /// 双向：结束会话（JSON，带原因）。
    End = 0x07,
    /// 双向：心跳。
    Heartbeat = 0x08,
    /// 被控端 → 主控端：当前是哪个安全桌面状态（`SecureState` 的值）。
    ///
    /// **需要能力位 [`caps::SECURE_DESKTOP`]**。
    SecureState = 0x09,
    /// 主控端 → 被控端：改分辨率 / 帧率 / 码率。
    ///
    /// **需要能力位 [`caps::SET_DISPLAY`]**。
    SetDisplay = 0x0A,
    /// 被控端 → 主控端：改了之后的实际生效值。
    ///
    /// **需要能力位 [`caps::SET_DISPLAY`]**。
    SetDisplayAck = 0x0B,
    /// 被控端 → 主控端：显示器支持的显示模式列表。
    ///
    /// **需要能力位 [`caps::DISPLAY_MODE`]**。
    DisplayModeList = 0x0C,
    /// 主控端 → 被控端：改显示器的真实显示模式（或恢复原状）。
    ///
    /// **需要能力位 [`caps::DISPLAY_MODE`]**。
    SetDisplayMode = 0x0D,
    /// 被控端 → 主控端：隐私屏状态（0 = 关，1 = 开）。
    ///
    /// **需要能力位 [`caps::PRIVACY_SCREEN`]**。
    PrivacyState = 0x0E,
    /// 被控端 → 主控端：光标状态（位置 + 形状 ID + 可见性）。
    ///
    /// **需要能力位 [`caps::CURSOR_CHANNEL`]**。
    CursorState = 0x0F,
    /// 被控端 → 主控端：光标形状位图（RGBA 原始像素 + 热点偏移）。
    ///
    /// **需要能力位 [`caps::CURSOR_CHANNEL`]**。
    CursorShape = 0x10,
    /// 主控端 → 被控端：延迟探测（带序号）。
    ///
    /// **需要能力位 [`caps::LATENCY_PROBE`]**。
    Ping = 0x11,
    /// 被控端 → 主控端：延迟探测应答（带序号）。
    ///
    /// **需要能力位 [`caps::LATENCY_PROBE`]**。
    Pong = 0x12,
    /// 被控端 → 主控端：被控端的运行统计（JSON）。
    ///
    /// **需要能力位 [`caps::HOST_STATS`]**。
    HostStats = 0x13,
}

impl FrameType {
    /// 从字节还原帧类型。不认识就是协议错误。
    pub fn from_u8(value: u8) -> Result<Self> {
        Ok(match value {
            0x01 => FrameType::Hello,
            0x02 => FrameType::HelloAck,
            0x03 => FrameType::Video,
            0x04 => FrameType::KeyframeReq,
            0x05 => FrameType::Input,
            0x06 => FrameType::Feedback,
            0x07 => FrameType::End,
            0x08 => FrameType::Heartbeat,
            0x09 => FrameType::SecureState,
            0x0A => FrameType::SetDisplay,
            0x0B => FrameType::SetDisplayAck,
            0x0C => FrameType::DisplayModeList,
            0x0D => FrameType::SetDisplayMode,
            0x0E => FrameType::PrivacyState,
            0x0F => FrameType::CursorState,
            0x10 => FrameType::CursorShape,
            0x11 => FrameType::Ping,
            0x12 => FrameType::Pong,
            0x13 => FrameType::HostStats,
            other => return Err(Error::Other(format!("未知的帧类型 0x{other:02X}"))),
        })
    }
}

/// 一帧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// 帧类型。
    pub kind: FrameType,
    /// 负载（按帧类型有各自的格式）。
    pub payload: Vec<u8>,
}

/// 编码一帧（纯函数）。
///
/// 帧长是**负载长度 + 1**（类型字节本身也算在长度里）。
/// 超过 [`MAX_FRAME`] 就是协议错误 —— 与其发出去让对端报错，不如当场失败。
pub fn encode_frame(frame: &Frame) -> Result<Vec<u8>> {
    let len = frame.payload.len() + 1;
    if len > MAX_FRAME {
        return Err(Error::Other(format!(
            "帧太长（{len} 字节，上限 {MAX_FRAME}）"
        )));
    }
    let mut out = Vec::with_capacity(4 + len);
    out.extend_from_slice(&(len as u32).to_be_bytes());
    out.push(frame.kind as u8);
    out.extend_from_slice(&frame.payload);
    Ok(out)
}

/// 解码一帧（纯函数）。
///
/// `bytes` 必须是**恰好一帧**的长度：截断的、多余的都拒绝。
pub fn decode_frame(bytes: &[u8]) -> Result<Frame> {
    if bytes.len() < 5 {
        return Err(Error::Other(format!(
            "帧太短（{} 字节，至少要有长度与类型）",
            bytes.len()
        )));
    }
    let len = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if len > MAX_FRAME {
        return Err(Error::Other(format!(
            "帧太长（{len} 字节，上限 {MAX_FRAME}）"
        )));
    }
    if bytes.len() != 4 + len {
        return Err(Error::Other(format!(
            "帧长度对不上（声明 {len} 字节，实际 {} 字节）",
            bytes.len() - 4
        )));
    }
    decode_body(&bytes[4..])
}

/// 解码帧的**主体**（类型 + 负载，不含长度前缀）。
///
/// 从流上读的时候长度前缀已经被读走了，所以要单独一个函数。
pub fn decode_body(body: &[u8]) -> Result<Frame> {
    if body.is_empty() {
        return Err(Error::Other("帧主体是空的".to_string()));
    }
    let kind = FrameType::from_u8(body[0])?;
    Ok(Frame {
        kind,
        payload: body[1..].to_vec(),
    })
}

/// 把一帧写到流上。
pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, frame: &Frame) -> Result<()> {
    w.write_all(&encode_frame(frame)?).await?;
    Ok(())
}

/// 从流上读一帧。
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Frame> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME {
        // **把这 4 个字节原样带进报错**（2026-12-02 实测踩到）：
        // 帧流失步时长度前缀是垃圾，光说「多长」没法定位 ——
        // 拿这 4 个字节去跟写方的帧头对，就能看出是「写了一半」还是「读串了」。
        return Err(Error::Other(format!(
            "帧长度不合法（{len} 字节，上限 {MAX_FRAME}；原始字节 {:02x?}{:02x?}{:02x?}{:02x?}）",
            len_buf[0], len_buf[1], len_buf[2], len_buf[3]
        )));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    // **长度前缀已经读走了** —— 这里只解主体。
    decode_body(&body)
}

/// 视频帧的负载。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoPayload {
    /// 采集时间戳（被控端单调时钟的微秒数）。
    pub pts_us: u64,
    /// 是不是关键帧（能不能从这儿开始解码）。
    pub keyframe: bool,
    /// **帧序号**（从 1 开始递增；0 = 没带序号，老对端）。
    ///
    /// 主控端用它算**丢包率**（序号不连续 = 中间丢了帧）。
    pub seq: u32,
    /// 编码后的码流（H.264 Annex-B）。
    pub data: Vec<u8>,
}

/// 编码视频负载：`[u64 大端 pts][u8 flags][u32 大端 seq][码流]`。
///
/// **序号是尾部可选字段**：老对端的解码器按「flags 之后就是码流」读，
/// 所以**只在带序号时才写**（`seq > 0`），否则与老格式逐字节一致。
pub fn encode_video(payload: &VideoPayload) -> Vec<u8> {
    let mut out = Vec::with_capacity(13 + payload.data.len());
    out.extend_from_slice(&payload.pts_us.to_be_bytes());
    let mut flags = 0u8;
    if payload.keyframe {
        flags |= FLAG_KEYFRAME;
    }
    if payload.seq > 0 {
        flags |= FLAG_SEQ;
    }
    out.push(flags);
    if payload.seq > 0 {
        out.extend_from_slice(&payload.seq.to_be_bytes());
    }
    out.extend_from_slice(&payload.data);
    out
}

/// 解码视频负载。
///
/// **保留位必须为 0**：非零说明发方用了我们不认识的功能，
/// 当成协议错误比「当没看见继续跑」安全。
pub fn decode_video(bytes: &[u8]) -> Result<VideoPayload> {
    if bytes.len() < 9 {
        return Err(Error::Other(format!(
            "视频负载太短（{} 字节，至少要 9 字节）",
            bytes.len()
        )));
    }
    let pts_us = u64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    let flags = bytes[8];
    if flags & !(FLAG_KEYFRAME | FLAG_SEQ) != 0 {
        return Err(Error::Other(format!(
            "视频负载的标志位里有不认识的位置（0x{flags:02X}）"
        )));
    }
    let has_seq = flags & FLAG_SEQ != 0;
    // 带序号时至少要 9 + 4 字节。
    let data_start = if has_seq {
        if bytes.len() < 13 {
            return Err(Error::Other(format!(
                "视频负载太短（{} 字节，带序号至少要 13 字节）",
                bytes.len()
            )));
        }
        13
    } else {
        9
    };
    let seq = if has_seq {
        u32::from_be_bytes([bytes[9], bytes[10], bytes[11], bytes[12]])
    } else {
        0
    };
    Ok(VideoPayload {
        pts_us,
        keyframe: flags & FLAG_KEYFRAME != 0,
        seq,
        data: bytes[data_start..].to_vec(),
    })
}

/// 接收端的反馈。
///
/// `recv_frames` / `lost_frames` 是**累计值**（接收端自己算增量）；
/// `dec_ms` / `queue_ms` 是**本周期**的值。
///
/// `rtt_us` / `jitter_us` 是**尾部追加的字段** —— 老对端发的负载没有它们，
/// 解出来是 0（当没测到）。**按实际长度读**，不按固定长度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Feedback {
    /// 累计收到的帧数。
    pub recv_frames: u32,
    /// 累计丢掉的帧数。
    pub lost_frames: u32,
    /// 本周期解码一帧的耗时（毫秒）。
    pub dec_ms: u32,
    /// 本周期解码队列的延迟（毫秒）。
    pub queue_ms: u32,
    /// 往返延迟（微秒；0 = 没测到）。
    pub rtt_us: u32,
    /// 往返延迟的抖动（微秒；0 = 没测到）。
    pub jitter_us: u32,
}

/// 编码反馈（6 个 u32，大端）。
pub fn encode_feedback(feedback: &Feedback) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.extend_from_slice(&feedback.recv_frames.to_be_bytes());
    out.extend_from_slice(&feedback.lost_frames.to_be_bytes());
    out.extend_from_slice(&feedback.dec_ms.to_be_bytes());
    out.extend_from_slice(&feedback.queue_ms.to_be_bytes());
    out.extend_from_slice(&feedback.rtt_us.to_be_bytes());
    out.extend_from_slice(&feedback.jitter_us.to_be_bytes());
    out
}

/// 解码反馈。
///
/// **尾部字段按实际长度读**：老对端（只发 4 个 u32）解出来是 0。
pub fn decode_feedback(bytes: &[u8]) -> Result<Feedback> {
    if bytes.len() < 16 {
        return Err(Error::Other(format!(
            "反馈负载长度不对（{} 字节，至少要 16 字节）",
            bytes.len()
        )));
    }
    let read = |offset: usize| -> u32 {
        u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    };
    Ok(Feedback {
        recv_frames: read(0),
        lost_frames: read(4),
        dec_ms: read(8),
        queue_ms: read(12),
        rtt_us: if bytes.len() >= 20 { read(16) } else { 0 },
        jitter_us: if bytes.len() >= 24 { read(20) } else { 0 },
    })
}

/// 被控端的输入状态（随心跳带给主控端）。
///
/// 主控端据此显示「对方已锁定 / 有提权窗口，无法操作」，而不是让用户点了没反应。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputState {
    /// 正常：输入能注入。
    #[default]
    Ok,
    /// 注入被系统拦了（锁屏 / UAC 安全桌面 / 比本进程完整级别更高的窗口）。
    Blocked,
}

impl InputState {
    /// 编成字节。
    pub fn to_u8(self) -> u8 {
        match self {
            InputState::Ok => 0,
            InputState::Blocked => 1,
        }
    }

    /// 从字节还原（不认识的值按 `Ok`）。
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => InputState::Blocked,
            _ => InputState::Ok,
        }
    }
}

/// 光标状态（被控端 → 主控端）。
///
/// **编码在 `CursorState` 帧的负载里**：`[u16 x][u16 y][u8 shape_id][u8 flags]`。
///
/// **坐标用 u16** —— 被控端屏幕宽度不超过 65535。
pub mod cursor_state {
    use crate::error::{Error, Result};

    /// 光标位置与形状。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct CursorState {
        /// 被控端屏幕上的 X（像素）。
        pub x: u16,
        /// 被控端屏幕上的 Y（像素）。
        pub y: u16,
        /// 形状编号（0 = 隐藏；1..=255 对应主控端已缓存的形状）。
        pub shape_id: u8,
        /// 光标是否可见。
        pub visible: bool,
    }

    /// 编码成 6 字节。
    pub fn encode(value: &CursorState) -> Vec<u8> {
        let mut out = Vec::with_capacity(6);
        out.extend_from_slice(&value.x.to_be_bytes());
        out.extend_from_slice(&value.y.to_be_bytes());
        out.push(value.shape_id);
        out.push(if value.visible { 0x01 } else { 0x00 });
        out
    }

    /// 解码（负载必须恰好 6 字节）。
    pub fn decode(bytes: &[u8]) -> Result<CursorState> {
        if bytes.len() != 6 {
            return Err(Error::Other(format!(
                "光标状态负载必须是 6 字节（收到 {} 字节）",
                bytes.len()
            )));
        }
        Ok(CursorState {
            x: u16::from_be_bytes([bytes[0], bytes[1]]),
            y: u16::from_be_bytes([bytes[2], bytes[3]]),
            shape_id: bytes[4],
            visible: bytes[5] & 0x01 != 0,
        })
    }
}

/// 光标形状（被控端 → 主控端）。
///
/// **编码在 `CursorShape` 帧的负载里**：
/// `[u8 shape_id][u8 width][u8 height][i8 hot_x][i8 hot_y][RGBA 像素]`。
pub mod cursor_shape {
    use crate::error::{Error, Result};

    /// 一个光标图案（原始 RGBA 像素）。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CursorShape {
        /// 形状编号（与光标状态里的对应）。
        pub shape_id: u8,
        /// 图案宽（像素）。
        pub width: u8,
        /// 图案高（像素）。
        pub height: u8,
        /// 热点 X（相对左上角，可为负）。
        pub hot_x: i8,
        /// 热点 Y（相对左上角，可为负）。
        pub hot_y: i8,
        /// RGBA 像素，行优先，长度 = width * height * 4。
        pub rgba: Vec<u8>,
    }

    /// 编码（5 字节头 + 像素）。
    pub fn encode(value: &CursorShape) -> Vec<u8> {
        let mut out = Vec::with_capacity(5 + value.rgba.len());
        out.push(value.shape_id);
        out.push(value.width);
        out.push(value.height);
        out.push(value.hot_x as u8);
        out.push(value.hot_y as u8);
        out.extend_from_slice(&value.rgba);
        out
    }

    /// 解码（像素长度必须与宽高吻合）。
    pub fn decode(bytes: &[u8]) -> Result<CursorShape> {
        if bytes.len() < 5 {
            return Err(Error::Other(format!(
                "光标形状负载太短（{} 字节，至少 5 字节）",
                bytes.len()
            )));
        }
        let width = bytes[1];
        let height = bytes[2];
        let expected = width as usize * height as usize * 4;
        let rgba = bytes[5..].to_vec();
        if rgba.len() != expected {
            return Err(Error::Other(format!(
                "光标形状像素长度对不上（宽高要 {expected} 字节，实际 {} 字节）",
                rgba.len()
            )));
        }
        Ok(CursorShape {
            shape_id: bytes[0],
            width,
            height,
            hot_x: bytes[3] as i8,
            hot_y: bytes[4] as i8,
            rgba,
        })
    }
}

/// 延迟探测请求（主控端 → 被控端）。
///
/// **编码在 `Ping` 帧的负载里**：`[u64 seq]`。
pub mod ping {
    use crate::error::{Error, Result};

    /// 编码成 8 字节序号。
    pub fn encode(seq: u64) -> Vec<u8> {
        seq.to_be_bytes().to_vec()
    }

    /// 解码序号。
    pub fn decode(bytes: &[u8]) -> Result<u64> {
        if bytes.len() != 8 {
            return Err(Error::Other(format!(
                "ping 负载必须是 8 字节（收到 {} 字节）",
                bytes.len()
            )));
        }
        Ok(u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }
}

/// 延迟探测应答（被控端 → 主控端）。
///
/// **编码在 `Pong` 帧的负载里**：`[u64 seq][u64 host_ts_us][u32 rtt_us]`（20 字节）。
///
/// ## 为什么带被控端的时间戳
///
/// 主控端要显示「帧延时」（采集 → 显示的端到端延迟），
/// 就得把视频帧里的 `pts_us`（**被控端**的单调时钟）换算到**主控端**的时钟上。
///
/// 两端时钟不同 ⇒ 需要估一个**时钟偏移**。这里用的是 NTP 那套：
/// 主控端记下发出 Ping 的时刻 `t1`、收到 Pong 的时刻 `t4`，
/// 被控端在 Pong 里回它应答的时刻 `t2` ⇒
///
/// ```text
/// 偏移 ≈ t2 - (t1 + t4) / 2        （假设链路对称）
/// ```
///
/// 有偏移就能算出「这一帧是什么时候被采集的（主控端时钟）」，
/// 再与「主控端收到它的时刻」相减 ⇒ **帧延时**。
///
/// **兼容性**：老对端只回 12 字节（没有时间戳）⇒ 解码时补 0，
/// 主控端拿不到偏移时只是**不显示帧延时**，其余功能不受影响。
pub mod pong {
    use crate::error::{Error, Result};

    /// Pong 负载的**完整长度**（字节）：序号 + 被控端时刻 + 往返 + PTS 基准。
    pub const LEN: usize = 28;

    /// 编码成 28 字节。
    ///
    /// ## 字段
    ///
    /// | 字段 | 字节 | 含义 |
    /// |---|---|---|
    /// | `seq` | 0..8 | Ping 的序号 |
    /// | `host_ts_us` | 8..16 | 被控端**应答时**的 Unix 纪元微秒 |
    /// | `rtt_us` | 16..20 | 被控端测到的往返（微秒） |
    /// | `pts_base_us` | 20..28 | 被控端**会话起点**的 Unix 纪元微秒 |
    ///
    /// **`pts_base_us` 是干什么的**：视频帧里的 `pts_us` 是
    /// **会话相对时间**（从会话开始算起），而墙钟是 Unix 纪元 ——
    /// 两者直接相减会得到「54 年」这种荒谬的帧延时。
    /// 有了基准就能把 PTS 换算回纪元：
    /// `采集墙钟 = pts_base_us + pts_us`。
    pub fn encode(seq: u64, host_ts_us: u64, rtt_us: u32, pts_base_us: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(LEN);
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&host_ts_us.to_be_bytes());
        out.extend_from_slice(&rtt_us.to_be_bytes());
        out.extend_from_slice(&pts_base_us.to_be_bytes());
        out
    }

    /// 解码。**返回 `(序号, 被控端时间戳, 往返时间, PTS 纪元基准)`**。
    ///
    /// **尾部字段按实际长度读**（向后兼容）：
    ///
    /// * 12 字节（老对端）：`host_ts_us = 0`、`rtt` 取后 4 字节、`pts_base_us = 0`；
    /// * 20 字节：有被控端时刻与往返，`pts_base_us = 0`；
    /// * 28 字节：字段齐全。
    ///
    /// **`pts_base_us = 0`** ⇒ 主控端**算不出帧延时**（宁可空着，
    /// 也不能给用户一个「54 年」的假数字）。
    pub fn decode(bytes: &[u8]) -> Result<(u64, u64, u32, u64)> {
        if bytes.len() < 12 {
            return Err(Error::Other(format!(
                "pong 负载太短（{} 字节，至少 12 字节）",
                bytes.len()
            )));
        }
        let seq = u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        let host_ts_us = if bytes.len() >= 20 {
            u64::from_be_bytes([
                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                bytes[15],
            ])
        } else {
            0
        };
        let rtt = if bytes.len() >= 20 {
            u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]])
        } else {
            u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]])
        };
        let pts_base_us = if bytes.len() >= LEN {
            u64::from_be_bytes([
                bytes[20], bytes[21], bytes[22], bytes[23], bytes[24], bytes[25], bytes[26],
                bytes[27],
            ])
        } else {
            0
        };
        Ok((seq, host_ts_us, rtt, pts_base_us))
    }
}

/// 被控端的运行统计（被控端 → 主控端，JSON）。
///
/// **需要能力位 [`caps::HOST_STATS`]** —— 不声明就一个字节都不发
/// （老主控端收到新帧类型会直接拆会话）。
///
/// ## 为什么要有它
///
/// 主控端的「会话信息」面板要显示一组**被控端才知道**的事实：
/// 被控端的系统与版本、采集方式（DXGI / GDI）、实际编码器、
/// 实际帧率与码率、**以及被控端累计发了多少帧 / 多少字节**。
///
/// 最后那两项是**丢包率与带宽占用**的唯一可靠来源：
/// 主控端数自己收到的帧数，与被控端报的发出的帧数一减，
/// 差值就是「被控端发了但主控端没收到」的帧数 —— 也就是真正的丢帧
/// （界面上那些「解码器丢掉的帧」是另一回事）。
///
/// 靠帧序号也能算，但那要改视频负载的格式（老对端解不了）；
/// 这里走独立帧 ⇒ **对老对端零影响**。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostStats {
    /// 被控端的操作系统（用户看得懂的说法，如「Windows 11 64-bit」）。
    pub os: String,
    /// 被控端桌面端的版本。
    pub version: String,
    /// 采集方式（`DXGI` / `GDI` / …）。
    pub capture: String,
    /// 实际使用的编码器（如 `hw-mft:intel` / `openh264`）。
    pub encoder: String,
    /// 视频编码格式（本期只有 `H.264`）。
    pub codec: String,
    /// 编码分辨率的宽。
    pub width: u32,
    /// 编码分辨率的高。
    pub height: u32,
    /// 实际目标帧率。
    pub fps: u32,
    /// 实际码率（千比特每秒）。
    pub bitrate_kbps: u32,
    /// **累计写出去的帧数**。
    pub frames_sent: u64,
    /// **累计写出去的字节数**。
    pub bytes_sent: u64,
    /// **累计丢掉的帧数**（被控端自己丢的：编码队列满 / 写队列满）。
    pub frames_dropped: u64,
    /// 抓屏耗时（毫秒，指数滑动平均）。
    pub capture_ms: f32,
    /// 色彩转换耗时（毫秒）。
    pub convert_ms: f32,
    /// 编码耗时（毫秒）。
    pub encode_ms: f32,
}

impl Default for HostStats {
    fn default() -> Self {
        Self {
            os: String::new(),
            version: String::new(),
            capture: String::new(),
            encoder: String::new(),
            codec: "H.264".to_string(),
            width: 0,
            height: 0,
            fps: 0,
            bitrate_kbps: 0,
            frames_sent: 0,
            bytes_sent: 0,
            frames_dropped: 0,
            capture_ms: 0.0,
            convert_ms: 0.0,
            encode_ms: 0.0,
        }
    }
}

/// 编被控端统计（JSON）。
pub fn encode_host_stats(stats: &HostStats) -> Vec<u8> {
    // **序列化失败不该让会话崩** —— 统计只是给人看的。
    serde_json::to_vec(stats).unwrap_or_else(|_| b"{}".to_vec())
}

/// 解被控端统计（JSON）。
pub fn decode_host_stats(bytes: &[u8]) -> Result<HostStats> {
    serde_json::from_slice(bytes).map_err(|err| Error::Other(format!("解被控端统计失败：{err}")))
}

/// 视频负载的标志位（只看第一个字节，**不拷贝码流**）。
///
/// **为什么要有**：判断「这是不是关键帧」在**热路径**上要做很多次
/// （写队列每次挤掉帧都要看一眼队列头）——
/// 用 [`decode_video`] 会把整帧码流拷一份（几百 KB）。
pub fn video_flags(payload: &[u8]) -> Option<u8> {
    payload.get(8).copied()
}

/// 编码心跳：`[u64 ts_us][u8 input_state]`（第 9 字节可省略 —— 老版本只有 8 字节）。
pub fn encode_heartbeat(ts_us: u64, state: InputState) -> Vec<u8> {
    let mut out = Vec::with_capacity(9);
    out.extend_from_slice(&ts_us.to_be_bytes());
    out.push(state.to_u8());
    out
}

/// 解码心跳。
pub fn decode_heartbeat(bytes: &[u8]) -> Result<(u64, InputState)> {
    if bytes.len() < 8 {
        return Err(Error::Other(format!(
            "心跳负载太短（{} 字节，至少要 8 字节）",
            bytes.len()
        )));
    }
    let ts_us = u64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    let state = bytes
        .get(8)
        .map_or(InputState::Ok, |b| InputState::from_u8(*b));
    Ok((ts_us, state))
}

/// 输入事件的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum InputKind {
    /// 鼠标移动（绝对坐标）。
    #[default]
    MouseMove = 0x01,
    /// 鼠标按键。
    MouseButton = 0x02,
    /// 滚轮。
    MouseWheel = 0x03,
    /// 键盘按键。
    Key = 0x04,
    /// 文本输入（IME 合成后的字符串）。
    Text = 0x05,
    /// Ctrl+Alt+Del（SAS）。
    ///
    /// **本篇不实现**：模拟 SAS 要改系统安全策略（注册表
    /// `SoftwareSASGeneration`），风险太大。被控端收到就回 `End{unsupported}`。
    /// 主控端**不要**在界面上提供这个入口 —— 本机系统会截走这个组合键。
    Sas = 0x06,
    /// 剪贴板（预留，本期不实现）。
    Clipboard = 0x07,
}

impl InputKind {
    /// 从字节还原种类。
    pub fn from_u8(value: u8) -> Result<Self> {
        Ok(match value {
            0x01 => InputKind::MouseMove,
            0x02 => InputKind::MouseButton,
            0x03 => InputKind::MouseWheel,
            0x04 => InputKind::Key,
            0x05 => InputKind::Text,
            0x06 => InputKind::Sas,
            0x07 => InputKind::Clipboard,
            other => return Err(Error::Other(format!("未知的输入事件类型 0x{other:02X}"))),
        })
    }
}

/// 编安全桌面状态（便捷入口，等价于 [`secure_state::encode`]）。
pub fn encode_secure_state(state: u8) -> Vec<u8> {
    secure_state::encode(state)
}

/// 解安全桌面状态（便捷入口，等价于 [`secure_state::decode`]）。
pub fn decode_secure_state(bytes: &[u8]) -> Result<u8> {
    secure_state::decode(bytes)
}

/// 安全桌面状态（被控端 → 主控端）。
///
/// **编码在 `SecureState` 帧的负载里**，只有一个字节。
pub mod secure_state {
    use crate::error::{Error, Result};

    /// 正常桌面。
    pub const NORMAL: u8 = 0;
    /// 锁屏画面（LockApp，在普通桌面上，桌面端自己就能抓）。
    pub const LOCK_APP: u8 = 1;
    /// 登录界面（LogonUI，在 Winlogon 安全桌面上，要靠 helper）。
    pub const LOGON_UI: u8 = 2;
    /// UAC 提权同意框（也在 Winlogon 桌面上）。
    pub const CONSENT: u8 = 3;

    /// 编码成一个字节。
    pub fn encode(state: u8) -> Vec<u8> {
        vec![state]
    }

    /// 解码（负载必须恰好 1 字节）。
    pub fn decode(bytes: &[u8]) -> Result<u8> {
        if bytes.len() != 1 {
            return Err(Error::Other(format!(
                "安全桌面状态负载必须是 1 字节（收到 {} 字节）",
                bytes.len()
            )));
        }
        Ok(bytes[0])
    }
}

/// 隐私屏状态（被控端 → 主控端）。
///
/// **编码在 `PrivacyState` 帧的负载里**，只有一个字节。
///
/// 语义：被控端开启隐私屏后，**真实画面一个字节都不出网**（被控端直接不发视频帧），
/// 主控端据此显示占位，不能再显示最后一帧 —— 最后一帧是隐私开启之前的画面。
pub mod privacy_state {
    use crate::error::{Error, Result};

    /// 隐私屏关闭。
    pub const OFF: u8 = 0;
    /// 隐私屏开启。
    pub const ON: u8 = 1;

    /// 编码成一个字节。
    pub fn encode(enabled: bool) -> Vec<u8> {
        vec![if enabled { ON } else { OFF }]
    }

    /// 解码（负载必须恰好 1 字节）。
    ///
    /// **不认识的值按「关闭」处理**：隐私屏是「挡住画面」的功能，
    /// 遇到怪值宁可当成没开（多显示画面），也不能当成开了（挡住画面）。
    pub fn decode(bytes: &[u8]) -> Result<bool> {
        if bytes.len() != 1 {
            return Err(Error::Other(String::from(r#"隐私屏状态负载必须是 1 字节"#)));
        }
        Ok(bytes[0] == ON)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn 隐私屏状态能编解码往返() {
            assert_eq!(encode(true), vec![ON]);
            assert_eq!(encode(false), vec![OFF]);
            assert!(decode(&[ON]).expect("解隐私屏状态"));
            assert!(!decode(&[OFF]).expect("解隐私屏状态"));
        }

        #[test]
        fn 负载长度不对就是错() {
            assert!(decode(&[]).is_err());
            assert!(decode(&[ON, OFF]).is_err());
        }

        #[test]
        fn 隐私屏帧能往返编解码() {
            use super::super::{Frame, FrameType};
            assert_eq!(
                FrameType::from_u8(0x0E).expect("帧类型"),
                FrameType::PrivacyState
            );
            let frame = Frame {
                kind: FrameType::PrivacyState,
                payload: encode(true),
            };
            let bytes = super::super::encode_frame(&frame).expect("编码帧");
            let back = super::super::decode_frame(&bytes).expect("解码帧");
            assert_eq!(back.kind, FrameType::PrivacyState);
            assert!(decode(&back.payload).expect("解隐私屏状态"));
        }

        #[test]
        fn 不认识的值按关闭处理() {
            // 隐私屏是「挡住画面」的功能：怪值宁可当成没开，也不能当成开了。
            assert!(!decode(&[9]).expect("解隐私屏状态"));
        }
    }
}

/// 主控端 → 被控端：改分辨率 / 帧率 / 码率。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetDisplay {
    /// 分辨率策略：`follow_viewer` / `follow_host` / `custom`。
    pub scale_mode: String,
    /// 目标宽度（`custom` 时用）。
    pub w: u32,
    /// 目标高度（`custom` 时用）。
    pub h: u32,
    /// 目标帧率。
    pub fps: u32,
    /// 目标码率（千比特每秒；0 = 按尺寸与帧率自动算）。
    pub bitrate_kbps: u32,
}

/// 编 [`SetDisplay`]（JSON）。
pub fn encode_set_display(value: &SetDisplay) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

/// 解 [`SetDisplay`]。
pub fn decode_set_display(bytes: &[u8]) -> Result<SetDisplay> {
    serde_json::from_slice(bytes).map_err(|err| Error::Other(format!("解 SetDisplay 失败：{err}")))
}

/// 被控端 → 主控端：改了之后的**实际生效值**。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetDisplayAck {
    /// 实际宽度。
    pub w: u32,
    /// 实际高度。
    pub h: u32,
    /// 实际帧率。
    pub fps: u32,
    /// 实际码率（千比特每秒）。
    pub bitrate_kbps: u32,
    /// 实际用的编码器（`openh264` / `hw-mft:<厂商>`）。
    pub encoder: String,
}

/// 编 [`SetDisplayAck`]（JSON）。
pub fn encode_set_display_ack(value: &SetDisplayAck) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

/// 解 [`SetDisplayAck`]。
pub fn decode_set_display_ack(bytes: &[u8]) -> Result<SetDisplayAck> {
    serde_json::from_slice(bytes)
        .map_err(|err| Error::Other(format!("解 SetDisplayAck 失败：{err}")))
}

/// 一个显示模式（被控端显示器支持的显示模式）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayMode {
    /// 宽度（像素）。
    pub w: u32,
    /// 高度（像素）。
    pub h: u32,
    /// 刷新率（Hz）。
    pub fps: u32,
}

/// 编显示模式列表（JSON）。
pub fn encode_display_mode_list(modes: &[DisplayMode]) -> Vec<u8> {
    serde_json::to_vec(modes).unwrap_or_default()
}

/// 解显示模式列表。
pub fn decode_display_mode_list(bytes: &[u8]) -> Result<Vec<DisplayMode>> {
    serde_json::from_slice(bytes).map_err(|err| Error::Other(format!("解显示模式列表失败：{err}")))
}

/// 主控端 → 被控端：改显示器的真实显示模式（或恢复原状）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetDisplayMode {
    /// 目标宽度。
    pub w: u32,
    /// 目标高度。
    pub h: u32,
    /// 目标刷新率。
    pub fps: u32,
    /// 只恢复原状（`w` / `h` / `fps` 被忽略）。
    #[serde(default)]
    pub restore: bool,
}

/// 编 [`SetDisplayMode`]（JSON）。
pub fn encode_set_display_mode(value: &SetDisplayMode) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

/// 解 [`SetDisplayMode`]。
pub fn decode_set_display_mode(bytes: &[u8]) -> Result<SetDisplayMode> {
    serde_json::from_slice(bytes)
        .map_err(|err| Error::Other(format!("解 SetDisplayMode 失败：{err}")))
}

/// 一个输入事件。
///
/// 不同种类用不同的字段，其余字段留默认值 —— 这样前后端
/// 不用为每种事件定义一个结构体。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InputEvent {
    /// 事件种类。
    pub kind: InputKind,
    /// 鼠标坐标（以被控屏幕的分辨率为准）。
    pub x: u16,
    pub y: u16,
    /// 按键号（0=左 1=中 2=右 3=滚轮上 4=滚轮下）。
    pub button: u8,
    /// 按下还是抬起。
    pub down: bool,
    /// 滚轮位移。
    pub dx: i16,
    pub dy: i16,
    /// 语义键码（**权威**，见 [`crate::desktop::keys`]）。
    pub vk: u16,
    /// 物理扫描码（给 Windows 原生注入用；其它平台忽略）。
    pub scancode: u16,
    /// 文本内容。
    pub text: String,
}

/// 编码一个输入事件。
pub fn encode_input(event: &InputEvent) -> Vec<u8> {
    let mut out = vec![event.kind as u8];
    match event.kind {
        InputKind::MouseMove => {
            out.extend_from_slice(&event.x.to_be_bytes());
            out.extend_from_slice(&event.y.to_be_bytes());
        }
        InputKind::MouseButton => {
            out.push(event.button);
            out.push(u8::from(event.down));
        }
        InputKind::MouseWheel => {
            out.extend_from_slice(&event.dx.to_be_bytes());
            out.extend_from_slice(&event.dy.to_be_bytes());
        }
        InputKind::Key => {
            out.extend_from_slice(&event.vk.to_be_bytes());
            out.push(u8::from(event.down));
            out.extend_from_slice(&event.scancode.to_be_bytes());
        }
        InputKind::Text => {
            out.extend_from_slice(event.text.as_bytes());
        }
        // SAS 与剪贴板是预留位：编码时不带负载。
        InputKind::Sas | InputKind::Clipboard => {}
    }
    out
}

/// 解码一个输入事件。
pub fn decode_input(bytes: &[u8]) -> Result<InputEvent> {
    let kind = InputKind::from_u8(
        *bytes
            .first()
            .ok_or_else(|| Error::Other("输入负载是空的（连类型都没有）".to_string()))?,
    )?;
    let mut event = InputEvent {
        kind,
        ..Default::default()
    };
    let body = &bytes[1..];
    match kind {
        InputKind::MouseMove => {
            if body.len() < 4 {
                return Err(Error::Other("鼠标移动事件太短".to_string()));
            }
            event.x = u16::from_be_bytes([body[0], body[1]]);
            event.y = u16::from_be_bytes([body[2], body[3]]);
        }
        InputKind::MouseButton => {
            if body.len() < 2 {
                return Err(Error::Other("鼠标按键事件太短".to_string()));
            }
            event.button = body[0];
            event.down = body[1] != 0;
        }
        InputKind::MouseWheel => {
            if body.len() < 4 {
                return Err(Error::Other("滚轮事件太短".to_string()));
            }
            event.dx = i16::from_be_bytes([body[0], body[1]]);
            event.dy = i16::from_be_bytes([body[2], body[3]]);
        }
        InputKind::Key => {
            if body.len() < 5 {
                return Err(Error::Other("键盘事件太短".to_string()));
            }
            event.vk = u16::from_be_bytes([body[0], body[1]]);
            event.down = body[2] != 0;
            event.scancode = u16::from_be_bytes([body[3], body[4]]);
        }
        InputKind::Text => {
            event.text = String::from_utf8(body.to_vec())
                .map_err(|err| Error::Other(format!("输入的文本不是合法的 UTF-8：{err}")))?;
        }
        // SAS 与剪贴板是预留位：负载为空。
        InputKind::Sas | InputKind::Clipboard => {}
    }
    Ok(event)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 新帧类型能往返编解码() {
        assert_eq!(FrameType::from_u8(0x09).unwrap(), FrameType::SecureState);
        assert_eq!(FrameType::from_u8(0x0D).unwrap(), FrameType::SetDisplayMode);
        assert_eq!(FrameType::from_u8(0x0E).unwrap(), FrameType::PrivacyState);
        assert_eq!(FrameType::from_u8(0x0F).unwrap(), FrameType::CursorState);
        assert_eq!(FrameType::from_u8(0x10).unwrap(), FrameType::CursorShape);
        assert_eq!(FrameType::from_u8(0x11).unwrap(), FrameType::Ping);
        assert_eq!(FrameType::from_u8(0x12).unwrap(), FrameType::Pong);
        assert_eq!(FrameType::from_u8(0x13).unwrap(), FrameType::HostStats);
        // 未定义的 0x14 仍然 fail-closed
        assert!(FrameType::from_u8(0x14).is_err());
    }

    #[test]
    fn set_display_能往返() {
        let v = SetDisplay {
            scale_mode: "follow_viewer".into(),
            w: 1920,
            h: 1080,
            fps: 60,
            bitrate_kbps: 8000,
        };
        assert_eq!(decode_set_display(&encode_set_display(&v)).unwrap(), v);
    }

    #[test]
    fn 显示模式列表能往返() {
        let v = vec![
            DisplayMode {
                w: 1920,
                h: 1080,
                fps: 60,
            },
            DisplayMode {
                w: 2560,
                h: 1440,
                fps: 60,
            },
        ];
        assert_eq!(
            decode_display_mode_list(&encode_display_mode_list(&v)).unwrap(),
            v
        );
    }

    #[test]
    fn secure_state_只有一字节() {
        assert_eq!(encode_secure_state(2), vec![2]);
        assert_eq!(decode_secure_state(&[2]).unwrap(), 2);
        assert!(decode_secure_state(&[]).is_err());
    }

    #[test]
    fn 帧往返() {
        let frame = Frame {
            kind: FrameType::Video,
            payload: vec![1, 2, 3],
        };
        let bytes = encode_frame(&frame).unwrap();
        assert_eq!(bytes[0..4], [0, 0, 0, 4], "长度是大端 u32 且含类型字节");
        assert_eq!(decode_frame(&bytes).unwrap(), frame);
    }

    #[test]
    fn 帧长上限被拒() {
        let bytes = vec![0xFFu8; 8];
        assert!(decode_frame(&bytes).is_err());
    }

    #[test]
    fn 帧被截断被拒() {
        let frame = Frame {
            kind: FrameType::Video,
            payload: vec![9; 10],
        };
        let mut bytes = encode_frame(&frame).unwrap();
        bytes.truncate(bytes.len() - 3);
        assert!(decode_frame(&bytes).is_err());
    }

    #[test]
    fn 视频负载往返保留关键帧标记() {
        let payload = VideoPayload {
            pts_us: 0x0102_0304_0506_0708,
            keyframe: true,
            seq: 0,
            data: vec![0xAA; 32],
        };
        let bytes = encode_video(&payload);
        let back = decode_video(&bytes).unwrap();
        assert_eq!(back.pts_us, payload.pts_us);
        assert!(back.keyframe);
        assert_eq!(back.data, payload.data);
    }

    #[test]
    fn 视频负载的保留位非零被拒() {
        let mut bytes = encode_video(&VideoPayload {
            pts_us: 1,
            keyframe: true,
            seq: 0,
            data: vec![],
        });
        bytes[8] |= 0x80; // flags 的保留位
        assert!(decode_video(&bytes).is_err());
    }

    #[test]
    fn 反馈计数是累计值() {
        let fb = Feedback {
            recv_frames: 100,
            lost_frames: 3,
            dec_ms: 12,
            queue_ms: 40,
            ..Default::default()
        };
        assert_eq!(decode_feedback(&encode_feedback(&fb)).unwrap(), fb);
    }

    #[test]
    fn 反馈帧能带往返延迟与抖动() {
        let fb = Feedback {
            recv_frames: 100,
            lost_frames: 3,
            dec_ms: 12,
            queue_ms: 40,
            rtt_us: 42_000,
            jitter_us: 1_500,
        };
        let back = decode_feedback(&encode_feedback(&fb)).expect("解反馈");
        assert_eq!(back.rtt_us, 42_000);
        assert_eq!(back.jitter_us, 1_500);
    }

    #[test]
    fn 老对端的反馈负载没有延迟字段也能解() {
        // 老负载只有 4 个 u32。
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&100u32.to_be_bytes());
        bytes.extend_from_slice(&3u32.to_be_bytes());
        bytes.extend_from_slice(&12u32.to_be_bytes());
        bytes.extend_from_slice(&40u32.to_be_bytes());
        let back = decode_feedback(&bytes).expect("解老反馈");
        assert_eq!(back.recv_frames, 100);
        assert_eq!(back.queue_ms, 40);
        assert_eq!(back.rtt_us, 0);
        assert_eq!(back.jitter_us, 0);
    }

    #[test]
    fn 反馈负载太短要报错() {
        assert!(decode_feedback(&[0, 1, 2]).is_err());
    }

    #[test]
    fn 输入事件往返() {
        let ev = InputEvent {
            kind: InputKind::Key,
            x: 0,
            y: 0,
            button: 0,
            down: true,
            dx: 0,
            dy: 0,
            vk: 0x41,
            scancode: 0x1E,
            text: String::new(),
        };
        assert_eq!(decode_input(&encode_input(&ev)).unwrap(), ev);
    }

    #[test]
    fn 文本事件带_utf8() {
        let ev = InputEvent {
            kind: InputKind::Text,
            x: 0,
            y: 0,
            button: 0,
            down: false,
            dx: 0,
            dy: 0,
            vk: 0,
            scancode: 0,
            text: "你好".into(),
        };
        assert_eq!(decode_input(&encode_input(&ev)).unwrap().text, "你好");
    }

    #[test]
    fn 主体解码与整帧解码一致() {
        let frame = Frame {
            kind: FrameType::Video,
            payload: vec![7, 8, 9],
        };
        let bytes = encode_frame(&frame).unwrap();
        // 主体（去掉 4 字节长度前缀）。
        assert_eq!(decode_body(&bytes[4..]).unwrap(), frame);
    }

    #[test]
    fn 主体为空被拒() {
        assert!(decode_body(&[]).is_err());
    }

    #[test]
    fn 未知帧类型被拒() {
        let mut bytes = vec![0u8; 5];
        bytes[0..4].copy_from_slice(&1u32.to_be_bytes());
        bytes[4] = 0x7F;
        assert!(decode_frame(&bytes).is_err());
    }

    #[test]
    fn 心跳带输入状态且兼容只有时间戳的老版本() {
        let bytes = encode_heartbeat(12345, InputState::Blocked);
        assert_eq!(bytes.len(), 9);
        assert_eq!(
            decode_heartbeat(&bytes).unwrap(),
            (12345, InputState::Blocked)
        );
        // 老版本只发 8 字节（纯时间戳）→ 状态按 Ok。
        let old = 12345u64.to_be_bytes();
        assert_eq!(decode_heartbeat(&old).unwrap(), (12345, InputState::Ok));
        assert!(decode_heartbeat(&[1, 2, 3]).is_err());
    }

    #[test]
    fn 光标状态能编解码往返() {
        let value = cursor_state::CursorState {
            x: 1920,
            y: 1080,
            shape_id: 3,
            visible: true,
        };
        let bytes = cursor_state::encode(&value);
        assert_eq!(bytes.len(), 6, "光标状态负载固定 6 字节");
        let back = cursor_state::decode(&bytes).expect("解光标状态");
        assert_eq!(back, value);
    }

    #[test]
    fn 光标状态负载长度不对就是错() {
        assert!(cursor_state::decode(&[0, 1, 2]).is_err());
        assert!(cursor_state::decode(&[0, 1, 2, 3, 4, 5, 6]).is_err());
    }

    #[test]
    fn 光标形状能编解码往返() {
        let value = cursor_shape::CursorShape {
            shape_id: 7,
            width: 2,
            height: 2,
            hot_x: -1,
            hot_y: 0,
            rgba: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
        };
        let bytes = cursor_shape::encode(&value);
        assert_eq!(bytes.len(), 5 + 16, "头 5 字节 + 像素");
        let back = cursor_shape::decode(&bytes).expect("解光标形状");
        assert_eq!(back, value);
    }

    #[test]
    fn 光标形状像素长度对不上就是错() {
        let bytes = cursor_shape::encode(&cursor_shape::CursorShape {
            shape_id: 1,
            width: 2,
            height: 2,
            hot_x: 0,
            hot_y: 0,
            rgba: vec![0; 16],
        });
        let mut bad = bytes.clone();
        bad.pop();
        assert!(cursor_shape::decode(&bad).is_err());
    }

    #[test]
    fn 新帧类型的编号不能与既有帧撞车() {
        assert_eq!(
            FrameType::from_u8(0x0F).expect("帧类型"),
            FrameType::CursorState
        );
        assert_eq!(
            FrameType::from_u8(0x10).expect("帧类型"),
            FrameType::CursorShape
        );
        assert_eq!(FrameType::from_u8(0x11).expect("帧类型"), FrameType::Ping);
        assert_eq!(FrameType::from_u8(0x12).expect("帧类型"), FrameType::Pong);
    }

    #[test]
    fn 能力位不与既有位撞车() {
        assert_eq!(caps::CURSOR_CHANNEL, 0x10);
        assert_eq!(caps::LATENCY_PROBE, 0x20);
        // ALL 保持一期到三期那四个位不变。
        assert_eq!(
            caps::ALL,
            caps::SECURE_DESKTOP | caps::SET_DISPLAY | caps::DISPLAY_MODE | caps::PRIVACY_SCREEN
        );
    }

    #[test]
    fn ping_pong_能往返() {
        let bytes = ping::encode(42);
        assert_eq!(ping::decode(&bytes).expect("解 ping"), 42);
        let bytes = pong::encode(42, 1_700_000_000_000_000, 1234, 1_699_999_999_000_000);
        let (seq, host_ts_us, rtt, pts_base_us) = pong::decode(&bytes).expect("解 pong");
        assert_eq!(seq, 42);
        assert_eq!(host_ts_us, 1_700_000_000_000_000);
        assert_eq!(rtt, 1234);
        assert_eq!(pts_base_us, 1_699_999_999_000_000);
    }

    /// **老对端的 Pong 只有 12 字节**（没有被控端时间戳）——
    /// 解码要容忍，不能报错。
    #[test]
    fn 老对端的_pong_也能解() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&7u64.to_be_bytes());
        bytes.extend_from_slice(&1234u32.to_be_bytes());
        let (seq, host_ts_us, rtt, pts_base_us) = pong::decode(&bytes).expect("老 pong 也要能解");
        assert_eq!(seq, 7);
        assert_eq!(host_ts_us, 0, "没有时间戳就是 0");
        assert_eq!(rtt, 1234);
        assert_eq!(pts_base_us, 0, "老对端没有会话基准");
    }

    /// **视频负载带序号能往返**（主控端靠它算丢包率）。
    #[test]
    fn 视频负载带序号能往返() {
        let payload = VideoPayload {
            pts_us: 123_456,
            keyframe: true,
            seq: 42,
            data: vec![1, 2, 3, 4],
        };
        let bytes = encode_video(&payload);
        let decoded = decode_video(&bytes).expect("解视频负载");
        assert_eq!(decoded.pts_us, 123_456);
        assert!(decoded.keyframe);
        assert_eq!(decoded.seq, 42);
        assert_eq!(decoded.data, vec![1, 2, 3, 4]);
    }

    /// **老对端的视频负载没有序号** —— 解码要容忍（seq = 0），
    /// 而且**码流内容不能错位**。
    #[test]
    fn 老对端的视频负载没有序号() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&9u64.to_be_bytes());
        bytes.push(FLAG_KEYFRAME);
        bytes.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
        let decoded = decode_video(&bytes).expect("老视频负载也要能解");
        assert_eq!(decoded.seq, 0);
        assert!(decoded.keyframe);
        assert_eq!(decoded.data, vec![0xAA, 0xBB, 0xCC], "码流不能错位");
    }

    /// **没有序号时不写序号**（与老格式逐字节一致）。
    #[test]
    fn 没有序号时格式与老版一致() {
        let payload = VideoPayload {
            pts_us: 1,
            keyframe: false,
            seq: 0,
            data: vec![9, 9],
        };
        let bytes = encode_video(&payload);
        assert_eq!(bytes.len(), 9 + 2, "不该多写序号");
    }

    /// **被控端统计能往返**（会话信息面板的数据源）。
    #[test]
    fn 被控端统计能往返() {
        let stats = HostStats {
            os: "Windows 11 64-bit".to_string(),
            version: "0.1.1".to_string(),
            capture: "DXGI".to_string(),
            encoder: "hw-mft:intel".to_string(),
            codec: "H.264".to_string(),
            width: 1920,
            height: 1080,
            fps: 30,
            bitrate_kbps: 8000,
            frames_sent: 1234,
            bytes_sent: 5678,
            frames_dropped: 9,
            capture_ms: 22.5,
            convert_ms: 5.5,
            encode_ms: 35.0,
        };
        let bytes = encode_host_stats(&stats);
        let decoded = decode_host_stats(&bytes).expect("解被控端统计");
        assert_eq!(decoded.os, "Windows 11 64-bit");
        assert_eq!(decoded.capture, "DXGI");
        assert_eq!(decoded.encoder, "hw-mft:intel");
        assert_eq!(decoded.frames_sent, 1234);
        assert_eq!(decoded.frames_dropped, 9);
        assert!((decoded.encode_ms - 35.0).abs() < 0.001);
    }

    /// **新能力位不与既有位撞车**（撞了会让老对端误判）。
    #[test]
    fn 新能力位不与既有位撞车() {
        assert_eq!(caps::HOST_STATS, 0x80);
        assert_eq!(caps::CONTROL_CHANNEL, 0x40);
        assert_eq!(caps::CURSOR_CHANNEL, 0x10);
        assert_eq!(caps::LATENCY_PROBE, 0x20);
        // ALL 保持一期到三期那四个位不变（**新位不能进 ALL** ——
        // 它引入新帧类型，老主控端收到会直接拆会话）。
        assert_eq!(
            caps::ALL,
            caps::SECURE_DESKTOP | caps::SET_DISPLAY | caps::DISPLAY_MODE | caps::PRIVACY_SCREEN
        );
        assert_eq!(caps::ALL & caps::HOST_STATS, 0);
    }
}
