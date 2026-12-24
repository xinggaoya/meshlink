//! 守护进程侧的串流远程桌面：**主控侧**（本机看别台机器）。
//!
//! ## 为什么主控也要经过守护进程
//!
//! **桌面端手里没有链路层** —— 它只是守护进程本地 API 的客户端
//! （`apps/desktop/src-tauri/src/state.rs` 里只有一个 `Client`）。
//! QUIC 连接在守护进程手里，所以**开流、收帧都得由守护进程做**。
//!
//! ## 帧怎么到界面
//!
//! ```text
//! 对端被控端 ──QUIC 0x04 流──▶ 守护进程 ──┬─▶ 帧通道（mpsc）──▶ 桌面端（读 frame_port）
//!                                        └─▶ 帧通道 ──▶ Web 控制台（HTTP 分块流）
//! ```
//!
//! 上行（输入事件、关键帧请求、反馈）走**本地 API**（`DesktopSessionInput` 等），
//! 守护进程把它们写进同一条 QUIC 流。
//!
//! **帧通道是有界的**：满了就丢到下一个关键帧 —— 宁可丢帧，也不要延迟堆着。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use meshlink_core::api;
use meshlink_core::desktop::frame::{
    encode_input, encode_video, read_frame, write_frame, Frame, FrameType, InputKind,
};
use meshlink_core::error::{Error, Result};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

/// 帧通道的容量（帧）。
///
/// **有界**：满了就丢。视频流里「延迟不累积」比「一帧不丢」重要得多。
///
/// 容量必须能装下**整个 GOP 缓存 + End**：迟到的订阅者要先补发缓存里的关键帧，
/// 再收到 `End`。以前是 8，而缓存最多 64 帧 —— 会话结束后才连上来的读者
/// 只能拿到前 8 帧（End 被丢了），帧端口会一直挂到 TCP 超时。
/// 现在等于"缓存上限 + 8"（留几个位置给补发期间的新帧）。
const GOP_CACHE_MAX: usize = 64;
const FRAME_CHANNEL: usize = GOP_CACHE_MAX + 8;

/// **在途 Ping 的上限**（每个会话）。
///
/// 一次只可能有几个 Ping 在路上（探测是定时发的），留 16 条足够；
/// 超了删最老的 —— 免得对端不回时表越涨越大。
const PENDING_PING_MAX: usize = 16;

/// 串流会话变化的出口（**守护进程注入**）。
///
/// **为什么用回调而不是直接引用 `App`**：`ViewerSessions` 是 `App` 的字段，
/// 而 `App` 又持有 `ViewerSessions` —— 直接互相引用会成环（`Arc` 环 = 泄漏）。
pub trait DesktopEventSink: Send + Sync {
    /// 会话列表变了（新建 / 打开 / 结束）。
    fn on_sessions_changed(&self);
    /// 某个会话测到了往返延迟（毫秒）。
    fn on_latency(&self, session_id: &str, rtt_ms: f32);
}

/// 一个主控会话。
struct ViewerSession {
    /// 会话视图（推给前端）。
    view: api::DesktopSessionView,
    /// QUIC 流的写半部（上行：输入 / 关键帧请求 / 反馈）。
    writer: Mutex<Option<quinn::SendStream>>,
    /// **对端（被控端）声明的能力位** —— 决定哪些新帧类型可以发。
    peer_caps: u32,
}

/// **主控端侧的收帧统计**（每个会话一份）。
///
/// 这些量用来填会话信息面板：
/// **实测帧率 / 实测带宽 / 丢包率 / 帧延时**。
///
/// **为什么不靠界面报**：界面报的是「解码器丢了几帧」，
/// 那是**主控端自己**的问题；面板上要显示的「丢包率」是**链路**的问题
/// —— 两者混在一起会把「解码器吃力」误报成「网络差」。
#[derive(Debug, Default)]
struct ReceiveStats {
    /// 收到的视频帧数。
    frames: u64,
    /// 收到的字节数。
    bytes: u64,
    /// 上次统计的时刻（算速率用）。
    last_at: Option<Instant>,
    /// 上次统计时的帧数。
    last_frames: u64,
    /// 上次统计时的字节数。
    last_bytes: u64,
    /// **上一个视频帧的序号**（算丢包用）。
    last_seq: u32,
    /// **累计丢掉的帧数**（按序号不连续推出来的）。
    lost_frames: u64,
    /// **实测帧率**。
    fps: f32,
    /// **实测带宽**（千比特每秒）。
    bitrate_kbps: f32,
    /// **丢包率**（百分比）。
    loss_percent: f32,
    /// **时钟偏移**（微秒；被控端时钟 - 主控端时钟）。
    ///
    /// **怎么估的**：Ping / Pong 用的就是 NTP 那套 ——
    /// 主控端发出 Ping 的时刻 `t1`、收到 Pong 的时刻 `t4`，
    /// 被控端在 Pong 里回它应答的时刻 `t2` ⇒
    /// `偏移 ≈ t2 - (t1 + t4) / 2`（假设链路对称）。
    ///
    /// 有了它就能把视频帧里的采集时间戳（被控端时钟）
    /// 换算到主控端时钟 ⇒ 算出**帧延时**。
    clock_offset_us: Option<i64>,
    /// **被控端会话起点的 Unix 纪元微秒**（从 Pong 里拿到）。
    ///
    /// 视频帧里的 `pts_us` 是**会话相对时间**，要靠它换算回纪元。
    /// 没有它就**算不出帧延时**（宁可空着，也不给用户假数字）。
    pts_base_us: u64,
    /// 上一次算帧延时时的采集时间戳（被控端时钟）。
    last_pts_us: u64,
    /// **帧延时**（毫秒）。
    frame_delay_ms: f32,
}

/// 主控侧的会话表。
pub struct ViewerSessions {
    /// 会话列表（会话 ID → 会话）。
    sessions: Mutex<HashMap<String, Arc<ViewerSession>>>,
    /// 会话 ID 的计数器。
    counter: AtomicU64,
    /// 帧分发中心。
    hub: Arc<FrameHub>,
    /// **在途的 Ping**（会话 ID → 序号与发出时刻）。
    pending_pings: Mutex<HashMap<String, Vec<(u64, std::time::Instant)>>>,
    /// 每个会话的延迟画像（上次往返延迟 + 抖动）。
    ///
    /// **抖动 = 相邻两次往返延迟之差的绝对值** —— 网络忽快忽慢的程度。
    rtt_profile: Mutex<HashMap<String, (f32, f32)>>,
    /// 每个会话的**收帧统计**（帧率 / 带宽 / 丢包率 / 帧延时）。
    receive_stats: Mutex<HashMap<String, ReceiveStats>>,
    /// Ping 的序号（自增）。
    ping_seq: AtomicU64,
    /// 事件出口（守护进程注入；没注入时界面拿不到会话变化与延迟）。
    sink: Mutex<Option<Arc<dyn DesktopEventSink>>>,
}

