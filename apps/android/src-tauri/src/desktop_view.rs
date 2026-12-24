//! 安卓端的**主控侧**：看桌面设备。
//!
//! ## 与桌面端的区别
//!
//! **安卓端在进程内持有链路层**（`link::Manager`）—— 所以开流、收帧
//! 都直接做，**不需要守护进程代开**（安卓端根本没有守护进程）。
//!
//! ## 帧怎么到界面
//!
//! ```text
//! QUIC 0x04 流 → 读帧 → Tauri Channel<Raw> → WebView 的 WebCodecs
//! ```
//!
//! **安卓的 WebView 也支持 WebCodecs**（Chromium 内核）——
//! 解码渲染与桌面端是同一套代码。

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use meshlink_core::desktop::frame::{Frame, FrameType, encode_input, read_frame, write_frame};
use meshlink_core::desktop::negotiate::Hello;
use meshlink_core::error::{Error, Result};
use meshlink_core::link::manager::Manager;
use tauri::Emitter;
use tauri::ipc::{Channel, InvokeResponseBody};

/// 开会话的参数。
#[derive(Debug, Clone)]
pub struct OpenOptions {
    /// 对端节点 ID。
    pub peer: String,
    /// 想要的最大宽度。
    pub max_w: u32,
    /// 想要的最大高度。
    pub max_h: u32,
    /// 想要的最大帧率。
    pub max_fps: u32,
    /// 想要的码率（千比特每秒）。
    pub bitrate_kbps: u32,
    /// 要不要发送输入事件。
    pub controls: bool,
    /// 看哪块显示器（`None` = 被控端的主显示器）。
    pub monitor: Option<u32>,
    /// 要不要硬编码（被控端没有就回落软编）。
    pub prefer_hw: bool,
    /// 分辨率策略：`follow_viewer` / `follow_host` / `custom`。
    pub scale_mode: String,
    /// 主控端视频内容区的像素宽（`follow_viewer` 时用）。
    pub viewer_w: u32,
    /// 主控端视频内容区的像素高（`follow_viewer` 时用）。
    pub viewer_h: u32,
}

/// **在途 Ping 的上限**。
///
/// 一次只可能有几个 Ping 在路上（探测是定时发的），留 16 条足够；
/// 超了删最老的 —— 免得对端不回时表越涨越大。
const PENDING_PING_MAX: usize = 16;

/// **延迟探测**（Ping / Pong）：记下发出时刻，收到 Pong 时算往返延迟。
///
/// **安卓端自己算**：安卓端在进程内持有链路层，没有守护进程代发。
#[derive(Default)]
pub struct LatencyProbe {
    /// Ping 的序号（自增）。
    seq: AtomicU64,
    /// 在途的 Ping（序号 → 发出时刻）。
    pending: Mutex<Vec<(u64, std::time::Instant)>>,
}

impl LatencyProbe {
    /// 记下一次 Ping（返回它的序号）。
    pub fn begin(&self) -> u64 {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let mut pending = self.pending.lock().expect("Ping 表锁中毒了");
        pending.push((seq, std::time::Instant::now()));
        while pending.len() > PENDING_PING_MAX {
            pending.remove(0);
        }
        seq
    }

    /// 收到 Pong：算出往返延迟（毫秒）。
    ///
    /// 返回 `None` = 对不上（序号不认识 / 负载坏了）——
    /// 对不上就丢掉，**不能拿旧样本凑数**。
    pub fn settle(&self, payload: &[u8]) -> Option<f32> {
        // **第三个返回值是被控端的时刻**（主控端守护进程用它估时钟偏移，
        // 算帧延时）—— 安卓端只要往返延迟，用不上它。
        let (seq, _, _, _) = meshlink_core::desktop::frame::pong::decode(payload).ok()?;
        let mut pending = self.pending.lock().expect("Ping 表锁中毒了");
        let pos = pending.iter().position(|(sent, _)| *sent == seq)?;
        let (_, sent_at) = pending.remove(pos);
        Some((sent_at.elapsed().as_secs_f64() * 1000.0) as f32)
    }
}

