//! 桌面端的**被控宿主**：把「抓屏 → 编码」的结果送进本地桥。
//!
//! ```text
//! 对端主控 ──QUIC──▶ 守护进程 ──回环 TCP 桥──▶ 本模块（抓屏 → 缩放 → 编码）──▶ 回环 TCP 桥 ──▶ 守护进程
//! ```
//!
//! 桌面端做三件事：
//!
//! 1. **登记**：向守护进程登记「我能被控」，拿到 `host_port` 与一次性令牌（见 `register.rs`）；
//! 2. **预连桥连接**：连上 `host_port`，首行送令牌，之后排队等着；
//! 3. **干活**：桥连接上来了 `Hello` 就开始抓屏编码，把帧写回去。
//!
//! **守护进程不解析帧** —— 它只做字节搬运。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use meshlink_core::desktop::control;
use meshlink_core::desktop::frame::{
    Frame, FrameType, caps, cursor_shape, cursor_state, decode_input, encode_video, ping, pong,
    read_frame, write_frame,
};
use meshlink_core::desktop::negotiate::{Hello, merge_hello_v2};
use meshlink_core::error::{Error, Result};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::{Mutex, mpsc};

use super::{Capturer, Encoder, RawFrame, bgra_to_i420_scaled, inject::InjectGeometry};

/// **要不要打印每一帧的写帧记录**（诊断用，默认关）。
///
/// **为什么要有**：2026-12-02 公网实测抓到「主流帧流失步」—— 主控端在主流上
/// 读到了非法的帧长度（见 core 的 read_frame 报错）。要判断是「写方写坏了」
/// 还是「中间某层串了」，就得有一份「写出去的每一帧长什么样」的记录。
///
/// **默认关着**：一帧一行，45 秒就是几百行 ⇒ 不能进用户的日志。
/// 设环境变量 `MESHLINK_FRAME_TRACE=1` 才开。
fn frame_trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("MESHLINK_FRAME_TRACE")
            .map(|v| v != "0" && !v.is_empty())
            .unwrap_or(false)
    })
}

/// 软编码抓屏帧率上限（30 fps）。
const CAPTURE_MAX_FPS_SW: u32 = 30;

/// 编码输出队列的长度。
///
/// **有界**：满了丢帧 —— 画面宁可跳，也不要延迟堆着。
///
/// **小一点更好**：编码跟不上时丢旧帧，不累积延迟。
const ENCODE_QUEUE: usize = 2;

/// 会话空闲超时：这么久没收到对端任何帧（含心跳）就判会话死。
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);

/// 会话结束后等串流管线收工的上限（抓屏调用最坏要阻塞约 5 秒）。
const PIPELINE_SHUTDOWN: Duration = Duration::from_secs(8);

/// **静止画面也要出帧**的间隔。
///
/// 远程桌面的常态是屏幕不动：DXGI 只会「有新画面」才给帧，
/// 如果一直等新帧，主控端进入会话 / 换分辨率 / 解码器重建之后就**永远黑着**。
/// 每两秒补一帧缓存画面，既能让迟到的订阅者立刻看到内容，也能让编码器持续产关键帧。
///
/// **静止时编码一帧一模一样的画面没有意义**，还占 CPU。
/// 关键帧请求走 `force_key` / `force_frame` 那条路，不受它限制。
const IDLE_REFRESH: Duration = Duration::from_secs(2);

/// 静止画面上的关键帧间隔：即使只有 1 fps，也每 2 秒给一个 IDR。
const KEYFRAME_REFRESH: Duration = Duration::from_secs(2);

/// **链路拥塞时的关键帧间隔上限**（秒）。
///
/// **为什么要有**：关键帧是码流里最大的一个包（1080p 下几百 KB）。
/// 慢链路上发关键帧就像往窄管子里塞一个瓶子 —— **后面的帧全被堵在后面**。
/// 于是「每 2 秒一个 IDR」在 1 Mbps 的链路上就是**每 2 秒卡一下**。
///
/// 拥塞时把间隔拉长（帧率优先于画面新鲜度），链路恢复后自然缩回去。
const KEYFRAME_REFRESH_MAX: Duration = Duration::from_secs(10);

/// **丢帧后的关键帧请求**：丢了一帧就要一个 IDR。
/// 建编码器的上限：硬编 MFT 初始化偶尔会卡住（4K60 更是直接崩）。
/// 超时就回落软编，别让 `HelloAck` 与整条会话跟着一起挂。
const ENCODER_BUILD_TIMEOUT: Duration = Duration::from_secs(3);

/// 心跳间隔。
const HEARTBEAT: Duration = Duration::from_secs(2);

/// **隐私屏开关的检查间隔**（毫秒）。
///
/// 用户在界面上改的是本地设置文件，这里定期看一眼。
const PRIVACY_CHECK: Duration = Duration::from_millis(500);

/// **被控端统计上报的间隔**（秒）。
///
/// 2 秒一次：足够让面板上的数字看起来是“活的”，又不至于占带宽。
const HOST_STATS_INTERVAL: Duration = Duration::from_secs(2);

/// 光标通道的队列长度。
///
/// **独立于视频队列** —— 视频队列满了不能把光标丢了
/// （形状帧丢了，主控端就永远画不出远端光标）。
const CURSOR_QUEUE: usize = 8;

/// **光标状态的保活间隔**。
///
/// 光标不动时不用一直发；但每隔一会儿要补一个 —— 主控端靠它对齐
///（本地预测的位置可能与远端有偏差）。
const CURSOR_KEEPALIVE: Duration = Duration::from_millis(250);

/// 被控宿主。
pub struct Host {
    /// 抓屏器（本地 DXGI 与 helper 的帧之间的切换器）。
    capturer: Box<dyn Capturer>,
    /// 编码器。
    encoder: Arc<Mutex<Box<dyn Encoder>>>,
    /// 编码目标（分辨率 / 帧率）—— 会话中可改。
    target: Arc<Mutex<EncodeTarget>>,
    /// 当前编码器要 NV12 吗（硬编 true / 软编 false）。
    ///
    /// **原子位**：编码器被替换时跟着变，抓屏那一级据此选转换格式。
    wants_nv12: Arc<AtomicBool>,
    /// 被控端的显示模式（原模式，用于恢复）。
    ///
    /// `None` = 没记（原模式没抓到，或本来就没改过）。
    display_mode: Arc<Mutex<Option<super::display_mode::OriginalMode>>>,
    /// 会话状态（编码参数、要不要关键帧）。
    state: Arc<Mutex<SessionState>>,
    /// 安全桌面通道（`role=secure`）—— 没有就是 `None`（连不上 helper）。
    secure: Option<Arc<super::secure::SecureBridge>>,
    /// 当前路由（帧来源 + 输入去向）—— 被安全桌面读任务更新。
    route: Arc<std::sync::Mutex<(super::secure::FrameSource, super::secure::InputRoute)>>,
    /// helper 的帧槽（安全桌面读任务往里放，抓屏任务从里取）。
    slot: Arc<super::secure::FrameSlot>,
    /// 安全桌面读任务（会话结束时 abort）。
    secure_reader: Option<tokio::task::JoinHandle<()>>,
    /// 安全桌面**状态变化**的通知（`pump` 收到就发 `SecureState` 帧）。
    secure_state_rx: Option<mpsc::Receiver<u8>>,
}

/// 管线各阶段的耗时（毫秒，指数滑动平均）——**排障用**：
/// 「1 fps」到底是抓屏慢、转换慢还是编码慢，看这一眼就知道。
#[derive(Debug, Default)]
struct StageStats {
    capture_ms: std::sync::Mutex<f32>,
    convert_ms: std::sync::Mutex<f32>,
    encode_ms: std::sync::Mutex<f32>,
    /// **因为队列满而丢掉的视频帧数**（慢链路上的正常降级）。
    ///
    /// 这个数持续上涨 = 编码比链路快（码率定高了 / 链路太慢），
    /// 排障时一眼能看出来 —— 以前这类帧是直接把会话掐死的。
    dropped_frames: std::sync::atomic::AtomicU64,
    /// **已经写出去的帧数**（统计用；写帧在独立任务里，所以放共享状态里）。
    frames_sent: std::sync::atomic::AtomicU64,
    /// **已经写出去的字节数**（统计用）。
    bytes_sent: std::sync::atomic::AtomicU64,
    /// **累计写出去的帧数**（不 清零 —— 用来算丢包率的分母）。
    frames_sent_total: std::sync::atomic::AtomicU64,
    /// **累计写出去的字节数**（不清零）。
    bytes_sent_total: std::sync::atomic::AtomicU64,
    /// **累计丢掉的帧数**（不清零）。
    frames_dropped_total: std::sync::atomic::AtomicU64,
    /// **累计「编码跟不上」而丢的帧数**（不清零）。
    ///
    /// **为什么要与「真丢」分开**：两者都会让帧率上不去，
    /// 但**处理方式完全不同**：
    ///
    /// * **编码队列满**（这一类）：帧**从未发出**，主控端的参考链是完好的
    ///   ⇒ 只要降帧率就行；
    /// * **写队列满**（那一类）：帧**编好了但没发出去** ⇒ 主控端缺了一帧
    ///   ⇒ 参考链断了 ⇒ 必须补关键帧。
    ///
    /// 混在一起就看不出「到底是编码慢还是链路堵」——
    /// 而这两者的对策相反（一个降帧率、一个降码率）。
    frames_dropped_encode: std::sync::atomic::AtomicU64,
    /// **写任务阻塞的次数**（写桥时等了对端读取）。
    ///
    /// **为什么要有**：写队列满 = 「写任务写不动」= 下游读得慢。
    /// 而下游可能是：TCP 桥缓冲满 → 守护进程读 QUIC 慢 → QUIC 流控窗口满
    /// → 主控端消费慢。**光看丢帧数看不出卡在哪一环**，
    /// 这个计数能把「写不出去」和「根本没写」分开。
    write_blocked: std::sync::atomic::AtomicU64,
    /// **写任务累计阻塞时长**（毫秒）。
    write_blocked_ms: std::sync::atomic::AtomicU64,
}

impl StageStats {
    /// 记一次耗时。
    fn record(stage: &std::sync::Mutex<f32>, ms: f32) {
        let mut guard = stage.lock().expect("统计锁中毒了");
        *guard = if *guard == 0.0 {
            ms
        } else {
            0.8 * *guard + 0.2 * ms
        };
    }
}

/// 视频帧入队的结果该怎么处理（**纯函数，好测**）。
///
/// * `满了` = 队列满了（链路慢 / 编码比网络快）→ **丢这一帧**，会话继续；
/// * `没了` = 接收端没了（会话真的结束了）→ 收工。
///
/// **这两种情况必须分开**：2026-12-01 跨公网实测里，代码把两者混为一谈
/// （`try_send(...).is_err()` 一律 `return`）—— 慢链路上帧一到就满，
/// **会话当场结束**，真机表现是「串流会话 10 秒没有收到任何帧」。
#[derive(Debug, PartialEq, Eq)]
enum 入队结果 {
    /// 收下了。
    收下了,
    /// 队列满了：丢这一帧。
    满了,
    /// 接收端没了：会话结束。
    没了,
}

/// 视频帧入队结果 → 该怎么处理。
fn 视频帧入队结果(
    r: &std::result::Result<(), mpsc::error::TrySendError<Frame>>,
) -> 入队结果 {
    match r {
        Ok(()) => 入队结果::收下了,
        Err(mpsc::error::TrySendError::Full(_)) => 入队结果::满了,
        Err(mpsc::error::TrySendError::Closed(_)) => 入队结果::没了,
    }
}

/// **编码目标**（分辨率 + 帧率）—— 会话中可改。
///
/// 放在共享状态里，抓屏与编码两级每帧都读它，
/// 这样「改分辨率 / 帧率」不用重建整条流水线。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodeTarget {
    /// 编码分辨率（宽, 高）。
    pub size: (u32, u32),
    /// 帧率。
    pub fps: u32,
}

impl Default for EncodeTarget {
    fn default() -> Self {
        Self {
            size: (1920, 1080),
            fps: 30,
        }
    }
}

struct SessionState {
    /// **隐私屏开着**（被控端本地开关）。
    ///
    /// 开着时**真实画面一个字节都不出网**：抓屏那一级不抓屏，
    /// 发帧那一级也拒发视频帧。
    privacy: bool,
    /// 编码参数（反馈驱动的调整结果）。
    params: control::EncoderParams,
    /// 下一帧是不是关键帧（主控端要关键帧时置位）。
    force_key: bool,
    /// **下一拍即使没有新画面也要把缓存帧再编一次**（会话开始 / 换编码器 / 要关键帧）。
    force_frame: bool,
    /// 输入被系统拦了（锁屏 / 提权窗口）—— 随心跳告诉主控端。
    input_blocked: bool,
    /// 主控端想不想要硬编。
    prefer_hw: bool,
    /// 被控端显示器的**原始**尺寸（`follow_host` 策略用）。
    host_size: (u32, u32),
    /// 主控端声明的能力位（决定我们能不能发新帧类型给它）。
    peer_caps: u32,
    /// 上一次收到的反馈（`lost_frames` 是累计值，要自己做差）。
    last_feedback: Option<meshlink_core::desktop::frame::Feedback>,
    /// 初始码率（反馈调 QP 时按它缩放，不会越调越大）。
    base_bitrate_bps: u32,
    /// 主控端是否声明了**光标独立通道**。
    ///
    /// 开了：光标从画面剥离，单独发 `CursorState` / `CursorShape`。
    /// 没开：光标烤进画面（老行为 —— 光标一动就是一次整帧重编码）。
    cursor_channel: bool,
    /// 主控端是否声明了**延迟探测**。
    ///
    /// 开了：要应答 `Ping`（回 `Pong`）。
    latency_probe: bool,
    /// **已经编出来的帧序号**（主控端据此算丢包率）。
    frame_seq: u32,
    /// **会话起点的 Unix 纪元微秒**。
    ///
    /// 视频帧里的 `pts_us` 是**会话相对时间**（从会话开始算起），
    /// 而墙钟是 Unix 纪元 —— 两者直接相减会算出「54 年」这种荒谬的帧延时。
    /// 主控端靠这个基准把 PTS 换算回纪元：`采集墙钟 = pts_base_us + pts_us`。
    pts_base_us: u64,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            privacy: false,
            params: control::EncoderParams {
                qp: control::QP_START,
                fps: control::FPS_DEFAULT,
                keyframe_interval_ms: control::KEYFRAME_INTERVAL_MS,
                congested_streak: 0,
            },
            force_key: true,
            force_frame: true,
            input_blocked: false,
            prefer_hw: false,
            host_size: (0, 0),
            peer_caps: 0,
            last_feedback: None,
            base_bitrate_bps: 4_000_000,
            frame_seq: 0,
            pts_base_us: 0,
            cursor_channel: false,
            latency_probe: false,
        }
    }
}

impl SessionState {
    /// 从握手里读出主控端的能力位。
    ///
    /// **老对端的能力位是 0** —— 光标通道与延迟探测都关着，走今天的行为。
    fn from_hello(hello: &Hello) -> Self {
        Self {
            peer_caps: hello.caps,
            prefer_hw: hello.prefer_hw,
            cursor_channel: hello.caps & caps::CURSOR_CHANNEL != 0,
            latency_probe: hello.caps & caps::LATENCY_PROBE != 0,
            ..Self::default()
        }
    }
}