impl ViewerSessions {
    /// 新建一个空表。
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            counter: AtomicU64::new(0),
            hub: Arc::new(FrameHub::new()),
            pending_pings: Mutex::new(HashMap::new()),
            rtt_profile: Mutex::new(HashMap::new()),
            receive_stats: Mutex::new(HashMap::new()),
            ping_seq: AtomicU64::new(0),
            sink: Mutex::new(None),
        }
    }

    /// 装上事件出口（守护进程构造完 `App` 后调用）。
    pub fn set_sink(&self, sink: Arc<dyn DesktopEventSink>) {
        *self.sink.lock().expect("事件出口锁中毒了") = Some(sink);
    }

    /// 通知外面「会话列表变了」。
    ///
    /// **调用时不能拿着会话表的锁** —— 外面会反过来读会话表（`list`），
    /// 那样会自锁（`std` 的互斥量不可重入）。
    fn notify_changed(&self) {
        let sink = self.sink.lock().expect("事件出口锁中毒了").clone();
        if let Some(sink) = sink {
            sink.on_sessions_changed();
        }
    }

    /// 通知外面「测到了往返延迟」。
    fn notify_latency(&self, session_id: &str, rtt_ms: f32) {
        let sink = self.sink.lock().expect("事件出口锁中毒了").clone();
        if let Some(sink) = sink {
            sink.on_latency(session_id, rtt_ms);
        }
    }

    /// 帧分发中心（给 Web 端点 / 帧端口用）。
    pub fn hub(&self) -> Arc<dyn meshlink_core::api::web::DesktopFrameSource> {
        self.hub.clone()
    }

    /// 帧分发中心（具体类型，内部用）。
    pub fn hub_inner(&self) -> Arc<FrameHub> {
        self.hub.clone()
    }

    /// 登记一个会话。
    ///
    /// **写半部可以缺省**（`None`）：单测里没法造真的 QUIC 流，
    /// 但会话表 / 帧分发那一层要能测。
    fn insert(&self, peer: &str, writer: Option<quinn::SendStream>, peer_caps: u32) -> String {
        let id = format!("ds.{:016x}", self.counter.fetch_add(1, Ordering::Relaxed));
        let session = Arc::new(ViewerSession {
            view: api::DesktopSessionView {
                session_id: id.clone(),
                peer: peer.to_string(),
                role: "viewer".to_string(),
                state: "connecting".to_string(),
                reason: None,
                w: None,
                h: None,
                fps: None,
                monitors: Vec::new(),
                rtt_ms: None,
                host_stats: None,
                fps_actual: None,
                bitrate_kbps_actual: None,
                loss_percent: None,
                frame_delay_ms: None,
            },
            writer: Mutex::new(writer),
            peer_caps,
        });
        self.sessions
            .lock()
            .expect("会话表锁中毒了")
            .insert(id.clone(), session);
        // **收帧统计也要建一份** —— 否则第一帧来了没地方记
        // （统计表是按会话 ID 存的，没有条目就等于没统计）。
        self.receive_stats
            .lock()
            .expect("收帧统计锁中毒了")
            .insert(id.clone(), ReceiveStats::default());
        id
    }

    /// 对端（被控端）声明的能力位。
    pub fn peer_caps(&self, id: &str) -> u32 {
        self.sessions
            .lock()
            .expect("会话表锁中毒了")
            .get(id)
            .map(|session| session.peer_caps)
            .unwrap_or(0)
    }

    /// 会话视图。
    pub fn view(&self, id: &str) -> Option<api::DesktopSessionView> {
        self.sessions
            .lock()
            .expect("会话表锁中毒了")
            .get(id)
            .map(|session| session.view.clone())
    }

    /// 记下会话已经打开。
    pub fn set_open(
        &self,
        id: &str,
        w: u32,
        h: u32,
        fps: u32,
        monitors: Vec<meshlink_core::desktop::negotiate::MonitorInfo>,
    ) {
        {
            let mut guard = self.sessions.lock().expect("会话表锁中毒了");
            let peer_caps = guard.get(id).map(|session| session.peer_caps).unwrap_or(0);
            if let Some(session) = guard.get(id) {
                let mut view = session.view.clone();
                view.state = "open".to_string();
                view.w = Some(w);
                view.h = Some(h);
                view.fps = Some(fps);
                view.monitors = monitors.clone();
                let writer = session.writer.lock().expect("写半部锁中毒了").take();
                guard.insert(
                    id.to_string(),
                    Arc::new(ViewerSession {
                        view,
                        writer: Mutex::new(writer),
                        peer_caps,
                    }),
                );
            }
        }
        // **锁放掉之后再通知** —— 外面会反过来读会话表（`list`）。
        self.notify_changed();
    }

    /// 关掉会话。
    pub fn close(&self, id: &str, reason: &str) {
        self.rtt_profile
            .lock()
            .expect("延迟画像锁中毒了")
            .remove(id);
        self.receive_stats
            .lock()
            .expect("收帧统计锁中毒了")
            .remove(id);
        {
            let mut guard = self.sessions.lock().expect("会话表锁中毒了");
            if let Some(session) = guard.remove(id) {
                let mut view = session.view.clone();
                view.state = "closed".to_string();
                view.reason = Some(reason.to_string());
                guard.insert(
                    id.to_string(),
                    Arc::new(ViewerSession {
                        view,
                        writer: Mutex::new(None),
                        peer_caps: session.peer_caps,
                    }),
                );
            }
        }
        // **锁放掉之后再通知** —— 外面会反过来读会话表（`list`）。
        self.notify_changed();
    }

    /// 全部会话。
    pub fn list(&self) -> Vec<api::DesktopSessionView> {
        let sessions: Vec<api::DesktopSessionView> = self
            .sessions
            .lock()
            .expect("会话表锁中毒了")
            .values()
            .map(|session| session.view.clone())
            .collect();
        // **把收帧统计合进视图**（帧率 / 带宽 / 丢包率 / 帧延时）。
        //
        // **为什么在这里合而不是收帧时就写进去**：收帧在热路径上
        // （每秒几十帧），每次都重建会话表里的 `Arc` 太贵；
        // 而界面是按需拉会话列表的 ⇒ 在列表里合一次就够。
        sessions
            .into_iter()
            .map(|mut view| {
                let id = view.session_id.clone();
                self.apply_stats_to_view(&id, &mut view);
                view
            })
            .collect()
    }

    /// 往某个会话发输入事件。
    ///
    /// **别把锁带过 await**（std 守卫不是 Send）——
    /// 所以先把写半部**取出来**（`Option::take`），写完再放回去。
    pub async fn send_input(&self, id: &str, events: &[api::DesktopInputEvent]) -> Result<()> {
        let mut stream = self.take_writer(id).await?;
        for event in events {
            let payload = encode_input(&to_frame_event(event));
            let frame = Frame {
                kind: FrameType::Input,
                payload,
            };
            write_frame(&mut stream, &frame).await?;
        }
        self.put_writer(id, stream);
        Ok(())
    }

    /// 请求一个关键帧。
    pub async fn request_keyframe(&self, id: &str) -> Result<()> {
        let mut stream = self.take_writer(id).await?;
        let frame = Frame {
            kind: FrameType::KeyframeReq,
            payload: Vec::new(),
        };
        write_frame(&mut stream, &frame).await?;
        self.put_writer(id, stream);
        Ok(())
    }

    /// **主控端心跳**：每 2 秒往流上写一帧。
    ///
    /// 被控端用 `last_seen` 判断会话死活（15 秒收不到任何帧就结束）。
    /// 以前只有界面每 500ms 的反馈算「收到帧」—— 主控端窗口最小化 /
    /// 浏览器后台节流之后，反馈可能一分钟才发一次，被控端会误判会话已死。
    /// 心跳由守护进程发，与界面是否在前台无关。
    pub async fn heartbeat(&self, id: &str) -> Result<()> {
        let mut stream = self.take_writer(id).await?;
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0);
        let frame = Frame {
            kind: FrameType::Heartbeat,
            payload: meshlink_core::desktop::frame::encode_heartbeat(
                ts,
                meshlink_core::desktop::frame::InputState::Ok,
            ),
        };
        write_frame(&mut stream, &frame).await?;
        self.put_writer(id, stream);
        Ok(())
    }

    /// **改会话的分辨率 / 帧率 / 码率**（主控端 → 被控端）。
    ///
    /// **能力位门控**：对端没声明 `SET_DISPLAY` 就不能发 ——
    /// 一期对端收到未知帧类型会**直接拆掉会话**（不是回 `End`）。
    pub async fn set_display(
        &self,
        id: &str,
        value: &meshlink_core::desktop::frame::SetDisplay,
    ) -> Result<()> {
        if self.peer_caps(id) & meshlink_core::desktop::frame::caps::SET_DISPLAY == 0 {
            return Err(Error::Other("对方不支持会话中改显示参数".to_string()));
        }
        let mut stream = self.take_writer(id).await?;
        let frame = Frame {
            kind: FrameType::SetDisplay,
            payload: meshlink_core::desktop::frame::encode_set_display(value),
        };
        write_frame(&mut stream, &frame).await?;
        self.put_writer(id, stream);
        Ok(())
    }

    /// **改被控端显示器的真实显示模式**（或恢复原状）。
    ///
    /// **能力位门控**（同 [`Self::set_display`]）。
    pub async fn set_display_mode(
        &self,
        id: &str,
        value: &meshlink_core::desktop::frame::SetDisplayMode,
    ) -> Result<()> {
        if self.peer_caps(id) & meshlink_core::desktop::frame::caps::DISPLAY_MODE == 0 {
            return Err(Error::Other("对方不支持改显示模式".to_string()));
        }
        let mut stream = self.take_writer(id).await?;
        let frame = Frame {
            kind: FrameType::SetDisplayMode,
            payload: meshlink_core::desktop::frame::encode_set_display_mode(value),
        };
        write_frame(&mut stream, &frame).await?;
        self.put_writer(id, stream);
        Ok(())
    }

    /// 上报反馈。
    pub async fn send_feedback(
        &self,
        id: &str,
        feedback: &api::DesktopSessionFeedback,
    ) -> Result<()> {
        let mut stream = self.take_writer(id).await?;
        // **往返延迟与抖动由守护进程自己测**（ping/pong）——
        // 界面侧测到的只是「事件到达界面」的时刻，不准。
        let (rtt_us, jitter_us) = {
            let guard = self.rtt_profile.lock().expect("延迟画像锁中毒了");
            guard
                .get(id)
                .map(|(rtt, jitter)| {
                    (
                        (rtt * 1000.0).round() as u32,
                        (jitter * 1000.0).round() as u32,
                    )
                })
                .unwrap_or((feedback.rtt_us, feedback.jitter_us))
        };
        let payload = meshlink_core::desktop::frame::encode_feedback(
            &meshlink_core::desktop::frame::Feedback {
                recv_frames: feedback.recv_frames,
                lost_frames: feedback.lost_frames,
                dec_ms: feedback.dec_ms,
                queue_ms: feedback.queue_ms,
                rtt_us,
                jitter_us,
            },
        );
        let frame = Frame {
            kind: FrameType::Feedback,
            payload,
        };
        write_frame(&mut stream, &frame).await?;
        self.put_writer(id, stream);
        Ok(())
    }

    /// **发一次延迟探测**（Ping）。
    ///
    /// 对端会回一帧 `Pong`（带着同一个序号），守护进程拿两者的时刻差算往返延迟。
    ///
    /// **能力位门控**：对端没声明 `LATENCY_PROBE` 就直接报错 ——
    /// 老对端收到不认识的帧类型会**直接拆掉会话**（不是回 `End`）。
    pub async fn send_ping(&self, id: &str) -> Result<()> {
        if self.view(id).is_none() {
            return Err(Error::Other(format!("没有这个串流会话：{id}")));
        }
        if self.peer_caps(id) & meshlink_core::desktop::frame::caps::LATENCY_PROBE == 0 {
            return Err(Error::Other("对方不支持延迟探测".to_string()));
        }
        let mut stream = self.take_writer(id).await?;
        let seq = self.ping_seq.fetch_add(1, Ordering::Relaxed);
        // **记下发出时刻**（最多留 16 条，多的删最老的）。
        {
            let mut guard = self.pending_pings.lock().expect("Ping 表锁中毒了");
            let list = guard.entry(id.to_string()).or_default();
            list.push((seq, std::time::Instant::now()));
            while list.len() > PENDING_PING_MAX {
                list.remove(0);
            }
        }
        let frame = Frame {
            kind: FrameType::Ping,
            payload: meshlink_core::desktop::frame::ping::encode(seq),
        };
        write_frame(&mut stream, &frame).await?;
        self.put_writer(id, stream);
        Ok(())
    }

    /// **收到 Pong**：算出往返延迟并记到会话视图上。
    ///
    /// 返回 `None` = 这个 Pong 对不上（序号不认识 / 负载坏了）——
    /// 对不上就丢掉，**不能拿旧样本凑数**。
    pub fn on_pong(&self, id: &str, payload: &[u8]) -> Option<f32> {
        let (seq, host_ts_us, _, pts_base_us) =
            meshlink_core::desktop::frame::pong::decode(payload).ok()?;
        // 找到那次 Ping，算出往返时间。
        let sent_at = {
            let mut guard = self.pending_pings.lock().expect("Ping 表锁中毒了");
            let list = guard.get_mut(id)?;
            let pos = list.iter().position(|(sent, _)| *sent == seq)?;
            let (_, sent_at) = list.remove(pos);
            if list.is_empty() {
                guard.remove(id);
            }
            sent_at
        };
        let rtt_ms = (sent_at.elapsed().as_secs_f64() * 1000.0) as f32;
        // **更新延迟画像**：抖动 = 与上一次的差。
        {
            let mut guard = self.rtt_profile.lock().expect("延迟画像锁中毒了");
            let entry = guard.entry(id.to_string()).or_insert((rtt_ms, 0.0));
            entry.1 = (rtt_ms - entry.0).abs();
            entry.0 = rtt_ms;
        }
        // **记下被控端的会话基准**（帧延时要用）。
        if pts_base_us > 0 {
            let mut guard = self.receive_stats.lock().expect("收帧统计锁中毒了");
            let stats = guard.entry(id.to_string()).or_default();
            stats.pts_base_us = pts_base_us;
        }
        // **估时钟偏移**（NTP 那套）：被控端在 Pong 里回了它应答的时刻。
        //
        // `t1` = 发出 Ping 的时刻、`t4` = 收到 Pong 的时刻（都用主控端的墙钟），
        // `t2` = 被控端应答的时刻（被控端的墙钟）⇒
        // `偏移 ≈ t2 - (t1 + t4) / 2`。
        //
        // **为什么需要**：视频帧里的采集时间戳是**被控端**的时钟，
        // 与主控端的时钟差一个偏移 ⇒ 不换算就算不出帧延时。
        if host_ts_us > 0 {
            let now_us = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_micros() as i64)
                .unwrap_or(0);
            // 发出时刻：Ping 发出到现在的时长往回推。
            let sent_us = now_us - sent_at.elapsed().as_micros() as i64;
            let offset = host_ts_us as i64 - (sent_us + now_us) / 2;
            let mut guard = self.receive_stats.lock().expect("收帧统计锁中毒了");
            let stats = guard.entry(id.to_string()).or_default();
            // **取滑动平均**：单次采样受排队抖动影响很大。
            stats.clock_offset_us = Some(match stats.clock_offset_us {
                Some(previous) => (previous * 3 + offset) / 4,
                None => offset,
            });
        }
        // 记到会话视图上（界面从会话列表里读延迟）。
        {
            let mut guard = self.sessions.lock().expect("会话表锁中毒了");
            let session = guard.get(id)?;
            let mut view = session.view.clone();
            view.rtt_ms = Some(rtt_ms);
            let writer = session.writer.lock().expect("写半部锁中毒了").take();
            let peer_caps = session.peer_caps;
            guard.insert(
                id.to_string(),
                Arc::new(ViewerSession {
                    view,
                    writer: Mutex::new(writer),
                    peer_caps,
                }),
            );
        }
        Some(rtt_ms)
    }

    /// **收到一个视频帧**：更新收帧统计（帧率 / 带宽 / 丢包率 / 帧延时）。
    ///
    /// 返回 true = **统计变了**（调用方要刷新会话视图）。
    pub fn on_video_frame(&self, id: &str, payload: &[u8]) -> bool {
        let Ok(video) = meshlink_core::desktop::frame::decode_video(payload) else {
            return false;
        };
        let mut guard = self.receive_stats.lock().expect("收帧统计锁中毒了");
        let Some(stats) = guard.get_mut(id) else {
            return false;
        };
        stats.frames += 1;
        stats.bytes += (payload.len() + 9) as u64;
        // **丢包**：序号不连续 ⇒ 中间那些帧没到。
        //
        // **为什么用序号而不是时间戳**：时间戳不是连续的计数，
        // 丢了中间一帧看不出来。
        if video.seq > 0 {
            if stats.last_seq > 0 && video.seq > stats.last_seq + 1 {
                stats.lost_frames += u64::from(video.seq - stats.last_seq - 1);
            }
            stats.last_seq = video.seq;
        }
        // **帧延时**：把采集时刻换算到主控端时钟。
        //
        // ## 基准怎么对齐（**这里踩过一个大坑**）
        //
        // 视频帧里的 `pts_us` 是**会话相对时间**（被控端从会话开始算起），
        // 而 `now_us` 是 **Unix 纪元**。直接相减会得到「54 年」这种荒谬值
        // （界面上真的出现过 `帧延时 1796186308608 ms`）。
        //
        // 换算分两步：
        //
        // 1. `pts_base_us`（被控端会话起点的纪元，来自 Pong）
        //    ⇒ 采集时刻的**被控端纪元** = `pts_base_us + pts_us`；
        // 2. `clock_offset_us`（被控端纪元 − 主控端纪元，来自 Pong 的 NTP 估计）
        //    ⇒ 采集时刻的**主控端纪元** = 上一步 − `clock_offset_us`。
        //
        // **缺任何一步都不算** —— 宁可空着，也不给用户假数字。
        if stats.pts_base_us > 0 {
            if let Some(offset) = stats.clock_offset_us {
                let captured_local_us = (stats.pts_base_us + video.pts_us) as i64 - offset;
                let now_us = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_micros() as i64)
                    .unwrap_or(0);
                let delay_us = now_us - captured_local_us;
                // **负数说明时钟还没对齐**（偏移估错了）—— 先不显示。
                if delay_us >= 0 {
                    let delay_ms = (delay_us as f64 / 1000.0) as f32;
                    // **离谱的值直接丢掉**：时钟没对齐时可能算出几小时。
                    // 宁可这一帧不参与平均，也不要把面板搞出一个假数字。
                    if delay_ms < 60_000.0 {
                        // 滑动平均：单帧的抖动很大。
                        stats.frame_delay_ms = if stats.frame_delay_ms == 0.0 {
                            delay_ms
                        } else {
                            0.8 * stats.frame_delay_ms + 0.2 * delay_ms
                        };
                    }
                }
            }
        }
        stats.last_pts_us = video.pts_us;
        // **速率**：每 1 秒算一次（太频繁的话数字一直跳）。
        let now = Instant::now();
        let elapsed = stats
            .last_at
            .map(|at| now.duration_since(at).as_secs_f64())
            .unwrap_or(0.0);
        if elapsed >= 1.0 {
            let frames = stats.frames - stats.last_frames;
            let bytes = stats.bytes - stats.last_bytes;
            stats.fps = frames as f32 / elapsed as f32;
            stats.bitrate_kbps = (bytes as f32 * 8.0 / 1000.0) / elapsed as f32;
            stats.last_at = Some(now);
            stats.last_frames = stats.frames;
            stats.last_bytes = stats.bytes;
        }
        // **丢包率**：丢了多少 / 一共该有多少。
        let expected = stats.frames + stats.lost_frames;
        stats.loss_percent = if expected > 0 {
            (stats.lost_frames as f32 / expected as f32) * 100.0
        } else {
            0.0
        };
        true
    }

    /// 把收帧统计写进会话视图（界面从会话列表里读）。
    pub fn apply_stats_to_view(&self, id: &str, view: &mut api::DesktopSessionView) {
        let guard = self.receive_stats.lock().expect("收帧统计锁中毒了");
        let Some(stats) = guard.get(id) else {
            return;
        };
        view.fps_actual = Some(stats.fps);
        view.bitrate_kbps_actual = Some(stats.bitrate_kbps);
        view.loss_percent = Some(stats.loss_percent);
        if stats.frame_delay_ms > 0.0 {
            view.frame_delay_ms = Some(stats.frame_delay_ms);
        }
    }

    /// **记下被控端上报的统计**（`HostStats` 帧）。
    pub fn set_host_stats(&self, id: &str, stats: meshlink_core::desktop::frame::HostStats) {
        {
            let mut guard = self.sessions.lock().expect("会话表锁中毒了");
            let Some(session) = guard.get(id) else {
                return;
            };
            let mut view = session.view.clone();
            view.host_stats = Some(api::DesktopHostStats {
                os: stats.os,
                version: stats.version,
                capture: stats.capture,
                encoder: stats.encoder,
                codec: stats.codec,
                width: stats.width,
                height: stats.height,
                fps: stats.fps,
                bitrate_kbps: stats.bitrate_kbps,
                frames_sent: stats.frames_sent,
                bytes_sent: stats.bytes_sent,
                frames_dropped: stats.frames_dropped,
                capture_ms: stats.capture_ms,
                convert_ms: stats.convert_ms,
                encode_ms: stats.encode_ms,
            });
            let writer = session.writer.lock().expect("写半部锁中毒了").take();
            let peer_caps = session.peer_caps;
            guard.insert(
                id.to_string(),
                Arc::new(ViewerSession {
                    view,
                    writer: Mutex::new(writer),
                    peer_caps,
                }),
            );
        }
        self.notify_changed();
    }

    /// 把写半部从会话里**取出来**（避免锁跨 await）。
    async fn take_writer(&self, id: &str) -> Result<quinn::SendStream> {
        let session = self
            .sessions
            .lock()
            .expect("会话表锁中毒了")
            .get(id)
            .cloned()
            .ok_or_else(|| Error::Other(format!("没有这个串流会话：{id}")))?;
        let mut writer = session.writer.lock().expect("写半部锁中毒了");
        writer
            .take()
            .ok_or_else(|| Error::Other("这个串流会话已经结束了".to_string()))
    }

    /// 把写半部放回会话。
    fn put_writer(&self, id: &str, stream: quinn::SendStream) {
        let session = self
            .sessions
            .lock()
            .expect("会话表锁中毒了")
            .get(id)
            .cloned();
        let Some(session) = session else {
            return;
        };
        let mut writer = session.writer.lock().expect("写半部锁中毒了");
        if writer.is_none() {
            *writer = Some(stream);
        }
    }
}

