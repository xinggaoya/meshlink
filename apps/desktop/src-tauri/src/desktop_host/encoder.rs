//! **编码器**（软编 OpenH264 + 硬编 Media Foundation）。
//!
//! * [`OpenH264Encoder`] —— 软编，三个平台共用，是兜底。
//! * [`mf::MfEncoder`] —— Windows 的 Media Foundation H.264 硬编
//!   （Intel QSV / NVIDIA NVENC / AMD AMF 走同一个接口）。

use super::{EncodedFrame, Encoder, YuvFrame, annex_b_nal_types, nv12_to_i420};
use meshlink_core::error::{Error, Result};
use openh264::encoder::{EncoderConfig, RateControlMode, UsageType};
use openh264::formats::YUVSlices;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Media Foundation 硬编码（Windows only）。
#[cfg(windows)]
pub mod mf;

/// 关键帧的间隔（毫秒）。
const KEYFRAME_INTERVAL_MS: u64 = 2000;
/// 默认码率（4 Mbps）。
const DEFAULT_BITRATE_BPS: u32 = 4_000_000;

/// OpenH264 编码器。
pub struct OpenH264Encoder {
    inner: openh264::encoder::Encoder,
    /// 当前配置的码率（比特每秒）。
    bitrate_bps: u32,
    /// 待生效的新码率（超过 20% 变化时重建编码器）。
    pending_bitrate_bps: Option<u32>,
    /// 当前编码器绑定的宽高（分辨率变化时自动重建）。
    configured_size: Option<(u32, u32)>,
    /// 编码用途（重建编码器时要沿用）。
    usage: UsageType,
    /// 上一次真正产出关键帧的时间（`None` = 还没出过首帧，下一帧必出关键帧）。
    last_key_ms: Option<u64>,
}

impl OpenH264Encoder {
    /// 建一个编码器。
    pub fn new() -> Result<Self> {
        // **Camera 而不是 ScreenContent**：真机基准（1080p，release）ScreenContent
        // 93 ms/帧（11 fps 上限）、Camera 57 ms/帧（18 fps）—— 快 1.6 倍，
        // 文字画质差异很小。桌面串流的瓶颈是编码速度，不是屏幕内容专项优化。
        Self::with_usage(DEFAULT_BITRATE_BPS, UsageType::CameraVideoRealTime)
    }

    /// 当前配置的宽高。
    pub fn size(&self) -> (u32, u32) {
        self.configured_size.unwrap_or((0, 0))
    }

    /// 按指定 usage 建编码器（基准测试 / 调优用）。
    pub fn with_usage(bitrate_bps: u32, usage: UsageType) -> Result<Self> {
        let inner = build_inner_with(bitrate_bps, usage)?;
        Ok(Self {
            inner,
            bitrate_bps: bitrate_bps.clamp(300_000, 20_000_000),
            pending_bitrate_bps: None,
            configured_size: None,
            last_key_ms: None,
            usage,
        })
    }
}

/// 按指定的 usage 建编码器（基准测试用）。
fn build_inner_with(bitrate_bps: u32, usage: UsageType) -> Result<openh264::encoder::Encoder> {
    let bps = bitrate_bps.clamp(300_000, 20_000_000);
    let config = EncoderConfig::new()
        .usage_type(usage)
        .rate_control_mode(RateControlMode::Bitrate)
        .bitrate(openh264::encoder::BitRate::from_bps(bps))
        .max_frame_rate(openh264::encoder::FrameRate::from_hz(30.0))
        .skip_frames(true)
        .complexity(openh264::encoder::Complexity::Low)
        .intra_frame_period(openh264::encoder::IntraFramePeriod::from_num_frames(60));
    openh264::encoder::Encoder::with_api_config(openh264::OpenH264API::from_source(), config)
        .map_err(|err| Error::Other(format!("建 OpenH264 编码器失败：{err}")))
}