/// 一次光标采样（位置 + 可选的形状）。
#[derive(Debug, Clone)]
struct CursorReport {
    /// 热点 X（相对被控端显示器左上角）。
    x: u16,
    /// 热点 Y。
    y: u16,
    /// 形状编号（0 = 隐藏）。
    shape_id: u8,
    /// 光标是否可见。
    visible: bool,
    /// 形状变了才有（形状位图 + 热点偏移）。
    shape: Option<cursor_shape::CursorShape>,
}

/// 形状编号表：把平台的形状标识（GDI 句柄）映射到协议里的形状编号。
///
/// **不能直接拿句柄当编号** —— 句柄是 64 位指针值，截成 8 位会撞号
///（两个不同的形状撞号，主控端就会用错图案）。
struct ShapeRegistry {
    /// 已知形状：`(标识, 编号)`。
    entries: Vec<(usize, u8)>,
    /// 下一个要分配的编号（1..=255；0 保留给「隐藏」）。
    next: u8,
}

impl ShapeRegistry {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            next: 1,
        }
    }

    /// 拿标识对应的编号（第一次见到就分配一个）。
    fn id_for(&mut self, handle: usize) -> u8 {
        if let Some((_, id)) = self.entries.iter().find(|(known, _)| *known == handle) {
            return *id;
        }
        let id = self.allocate();
        self.entries.push((handle, id));
        id
    }

    /// 找一个没被占用的编号（1..=255）。
    fn allocate(&mut self) -> u8 {
        for _ in 0..255 {
            let id = self.next;
            self.next = if self.next == 255 { 1 } else { self.next + 1 };
            if !self.entries.iter().any(|(_, used)| *used == id) {
                return id;
            }
        }
        // 编号用满了：踢掉最老的，腾出它的编号（复用时会重发形状帧）。
        let (_, id) = self.entries.remove(0);
        id
    }
}

/// 光标通道的采样器（会话期间保持状态）。
struct CursorChannel {
    /// 形状编号表。
    shapes: ShapeRegistry,
    /// 还没发出去的形状（句柄 + 形状）。
    pending_shape: Option<(usize, cursor_shape::CursorShape)>,
    /// **已经发给主控端的形状**（句柄）。
    ///
    /// **为什么单独记**：形状位图有几十 KB，每帧重发比视频还费带宽。
    /// 「主控端缓存里有没有这个形状」与「有没有待发的形状」是两件事 ——
    /// 之前发完就把 `pending_shape` 清了，下一拍又当成「形状变了」重新取位图重发
    /// （真机实测：11 秒发了 31 帧状态配 31 帧形状，白白浪费 285 KB）。
    sent_shape_handle: Option<usize>,
    /// 上次发出去的光标状态（位置 / 形状 / 可见性）。
    last: Option<(i32, i32, usize, bool)>,
    /// 上次发送的时刻（保活用）。
    last_sent: Instant,
}

impl CursorChannel {
    fn new() -> Self {
        Self {
            shapes: ShapeRegistry::new(),
            pending_shape: None,
            sent_shape_handle: None,
            last: None,
            last_sent: Instant::now() - CURSOR_KEEPALIVE,
        }
    }

    /// 采样一次光标，需要就往通道里发。
    ///
    /// **不阻塞视频**：这里只问一次系统（微秒级）；形状位图只在形状变了时取
    ///（`GetIconInfo` + `GetDIBits`，毫秒级）。
    fn poll(&mut self, capturer: &mut dyn Capturer, tx: &mpsc::Sender<CursorReport>) {
        let Some(sample) = capturer.cursor_sample() else {
            // 问不到光标 = 光标不可见 —— 告诉主控端别画了。
            if self.last.is_some_and(|state| state.3) {
                self.last = None;
                let _ = tx.try_send(CursorReport {
                    x: 0,
                    y: 0,
                    shape_id: 0,
                    visible: false,
                    shape: None,
                });
            }
            return;
        };
        let shape_id = self.shapes.id_for(sample.shape_handle);
        // **形状变了才取位图** —— 每帧都取会把 CPU 吃光。
        //
        // 判断依据是「主控端缓存里有没有这个形状」（`sent_shape_handle`），
        // **不是**「有没有待发的形状」—— 后者发完就清空了，拿它当依据会每帧重取。
        let shape_changed = self.sent_shape_handle != Some(sample.shape_handle);
        if shape_changed
            && self.pending_shape.as_ref().map(|(handle, _)| *handle) != Some(sample.shape_handle)
            && let Some(info) = capturer.cursor_shape_rgba()
            && info.width <= u8::MAX as u32
            && info.height <= u8::MAX as u32
        {
            self.pending_shape = Some((
                sample.shape_handle,
                cursor_shape::CursorShape {
                    shape_id,
                    width: info.width as u8,
                    height: info.height as u8,
                    hot_x: info.hot_x.clamp(i8::MIN as i32, i8::MAX as i32) as i8,
                    hot_y: info.hot_y.clamp(i8::MIN as i32, i8::MAX as i32) as i8,
                    rgba: info.rgba,
                },
            ));
        }
        // 位置没变就不用重复发（保活间隔到了再说）。
        let current = (sample.x, sample.y, sample.shape_handle, true);
        if self.last == Some(current) && self.last_sent.elapsed() < CURSOR_KEEPALIVE {
            return;
        }
        // **只有形状变了才带位图**：主控端按编号缓存位图，
        // 形状没变时再发一遍就是白费带宽（位图有几十 KB，比视频帧还大）。
        let shape = if shape_changed {
            self.pending_shape.as_ref().map(|(_, shape)| shape.clone())
        } else {
            None
        };
        let report = CursorReport {
            x: sample.x.clamp(0, u16::MAX as i32) as u16,
            y: sample.y.clamp(0, u16::MAX as i32) as u16,
            shape_id,
            visible: true,
            shape,
        };
        if tx.try_send(report).is_ok() {
            self.last = Some(current);
            self.last_sent = Instant::now();
            // 发出去了才清掉待发形状 —— 丢了就下一拍重发。
            if let Some((handle, _)) = &self.pending_shape {
                // **位图随这条报告发出去了** —— 主控端那边缓存好了，
                // 以后形状不变就不用再带（见 `sent_shape_handle`）。
                self.sent_shape_handle = Some(*handle);
            }
            self.pending_shape = None;
        }
    }
}

/// 建编码器（**带超时**，在阻塞线程上）。
///
/// 硬编 MFT 的初始化是同步的、可能卡住（4K60 时甚至会让进程崩掉）：
/// 直接在 async 任务里调会占死一个 worker，`HelloAck` 也会跟着一起挂。
/// 超时就回落软编 —— 宁可画质差一点，也不能让会话建不起来。
async fn build_encoder(
    prefer_hw: bool,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> (Box<dyn Encoder>, String) {
    let built = tokio::time::timeout(
        ENCODER_BUILD_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            super::platform_encoder(prefer_hw, width, height, fps, bitrate_bps)
        }),
    )
    .await;
    match built {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => {
            tracing::warn!("建编码器的任务崩了，回落软编：{err}");
            build_soft_encoder(width, height, fps, bitrate_bps).await
        }
        Err(_) => {
            tracing::warn!(
                "建编码器超过 {} 秒，回落软编",
                ENCODER_BUILD_TIMEOUT.as_secs()
            );
            build_soft_encoder(width, height, fps, bitrate_bps).await
        }
    }
}

/// 建软编（阻塞线程上，**不再设超时** —— OpenH264 初始化是毫秒级的）。
async fn build_soft_encoder(
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> (Box<dyn Encoder>, String) {
    match tokio::task::spawn_blocking(move || {
        super::platform_encoder(false, width, height, fps, bitrate_bps)
    })
    .await
    {
        Ok(pair) => pair,
        Err(err) => {
            tracing::error!("软编码器也建不起来：{err}");
            (super::encoder::placeholder_encoder(), "broken".to_string())
        }
    }
}

/// 换编码器：**先彻底释放旧的，再建新的**（硬编的厂商 DLL 不喜欢两个实例同时活着）。
///
/// 释放与新建都在同一条阻塞线程上；超时就回落软编，不把会话卡死。
async fn rebuild_encoder(
    old: Box<dyn Encoder>,
    prefer_hw: bool,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> (Box<dyn Encoder>, String) {
    let built = tokio::time::timeout(
        ENCODER_BUILD_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            drop(old);
            super::platform_encoder(prefer_hw, width, height, fps, bitrate_bps)
        }),
    )
    .await;
    match built {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => {
            tracing::warn!("换编码器的任务崩了，回落软编：{err}");
            build_soft_encoder(width, height, fps, bitrate_bps).await
        }
        Err(_) => {
            tracing::warn!("换编码器超时，回落软编");
            build_soft_encoder(width, height, fps, bitrate_bps).await
        }
    }
}

impl Host {
    /// 按主控端的 `Hello` 建一个被控宿主（**选对显示器**）。
    ///
    /// **异步**：建抓屏器要等进程级的 DXGI 名额（上一个会话的抓屏器可能还在最后一次取帧里）。
    pub async fn for_hello(hello: &Hello) -> Result<Self> {
        let local = super::platform_capturer_for(hello.monitor).await?;
        // 真正的编码器在**协商完参数之后**才建（硬编的分辨率是建的时候定死的），
        // 这里先放一个软编占位。
        let (encoder, _encoder_name) = super::platform_encoder(false, 1920, 1080, 30, 4_000_000);
        let route = Arc::new(std::sync::Mutex::new((
            super::secure::FrameSource::Desktop,
            super::secure::InputRoute::Local,
        )));
        // 帧槽：安全桌面读任务往里放，抓屏任务从里取。
        let slot = Arc::new(super::secure::FrameSlot::default());
        let capturer: Box<dyn Capturer> = Box::new(super::secure::SwitchingCapturer::new(
            local,
            Box::new(super::secure::SecureSource::new(slot.clone())),
            route.clone(),
        ));
        Ok(Self {
            capturer,
            encoder: Arc::new(Mutex::new(encoder)),
            target: Arc::new(Mutex::new(EncodeTarget::default())),
            wants_nv12: Arc::new(AtomicBool::new(false)),
            display_mode: Arc::new(Mutex::new(None)),
            state: Arc::new(Mutex::new(SessionState::from_hello(hello))),
            secure: None,
            route,
            slot,
            secure_reader: None,
            secure_state_rx: None,
        })
    }

    /// 接上安全桌面通道：`role=secure` 的连接 → 拆读写两半 → 起读任务。
    ///
    /// 连不上不算致命（正常桌面根本用不到它）。
    pub fn attach_secure(&mut self, stream: tokio::net::TcpStream) {
        let (read, write) = stream.into_split();
        let bridge = Arc::new(super::secure::SecureBridge::new(write));
        // **状态变化通道** —— `pump` 收到就往线上发 `SecureState` 帧。
        // **用 tokio 的 mpsc**（tauri 的 `Sender` 不是 `Send`，跨不了线程）。
        let (state_tx, state_rx) = tokio::sync::mpsc::channel::<u8>(8);
        let reader =
            super::secure::spawn_reader(read, self.slot.clone(), self.route.clone(), state_tx);
        self.secure = Some(bridge);
        self.secure_reader = Some(reader);
        self.secure_state_rx = Some(state_rx);
        tracing::info!("安全桌面通道已接上");
    }

    /// 把桥上读到的第一帧解成 `Hello`。
    pub fn parse_hello_frame(frame: &Frame) -> Result<Hello> {
        match frame.kind {
            FrameType::Hello => serde_json::from_slice(&frame.payload)
                .map_err(|err| Error::Other(format!("解 Hello 失败：{err}"))),
            _ => Err(Error::Other("桥上的第一个帧不是 Hello".to_string())),
        }
    }

    /// 跑一个会话：在这条桥连接上收发帧。
    ///
    /// `bridge` 是守护进程接过来的那条 TCP（帧协议原样）。
    pub async fn serve(self, mut bridge: TcpStream) -> Result<()> {
        let hello = read_hello(&mut bridge).await?;
        // **没有控制桥**（这条路径是旧的单桥流程）。
        self.serve_with_hello(bridge, hello, None).await
    }