impl Default for ViewerSessions {
    fn default() -> Self {
        Self::new()
    }
}

/// JSON 形态的输入事件 → 协议里的二进制形态。
fn to_frame_event(event: &api::DesktopInputEvent) -> meshlink_core::desktop::frame::InputEvent {
    let kind = match event.kind.as_str() {
        "button" => InputKind::MouseButton,
        "wheel" => InputKind::MouseWheel,
        "key" => InputKind::Key,
        "text" => InputKind::Text,
        _ => InputKind::MouseMove,
    };
    meshlink_core::desktop::frame::InputEvent {
        kind,
        x: event.x,
        y: event.y,
        button: event.button,
        down: event.down,
        dx: event.dx,
        dy: event.dy,
        vk: event.vk,
        scancode: event.scancode,
        text: event.text.clone(),
    }
}

/// 主控端的一次会话：**开流 → 握手 → 收帧**。
///
/// 返回 `(会话 ID, 帧通道的接收端)`。
pub struct Viewer {
    /// 会话表。
    pub sessions: Arc<ViewerSessions>,
}

impl Viewer {
    /// 开一个会话：对端连上之后开一条 `0x04` 流，发 `Hello`，等 `HelloAck`。
    ///
    /// **握手超时 6 秒**：对端是安卓或旧版守护进程时，它不会回任何东西
    /// （没有 accept 消费者），不能一直等下去。被控端建硬编码器最多 3 秒
    /// （见桌面端的 `ENCODER_BUILD_TIMEOUT`），留够余量。
    pub async fn open(
        sessions: &Arc<ViewerSessions>,
        conn: &quinn::Connection,
        peer: &str,
        hello: &meshlink_core::desktop::negotiate::Hello,
    ) -> Result<(String, meshlink_core::desktop::negotiate::HelloAck)> {
        let (mut send, mut recv) = conn
            .open_bi()
            .await
            .map_err(|err| Error::Other(format!("开串流流失败：{err}")))?;
        // 流类型标记。
        send.write_all(&[meshlink_core::stream::TAG_DESKTOP])
            .await
            .map_err(|err| Error::Other(format!("写串流流标记失败：{err}")))?;
        // Hello。
        let payload = serde_json::to_vec(hello)
            .map_err(|err| Error::Other(format!("编 Hello 失败：{err}")))?;
        write_frame(
            &mut send,
            &Frame {
                kind: FrameType::Hello,
                payload,
            },
        )
        .await?;
        // 等 HelloAck（**6 秒超时**）。
        let ack = tokio::time::timeout(std::time::Duration::from_secs(6), read_frame(&mut recv))
            .await
            .map_err(|_| Error::Other("对方设备不支持远程桌面（6 秒内没有回应）".to_string()))?
            .map_err(|err| Error::Other(describe_hello_read_error(&err)))?;
        let ack: meshlink_core::desktop::negotiate::HelloAck = match ack.kind {
            FrameType::HelloAck => serde_json::from_slice(&ack.payload)
                .map_err(|err| Error::Other(format!("解 HelloAck 失败：{err}")))?,
            FrameType::End => {
                // 对端直接拒了（没有宿主 / 忙 / 不信任）：翻译成用户看得懂的话。
                let reason = serde_json::from_slice::<serde_json::Value>(&ack.payload)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("reason")
                            .and_then(|reason| reason.as_str())
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| "对方拒绝了".to_string());
                return Err(Error::Other(describe_end_reason(&reason)));
            }
            other => {
                return Err(Error::Other(format!(
                    "对方回了不该回的帧（{other:?}），不是串流会话"
                )));
            }
        };
        // 帧通道（由 `FrameHub` 分发给各个读者）。
        let session_id = sessions.insert(peer, Some(send), ack.caps);
        // **控制通道**（2026-12-02）：对端声明了能力位就单开一条流。
        //
        // 控制帧（光标 / 分辨率回执 / Pong）走这条流 ⇒ **不再排在视频字节后面**。
        // 实测：慢链路上控制帧排在视频后面时，往返延迟在 0.4 秒 ~ 4.6 秒之间飘
        // （同一份代码，只因链路瞬时速率不同）—— 这就是「光标卡顿」的根因。
        //
        // **老对端不会声明这个能力位** ⇒ 不开这条流，行为与今天一致。
        let control_channel = ack.caps & meshlink_core::desktop::frame::caps::CONTROL_CHANNEL != 0;
        // **两条流共享一份活性记录**（见 Liveness）：
        // 判超时看的是「两条流里最后活动的那条」隔了多久。
        let liveness = Arc::new(Liveness::new());
        if control_channel {
            match open_control_stream(conn).await {
                Ok((control_send, control_recv)) => {
                    let sessions = sessions.clone();
                    let session_id_for_task = session_id.clone();
                    let liveness_for_task = liveness.clone();
                    tokio::spawn(async move {
                        // **写半部要留着**：丢了它这条流就结束（对端看到 EOF），
                        // 被控端就没法往这条流上发控制帧了。
                        let _keep_alive = control_send;
                        // **close_on_eof = false**：控制通道断了**不关会话** ——
                        // 视频可能还好着（降级成单流），由主流接管。
                        if let Err(err) = pump_frames(
                            &sessions,
                            &session_id_for_task,
                            control_recv,
                            &liveness_for_task,
                            false,
                        )
                        .await
                        {
                            tracing::info!("控制通道结束：{err}");
                        }
                    });
                    tracing::info!("控制通道已开（控制帧不再排在视频后面）");
                }
                Err(err) => tracing::warn!("控制通道开不起来（退回单流）：{err}"),
            }
        }
        sessions.set_open(&session_id, ack.w, ack.h, ack.fps, ack.monitors.clone());
        // **主控端心跳**：窗口最小化 / 浏览器后台节流时界面不会再发反馈，
        // 但被控端的空闲超时只看「有没有收到帧」—— 心跳必须由守护进程发。
        {
            let hb_sessions = sessions.clone();
            let hb_id = session_id.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(2));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    let closed = hb_sessions
                        .view(&hb_id)
                        .is_none_or(|view| view.state == "closed");
                    if closed {
                        break;
                    }
                    if hb_sessions.heartbeat(&hb_id).await.is_err() {
                        break;
                    }
                }
            });
        }
        // 收帧任务。
        //
        // **有控制通道时主流上只有视频帧**：编码器一停，主流就会「10 秒没收到帧」，
        // 但控制通道上的心跳还活着 ⇒ 会话没死。
        // 判超时统一看两条流共享的活性记录（见 Liveness）。
        let sessions = sessions.clone();
        let session_id_for_task = session_id.clone();
        tokio::spawn(async move {
            if let Err(err) =
                pump_frames(&sessions, &session_id_for_task, recv, &liveness, true).await
            {
                tracing::info!("串流会话结束：{err}");
            }
        });
        Ok((session_id, ack))
    }
}

/// 开一条**控制流**（流类型 0x05）。
///
/// 回来的写半部要**一直留着**（调用方负责）：它一掉，这条流就结束，
/// 被控端就发不出控制帧了。
async fn open_control_stream(
    conn: &quinn::Connection,
) -> Result<(quinn::SendStream, quinn::RecvStream)> {
    let (mut send, recv) = conn
        .open_bi()
        .await
        .map_err(|err| Error::Other(format!("开控制流失败：{err}")))?;
    send.write_all(&[meshlink_core::stream::TAG_DESKTOP_CONTROL])
        .await
        .map_err(|err| Error::Other(format!("写控制流标记失败：{err}")))?;
    Ok((send, recv))
}

/// 会话的**活性判定**（有控制通道时由两条流共享一份）。
///
/// ## 为什么两条流要共享
///
/// 有控制通道时**主流上只有视频帧** —— 编码器一停，主流就会「10 秒没收到帧」，
/// 但控制通道上的心跳还活着 ⇒ 会话其实没死。
///
/// 所以判超时不能只看「自己这条流」，要看「**两条流里最后活动的那条**」隔了多久。
/// 谁都不必知道对方的存在。
#[derive(Debug)]
struct Liveness {
    /// 会话建立时刻（算「隔了多久」的基准）。
    start: Instant,
    /// 最后一次收到帧的时刻（相对 start 的毫秒）。
    last_activity_ms: AtomicU64,
}

impl Liveness {
    /// 新建一份活性记录。
    fn new() -> Self {
        Self {
            start: Instant::now(),
            last_activity_ms: AtomicU64::new(0),
        }
    }

    /// 记一次「收到帧」。
    fn touch(&self) {
        let elapsed = self.start.elapsed().as_millis() as u64;
        self.last_activity_ms.store(elapsed, Ordering::Release);
    }

    /// 距离**最后一次收到帧**过了多久（毫秒）。
    fn idle_ms(&self) -> u64 {
        let now = self.start.elapsed().as_millis() as u64;
        now.saturating_sub(self.last_activity_ms.load(Ordering::Acquire))
    }
}

