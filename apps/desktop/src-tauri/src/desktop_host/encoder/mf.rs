//! **Media Foundation H.264 硬件编码器**（Windows only）。
//!
//! ## 为什么走 MFT
//!
//! Media Foundation 的 H.264 硬编 MFT 是 **Intel QSV / NVIDIA NVENC / AMD AMF**
//! 共同走的标准接口 —— 换厂商不用改代码。MFT 是 Windows 自带的
//! （`mfplat.dll` / `mfreadwrite.dll`），**不需要用户装任何运行时**。
//!
//! ## 关键点（都是踩过的坑）
//!
//! 1. **专用 OS 线程**：MFT 是 COM 对象，`GetEvent` 是阻塞的。
//!    整个编码器住在一条专用线程上，COM apartment 平衡，也不会占住 tokio worker。
//! 2. **先解锁再干活**：硬件 MFT 一定是异步的（`MF_TRANSFORM_ASYNC`），
//!    必须在**任何其它调用之前**设 `MF_TRANSFORM_ASYNC_UNLOCK = 1`。
//! 3. **先输出类型后输入类型**：反了会返回 `MF_E_TRANSFORM_TYPE_NOT_SET`。
//! 4. **`MF_MT_FRAME_SIZE` 高 32 位是宽、低 32 位是高** —— 反了是经典 bug。
//! 5. **`MF_E_NOTACCEPTING` 不是错误**：输入队列满了，回去等下一个事件。
//! 6. **Baseline profile**：高 profile 的 SPS 带 scaling matrix，
//!    前端 `parseSps` 会解不出来 → 黑屏。Baseline 天然无 B 帧（低延迟）。
//! 7. **颜色范围要一致**：输入是 limited range（`MFNominalRange_16_235`），
//!    和一期的定点转换对得上。
//!
//! ## 参考实现
//!
//! `moq-video` 的 `encode/backend/mediafoundation.rs`（MIT / Apache-2.0）——
//! **只读源码抄思路，不引入那个 crate**（它会拖进 wgpu + moq 栈）。
//! 交叉对照 FFmpeg 的 `libavcodec/mfenc.c` 与 Chromium 的
//! `media_foundation_video_encode_accelerator_win.cc`。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use meshlink_core::error::{Error, Result};
use windows::core::Interface;

use super::super::{EncodedFrame, Encoder, Nv12Frame, YuvFrame};

/// 编码器线程与调用方之间的命令。
enum Command {
    /// 送一帧进去。
    Frame {
        /// 帧序号（用来对上输出）。
        id: u64,
        /// 像素数据。
        nv12: Nv12Frame,
        /// 时间戳（微秒）。
        pts_us: u64,
        /// 要关键帧。
        force_key: bool,
    },
    /// 改码率（比特每秒）。
    SetBitrate(u32),
    /// **原地改尺寸**（重新协商输入 / 输出类型，不销毁 MFT 实例）。
    Resize {
        /// 新宽度（像素）。
        width: u32,
        /// 新高度（像素）。
        height: u32,
        /// 新帧率。
        fps: u32,
        /// 回话（改成功 / 失败）。
        reply: Sender<Result<()>>,
    },
    /// 停。
    Stop,
}

/// 编码器线程回传的输出。
enum Output {
    /// 编出一帧。
    Frame {
        /// 对应的输入帧序号。
        id: u64,
        /// 码流（Annex-B）。
        data: Vec<u8>,
        /// 是不是关键帧。
        keyframe: bool,
        /// 时间戳（微秒）。
        pts_us: u64,
    },
    /// 出错了（调用方要能回落软编）。
    Error(String),
}

/// 编码线程与调用方共享的动态状态。
#[derive(Default)]
struct Shared {
    /// 目标码率（比特每秒）。
    bitrate_bps: AtomicU32,
    /// 请求下一帧是关键帧。
    force_key: AtomicBool,
    /// 编码线程是否还活着。
    alive: AtomicBool,
    /// 编码器**卡死了**（送了帧却一直不出）：这个 MFT 已经不可信，
    /// 收流时**不能再调用它**（见 `encoder_loop_inner` 里对 `Stop` 的处理）。
    wedged: AtomicBool,
}

/// Media Foundation H.264 硬编码器。
pub struct MfEncoder {
    /// 送到编码线程的命令。
    tx: Sender<Command>,
    /// 编码线程回传的输出。
    rx: Receiver<Output>,
    /// 编码线程。
    handle: Option<std::thread::JoinHandle<()>>,
    /// 共享的动态状态。
    shared: Arc<Shared>,
    /// 下一帧的序号。
    next_id: u64,
    /// 编码器标识（含厂商）。
    name: String,
    /// 建的时候定死的尺寸 —— **只接受这个尺寸的帧**（见 `expected_size`）。
    size: (u32, u32),
}

impl MfEncoder {
    /// 建一个硬编码器。
    ///
    /// 失败（枚举不到硬编 / 初始化失败）就返回错误 —— 调用方回落到软编。
    pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(Error::Other(format!("硬编码器尺寸非法：{width}x{height}")));
        }
        // MF 是进程级的：启动一次。
        mf_startup()?;
        let shared = Arc::new(Shared::default());
        shared.bitrate_bps.store(bitrate_bps, Ordering::Relaxed);
        shared.alive.store(true, Ordering::Relaxed);
        let name = encoder_name();

        let (tx, command_rx) = std::sync::mpsc::channel::<Command>();
        let (out_tx, rx) = std::sync::mpsc::channel::<Output>();
        let worker_shared = shared.clone();

        // **专用 OS 线程** —— COM apartment 平衡，`GetEvent` 阻塞不碰 tokio worker。
        let handle = std::thread::Builder::new()
            .name("meshlink-mf-encoder".to_string())
            .spawn(move || {
                let result = encoder_loop(
                    width,
                    height,
                    fps,
                    worker_shared.clone(),
                    command_rx,
                    out_tx.clone(),
                );
                if let Err(err) = result {
                    worker_shared.alive.store(false, Ordering::Relaxed);
                    let _ = out_tx.send(Output::Error(err.to_string()));
                } else {
                    worker_shared.alive.store(false, Ordering::Relaxed);
                }
            })
            .map_err(|err| Error::Other(format!("起编码线程失败：{err}")))?;

        Ok(Self {
            tx,
            rx,
            handle: Some(handle),
            shared,
            next_id: 0,
            name,
            size: (width, height),
        })
    }

    /// 编码器还活着吗（死了就要回落软编）。
    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::Relaxed)
    }

    /// 厂商名（诊断用）。
    pub fn vendor(&self) -> String {
        "mf".to_string()
    }
}

impl MfEncoder {
    /// 编码器标识（含厂商）。
    pub fn encoder_name(&self) -> &str {
        &self.name
    }

    /// **原地改尺寸**：重新协商输入 / 输出类型，**不销毁 MFT 实例**。
    ///
    /// 重建要销毁厂商的硬编实例（Intel 的 DLL 有时限），重建期间画面是黑的 ——
    /// 拖窗口时反复重建就会「一直黑」。
    ///
    /// 厂商 MFT 对「运行中改尺寸」的支持不一致 —— 失败就返回 `false`，
    /// 调用方回落到重建路径。
    fn try_resize(&mut self, width: u32, height: u32, fps: u32) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if self
            .tx
            .send(Command::Resize {
                width,
                height,
                fps,
                reply: reply_tx,
            })
            .is_err()
        {
            // 编码线程已经收工了。
            return false;
        }
        // 等编码线程回话（最多等 3 秒 —— 超时就走重建路径）。
        match reply_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => {
                self.size = (width, height);
                true
            }
            Ok(Err(err)) => {
                tracing::warn!("硬编原地改尺寸失败：{err}");
                false
            }
            Err(_) => {
                tracing::warn!("硬编原地改尺寸超时");
                false
            }
        }
    }
}

impl Encoder for MfEncoder {
    fn name(&self) -> &str {
        &self.name
    }

    /// 原地改尺寸（见 [`MfEncoder::try_resize`]）。
    fn try_resize(&mut self, width: u32, height: u32, fps: u32) -> bool {
        MfEncoder::try_resize(self, width, height, fps)
    }