impl Encoder for OpenH264Encoder {
    /// 原地改尺寸：重建内部编码器但**不换掉外层对象**。
    ///
    /// 对调用方来说编码器对象没变 —— 会话不用重建、码率与用途设置都留着。
    ///
    /// **帧率改不了**（OpenH264 的 `max_frame_rate` 建时就定死）—— 帧率变化仍走重建路径。
    fn try_resize(&mut self, width: u32, height: u32, _fps: u32) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        // 待生效的码率变化在这里一起生效（重建时顺手用上）。
        let bps = self.pending_bitrate_bps.take().unwrap_or(self.bitrate_bps);
        let usage = self.usage;
        match build_inner_with(bps, usage) {
            Ok(inner) => {
                self.inner = inner;
                self.bitrate_bps = bps;
                self.configured_size = Some((width, height));
                // 换了编码器 → 下一帧要关键帧（参数集变了）。
                self.last_key_ms = None;
                true
            }
            Err(_) => false,
        }
    }

    fn set_bitrate_bps(&mut self, bps: u32) {
        let clamped = bps.clamp(300_000, 20_000_000);
        let diff = clamped.abs_diff(self.bitrate_bps);
        if diff * 5 >= self.bitrate_bps {
            self.pending_bitrate_bps = Some(clamped);
        }
    }

    fn name(&self) -> &str {
        "openh264"
    }

    fn encode(
        &mut self,
        frame: &YuvFrame<'_>,
        pts_us: u64,
        force_key: bool,
    ) -> Result<Option<EncodedFrame>> {
        // 软编只吃 I420 —— 收到 NV12 就拆回来（正常路径不会走到）。
        let owned;
        let frame = match frame {
            YuvFrame::I420(inner) => *inner,
            YuvFrame::Nv12(inner) => {
                owned = nv12_to_i420(inner);
                &owned
            }
        };
        if frame.width == 0 || frame.height == 0 {
            return Ok(None);
        }
        let size = (frame.width, frame.height);
        let size_changed = self.configured_size.is_some_and(|prev| prev != size);
        if size_changed || self.pending_bitrate_bps.is_some() {
            let next_bps = self.pending_bitrate_bps.take().unwrap_or(self.bitrate_bps);
            self.inner = build_inner_with(next_bps, self.usage)?;
            self.bitrate_bps = next_bps;
            self.last_key_ms = None;
        }
        self.configured_size = Some(size);

        let now_ms = pts_us / 1000;
        let want_key = force_key
            || match self.last_key_ms {
                None => true,
                Some(last) => now_ms.saturating_sub(last) >= KEYFRAME_INTERVAL_MS,
            };
        if want_key {
            self.inner.force_intra_frame();
        }

        let width = frame.width as usize;
        let height = frame.height as usize;
        let slices = YUVSlices::new(
            (&frame.y[..], &frame.u[..], &frame.v[..]),
            (width, height),
            (width, width / 2, width / 2),
        );
        let bitstream = self
            .inner
            .encode(&slices)
            .map_err(|err| Error::Other(format!("OpenH264 编码失败：{err}")))?;
        if matches!(
            bitstream.frame_type(),
            openh264::encoder::FrameType::Skip | openh264::encoder::FrameType::Invalid
        ) {
            return Ok(None);
        }
        let data = bitstream.to_vec();
        if data.is_empty() {
            return Ok(None);
        }
        let nals = annex_b_nal_types(&data);
        let keyframe =
            bitstream.frame_type() == openh264::encoder::FrameType::IDR || nals.contains(&5);
        if keyframe {
            self.last_key_ms = Some(now_ms);
        }
        Ok(Some(EncodedFrame {
            pts_us,
            keyframe,
            data,
        }))
    }
}

/// 硬编并发的进程级上限（Intel 消费级芯片实测 2–3 路）。
pub const HW_SESSION_LIMIT: usize = 3;

/// 当前占用的硬编路数。
static HW_SESSIONS: AtomicUsize = AtomicUsize::new(0);

/// 硬编许可的守卫（drop 时自动归还）。
pub struct HwSessionGuard {
    _private: (),
}