/// 主控会话。
pub struct Viewer {
    /// 会话 ID（本机生成）。
    session_id: String,
    /// QUIC 流的写半部（上行：输入 / 关键帧请求 / 反馈）。
    writer: Arc<tokio::sync::Mutex<Option<quinn::SendStream>>>,
    /// **对端（被控端）声明的能力位**（来自 `HelloAck`）。
    ///
    /// 用来决定能不能往流上写新帧类型 —— 一期被控端收到未知帧类型
    /// 会**直接拆掉会话**。
    peer_caps: u32,
    /// **延迟探测**（Ping / Pong）。
    probe: Arc<LatencyProbe>,
}

impl Viewer {
    /// 开一个会话：找到对端的链路 → 开流 → 握手。
    ///
    /// **握手超时 5 秒**：对端是安卓或旧版守护进程时，它不会回任何东西
    /// （没有 accept 消费者），不能一直等下去。
    pub async fn open(
        app: tauri::AppHandle,
        manager: &Arc<Manager>,
        options: OpenOptions,
        channel: Channel<InvokeResponseBody>,
    ) -> Result<(Viewer, u32, u32, u32, u32, String, u32)> {
        let peer = options.peer.as_str();
        // 找到对端的链路（没连上就明确报错）。
        let connected = manager.links().iter().any(|info| {
            info.peer_id == options.peer
                && info.state == meshlink_core::link::manager::LinkState::Connected
        });
        if !connected {
            return Err(Error::Other(format!("对方不在线或还没连上：{peer}")));
        }
        let link = manager
            .wait_link(&options.peer)
            .await
            .map_err(|err| Error::Other(format!("拿不到到 {peer} 的链路：{err}")))?;
        let (mut send, mut recv) = link
            .conn
            .open_bi()
            .await
            .map_err(|err| Error::Other(format!("开串流流失败：{err}")))?;
        // 流类型标记。
        send.write_all(&[meshlink_core::stream::TAG_DESKTOP])
            .await
            .map_err(|err| Error::Other(format!("写串流流标记失败：{err}")))?;
        // Hello。
        let hello = Hello {
            ver: 1,
            codec: "h264".to_string(),
            max_w: options.max_w,
            max_h: options.max_h,
            max_fps: options.max_fps,
            bitrate_kbps: options.bitrate_kbps,
            monitor: options.monitor,
            controls: options.controls,
            // **安卓端也能用二阶功能**：改分辨率 / 帧率、解码器回报、
            // 锁屏状态都需要能力位；以前写 0，界面一切换分辨率就报
            // 「对方不支持会话中改显示参数」。
            //
            // **光标通道与延迟探测也显式声明**（与桌面端 / 守护进程一致）——
            // **不要塞进 `caps::ALL`**：那会让一期对端的能力位断言失败。
            caps: meshlink_core::desktop::frame::caps::ALL
                | meshlink_core::desktop::frame::caps::CURSOR_CHANNEL
                | meshlink_core::desktop::frame::caps::LATENCY_PROBE,
            prefer_hw: options.prefer_hw,
            scale_mode: options.scale_mode.clone(),
            viewer_w: options.viewer_w,
            viewer_h: options.viewer_h,
        };
        let payload = serde_json::to_vec(&hello)
            .map_err(|err| Error::Other(format!("编 Hello 失败：{err}")))?;
        write_frame(
            &mut send,
            &Frame {
                kind: FrameType::Hello,
                payload,
            },
        )
        .await?;
        // 等 HelloAck（**6 秒超时**：被控端建硬编最多 3 秒）。
        let ack = tokio::time::timeout(std::time::Duration::from_secs(6), read_frame(&mut recv))
            .await
            .map_err(|_| Error::Other("对方设备不支持远程桌面（6 秒内没有回应）".to_string()))?
            .map_err(|err| Error::Other(format!("读 HelloAck 失败：{err}")))?;
        let ack: meshlink_core::desktop::negotiate::HelloAck = match ack.kind {
            FrameType::HelloAck => serde_json::from_slice(&ack.payload)
                .map_err(|err| Error::Other(format!("解 HelloAck 失败：{err}")))?,
            FrameType::End => {
                // 对端直接拒了（没有宿主 / 忙 / 不信任）。
                let reason = serde_json::from_slice::<serde_json::Value>(&ack.payload)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("reason")
                            .and_then(|reason| reason.as_str())
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| "对方拒绝了".to_string());
                return Err(Error::Other(reason));
            }
            other => {
                return Err(Error::Other(format!(
                    "对方回了不该回的帧（{other:?}），不是串流会话"
                )));
            }
        };
        let session_id = format!("ds.android.{}", options.peer);
        let viewer = Viewer {
            session_id: session_id.clone(),
            writer: Arc::new(tokio::sync::Mutex::new(Some(send))),
            peer_caps: ack.caps,
            probe: Arc::new(LatencyProbe::default()),
        };
        // 收帧任务。
        let writer = viewer.writer.clone();
        let probe = viewer.probe.clone();
        let pump_session = session_id.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(err) = pump_frames(app, &pump_session, recv, &writer, &probe, channel).await
            {
                tracing::info!("串流会话结束：{err}");
            }
        });
        Ok((
            viewer,
            ack.w,
            ack.h,
            ack.fps,
            ack.bitrate_kbps,
            ack.encoder,
            ack.max_fps,
        ))
    }

    /// 会话 ID。
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// 送一批输入事件。
    pub async fn send_input(
        &self,
        events: &[meshlink_core::desktop::frame::InputEvent],
    ) -> Result<()> {
        let mut writer = self.writer.lock().await;
        let Some(stream) = writer.as_mut() else {
            return Err(Error::Other("这个串流会话已经结束了".to_string()));
        };
        for event in events {
            let frame = Frame {
                kind: FrameType::Input,
                payload: encode_input(event),
            };
            write_frame(stream, &frame).await?;
        }
        Ok(())
    }

    /// 请求一个关键帧。
    pub async fn request_keyframe(&self) -> Result<()> {
        let mut writer = self.writer.lock().await;
        let Some(stream) = writer.as_mut() else {
            return Err(Error::Other("这个串流会话已经结束了".to_string()));
        };
        let frame = Frame {
            kind: FrameType::KeyframeReq,
            payload: Vec::new(),
        };
        write_frame(stream, &frame).await
    }

    /// **改分辨率 / 帧率 / 码率**（会话中切换，不重建会话）。
    pub async fn set_display(
        &self,
        scale_mode: &str,
        w: u32,
        h: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) -> Result<()> {
        // **能力位门控** —— 对端没声明 `SET_DISPLAY` 就不能发这个帧类型。
        if self.peer_caps & meshlink_core::desktop::frame::caps::SET_DISPLAY == 0 {
            return Err(Error::Other("对方不支持会话中改显示参数".to_string()));
        }
        let mut writer = self.writer.lock().await;
        let Some(stream) = writer.as_mut() else {
            return Err(Error::Other("这个串流会话已经结束了".to_string()));
        };
        let value = meshlink_core::desktop::frame::SetDisplay {
            scale_mode: scale_mode.to_string(),
            w,
            h,
            fps,
            bitrate_kbps,
        };
        let frame = Frame {
            kind: FrameType::SetDisplay,
            payload: meshlink_core::desktop::frame::encode_set_display(&value),
        };
        write_frame(stream, &frame).await
    }

    /// **改被控端显示器的真实显示模式**（或恢复原状）。
    pub async fn set_display_mode(&self, w: u32, h: u32, fps: u32, restore: bool) -> Result<()> {
        // **能力位门控**（同 `set_display`）。
        if self.peer_caps & meshlink_core::desktop::frame::caps::DISPLAY_MODE == 0 {
            return Err(Error::Other("对方不支持改显示模式".to_string()));
        }
        let mut writer = self.writer.lock().await;
        let Some(stream) = writer.as_mut() else {
            return Err(Error::Other("这个串流会话已经结束了".to_string()));
        };
        let value = meshlink_core::desktop::frame::SetDisplayMode { w, h, fps, restore };
        let frame = Frame {
            kind: FrameType::SetDisplayMode,
            payload: meshlink_core::desktop::frame::encode_set_display_mode(&value),
        };
        write_frame(stream, &frame).await
    }

    /// 上报反馈。
    pub async fn send_feedback(
        &self,
        recv_frames: u32,
        lost_frames: u32,
        dec_ms: u32,
        queue_ms: u32,
    ) -> Result<()> {
        let mut writer = self.writer.lock().await;
        let Some(stream) = writer.as_mut() else {
            return Err(Error::Other("这个串流会话已经结束了".to_string()));
        };
        let frame = Frame {
            kind: FrameType::Feedback,
            payload: meshlink_core::desktop::frame::encode_feedback(
                &meshlink_core::desktop::frame::Feedback {
                    recv_frames,
                    lost_frames,
                    dec_ms,
                    queue_ms,
                    // **往返延迟由守护进程自己测**（ping/pong）——
                    // 这里测到的只是「事件到达界面」的时刻，不准。
                    rtt_us: 0,
                    jitter_us: 0,
                },
            ),
        };
        write_frame(stream, &frame).await
    }

    /// **发起一次延迟探测**（Ping）。
    ///
    /// 对端会回一帧 `Pong`（带着同一个序号），本端算出往返延迟后
    /// 推给界面（`meshlink://remote-latency`）。
    ///
    /// **能力位门控**：对端没声明 `LATENCY_PROBE` 就直接报错 ——
    /// 老对端收到不认识的帧类型会**直接拆掉会话**。
    pub async fn ping(&self) -> Result<()> {
        if self.peer_caps & meshlink_core::desktop::frame::caps::LATENCY_PROBE == 0 {
            return Err(Error::Other("对方不支持延迟探测".to_string()));
        }
        let seq = self.probe.begin();
        let mut writer = self.writer.lock().await;
        let Some(stream) = writer.as_mut() else {
            return Err(Error::Other("这个串流会话已经结束了".to_string()));
        };
        let frame = Frame {
            kind: FrameType::Ping,
            payload: meshlink_core::desktop::frame::ping::encode(seq),
        };
        write_frame(stream, &frame).await
    }

    /// 关掉会话。
    pub async fn close(&self) -> Result<()> {
        let mut writer = self.writer.lock().await;
        let Some(stream) = writer.as_mut() else {
            return Ok(());
        };
        let frame = Frame {
            kind: FrameType::End,
            payload: serde_json::json!({ "reason": "done" })
                .to_string()
                .into_bytes(),
        };
        write_frame(stream, &frame).await?;
        let _ = stream.finish();
        // **把写半部摘掉**：心跳任务 / 在途输入下一次就写不进去了，不会在关会话后
        // 继续往一条已经结束的流上写。
        *writer = None;
        Ok(())
    }
}