    fn encode(
        &mut self,
        frame: &YuvFrame<'_>,
        pts_us: u64,
        force_key: bool,
    ) -> Result<Option<EncodedFrame>> {
        let YuvFrame::Nv12(nv12) = frame else {
            return Err(Error::Other("硬编码器只吃 NV12".to_string()));
        };
        if nv12.width == 0 || nv12.height == 0 {
            return Ok(None);
        }
        // **尺寸不对的帧绝不送进 MFT**：它按建好的行跨度读缓冲，帧小了就是越界读
        //（Intel 的 `mfx_mft_h264ve_64.dll` 访问冲突，真机上是「换到更大的分辨率必崩」）。
        // 真机上这条本不该被触发 —— 编码那一级会先按 `expected_size` 把旧帧丢掉；
        // 这里是最后一道闸，所以只丢帧、不算编码失败（不然会误降到软编）。
        if (nv12.width, nv12.height) != self.size {
            tracing::warn!(
                "帧尺寸 {}x{} 与硬编码器 {}x{} 不符，丢掉这一帧",
                nv12.width,
                nv12.height,
                self.size.0,
                self.size.1
            );
            return Ok(None);
        }
        if !self.is_alive() {
            return Err(Error::Other("硬编码器线程已经死了".to_string()));
        }
        // 请求关键帧：告诉编码线程「下一帧要 IDR」。
        self.shared.force_key.store(force_key, Ordering::Relaxed);

        let id = self.next_id;
        self.next_id += 1;
        self.tx
            .send(Command::Frame {
                id,
                nv12: (*nv12).clone(),
                pts_us,
                force_key,
            })
            .map_err(|_| Error::Other("编码线程已经退出".to_string()))?;

        // 等这一帧的输出（编码器是异步的）。
        loop {
            match self.rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Output::Frame {
                    id: out_id,
                    data,
                    keyframe,
                    pts_us: out_pts,
                }) => {
                    if out_id == id {
                        return Ok(Some(EncodedFrame {
                            data,
                            keyframe,
                            pts_us: out_pts,
                        }));
                    }
                    // 我们的帧被 MFT 丢了（它内部有帧率控制）—— 继续等。
                    if out_id > id {
                        return Ok(None);
                    }
                }
                Ok(Output::Error(err)) => {
                    return Err(Error::Other(format!("硬编码失败：{err}")));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    // 这个 MFT 已经不可信了：编码线程收到 Stop 后**不再调用它**。
                    self.shared.wedged.store(true, Ordering::Relaxed);
                    // 一段时间内不再建新的硬编 —— 否则每次会话都要先卡 5 秒才发现。
                    super::note_hw_stall();
                    return Err(Error::Other("硬编码超时（5 秒没出帧）".to_string()));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::Other("硬编码线程已经退出".to_string()));
                }
            }
        }
    }

    fn set_bitrate_bps(&mut self, bps: u32) {
        self.shared.bitrate_bps.store(bps, Ordering::Relaxed);
        let _ = self.tx.send(Command::SetBitrate(bps));
    }

    fn caps(&self) -> meshlink_core::desktop::negotiate::EncoderCaps {
        meshlink_core::desktop::negotiate::HW_CAPS
    }

    fn expected_size(&self) -> Option<(u32, u32)> {
        Some(self.size)
    }

    fn wants_nv12(&self) -> bool {
        // **MFT 的输入类型是 NV12** —— 喂 I420 会直接报错。
        true
    }

    fn request_keyframe(&mut self) {
        self.shared.force_key.store(true, Ordering::Relaxed);
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Stop);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// MF 是进程级的：启动一次（`MFStartup` 只能调一次）。
fn mf_startup() -> Result<()> {
    use std::sync::Once;
    static STARTUP: Once = Once::new();
    let mut failed = false;
    STARTUP.call_once(|| unsafe {
        if let Err(err) = windows::Win32::Media::MediaFoundation::MFStartup(
            windows::Win32::Media::MediaFoundation::MF_VERSION,
            windows::Win32::Media::MediaFoundation::MFSTARTUP_FULL,
        ) {
            tracing::warn!("MFStartup 失败：{err}");
            failed = true;
        }
    });
    if failed {
        return Err(Error::Other("Media Foundation 起不来".to_string()));
    }
    Ok(())
}

/// 本机能用的硬编 MFT 名字（诊断用；枚举不到就返回空 Vec）。
pub fn available_hw_encoders() -> Vec<String> {
    let mut names = Vec::new();
    unsafe {
        use windows::Win32::Media::MediaFoundation::{
            MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
            MFT_REGISTER_TYPE_INFO, MFTEnumEx,
        };
        // **major type 是「视频」，subtype 才是具体格式**（填反了枚举不到东西）。
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: windows::Win32::Media::MediaFoundation::MFMediaType_Video,
            guidSubtype: windows::Win32::Media::MediaFoundation::MFVideoFormat_NV12,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: windows::Win32::Media::MediaFoundation::MFMediaType_Video,
            guidSubtype: windows::Win32::Media::MediaFoundation::MFVideoFormat_H264,
        };
        let mut activates: *mut Option<windows::Win32::Media::MediaFoundation::IMFActivate> =
            std::ptr::null_mut();
        let mut count = 0u32;
        if MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut activates,
            &mut count,
        )
        .is_err()
        {
            return names;
        }
        for index in 0..count as usize {
            let Some(activate) = activates.add(index).as_ref().and_then(|item| item.clone()) else {
                continue;
            };
            // 友好名在**激活对象**的属性上。
            // `IMFActivate` 在 windows-rs 里 `Deref` 到 `IMFAttributes`，
            // 所以直接用它的 `GetAllocatedString` 读 `MFT_FRIENDLY_NAME_Attribute`。
            let mut name = windows::core::PWSTR::null();
            let friendly = activate
                .GetAllocatedString(
                    &windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute,
                    &mut name,
                    std::ptr::null_mut(),
                )
                .is_ok()
                && !name.is_null();
            if friendly {
                let text = name.to_string().unwrap_or_default();
                names.push(text);
                let _ = windows::Win32::Foundation::LocalFree(Some(
                    windows::Win32::Foundation::HLOCAL(name.0 as *mut _),
                ));
                continue;
            }
            // 读不到名字时，退而求其次：用适配器的 PCI 厂商 ID 认厂商。
            let Ok(transform) =
                activate.ActivateObject::<windows::Win32::Media::MediaFoundation::IMFTransform>()
            else {
                continue;
            };
            let Ok(attributes) = transform.GetAttributes() else {
                continue;
            };
            let mut luid = [0u8; 8];
            let mut luid_size = 0u32;
            let got_luid = attributes
                .GetBlob(
                    &windows::Win32::Media::MediaFoundation::MFT_ENUM_ADAPTER_LUID,
                    &mut luid,
                    Some(&mut luid_size),
                )
                .is_ok();
            if got_luid {
                names.push(format!("hw-mft:{}", vendor_from_luid(&luid)));
            } else {
                names.push("hw-mft:未知厂商".to_string());
            }
        }
        windows::Win32::System::Com::CoTaskMemFree(Some(activates as *const _));
    }
    names
}

/// 本机硬编码器的标识（含厂商），比如 `hw-mft:intel`。
pub fn encoder_name() -> String {
    for name in available_hw_encoders() {
        let vendor = vendor_from_name(&name);
        if vendor != "unknown" {
            return format!("hw-mft:{vendor}");
        }
    }
    "hw-mft:unknown".to_string()
}

/// H.264 Baseline profile（`MF_MT_MPEG2_PROFILE` 的值）。
///
/// **必须固定 Baseline（66）** —— High profile 的 SPS 带 `scaling_list`，
/// 前端 `parseSps()` 解析不了会回退到 `FALLBACK_CODEC`，表现是黑屏。
pub const H264_PROFILE_BASELINE: u32 = 66;