    /// 已经读过 `Hello` 了：回 `HelloAck`，然后开抓屏编码。
    pub async fn serve_with_hello(
        mut self,
        mut bridge: TcpStream,
        hello: Hello,
        control: Option<TcpStream>,
    ) -> Result<()> {
        // 合并参数（用**被选中显示器**的实际大小）。
        let monitor = self
            .capturer
            .active_monitor()
            .ok_or_else(|| Error::Other("拿不到被采集显示器的信息".to_string()))?;
        // **光标独立通道**：主控端声明了就把光标从画面剥离
        //（光标一动就是一次整帧重编码 —— 这正是「光标卡顿」的根因）。
        let cursor_channel = self.state.lock().await.cursor_channel;
        if cursor_channel {
            self.capturer.set_cursor_in_frame(false);
            tracing::info!("主控端支持光标独立通道：光标不再烤进画面");
        }
        // **被控端自己的能力位**（决定主控端能不能给它发新帧类型）。
        //
        // `SECURE_DESKTOP` 受「允许远程解锁」开关控制 ——
        // 用户关了就不能让主控端知道我们会发锁屏状态。
        let settings = super::settings::Settings::load();
        // **控制通道**（2026-12-02）：控制桥连上了才声明这个能力位 ——
        // 主控端看到它才会单开一条控制流。
        //
        // **老主控端不会声明它** ⇒ 桌面端也不会连控制桥 ⇒ 行为与今天一致。
        let control_channel = control.is_some();
        tracing::info!(
            "控制通道：{}",
            if control_channel {
                "开（控制帧走单独一条流，不排在视频后面）"
            } else {
                "关（控制帧退回主桥）"
            }
        );
        let mut host_caps = meshlink_core::desktop::frame::caps::SET_DISPLAY
            | meshlink_core::desktop::frame::caps::DISPLAY_MODE
            // **隐私屏**：能力恒定有（开关是运行时的状态，不是能力本身）。
            | meshlink_core::desktop::frame::caps::PRIVACY_SCREEN
            // **光标独立通道**：把光标从画面剥离，单独发坐标与形状。
            | meshlink_core::desktop::frame::caps::CURSOR_CHANNEL
            // **延迟探测**：应答主控端的 Ping（阶段 C 自适应画质要用）。
            | meshlink_core::desktop::frame::caps::LATENCY_PROBE;
        if control_channel {
            host_caps |= meshlink_core::desktop::frame::caps::CONTROL_CHANNEL;
        }
        if settings.allow_unlock {
            host_caps |= meshlink_core::desktop::frame::caps::SECURE_DESKTOP;
        }
        // **编码器上限按「软编 / 硬编」取安全口径**：
        // 4K60 的硬编在消费级 MFT 上会把桌面端带走（真机踩过），
        // 4K 的软编只有十几帧 —— 两者都不参与自动跟随。
        let planned_caps = meshlink_core::desktop::negotiate::encoder_caps(hello.prefer_hw);
        let fps_cap = planned_caps.max_fps;
        let mut ack = merge_hello_v2(
            &hello,
            (monitor.w, monitor.h),
            &planned_caps,
            fps_cap,
            host_caps,
        );
        ack.monitors = self.capturer.monitors();
        // **按协商后的尺寸建编码器** —— 硬编 MFT 的分辨率是建的时候定死的，
        // 建成之后改不了。建不起来会自动回落软编（用户无感）。
        //
        // **带超时、放阻塞线程**：MFT 初始化卡住时不能把 `HelloAck` 和运行时一起拖住。
        let bitrate_bps = if hello.bitrate_kbps > 0 {
            hello.bitrate_kbps.saturating_mul(1000)
        } else {
            // 主控端没给码率：按协商出来的尺寸与帧率算（至少 4 Mbps）。
            ack.bitrate_kbps.saturating_mul(1000).max(4_000_000)
        };
        let (mut encoder, mut encoder_name) =
            build_encoder(hello.prefer_hw, ack.w, ack.h, ack.fps, bitrate_bps).await;
        let mut nv12 = encoder.wants_nv12();
        // **硬编回落软编**：按实际编码器的安全上限重新协商一次
        //（例如 1440p60 的硬编建不起来 → 1080p30 的软编）。
        if encoder.caps() != planned_caps {
            let fallback_caps = encoder.caps();
            let mut fallback_ack = merge_hello_v2(
                &hello,
                (monitor.w, monitor.h),
                &fallback_caps,
                fallback_caps.max_fps,
                host_caps,
            );
            fallback_ack.monitors = ack.monitors.clone();
            if (fallback_ack.w, fallback_ack.h, fallback_ack.fps) != (ack.w, ack.h, ack.fps) {
                tracing::info!(
                    "编码器回落：{}x{} @ {}fps → {}x{} @ {}fps",
                    ack.w,
                    ack.h,
                    ack.fps,
                    fallback_ack.w,
                    fallback_ack.h,
                    fallback_ack.fps
                );
                let (soft, name) = build_soft_encoder(
                    fallback_ack.w,
                    fallback_ack.h,
                    fallback_ack.fps,
                    bitrate_bps,
                )
                .await;
                drop(encoder);
                encoder = soft;
                encoder_name = name;
                nv12 = encoder.wants_nv12();
            }
            ack = fallback_ack;
        }
        // **注意顺序**：必须取**新**编码器的 `wants_nv12()`，不能读替换前的软编占位！
        {
            let mut guard = self.encoder.lock().await;
            *guard = encoder;
            self.wants_nv12
                .store(nv12, std::sync::atomic::Ordering::Relaxed);
        }
        if !nv12 {
            ack.fps = ack.fps.min(CAPTURE_MAX_FPS_SW);
            ack.max_fps = ack.max_fps.min(CAPTURE_MAX_FPS_SW);
        }
        // 如实告诉主控端这台机器用的是硬编还是软编。
        ack.encoder = encoder_name.clone();
        // 初始编码目标（会话中可改）。
        {
            let mut guard = self.target.lock().await;
            guard.size = (ack.w, ack.h);
            guard.fps = ack.fps;
        }
        // 记下被控端显示器的原始尺寸（`follow_host` 策略要用）。
        {
            let mut guard = self.state.lock().await;
            guard.host_size = (monitor.w, monitor.h);
            guard.prefer_hw = hello.prefer_hw;
            guard.base_bitrate_bps = bitrate_bps;
            // 反馈调参从**协商出来的帧率**起算（不是固定 30）。
            guard.params.fps = ack.fps;
            guard.params.qp = control::QP_START;
            guard.last_feedback = None;
            // 第一帧必须是关键帧，并且**没有新画面也要发**（见 `capture_stage`）。
            guard.force_key = true;
            guard.force_frame = true;
            // **隐私屏**：用户开着的话，一开始就不抓屏。
            guard.privacy = super::settings::Settings::load().privacy_screen;
        }
        tracing::info!(
            "串流编码器：{encoder_name}（{}x{} @ {}fps）",
            ack.w,
            ack.h,
            ack.fps
        );
        // 回 `HelloAck`。
        let payload = serde_json::to_vec(&ack)
            .map_err(|err| Error::Other(format!("编 HelloAck 失败：{err}")))?;
        write_frame(
            &mut bridge,
            &Frame {
                kind: FrameType::HelloAck,
                payload,
            },
        )
        .await?;
        // **告诉 helper 按协商后的尺寸抓** ——
        // 不说的话它抓整个虚拟桌面（双屏时是并排的两块屏，缩放后画面不对）。
        if let Some(bridge) = self.secure.as_ref()
            && let Err(err) = bridge.send_capture_size(ack.w, ack.h).await
        {
            tracing::warn!("告诉安全桌面 helper 抓屏尺寸失败：{err}");
        }
        // **把支持的显示模式列表报给主控端**
        // （只在用户允许改显示模式、且**主控端声明了 `DISPLAY_MODE` 能力**时）。
        let peer_caps = self.state.lock().await.peer_caps;
        if peer_caps & meshlink_core::desktop::frame::caps::DISPLAY_MODE != 0
            && super::settings::Settings::load().allow_display_mode
        {
            let modes = super::display_mode::enumerate();
            if !modes.is_empty() {
                let list = meshlink_core::desktop::frame::encode_display_mode_list(
                    &modes
                        .iter()
                        .map(|mode| meshlink_core::desktop::frame::DisplayMode {
                            w: mode.w,
                            h: mode.h,
                            fps: mode.fps,
                        })
                        .collect::<Vec<_>>(),
                );
                let frame = Frame {
                    kind: FrameType::DisplayModeList,
                    payload: list,
                };
                let _ = write_frame(&mut bridge, &frame).await;
            }
        }
        tracing::info!(
            "串流会话开始了（屏幕 {}x{} → 编码 {}x{} @ {}fps，显示器 #{}）",
            monitor.w,
            monitor.h,
            ack.w,
            ack.h,
            ack.fps,
            monitor.id
        );

        // **记下会话起点的纪元时间** —— 视频帧里的 PTS 是**会话相对时间**，
        // 主控端要靠这个基准把它换算回纪元（否则帧延时会是「54 年」）。
        {
            let base = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_micros() as u64)
                .unwrap_or(0);
            self.state.lock().await.pts_base_us = base;
        }

        // 编码器的码率按 Hello 给的来（没给就用默认）。
        if hello.bitrate_kbps > 0 {
            self.encoder
                .lock()
                .await
                .set_bitrate_bps(hello.bitrate_kbps.saturating_mul(1000));
        }