/// 收帧任务：把视频帧推给界面。
async fn pump_frames(
    app: tauri::AppHandle,
    session_id: &str,
    mut recv: quinn::RecvStream,
    writer: &Arc<tokio::sync::Mutex<Option<quinn::SendStream>>>,
    probe: &Arc<LatencyProbe>,
    channel: Channel<InvokeResponseBody>,
) -> Result<()> {
    tracing::debug!("串流会话 {session_id} 开始收帧");
    // **心跳**：被控端 15 秒收不到任何帧就判会话死。界面在后台时
    // 反馈定时器会被系统节流，心跳必须由 Rust 侧发。
    let heartbeat = {
        let writer = writer.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let mut guard = writer.lock().await;
                let Some(stream) = guard.as_mut() else {
                    break;
                };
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
                if write_frame(stream, &frame).await.is_err() {
                    break;
                }
            }
        })
    };
    // 结束方式：界面不要了（它自己关的，不用告诉它）/ 收到 `End`（已经告诉过了）/ 流断了。
    let mut channel_closed = false;
    let mut ended_by_peer = false;
    loop {
        // **读超时**：被控端每 2 秒发心跳，10 秒什么也没收到就是会话死了。
        let frame =
            match tokio::time::timeout(std::time::Duration::from_secs(10), read_frame(&mut recv))
                .await
            {
                Ok(Ok(frame)) => frame,
                Ok(Err(_)) => break,
                Err(_) => {
                    tracing::info!("串流会话 {session_id} 超时（10 秒没有收到任何帧）");
                    break;
                }
            };
        match frame.kind {
            FrameType::Video => {
                // 视频负载：`[pts][flags][码流]` —— **原样推给界面**。
                // （界面自己解帧协议；这里不做处理。）
                if channel
                    .send(InvokeResponseBody::Raw(frame.payload))
                    .is_err()
                {
                    // 界面那边不要了（窗口关了）。
                    channel_closed = true;
                    break;
                }
            }
            FrameType::Heartbeat => {
                // 被控端的输入状态随心跳来（锁屏 / 提权窗口时注入不了）。
                if let Ok((_, state)) =
                    meshlink_core::desktop::frame::decode_heartbeat(&frame.payload)
                {
                    let blocked = state == meshlink_core::desktop::frame::InputState::Blocked;
                    let _ = app.emit("meshlink://remote-input", blocked);
                }
            }
            FrameType::SecureState => {
                let _ = app.emit(
                    "meshlink://remote-state",
                    frame.payload.first().copied().unwrap_or(0),
                );
            }
            FrameType::PrivacyState => {
                // 被控端开了隐私屏：真实画面已经不出网了，界面要盖占位。
                if let Ok(enabled) =
                    meshlink_core::desktop::frame::privacy_state::decode(&frame.payload)
                {
                    let _ = app.emit("meshlink://remote-privacy", enabled);
                }
            }
            FrameType::SetDisplayAck => {
                if let Ok(ack) =
                    meshlink_core::desktop::frame::decode_set_display_ack(&frame.payload)
                {
                    let _ = app.emit(
                        "meshlink://remote-display",
                        serde_json::json!({
                            "w": ack.w,
                            "h": ack.h,
                            "fps": ack.fps,
                            "bitrate_kbps": ack.bitrate_kbps,
                            "encoder": ack.encoder,
                        }),
                    );
                }
            }
            FrameType::DisplayModeList => {
                if let Ok(modes) =
                    meshlink_core::desktop::frame::decode_display_mode_list(&frame.payload)
                {
                    let _ = app.emit("meshlink://remote-display-modes", serde_json::json!(modes));
                }
            }
            FrameType::CursorState => {
                // **光标位置**（独立通道）：界面自己画，不用等画面刷新。
                if let Ok(state) =
                    meshlink_core::desktop::frame::cursor_state::decode(&frame.payload)
                {
                    let _ = app.emit(
                        "meshlink://remote-cursor",
                        serde_json::json!({
                            "x": state.x,
                            "y": state.y,
                            "shape_id": state.shape_id,
                            "visible": state.visible,
                        }),
                    );
                }
            }
            FrameType::CursorShape => {
                // **光标图案**：RGBA 像素走 base64（32×32 的光标是 4 KB 原始像素，
                // 序列化成 JSON 数组会有几万个数字）。
                if let Ok(shape) =
                    meshlink_core::desktop::frame::cursor_shape::decode(&frame.payload)
                {
                    let _ = app.emit(
                        "meshlink://remote-cursor-shape",
                        serde_json::json!({
                            "shape_id": shape.shape_id,
                            "width": shape.width,
                            "height": shape.height,
                            "hot_x": shape.hot_x,
                            "hot_y": shape.hot_y,
                            "rgba": meshlink_core::api::base64_encode(&shape.rgba),
                        }),
                    );
                }
            }
            FrameType::Pong => {
                // **延迟探测的应答**：算出往返延迟推给界面。
                if let Some(rtt_ms) = probe.settle(&frame.payload) {
                    let _ = app.emit("meshlink://remote-latency", rtt_ms);
                }
            }
            FrameType::End => {
                tracing::info!("串流会话 {session_id} 被对方结束");
                ended_by_peer = true;
                let _ = app.emit(
                    "meshlink://remote-closed",
                    serde_json::json!({ "reason": "ended" }),
                );
                break;
            }
            _ => {}
        }
    }
    heartbeat.abort();
    // 流自己断了（没收到 `End`）：同样告诉界面 —— 它会据此重连，而不是停在最后一帧上。
    if channel_closed || ended_by_peer {
        return Ok(());
    }
    let _ = app.emit(
        "meshlink://remote-closed",
        serde_json::json!({ "reason": "disconnected" }),
    );
    Ok(())
}