/// 从 MFT 友好名里认出厂商。
///
/// 友好名形如 `Intel® Quick Sync Video H.264 Encoder MFT`、
/// `NVIDIA H.264 Encoder MFT`、`AMD AMF Encoder`。
pub fn vendor_from_name(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("intel") || lower.contains("quick sync") || lower.contains("qsv") {
        "intel"
    } else if lower.contains("nvidia") || lower.contains("nvenc") {
        "nvidia"
    } else if lower.contains("amd") || lower.contains("amf") || lower.contains("radeon") {
        "amd"
    } else {
        "unknown"
    }
}

/// 从适配器的 LUID 认出厂商（PCI 厂商 ID 在 LowPart 的头两个字节）。
fn vendor_from_luid(luid: &[u8]) -> &'static str {
    if luid.len() < 2 {
        return "未知";
    }
    let vendor = u16::from(luid[0]) | (u16::from(luid[1]) << 8);
    match vendor {
        0x8086 => "intel",
        0x10DE => "nvidia",
        0x1002 | 0x1022 => "amd",
        _ => "未知",
    }
}

/// 编码线程的主体。
fn encoder_loop(
    width: u32,
    height: u32,
    fps: u32,
    shared: Arc<Shared>,
    command_rx: Receiver<Command>,
    out_tx: Sender<Output>,
) -> Result<()> {
    unsafe { encoder_loop_inner(width, height, fps, shared, command_rx, out_tx) }
}

/// 编码线程的主体（unsafe 部分）。
unsafe fn encoder_loop_inner(
    mut width: u32,
    mut height: u32,
    mut fps: u32,
    shared: Arc<Shared>,
    command_rx: Receiver<Command>,
    out_tx: Sender<Output>,
) -> Result<()> {
    unsafe {
        use windows::Win32::Media::MediaFoundation::{
            ICodecAPI, IMFActivate, IMFMediaEventGenerator, IMFTransform, METransformHaveOutput,
            METransformNeedInput, MF_E_NO_EVENTS_AVAILABLE, MF_EVENT_FLAG_NO_WAIT,
            MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MFMediaType_Video,
            MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
            MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
            MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
            MFVideoFormat_H264, MFVideoFormat_NV12,
        };
        // 1) 枚举硬编 MFT。
        // **major type 是「视频」，subtype 才是具体格式**（填反了枚举不到东西）。
        let input_type = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output_type = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input_type),
            Some(&output_type),
            &mut activates,
            &mut count,
        )
        .map_err(|err| Error::Other(format!("枚举硬编 MFT 失败：{err}")))?;

        let mut transform: Option<IMFTransform> = None;
        for index in 0..count as usize {
            let Some(activate) = activates.add(index).as_ref().and_then(|item| item.clone()) else {
                continue;
            };
            if let Ok(created) = activate.ActivateObject::<IMFTransform>() {
                transform = Some(created);
                break;
            }
        }
        windows::Win32::System::Com::CoTaskMemFree(Some(activates as *const _));
        let transform = transform
            .ok_or_else(|| Error::Other("这台机器没有可用的 H.264 硬编 MFT".to_string()))?;

        // 2) 异步解锁（**必须在任何其它调用之前**）。
        let mut is_async = false;
        if let Ok(attributes) = transform.GetAttributes() {
            is_async = attributes
                .GetUINT32(&MF_TRANSFORM_ASYNC)
                .map(|value| value != 0)
                .unwrap_or(false);
            if is_async {
                attributes
                    .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                    .map_err(|err| Error::Other(format!("解锁异步 MFT 失败：{err}")))?;
            }
        }
        tracing::info!("硬编 MFT：异步={is_async}");

        // 输出样本由谁提供（`MFT_OUTPUT_STREAM_PROVIDES_SAMPLES`）。
        let mft_provides_samples = transform
            .GetOutputStreamInfo(0)
            .map(|info| info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0)
            .unwrap_or(false);
        tracing::info!("硬编 MFT：MFT 自己提供样本={mft_provides_samples}");

        let events: IMFMediaEventGenerator = transform
            .cast()
            .map_err(|err| Error::Other(format!("拿不到事件接口失败：{err}")))?;
        let codec: ICodecAPI = transform
            .cast()
            .map_err(|err| Error::Other(format!("拿不到编码参数接口失败：{err}")))?;

        // 3) 编码参数（**必须在 SetOutputType 之前**，之后改了会被忽略）。
        let mut gop = (fps.max(1) * 2).min(240);
        set_codec_params(&codec, shared.bitrate_bps.load(Ordering::Relaxed), gop)?;

        // 4) 输出类型（**先输出后输入**）。
        let out_media = build_media_type(width, height, fps, true)?;
        transform
            .SetOutputType(0, &out_media, 0)
            .map_err(|err| Error::Other(format!("设输出类型失败：{err}")))?;

        // 5) 输入类型。
        let in_media = build_media_type(width, height, fps, false)?;
        transform
            .SetInputType(0, &in_media, 0)
            .map_err(|err| Error::Other(format!("设输入类型失败：{err}")))?;

        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .map_err(|err| Error::Other(format!("MFT 开始流失败：{err}")))?;
        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            .map_err(|err| Error::Other(format!("MFT 开始流失败：{err}")))?;

        // 6) 事件循环。
        let mut pending: Vec<(u64, Nv12Frame, u64, bool)> = Vec::new();
        // MFT 是否已经表示「可以送输入了」。
        let mut want_input = false;
        // 已经送进 MFT、等输出的那一帧。
        let mut inflight: Option<(u64, Nv12Frame, u64, bool)> = None;
        // **待办的原地改尺寸**（等 MFT 里没有在途的帧了再做）。
        let mut pending_resize: Option<(u32, u32, u32, Sender<Result<()>>)> = None;
        loop {
            // 先把命令消化掉（命令队列是阻塞的，用 try_recv）。
            loop {
                match command_rx.try_recv() {
                    Ok(Command::Frame {
                        id,
                        nv12,
                        pts_us,
                        force_key,
                    }) => {
                        pending.push((id, nv12, pts_us, force_key));
                        if pending.len() > 3 {
                            // 积压太多 → 丢最旧的（保延迟）。
                            pending.remove(0);
                        }
                    }
                    Ok(Command::SetBitrate(bps)) => {
                        let _ = set_codec_params(&codec, bps, gop);
                    }
                    Ok(Command::Resize {
                        width: new_w,
                        height: new_h,
                        fps: new_fps,
                        reply,
                    }) => {
                        // **先记下，等 MFT 里没有在途的帧了再改类型**
                        //（改类型时还有帧在 MFT 里会出错）。
                        pending_resize = Some((new_w, new_h, new_fps, reply));
                    }
                    Ok(Command::Stop) => {
                        finish(&transform, &events, &codec, &shared);
                        return Ok(());
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        finish(&transform, &events, &codec, &shared);
                        return Ok(());
                    }
                }
            }

            // **原地改尺寸**：MFT 里没有在途的帧了才能改类型。
            if let Some((new_w, new_h, new_fps, reply)) = pending_resize.take() {
                if inflight.is_none() {
                    // 排队的帧都是旧尺寸的 —— 改完尺寸就作废了。
                    pending.clear();
                    // **先重协商输出类型再输入类型**（与建编码器时的顺序一致）。
                    let resized = (|| -> Result<()> {
                        let out_media = build_media_type(new_w, new_h, new_fps, true)?;
                        transform
                            .SetOutputType(0, &out_media, 0)
                            .map_err(|err| Error::Other(format!("改输出类型失败：{err}")))?;
                        let in_media = build_media_type(new_w, new_h, new_fps, false)?;
                        transform
                            .SetInputType(0, &in_media, 0)
                            .map_err(|err| Error::Other(format!("改输入类型失败：{err}")))?;
                        Ok(())
                    })();
                    match resized {
                        Ok(()) => {
                            width = new_w;
                            height = new_h;
                            fps = new_fps;
                            gop = (new_fps.max(1) * 2).min(240);
                            let _ = set_codec_params(
                                &codec,
                                shared.bitrate_bps.load(Ordering::Relaxed),
                                gop,
                            );
                            // 尺寸变了 → 下一帧要关键帧（参数集变了）。
                            shared.force_key.store(true, Ordering::Relaxed);
                            let _ = reply.send(Ok(()));
                        }
                        Err(err) => {
                            tracing::warn!("硬编原地改尺寸失败：{err}");
                            let _ = reply.send(Err(err));
                        }
                    }
                } else {
                    // 还有帧在 MFT 里 —— 下一拍再试。
                    pending_resize = Some((new_w, new_h, new_fps, reply));
                }
            }

            // 送帧：**要等 MFT 说「我要输入」**（`METransformNeedInput`）——
            // 直接送会得到 `MF_E_NOTACCEPTING`（MFT 还没 ready）。
            if want_input && !pending.is_empty() {
                let (id, nv12, pts_us, force_key) = pending[0].clone();
                match make_sample(&nv12, pts_us) {
                    Ok(sample) => {
                        // 要关键帧：设一次触发标志。
                        if force_key || shared.force_key.swap(false, Ordering::Relaxed) {
                            let _ = set_force_keyframe(&codec);
                        }
                        match transform.ProcessInput(0, &sample, 0) {
                            Ok(()) => {
                                // 这一帧已经进了 MFT，等它的输出。
                                inflight = Some(pending.remove(0));
                                want_input = false;
                            }
                            Err(err) => {
                                // `MF_E_NOTACCEPTING` = 队列满了，**不是错误**。
                                tracing::debug!("ProcessInput 返回：{err}");
                            }
                        }
                        let _ = id;
                    }
                    Err(err) => {
                        let _ = out_tx.send(Output::Error(format!("造样本失败：{err}")));
                    }
                }
            }

            // 等一个 MFT 事件 —— **永远是有界等待**（非阻塞轮询 + 小睡）。
            // 以前「有帧待送」时会阻塞在 `GetEvent` 上：MFT 一旦不再出事件，
            // 编码线程就再也看不到 `Stop`，回收它的那一步会永远挂着。
            let busy = !pending.is_empty() || inflight.is_some();
            let event = match events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                Ok(event) => event,
                Err(err) if err.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    std::thread::sleep(std::time::Duration::from_millis(if busy { 1 } else { 2 }));
                    continue;
                }
                Err(err) => {
                    let _ = out_tx.send(Output::Error(format!("等 MFT 事件失败：{err}")));
                    end_stream(&transform);
                    return Err(Error::Other(format!("等 MFT 事件失败：{err}")));
                }
            };
            let event_type = event.GetType().unwrap_or_default();
            let status = event.GetStatus();
            tracing::debug!("MFT 事件 type=0x{event_type:x}");

            if let Err(err) = status {
                let _ = out_tx.send(Output::Error(format!("MFT 事件报错：{err}")));
                end_stream(&transform);
                return Err(Error::Other(format!("MFT 事件报错：{err}")));
            }

            if event_type == METransformNeedInput.0 as u32 {
                // MFT 说「可以送输入了」。
                want_input = true;
            } else if event_type == METransformHaveOutput.0 as u32 {
                take_output(
                    &transform,
                    &out_tx,
                    mft_provides_samples,
                    width,
                    height,
                    fps,
                    &mut inflight,
                );
            }
        }
    }
}