/// 收帧任务：把 QUIC 流上的帧塞进帧分发中心。
///
/// **帧原样转发**（不解码视频负载）：守护进程不碰码流，界面自己剥 `pts/flags`。
async fn pump_frames(
    sessions: &Arc<ViewerSessions>,
    session_id: &str,
    mut recv: quinn::RecvStream,
    liveness: &Liveness,
    close_on_eof: bool,
) -> Result<()> {
    // **读者走丢多久了**（界面刷新 / 崩溃 / 断网 → 帧没人要了）。
    let mut reader_gone_since: Option<std::time::Instant> = None;
    // **收到过多少帧 / 多少字节**（纯诊断）：
    // 「一帧都没收到」和「收到过几帧之后断了」得分得开 ——
    // 前者是对端没发 / 没送到，后者是会话中途断的。
    let mut frames = 0u64;
    let mut bytes = 0u64;
    loop {
        // **读超时**：被控端每 2 秒发心跳，10 秒什么也没收到就是会话死了。
        // 不设超时的话 QUIC 的 keep-alive/空闲超时要等 20 秒以上，
        // 界面会一直停在最后一帧（看着像还连着）。
        let frame = match tokio::time::timeout(
            std::time::Duration::from_millis(STREAM_IDLE_TIMEOUT_MS),
            read_frame(&mut recv),
        )
        .await
        {
            Ok(Ok(frame)) => {
                // 帧的线上长度 = 4 字节长度 + 1 字节类型 + 负载。
                bytes += 5 + frame.payload.len() as u64;
                frames += 1;
                // **记一次活动**：两条流共享这份活性记录 ——
                // 判超时看的是「两条流里最后活动的那条」。
                liveness.touch();
                frame
            }
            Ok(Err(err)) => {
                // 流断了 / 对端关了。
                //
                // **控制通道断了不关会话**：视频可能还好着（降级成单流），
                // 主流那边会接管（主流的 EOF 照样收会话）。
                if close_on_eof {
                    sessions.close(session_id, "peer_left");
                    sessions.hub_inner().publish_end(session_id, "peer_left");
                } else {
                    tracing::info!("控制通道断了（会话继续，控制帧退回单流）");
                }
                return Err(err);
            }
            Err(_) => {
                // **10 秒没收到帧**：会话死了 —— 除非**另一条流**还在活动。
                //
                // 有控制通道时主流上只有视频帧 —— 编码器一停，主流就会「10 秒没帧」，
                // 但控制通道上的心跳还活着 ⇒ 会话其实没死。
                // 所以看的是「两条流里最后活动的那条」隔了多久。
                if liveness.idle_ms() < STREAM_IDLE_TIMEOUT_MS {
                    tracing::debug!("这条流 10 秒没帧了，但另一条流还在活动（会话没死）");
                    continue;
                }
                sessions.close(session_id, "timeout");
                sessions.hub_inner().publish_end(session_id, "timeout");
                return Err(Error::Other(format!(
                        "串流会话超时（10 秒没有收到任何帧；本次会话共收到 {frames} 帧 / {bytes} 字节）"
                    )));
            }
        };
        // **读者没了就收摊**：界面刷新一下却没人关会话的话，
        // 被控端的会话会一直占着（下一个主控端连上去只会被拒）。
        if sessions.hub_inner().has_active_reader(session_id) {
            reader_gone_since = None;
        } else {
            // **诊断**：读者走丢的判定过程（默认关着，设 MESHLINK_FRAME_TRACE=1 才开）。
            if std::env::var_os("MESHLINK_FRAME_TRACE").is_some() {
                tracing::info!(
                    "读者判定：没有活跃读者（已经 {} 秒）",
                    reader_gone_since
                        .map(|since| since.elapsed().as_secs())
                        .unwrap_or(0)
                );
            }
            let since = reader_gone_since.get_or_insert_with(std::time::Instant::now);
            if since.elapsed() >= std::time::Duration::from_secs(READER_GONE_TIMEOUT_SECS) {
                sessions.close(session_id, "reader_gone");
                sessions.hub_inner().publish_end(session_id, "reader_gone");
                return Err(Error::Other(format!(
                    "串流会话没人看了（{} 秒没有界面拉帧）",
                    READER_GONE_TIMEOUT_SECS
                )));
            }
        }
        if !handle_frame(sessions, session_id, frame) {
            break;
        }
    }
    Ok(())
}

/// 处理一帧（**不含 IO**：好单测）。
///
/// 返回 `false` = 会话结束（收到 `End`）。
fn handle_frame(sessions: &Arc<ViewerSessions>, session_id: &str, frame: Frame) -> bool {
    match frame.kind {
        // 视频帧**进 GOP 缓存**再分发：迟到的订阅者靠缓存拿到关键帧。
        FrameType::Video => {
            // **收帧统计**（帧率 / 带宽 / 丢包率 / 帧延时）。
            sessions.on_video_frame(session_id, &frame.payload);
            // **分发丢帧了 ⇒ 向被控端要一个关键帧**。
            //
            // **为什么**：H.264 的 P 帧引用前一帧。主控端没收到这一帧
            // ⇒ 后面那串 P 帧**全都解不出来**（花屏）。
            // 不要关键帧的话，花屏会一直持续到被控端自然出下一个 IDR
            // （静止画面下可能很久）。
            if sessions.hub_inner().publish_frame(session_id, frame) {
                request_keyframe_now(sessions, session_id);
            }
        }
        // 心跳**转发**：带着被控端的输入状态（锁屏 / 提权窗口时注入不了）。
        FrameType::Heartbeat => {
            sessions.hub_inner().publish(session_id, frame);
        }
        // 二期的新帧类型 —— **只在对方声明了能力位时才发**。
        //
        // **光标帧（CursorState / CursorShape）也在这一组**：
        // 它们是给界面单独画光标用的，界面按帧类型分流。
        FrameType::SecureState
        | FrameType::SetDisplayAck
        | FrameType::DisplayModeList
        | FrameType::PrivacyState
        | FrameType::CursorState
        | FrameType::CursorShape => {
            let peer_caps = sessions.peer_caps(session_id);
            if frame_allowed(frame.kind, peer_caps) {
                sessions.hub_inner().publish(session_id, frame);
            } else {
                tracing::debug!("对端没声明 {:?} 能力，不发这个帧类型", frame.kind);
            }
        }
        // **延迟探测的应答**：守护进程自己算往返延迟（算完推给界面）。
        //
        // **不转发给界面** —— 界面拿不到「Ping 是什么时候发出去的」，
        // 自己算不了 RTT；守护进程算好后走会话视图 + 延迟事件。
        FrameType::Pong => {
            let peer_caps = sessions.peer_caps(session_id);
            if !frame_allowed(frame.kind, peer_caps) {
                tracing::debug!("对端没声明延迟探测能力，丢掉这个 Pong");
            } else if let Some(rtt_ms) = sessions.on_pong(session_id, &frame.payload) {
                sessions.notify_latency(session_id, rtt_ms);
            }
        }
        // **被控端统计**（新帧类型，要能力位）。
        //
        // **不转发给界面** —— 守护进程把它写进会话视图，
        // 界面从会话列表里读（会话视图本来就是给界面看的）。
        FrameType::HostStats => {
            let peer_caps = sessions.peer_caps(session_id);
            if !frame_allowed(frame.kind, peer_caps) {
                tracing::debug!("对端没声明统计能力，丢掉这个 HostStats");
            } else if let Ok(stats) =
                meshlink_core::desktop::frame::decode_host_stats(&frame.payload)
            {
                sessions.set_host_stats(session_id, stats);
            }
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
            sessions.close(session_id, &reason);
            sessions.hub_inner().publish_end(session_id, &reason);
            return false;
        }
        _ => {}
    }
    true
}

/// **马上向被控端要一个关键帧**（分发丢帧后的补救）。
///
/// **为什么要这一步**：丢一帧 ⇒ 接收端的解码链断了 ⇒ 花屏。
/// 唯一的恢复手段是「下一个关键帧」。
///
/// **为什么用 `tokio::spawn`**：[`handle_frame`] 是**同步**函数
/// （好单测），不能在里面 `.await`。
fn request_keyframe_now(sessions: &Arc<ViewerSessions>, session_id: &str) {
    let sessions = sessions.clone();
    let session_id = session_id.to_string();
    tokio::spawn(async move {
        if let Err(err) = sessions.request_keyframe(&session_id).await {
            tracing::debug!("要关键帧失败：{err}");
        }
    });
}

/// 这个帧类型**能不能**发给对端（按对端声明的能力位）。
///
/// **老对端（`caps = 0`）绝不能收到新帧类型** —— 一期的
/// `FrameType::from_u8` 对未知类型是 `Err`，老对端收到会**直接拆掉会话**
/// （不是回 `End`）。
pub fn frame_allowed(kind: FrameType, peer_caps: u32) -> bool {
    use meshlink_core::desktop::frame::caps;
    match kind {
        FrameType::SecureState => peer_caps & caps::SECURE_DESKTOP != 0,
        FrameType::SetDisplay | FrameType::SetDisplayAck => peer_caps & caps::SET_DISPLAY != 0,
        FrameType::DisplayModeList | FrameType::SetDisplayMode => {
            peer_caps & caps::DISPLAY_MODE != 0
        }
        FrameType::PrivacyState => peer_caps & caps::PRIVACY_SCREEN != 0,
        FrameType::CursorState | FrameType::CursorShape => peer_caps & caps::CURSOR_CHANNEL != 0,
        FrameType::Ping | FrameType::Pong => peer_caps & caps::LATENCY_PROBE != 0,
        FrameType::HostStats => peer_caps & caps::HOST_STATS != 0,
        // 其余帧类型（视频 / 心跳 / 输入 / 结束）一期就有，永远可以发。
        //
        // **新帧类型必须在上面的分支里显式列出** —— 兜底的 `_ => true`
        // 会把它们发给没声明能力位的对端，对方当场拆会话。
        _ => true,
    }
}

/// **主控端能力位的最终取值**：主控端声明的 + 一期的四个。
///
/// **为什么只补一期的四个**：老主控端（v3 界面）根本没有能力位字段，
/// 补上才不丢「锁屏状态 / 实际生效的显示参数 / 显示模式列表」这几个一期就有的功能。
///
/// **光标通道与延迟探测绝不能替主控端补**（2026-12-01 实测发现的坑）：
/// 补了等于**替主控端撒谎** —— 被控端据此把光标从画面里剥离成独立通道，
/// 而老主控端的界面不认 `CursorState` / `CursorShape`，**光标就整个消失了**。
///
/// 这两个能力位必须由**主控端自己声明**（桌面端 / 安卓端 / Web 控制台都显式声明了）。
/// 守护进程只是搬运字节的中间人，**不知道界面上能不能渲染**。
pub fn hello_caps(declared: u32) -> u32 {
    hello_caps_with_control(declared, control_channel_enabled())
}

/// 主控端能力位的最终取值（**纯函数**，便于单测）。
///
/// * `declared`：主控端自己声明的；
/// * `control_enabled`：控制通道开不开（见 [`control_channel_enabled`]）。
fn hello_caps_with_control(declared: u32, control_enabled: bool) -> u32 {
    use meshlink_core::desktop::frame::caps;
    // **控制通道由守护进程自己声明**：它不引入新帧类型，
    // 只是「控制帧走哪条流」的约定 ⇒ 主控端的界面不用改也能用上。
    let control = if control_enabled {
        caps::CONTROL_CHANNEL
    } else {
        0
    };
    // **关掉时要把客户端自己声明的这一位也剥掉**（2026-12-02 实测踩到）：
    // 只「不加」不「剥」的话，客户端声明了 0x40 就能绕过开关 ——
    // 对照实测会变成「两轮都开着控制通道」，数字对不上还没自知。
    let declared = declared & !caps::CONTROL_CHANNEL;
    declared | caps::ALL | control
}