/// 一个输入事件（前端 → 后端）。
#[derive(serde::Deserialize, serde::Serialize, Clone, Debug)]
pub struct RemoteInputEvent {
    /// `move` / `button` / `wheel` / `key` / `text`。
    pub kind: String,
    #[serde(default)]
    pub x: u16,
    #[serde(default)]
    pub y: u16,
    #[serde(default)]
    pub button: u8,
    #[serde(default)]
    pub down: bool,
    #[serde(default)]
    pub dx: i16,
    #[serde(default)]
    pub dy: i16,
    #[serde(default)]
    pub vk: u16,
    #[serde(default)]
    pub scancode: u16,
    #[serde(default)]
    pub text: String,
}

impl RemoteInputEvent {
    /// 转成协议里的输入事件。
    pub fn into_frame_event(self) -> meshlink_core::desktop::frame::InputEvent {
        use meshlink_core::desktop::frame::InputKind;
        let kind = match self.kind.as_str() {
            "button" => InputKind::MouseButton,
            "wheel" => InputKind::MouseWheel,
            "key" => InputKind::Key,
            "text" => InputKind::Text,
            _ => InputKind::MouseMove,
        };
        meshlink_core::desktop::frame::InputEvent {
            kind,
            x: self.x,
            y: self.y,
            button: self.button,
            down: self.down,
            dx: self.dx,
            dy: self.dy,
            vk: self.vk,
            scancode: self.scancode,
            text: self.text,
        }
    }
}

