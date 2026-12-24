//! 桌面端的**主控侧**：看别台机器。
//!
//! ## 为什么桌面端要自己连守护进程
//!
//! 桌面端**手里没有链路层**（它只是守护进程本地 API 的客户端）——
//! QUIC 连接在守护进程那里。所以：
//!
//! * **开流**、**收帧**：都由守护进程做（`DesktopSessionOpen` / 帧端口）；
//! * **上行输入**：桌面端把事件送给守护进程（`DesktopSessionInput`），
//!   它写进同一条 QUIC 流。
//!
//! ## 为什么要独立的一条连接
//!
//! **不复用 `AppState.client`**：那条连接是给界面命令用的，
//! 内部有 `call_lock` 串行化，而 `AppState.client` 还是**整段持锁**的。
//! 60 Hz 的输入事件若走那条路，会和状态轮询互相排队，
//! 握手期间更会把整条命令面冻住。
//!
//! ## 帧怎么到界面
//!
//! ```text
//! 帧端口（回环 TCP）→ 本模块读 → Tauri Channel<Raw> → WebView 的 WebCodecs
//! ```

use std::sync::Arc;

use meshlink_core::api;
use meshlink_core::api::ndjson::Client;
use meshlink_core::desktop::frame::{FrameType, InputEvent, InputKind, encode_input, read_frame};
use meshlink_core::error::{Error, Result};
use tauri::Emitter;
use tauri::ipc::{Channel, InvokeResponseBody};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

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

/// 开会话的结果。
#[derive(Clone)]
pub struct Opened {
    /// 主控会话。
    pub viewer: Viewer,
    /// 帧端口。
    pub frame_port: u16,
    /// 帧端口令牌。
    pub frame_token: String,
    /// 握手结果。
    pub negotiated: Negotiated,
}

/// 握手结果（被控端的实际参数）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Negotiated {
    /// 实际宽度。
    pub w: u32,
    /// 实际高度。
    pub h: u32,
    /// 实际帧率。
    pub fps: u32,
    /// 被控端的显示器列表。
    #[serde(default)]
    pub monitors: Vec<meshlink_core::desktop::negotiate::MonitorInfo>,
    /// 实际码率（千比特每秒）。
    #[serde(default)]
    pub bitrate_kbps: u32,
    /// 实际用的编码器（`openh264` / `hw-mft:<厂商>`）。
    #[serde(default)]
    pub encoder: String,
    /// 被控端支持的最高帧率。
    #[serde(default)]
    pub max_fps: u32,
}

/// 主控会话。
///
/// **可克隆**：帧泵要借用它（命令那边还要用它发输入）。
#[derive(Clone)]
pub struct Viewer {
    /// 与守护进程的连接（**独立的一条**）。
    client: Arc<Client>,
    /// 会话 ID。
    session_id: String,
}

/// **主控端（viewer）的能力位**。
///
/// 我们能收 `SecureState` / `SetDisplayAck` / `DisplayModeList`，也能发
/// `SetDisplay` / `DisplayMode`。**光标走独立通道**（`CursorState` /
/// `CursorShape`，不烤进画面）与**延迟探测**（`Ping` / `Pong`）也必须声明：
///
/// * 不声明 `CURSOR_CHANNEL` → 被控端把光标**烤回画面**（`host.rs` 的
///   `cursor_channel` 判断），「光标跟手」这个改进就等于没有；
/// * 不声明 `LATENCY_PROBE` → 没有往返延迟，质量诊断条上是空的。
///
/// **新能力位要在这里显式声明**，不要塞进 `caps::ALL` —— 那个集合是「一期就有的
/// 四个」，被控端侧还有针对它的断言（见 `apps/android/src-tauri/src/desktop_view.rs`
/// 的同名注释）。
pub fn viewer_caps() -> u32 {
    meshlink_core::desktop::frame::caps::ALL
        | meshlink_core::desktop::frame::caps::CURSOR_CHANNEL
        | meshlink_core::desktop::frame::caps::LATENCY_PROBE
}