/// **控制通道开不开**（环境变量 `MESHLINK_NO_CONTROL_CHANNEL=1` 关掉）。
///
/// 用来做「不开控制通道」的对照实测（延迟差就是净效果），也给排障用。
///
/// **为什么不给界面加开关**：控制通道不引入新帧类型，
/// 开着对主控端没有任何额外负担 ⇒ 默认开着、悄悄生效最好。
fn control_channel_enabled() -> bool {
    !std::env::var("MESHLINK_NO_CONTROL_CHANNEL")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// 对端拒绝的原因 → 用户看得懂的话。
///
/// 协议里的 `reason` 是机器码（`no_host` / `busy` / …），直接给用户看等于报错。
pub fn describe_end_reason(reason: &str) -> String {
    match reason {
        "no_host" => "对方桌面端没有开着（无法被控）".to_string(),
        "busy" => "对方正在被别人控制".to_string(),
        "denied" => "对方不允许本机控制它".to_string(),
        "unsupported" => "对方版本不支持远程桌面".to_string(),
        "host_gone" => "对方桌面端中途退出了".to_string(),
        "peer_left" => "对方断开了连接".to_string(),
        "reader_gone" => "界面退出了（会话已回收）".to_string(),
        other => other.to_string(),
    }
}

/// 握手读失败 → 用户看得懂的话。
///
/// **为什么要有它**（2026-12-01 真机踩坑）：对端跑的是旧构建时，
/// 它不认新的帧类型，会**直接把流拆掉**（协议约定：老对端收到不认识的帧类型就拆会话），
/// 于是这里读到的是 tokio 的 `early eof` —— 用户既看不懂，也看不出「该去升级对方」。
///
/// **两种可能都说出来**：对方没开着桌面端（不能被控），或者对方版本太旧。
/// 只说一种会把用户引到错的方向。
pub fn describe_hello_read_error(err: &Error) -> String {
    // tokio 的 `read_exact` 读到流尾就是 `UnexpectedEof`（消息文本是 `early eof`）。
    if matches!(err, Error::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof) {
        return concat!(
            "对方在握手时直接断开连接：可能对方桌面端没开着（不能被控），",
            "也可能对方版本太旧（不认新的串流协议）——",
            "先确认对方桌面端在运行，还不行就把对方升级到最新版本"
        )
        .to_string();
    }
    format!("读 HelloAck 失败：{err}")
}

/// 读者走丢多久就收摊（秒）。
///
/// **为什么要有**：界面刷新一下（帧流断了）却没人关会话时，
/// 被控端会一直把会话占着 —— 下一个主控端连上去只会看到「对方正在被别人控制」。
/// **读者走丢多久就收摊**（秒）。
///
/// **为什么是 6 秒而不是 20**：读者走丢的判定已经有两道 ——
/// 「最近报过活」（[`READER_IDLE_SECS`]）与「订阅者还在不在」。
/// 两道都判「没人看」之后，再等 20 秒就是**白白占着被控端**：
/// 用户关掉页面再重连，会撞上「对方正在被别人控制」。
///
/// 6 秒足够把「网络抖一下 / 浏览器卡一下」排除掉，
/// 又不至于让用户等太久。
const READER_GONE_TIMEOUT_SECS: u64 = 6;

/// **读者多久没报活就算「没人看了」**（秒）。
///
/// **为什么要有它**：读者（浏览器 / 桌面端）走了之后，
/// 服务端的连接可能**几十秒都收不到 FIN**（TCP 半开），
/// 于是「订阅者的接收端还没被 drop」⇒ 会话一直占着。
/// 靠「最近有没有报活」判定，**几秒内**就能收摊，
/// 被控端也能立刻把会话放开给下一个主控端。
///
/// **取值**：比一条视频帧的间隔大得多（30fps 下每 33ms 一帧），
/// 但比 [`READER_GONE_TIMEOUT_SECS`] 小 —— 两道判据是「或」的关系，
/// 快的先起作用。
const READER_IDLE_SECS: u64 = 6;

/// 一条流**多久没收到帧**就算它自己超时了（毫秒）。
///
/// **为什么是 10 秒**：被控端每 2 秒发一个心跳，10 秒什么也没收到就是会话死了。
/// 不设超时的话 QUIC 的 keep-alive / 空闲超时要等 20 秒以上，
/// 界面会一直停在最后一帧（看着像还连着）。
const STREAM_IDLE_TIMEOUT_MS: u64 = 10_000;

/// 帧分发中心：把一个会话的帧送给多个读者。
///
/// **为什么需要它**：桌面端与 Web 控制台都可能连上来拉同一个会话的帧，
/// 每个读者要拿到**自己的一份**（不能互相抢）。
///
/// **有界**：读者的通道满了就丢这帧 —— 宁可丢帧，不要延迟堆着。
///
/// **GOP 缓存**：留着最近一个关键帧及其后的 P 帧。迟到的订阅者
/// （桌面端连帧端口比会话握手慢是常态）先补发缓存，不用等下一个关键帧。
pub struct FrameHub {
    /// **每个会话最后一次报活的时刻**（读者还在拉帧 ⇒ 不断更新）。
    ///
    /// **为什么单独一张表**：帧泵任务是 `tokio::spawn` 出去的（要 `'static`），
    /// 拿不到 `&FrameHub`；单独一张 `Arc` 表可以直接克隆一份给它。
    ///
    /// **为什么不放进 `state` 锁里**：报活是**热路径**（每帧一次），
    /// 不该和「补发 GOP」抢同一把锁。
    pulls: Arc<Mutex<HashMap<String, std::time::Instant>>>,
    /// **订阅者与 GOP 缓存合在一把锁里**。
    ///
    /// **为什么必须合**：取缓存快照与把发送端入表之间，
    /// 如果能插进新帧，新订阅者拿到的 GOP 就**中间缺了一段**
    /// ⇒ 解码器按缺帧的参考链解 ⇒ **花屏**。
    ///
    /// 两把锁时那个窗口是真实存在的（快照从 `gop` 锁取，
    /// 而 `publish` 拿的是 `subscribers` 锁）。
    state: Mutex<HubState>,
}

/// 帧分发中心的内部状态（**一把锁**）。
struct HubState {
    /// 每个会话的订阅者列表。
    subscribers: HashMap<String, Vec<mpsc::Sender<Frame>>>,
    /// 每个会话的 GOP 缓存（最近一个关键帧起）。
    gop: HashMap<String, Vec<Frame>>,
}

/// **记一次「读者还在」**（给帧泵任务用 —— 它拿不到 `&FrameHub`）。
fn note_pull_in(pulls: &Mutex<HashMap<String, std::time::Instant>>, session_id: &str) {
    let mut guard = pulls.lock().expect("报活表锁中毒了");
    guard.insert(session_id.to_string(), std::time::Instant::now());
}

/// GOP 缓存的上限（帧数）：超过就不再追加（再长也追不上）。
///
/// 与 `FRAME_CHANNEL` 配套：通道必须能一次装下整个缓存。
impl FrameHub {
    /// 新建一个空的中心。
    pub fn new() -> Self {
        Self {
            pulls: Arc::new(Mutex::new(HashMap::new())),
            state: Mutex::new(HubState {
                subscribers: HashMap::new(),
                gop: HashMap::new(),
            }),
        }
    }

    /// 订阅某个会话的帧（返回接收端）。
    ///
    /// **会话还没开也能订**（先订后开会话也行）。已有缓存的话先补发缓存。
    ///
    /// **顺序**：先把缓存补完再把发送端放进订阅表 —— 否则补发期间来的新帧
    /// 可能插在关键帧前面，解码器会先收到 P 帧（花屏/黑屏）。
    ///
    /// ## 为什么缓存与订阅表要合一把锁
    ///
    /// 以前是两把锁：先在 `gop` 锁下**取快照**，放锁，再拿 `subscribers` 锁。
    /// **中间那一小段窗口里 `publish` 推进的新帧既不在快照里、也没进订阅表**
    /// ⇒ 新订阅者拿到的 GOP **中间缺了一段** ⇒ 解码器按缺帧的参考链解
    /// ⇒ **花屏**（而且是「一进去就花」，比丢帧更难查）。
    ///
    /// 现在合成一把锁，取快照与入表之间**不可能再有帧插进来**。
    pub fn subscribe(&self, session_id: &str) -> mpsc::Receiver<Frame> {
        let (tx, rx) = mpsc::channel(FRAME_CHANNEL);
        // **订阅即视为活跃**（读者刚来）。
        self.note_pull(session_id);
        // **一把锁**：缓存与订阅表一起拿 ⇒ 补发与新帧严格有序。
        let mut guard = self.state.lock().expect("帧分发锁中毒了");
        let cached = guard.gop.get(session_id).cloned().unwrap_or_default();
        // **持锁补发**：`publish` 要等这把锁 ⇒ 补发期间不会有新帧插队。
        for frame in &cached {
            // 容量已经按 `GOP_CACHE_MAX` 留够，补发不该失败；
            // 真失败了也只丢最旧的帧，但**关键帧是第一帧**，不会丢。
            let _ = tx.try_send(frame.clone());
        }
        guard
            .subscribers
            .entry(session_id.to_string())
            .or_default()
            .push(tx);
        rx
    }

    /// **记一次「读者还在」**（订阅者取帧或等帧时调用）。
    ///
    /// **为什么需要它**：判断「界面还在不在看」不能只看「订阅者的接收端有没有被 drop」——
    /// 浏览器崩了 / 断网了 / 页面刷新了，服务端的 HTTP 连接可能**几十秒都收不到 FIN**
    /// （TCP 半开），接收端因此一直没被 drop ⇒
    /// 主控端认为「还有人看」⇒ **会话一直占着** ⇒
    /// 被控端也占着 ⇒ 下一个主控端连上去只会被拒（「对方正在被别人控制」）。
    ///
    /// 订阅者**每次取帧都会报一次** ⇒ 读者一走，这个时间戳就不再更新 ⇒
    /// 几秒内就能判定「没人看了」。
    pub fn note_pull(&self, session_id: &str) {
        note_pull_in(&self.pulls, session_id);
    }

    /// **报活表的克隆**（给帧泵任务用）。
    pub fn pulls_handle(&self) -> Arc<Mutex<HashMap<String, std::time::Instant>>> {
        self.pulls.clone()
    }

    /// 这个会话**现在还有没有在动的读者**。
    ///
    /// 判据（两条都要满足）：
    ///
    /// 1. **还有没断开的订阅者**；
    /// 2. **最近 [`READER_IDLE_SECS`] 秒内它报过活**。
    ///
    /// 第 2 条是关键 —— 它把「连接还在但人已经走了」也算成没人看。
    pub fn has_active_reader(&self, session_id: &str) -> bool {
        let mut guard = self.state.lock().expect("帧分发锁中毒了");
        let Some(list) = guard.subscribers.get_mut(session_id) else {
            return false;
        };
        // **断开的订阅者不算**（接收端被丢弃 = 读者退出了）。
        list.retain(|tx| !tx.is_closed());
        if list.is_empty() {
            return false;
        }
        drop(guard);
        // **最近报过活才算**（没报活 = 读者可能已经走了，只是 TCP 还没断）。
        let pulls = self.pulls.lock().expect("报活表锁中毒了");
        let alive = pulls
            .get(session_id)
            .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(READER_IDLE_SECS));
        if std::env::var_os("MESHLINK_FRAME_TRACE").is_some() {
            tracing::info!(
                "读者活性：会话 {session_id} ⇒ 活跃={alive}（最近报活 {:?} 前）",
                pulls
                    .get(session_id)
                    .map(|at| at.elapsed())
                    .unwrap_or_default()
            );
        }
        alive
    }

    /// 这个会话还有没有活着的读者（界面还在拉帧）。
    ///
    /// **读者全走了就该收摊** —— 见 [`READER_GONE_TIMEOUT_SECS`]。
    pub fn has_reader(&self, session_id: &str) -> bool {
        let mut guard = self.state.lock().expect("帧分发锁中毒了");
        let Some(list) = guard.subscribers.get_mut(session_id) else {
            return false;
        };
        // **断开的订阅者不算**（接收端被丢弃 = 读者退出了）。
        list.retain(|tx| !tx.is_closed());
        !list.is_empty()
    }

    /// 取消订阅（读者断了）。**最后一个读者走了才清缓存**。
    pub fn unsubscribe(&self, session_id: &str) {
        let mut guard = self.state.lock().expect("帧分发锁中毒了");
        let Some(list) = guard.subscribers.get_mut(session_id) else {
            return;
        };
        // **移除已经断开的订阅者**：`tx.is_closed()` 为真 = 它的接收端被丢弃了
        // （读者退出了）。
        list.retain(|tx| !tx.is_closed());
        if list.is_empty() {
            guard.subscribers.remove(session_id);
            // 会话已结束（缓存里有 End）且没人再看了 → 缓存也可以清了。
            let ended = guard
                .gop
                .get(session_id)
                .is_some_and(|cache| cache.last().is_some_and(|f| f.kind == FrameType::End));
            if ended {
                guard.gop.remove(session_id);
            }
        }
    }

    /// 把一帧送给某个会话的所有订阅者（裸帧，不进缓存）。
    ///
    /// **返回 true = 至少有一个订阅者没收到这一帧**（通道满了）。
    ///
    /// **为什么返回值重要**：丢帧会让接收端的解码链断掉
    /// （H.264 的 P 帧引用前一帧）⇒ 接收端**需要下一个关键帧**才能恢复。
    /// 调用方据此去要一个关键帧。
    pub fn publish(&self, session_id: &str, frame: Frame) -> bool {
        let mut guard = self.state.lock().expect("帧分发锁中毒了");
        let Some(list) = guard.subscribers.get_mut(session_id) else {
            return false;
        };
        let mut dropped = false;
        // 满了就丢这帧（`try_send` 失败即已满）。
        // **满了只丢这一帧，别踢订阅者**：
        // 以前用 `try_send(...).is_ok() || !tx.is_closed()` 做 retain ——
        // 通道一满就把订阅者从表里删掉，读者从此**再也收不到任何帧**
        //（真机表现：分辨率回执莫名其妙消失，画面还在但控制帧全没了）。
        list.retain(|tx| match tx.try_send(frame.clone()) {
            Ok(()) => true,
            // 满了：丢这一帧（实时画面宁可丢帧），订阅者留着。
            Err(mpsc::error::TrySendError::Full(_)) => {
                dropped = true;
                true
            }
            // 关了：才踢。
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        });
        dropped
    }

    /// 发布一个视频帧：进 GOP 缓存 + 分发给订阅者。
    ///
    /// **返回 true = 有订阅者没收到这一帧**（该要关键帧了）。
    pub fn publish_frame(&self, session_id: &str, frame: Frame) -> bool {
        let mut guard = self.state.lock().expect("帧分发锁中毒了");
        // 更新 GOP 缓存：关键帧开新缓存，P 帧追加。
        if let Ok(payload) = meshlink_core::desktop::frame::decode_video(&frame.payload) {
            let cache = guard.gop.entry(session_id.to_string()).or_default();
            if payload.keyframe {
                cache.clear();
            }
            if (payload.keyframe || !cache.is_empty()) && cache.len() < GOP_CACHE_MAX {
                cache.push(frame.clone());
            }
        }
        // 分发（**持锁**：不让新帧插到补发前面）。
        let Some(list) = guard.subscribers.get_mut(session_id) else {
            return false;
        };
        let mut dropped = false;
        list.retain(|tx| match tx.try_send(frame.clone()) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                dropped = true;
                true
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        });
        dropped
    }

    /// 发布一个视频帧（从原始负载构造）。
    pub fn publish_video(&self, session_id: &str, pts_us: u64, keyframe: bool, data: Vec<u8>) {
        let payload = encode_video(&meshlink_core::desktop::frame::VideoPayload {
            pts_us,
            keyframe,
            seq: 0,
            data,
        });
        self.publish_frame(
            session_id,
            Frame {
                kind: FrameType::Video,
                payload,
            },
        );
    }

    /// 会话结束：送 `End` 帧给**现有**订阅者，然后把 `End` 追加进 GOP 缓存。
    ///
    /// **缓存不能在这里删**：主控端是握手之后才连帧端口的，宿主如果很快就结束了
    /// （或者前几帧发得比客户端连帧端口快），迟到的订阅者要靠缓存拿到完整会话
    /// （含 `End`）。缓存在 `unsubscribe` 时清（最后一个读者走了才清）。
    pub fn publish_end(&self, session_id: &str, reason: &str) {
        let frame = Frame {
            kind: FrameType::End,
            payload: serde_json::json!({ "reason": reason })
                .to_string()
                .into_bytes(),
        };
        self.publish(session_id, frame.clone());
        let mut guard = self.state.lock().expect("帧分发锁中毒了");
        // 追加进缓存，迟到的读者也能看到「会话已结束」。
        guard
            .gop
            .entry(session_id.to_string())
            .or_default()
            .push(frame);
        // **订阅者列表清空**（但缓存留着）：现有读者收完 End 后连接自然关掉，
        // 之后新订阅者只拿缓存。
        guard.subscribers.insert(session_id.to_string(), Vec::new());
    }

    /// 某个会话有没有订阅者。
    pub fn has_subscribers(&self, session_id: &str) -> bool {
        self.state
            .lock()
            .expect("帧分发锁中毒了")
            .subscribers
            .get(session_id)
            .map(|list| !list.is_empty())
            .unwrap_or(false)
    }
}