/// 收尾：没卡死就按规矩收流再释放；**卡死过就一次都不再调用它**。
///
/// 对一个不再出事件的 MFT 收流 / 释放，都是在厂商 DLL 里赌运气 ——
/// 真机上这个 DLL 访问冲突过（`mfx_mft_h264ve_64.dll`，整个桌面端没了）。
/// 所以卡死过的时候故意不释放这几个 COM 对象：泄漏的是一块显存，
/// 进程退出时系统会收回，比崩溃便宜得多。
unsafe fn finish(
    transform: &windows::Win32::Media::MediaFoundation::IMFTransform,
    events: &windows::Win32::Media::MediaFoundation::IMFMediaEventGenerator,
    codec: &windows::Win32::Media::MediaFoundation::ICodecAPI,
    shared: &Shared,
) {
    if shared.wedged.load(Ordering::Relaxed) {
        tracing::warn!("硬编码器卡死过，直接丢下它的 MFT 对象（不再调用、也不释放）");
        std::mem::forget((transform.clone(), events.clone(), codec.clone()));
        return;
    }
    // SAFETY: 调用方保证 `transform` 是有效的 `IMFTransform`。
    unsafe { end_stream(transform) };
}

/// 按规矩收流：告诉 MFT「流结束了」（它好把内部状态收干净），之后才释放它。
///
/// 直接丢掉一个还在流着的硬编 MFT（尤其紧跟着又建一个新的）是在赌厂商的 DLL。
unsafe fn end_stream(transform: &windows::Win32::Media::MediaFoundation::IMFTransform) {
    use windows::Win32::Media::MediaFoundation::{
        MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_END_STREAMING,
    };
    unsafe {
        let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
        let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
    }
}

/// 按 Annex-B 起始码把码流切成 NAL 单元（测试用）。
#[cfg(test)]
fn split_annexb(data: &[u8]) -> Vec<Vec<u8>> {
    let mut starts: Vec<usize> = Vec::new();
    let mut index = 0usize;
    while index + 3 <= data.len() {
        if data[index] == 0 && data[index + 1] == 0 && data[index + 2] == 1 {
            starts.push(index + 3);
            index += 3;
        } else {
            index += 1;
        }
    }
    let mut nals = Vec::new();
    for (position, begin) in starts.iter().enumerate() {
        let end = starts.get(position + 1).copied().unwrap_or(data.len());
        // 下一个 NAL 之前可能有额外的 0（起始码前缀）。
        let mut stop = end;
        while stop > *begin && data[stop - 1] == 0 {
            stop -= 1;
        }
        if stop > *begin {
            nals.push(data[*begin..stop].to_vec());
        }
    }
    nals
}

/// 从 MFT 取一帧输出。
///
/// `mft_provides_samples` 为 false 时，**我们得自己提供输出样本**
/// （MFT 只告诉我们需要多大的缓冲）。
unsafe fn take_output(
    transform: &windows::Win32::Media::MediaFoundation::IMFTransform,
    out_tx: &Sender<Output>,
    mft_provides_samples: bool,
    width: u32,
    height: u32,
    fps: u32,
    inflight: &mut Option<(u64, Nv12Frame, u64, bool)>,
) {
    use windows::Win32::Media::MediaFoundation::{
        IMFMediaBuffer, MF_E_TRANSFORM_STREAM_CHANGE, MFCreateMemoryBuffer, MFCreateSample,
        MFT_OUTPUT_DATA_BUFFER,
    };
    // SAFETY: 调用方保证 `transform` 是有效的 `IMFTransform`。
    unsafe {
        let mut output = MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: std::mem::ManuallyDrop::new(None),
            dwStatus: 0,
            pEvents: std::mem::ManuallyDrop::new(None),
        };
        // MFT 不提供样本时，自己造一个（大小按输出流信息）。
        let mut owned_buffer: Option<IMFMediaBuffer> = None;
        if !mft_provides_samples {
            let size = transform
                .GetOutputStreamInfo(0)
                .map(|info| info.cbSize.max(1))
                .unwrap_or(1 << 20);
            match MFCreateMemoryBuffer(size) {
                Ok(buffer) => {
                    match MFCreateSample() {
                        Ok(sample) => {
                            let _ = sample.AddBuffer(&buffer);
                            output.pSample = std::mem::ManuallyDrop::new(Some(sample));
                        }
                        Err(err) => {
                            tracing::debug!("造输出样本失败：{err}");
                        }
                    }
                    owned_buffer = Some(buffer);
                }
                Err(err) => {
                    tracing::debug!("造输出缓冲失败：{err}");
                }
            }
        }

        let mut status = 0u32;
        // `MF_E_TRANSFORM_STREAM_CHANGE` 时重新协商输出类型再重试（最多 3 次）。
        let mut got_output = false;
        for _ in 0..3u32 {
            match transform.ProcessOutput(0, std::slice::from_mut(&mut output), &mut status) {
                Ok(()) => {
                    got_output = true;
                    break;
                }
                Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // **输出流变了**（MFT 确定了实际参数）—— 重新协商再试。
                    match build_media_type(width, height, fps, true) {
                        Ok(media) => {
                            if let Err(err) = transform.SetOutputType(0, &media, 0) {
                                tracing::debug!("重新协商输出类型失败：{err}");
                                break;
                            }
                        }
                        Err(err) => {
                            tracing::debug!("重建输出媒体类型失败：{err}");
                            break;
                        }
                    }
                }
                Err(err) => {
                    // `MF_E_TRANSFORM_NEED_MORE_INPUT` 是正常流程的一部分。
                    tracing::debug!("ProcessOutput 返回：{err}");
                    break;
                }
            }
        }
        if got_output
            && let Some(sample) = output.pSample.as_ref()
            && let Ok(data) = sample_to_annexb(sample)
        {
            let keyframe = sample_is_keyframe(sample);
            // 时间戳从**已送入的那一帧**拿（样本上的是解码时间戳）。
            if let Some((id, _, pts_us, _)) = inflight.take() {
                let _ = out_tx.send(Output::Frame {
                    id,
                    data,
                    keyframe,
                    pts_us,
                });
            }
        }
        let _ = owned_buffer;
    }
}