impl Viewer {
    /// 开一个会话。
    ///
    /// `client` 是**自持的**连接（不复用界面命令那条）。
    pub async fn open(client: Arc<Client>, options: OpenOptions) -> Result<Opened> {
        let OpenOptions {
            peer,
            max_w,
            max_h,
            max_fps,
            bitrate_kbps,
            controls,
            monitor,
            prefer_hw,
            scale_mode,
            viewer_w,
            viewer_h,
        } = options;
        let peer = peer.as_str();
        let result = client
            .call(api::Request::DesktopSessionOpen {
                peer: peer.to_string(),
                max_w,
                max_h,
                max_fps,
                bitrate_kbps,
                controls,
                monitor,
                // **主控端的能力位**（见 [`viewer_caps`]）。
                caps: viewer_caps(),
                prefer_hw,
                scale_mode,
                viewer_w,
                viewer_h,
            })
            .await
            .map_err(|err| Error::Other(format!("开串流会话失败：{err}")))?;
        let session_id = result
            .get("session_id")
            .and_then(|value| value.as_str())
            .ok_or_else(|| Error::Other("守护进程没给会话 ID".to_string()))?
            .to_string();
        let frame_port = result
            .get("frame_port")
            .and_then(|value| value.as_u64())
            .ok_or_else(|| Error::Other("守护进程没给帧端口".to_string()))?
            as u16;
        let frame_token = result
            .get("frame_token")
            .and_then(|value| value.as_str())
            .ok_or_else(|| Error::Other("守护进程没给帧令牌".to_string()))?
            .to_string();
        let negotiated = Negotiated {
            w: result.get("w").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            h: result.get("h").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            fps: result.get("fps").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            monitors: serde_json::from_value(
                result
                    .get("monitors")
                    .cloned()
                    .unwrap_or(serde_json::json!([])),
            )
            .unwrap_or_default(),
            bitrate_kbps: result
                .get("bitrate_kbps")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32,
            encoder: result
                .get("encoder")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            max_fps: result.get("max_fps").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
        };
        Ok(Opened {
            viewer: Viewer { client, session_id },
            frame_port,
            frame_token,
            negotiated,
        })
    }