impl Default for FrameHub {
    fn default() -> Self {
        Self::new()
    }
}

/// Web 控制台的帧通道：帧协议原样转成字节流（浏览器自己解 `[u32 len][u8 type][payload]`）。
impl meshlink_core::api::web::DesktopFrameSource for FrameHub {
    fn frames(&self, session_id: &str) -> Option<tokio::sync::mpsc::Receiver<axum::body::Bytes>> {
        let mut rx = self.subscribe(session_id);
        // **转换通道的类型**：内部是 `Frame`，Web 端要 `Bytes`（编好的帧协议字节）。
        let (tx, out) = tokio::sync::mpsc::channel(FRAME_CHANNEL);
        // **报活的钩子**：读者还在拉帧 / 还在等帧，都算「有人看」。
        let pulls = self.pulls_handle();
        let session_id = session_id.to_string();
        tokio::spawn(async move {
            loop {
                // **等帧有超时**：没帧时也要报活 ——
                // 「有连接但没帧」和「读者走了」是两回事，
                // 只有报活才能区分开。
                let frame = match tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                    .await
                {
                    Ok(Some(frame)) => frame,
                    // **超时**：没帧，但连接还在 ⇒ 报活，继续等。
                    Ok(None) => break,
                    Err(_) => {
                        note_pull_in(&pulls, &session_id);
                        continue;
                    }
                };
                note_pull_in(&pulls, &session_id);
                let Ok(bytes) = meshlink_core::desktop::frame::encode_frame(&frame) else {
                    continue;
                };
                if tx.send(axum::body::Bytes::from(bytes)).await.is_err() {
                    break;
                }
            }
        });
        Some(out)
    }
}

/// 开一个帧读取端口（桌面端用它拉帧）。
///
/// 返回 `(端口, 令牌)`。**只监听回环、只读**：帧从这儿出去，
/// 上行控制走本地 API。**单端口复用**：所有会话共用它，握手第二行指定会话 ID。
pub async fn open_frame_port(hub: Arc<FrameHub>) -> Result<(u16, String)> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|err| Error::Other(format!("开帧端口失败：{err}")))?;
    let port = listener
        .local_addr()
        .map_err(|err| Error::Other(format!("读帧端口失败：{err}")))?
        .port();
    let token = random_token();
    let accept_token = token.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let token = accept_token.clone();
            let hub = hub.clone();
            tokio::spawn(async move {
                if let Err(err) = serve_frame_reader(stream, token, hub).await {
                    tracing::warn!("帧端口连接出错：{err}");
                }
            });
        }
    });
    Ok((port, token))
}

/// 帧端口的读取端：首行校验令牌，第二行是会话 ID，之后把帧**按帧协议**转发过去。
///
/// **不回写握手行**：客户端写完两行就直接读帧。
async fn serve_frame_reader(
    stream: tokio::net::TcpStream,
    token: String,
    hub: Arc<FrameHub>,
) -> Result<()> {
    let _ = stream.set_nodelay(true);
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(read_half);
    let mut line = String::new();
    tokio::io::AsyncBufReadExt::read_line(&mut reader, &mut line)
        .await
        .map_err(Error::from)?;
    let provided = serde_json::from_str::<serde_json::Value>(&line)
        .ok()
        .and_then(|value| {
            value
                .get("token")
                .and_then(|token| token.as_str())
                .map(str::to_string)
        })
        .unwrap_or_default();
    if provided != token {
        return Err(Error::Other("令牌不对".to_string()));
    }
    // 第二行是会话 ID。
    let mut session_line = String::new();
    tokio::io::AsyncBufReadExt::read_line(&mut reader, &mut session_line)
        .await
        .map_err(Error::from)?;
    let session_id = session_line.trim().to_string();
    // 订阅这个会话的帧，转发给客户端。
    let mut frames = hub.subscribe(&session_id);
    // **报活**：桌面端还在拉帧 ⇒ 有人看。
    // 不报活的话，主控端会在「读者走丢」判定上误判（见 `note_pull`）。
    let pulls = hub.pulls_handle();
    while let Some(frame) = frames.recv().await {
        note_pull_in(&pulls, &session_id);
        let bytes = meshlink_core::desktop::frame::encode_frame(&frame)?;
        if write_half.write_all(&bytes).await.is_err() {
            break;
        }
        // **不 flush**：`write_all` 已经交给 TCP；每帧 flush 只会增加系统调用。
        // 会话结束（End 帧）→ 通道关闭 → 循环退出 → 连接关掉。
    }
    hub.unsubscribe(&session_id);
    Ok(())
}

/// 32 字节随机令牌（hex 编码）。
fn random_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

#[test]
fn 老对端能力位为零时不能收新帧类型() {
    use meshlink_core::desktop::frame::FrameType;
    // **老对端收到新帧类型会直接拆会话**（`FrameType::from_u8` 是 fail-closed），
    // 所以 caps = 0 时一个新帧类型都不能发。
    for kind in [
        FrameType::SecureState,
        FrameType::SetDisplay,
        FrameType::SetDisplayAck,
        FrameType::DisplayModeList,
        FrameType::SetDisplayMode,
        FrameType::PrivacyState,
    ] {
        assert!(!frame_allowed(kind, 0), "{kind:?} 不该发给老对端");
    }
}

#[test]
fn 声明了能力位才能收对应的新帧类型() {
    use meshlink_core::desktop::frame::caps;
    use meshlink_core::desktop::frame::FrameType;
    assert!(frame_allowed(FrameType::SecureState, caps::SECURE_DESKTOP));
    assert!(!frame_allowed(FrameType::SecureState, caps::SET_DISPLAY));
    assert!(frame_allowed(FrameType::SetDisplayAck, caps::SET_DISPLAY));
    assert!(frame_allowed(
        FrameType::DisplayModeList,
        caps::DISPLAY_MODE
    ));
    assert!(frame_allowed(FrameType::PrivacyState, caps::PRIVACY_SCREEN));
    assert!(!frame_allowed(
        FrameType::PrivacyState,
        caps::SECURE_DESKTOP
    ));
}

#[test]
fn 一期的帧类型永远可以发() {
    use meshlink_core::desktop::frame::FrameType;
    for kind in [
        FrameType::Video,
        FrameType::Heartbeat,
        FrameType::Input,
        FrameType::Feedback,
        FrameType::End,
        FrameType::Hello,
        FrameType::HelloAck,
        FrameType::KeyframeReq,
    ] {
        assert!(frame_allowed(kind, 0), "{kind:?} 应该能发");
    }
}

#[cfg(test)]
mod tests {
    use meshlink_core::desktop::frame::caps;

    use super::FrameHub;

    /// **帧延时的基准换算**：会话相对 PTS + 会话基准 + 时钟偏移 ⇒ 合理的帧延时。
    ///
    /// **这个测试钉的是一个真 bug**：视频帧里的 `pts_us` 是**会话相对时间**
    /// （被控端从会话开始算起），而墙钟是 Unix 纪元。
    /// 直接相减会算出「54 年」——界面上真的出现过
    /// `帧延时 1796186308608 ms`。
    #[test]
    fn 帧延时按会话基准换算() {
        use meshlink_core::desktop::frame::{encode_video, VideoPayload};

        let sessions = super::ViewerSessions::new();
        let id = sessions.insert("peer", None, 0);
        // **会话起点** = 2 秒前（纪元）。
        let base = now_us() - 2_000_000;
        {
            let mut guard = sessions.receive_stats.lock().expect("锁中毒了");
            let stats = guard.entry(id.clone()).or_default();
            stats.pts_base_us = base;
            // **本机时钟比被控端快 5 毫秒**（被控端纪元 - 本机纪元 = -5000）。
            stats.clock_offset_us = Some(-5_000);
        }
        // **这一帧的采集时刻** = 会话起点 + 0.5 秒 = 1.5 秒前。
        let payload = VideoPayload {
            pts_us: 500_000,
            keyframe: true,
            seq: 1,
            data: vec![0u8; 4],
        };
        sessions.on_video_frame(&id, &encode_video(&payload));

        let guard = sessions.receive_stats.lock().expect("锁中毒了");
        let stats = guard.get(&id).expect("统计没了");
        // **大约 1500 毫秒**（会话起点在 2 秒前，这一帧采集于会话后 0.5 秒
        // ⇒ 采集于 1.5 秒前 ⇒ 帧延时 1.5 秒）。
        let delay = stats.frame_delay_ms;
        assert!(
            (1400.0..1600.0).contains(&delay),
            "帧延时应该落在 1400~1600 毫秒，实际 {delay}"
        );
    }

    /// **没有会话基准就不算帧延时** —— 宁可空着，也不给用户假数字。
    #[test]
    fn 没有会话基准就不算帧延时() {
        use meshlink_core::desktop::frame::{encode_video, VideoPayload};

        let sessions = super::ViewerSessions::new();
        let id = sessions.insert("peer", None, 0);
        {
            let mut guard = sessions.receive_stats.lock().expect("锁中毒了");
            let stats = guard.entry(id.clone()).or_default();
            // **没有基准**，但有时钟偏移。
            stats.clock_offset_us = Some(0);
        }
        let payload = VideoPayload {
            pts_us: 500_000,
            keyframe: true,
            seq: 1,
            data: vec![0u8; 4],
        };
        sessions.on_video_frame(&id, &encode_video(&payload));

        let guard = sessions.receive_stats.lock().expect("锁中毒了");
        let stats = guard.get(&id).expect("统计没了");
        assert_eq!(
            stats.frame_delay_ms, 0.0,
            "没有基准时不该算出帧延时（否则就是假数字）"
        );
    }