impl Drop for HwSessionGuard {
    fn drop(&mut self) {
        HW_SESSIONS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 拿一个硬编许可；满了返回 `None`。
pub fn hw_session_slot() -> Option<HwSessionGuard> {
    // `fetch_update` 保证不会超发。
    match HW_SESSIONS.try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
        (count < HW_SESSION_LIMIT).then_some(count + 1)
    }) {
        Ok(_) => Some(HwSessionGuard { _private: () }),
        Err(_) => None,
    }
}

/// 选编码器：优先硬编（`prefer_hw`），失败自动回落软编。
///
/// 返回 `(编码器, 实际用的编码器标识)` —— 标识会如实写进 `HelloAck.encoder`，
/// 主控端能看到「这台机器用的是硬编还是软编」。
/// 硬编码器卡死之后，多久之内一律先用软编。
///
/// **只有 Windows 用得到**（硬编只有那儿有）—— 别的平台上留着就是死代码
/// （clippy 的 \`dead_code\` 会拦人）。
#[cfg(windows)]
const HW_STALL_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// 硬编码器「冷却到什么时候」（`None` = 没卡死过）。
static HW_COOLDOWN_UNTIL: std::sync::Mutex<Option<std::time::Instant>> =
    std::sync::Mutex::new(None);

/// 硬编码器卡死了：接下来 [`HW_STALL_COOLDOWN`] 内建编码器一律先用软编。
///
/// 卡死一次要等 5 秒超时才发现，再建一个新的硬编大概率还是卡 ——
/// 主控端看到的就是「黑 5 秒、好一下、又黑 5 秒」。
#[cfg(windows)]
pub(super) fn note_hw_stall() {
    if let Ok(mut until) = HW_COOLDOWN_UNTIL.lock() {
        *until = Some(std::time::Instant::now() + HW_STALL_COOLDOWN);
    }
}

/// 硬编码器是否还在冷却期内。
fn hw_cooling_down() -> bool {
    HW_COOLDOWN_UNTIL
        .lock()
        .ok()
        .and_then(|guard| *guard)
        .is_some_and(|until| until > std::time::Instant::now())
}