        // 抓屏 → 编码 → 写回（并发跑）。
        let Self {
            capturer,
            encoder,
            target,
            wants_nv12,
            display_mode,
            state,
            secure,
            route,
            slot,
            secure_reader,
            secure_state_rx,
        } = self;
        let (frame_tx, mut frame_rx) = mpsc::channel::<Frame>(ENCODE_QUEUE);
        // **光标通道**：独立于视频队列 —— 视频队列满了不能把光标丢了
        //（形状帧丢了，主控端就永远画不出远端光标）。
        let (cursor_tx, mut cursor_rx) = mpsc::channel::<CursorReport>(CURSOR_QUEUE);
        let stats = Arc::new(StageStats::default());
        // **停工信号**：会话结束时通知抓屏线程收工。
        //
        // 抓屏是同步的 Win32 调用（切到安全桌面期间 DXGI 取一次帧要 5 秒才返回），
        // 跑在异步任务里的话 `JoinHandle::abort()` 根本打断不了它 ——
        // 真机上就是这样留下了「僵尸抓屏循环」：会话早结束了它还在转，
        // 一边占着 DXGI 复制对象（下一个会话建不出来）一边刷日志（30 分钟 15 GB）。
        let stop = Arc::new(AtomicBool::new(false));
        let pipeline = {
            let encoder = encoder.clone();
            let state = state.clone();
            let stats = stats.clone();
            let target = target.clone();
            let wants_nv12 = wants_nv12.clone();
            let stop = stop.clone();
            tokio::spawn(capture_loop(
                capturer, encoder, state, stats, target, wants_nv12, frame_tx, cursor_tx, stop,
            ))
        };
        // 注入时的几何映射（串流坐标 → 该显示器在桌面中的坐标）。
        let geometry = InjectGeometry {
            stream_w: ack.w,
            stream_h: ack.h,
            desktop_x: monitor.x,
            desktop_y: monitor.y,
            desktop_w: monitor.w as i32,
            desktop_h: monitor.h as i32,
        };
        let mut host = Self {
            capturer: unreachable_capturer(),
            encoder,
            target,
            wants_nv12,
            display_mode,
            state,
            secure,
            route,
            slot,
            secure_reader,
            secure_state_rx,
        };
        let result = host
            .pump(
                bridge,
                control,
                &mut frame_rx,
                &mut cursor_rx,
                geometry,
                stats.clone(),
            )
            .await;
        // **会话为什么结束一定要留下记录**：真机上排「每 10 秒断一次重连」时，
        // 被控端这边一条原因都没有，只能靠对时间猜。
        match &result {
            Ok(()) => tracing::info!("串流会话结束：写不出去了（对端已关或链路断）"),
            Err(err) => tracing::info!("串流会话结束：{err}"),
        }
        // **会话结束：通知抓屏线程收工，并等它把抓屏器（DXGI 复制对象）放掉**。
        // 不等的话下一个会话建复制对象会报 `0x80070057`（同进程同显示器只能有一个复制对象）。
        stop.store(true, Ordering::Release);
        // 发帧端先放掉：编码级 / 抓屏级的 `try_send` 立刻失败，不用等满当前这一拍。
        drop(frame_rx);
        match tokio::time::timeout(PIPELINE_SHUTDOWN, pipeline).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(err))) => tracing::warn!("串流管线异常退出：{err}"),
            Ok(Err(err)) => tracing::warn!("串流管线任务崩了：{err}"),
            Err(_) => tracing::warn!(
                "串流管线没在 {} 秒内收工（抓屏调用还阻塞着，抓屏器会晚一点才释放）",
                PIPELINE_SHUTDOWN.as_secs()
            ),
        }
        // **会话结束就恢复被控端的显示模式**（别留一个用户没要的分辨率）。
        if let Some(original) = host.display_mode.lock().await.take()
            && let Err(err) = original.restore()
        {
            tracing::warn!("恢复显示模式失败：{err}");
        }
        // **断线自动锁屏**（用户在本地设置里开的开关）。
        //
        // 只锁屏：不注销、不关机、不重启 —— 那是另一个量级的操作。
        if super::settings::Settings::load().disconnect_lock {
            if super::lock_workstation() {
                tracing::info!("会话结束，按设置锁了屏");
            } else {
                tracing::warn!("会话结束，锁屏失败");
            }
        }
        result
    }

    /// 收控制消息 + 发帧 + 心跳。
    async fn pump(
        &mut self,
        bridge: TcpStream,
        control: Option<TcpStream>,
        frame_rx: &mut mpsc::Receiver<Frame>,
        cursor_rx: &mut mpsc::Receiver<CursorReport>,
        mut geometry: InjectGeometry,
        stats: Arc<StageStats>,
    ) -> Result<()> {
        let Self {
            encoder,
            target,
            wants_nv12,
            display_mode,
            state,
            secure_state_rx,
            ..
        } = self;
        // 状态通道要能被 `select!` 借用 → 提成 `mut` 局部变量。
        let mut secure_state_rx = secure_state_rx;
        let state = state.clone();
        let encoder = encoder.clone();
        let target = target.clone();
        let wants_nv12 = wants_nv12.clone();
        let display_mode = display_mode.clone();
        // **把桥拆成读写两半**：读半部收控制，写半部发帧。
        // **用 `into_split`**：`split()` 出来的两半借用着桥，不能挪进 `'static` 的任务。
        let (mut read_half, write_half) = bridge.into_split();
        // **控制桥的写半部**（可选）：控制帧走它 ⇒ 不排在视频字节后面。
        //
        // **读半部也要留着**：它一掉 socket 就半关闭，桌面端就写不回去了。
        //
        // ⚠ **2026-12-02 修**：以前写的是「let _keep_read = read; write」——
        // 那只是**闭包里的局部变量**，闭包一返回它就没了 ⇒ 控制桥的读半部被 drop
        // ⇒ socket 的读方向被 shutdown ⇒ 守护进程往这条桥写东西会拿到 EPIPE。
        // 现在把读半部**一起带出去**，由写帧任务一直持有。
        let control_half = control.map(|stream| {
            let (read, write) = stream.into_split();
            (write, read)
        });
        // **写帧交给独立任务**（读写分离）。
        //
        // **为什么**：慢链路上视频写会阻塞。写帧和读控制帧挤在同一个 select! 循环里时，
        // 一阻塞就再也读不到主控端的分辨率请求 / 反馈 / 延迟探测；
        // 守护进程那头因为对端不读而停止读 QUIC 流，反过来把主控端的写入也堵死
        // （真机表现：分辨率回执收不到、反馈被拒、延迟测不出来，两端都像链路坏了）。
        // 现在：**读**留在循环里（永不阻塞），**写**由独立任务承担。
        let writer = super::writer::FrameWriter::new();
        let (write_err_tx, mut write_err_rx) = mpsc::channel::<String>(1);
        let writer_stats = stats.clone();
        let writer_input = writer.clone();
        // **句柄留着**：会话在任何地方结束都要收掉写任务（Drop 里 abort）。
        let _writer_task = super::writer::WriterTask::new(tokio::spawn(async move {
            let mut write_half = write_half;
            // **控制桥的写半部 + 读半部**（读半部只是「别让它掉」）。
            let (control_half, _keep_control_read) = match control_half {
                Some((write, read)) => (Some(write), Some(read)),
                None => (None, None),
            };
            // **视频与控制分两个写任务**（根治「控制桥堵住视频」）。
            //
            // **为什么必须分开**（2026-12-02 公网实测踩到）：
            // 同一个写任务里，控制桥的写一旦阻塞，**视频帧也跟着停写**
            // ⇒ 编码器的输出堆满 ⇒ 硬编报「5 秒没出帧」
            // ⇒ 主控端一个视频帧都收不到 ⇒ 10 秒没帧 ⇒ 会话被判死。
            //
            // 当时只能给控制桥的写加 100ms 上限来止损；
            // 现在**根治**：两个任务**各写各的 socket** ⇒ 互不阻塞。
            //
            // **没有控制桥时**（老主控端）仍然单任务 ——
            // 两个任务写同一个 socket 会**字节交错**（帧流失步）。
            if let Some(mut control_half) = control_half {
                let control_writer = writer_input.clone();
                let control_err_tx = write_err_tx.clone();
                let control_stats = writer_stats.clone();
                let control_task = tokio::spawn(async move {
                    while let Some(frame) = control_writer.next_control().await {
                        let bytes = match meshlink_core::desktop::frame::encode_frame(&frame) {
                            Ok(bytes) => bytes,
                            Err(err) => {
                                let _ = control_err_tx.send(format!("编帧失败：{err}")).await;
                                break;
                            }
                        };
                        if frame_trace_enabled() {
                            tracing::info!(
                                "写帧（控制）：类型 {:?} 编码长度 {}",
                                frame.kind,
                                bytes.len(),
                            );
                        }
                        // **控制桥的写仍然有 100ms 上限**：
                        // 守护进程那边停止读控制桥时（对端不消费），
                        // socket 缓冲会满 ⇒ 写一直阻塞。
                        // 超时就丢掉这一帧（控制帧丢了不致命：下个心跳还在）。
                        match tokio::time::timeout(
                            Duration::from_millis(100),
                            control_half.write_all(&bytes),
                        )
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(err)) => {
                                tracing::warn!("控制桥写失败（这一帧丢掉）：{err}");
                                break;
                            }
                            Err(_elapsed) => {
                                tracing::warn!("控制桥写超时（100ms），这一帧丢掉");
                            }
                        }
                        control_stats.frames_sent.fetch_add(1, Ordering::Relaxed);
                        control_stats
                            .bytes_sent
                            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                        control_stats
                            .frames_sent_total
                            .fetch_add(1, Ordering::Relaxed);
                        control_stats
                            .bytes_sent_total
                            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    }
                });
                // **控制写任务的句柄**：主任务结束时一并收掉。
                let _control_task = super::writer::WriterTask::new(control_task);
                // **视频写**：主桥。
                while let Some(frame) = writer_input.next_video().await {
                    let bytes = match meshlink_core::desktop::frame::encode_frame(&frame) {
                        Ok(bytes) => bytes,
                        Err(err) => {
                            let _ = write_err_tx.send(format!("编帧失败：{err}")).await;
                            break;
                        }
                    };
                    // **诊断埋点（2026-12-02）**：写出去的每一帧都记一笔
                    // 「帧类型 + 编码长度 + 前 4 字节」——
                    // 公网上抓到过主流帧流失步（主控端读到非法的帧长度），
                    // 有了这份记录才能判断是「写方写坏了」还是「中间某层串了」。
                    //
                    // **默认关着**（一帧一行，45 秒就是几百行 ⇒ 不能进用户的日志）：
                    // 设 MESHLINK_FRAME_TRACE=1 才开。
                    if frame_trace_enabled() {
                        tracing::info!(
                            "写帧：类型 {:?} 编码长度 {} 前缀 {:02x?}{:02x?}{:02x?}{:02x?}",
                            frame.kind,
                            bytes.len(),
                            bytes[0],
                            bytes[1],
                            bytes[2],
                            bytes[3],
                        );
                    }
                    // **写之前记时刻** —— 写桥时会等对端读取（背压），
                    // 阻塞时长就是「下游读得慢」的量度。
                    let write_started = std::time::Instant::now();
                    if let Err(err) = write_half.write_all(&bytes).await {
                        let _ = write_err_tx.send(format!("往桥里写帧失败（{err}）")).await;
                        break;
                    }
                    // **阻塞超过 20ms 才算「堵」**（正常的写入是微秒级）。
                    let blocked_ms = write_started.elapsed().as_millis() as u64;
                    if blocked_ms >= 20 {
                        writer_stats.write_blocked.fetch_add(1, Ordering::Relaxed);
                        writer_stats
                            .write_blocked_ms
                            .fetch_add(blocked_ms, Ordering::Relaxed);
                    }
                    writer_stats.frames_sent.fetch_add(1, Ordering::Relaxed);
                    writer_stats
                        .bytes_sent
                        .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    // **累计值**（不清零）：给主控端算丢包率与带宽用。
                    writer_stats
                        .frames_sent_total
                        .fetch_add(1, Ordering::Relaxed);
                    writer_stats
                        .bytes_sent_total
                        .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                }
            } else {
                // **没有控制桥**（老主控端）：控制帧与视频帧都走主桥，
                // **必须单任务写**（两个写者交错写 ⇒ 帧流失步）。
                while let Some(frame) = writer_input.next().await {
                    let bytes = match meshlink_core::desktop::frame::encode_frame(&frame) {
                        Ok(bytes) => bytes,
                        Err(err) => {
                            let _ = write_err_tx.send(format!("编帧失败：{err}")).await;
                            break;
                        }
                    };
                    if frame_trace_enabled() {
                        tracing::info!(
                            "写帧：类型 {:?} 编码长度 {} 前缀 {:02x?}{:02x?}{:02x?}{:02x?}",
                            frame.kind,
                            bytes.len(),
                            bytes[0],
                            bytes[1],
                            bytes[2],
                            bytes[3],
                        );
                    }
                    // **写之前记时刻** —— 写桥时会等对端读取（背压），
                    // 阻塞时长就是「下游读得慢」的量度。
                    let write_started = std::time::Instant::now();
                    if let Err(err) = write_half.write_all(&bytes).await {
                        let _ = write_err_tx.send(format!("往桥里写帧失败（{err}）")).await;
                        break;
                    }
                    // **阻塞超过 20ms 才算「堵」**（正常的写入是微秒级）。
                    let blocked_ms = write_started.elapsed().as_millis() as u64;
                    if blocked_ms >= 20 {
                        writer_stats.write_blocked.fetch_add(1, Ordering::Relaxed);
                        writer_stats
                            .write_blocked_ms
                            .fetch_add(blocked_ms, Ordering::Relaxed);
                    }
                    writer_stats.frames_sent.fetch_add(1, Ordering::Relaxed);
                    writer_stats
                        .bytes_sent
                        .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    writer_stats
                        .frames_sent_total
                        .fetch_add(1, Ordering::Relaxed);
                    writer_stats
                        .bytes_sent_total
                        .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                }
            }
        }));
        // **隐私屏：会话开始时先报一次当前状态**（开着的话主控端要盖占位）。
        {
            let (on, peer_ok) = {
                let guard = state.lock().await;
                (
                    guard.privacy,
                    guard.peer_caps & meshlink_core::desktop::frame::caps::PRIVACY_SCREEN != 0,
                )
            };
            if on && peer_ok {
                let frame = Frame {
                    kind: FrameType::PrivacyState,
                    payload: meshlink_core::desktop::frame::privacy_state::encode(true),
                };
                writer.push_control(frame);
                tracing::info!("隐私屏开着，已告知主控端");
            }
        }
        let mut last_seen = Instant::now();
        let mut last_heartbeat = Instant::now();
        let mut stats_last = Instant::now();
        // **被控端统计上报的时刻**（每 2 秒一次）。
        let mut host_stats_last = Instant::now();
        // **采集方式**（DXGI / GDI）—— 抓屏器建好时就知道，后面可能变。
        let capture_method = self.capturer.capture_method().to_string();
        // **隐私屏开关的检查时刻**（用户在界面上改的是本地设置文件）。
        let mut privacy_check = Instant::now();
        // 光标通道还开着吗（抓屏线程收工后就关掉）。
        let mut cursor_open = true;
        loop {
            tokio::select! {
                // **光标状态**（光标独立通道）：形状帧先发，再发状态帧。
                report = cursor_rx.recv(), if cursor_open => {
                    let Some(report) = report else {
                        // 抓屏线程收工了 —— 光标通道不会再有数据。
                        cursor_open = false;
                        continue;
                    };
                    // 形状帧必须在状态帧之前 —— 主控端按编号缓存位图，
                    // 顺序反了会用旧图案画新编号。
                    if let Some(shape) = report.shape {
                        let frame = Frame {
                            kind: FrameType::CursorShape,
                            payload: cursor_shape::encode(&shape),
                        };
                        writer.push_shape(frame);
                    }
                    let frame = Frame {
                        kind: FrameType::CursorState,
                        payload: cursor_state::encode(&cursor_state::CursorState {
                            x: report.x,
                            y: report.y,
                            shape_id: report.shape_id,
                            visible: report.visible,
                        }),
                    };
                    // **只留最新的一帧**（鼠标位置是「状态」不是「事件」）。
                    writer.push_cursor(frame);
                }
                // **安全桌面状态变化** → 往线上发 `SecureState` 帧。
                // 主控端靠它显示「对方已锁定」状态条、弹密码输入框。
                Some(state_byte) = async {
                    match &mut secure_state_rx {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let can_send = {
                        let mut session = state.lock().await;
                        if state_byte != 0 && self.secure.is_some() {
                            session.input_blocked = false;
                        }
                        session.peer_caps & meshlink_core::desktop::frame::caps::SECURE_DESKTOP != 0
                            && super::settings::Settings::load().allow_unlock
                    };
                    if can_send {
                        let frame = Frame {
                            kind: FrameType::SecureState,
                            payload: vec![state_byte],
                        };
                        writer.push_control(frame);
                        tracing::info!("已把安全桌面状态报给主控端：{state_byte}");
                    }
                }
                // 收控制消息（关键帧请求 / 输入事件 / 反馈 / 心跳 / 结束）。
                read = read_frame(&mut read_half) => {
                    let frame = match read {
                        Ok(frame) => frame,
                        Err(err) => {
                            // 对端关了流 / 流坏了：会话结束。
                            return Err(Error::Other(format!("对端关了会话或链路断了（{err}）")));
                        }
                    };
                    last_seen = Instant::now();
                    match frame.kind {
                        FrameType::KeyframeReq => {
                            // **没有新画面也要把缓存帧再编一次**：屏幕静止时 DXGI
                            // 不出新帧，只置 `force_key` 的话主控端会一直等不到画面。
                            let mut session = state.lock().await;
                            session.force_key = true;
                            session.force_frame = true;
                        }
                        FrameType::Ping => {
                            // **能力位门控**：主控端没声明延迟探测就别理。
                            if !state.lock().await.latency_probe {
                                continue;
                            }
                            // 被控端不测往返，只回序号（RTT 由主控端自己算）。
                            match ping::decode(&frame.payload) {
                                Ok(seq) => {
                                    // **带上被控端的时刻** —— 主控端据此估**时钟偏移**
                                    // （NTP 那套），才能把视频帧里的采集时间戳
                                    // 换算到自己的时钟 ⇒ 算出「帧延时」。
                                    let host_ts_us = std::time::SystemTime::now()
                                        .duration_since(std::time::UNIX_EPOCH)
                                        .map(|d| d.as_micros() as u64)
                                        .unwrap_or(0);
                                    // **带上会话起点的纪元基准** —— 主控端靠它把
                                    // 视频帧里的会话相对 PTS 换算回纪元。
                                    let pts_base_us = state.lock().await.pts_base_us;
                                    let out = Frame {
                                        kind: FrameType::Pong,
                                        payload: pong::encode(seq, host_ts_us, 0, pts_base_us),
                                    };
                                    writer.push_control(out);
                                }
                                // 负载坏了就当没听见 —— 不能为一个坏包拆掉整个会话。
                                Err(err) => tracing::warn!("Ping 负载坏了：{err}"),
                            }
                        }
                        FrameType::Input => {
                            let event = decode_input(&frame.payload)?;
                            // **路由二选一**：安全桌面或锁屏态下直接发给 helper，不重复本地注入。
                            let route_now = *self.route.lock().expect("路由锁中毒了");
                            if route_now.1 == super::secure::InputRoute::Secure
                                && let Some(bridge) = self.secure.as_ref()
                            {
                                state.lock().await.input_blocked = false;
                                if let Err(err) = bridge.send_input(&frame.payload).await {
                                    tracing::warn!("发输入给安全桌面 helper 失败：{err}");
                                }
                                continue;
                            }
                            match super::inject::inject_with_geometry(&event, Some(&geometry)) {
                                Ok(()) => {
                                    let mut session = state.lock().await;
                                    if session.input_blocked {
                                        session.input_blocked = false;
                                        tracing::info!("输入恢复：对方又能操作了");
                                    }
                                }
                                Err(err) => {
                                    // 本地 `SendInput` 返回 0（前台窗口权限更高，或桌面刚切入锁屏）：
                                    // 若安全桌面 helper 在线，立即交由 helper 代为注入。
                                    if let Some(bridge) = self.secure.as_ref()
                                        && bridge.send_input(&frame.payload).await.is_ok()
                                    {
                                        state.lock().await.input_blocked = false;
                                        continue;
                                    }
                                    let mut session = state.lock().await;
                                    if !session.input_blocked {
                                        session.input_blocked = true;
                                        tracing::warn!("输入被系统拦了（对方锁定或有提权窗口）：{err}");
                                    }
                                }
                            }
                        }
                        FrameType::SetDisplay => {
                            // **能力位门控**：主控端没声明 `SET_DISPLAY` 就别理
                            // （一期主控端收到新帧类型会直接拆流）。
                            if state.lock().await.peer_caps
                                & meshlink_core::desktop::frame::caps::SET_DISPLAY
                                == 0
                            {
                                tracing::warn!("对方没声明改显示参数的能力，忽略这个请求");
                                continue;
                            }
                            // **改分辨率 / 帧率 / 码率**（会话中切换，不重建会话）。
                            let request =
                                meshlink_core::desktop::frame::decode_set_display(&frame.payload)?;
                            let (prefer_hw, host_size) = {
                                let guard = state.lock().await;
                                (guard.prefer_hw, guard.host_size)
                            };
                            // **按当前实际生效的编码器夹上限**：硬编回落软编之后
                            // `wants_nv12` 是 false，这时再按 1440p 去改分辨率就慢了。
                            // 用**当前编码器自己报的上限**（硬编按厂商收紧）。
                            let caps = {
                                let guard = encoder.lock().await;
                                guard.caps()
                            };
                            // 目标尺寸：三种策略。
                            //
                            // **策略取值先归一化**（`normalize_scale_mode`）——
                            // 老前端发 `follow_viewer` / `follow_host` / `custom`，
                            // 新前端发 `viewer` / `host` / `preset`，两边等价。
                            let strategy =
                                meshlink_core::desktop::negotiate::normalize_scale_mode(&request.scale_mode);
                            let (want_w, want_h) = match strategy {
                                "viewer" => {
                                    // 保持被控端屏幕纵横比，忽略未布局完的异常小尺寸。
                                    if request.w >= 320
                                        && request.h >= 240
                                        && host_size.0 > 0
                                        && host_size.1 > 0
                                    {
                                        meshlink_core::desktop::negotiate::fit_inside(
                                            host_size.0,
                                            host_size.1,
                                            request.w,
                                            request.h,
                                        )
                                    } else {
                                        target.lock().await.size
                                    }
                                }
                                // 预设档位：直接用主控端给的尺寸。
                                "preset" => {
                                    let current = target.lock().await.size;
                                    if request.w > 0 && request.h > 0 {
                                        (request.w, request.h)
                                    } else {
                                        current
                                    }
                                }
                                // 跟随被控端：屏幕原始尺寸。
                                _ => host_size,
                            };
                            // **安全上限**：4K 屏 + 4K 窗口不能自动协商到 4K60。
                            let (want_w, want_h) = if want_w > caps.max_w || want_h > caps.max_h {
                                meshlink_core::desktop::negotiate::fit_inside(
                                    want_w,
                                    want_h,
                                    caps.max_w,
                                    caps.max_h,
                                )
                            } else {
                                (want_w, want_h)
                            };
                            let want_w = (want_w.clamp(64, caps.max_w) & !1).max(64);
                            let want_h = (want_h.clamp(64, caps.max_h) & !1).max(64);
                            let want_fps = request.fps.clamp(1, meshlink_core::desktop::negotiate::fps_limit(caps, want_w, want_h));
                            let bitrate_kbps = if request.bitrate_kbps > 0 {
                                request.bitrate_kbps
                            } else {
                                meshlink_core::desktop::negotiate::bitrate_for(
                                    want_w,
                                    want_h,
                                    want_fps,
                                )
                            };
                            // **同步被控端物理屏**（仅 `viewer` 策略）。
                            //
                            // **副作用已知并接受**：被控端本机用户的屏幕会跟着变
                            // （切模式时短暂黑屏）。原模式的记录与恢复由
                            // `display_mode` 模块负责 —— 会话结束、桌面端退出、
                            // 守护进程 `host_gone` 三条路径都要恢复。
                            //
                            // **默认关**（`allow_display_mode`）——
                            // 改显示设置会影响被控端本机用户，不能默认开。
                            if strategy == "viewer" && super::settings::Settings::load().allow_display_mode {
                                let modes = super::display_mode::enumerate();
                                // **只切到分辨率完全对得上的模式**（`pick_mode`）——
                                // 换分辨率会让被控端本机用户的桌面布局突变。
                                if let Some(mode) = super::display_mode::pick_mode(
                                    &modes,
                                    request.w,
                                    request.h,
                                    want_fps,
                                ) {
                                    // **第一次改之前记下原模式**（用来恢复）。
                                    if display_mode.lock().await.is_none()
                                        && let Some(original) =
                                            super::display_mode::OriginalMode::capture()
                                    {
                                        // **原模式持久化** —— 桌面端崩溃了也能恢复
                                        // （下次启动时读出来）。
                                        let mut settings = super::settings::Settings::load();
                                        settings.original_display_mode = Some(original.size());
                                        if let Err(err) = settings.save() {
                                            tracing::warn!("记下原显示模式失败：{err}");
                                        }
                                        *display_mode.lock().await = Some(original);
                                    }
                                    match super::display_mode::apply(&mode) {
                                        Ok(()) => {
                                            geometry.desktop_w = mode.w as i32;
                                            geometry.desktop_h = mode.h as i32;
                                            state.lock().await.host_size = (mode.w, mode.h);
                                            tracing::info!(
                                                "被控端显示模式已同步到 {}x{}@{}",
                                                mode.w,
                                                mode.h,
                                                mode.fps
                                            );
                                        }
                                        Err(err) => {
                                            tracing::warn!("同步被控端显示模式失败：{err}");
                                        }
                                    }
                                }
                            }
                            // 尺寸 / 帧率变了要**重建编码器**（硬编的分辨率建时就定死了），
                            // 只改码率则直接调。
                            let (old_size, old_fps) = {
                                let guard = target.lock().await;
                                (guard.size, guard.fps)
                            };
                            let (encoder_name, actual_w, actual_h, actual_fps) =
                                if old_size != (want_w, want_h) || old_fps != want_fps {
                                    let bitrate_bps = bitrate_kbps.saturating_mul(1000);
                                    // **优先原地改尺寸**：不重建编码器 → 画面不黑屏。
                                    //
                                    // 重建要销毁厂商的硬编实例（Intel 的 DLL 有时限），
                                    // 重建期间画面是黑的 —— 拖窗口时反复重建就一直黑。
                                    let resized_in_place = {
                                        let mut guard = encoder.lock().await;
                                        if guard.try_resize(want_w, want_h, want_fps) {
                                            guard.set_bitrate_bps(bitrate_bps);
                                            true
                                        } else {
                                            false
                                        }
                                    };
                                    if resized_in_place {
                                        tracing::info!("编码器原地改了尺寸到 {want_w}x{want_h}");
                                        let (name, nv12) = {
                                            let guard = encoder.lock().await;
                                            (guard.name().to_string(), guard.wants_nv12())
                                        };
                                        let effective_fps = if nv12 {
                                            want_fps
                                        } else {
                                            want_fps.min(CAPTURE_MAX_FPS_SW)
                                        };
                                        {
                                            let mut guard = state.lock().await;
                                            guard.base_bitrate_bps = bitrate_bps;
                                        }
                                        {
                                            let mut guard = target.lock().await;
                                            guard.size = (want_w, want_h);
                                            guard.fps = effective_fps;
                                        }
                                        (name, want_w, want_h, effective_fps)
                                    } else {
                                        // **原地改不了 → 重建**（老路径）。
                                        // **先让旧的彻底退出，再建新的**（`rebuild_encoder` 里做）：
                                        // 硬编是厂商的 DLL，同一时刻只留一个实例。
                                        // 槽里先放个占位的空编码器 —— 锁一直握在这里，
                                        // 编码线程这一帧只会等，不会用到它。
                                        let mut guard = encoder.lock().await;
                                        let old = std::mem::replace(
                                            &mut *guard,
                                            super::encoder::placeholder_encoder(),
                                        );
                                        let (new_encoder, name) = rebuild_encoder(
                                            old,
                                            prefer_hw,
                                            want_w,
                                            want_h,
                                            want_fps,
                                            bitrate_bps,
                                        )
                                        .await;
                                        let nv12 = new_encoder.wants_nv12();
                                        let effective_fps = if nv12 {
                                            want_fps
                                        } else {
                                            want_fps.min(CAPTURE_MAX_FPS_SW)
                                        };
                                        *guard = new_encoder;
                                        wants_nv12.store(nv12, std::sync::atomic::Ordering::Relaxed);
                                        drop(guard);
                                        {
                                            let mut guard = state.lock().await;
                                            // 这次换成了软编 → 本会话不再尝试硬编
                                            //（下次改分辨率按软编上限夹）。
                                            guard.prefer_hw = nv12;
                                            guard.base_bitrate_bps = bitrate_bps;
                                        }
                                        {
                                            let mut guard = target.lock().await;
                                            guard.size = (want_w, want_h);
                                            guard.fps = effective_fps;
                                        }
                                        (name, want_w, want_h, effective_fps)
                                    }
                                } else {
                                    encoder
                                        .lock()
                                        .await
                                        .set_bitrate_bps(bitrate_kbps.saturating_mul(1000));
                                    let name = encoder.lock().await.name().to_string();
                                    (name, old_size.0, old_size.1, old_fps)
                                };
                            // **同步更新鼠标坐标映射的流尺寸**，防止切换分辨率后点击错位。
                            geometry.stream_w = actual_w;
                            geometry.stream_h = actual_h;
                            // 回「实际生效值」。
                            let ack = meshlink_core::desktop::frame::SetDisplayAck {
                                w: actual_w,
                                h: actual_h,
                                fps: actual_fps,
                                bitrate_kbps,
                                encoder: encoder_name.clone(),
                            };
                            let reply = Frame {
                                kind: FrameType::SetDisplayAck,
                                payload: meshlink_core::desktop::frame::encode_set_display_ack(&ack),
                            };
                            {
                                let mut session = state.lock().await;
                                session.base_bitrate_bps = bitrate_kbps.saturating_mul(1000);
                                // 反馈调参重新起算（换了分辨率 / 编码器）。
                                session.params.fps = actual_fps;
                                session.params.qp = control::QP_START;
                                session.last_feedback = None;
                                // 换了分辨率 / 帧率 → 必须来一个关键帧，
                                // 而且**没有新画面也要把缓存帧再发一次**。
                                session.force_key = true;
                                session.force_frame = true;
                            }
                            writer.push_control(reply);
                            // **helper 也要按新尺寸抓**（否则帧尺寸与编码尺寸对不上）。
                            if let Some(bridge) = self.secure.as_ref()
                                && let Err(err) =
                                    bridge.send_capture_size(actual_w, actual_h).await
                            {
                                tracing::warn!("更新安全桌面抓屏尺寸失败：{err}");
                            }
                            tracing::info!(
                                "已改显示参数：{}x{} @ {}fps，{} kbps（编码器 {}）",
                                actual_w,
                                actual_h,
                                actual_fps,
                                bitrate_kbps,
                                encoder_name
                            );
                        }
                        FrameType::SetDisplayMode => {
                            // **能力位门控**（同 `SetDisplay`）。
                            if state.lock().await.peer_caps
                                & meshlink_core::desktop::frame::caps::DISPLAY_MODE
                                == 0
                            {
                                tracing::warn!("对方没声明改显示模式的能力，忽略这个请求");
                                continue;
                            }
                            // **改被控端显示器的真实显示模式**（或恢复原状）。
                            let request =
                                meshlink_core::desktop::frame::decode_set_display_mode(&frame.payload)?;
                            // **默认关**：用户在本地没打开就不做。
                            let allowed = super::settings::Settings::load().allow_display_mode;
                            if !allowed {
                                tracing::warn!("对方要改显示模式，但本地没允许这个操作");
                                continue;
                            }
                            let result = if request.restore {
                                // 恢复原状。
                                let original = display_mode.lock().await.take();
                                match original {
                                    Some(original) => original.restore(),
                                    None => Err(Error::Other("没有记录原显示模式".to_string())),
                                }
                            } else {
                                let mode = super::display_mode::DisplayMode {
                                    w: request.w,
                                    h: request.h,
                                    fps: request.fps,
                                };
                                // **第一次改之前记下原模式**（用来恢复）。
                                if display_mode.lock().await.is_none()
                                    && let Some(original) =
                                        super::display_mode::OriginalMode::capture()
                                {
                                        // **原模式持久化** —— 桌面端崩溃了也能恢复
                                        // （下次启动时读出来）。
                                        let mut settings = super::settings::Settings::load();
                                        settings.original_display_mode = Some(original.size());
                                        if let Err(err) = settings.save() {
                                            tracing::warn!("记下原显示模式失败：{err}");
                                        }
                                        *display_mode.lock().await = Some(original);
                                }
                                super::display_mode::apply(&mode)
                            };
                            match result {
                                Ok(()) => {
                                    if !request.restore && request.w > 0 && request.h > 0 {
                                        geometry.desktop_w = request.w as i32;
                                        geometry.desktop_h = request.h as i32;
                                        state.lock().await.host_size = (request.w, request.h);
                                    } else if request.restore
                                        && let Some(orig) =
                                            super::display_mode::OriginalMode::capture()
                                    {
                                        let (w, h, _) = orig.size();
                                        geometry.desktop_w = w as i32;
                                        geometry.desktop_h = h as i32;
                                        state.lock().await.host_size = (w, h);
                                    }
                                    tracing::info!(
                                        "显示模式{}成功",
                                        if request.restore { "恢复" } else { "切换" }
                                    );
                                }
                                Err(err) => {
                                    tracing::warn!("显示模式操作失败：{err}");
                                }
                            }
                        }
                        FrameType::Feedback => {
                            // 反馈驱动码率调整（纯函数）。
                            let feedback = meshlink_core::desktop::frame::decode_feedback(&frame.payload)?;
                            let (prev, base_bitrate_bps) = {
                                let guard = state.lock().await;
                                (guard.last_feedback, guard.base_bitrate_bps)
                            };
                            // **`lost_frames` 是累计值**：先做差，再交给 `decide`。
                            // 直接拿累计值当增量的话，只要丢过一帧就会永远判成拥塞。
                            let sample = control::sample(prev.as_ref(), &feedback);
                            // **往返延迟由主控端守护进程测**（ping/pong）——
                            // 被控端拿它判断链路抖不抖。
                            if feedback.rtt_us > 0 {
                                tracing::debug!(
                                    "反馈里的往返延迟：{} ms（抖动 {} ms）",
                                    feedback.rtt_us as f64 / 1000.0,
                                    feedback.jitter_us as f64 / 1000.0
                                );
                            }
                            let params = {
                                let mut session = state.lock().await;
                                session.params = control::decide(&session.params, &sample);
                                session.last_feedback = Some(feedback);
                                session.params
                            };
                            // **把决定真正作用到编码器与抓屏节拍上**：
                            // 以前只把 `params` 存在会话里，编码器根本不知道。
                            {
                                let mut target = target.lock().await;
                                target.fps = params.fps.max(1);
                            }
                            // QP 越高 → 目标码率越低（平方关系，QP 28 → 1.0）。
                            let scale = (control::QP_START as f64 / params.qp.max(1) as f64).powi(2);
                            let scaled = ((base_bitrate_bps as f64) * scale)
                                .clamp(300_000.0, base_bitrate_bps.max(300_000) as f64)
                                as u32;
                            encoder.lock().await.set_bitrate_bps(scaled);
                        }
                        FrameType::Heartbeat => {
                            // 主控端不放心被控端还在不在时发的心跳：立刻回一个带输入状态的。
                            let ts = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_micros() as u64)
                                .unwrap_or(0);
                            let input = if state.lock().await.input_blocked {
                                meshlink_core::desktop::frame::InputState::Blocked
                            } else {
                                meshlink_core::desktop::frame::InputState::Ok
                            };
                            let reply = Frame {
                                kind: FrameType::Heartbeat,
                                payload: meshlink_core::desktop::frame::encode_heartbeat(ts, input),
                            };
                            writer.push_control(reply);
                        }
                        FrameType::End => {
                            let reason = serde_json::from_slice::<serde_json::Value>(&frame.payload)
                                .ok()
                                .and_then(|value| {
                                    value
                                        .get("reason")
                                        .and_then(|reason| reason.as_str())
                                        .map(str::to_string)
                                })
                                .unwrap_or_else(|| "done".to_string());
                            tracing::info!("主控端结束了会话：{reason}");
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                // **写帧任务报错了**（桥断了 / 编帧失败）→ 会话结束。
                Some(msg) = write_err_rx.recv() => {
                    tracing::info!("串流会话结束：{msg}");
                    return Ok(());
                }
                // 发帧。
                frame = frame_rx.recv() => {
                    let Some(frame) = frame else {
                        return Err(Error::Other("抓屏任务结束了".to_string()));
                    };
                    // **隐私屏**：视频帧一律不发（抓屏那一级已经停了，这里是双保险）。
                    if state.lock().await.privacy {
                        continue;
                    }
                    // 排队等位：写不动就在这里丢（实时画面宁可丢帧，也不能延迟堆着）。
                    if writer.push_video(frame) {
                        stats.dropped_frames.fetch_add(1, Ordering::Relaxed);
                        stats.frames_dropped_total.fetch_add(1, Ordering::Relaxed);
                        // **丢帧了 ⇒ 下一个帧必须是关键帧**。
                        //
                        // H.264 的 P 帧引用前一帧：丢一帧 ⇒ 后面那串 P 帧
                        // **全都解不出来**（真机症状：马赛克 / 错位 / 绿屏）。
                        // 不补关键帧的话，花屏会一直持续到下一个自然 IDR
                        // （最长 2 秒，慢链路上更久）。
                        //
                        // **为什么只有这一级要补**：
                        //
                        // * **写队列丢**（这一处）：帧**编好了但没发出去**
                        //   ⇒ 主控端确实缺了一帧 ⇒ 参考链断了 ⇒ 必须补 IDR；
                        // * **编码队列满**（`capture_stage` 那一级）：丢的帧
                        //   **从未发出过** ⇒ 主控端的参考链是完整的（只是少画一帧）
                        //   ⇒ **不补** —— 补了会造成 **IDR 风暴**
                        //   （慢链路上越堵越丢，越丢越要补）。
                        //
                        // **改丢帧逻辑前先读这段。**
                        let mut session = state.lock().await;
                        session.force_key = true;
                        // **也要有画面**：屏幕静止时靠它把缓存帧重新编一帧。
                        session.force_frame = true;
                    }
                }
                // **隐私屏开关变化**（被控端本地设置，用户在界面上改的）。
                _ = tokio::time::sleep_until((privacy_check + PRIVACY_CHECK).into()) => {
                    privacy_check = Instant::now();
                    let want = super::settings::Settings::load().privacy_screen;
                    let (current, peer_ok) = {
                        let guard = state.lock().await;
                        (
                            guard.privacy,
                            guard.peer_caps
                                & meshlink_core::desktop::frame::caps::PRIVACY_SCREEN
                                != 0,
                        )
                    };
                    if want != current {
                        {
                            let mut guard = state.lock().await;
                            guard.privacy = want;
                            // 关掉隐私屏：要一个关键帧，否则主控端要等屏幕变化才有画面。
                            if !want {
                                guard.force_key = true;
                                guard.force_frame = true;
                            }
                        }
                        if peer_ok {
                            let frame = Frame {
                                kind: FrameType::PrivacyState,
                                payload: meshlink_core::desktop::frame::privacy_state::encode(want),
                            };
                            writer.push_control(frame);
                        }
                        tracing::info!("隐私屏{}了", if want { "打开" } else { "关闭" });
                    }
                }
                // 每 5 秒打一次统计（**独立分支**：放在发帧分支里的话，
                // 帧一停就永远不打 —— 而那恰恰是最需要看统计的时候）。
                _ = tokio::time::sleep_until((stats_last + Duration::from_secs(5)).into()) => {
                    let elapsed = stats_last.elapsed().as_secs_f64();
                    // **本端的背压也是拥塞信号**：视频队列满 = 链路跟不上编码。
                    //
                    // **为什么不能只等主控端的反馈**：慢链路上反馈帧与视频帧走**同一条流**，
                    // 视频把流控窗口占满时反馈**根本到不了** —— 等反馈就等于等不到
                    // （实测：会话被 15 秒空闲超时掐掉）。所以这里自己也算一路拥塞，
                    // 走**同一个**降档逻辑（`control::decide`）。
                    // 计数在**写任务**里累加（写帧已经挪出去了）。
                    let frames_sent = stats.frames_sent.swap(0, Ordering::Relaxed);
                    let bytes_sent = stats.bytes_sent.swap(0, Ordering::Relaxed);
                    let dropped = stats.dropped_frames.swap(0, Ordering::Relaxed);
                    // **两类丢帧分开记**（见 [`StageStats::frames_dropped_encode`]）：
                    // 「编码跟不上」与「链路堵了」对策相反。
                    let dropped_encode = stats.frames_dropped_encode.swap(0, Ordering::Relaxed);
                    // **写阻塞统计**：写桥被下游顶住 = 下游读得慢。
                    // 这一环以前完全看不见 ⇒ 只能猜「是编码慢还是链路堵」。
                    let write_blocked = stats.write_blocked.swap(0, Ordering::Relaxed);
                    let write_blocked_ms = stats.write_blocked_ms.swap(0, Ordering::Relaxed);
                    if dropped > 0 {
                        let (params, base_bitrate_bps) = {
                            let mut session = state.lock().await;
                            session.params = control::decide(
                                &session.params,
                                &control::FeedbackSample {
                                    recv_frames: frames_sent.min(u32::MAX as u64) as u32,
                                    lost_frames: dropped.min(u32::MAX as u64) as u32,
                                    dec_ms: 0,
                                    queue_ms: 0,
                                    keyframe_reqs: 0,
                                },
                            );
                            (session.params, session.base_bitrate_bps)
                        };
                        {
                            let mut target = target.lock().await;
                            target.fps = params.fps.max(1);
                        }
                        // QP 越高 → 目标码率越低（平方关系，QP 28 → 1.0）。
                        let scale = (control::QP_START as f64 / params.qp.max(1) as f64).powi(2);
                        let scaled = ((base_bitrate_bps as f64) * scale)
                            .clamp(300_000.0, base_bitrate_bps.max(300_000) as f64)
                            as u32;
                        encoder.lock().await.set_bitrate_bps(scaled);
                        tracing::info!(
                            "链路跟不上编码（这一轮丢了 {dropped} 帧）：降档到 qp {} / {} fps / {} kbps",
                            params.qp,
                            params.fps,
                            scaled / 1000
                        );
                    }
                    let qp = state.lock().await.params.qp;
                    let fps = target.lock().await.fps;
                    tracing::info!(
                        "串流统计：{} 帧 / {:.1} MB / {:.0} kbps（目标 {} fps，qp {}，丢 {} 帧〔编码跟不上 {}〕，写桥堵 {} 次共 {} ms）；抓屏→编码均值 抓 {:.1}ms 转 {:.1}ms 编 {:.1}ms",
                        frames_sent,
                        bytes_sent as f64 / 1_048_576.0,
                        bytes_sent as f64 * 8.0 / 1000.0 / elapsed.max(0.001),
                        fps,
                        qp,
                        dropped,
                        dropped_encode,
                        write_blocked,
                        write_blocked_ms,
                        *stats.capture_ms.lock().expect("统计锁中毒了"),
                        *stats.convert_ms.lock().expect("统计锁中毒了"),
                        *stats.encode_ms.lock().expect("统计锁中毒了"),
                    );
                    stats_last = Instant::now();
                }
                // 心跳。
                _ = tokio::time::sleep_until((last_heartbeat + HEARTBEAT).into()) => {
                    last_heartbeat = Instant::now();
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_micros() as u64)
                        .unwrap_or(0);
                    let input = if state.lock().await.input_blocked {
                        meshlink_core::desktop::frame::InputState::Blocked
                    } else {
                        meshlink_core::desktop::frame::InputState::Ok
                    };
                    let frame = Frame {
                        kind: FrameType::Heartbeat,
                        payload: meshlink_core::desktop::frame::encode_heartbeat(ts, input),
                    };
                    writer.push_control(frame);
                }
                // **被控端统计上报**（每 2 秒一次）。
                //
                // **给主控端的会话信息面板用**：
                // 被控端的系统 / 版本 / 采集方式 / 编码器 / 实际帧率，
                // 以及**累计发了多少帧**（主控端据此算丢包率）。
                //
                // **能力位门控**：主控端没声明 `HOST_STATS` 就一个字节都不发
                // （老主控端收到新帧类型会直接拆会话）。
                _ = tokio::time::sleep_until((host_stats_last + HOST_STATS_INTERVAL).into()) => {
                    host_stats_last = Instant::now();
                    if state.lock().await.peer_caps & caps::HOST_STATS == 0 {
                        continue;
                    }
                    let (size, fps_target) = {
                        let guard = target.lock().await;
                        (guard.size, guard.fps)
                    };
                    let encoder_name = encoder.lock().await.name().to_string();
                    let payload = meshlink_core::desktop::frame::encode_host_stats(
                        &meshlink_core::desktop::frame::HostStats {
                            os: super::host_os(),
                            version: super::host_version(),
                            capture: capture_method.clone(),
                            encoder: encoder_name,
                            codec: "H.264".to_string(),
                            width: size.0,
                            height: size.1,
                            fps: fps_target,
                            bitrate_kbps: state.lock().await.base_bitrate_bps / 1000,
                            frames_sent: stats.frames_sent_total.load(Ordering::Relaxed),
                            bytes_sent: stats.bytes_sent_total.load(Ordering::Relaxed),
                            frames_dropped: stats.frames_dropped_total.load(Ordering::Relaxed),
                            capture_ms: *stats.capture_ms.lock().expect("统计锁中毒了"),
                            convert_ms: *stats.convert_ms.lock().expect("统计锁中毒了"),
                            encode_ms: *stats.encode_ms.lock().expect("统计锁中毒了"),
                        },
                    );
                    let frame = Frame {
                        kind: FrameType::HostStats,
                        payload,
                    };
                    writer.push_control(frame);
                }
            }
            // 空闲超时：对端这么久没有任何帧（含心跳）→ 会话死了。
            if last_seen.elapsed() > IDLE_TIMEOUT {
                tracing::info!("串流会话空闲超时，结束");
                return Ok(());
            }
        }
    }
}