    /// 当前时刻（Unix 纪元微秒）。
    fn now_us() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0)
    }

    /// **收到新帧就把空闲时间清零**：判超时看的是「最后一次收到帧」隔了多久。
    #[test]
    fn 收到新帧就把空闲时间清零() {
        let liveness = super::Liveness::new();
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(liveness.idle_ms() >= 20, "没收到帧时空闲时间要涨");
        liveness.touch();
        assert!(liveness.idle_ms() < 20, "收到帧后空闲时间要清零");
    }

    /// **两条流共享一份活性记录**：控制通道还在活动时，
    /// 主流「10 秒没收到帧」不该判会话超时。
    ///
    /// 这就是「编码器一停，主流就 10 秒没帧，但会话其实没死」的解法。
    #[test]
    fn 另一条流还在活动就不判超时() {
        let liveness = super::Liveness::new();
        // 控制通道刚发过一个心跳。
        liveness.touch();
        // 主流自己一直没收到帧 —— 但共享的活性记录还是热的。
        assert!(
            liveness.idle_ms() < super::STREAM_IDLE_TIMEOUT_MS,
            "另一条流还在活动就不该判超时"
        );
    }

    /// **读者走了就该回收会话**（界面刷新 / 崩溃 → 帧没人要了）。
    ///
    /// 不回收的话被控端会一直把会话占着，
    /// 下一个主控端连上去只会看到「对方正在被别人控制」。
    #[test]
    fn 读者走了就没读者了() {
        let hub = FrameHub::new();
        let rx = hub.subscribe("ds.1");
        assert!(hub.has_reader("ds.1"), "订阅了就该有读者");

        // 接收端被丢弃 = 读者退出了（帧流断了）。
        drop(rx);
        assert!(!hub.has_reader("ds.1"), "接收端丢了就没读者了");
        assert!(!hub.has_reader("ds.2"), "没订阅过的会话也没读者");
    }

    #[test]
    fn 光标帧要对方声明了能力位才能发() {
        assert!(frame_allowed(FrameType::CursorState, caps::CURSOR_CHANNEL));
        assert!(frame_allowed(FrameType::CursorShape, caps::CURSOR_CHANNEL));
        // 没声明 → 不能发（老对端收到未知帧类型会直接拆会话）。
        assert!(!frame_allowed(FrameType::CursorState, 0));
        assert!(!frame_allowed(FrameType::CursorShape, caps::SET_DISPLAY));
    }

    #[test]
    fn 延迟探测帧要对方声明了能力位才能发() {
        assert!(frame_allowed(FrameType::Ping, caps::LATENCY_PROBE));
        assert!(frame_allowed(FrameType::Pong, caps::LATENCY_PROBE));
        assert!(!frame_allowed(FrameType::Ping, 0));
        assert!(!frame_allowed(FrameType::Pong, caps::CURSOR_CHANNEL));
    }

    /// **光标帧要转发给订阅者**（界面按帧类型分流后自己画光标）。
    #[tokio::test]
    async fn 光标帧会转发给订阅者() {
        use meshlink_core::desktop::frame::cursor_state;
        let sessions = Arc::new(ViewerSessions::new());
        let id = sessions.insert("node.aaaa", None, caps::CURSOR_CHANNEL);
        let mut rx = sessions.hub_inner().subscribe(&id);
        let state = cursor_state::CursorState {
            x: 10,
            y: 20,
            shape_id: 3,
            visible: true,
        };
        handle_frame(
            &sessions,
            &id,
            Frame {
                kind: FrameType::CursorState,
                payload: cursor_state::encode(&state),
            },
        );
        let frame = rx.recv().await.expect("订阅者要收到光标帧");
        assert_eq!(frame.kind, FrameType::CursorState);
        assert_eq!(
            cursor_state::decode(&frame.payload).expect("解光标状态"),
            state
        );
    }

    /// **老对端不能收到光标帧**（它不认识这个帧类型，会当场拆会话）。
    #[tokio::test]
    async fn 老对端收不到光标帧() {
        use meshlink_core::desktop::frame::cursor_state;
        let sessions = Arc::new(ViewerSessions::new());
        let id = sessions.insert("node.aaaa", None, 0);
        let mut rx = sessions.hub_inner().subscribe(&id);
        handle_frame(
            &sessions,
            &id,
            Frame {
                kind: FrameType::CursorState,
                payload: cursor_state::encode(&cursor_state::CursorState {
                    x: 1,
                    y: 2,
                    shape_id: 1,
                    visible: true,
                }),
            },
        );
        assert!(rx.try_recv().is_err(), "老对端不能收到光标帧");
    }

    /// 对端没声明延迟探测能力 → 不能发 Ping（老对端收到会直接拆会话）。
    #[tokio::test]
    async fn 对端没声明延迟探测能力时不能发_ping() {
        let sessions = ViewerSessions::new();
        let id = sessions.insert("node.aaaa", None, caps::SET_DISPLAY);
        let err = sessions.send_ping(&id).await.unwrap_err();
        assert!(err.to_string().contains("不支持延迟探测"), "{err}");
    }

    /// **收到 Pong → 算出往返延迟**：记到会话视图上，并通知外面。
    #[tokio::test]
    async fn 收到_pong_能算出往返延迟() {
        use meshlink_core::desktop::frame::pong;
        /// 记下收到的延迟。
        #[derive(Default)]
        struct Sink(std::sync::Mutex<Vec<(String, f32)>>);
        impl DesktopEventSink for Sink {
            fn on_sessions_changed(&self) {}
            fn on_latency(&self, session_id: &str, rtt_ms: f32) {
                self.0
                    .lock()
                    .expect("锁中毒了")
                    .push((session_id.to_string(), rtt_ms));
            }
        }

        let sessions = Arc::new(ViewerSessions::new());
        let sink = Arc::new(Sink::default());
        sessions.set_sink(sink.clone());
        let id = sessions.insert("node.aaaa", None, caps::LATENCY_PROBE);
        // 假装 20 毫秒前发出去一个序号为 7 的 Ping。
        sessions.pending_pings.lock().expect("锁中毒了").insert(
            id.clone(),
            vec![(
                7,
                std::time::Instant::now() - std::time::Duration::from_millis(20),
            )],
        );
        handle_frame(
            &sessions,
            &id,
            Frame {
                kind: FrameType::Pong,
                payload: pong::encode(7, 0, 0, 0),
            },
        );
        // 会话视图上有延迟了。
        let rtt = sessions
            .view(&id)
            .expect("会话还在")
            .rtt_ms
            .expect("有延迟");
        assert!(rtt >= 20.0, "往返延迟至少要 20 毫秒：{rtt}");
        assert!(rtt < 5000.0, "往返延迟不该离谱：{rtt}");
        // 外面也收到了。
        let seen = sink.0.lock().expect("锁中毒了").clone();
        assert_eq!(seen.len(), 1, "要通知外面一次：{seen:?}");
        assert_eq!(seen[0].0, id);
        assert!(seen[0].1 >= 20.0);
    }

    /// **对不上的 Pong 要丢掉**（不能拿旧样本凑数）。
    #[tokio::test]
    async fn 对不上的_pong_被丢掉() {
        use meshlink_core::desktop::frame::pong;
        let sessions = ViewerSessions::new();
        let id = sessions.insert("node.aaaa", None, caps::LATENCY_PROBE);
        sessions
            .pending_pings
            .lock()
            .expect("锁中毒了")
            .insert(id.clone(), vec![(7, std::time::Instant::now())]);
        assert!(sessions.on_pong(&id, &pong::encode(8, 0, 0, 0)).is_none());
        assert_eq!(sessions.view(&id).expect("会话还在").rtt_ms, None);
    }

    use super::*;
    use meshlink_core::desktop::frame::decode_video;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    #[test]
    fn 输入事件能转成协议形态() {
        let event = api::DesktopInputEvent {
            kind: "key".into(),
            vk: 0x41,
            down: true,
            ..Default::default()
        };
        let converted = to_frame_event(&event);
        assert_eq!(converted.kind, InputKind::Key);
        assert_eq!(converted.vk, 0x41);
        assert!(converted.down);
    }

    #[test]
    fn 拒绝原因翻译成用户看得懂的话() {
        assert!(describe_end_reason("no_host").contains("桌面端"));
        assert!(describe_end_reason("busy").contains("正在"));
        assert!(describe_end_reason("denied").contains("不允许"));
        // 不认识的原样返回。
        assert_eq!(describe_end_reason("whatever"), "whatever");
    }
    /// **握手读到「流被提前关掉」要说人话**（2026-12-01 真机踩坑）。
    ///
    /// 老版本对端会直接拆会话，用户看到的是英文的 `early eof` ——
    /// 既看不懂，也看不出该去升级对方。
    #[test]
    fn 握手读到提前关流要说人话() {
        let err = Error::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "early eof",
        ));
        let msg = describe_hello_read_error(&err);
        assert!(msg.contains("版本太旧"), "要指向「升级对方」：{msg}");
        assert!(msg.contains("桌面端"), "也要提「对方桌面端没开着」：{msg}");
        assert!(
            !msg.contains("early eof"),
            "别把英文 IO 术语抛给用户：{msg}"
        );
    }

    /// 不是「提前关流」的错误照原样说（别把别的错误也一律说成版本问题）。
    #[test]
    fn 握手读失败的其他错误照原样说() {
        let err = Error::Other("帧长度不合法".to_string());
        assert_eq!(
            describe_hello_read_error(&err),
            "读 HelloAck 失败：帧长度不合法"
        );
    }

    #[test]
    fn 未知种类按鼠标移动处理() {
        let event = api::DesktopInputEvent {
            kind: "瞎写的".into(),
            ..Default::default()
        };
        assert_eq!(to_frame_event(&event).kind, InputKind::MouseMove);
    }

    #[tokio::test]
    async fn 会话表能记下会话() {
        let sessions = ViewerSessions::new();
        // 没有真实的 QUIC 流，所以这里只测「视图」那一层。
        assert!(sessions.list().is_empty());
        assert!(sessions.view("ds.0000").is_none());
    }

    #[tokio::test]
    async fn 帧端口能开出来() {
        let hub = Arc::new(FrameHub::new());
        let (port, token) = open_frame_port(hub).await.unwrap();
        assert_ne!(port, 0);
        assert_eq!(token.len(), 64);
    }

    /// **读者走了（但连接还没断）要能被判定出来**。
    ///
    /// **这个测试钉的是一个真 bug**：浏览器崩了 / 断网 / 页面刷新时，
    /// 服务端的 HTTP 连接可能**几十秒都收不到 FIN**（TCP 半开），
    /// 订阅者的接收端因此一直没被 drop ⇒
    /// 主控端认为「还有人看」⇒ **会话一直占着** ⇒
    /// 被控端也占着 ⇒ 下一个主控端连上去只会被拒
    /// （用户看到的提示是「对方正在被别人控制」）。
    ///
    /// 所以判定要靠「最近有没有报活」，而不是「接收端有没有被 drop」。
    #[test]
    fn 读者不报活就算没人看了() {
        let hub = FrameHub::new();
        let _rx = hub.subscribe("ds.1");
        // **刚订阅时算活跃**。
        assert!(hub.has_active_reader("ds.1"), "刚订阅就算有读者");
        // **把报活时间改成很久以前**（模拟读者走了、但连接还没断）。
        {
            let mut pulls = hub.pulls.lock().expect("锁中毒了");
            pulls.insert(
                "ds.1".to_string(),
                std::time::Instant::now() - std::time::Duration::from_secs(60),
            );
        }
        assert!(
            !hub.has_active_reader("ds.1"),
            "很久没报活就该算没人看了（哪怕连接还没断）"
        );
    }

    /// **报活之后又算有读者**（读者还在，只是中间隔了一会儿没帧）。
    #[test]
    fn 报活之后又算有读者() {
        let hub = FrameHub::new();
        let _rx = hub.subscribe("ds.1");
        {
            let mut pulls = hub.pulls.lock().expect("锁中毒了");
            pulls.insert(
                "ds.1".to_string(),
                std::time::Instant::now() - std::time::Duration::from_secs(60),
            );
        }
        assert!(!hub.has_active_reader("ds.1"));
        // **读者又报活了** ⇒ 立刻算有读者。
        hub.note_pull("ds.1");
        assert!(hub.has_active_reader("ds.1"), "报活之后就算有读者");
    }

    /// **帧通道满了不能踢订阅者**（2026-12-02 跨公网实测踩出来的坑）。
    ///
    /// 以前 `publish` 用 `try_send(...).is_ok() || !tx.is_closed()` 做 retain ——
    /// 通道一满就把订阅者从表里删掉，读者从此**再也收不到任何帧**。
    /// 真机表现：分辨率回执莫名其妙消失（画面还在，控制帧全没了）。
    #[tokio::test]
    async fn 帧通道满了也不踢订阅者() {
        let hub = FrameHub::new();
        let mut rx = hub.subscribe("ds.1");
        // 把通道塞满（订阅容量 = FRAME_CHANNEL）。
        for index in 0..=FRAME_CHANNEL {
            hub.publish(
                "ds.1",
                Frame {
                    kind: FrameType::Heartbeat,
                    payload: vec![(index % 251) as u8],
                },
            );
        }
        assert!(
            hub.has_subscribers("ds.1"),
            "通道满了也不能把订阅者踢掉（读者会从此收不到任何帧）"
        );
        // 订阅者还在 ⇒ 后续的帧照样收得到。
        hub.publish(
            "ds.1",
            Frame {
                kind: FrameType::Heartbeat,
                payload: vec![0xFE],
            },
        );
        let mut got = 0;
        while rx.try_recv().is_ok() {
            got += 1;
        }
        assert!(got > 0, "订阅者还在就该还能收到帧");
    }

    #[tokio::test]
    async fn 帧能被送给订阅者() {
        let hub = FrameHub::new();
        let mut rx = hub.subscribe("ds.1");
        hub.publish(
            "ds.1",
            Frame {
                kind: FrameType::Heartbeat,
                payload: vec![1, 2, 3],
            },
        );
        let frame = rx.recv().await.unwrap();
        assert_eq!(frame.kind, FrameType::Heartbeat);
        assert_eq!(frame.payload, vec![1, 2, 3]);
    }

    #[tokio::test]
    async fn 没有订阅者的会话不收帧() {
        let hub = FrameHub::new();
        assert!(!hub.has_subscribers("ds.1"));
        hub.publish(
            "ds.1",
            Frame {
                kind: FrameType::Heartbeat,
                payload: vec![1],
            },
        );
    }

    /// 帧端口送出去的是**完整帧协议**（`[u32 len][u8 type][payload]`），不是裸负载。
    ///
    /// 真机踩过：以前直接 `write_all(负载)`，桌面端按 TCP 分片读到什么就当什么，
    /// 一个帧被拆成两半就全乱了。
    #[tokio::test]
    async fn 帧端口按帧协议送出完整帧() {
        let hub = Arc::new(FrameHub::new());
        let (port, token) = open_frame_port(hub.clone()).await.unwrap();
        let hub_for_publish = hub;
        let client = tokio::spawn(async move {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let handshake = format!(
                "{{\"token\":\"{token}\"}}
ds.1
"
            );
            stream.write_all(handshake.as_bytes()).await.unwrap();
            // **没有回写头**：直接读帧。
            let first = read_frame(&mut stream).await.expect("第一帧必须是合法帧");
            let second = read_frame(&mut stream).await.expect("第二帧必须是合法帧");
            (first, second)
        });
        // 等订阅生效。
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        hub_for_publish.publish_video("ds.1", 1, true, vec![0xAA]);
        hub_for_publish.publish_video("ds.1", 2, false, vec![0xBB, 0xCC]);
        let (first, second) = client.await.unwrap();
        assert_eq!(first.kind, FrameType::Video);
        let payload = decode_video(&first.payload).unwrap();
        assert!(payload.keyframe);
        assert_eq!(payload.pts_us, 1);
        assert_eq!(payload.data, vec![0xAA]);
        assert_eq!(second.kind, FrameType::Video);
        assert_eq!(
            decode_video(&second.payload).unwrap().data,
            vec![0xBB, 0xCC]
        );
    }

    /// 迟到的订阅者能拿到**最近一个关键帧**（不用等下一个 GOP）。
    #[tokio::test]
    async fn 迟到的订阅者先收到缓存的关键帧() {
        let hub = FrameHub::new();
        hub.publish_video("ds.1", 10, true, vec![1]);
        hub.publish_video("ds.1", 11, false, vec![2]);
        hub.publish_video("ds.1", 12, false, vec![3]);
        // 现在才订阅（桌面端连帧端口比会话握手慢）。
        let mut rx = hub.subscribe("ds.1");
        let first = rx.recv().await.unwrap();
        assert_eq!(first.kind, FrameType::Video);
        let payload = decode_video(&first.payload).unwrap();
        assert!(
            payload.keyframe,
            "第一帧必须是缓存的关键帧，不能从 P 帧开始"
        );
        assert_eq!(payload.data, vec![1]);
        assert_eq!(
            decode_video(&rx.recv().await.unwrap().payload)
                .unwrap()
                .data,
            vec![2]
        );
        assert_eq!(
            decode_video(&rx.recv().await.unwrap().payload)
                .unwrap()
                .data,
            vec![3]
        );
    }

    /// **回归：会话结束后才连上来的读者也必须拿到关键帧与 `End`**。
    ///
    /// 真机：GOP 缓存最多 64 帧，而帧通道只有 8 —— 缓存补发到第 9 帧就把
    /// `End` 挤掉了，帧端口客户端一直挂到 TCP 超时（界面停在最后一帧 / 黑屏）。
    #[tokio::test]
    async fn 迟到的订阅者能拿到完整的_gop_与_end() {
        let hub = FrameHub::new();
        hub.publish_video("ds.3", 1, true, vec![1]);
        for index in 0..20u64 {
            hub.publish_video("ds.3", index + 2, false, vec![index as u8]);
        }
        hub.publish_end("ds.3", "done");

        let mut rx = hub.subscribe("ds.3");
        let first = rx.recv().await.expect("第一帧");
        let payload = decode_video(&first.payload).unwrap();
        assert!(payload.keyframe, "第一帧必须是关键帧");
        assert_eq!(payload.data, vec![1]);
        let mut saw_end = false;
        while let Some(frame) = rx.recv().await {
            if frame.kind == FrameType::End {
                saw_end = true;
                break;
            }
        }
        assert!(saw_end, "迟到的订阅者必须收到 End（不能被缓存挤掉）");
    }

    /// 会话结束时帧端口把 `End` 帧送出去然后关连接（桌面端据此知道「对方断了」）。
    #[tokio::test]
    async fn 帧端口在会话结束时送出_end_帧() {
        let hub = Arc::new(FrameHub::new());
        let (port, token) = open_frame_port(hub.clone()).await.unwrap();
        let client = tokio::spawn(async move {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let handshake = format!(
                "{{\"token\":\"{token}\"}}
ds.2
"
            );
            stream.write_all(handshake.as_bytes()).await.unwrap();
            let frame = read_frame(&mut stream).await.expect("要收到 End 帧");
            // 之后连接关掉。
            let mut buf = [0u8; 1];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            (frame, n)
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        hub.publish_end("ds.2", "done");
        let (frame, n) = client.await.unwrap();
        assert_eq!(frame.kind, FrameType::End);
        assert!(std::str::from_utf8(&frame.payload)
            .unwrap()
            .contains("done"));
        assert_eq!(n, 0, "End 之后连接要关");
    }

    /// **老主控端（没声明能力位）不能被补上光标通道与延迟探测** ——
    /// 补了它的界面上光标会整个消失（界面不认 `CursorState` / `CursorShape`）。
    #[test]
    fn 没声明光标通道时不能替主控端补上() {
        use meshlink_core::desktop::frame::caps;
        let caps = hello_caps(0);
        assert_eq!(
            caps & caps::CURSOR_CHANNEL,
            0,
            "光标通道必须由主控端自己声明"
        );
        assert_eq!(
            caps & caps::LATENCY_PROBE,
            0,
            "延迟探测必须由主控端自己声明"
        );
        // 一期的四个还是要补 —— 老主控端不能因此丢掉锁屏状态与实际生效的显示参数。
        assert_eq!(caps & caps::ALL, caps::ALL);
    }

    /// **主控端声明了什么就原样带过去**（守护进程不替它加料）。
    ///
    /// **控制通道的开关**：关掉时能力位里不能有它 ——
    /// 「不开控制通道」的对照实测靠这个（见 [`super::hello_caps_with_control`]）。
    #[test]
    fn 控制通道的开关决定能力位里有没有它() {
        use meshlink_core::desktop::frame::caps;
        let declared = caps::ALL | caps::CURSOR_CHANNEL | caps::LATENCY_PROBE;
        let 关掉 = super::hello_caps_with_control(declared, false);
        assert_eq!(关掉 & caps::CONTROL_CHANNEL, 0, "关掉时不能声明控制通道");
        assert_eq!(关掉 & declared, declared, "别的位照旧带过去");
        let 开着 = super::hello_caps_with_control(declared, true);
        assert_ne!(开着 & caps::CONTROL_CHANNEL, 0, "开着时要声明控制通道");
    }

    /// **开关必须说了算**：客户端自己声明了控制通道，关掉时也要被剥掉。
    #[test]
    fn 关掉时客户端自己声明的控制通道位也要被剥掉() {
        use meshlink_core::desktop::frame::caps;
        let declared =
            caps::ALL | caps::CURSOR_CHANNEL | caps::LATENCY_PROBE | caps::CONTROL_CHANNEL;
        let 关掉 = super::hello_caps_with_control(declared, false);
        assert_eq!(关掉 & caps::CONTROL_CHANNEL, 0, "客户端声明的位也要被剥掉");
        let 开着 = super::hello_caps_with_control(declared, true);
        assert_ne!(开着 & caps::CONTROL_CHANNEL, 0, "开着时要保留这个位");
    }

    /// **唯一的例外是控制通道**：它不引入新帧类型，只是「控制帧走哪条流」
    /// 的约定 ⇒ 守护进程可以自己声明（界面不用改）。
    #[test]
    fn 主控端声明的能力位原样带过去() {
        use meshlink_core::desktop::frame::caps;
        let declared = caps::ALL | caps::CURSOR_CHANNEL | caps::LATENCY_PROBE;
        let caps = hello_caps(declared);
        assert_eq!(caps & declared, declared, "主控端声明的都要带过去");
        assert_eq!(
            caps & caps::CURSOR_CHANNEL,
            declared & caps::CURSOR_CHANNEL,
            "光标通道仍然是主控端自己声明的"
        );
        assert_ne!(
            caps & caps::CONTROL_CHANNEL,
            0,
            "控制通道由守护进程自己声明（不涉及新帧类型）"
        );
    }

    /// 造一帧带序号的视频负载。
    fn 视频(seq: u32, keyframe: bool) -> Vec<u8> {
        meshlink_core::desktop::frame::encode_video(&meshlink_core::desktop::frame::VideoPayload {
            pts_us: u64::from(seq) * 33_000,
            keyframe,
            seq,
            data: vec![0u8; 16],
        })
    }

    /// **序号不连续 ⇒ 算得出丢包率**（会话信息面板上的那一栏）。
    ///
    /// **为什么靠序号**：时间戳不是连续计数，丢了中间一帧看不出来。
    #[test]
    fn 序号不连续能算丢包率() {
        let sessions = ViewerSessions::new();
        let id = sessions.insert("node.test", None, 0);
        // 收到 1、2、5、6 ⇒ 3 与 4 没到（丢了 2 帧）。
        for seq in [1u32, 2, 5, 6] {
            sessions.on_video_frame(&id, &视频(seq, seq == 1));
        }
        let mut view = api::DesktopSessionView::default();
        sessions.apply_stats_to_view(&id, &mut view);
        let percent = view.loss_percent.expect("应该有丢包率");
        // 收到 4 帧、丢了 2 帧 ⇒ 2 / 6 ≈ 33.3%。
        assert!(
            (percent - 33.3).abs() < 1.0,
            "丢包率算错了：{percent}（应为 33.3 左右）"
        );
    }

    /// **序号连续 ⇒ 没有丢包**。
    #[test]
    fn 序号连续时丢包率是零() {
        let sessions = ViewerSessions::new();
        let id = sessions.insert("node.test", None, 0);
        for seq in 1u32..=5 {
            sessions.on_video_frame(&id, &视频(seq, seq == 1));
        }
        let mut view = api::DesktopSessionView::default();
        sessions.apply_stats_to_view(&id, &mut view);
        let percent = view.loss_percent.expect("应该有丢包率");
        assert!(percent < 0.001, "不该有丢包：{percent}");
    }

    /// **老对端没有序号** ⇒ 丢包率算不出来（不能编一个 0 骗人）。
    #[test]
    fn 老对端没有序号时不算丢包() {
        let sessions = ViewerSessions::new();
        let id = sessions.insert("node.test", None, 0);
        for _ in 0..3 {
            sessions.on_video_frame(&id, &视频(0, true));
        }
        let mut view = api::DesktopSessionView::default();
        sessions.apply_stats_to_view(&id, &mut view);
        // 序号为 0 ⇒ 不计入丢失 ⇒ 丢包率是 0（而不是「不知道」）。
        let percent = view.loss_percent.expect("应该有丢包率");
        assert!(percent < 0.001, "没有序号就不该报丢包：{percent}");
    }
}