/// 设编码参数。
unsafe fn set_codec_params(
    codec: &windows::Win32::Media::MediaFoundation::ICodecAPI,
    bitrate_bps: u32,
    gop: u32,
) -> Result<()> {
    unsafe {
        use windows::Win32::Foundation::VARIANT_BOOL;
        use windows::Win32::Media::MediaFoundation::{
            CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonMeanBitRate,
            CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
            CODECAPI_AVEncMPVGOPSize, CODECAPI_AVLowLatencyMode, eAVEncCommonRateControlMode_CBR,
        };
        use windows::Win32::System::Variant::{
            VARENUM, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0,
        };

        /// 造一个 `VT_UI4` 的 VARIANT。
        fn variant_u32(value: u32) -> VARIANT {
            VARIANT {
                Anonymous: VARIANT_0 {
                    Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                        vt: VARENUM(19), // VT_UI4
                        wReserved1: 0,
                        wReserved2: 0,
                        wReserved3: 0,
                        Anonymous: VARIANT_0_0_0 { ulVal: value },
                    }),
                },
            }
        }

        /// 造一个 `VT_BOOL` 的 VARIANT。
        fn variant_bool(value: bool) -> VARIANT {
            VARIANT {
                Anonymous: VARIANT_0 {
                    Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                        vt: VARENUM(11), // VT_BOOL
                        wReserved1: 0,
                        wReserved2: 0,
                        wReserved3: 0,
                        Anonymous: VARIANT_0_0_0 {
                            boolVal: VARIANT_BOOL(if value { -1 } else { 0 }),
                        },
                    }),
                },
            }
        }

        let set_u32 = |guid: &windows::core::GUID, value: u32| -> Result<()> {
            let variant = variant_u32(value);
            codec
                .SetValue(guid, &variant)
                .map_err(|err| Error::Other(format!("设编码参数失败：{err}")))
        };
        let set_bool = |guid: &windows::core::GUID, value: bool| -> Result<()> {
            let variant = variant_bool(value);
            codec
                .SetValue(guid, &variant)
                .map_err(|err| Error::Other(format!("设编码参数失败：{err}")))
        };

        // 低延迟（切片模式）。
        let _ = set_bool(&CODECAPI_AVLowLatencyMode, true);
        // CBR 均码率。
        let _ = set_u32(
            &CODECAPI_AVEncCommonRateControlMode,
            eAVEncCommonRateControlMode_CBR.0 as u32,
        );
        // 目标码率。
        let _ = set_u32(&CODECAPI_AVEncCommonMeanBitRate, bitrate_bps.max(100_000));
        // 缓冲区大小（**必须显式设** —— Intel 的默认值大得离谱）。
        let _ = set_u32(
            &CODECAPI_AVEncCommonBufferSize,
            (bitrate_bps / 8).max(100_000),
        );
        // GOP（关键帧间隔）。
        let _ = set_u32(&CODECAPI_AVEncMPVGOPSize, gop.max(1));
        // 关 B 帧（低延迟必须）。
        let _ = set_u32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
        Ok(())
    }
}

/// 请求下一帧是关键帧（**触发一次**）。
unsafe fn set_force_keyframe(
    codec: &windows::Win32::Media::MediaFoundation::ICodecAPI,
) -> Result<()> {
    unsafe {
        use windows::Win32::Media::MediaFoundation::CODECAPI_AVEncVideoForceKeyFrame;
        use windows::Win32::System::Variant::{
            VARENUM, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0,
        };
        let variant = VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                    vt: VARENUM(19), // VT_UI4
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: VARIANT_0_0_0 { ulVal: 1 },
                }),
            },
        };
        codec
            .SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &variant)
            .map_err(|err| Error::Other(format!("请求关键帧失败：{err}")))
    }
}

/// 建媒体类型（输出 = H.264，输入 = NV12）。
unsafe fn build_media_type(
    width: u32,
    height: u32,
    fps: u32,
    output: bool,
) -> Result<windows::Win32::Media::MediaFoundation::IMFMediaType> {
    unsafe {
        use windows::Win32::Media::MediaFoundation::{
            MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
            MF_MT_MAJOR_TYPE, MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE,
            MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MFCreateMediaType, MFMediaType_Video,
            MFNominalRange_16_235, MFVideoFormat_H264, MFVideoFormat_NV12,
            MFVideoInterlace_Progressive,
        };

        let media =
            MFCreateMediaType().map_err(|err| Error::Other(format!("建媒体类型失败：{err}")))?;
        media
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|err| Error::Other(format!("设媒体类型失败：{err}")))?;
        if output {
            media
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
                .map_err(|err| Error::Other(format!("设媒体类型失败：{err}")))?;
            // Baseline（避开前端的 scaling matrix 坑）+ 无 B 帧。
            media
                .SetUINT32(&MF_MT_MPEG2_PROFILE, 66)
                .map_err(|err| Error::Other(format!("设 profile 失败：{err}")))?;
            media
                .SetUINT32(
                    &MF_MT_MPEG2_LEVEL,
                    meshlink_core::desktop::negotiate::level_for(width, height, fps),
                )
                .map_err(|err| Error::Other(format!("设 level 失败：{err}")))?;
            // 码率（提示给编码器）。
            media.SetUINT32(&MF_MT_AVG_BITRATE, 0).ok();
        } else {
            media
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(|err| Error::Other(format!("设媒体类型失败：{err}")))?;
        }
        // **高 32 位是宽，低 32 位是高**。
        let packed = ((width as u64) << 32) | height as u64;
        media
            .SetUINT64(&MF_MT_FRAME_SIZE, packed)
            .map_err(|err| Error::Other(format!("设尺寸失败：{err}")))?;
        // 帧率也是高 32 位分子、低 32 位分母。
        let rate = ((fps.max(1) as u64) << 32) | 1;
        media
            .SetUINT64(&MF_MT_FRAME_RATE, rate)
            .map_err(|err| Error::Other(format!("设帧率失败：{err}")))?;
        media
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|err| Error::Other(format!("设隔行模式失败：{err}")))?;
        // 颜色范围：limited range（和一期的定点转换一致）。
        media
            .SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)
            .map_err(|err| Error::Other(format!("设颜色范围失败：{err}")))?;
        // **色彩矩阵：BT.601**（与定点转换的系数 66/129/25 一致）。
        //
        // **为什么必须显式声明**：不设的话 SPS 的 VUI 里
        // `matrix_coefficients` 是「未指定」，
        // 解码端按规范在 1080p 及以上**按 BT.709 解**
        // ⇒ 偏色（数据是 BT.601）。
        //
        // **MFVideoYUVMatrix_BT601 = 6**（Media Foundation 的枚举值）。
        if output {
            media
                .SetUINT32(&MF_MT_YUV_MATRIX, 6)
                .map_err(|err| Error::Other(format!("设色彩矩阵失败：{err}")))?;
        }
        Ok(media)
    }
}