pub fn pick_encoder(
    prefer_hw: bool,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> (Box<dyn Encoder>, String) {
    if prefer_hw {
        if hw_cooling_down() {
            tracing::info!("硬编码器刚卡死过，冷却期内先用软编");
        } else {
            // 并发满了就回落软编（用户无感）。
            if let Some(_guard) = hw_session_slot() {
                match build_hw_encoder(width, height, fps, bitrate_bps) {
                    Ok((encoder, name)) => return (encoder, name),
                    Err(err) => {
                        tracing::warn!("硬编码器初始化失败，回落软编：{err}");
                    }
                }
            } else {
                tracing::info!("硬编并发已满（{HW_SESSION_LIMIT} 路），本次用软编");
            }
        }
    }
    match OpenH264Encoder::with_usage(bitrate_bps, UsageType::CameraVideoRealTime) {
        Ok(encoder) => (Box::new(encoder), "openh264".to_string()),
        Err(err) => {
            // 软编都建不起来 —— 只能返回一个「什么都不做」的编码器，
            // 否则会话根本开不起来；上层会看到没有帧。
            tracing::error!("软编码器也初始化失败：{err}");
            (Box::new(BrokenEncoder), "broken".to_string())
        }
    }
}

/// 建硬编码器（Windows 上走 MFT；其它平台没有硬编）。
#[cfg(windows)]
fn build_hw_encoder(
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> Result<(Box<dyn Encoder>, String)> {
    let encoder = mf::MfEncoder::new(width, height, fps, bitrate_bps)?;
    let name = hw_encoder_name();
    Ok((Box::new(encoder), name))
}

/// 建硬编码器（非 Windows 没有硬编）。
#[cfg(not(windows))]
fn build_hw_encoder(
    _width: u32,
    _height: u32,
    _fps: u32,
    _bitrate_bps: u32,
) -> Result<(Box<dyn Encoder>, String)> {
    Err(Error::Other("本平台没有硬编码器".to_string()))
}

/// 硬编码器的标识（含厂商），比如 `hw-mft:intel`。
#[cfg(windows)]
fn hw_encoder_name() -> String {
    let list = mf::available_hw_encoders();
    for name in &list {
        let vendor = mf::vendor_from_name(name);
        if vendor != "unknown" {
            return format!("hw-mft:{vendor}");
        }
    }
    match list.first() {
        Some(name) => format!("hw-mft:{}", mf::vendor_from_name(name)),
        None => "hw-mft:unknown".to_string(),
    }
}

/// 建不起来时用的空编码器（只让会话能开起来，不产帧）。
struct BrokenEncoder;

/// 换编码器期间占位的空编码器（什么都不编）。
///
/// 换编码器时先把旧的从槽里拿出来彻底释放，再建新的 —— 中间这一小段槽里放的就是它。
pub(super) fn placeholder_encoder() -> Box<dyn Encoder> {
    Box::new(BrokenEncoder)
}

impl Encoder for BrokenEncoder {
    fn encode(
        &mut self,
        _frame: &YuvFrame<'_>,
        _pts_us: u64,
        _force_key: bool,
    ) -> Result<Option<EncodedFrame>> {
        Ok(None)
    }

    fn set_bitrate_bps(&mut self, _bps: u32) {}

    fn name(&self) -> &str {
        "broken"
    }
}

/// 测试用的串行锁 —— 硬编许可是**进程级**的，测试并行会互相干扰。
#[cfg(test)]
pub(crate) static TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod factory_tests {
    use super::*;

    /// 拿测试串行锁（硬编许可计数是进程级的）。
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        TEST_SERIAL.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// 只会用默认实现的假编码器。
    #[derive(Default)]
    struct FakeResizableEncoder;

    impl Encoder for FakeResizableEncoder {
        fn encode(
            &mut self,
            _frame: &YuvFrame<'_>,
            _pts_us: u64,
            _force_key: bool,
        ) -> Result<Option<EncodedFrame>> {
            Ok(None)
        }

        fn set_bitrate_bps(&mut self, _bps: u32) {}

        fn name(&self) -> &str {
            "fake"
        }
    }

    /// **默认实现不支持原地改尺寸** —— 调用方要能回落到重建路径。
    #[test]
    fn 编码器默认不支持原地改尺寸() {
        let mut encoder = FakeResizableEncoder;
        assert!(!encoder.try_resize(1280, 720, 30));
    }

    /// **软编能原地改尺寸** —— 换分辨率不用重建整个编码器。
    #[test]
    fn 软编能原地改尺寸() {
        let mut encoder = OpenH264Encoder::new().expect("建软编");
        assert!(encoder.try_resize(1280, 720, 30), "软编应该能原地改尺寸");
        assert_eq!(encoder.size(), (1280, 720));
    }

    /// **改到非法尺寸要拒绝** —— 不能把 0 宽高写进状态里。
    #[test]
    fn 软编拒绝非法尺寸() {
        let mut encoder = OpenH264Encoder::new().expect("建软编");
        assert!(!encoder.try_resize(0, 720, 30));
        assert!(!encoder.try_resize(1280, 0, 30));
    }

    #[test]
    fn 不想要硬编时用软编() {
        let _guard = serial();
        let (enc, name) = pick_encoder(false, 1920, 1080, 30, 8_000_000);
        assert_eq!(name, "openh264");
        let _ = enc;
    }

    #[test]
    fn 硬编初始化失败时回落到软编且标识如实() {
        let _guard = serial();
        // 传一个硬编必然失败的尺寸（0×0）→ 必须回软编，不 panic。
        let (enc, name) = pick_encoder(true, 0, 0, 30, 8_000_000);
        assert_eq!(name, "openh264");
        let _ = enc;
    }

    #[test]
    fn 硬编并发计数到了上限就拿不到许可() {
        let _guard = serial();
        let g1 = hw_session_slot();
        let g2 = hw_session_slot();
        let g3 = hw_session_slot();
        let g4 = hw_session_slot();
        assert!(g1.is_some() && g2.is_some() && g3.is_some());
        assert!(g4.is_none(), "第 4 路不该拿到硬编许可");
    }
}