    /// 会话 ID。
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// 把帧从帧端口读出来，推给界面。
    ///
    /// 这一直跑到帧端口断了为止。**帧端口送的是帧协议**（`[u32 len][u8 type][payload]`），
    /// 这里解出**视频负载**（`[u64 pts][u8 flags][码流]`）再交给界面。
    ///
    /// 真机踩过：以前按 TCP 分片裸 `read()` 就把字节推给界面，一个帧被拆成两半就全乱了；
    /// 而且读了守护进程根本不会回写的两行握手，帧泵永远卡在第一帧之前。
    pub async fn pump_frames(
        self,
        app: tauri::AppHandle,
        frame_port: u16,
        frame_token: String,
        channel: Channel<InvokeResponseBody>,
    ) -> Result<()> {
        let mut stream = TcpStream::connect(("127.0.0.1", frame_port))
            .await
            .map_err(|err| Error::Other(format!("连帧端口失败：{err}")))?;
        // 首行是令牌，第二行是会话 ID。**守护进程不回写**。
        let handshake = format!("{{\"token\":\"{frame_token}\"}}\n{}\n", self.session_id);
        stream
            .write_all(handshake.as_bytes())
            .await
            .map_err(|err| Error::Other(format!("送帧令牌失败：{err}")))?;
        loop {
            // **读超时**：被控端 / 守护进程的心跳是 2 秒一次，15 秒什么都没有
            // 就说明帧端口那头已经不干活了。不设超时的话界面会永远停在最后一帧。
            let frame = match tokio::time::timeout(
                std::time::Duration::from_secs(15),
                read_frame(&mut stream),
            )
            .await
            {
                Ok(Ok(frame)) => frame,
                Ok(Err(err)) => {
                    // 帧端口关了（会话结束 / 守护进程退出）。
                    // **必须告诉界面**：不告诉的话界面就停在最后一帧上，
                    // 看着像还连着，一点鼠标才报「这个串流会话已经结束了」。
                    tracing::info!("帧端口结束：{err}");
                    let _ = app.emit(
                        "meshlink://remote-closed",
                        serde_json::json!({ "reason": "disconnected" }),
                    );
                    return Ok(());
                }
                Err(_) => {
                    tracing::info!("帧端口超时（15 秒没有收到任何帧）");
                    let _ = app.emit(
                        "meshlink://remote-closed",
                        serde_json::json!({ "reason": "timeout" }),
                    );
                    return Ok(());
                }
            };
            match frame.kind {
                FrameType::Video => {
                    if channel
                        .send(InvokeResponseBody::Raw(frame.payload))
                        .is_err()
                    {
                        // 界面那边不要了（窗口关了）。
                        return Ok(());
                    }
                }
                FrameType::Heartbeat => {
                    // 被控端的输入状态随心跳来：锁屏 / 提权窗口时告诉界面「无法操作」。
                    if let Ok((_, state)) =
                        meshlink_core::desktop::frame::decode_heartbeat(&frame.payload)
                    {
                        let blocked = state == meshlink_core::desktop::frame::InputState::Blocked;
                        let _ = app.emit("meshlink://remote-input", blocked);
                    }
                }
                FrameType::SecureState => {
                    // 被控端的安全桌面状态（正常 / 锁屏画面 / 登录界面 / UAC）。
                    if let Some(state) = meshlink_core::desktop::secure::SecureState::from_u8(
                        frame.payload.first().copied().unwrap_or(0),
                    ) {
                        let _ = app.emit("meshlink://remote-state", state.to_u8());
                    }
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
                    // 被控端回报的**实际生效值**。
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
                    // 被控端支持的显示模式列表。
                    if let Ok(modes) =
                        meshlink_core::desktop::frame::decode_display_mode_list(&frame.payload)
                    {
                        let _ =
                            app.emit("meshlink://remote-display-modes", serde_json::json!(modes));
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
                    tracing::info!("对方结束了会话：{reason}");
                    let _ = app.emit(
                        "meshlink://remote-closed",
                        serde_json::json!({ "reason": reason }),
                    );
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    /// 送一批输入事件。
    pub async fn send_input(&self, events: &[InputEvent]) -> Result<()> {
        let mut wire = Vec::with_capacity(events.len());
        for event in events {
            wire.push(api::DesktopInputEvent {
                kind: input_kind_name(event.kind).to_string(),
                x: event.x,
                y: event.y,
                button: event.button,
                down: event.down,
                dx: event.dx,
                dy: event.dy,
                vk: event.vk,
                scancode: event.scancode,
                text: event.text.clone(),
            });
        }
        self.client
            .call(api::Request::DesktopSessionInput {
                session_id: self.session_id.clone(),
                events: wire,
            })
            .await
            .map_err(|err| Error::Other(format!("送输入事件失败：{err}")))?;
        Ok(())
    }

    /// 请求一个关键帧。
    pub async fn request_keyframe(&self) -> Result<()> {
        self.client
            .call(api::Request::DesktopSessionKeyframe {
                session_id: self.session_id.clone(),
            })
            .await
            .map_err(|err| Error::Other(format!("请求关键帧失败：{err}")))?;
        Ok(())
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
        self.client
            .call(api::Request::DesktopSessionDisplay {
                session_id: self.session_id.clone(),
                scale_mode: scale_mode.to_string(),
                w,
                h,
                fps,
                bitrate_kbps,
            })
            .await
            .map_err(|err| Error::Other(format!("改显示参数失败：{err}")))?;
        Ok(())
    }

    /// **改被控端显示器的真实显示模式**（或恢复原状）。
    pub async fn set_display_mode(&self, w: u32, h: u32, fps: u32, restore: bool) -> Result<()> {
        self.client
            .call(api::Request::DesktopSessionDisplayMode {
                session_id: self.session_id.clone(),
                w,
                h,
                fps,
                restore,
            })
            .await
            .map_err(|err| Error::Other(format!("改显示模式失败：{err}")))?;
        Ok(())
    }

    /// 上报反馈。
    pub async fn send_feedback(
        &self,
        recv_frames: u32,
        lost_frames: u32,
        dec_ms: u32,
        queue_ms: u32,
    ) -> Result<()> {
        self.client
            .call(api::Request::DesktopSessionFeedback {
                session_id: self.session_id.clone(),
                recv_frames,
                lost_frames,
                dec_ms,
                queue_ms,
                // **往返延迟由守护进程自己测**（ping/pong）——
                // 界面侧测到的只是「事件到达界面」的时刻，不准。
                rtt_us: 0,
                jitter_us: 0,
            })
            .await
            .map_err(|err| Error::Other(format!("上报反馈失败：{err}")))?;
        Ok(())
    }

    /// **发起一次延迟探测**（Ping）。
    ///
    /// 守护进程给对端发一帧 `Ping`，对端回 `Pong`，
    /// 守护进程算出往返延迟后推给界面（`meshlink://remote-latency`）。
    pub async fn ping(&self) -> Result<()> {
        self.client
            .call(api::Request::DesktopSessionPing {
                session_id: self.session_id.clone(),
            })
            .await
            .map_err(|err| Error::Other(format!("发起延迟探测失败：{err}")))?;
        Ok(())
    }

    /// 关掉会话。
    pub async fn close(&self) -> Result<()> {
        self.client
            .call(api::Request::DesktopSessionClose {
                session_id: self.session_id.clone(),
            })
            .await
            .map_err(|err| Error::Other(format!("关会话失败：{err}")))?;
        Ok(())
    }
}

/// 输入事件的种类 → wire 格式的名字。
fn input_kind_name(kind: InputKind) -> &'static str {
    match kind {
        InputKind::MouseMove => "move",
        InputKind::MouseButton => "button",
        InputKind::MouseWheel => "wheel",
        InputKind::Key => "key",
        InputKind::Text => "text",
        // 预留位：SAS 与剪贴板本期不实现。
        InputKind::Sas => "sas",
        InputKind::Clipboard => "clipboard",
    }
}

/// 把协议里的输入事件转成 wire 格式（给守护进程用）。
pub fn to_wire(event: &InputEvent) -> api::DesktopInputEvent {
    api::DesktopInputEvent {
        kind: input_kind_name(event.kind).to_string(),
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

/// 编码一个输入事件（给守护进程写进 QUIC 流时用）。
pub fn encode(event: &InputEvent) -> Vec<u8> {
    encode_input(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshlink_core::desktop::frame::caps;

    /// **主控端必须声明光标独立通道与延迟探测**。
    ///
    /// 漏了光标通道：被控端把光标烤进画面，主控端跟手不了（延迟没改善）。
    /// 漏了延迟探测：质量诊断条上没有往返延迟。
    #[test]
    fn 主控端的能力位包含光标通道与延迟探测() {
        assert_ne!(viewer_caps() & caps::CURSOR_CHANNEL, 0);
        assert_ne!(viewer_caps() & caps::LATENCY_PROBE, 0);
    }

    /// **新能力位是本端显式声明的**，不是靠 `caps::ALL` 带进来的 ——
    /// `ALL` 保持「一期就有的四个」，被控端侧的断言指着它。
    #[test]
    fn 一期的四个能力位里没有新位() {
        assert_eq!(
            caps::ALL,
            caps::SECURE_DESKTOP | caps::SET_DISPLAY | caps::DISPLAY_MODE | caps::PRIVACY_SCREEN
        );
        assert_eq!(viewer_caps() & caps::ALL, caps::ALL);
    }
}