/// 造一个 NV12 样本。
unsafe fn make_sample(
    nv12: &Nv12Frame,
    pts_us: u64,
) -> Result<windows::Win32::Media::MediaFoundation::IMFSample> {
    unsafe {
        use windows::Win32::Media::MediaFoundation::{
            IMFMediaBuffer, MFCreateMemoryBuffer, MFCreateSample,
        };
        let total = (nv12.width as usize) * (nv12.height as usize) * 3 / 2;
        let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(total as u32)
            .map_err(|err| Error::Other(format!("建缓冲失败：{err}")))?;
        let mut pointer: *mut u8 = std::ptr::null_mut();
        let mut max_length = 0u32;
        let mut current_length = 0u32;
        buffer
            .Lock(
                &mut pointer,
                Some(&mut max_length),
                Some(&mut current_length),
            )
            .map_err(|err| Error::Other(format!("锁缓冲失败：{err}")))?;
        if !pointer.is_null() && max_length as usize >= total {
            std::ptr::copy_nonoverlapping(nv12.y.as_ptr(), pointer, nv12.y.len());
            std::ptr::copy_nonoverlapping(
                nv12.uv.as_ptr(),
                pointer.add(nv12.y.len()),
                nv12.uv.len(),
            );
        }
        buffer
            .Unlock()
            .map_err(|err| Error::Other(format!("解锁缓冲失败：{err}")))?;
        buffer
            .SetCurrentLength(total as u32)
            .map_err(|err| Error::Other(format!("设缓冲长度失败：{err}")))?;

        let sample = MFCreateSample().map_err(|err| Error::Other(format!("建样本失败：{err}")))?;
        sample
            .AddBuffer(&buffer)
            .map_err(|err| Error::Other(format!("样本加缓冲失败：{err}")))?;
        sample
            .SetSampleTime(pts_us as i64)
            .map_err(|err| Error::Other(format!("设样本时间失败：{err}")))?;
        sample
            .SetSampleDuration(33_000)
            .map_err(|err| Error::Other(format!("设样本时长失败：{err}")))?;
        Ok(sample)
    }
}

/// 样本 → Annex-B 字节流。
unsafe fn sample_to_annexb(
    sample: &windows::Win32::Media::MediaFoundation::IMFSample,
) -> Result<Vec<u8>> {
    unsafe {
        let buffer = sample
            .ConvertToContiguousBuffer()
            .map_err(|err| Error::Other(format!("取样本数据失败：{err}")))?;
        let mut pointer: *mut u8 = std::ptr::null_mut();
        let mut max_length = 0u32;
        let mut current_length = 0u32;
        buffer
            .Lock(
                &mut pointer,
                Some(&mut max_length),
                Some(&mut current_length),
            )
            .map_err(|err| Error::Other(format!("锁样本缓冲失败：{err}")))?;
        let length = (current_length as usize).min(max_length as usize);
        let mut data = vec![0u8; length];
        if !pointer.is_null() && length > 0 {
            std::ptr::copy_nonoverlapping(pointer, data.as_mut_ptr(), length);
        }
        let _ = buffer.Unlock();
        Ok(data)
    }
}