/// 串流管线（独立任务）：**两级流水线**。
///
/// ```text
/// 抓屏线程（按节拍）──(容量 1 的通道，满了丢旧帧)──▶ 编码线程（独占编码器，阻塞线程池）
/// ```
///
/// 为什么要拆：真机统计（1080p）抓 22 ms + 转 5 ms + 编 45 ms，**串行**只有 ~14 fps；
/// 拆开后抓屏与编码并行，帧率取决于最慢的那一级（编码 ≈ 45 ms → ~20 fps）。
///
/// **屏幕静止时不编码**：DXGI 没出新帧就跳过（远程桌面大部分时间屏幕不动），
/// 不白白烧 CPU，主控端画面本来就停着。
///
/// **两级都跑在阻塞线程上**：抓屏（DXGI / GDI）与像素转换都是同步的重活，
/// 放进异步任务会占住 tokio 的 worker —— 真机上抓屏任务卡在 DXGI 取帧里就是 5 秒，
/// 整个运行时都被它拖住（安全桌面通道的读任务、心跳全都排不上队），
/// 而且 `JoinHandle::abort()` 打断不了同步调用（会话结束了它还在转）。
/// [`stop`][capture_stage] 置位后两级都会收工，本函数才返回（保证抓屏器已经释放）。
// 两级线程各拿各的共享状态（抓屏器 / 编码器 / 会话状态 / 统计 / 目标 / 格式位 / 发帧端 / 停工位），
// 参数数量就是这些状态的个数。
#[allow(clippy::too_many_arguments)]
async fn capture_loop(
    capturer: Box<dyn Capturer>,
    encoder: Arc<Mutex<Box<dyn Encoder>>>,
    state: Arc<Mutex<SessionState>>,
    stats: Arc<StageStats>,
    target: Arc<Mutex<EncodeTarget>>,
    // 当前编码器要 NV12 吗（硬编 true）—— **原子读**：
    // 编码器被替换（降级 / 改分辨率）时这一位会跟着变，
    // 抓屏那一级据此选转换格式。
    wants_nv12: Arc<AtomicBool>,
    frame_tx: mpsc::Sender<Frame>,
    cursor_tx: mpsc::Sender<CursorReport>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let (raw_tx, mut raw_rx) = mpsc::channel::<(super::OwnedYuv, u64, bool)>(1);

    // 抓屏 → 转换 这一级（专用阻塞线程）。
    let capture_handle = {
        let capture_state = state.clone();
        let capture_stats = stats.clone();
        let capture_target = target.clone();
        let capture_wants_nv12 = wants_nv12.clone();
        tokio::task::spawn_blocking(move || {
            let mut capturer = capturer;
            capture_stage(
                capturer.as_mut(),
                &capture_target,
                &capture_state,
                &capture_stats,
                &capture_wants_nv12,
                &raw_tx,
                &cursor_tx,
                &stop,
            );
            // 抓屏器在这里被丢弃 → DXGI 复制对象随即释放。
            drop(capturer);
        })
    };

    // 编码这一级（独占编码器，CPU 密集 → 阻塞线程池）。
    let encode_result = tokio::task::spawn_blocking(move || {
        // **每帧才拿一次锁**（不整会话持着）——
        // 整会话持锁会让「会话中改分辨率」的死锁（`pump` 那边要换编码器，
        // 拿不到锁就永远等下去）。
        let encoder = encoder.clone();
        // 连续报错计数 —— 到 2 次就降到软编（硬编在某些驱动上会中途挂掉；
        // 等 5 次意味着画面要黑 25 秒，没必要）。
        let mut error_streak = 0u32;
        // 降级后要强制下一个关键帧（软编重新起手要有关键帧）。
        let mut pending_force_key = false;
        loop {
            let Some((yuv, pts_us, force_key)) = raw_rx.blocking_recv() else {
                return Ok(());
            };
            let force_key = force_key || pending_force_key;
            pending_force_key = false;
            let t2 = Instant::now();
            // 拿锁 → 编码 → 放锁（**一帧一放**）。
            let mut guard = encoder.blocking_lock();
            // **格式和尺寸都要与当前编码器匹配** —— 编码器刚被换掉时这一帧可能对不上，
            // 丢掉它（下一帧就对了）。
            //
            // 尺寸这一条是硬要求：通道里还排着换之前抓的帧（容量 1，最多两帧），
            // 把它送进按新尺寸建的硬编，MFT 会按新行跨度读一块小缓冲 → 越界 →
            // Intel 的 DLL 访问冲突，整个桌面端没了（真机：切到更大的分辨率必崩）。
            let frame = yuv.as_frame();
            if guard.wants_nv12() != yuv.is_nv12()
                || guard
                    .expected_size()
                    .is_some_and(|(w, h)| (w, h) != (frame.width(), frame.height()))
            {
                tracing::debug!("帧与当前编码器对不上（格式或尺寸），丢这一帧");
                continue;
            }
            let encoded = match guard.encode(&yuv.as_frame(), pts_us, force_key) {
                Ok(encoded) => {
                    error_streak = 0;
                    encoded
                }
                Err(err) => {
                    error_streak += 1;
                    tracing::warn!("编码失败（连续 {error_streak} 次）：{err}");
                    if error_streak >= 2 {
                        // 兜底降级：硬编坏了就换软编，保证还能看。
                        tracing::warn!("编码连续失败 {error_streak} 次，降到软编");
                        let (fallback, name) = super::platform_encoder(
                            false,
                            yuv.as_frame().width(),
                            yuv.as_frame().height(),
                            30,
                            4_000_000,
                        );
                        tracing::info!("已切换到 {name}");
                        *guard = fallback;
                        // 软编要 I420 —— 抓屏那一级下一帧就跟着换格式。
                        wants_nv12.store(false, Ordering::Relaxed);
                        // 本会话不再尝试硬编（下次改分辨率按软编上限夹）。
                        state.blocking_lock().prefer_hw = false;
                        error_streak = 0;
                        pending_force_key = true;
                    }
                    continue;
                }
            };
            // **立刻放锁**：别把锁带进后面的帧组装里。
            let encoder_kind = guard.name().to_string();
            drop(guard);
            StageStats::record(&stats.encode_ms, t2.elapsed().as_secs_f32() * 1000.0);
            let Some(encoded) = encoded else {
                continue;
            };
            // **硬编不一定是 Annex-B**：厂商 MFT 可能输出 AVCC（4 字节长度前缀），
            // 前端的 `findSps` / WebCodecs 都解不了 —— 主控端会一直黑屏。
            // 首帧一验，不对就立刻换软编（OpenH264 一定是 Annex-B）。
            if encoder_kind.starts_with("hw-mft") && !looks_like_annexb(&encoded.data) {
                tracing::warn!("硬编码输出不是 Annex-B（{encoder_kind}），前端无法解码，切软编");
                let (fallback, name) = super::platform_encoder(
                    false,
                    yuv.as_frame().width(),
                    yuv.as_frame().height(),
                    30,
                    4_000_000,
                );
                tracing::info!("已切换到 {name}");
                *encoder.blocking_lock() = fallback;
                wants_nv12.store(false, Ordering::Relaxed);
                state.blocking_lock().prefer_hw = false;
                pending_force_key = true;
                continue;
            }
            if encoded.keyframe {
                let mut session = state.blocking_lock();
                session.force_key = false;
                drop(session);
            }
            // **帧序号**（主控端用它算丢包率）。
            //
            // **为什么必须有**：丢包率是主控端算的（「我应该收到哪些帧、
            // 实际收到了哪些」），而**时间戳算不出来**
            // （丢了中间一帧，时间戳照样连续）。
            let seq = {
                let mut session = state.blocking_lock();
                session.frame_seq = session.frame_seq.wrapping_add(1);
                session.frame_seq
            };
            let payload = encode_video(&meshlink_core::desktop::frame::VideoPayload {
                pts_us: encoded.pts_us,
                keyframe: encoded.keyframe,
                seq,
                data: encoded.data,
            });
            // **队列满了就丢这一帧**（不排队）—— 但**不能因此把会话掐死**。
            //
            // **为什么必须区分「满了」和「没了」**：
            // 链路慢的时候这个队列本来就该满（编码比网络快），
            // 满了就丢帧、画面掉几帧 —— 这是实时画面的正常降级。
            // 以前这里把两种情况混为一谈（`is_err()` 一律 `return`），
            // 结果慢链路上**帧一到就满 → 会话当场结束**：
            // 真机表现是「串流会话 10 秒没有收到任何帧」，
            // 而被控端那边只留下一句「抓屏任务结束了」，看着像链路断了。
            match 视频帧入队结果(&frame_tx.try_send(Frame {
                kind: FrameType::Video,
                payload,
            })) {
                入队结果::收下了 => {}
                // 满了：丢这一帧，下一帧接着来（宁可掉帧也不要卡住）。
                入队结果::满了 => {
                    stats.dropped_frames.fetch_add(1, Ordering::Relaxed);
                    stats.frames_dropped_total.fetch_add(1, Ordering::Relaxed);
                    // **单独记一笔**：这是「编码跟不上」，不是「链路堵了」。
                    stats.frames_dropped_encode.fetch_add(1, Ordering::Relaxed);
                    // **这一级丢帧不需要补关键帧**。
                    //
                    // **为什么**：这一级是**编码队列**（编好 → 交给写帧任务）。
                    // 丢在这里的帧**从来没被发出过** ⇒ 主控端压根没收到它
                    // ⇒ 主控端的参考链**是完整的**（它只是少了一帧画面）。
                    //
                    // 补 IDR 反而有害：这里丢帧往往说明「编码比链路快」
                    // （慢链路上常态），而每次丢都补一个 IDR ⇒
                    // **IDR 风暴**（IDR 是最大的包）⇒ 更堵 ⇒ 丢更多帧。
                    //
                    // **真正需要补 IDR 的是「已编码但没发出去」** ——
                    // 那是写队列丢的（见 `pump` 里的 `push_video`）。
                    continue;
                }
                // 接收端没了：会话真的结束了（pump 那边把接收端丢了）。
                入队结果::没了 => return Ok(()),
            }
        }
    })
    .await;

    // 抓屏线程必须也收工：它拿着抓屏器（DXGI 复制对象），函数返回前得确认已经放掉。
    let capture_result = capture_handle.await;
    match encode_result {
        Ok(result) => result,
        Err(err) => Err(Error::Other(format!("编码任务崩了：{err}"))),
    }?;
    match capture_result {
        Ok(()) => Ok(()),
        Err(err) => Err(Error::Other(format!("抓屏线程崩了：{err}"))),
    }
}