/// 开会话时前端传的参数。
#[derive(serde::Deserialize, serde::Serialize, Clone, Debug, Default)]
pub struct RemoteOpenInput {
    /// 对端节点 ID。
    pub peer: String,
    #[serde(default)]
    pub max_w: Option<u32>,
    #[serde(default)]
    pub max_h: Option<u32>,
    #[serde(default)]
    pub max_fps: Option<u32>,
    #[serde(default)]
    pub bitrate_kbps: Option<u32>,
    #[serde(default)]
    pub controls: Option<bool>,
    #[serde(default)]
    pub monitor: Option<u32>,
    /// 要不要硬编码（被控端没有就回落软编）。
    #[serde(default)]
    pub prefer_hw: Option<bool>,
    /// 分辨率策略：`follow_viewer` / `follow_host` / `custom`。
    #[serde(default)]
    pub scale_mode: Option<String>,
    /// 主控端视频内容区的像素宽（`follow_viewer` 时用）。
    #[serde(default)]
    pub viewer_w: Option<u32>,
    /// 主控端视频内容区的像素高（`follow_viewer` 时用）。
    #[serde(default)]
    pub viewer_h: Option<u32>,
}

/// 会话标识。
#[derive(serde::Deserialize, serde::Serialize, Clone, Debug)]
pub struct RemoteSession {
    /// 会话 ID。
    pub session_id: String,
    /// 实际宽度。
    pub w: u32,
    /// 实际高度。
    pub h: u32,
    /// 实际帧率。
    pub fps: u32,
    /// 实际码率（千比特每秒）—— 工具栏要显示「实际生效值」。
    pub bitrate_kbps: u32,
    /// 实际用的编码器（`openh264` / `hw-mft:<厂商>`）。
    pub encoder: String,
    /// 被控端支持的最高帧率（超出的档位要置灰）。
    pub max_fps: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 输入事件能转成协议形态() {
        let event = RemoteInputEvent {
            kind: "key".into(),
            vk: 0x41,
            down: true,
            x: 0,
            y: 0,
            button: 0,
            dx: 0,
            dy: 0,
            scancode: 0,
            text: String::new(),
        };
        let converted = event.into_frame_event();
        assert_eq!(
            converted.kind,
            meshlink_core::desktop::frame::InputKind::Key
        );
        assert_eq!(converted.vk, 0x41);
        assert!(converted.down);
    }

    #[test]
    fn 未知种类按鼠标移动处理() {
        let event = RemoteInputEvent {
            kind: "瞎写的".into(),
            x: 0,
            y: 0,
            button: 0,
            down: false,
            dx: 0,
            dy: 0,
            vk: 0,
            scancode: 0,
            text: String::new(),
        };
        assert_eq!(
            event.into_frame_event().kind,
            meshlink_core::desktop::frame::InputKind::MouseMove
        );
    }
}