/// 样本是不是关键帧。
unsafe fn sample_is_keyframe(sample: &windows::Win32::Media::MediaFoundation::IMFSample) -> bool {
    unsafe {
        sample
            .GetUINT32(&windows::Win32::Media::MediaFoundation::MFSampleExtension_CleanPoint)
            .map(|value| value != 0)
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 诊断：试几种枚举组合，看哪种能列出东西。
    #[allow(dead_code)]
    #[cfg(test)]
    fn diagnose() {
        use windows::Win32::Media::MediaFoundation::{
            MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
            MFT_REGISTER_TYPE_INFO, MFTEnumEx,
        };
        let video = MFT_REGISTER_TYPE_INFO {
            guidMajorType: windows::Win32::Media::MediaFoundation::MFMediaType_Video,
            guidSubtype: windows::core::GUID::zeroed(),
        };
        let nv12 = MFT_REGISTER_TYPE_INFO {
            guidMajorType: windows::Win32::Media::MediaFoundation::MFMediaType_Video,
            guidSubtype: windows::Win32::Media::MediaFoundation::MFVideoFormat_NV12,
        };
        let h264 = MFT_REGISTER_TYPE_INFO {
            guidMajorType: windows::Win32::Media::MediaFoundation::MFMediaType_Video,
            guidSubtype: windows::Win32::Media::MediaFoundation::MFVideoFormat_H264,
        };
        let combos: [(
            &str,
            u32,
            Option<&MFT_REGISTER_TYPE_INFO>,
            Option<&MFT_REGISTER_TYPE_INFO>,
        ); 6] = [
            ("全部", 0, None, None),
            ("视频→视频", 0, Some(&video), Some(&video)),
            ("NV12→H264", 0, Some(&nv12), Some(&h264)),
            ("视频→H264", 0, Some(&video), Some(&h264)),
            (
                "NV12→H264+排序",
                MFT_ENUM_FLAG_SORTANDFILTER.0 as u32,
                Some(&nv12),
                Some(&h264),
            ),
            (
                "NV12→H264+硬编+排序",
                (MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0) as u32,
                Some(&nv12),
                Some(&h264),
            ),
        ];
        for (label, flags, input, output) in combos {
            let mut activates: *mut Option<windows::Win32::Media::MediaFoundation::IMFActivate> =
                std::ptr::null_mut();
            let mut count = 0u32;
            let result = unsafe {
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG(flags as i32),
                    input.map(|value| value as *const MFT_REGISTER_TYPE_INFO),
                    output.map(|value| value as *const MFT_REGISTER_TYPE_INFO),
                    &mut activates,
                    &mut count,
                )
            };
            eprintln!("{label}: ok={} 数量={count}", result.is_ok());
            unsafe {
                windows::Win32::System::Com::CoTaskMemFree(Some(activates as *const _));
            }
        }
    }

    #[test]
    fn 本机能枚举出硬编_mft_或优雅返回空() {
        // **独占 GPU**：别和 DXGI 用例并行（两边会互相踢掉）。
        let _guard = crate::desktop_host::HW_TEST_LOCK.blocking_lock();
        // 本机有 Intel/NVIDIA 之一就有；没有也要能优雅返回空（不 panic）。
        let list = available_hw_encoders();
        eprintln!("本机硬编 MFT：{list:?}");
    }

    /// 本机没有硬编时**跳过**测试（而不是判它失败）。
    ///
    /// CI 的 runner 没有 GPU：MFT 枚举得到但**激活不了**，
    /// 编码线程会立刻退出（报「没有可用的 H.264 硬编 MFT」）。
    /// 那不是代码坏了，是**这台机器**没有 ——
    /// 真机上有硬编的机器才会验这些断言。
    ///
    /// 怎么判：建一个探针编码器，等它一下，看线程还活着不。
    /// （线程一建好就枚举 + 激活；激活不了就退出。）
    fn 能硬编() -> bool {
        let Ok(encoder) = MfEncoder::new(64, 64, 30, 200_000) else {
            return false;
        };
        std::thread::sleep(Duration::from_millis(500));
        if encoder.is_alive() {
            return true;
        }
        eprintln!("本机没有硬编（编码线程起不来），跳过");
        false
    }

    #[test]
    fn 硬编能编出一帧带_sps_pps_的关键帧() {
        // **独占 GPU**：别和 DXGI 用例并行（两边会互相踢掉）。
        let _guard = crate::desktop_host::HW_TEST_LOCK.blocking_lock();
        if !能硬编() {
            return;
        }
        let Ok(mut encoder) = MfEncoder::new(640, 480, 30, 2_000_000) else {
            eprintln!("本机没有硬编，跳过");
            return;
        };
        // 造一帧灰色 NV12。
        let nv12 = Nv12Frame {
            width: 640,
            height: 480,
            y: vec![128u8; 640 * 480],
            uv: vec![128u8; 640 * 480 / 2],
        };
        let encoded = match encoder.encode(&YuvFrame::Nv12(&nv12), 0, true) {
            Ok(frame) => frame,
            Err(err) => panic!("硬编不该报错: {err}"),
        };
        let Some(frame) = encoded else {
            eprintln!("第一帧没产出（可能延迟），跳过");
            return;
        };
        assert!(frame.keyframe, "第一帧应该是关键帧");
        assert!(!frame.data.is_empty(), "码流不能是空的");
        // Annex-B：应该有 00 00 01 这样的起始码。
        assert!(
            frame.data.windows(3).any(|window| window == [0, 0, 1]),
            "码流不像 Annex-B"
        );
        // NAL 类型：SPS=7、PPS=8、IDR=5。
        let nals = split_annexb(&frame.data);
        let types: Vec<u8> = nals.iter().map(|nal| nal[0] & 0x1f).collect();
        assert!(types.contains(&7), "缺 SPS，实际 NAL 类型：{types:?}");
        assert!(types.contains(&8), "缺 PPS，实际 NAL 类型：{types:?}");
        assert!(types.contains(&5), "缺 IDR，实际 NAL 类型：{types:?}");
        eprintln!("硬编出帧 {} 字节，NAL 类型：{types:?}", frame.data.len());
    }

    /// **回归：换到更大的分辨率后被控端必崩。**
    ///
    /// 换编码器时原始帧的通道里还排着旧尺寸的帧；以前只检查「是不是 NV12」，
    /// 旧帧原样送进新 MFT —— 它按新尺寸的行跨度读一块小缓冲，Intel 的 DLL
    /// 当场访问冲突（真机：切到 1920×1080 / 4K 后 1 秒内崩，全屏也会触发）。
    #[test]
    fn 硬编拒收尺寸不符的帧_而不是越界读崩掉() {
        // **独占 GPU**：别和 DXGI 用例并行（两边会互相踢掉）。
        let _guard = crate::desktop_host::HW_TEST_LOCK.blocking_lock();
        if !能硬编() {
            return;
        }
        let Ok(mut encoder) = MfEncoder::new(1920, 1080, 60, 8_000_000) else {
            eprintln!("本机没有硬编，跳过");
            return;
        };
        assert_eq!(encoder.expected_size(), Some((1920, 1080)));
        // 换编码器前排着的那一帧：旧尺寸、更小。
        let stale = Nv12Frame {
            width: 1680,
            height: 944,
            y: vec![96u8; 1680 * 944],
            uv: vec![128u8; 1680 * 944 / 2],
        };
        let out = match encoder.encode(&YuvFrame::Nv12(&stale), 0, true) {
            Ok(out) => out,
            Err(err) => panic!("拒收不是编码失败: {err}"),
        };
        assert!(out.is_none(), "尺寸不符的帧不该编出东西");
        // 下一帧（新尺寸）照常 —— 被拒的那一帧没有把编码器带坏。
        let fresh = Nv12Frame {
            width: 1920,
            height: 1080,
            y: vec![96u8; 1920 * 1080],
            uv: vec![128u8; 1920 * 1080 / 2],
        };
        let out = match encoder.encode(&YuvFrame::Nv12(&fresh), 1, true) {
            Ok(out) => out,
            Err(err) => panic!("新尺寸的帧不该报错: {err}"),
        };
        assert!(out.is_some(), "新尺寸的帧要编得出来");
    }

    #[test]
    fn level_与_profile_常量对() {
        assert_eq!(H264_PROFILE_BASELINE, 66);
    }

    #[test]
    fn 厂商能从_mft_友好名认出来() {
        assert_eq!(
            vendor_from_name("Intel® Quick Sync Video H.264 Encoder MFT"),
            "intel"
        );
        assert_eq!(vendor_from_name("NVIDIA H.264 Encoder MFT"), "nvidia");
        assert_eq!(vendor_from_name("AMD AMF Encoder"), "amd");
        assert_eq!(vendor_from_name("某某未知编码器"), "unknown");
    }

    #[test]
    fn 厂商能从_luid_认出来() {
        // Intel / NVIDIA / AMD 的 PCI 厂商 ID。
        let mut intel = [0u8; 8];
        intel[0] = 0x86;
        intel[1] = 0x80;
        assert_eq!(vendor_from_luid(&intel), "intel");
        let mut nvidia = [0u8; 8];
        nvidia[0] = 0xde;
        nvidia[1] = 0x10;
        assert_eq!(vendor_from_luid(&nvidia), "nvidia");
        let mut amd = [0u8; 8];
        amd[0] = 0x02;
        amd[1] = 0x10;
        assert_eq!(vendor_from_luid(&amd), "amd");
        assert_eq!(vendor_from_luid(&[0u8; 8]), "未知");
    }

    /// **管线级测试**：真实的 BGRA → NV12 → MFT → 码流。
    ///
    /// 之前只测了「手工造一帧 NV12 喂给 MFT」——
    /// 绕过了管线，所以「管线只产 I420」这个 bug 测不出来。
    /// 这条测试走的是**和 `capture_loop` 完全一样的转换路径**。
    #[test]
    fn 管线级_bgra_转_nv12_再硬编能出关键帧() {
        // **独占 GPU**：别和 DXGI 用例并行（两边会互相踢掉）。
        let _guard = crate::desktop_host::HW_TEST_LOCK.blocking_lock();
        if !能硬编() {
            return;
        }
        let Ok(mut encoder) = MfEncoder::new(320, 240, 30, 1_000_000) else {
            eprintln!("本机没有硬编，跳过");
            return;
        };
        // **和 `capture_loop` 一样**：BGRA → `bgra_to_nv12_scaled`。
        let width = 320u32;
        let height = 240u32;
        let mut bgra = vec![0u8; (width * height * 4) as usize];
        // 画一个渐变（不是纯色 —— 纯色编码器可能直接跳过）。
        for y in 0..height {
            for x in 0..width {
                let offset = ((y * width + x) * 4) as usize;
                bgra[offset] = (x * 255 / width) as u8;
                bgra[offset + 1] = (y * 255 / height) as u8;
                bgra[offset + 2] = 128;
                bgra[offset + 3] = 255;
            }
        }
        let nv12 = crate::desktop_host::bgra_to_nv12_scaled(&bgra, width, height, width, height);
        assert_eq!(nv12.width, width);
        assert_eq!(nv12.height, height);
        assert_eq!(nv12.y.len(), (width * height) as usize);
        // NV12 的 UV 平面是 `宽×高/2` 字节（4:2:0）。
        assert_eq!(nv12.uv.len(), (width * height / 2) as usize);

        let encoded = match encoder.encode(&YuvFrame::Nv12(&nv12), 0, true) {
            Ok(frame) => frame,
            Err(err) => panic!("硬编不该报错: {err}"),
        };
        let Some(frame) = encoded else {
            eprintln!("第一帧没产出（可能延迟），跳过");
            return;
        };
        assert!(frame.keyframe, "第一帧应该是关键帧");
        let types: Vec<u8> = split_annexb(&frame.data)
            .iter()
            .map(|nal| nal[0] & 0x1f)
            .collect();
        assert!(types.contains(&7), "缺 SPS，实际 NAL 类型：{types:?}");
        assert!(types.contains(&8), "缺 PPS，实际 NAL 类型：{types:?}");
        assert!(types.contains(&5), "缺 IDR，实际 NAL 类型：{types:?}");
    }

    #[test]
    fn 硬编_mft_枚举失败时不能崩() {
        // **独占 GPU**：别和 DXGI 用例并行（两边会互相踢掉）。
        let _guard = crate::desktop_host::HW_TEST_LOCK.blocking_lock();
        // 建一个编码器：成功就用它，失败要拿到错误而不是 panic。
        match MfEncoder::new(1920, 1080, 30, 8_000_000) {
            Ok(encoder) => {
                assert!(encoder.is_alive());
                assert_eq!(encoder.caps().max_fps, 60);
            }
            Err(err) => {
                eprintln!("本机没有硬编（正常）：{err}");
            }
        }
    }

    /// **规格实测（手动跑，一次一个规格）**：这规格的硬编到底能不能用。
    ///
    /// Intel 的硬编 MFT 在某些规格下会**直接访问冲突**（`mfx_mft_h264ve_64.dll`，进程当场崩），
    /// 所以每个规格单独起一个进程跑：
    ///
    /// `MESHLINK_MFT_SPIKE=3840x2160x60 cargo test --lib 硬编_规格实测 -- --ignored --nocapture`
    #[test]
    #[ignore = "真机诊断用：按规格逐个试硬编，崩溃会带走整个测试进程"]
    fn 硬编_规格实测() {
        let Ok(spec) = std::env::var("MESHLINK_MFT_SPIKE") else {
            eprintln!("没给 MESHLINK_MFT_SPIKE（如 3840x2160x60），跳过");
            return;
        };
        let parts: Vec<u32> = spec
            .split('x')
            .map(|part| part.trim().parse().expect("规格要是 宽x高x帧率"))
            .collect();
        let [width, height, fps] = [parts[0], parts[1], parts[2]];
        let bitrate_bps =
            meshlink_core::desktop::negotiate::bitrate_for(width, height, fps).max(100) * 1000;
        eprintln!("== {width}x{height} @ {fps}fps，{bitrate_bps} bps ==");
        let started = std::time::Instant::now();
        let mut encoder = MfEncoder::new(width, height, fps, bitrate_bps).expect("建硬编");
        eprintln!("建编码器 {} ms", started.elapsed().as_millis());

        let pixels = (width * height) as usize;
        let mut nv12 = Nv12Frame {
            width,
            height,
            y: vec![0u8; pixels],
            uv: vec![128u8; pixels / 2],
        };
        for index in 0..40u64 {
            // 每帧换个横向条纹图案（纯色可能被编码器直接跳过）。
            for row in 0..height as usize {
                let shade = ((row + index as usize * 7) % 256) as u8;
                let line = &mut nv12.y[row * width as usize..(row + 1) * width as usize];
                for (col, pixel) in line.iter_mut().enumerate() {
                    *pixel = shade ^ (col as u8);
                }
            }
            let began = std::time::Instant::now();
            let pts_us = index * 1_000_000 / u64::from(fps.max(1));
            match encoder.encode(&YuvFrame::Nv12(&nv12), pts_us, index == 0) {
                Ok(Some(frame)) => eprintln!(
                    "帧 {index}: {} 字节 关键帧={} {} ms",
                    frame.data.len(),
                    frame.keyframe,
                    began.elapsed().as_millis()
                ),
                Ok(None) => eprintln!("帧 {index}: 没产出 {} ms", began.elapsed().as_millis()),
                Err(err) => {
                    eprintln!("帧 {index}: 失败（{err}）");
                    break;
                }
            }
        }
        drop(encoder);
        eprintln!("== {spec} 跑完了 ==");
    }

    /// **并发重建实测（手动跑）**：旧硬编还在编帧时就建新硬编、再丢旧的 —— 会不会崩。
    ///
    /// 真机上 `SetDisplay` 改到 4K60 时就是这样崩的（`mfx_mft_h264ve_64.dll` 访问冲突）：
    /// 新 MFT 在旧 MFT 还在流着的时候建起来，旧的随后被直接丢掉（没发 END_OF_STREAM）。
    /// `MESHLINK_MFT_CONCURRENT=1 cargo test --lib 硬编_并发重建 -- --ignored --nocapture`
    #[test]
    #[ignore = "真机诊断用：复现 / 验证硬编并发重建的崩溃"]
    fn 硬编_并发重建实测() {
        if std::env::var("MESHLINK_MFT_CONCURRENT").is_err() {
            eprintln!("没给 MESHLINK_MFT_CONCURRENT，跳过");
            return;
        }
        let (aw, ah, afps) = (1120u32, 630u32, 60u32);
        let (bw, bh, bfps) = (3840u32, 2160u32, 60u32);
        for round in 0..6 {
            let old = MfEncoder::new(aw, ah, afps, 2_700_000).expect("建旧硬编");
            let old = Arc::new(std::sync::Mutex::new(Some(old)));
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let feeder = {
                let old = old.clone();
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let nv12 = Nv12Frame {
                        width: aw,
                        height: ah,
                        y: vec![64u8; (aw * ah) as usize],
                        uv: vec![128u8; (aw * ah / 2) as usize],
                    };
                    let mut index = 0u64;
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        if let Some(encoder) = old.lock().unwrap().as_mut() {
                            let _ = encoder.encode(
                                &YuvFrame::Nv12(&nv12),
                                index * 16_000,
                                index.is_multiple_of(60),
                            );
                        }
                        index += 1;
                    }
                })
            };
            std::thread::sleep(std::time::Duration::from_millis(300));
            // 旧的还在编：建新的。
            let new = MfEncoder::new(bw, bh, bfps, 31_600_000).expect("建新硬编");
            // 然后丢旧的。
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            feeder.join().unwrap();
            let taken = old.lock().unwrap().take();
            drop(taken);
            let mut new = new;
            let big = Nv12Frame {
                width: bw,
                height: bh,
                y: vec![90u8; (bw * bh) as usize],
                uv: vec![128u8; (bw * bh / 2) as usize],
            };
            for index in 0..5u64 {
                let _ = new.encode(&YuvFrame::Nv12(&big), index * 16_000, index == 0);
            }
            drop(new);
            eprintln!("第 {round} 轮：旧的在编帧时建新硬编、丢旧的、新硬编出帧 —— 没崩");
        }
    }

    /// **真实抓屏 + 硬编重建实测（手动跑，要解锁着的桌面）**：和真机管线一样的路径。
    ///
    /// DXGI 抓 4K → 转换 → 硬编；旧的（1120x630@60）在编的时候建新的（4K60）、丢旧的，再编 3 秒。
    /// `MESHLINK_MFT_CAPTURE=1 cargo test --lib 硬编_真实抓屏 -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "真机诊断用：需要解锁着的桌面"]
    async fn 硬编_真实抓屏重建实测() {
        if std::env::var("MESHLINK_MFT_CAPTURE").is_err() {
            eprintln!("没给 MESHLINK_MFT_CAPTURE，跳过");
            return;
        }
        use std::sync::mpsc;
        let mut capturer = crate::desktop_host::platform_capturer_for(None)
            .await
            .expect("建抓屏器");
        let monitor = capturer.active_monitor().expect("显示器");
        eprintln!("屏幕 {}x{}", monitor.w, monitor.h);

        // 抓屏 → 转换线程：按 `target` 给的尺寸转 NV12，放进通道。
        let target = Arc::new(std::sync::Mutex::new((1120u32, 630u32)));
        let (tx, rx) = mpsc::channel::<Nv12Frame>();
        let capture = {
            let target = target.clone();
            std::thread::spawn(move || {
                let mut index = 0u64;
                while let Ok(frame) = capturer.capture_fresh(16) {
                    if let Some(raw) = frame {
                        let (w, h) = *target.lock().unwrap();
                        let nv12 = crate::desktop_host::bgra_to_nv12_scaled(
                            &raw.data, raw.width, raw.height, w, h,
                        );
                        if tx.send(nv12).is_err() {
                            break;
                        }
                    }
                    index += 1;
                    let _ = index;
                }
            })
        };

        let encode_round = |mut encoder: MfEncoder, frames: usize| {
            let mut encoded = 0usize;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while encoded < frames && std::time::Instant::now() < deadline {
                let Ok(nv12) = rx.recv_timeout(std::time::Duration::from_secs(2)) else {
                    continue;
                };
                match encoder.encode(
                    &YuvFrame::Nv12(&nv12),
                    encoded as u64 * 16_000,
                    encoded == 0,
                ) {
                    Ok(Some(out)) => {
                        encoded += 1;
                        if encoded <= 2 || encoded == frames {
                            eprintln!(
                                "  帧 {encoded}: 输入 {}x{} → {} 字节",
                                nv12.width,
                                nv12.height,
                                out.data.len()
                            );
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        eprintln!("  编码失败：{err}");
                        break;
                    }
                }
            }
            encoder
        };

        for round in 0..3 {
            eprintln!("第 {round} 轮：旧硬编 1120x630@60");
            *target.lock().unwrap() = (1120, 630);
            let old = MfEncoder::new(1120, 630, 60, 2_700_000).expect("建旧硬编");
            let old = encode_round(old, 30);
            eprintln!("  建新硬编 3840x2160@60（旧的还活着）");
            let new = MfEncoder::new(3840, 2160, 60, 31_600_000).expect("建新硬编");
            drop(old);
            *target.lock().unwrap() = (3840, 2160);
            let new = encode_round(new, 20);
            drop(new);
        }
        drop(capture);
        eprintln!("== 真实抓屏 + 硬编重建：没崩 ==");
    }
}