/// 抓屏 → 转换 这一级（**专用阻塞线程**，见 [`capture_loop`]）。
///
/// `stop` 置位后必须尽快收工：每个阻塞调用（抓屏、睡眠）前后都看一眼。
/// 抓屏调用本身打断不了（Win32 同步调用），所以最坏情况是等它这一拍抓完。
#[allow(clippy::too_many_arguments)]
fn capture_stage(
    capturer: &mut dyn Capturer,
    target: &Mutex<EncodeTarget>,
    state: &Mutex<SessionState>,
    stats: &StageStats,
    wants_nv12: &AtomicBool,
    raw_tx: &mpsc::Sender<(super::OwnedYuv, u64, bool)>,
    cursor_tx: &mpsc::Sender<CursorReport>,
    stop: &AtomicBool,
) {
    let started = Instant::now();
    // 光标独立通道开着吗（握手时定的，会话期间不变）。
    let cursor_on = state.blocking_lock().cursor_channel;
    // 光标采样器（形状编号表与待发形状都在这里）。
    let mut cursor = CursorChannel::new();
    let mut failures = 0u32;
    // 最近一帧原始画面（静止时重发用）。
    let mut last_raw: Option<RawFrame> = None;
    let mut last_sent = started - IDLE_REFRESH;
    let mut last_key = started - KEYFRAME_REFRESH;
    while !stop.load(Ordering::Acquire) {
        // **隐私屏开着就不抓屏**：真实画面一个字节都不出网。
        // （发帧那一级也拒发视频帧 —— 双保险。）
        if state.blocking_lock().privacy {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let tick = Instant::now();
        // 目标分辨率 / 帧率每帧都读（会话中可能被改过）。
        let (encode_size, fps) = {
            let guard = target.blocking_lock();
            (guard.size, guard.fps)
        };
        let interval = Duration::from_millis((1000 / fps.max(1)) as u64);
        // 静止画面只有 1 fps 时，编码器自己的 intra period 要等 60 帧（一分钟）——
        // 这里按**时间**要关键帧。
        //
        // **关键帧间隔随拥塞拉长**（卡顿的根因之一）：
        // 关键帧是码流里最大的一个包（1080p 下几百 KB）。
        // 慢链路上每 2 秒发一个 IDR 就像往窄管子里塞瓶子 ——
        // **后面的帧全被堵在后面**，表现就是「每 2 秒卡一下」。
        //
        // 拥塞时（qp 高 = 降过档）把间隔拉长，
        // 帧率优先于画面新鲜度；链路恢复后自然缩回去。
        let key_interval = {
            let qp = state.blocking_lock().params.qp;
            if qp >= control::QP_MAX {
                KEYFRAME_REFRESH_MAX
            } else if qp >= control::QP_MID {
                KEYFRAME_REFRESH * 3
            } else {
                KEYFRAME_REFRESH
            }
        };
        if last_key.elapsed() >= key_interval {
            state.blocking_lock().force_key = true;
        }
        // 抓一帧**新**画面（静止时 None）。**让 DXGI 自己等一个节拍**：
        // 它等到新帧就立刻返回，比「睡固定时间再抓」更及时。
        let t0 = Instant::now();
        let fresh = match capturer.capture_fresh(interval.as_millis() as u32) {
            Ok(fresh) => {
                failures = 0;
                fresh
            }
            Err(err) => {
                failures += 1;
                if failures <= 5 || failures.is_multiple_of(100) {
                    tracing::warn!("抓屏失败（连续 {failures} 次）：{err}");
                }
                // **不放弃会话**：锁屏 / 切换用户 / 显示器热插拔时抓屏会失效一阵子
                // （切到安全桌面后 GDI `BitBlt` 报拒绝访问），解锁后自动恢复。
                // 退避到 500ms 再试 —— 既不空转刷日志，也不结束会话。
                //
                // **不能用缓存帧兜底**：这时桌面已经切走了，重发旧画面会泄露上一屏。
                let backoff = interval
                    .mul_f32(1.0 + failures.min(30) as f32 / 10.0)
                    .min(Duration::from_millis(500));
                sleep_unless_stopped(stop, backoff);
                continue;
            }
        };
        // 抓屏调用可能阻塞很久（切到安全桌面期间 DXGI 取一次帧要 5 秒才返回）：出来先看停没停。
        if stop.load(Ordering::Acquire) {
            break;
        }
        // **光标状态**（光标独立通道）：光标单独走一条轻量通道，不进画面。
        //
        // 放在抓屏之后：抓屏会阻塞一个节拍（DXGI 等新画面），
        // 刚抓完就问一次光标 —— 更新频率正好是这一拍的节拍。
        if cursor_on {
            cursor.poll(capturer, cursor_tx);
        }
        // **会话状态在抓屏之后读**：这期间来的关键帧请求 / 换编码器通知才算数。
        let (force_frame, force_key) = {
            let mut session = state.blocking_lock();
            let force_frame = session.force_frame;
            let force_key = session.force_key;
            // 一旦把这一帧送下去，就不再需要「强制补帧」了。
            session.force_frame = false;
            (force_frame, force_key)
        };
        let idle_due = last_raw.is_some() && last_sent.elapsed() >= IDLE_REFRESH;
        let raw = match fresh {
            Some(raw) => {
                last_raw = Some(raw.clone());
                raw
            }
            None => {
                // 屏幕没动：只有「需要补帧」时才重发缓存。
                if !force_frame && !force_key && !idle_due {
                    sleep_unless_stopped(stop, interval.saturating_sub(tick.elapsed()));
                    continue;
                }
                match last_raw.clone() {
                    Some(raw) => raw,
                    None => {
                        sleep_unless_stopped(stop, interval.saturating_sub(tick.elapsed()));
                        continue;
                    }
                }
            }
        };
        StageStats::record(&stats.capture_ms, t0.elapsed().as_secs_f32() * 1000.0);
        let t1 = Instant::now();
        // **按当前编码器要的格式转换** —— 硬编 MFT 只吃 NV12，
        // 喂 I420 会直接报错（之前硬编在真实管线里就是这么坏的）。
        let yuv = if wants_nv12.load(Ordering::Relaxed) {
            super::OwnedYuv::Nv12(super::bgra_to_nv12_scaled(
                &raw.data,
                raw.width,
                raw.height,
                encode_size.0,
                encode_size.1,
            ))
        } else {
            super::OwnedYuv::I420(bgra_to_i420_scaled(
                &raw.data,
                raw.width,
                raw.height,
                encode_size.0,
                encode_size.1,
            ))
        };
        StageStats::record(&stats.convert_ms, t1.elapsed().as_secs_f32() * 1000.0);
        let pts_us = started.elapsed().as_micros() as u64;
        // 容量 1：编码跟不上就丢旧帧（不排队、不累积延迟）。
        // 发不出去 = 编码级走了（会话结束）→ 收工。
        if let Err(mpsc::error::TrySendError::Closed(_)) = raw_tx.try_send((yuv, pts_us, force_key))
        {
            break;
        }
        last_sent = Instant::now();
        if force_key {
            last_key = last_sent;
        }
        // DXGI 已经等过了一个节拍里的部分时间，只补齐剩下的。
        let elapsed = tick.elapsed();
        if elapsed < interval {
            sleep_unless_stopped(stop, interval - elapsed);
        }
    }
}

/// 码流像不像 Annex-B（有 `00 00 01` 起始码）。
///
/// 厂商 MFT 的输出格式并不保证是 Annex-B：AVCC（4 字节长度前缀）在
/// WebCodecs 上就是黑屏。首帧一验，不对就换软编。
fn looks_like_annexb(data: &[u8]) -> bool {
    data.windows(3).any(|window| window == [0, 0, 1])
}

/// 可被停工信号打断的睡眠（切成 20ms 的小片，每片之前看一眼 `stop`）。
fn sleep_unless_stopped(stop: &AtomicBool, mut remaining: Duration) {
    const SLICE: Duration = Duration::from_millis(20);
    while !remaining.is_zero() && !stop.load(Ordering::Acquire) {
        let slice = remaining.min(SLICE);
        std::thread::sleep(slice);
        remaining = remaining.saturating_sub(slice);
    }
}

/// 读 `Hello` 帧。
async fn read_hello(bridge: &mut TcpStream) -> Result<Hello> {
    let frame = read_frame(bridge).await?;
    Host::parse_hello_frame(&frame)
}

/// `pump` 阶段不再需要抓屏器（它已经 move 进抓屏任务了）—— 用一个空壳占位。
fn unreachable_capturer() -> Box<dyn Capturer> {
    struct Never;
    impl Capturer for Never {
        fn monitors(&self) -> Vec<super::MonitorInfo> {
            Vec::new()
        }
        fn capture(&mut self) -> Result<RawFrame> {
            Err(Error::Other("抓屏器已经交给抓屏任务了".to_string()))
        }
    }
    Box::new(Never)
}

#[cfg(test)]
mod tests {
    use super::super::{CursorSample, CursorShapeInfo};
    use super::*;
    use meshlink_core::desktop::negotiate::MonitorInfo;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    /// 假的抓屏器：每次都给一张固定大小的灰图。
    struct FakeCapturer {
        width: u32,
        height: u32,
    }

    impl Capturer for FakeCapturer {
        fn monitors(&self) -> Vec<MonitorInfo> {
            vec![MonitorInfo {
                id: 0,
                x: 0,
                y: 0,
                w: self.width,
                h: self.height,
            }]
        }

        fn capture(&mut self) -> Result<RawFrame> {
            Ok(RawFrame {
                width: self.width,
                height: self.height,
                data: vec![128u8; (self.width * self.height * 4) as usize],
            })
        }
    }

    /// 假的编码器：只记录被调用了几次。
    struct FakeEncoder {
        calls: Arc<AtomicUsize>,
    }

    impl Encoder for FakeEncoder {
        fn encode(
            &mut self,
            _frame: &super::super::YuvFrame<'_>,
            pts_us: u64,
            _force_key: bool,
        ) -> Result<Option<super::super::EncodedFrame>> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(Some(super::super::EncodedFrame {
                pts_us,
                keyframe: true,
                data: vec![0u8; 4],
            }))
        }

        fn set_bitrate_bps(&mut self, _bps: u32) {}
    }

    /// **光标通道默认不开** —— 老对端没声明能力位时走今天的行为。
    #[test]
    fn 光标通道默认不开() {
        let session = SessionState::default();
        assert!(!session.cursor_channel, "默认不开光标通道");
        assert!(!session.latency_probe, "默认不开延迟探测");
    }

    /// **握手记录了主控端的能力位。**
    #[test]
    fn 握手记录了主控端的能力位() {
        let hello = Hello {
            caps: caps::CURSOR_CHANNEL | caps::LATENCY_PROBE,
            ..Default::default()
        };
        let session = SessionState::from_hello(&hello);
        assert!(session.cursor_channel);
        assert!(session.latency_probe);
    }

    /// **老对端没声明能力位时光标通道是关的。**
    #[test]
    fn 老对端没声明能力位时光标通道是关的() {
        let hello = Hello {
            caps: 0,
            ..Default::default()
        };
        let session = SessionState::from_hello(&hello);
        assert!(!session.cursor_channel);
        assert!(!session.latency_probe);
    }

    /// **形状编号不能撞号。**
    ///
    /// 拿句柄的低 8 位当编号就会撞 —— 两个形状撞号，主控端就会用错图案。
    #[test]
    fn 形状编号不撞号() {
        let mut registry = ShapeRegistry::new();
        // 两个不同的形状标识（低 8 位相同）。
        let first = registry.id_for(0x34);
        let second = registry.id_for(0x134);
        assert_ne!(first, second, "不同形状不能撞编号");
        // 同一个形状要一直拿到同一个编号。
        assert_eq!(registry.id_for(0x34), first);
        assert_eq!(registry.id_for(0x134), second);
        // 编号不能是 0（0 保留给「隐藏」）。
        assert_ne!(first, 0);
        assert_ne!(second, 0);
    }

    /// 假的光标抓屏器：固定位置与形状。
    struct FakeCursorCapturer {
        x: i32,
        y: i32,
        handle: usize,
    }

    impl Capturer for FakeCursorCapturer {
        fn monitors(&self) -> Vec<MonitorInfo> {
            Vec::new()
        }

        fn capture(&mut self) -> Result<RawFrame> {
            Ok(RawFrame {
                width: 1,
                height: 1,
                data: vec![0u8; 4],
            })
        }

        fn cursor_sample(&mut self) -> Option<CursorSample> {
            Some(CursorSample {
                x: self.x,
                y: self.y,
                shape_handle: self.handle,
            })
        }

        fn cursor_shape_rgba(&mut self) -> Option<CursorShapeInfo> {
            Some(CursorShapeInfo {
                handle: self.handle,
                width: 2,
                height: 2,
                hot_x: 0,
                hot_y: 0,
                rgba: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
            })
        }
    }

    /// **光标通道：首次发形状与状态，位置不变时不重复发。**
    #[test]
    fn 光标通道首次发形状与状态_位置不变不重复发() {
        let (tx, mut rx) = mpsc::channel::<CursorReport>(8);
        let mut capturer = FakeCursorCapturer {
            x: 10,
            y: 20,
            handle: 0x34,
        };
        let mut channel = CursorChannel::new();

        channel.poll(&mut capturer, &tx);
        let first = rx.try_recv().expect("第一拍要有光标状态");
        assert!(first.visible);
        assert_eq!((first.x, first.y), (10, 20));
        let shape = first.shape.expect("第一次要带形状位图");
        assert_eq!(shape.width, 2);
        assert_eq!(shape.height, 2);

        // 位置没变 → 不重复发（保活间隔还没到）。
        channel.poll(&mut capturer, &tx);
        assert!(rx.try_recv().is_err(), "位置没变就不该重复发");
    }

    /// **形状没变就不再带位图**（真机实测发现的浪费）。
    ///
    /// 之前发完形状就把「待发形状」清空了，下一拍又当成「形状变了」，
    /// 重新取位图、重新发一遍 —— 48×48 的位图有 9 KB，每帧重发比视频还费带宽。
    #[test]
    fn 形状没变就不再带位图() {
        let (tx, mut rx) = mpsc::channel::<CursorReport>(8);
        let mut capturer = FakeCursorCapturer {
            x: 10,
            y: 20,
            handle: 0x34,
        };
        let mut channel = CursorChannel::new();

        // 第一拍：带位图。
        channel.poll(&mut capturer, &tx);
        let first = rx.try_recv().expect("第一拍要有光标状态");
        assert!(first.shape.is_some(), "第一次要带形状位图");

        // 位置变了（形状没变）→ 只带编号，不带位图。
        capturer.x = 30;
        channel.poll(&mut capturer, &tx);
        let second = rx.try_recv().expect("位置变了要有光标状态");
        assert!(second.shape.is_none(), "形状没变就不该再带位图");
        assert_eq!(second.shape_id, first.shape_id, "编号不变");

        // 形状变了 → 重新带位图（并且是新编号）。
        capturer.handle = 0x35;
        channel.poll(&mut capturer, &tx);
        let third = rx.try_recv().expect("形状变了要有光标状态");
        assert!(third.shape.is_some(), "形状变了要重新带位图");
        assert_ne!(third.shape_id, second.shape_id, "新形状要新编号");
    }

    /// **会话中换编码器不能卡死**（回归测试）。
    ///
    /// 之前编码任务在**整个会话期间**持有 `blocking_lock()`，
    /// 而 `SetDisplay` 的处理要拿同一把锁 → 画面停、心跳停、会话不结束。
    /// 改成每帧取一次锁后，换编码器只是等一帧的工夫。
    ///
    /// **断言的是「换编码器不会把管线卡住」**（换得进去、换完继续出帧），
    /// 不是「锁的持有时长」—— tokio 的 `blocking_lock()` 走 `block_on`，
    /// 在 `spawn_blocking` 线程上的排队语义比直觉复杂，
    /// 直接断言「持锁时长」并不可靠（实测旧写法也能通过）。
    /// 防住回归靠的是**每帧取锁这个实现选择** + 这条端到端断言。
    #[tokio::test]
    async fn 换编码器不会卡死() {
        let calls = Arc::new(AtomicUsize::new(0));
        let encoder: Arc<Mutex<Box<dyn Encoder>>> = Arc::new(Mutex::new(Box::new(FakeEncoder {
            calls: calls.clone(),
        })));
        let state = Arc::new(Mutex::new(SessionState {
            privacy: false,
            params: control::EncoderParams {
                qp: control::QP_START,
                fps: 30,
                keyframe_interval_ms: control::KEYFRAME_INTERVAL_MS,
                congested_streak: 0,
            },
            force_key: true,
            force_frame: true,
            input_blocked: false,
            prefer_hw: false,
            host_size: (64, 64),
            peer_caps: 0,
            last_feedback: None,
            base_bitrate_bps: 4_000_000,
            frame_seq: 0,
            pts_base_us: 0,
            cursor_channel: false,
            latency_probe: false,
        }));
        let stats = Arc::new(StageStats::default());
        let target = Arc::new(Mutex::new(EncodeTarget {
            size: (64, 64),
            fps: 30,
        }));
        let wants_nv12 = Arc::new(AtomicBool::new(false));
        let (frame_tx, mut frame_rx) = mpsc::channel::<Frame>(4);
        let (cursor_tx, _cursor_rx) = mpsc::channel::<CursorReport>(4);

        let capture = capture_loop(
            Box::new(FakeCapturer {
                width: 64,
                height: 64,
            }),
            encoder.clone(),
            state,
            stats,
            target,
            wants_nv12,
            frame_tx,
            cursor_tx,
            Arc::new(AtomicBool::new(false)),
        );
        tokio::spawn(capture);

        // 第一帧要出来（证明管线在跑）。
        let first = tokio::time::timeout(std::time::Duration::from_secs(5), frame_rx.recv()).await;
        assert!(first.is_ok(), "管线没出帧");

        // **换编码器**（模拟 `SetDisplay` 里做的事）—— 以前这里会死锁。
        //
        // **必须带超时**：旧写法下编码任务**整会话**持有锁，
        // 这里的 `lock().await` 会永远挂着（测试本身也会挂住，
        // 而不是「失败」—— 所以要用超时把它变成一个明确的失败）。
        let swapped = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let mut guard = encoder.lock().await;
            *guard = Box::new(FakeEncoder {
                calls: calls.clone(),
            });
        })
        .await;
        assert!(
            swapped.is_ok(),
            "换编码器拿不到锁（编码任务整会话持锁 → 死锁）"
        );

        // 换完之后管线要继续出帧。
        let second = tokio::time::timeout(std::time::Duration::from_secs(5), frame_rx.recv()).await;
        assert!(second.is_ok(), "换编码器之后管线卡死了（这就是原来的死锁）");
        assert!(calls.load(std::sync::atomic::Ordering::Relaxed) >= 2);
    }

    /// 行为可控的假抓屏器：每次抓屏可以很慢、可以一直报错。
    struct ScriptedCapturer {
        /// 每次抓屏耗时（毫秒）。
        delay_ms: u64,
        /// 是否总是报错（模拟切到安全桌面后 GDI `BitBlt` 拒绝访问）。
        fail: bool,
        /// 被调用的次数。
        calls: Arc<AtomicUsize>,
    }

    impl Capturer for ScriptedCapturer {
        fn monitors(&self) -> Vec<MonitorInfo> {
            vec![MonitorInfo {
                id: 0,
                x: 0,
                y: 0,
                w: 64,
                h: 64,
            }]
        }

        fn capture(&mut self) -> Result<RawFrame> {
            Ok(RawFrame {
                width: 64,
                height: 64,
                data: vec![128u8; 64 * 64 * 4],
            })
        }

        fn capture_fresh(&mut self, _timeout_ms: u32) -> Result<Option<RawFrame>> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(self.delay_ms));
            if self.fail {
                return Err(Error::Other(
                    "GDI BitBlt 失败：拒绝访问。 (0x80070005)".to_string(),
                ));
            }
            // 画面没变（模拟锁屏：静止的桌面没有新帧）。
            Ok(None)
        }
    }

    /// 管线要的一组共享状态（编码器用假的）。
    struct Parts {
        encoder: Arc<Mutex<Box<dyn Encoder>>>,
        state: Arc<Mutex<SessionState>>,
        stats: Arc<StageStats>,
        target: Arc<Mutex<EncodeTarget>>,
        wants_nv12: Arc<AtomicBool>,
        frame_tx: mpsc::Sender<Frame>,
        /// 假编码器被调用的次数（断言「出帧了没有」）。
        calls: Arc<AtomicUsize>,
        // 接收端只要**活着**就行（它一被丢掉，编码级就会当「会话结束」先收工），不读。
        #[allow(dead_code)]
        frame_rx: mpsc::Receiver<Frame>,
        cursor_tx: mpsc::Sender<CursorReport>,
    }

    fn pipeline_parts() -> Parts {
        let calls = Arc::new(AtomicUsize::new(0));
        let encoder: Arc<Mutex<Box<dyn Encoder>>> = Arc::new(Mutex::new(Box::new(FakeEncoder {
            calls: calls.clone(),
        })));
        let state = Arc::new(Mutex::new(SessionState {
            privacy: false,
            params: control::EncoderParams {
                qp: control::QP_START,
                fps: 30,
                keyframe_interval_ms: control::KEYFRAME_INTERVAL_MS,
                congested_streak: 0,
            },
            force_key: true,
            force_frame: true,
            input_blocked: false,
            prefer_hw: false,
            host_size: (64, 64),
            peer_caps: 0,
            last_feedback: None,
            base_bitrate_bps: 4_000_000,
            frame_seq: 0,
            pts_base_us: 0,
            cursor_channel: false,
            latency_probe: false,
        }));
        let target = Arc::new(Mutex::new(EncodeTarget {
            size: (64, 64),
            fps: 30,
        }));
        let (frame_tx, frame_rx) = mpsc::channel::<Frame>(4);
        // 光标通道在这几个测试里是关的（`cursor_channel` 为 false），
        // 接收端留着只是为了不提前关掉通道。
        let (cursor_tx, _cursor_rx) = mpsc::channel::<CursorReport>(4);
        Parts {
            encoder,
            state,
            stats: Arc::new(StageStats::default()),
            target,
            wants_nv12: Arc::new(AtomicBool::new(false)),
            frame_tx,
            cursor_tx,
            calls,
            frame_rx,
        }
    }

    /// **回归：会话结束后抓屏线程必须收工**（抓屏调用很慢也一样）。
    ///
    /// 真机上抓屏跑在异步任务里、卡在 DXGI 取帧（5 秒）里，`abort()` 打断不了 →
    /// 会话结束了它还在转：占着 DXGI 复制对象（下一个会话建不出来）、拖住整个运行时、
    /// 30 分钟刷了 15 GB 日志。
    #[tokio::test]
    async fn 抓屏线程收到停工信号后必须收工() {
        // 接收端 `frame_rx` 留在 `parts` 里活着：它一被丢掉，编码级就会当「会话结束」先收工。
        let parts = pipeline_parts();
        let Parts {
            encoder,
            state,
            stats,
            target,
            wants_nv12,
            frame_tx,
            cursor_tx,
            ..
        } = parts;
        let stop = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let pipeline = capture_loop(
            Box::new(ScriptedCapturer {
                delay_ms: 150,
                fail: false,
                calls: calls.clone(),
            }),
            encoder,
            state,
            stats,
            target,
            wants_nv12,
            frame_tx,
            cursor_tx,
            stop.clone(),
        );
        let task = tokio::spawn(pipeline);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(calls.load(Ordering::Relaxed) >= 1, "抓屏线程应该已经在跑");

        // 会话结束：置停工位。
        stop.store(true, Ordering::Release);
        let done = tokio::time::timeout(Duration::from_secs(2), task).await;
        assert!(
            matches!(&done, Ok(Ok(Ok(())))),
            "停工后管线必须在一拍内收工（实际：{done:?}）"
        );

        // 收工之后就不能再碰抓屏器了（抓屏器已随之丢弃）。
        let after = calls.load(Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(calls.load(Ordering::Relaxed), after, "收工后还在抓屏");
    }

    /// 假的抓屏器：**只给一帧新画面**，之后一直报「没变」。
    ///
    /// 模拟真机上的静止桌面：DXGI 后续 `AcquireNextFrame` 一直 `WAIT_TIMEOUT`。
    struct OneFrameCapturer {
        /// 已经给过一帧了。
        sent: bool,
    }

    impl Capturer for OneFrameCapturer {
        fn monitors(&self) -> Vec<MonitorInfo> {
            vec![MonitorInfo {
                id: 0,
                x: 0,
                y: 0,
                w: 64,
                h: 64,
            }]
        }

        fn capture(&mut self) -> Result<RawFrame> {
            Ok(RawFrame {
                width: 64,
                height: 64,
                data: vec![128u8; 64 * 64 * 4],
            })
        }

        fn capture_fresh(&mut self, _timeout_ms: u32) -> Result<Option<RawFrame>> {
            if self.sent {
                Ok(None)
            } else {
                self.sent = true;
                self.capture().map(Some)
            }
        }
    }

    /// **回归：屏幕静止时，会话开始 / 换编码器 / 要关键帧之后也必须出帧**。
    ///
    /// DXGI 只在有新画面时给帧。以前「没新帧就 continue」：
    /// 窗口自适应换编码器时恰好屏幕没动 → 那一帧被占位编码器丢掉，
    /// 新编码器**永远等不到下一帧** —— 主控端黑屏，直到被控端有人动鼠标。
    #[tokio::test]
    async fn 静止画面也能按需补帧而不是永远黑屏() {
        let Parts {
            encoder,
            state,
            stats,
            target,
            wants_nv12,
            frame_tx,
            cursor_tx,
            calls,
            // **接收端要活着**：它一被丢掉，编码级就会当「会话结束」收工。
            frame_rx,
            ..
        } = pipeline_parts();
        let _frame_rx = frame_rx;
        let stop = Arc::new(AtomicBool::new(false));
        let pipeline = capture_loop(
            Box::new(OneFrameCapturer { sent: false }),
            encoder,
            state.clone(),
            stats,
            target,
            wants_nv12,
            frame_tx,
            cursor_tx,
            stop.clone(),
        );
        let task = tokio::spawn(pipeline);
        // 等第一帧（新画面）被编码。
        tokio::time::sleep(Duration::from_millis(200)).await;
        let after_first = calls.load(Ordering::Relaxed);
        assert!(after_first >= 1, "第一帧应该被编码（实际 {after_first}）");

        // 模拟「换编码器 / 主控端要关键帧」：之后抓屏器永远报「没变」。
        state.lock().await.force_frame = true;
        state.lock().await.force_key = true;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let after_forced = calls.load(Ordering::Relaxed);
        assert!(
            after_forced > after_first,
            "没有新画面时也要补一帧（{after_first} → {after_forced}）"
        );

        stop.store(true, Ordering::Release);
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
    }

    /// **回归：抓屏持续失败时按退避重试，不空转**。
    ///
    /// 切到安全桌面后 GDI `BitBlt` 立刻报拒绝访问 —— 没有退避的话一毫秒能转几百圈、
    /// 刷满整块磁盘。
    #[tokio::test]
    async fn 抓屏持续失败时按退避重试而不是空转() {
        // 接收端 `frame_rx` 留在 `parts` 里活着：它一被丢掉，编码级就会当「会话结束」先收工。
        let parts = pipeline_parts();
        let Parts {
            encoder,
            state,
            stats,
            target,
            wants_nv12,
            frame_tx,
            cursor_tx,
            ..
        } = parts;
        let stop = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let pipeline = capture_loop(
            Box::new(ScriptedCapturer {
                delay_ms: 0,
                fail: true,
                calls: calls.clone(),
            }),
            encoder,
            state,
            stats,
            target,
            wants_nv12,
            frame_tx,
            cursor_tx,
            stop.clone(),
        );
        let task = tokio::spawn(pipeline);
        tokio::time::sleep(Duration::from_millis(600)).await;
        stop.store(true, Ordering::Release);
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;

        // 退避从一拍（33ms）逐步加到 500ms：600ms 里最多十来次（空转的话是成千上万次）。
        let times = calls.load(Ordering::Relaxed);
        assert!(times <= 14, "抓屏失败后没有退避（600ms 里抓了 {times} 次）");
    }

    /// **队列满了不能掐死会话**（2026-12-01 跨公网实测踩出来的坑）。
    ///
    /// 慢链路上编码比网络快 → 视频队列本来就该满 → 满了就丢帧（实时画面的正常降级）。
    /// 以前这里把「满了」和「没了」混为一谈 → **会话当场结束**，
    /// 真机表现是「串流会话 10 秒没有收到任何帧」，
    /// 而被控端那边只留下一句「抓屏任务结束了」，看着像链路断了。
    #[test]
    fn 队列满了只丢帧不结束会话() {
        let (tx, rx) = mpsc::channel::<Frame>(1);
        let frame = || Frame {
            kind: FrameType::Video,
            payload: vec![0u8; 8],
        };
        // 塞满队列。
        assert_eq!(视频帧入队结果(&tx.try_send(frame())), 入队结果::收下了);
        // 再塞就满了 —— 必须判成「满了」（丢帧），不是「没了」（结束会话）。
        assert_eq!(视频帧入队结果(&tx.try_send(frame())), 入队结果::满了);
        // 接收端没了 —— 才是「没了」。
        drop(rx);
        assert_eq!(视频帧入队结果(&tx.try_send(frame())), 入队结果::没了);
    }
}
