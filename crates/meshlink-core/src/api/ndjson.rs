//! NDJSON 编解码 + 本地服务端 + 客户端。
//!
//! 协议（一行一个 JSON，`\n` 结尾）：
//!
//! ```text
//! 客户端 → {"token":"<api-token>"}                     ← 必须是第一行
//! 服务端 → {"type":"ok","result":{}}                     ← 令牌对了才回
//! 服务端 → （令牌不对：直接断开，不回任何东西）
//!
//! 客户端 → {"method":"status"}
//! 服务端 → {"type":"ok","result":{...}}
//! 服务端 → {"type":"err","code":"not_joined","message":"还没有加入网络"}
//!
//! 客户端 → {"method":"subscribe"}
//! 服务端 → {"type":"ok","result":{"subscribed":true}}
//! 服务端 → {"type":"event","result":{"type":"devices","devices":[...]}}
//! ```
//!
//! 令牌比对是**常量时间**的（长度不同直接拒，长度相同逐字节异或累加），
//! 免得本地端口上的旁路靠计时猜令牌。

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch, Mutex};

use super::{ApiError, ApiEvent, EventSnapshot, Request, Response, Result};

/// 单行最大长度（1 MiB）：防止对端发疯把内存吃光。
pub const MAX_LINE: usize = 1024 * 1024;

/// 客户端事件缓冲区大小（满了就丢最旧的，不阻塞读循环）。
const EVENT_BUFFER: usize = 256;

/// 客户端响应缓冲区大小。
const RESPONSE_BUFFER: usize = 32;

/// 握手请求：客户端连上后的第一行。
#[derive(Serialize, Deserialize)]
struct Handshake {
    /// API 令牌。
    token: String,
}

// ------------------------------------------------------------------ //
// 编解码
// ------------------------------------------------------------------ //

/// 把一个值编码成一行 NDJSON（JSON + `'\n'`）。
///
/// 序列化失败（理论上不该发生）时退化成 `null`，**不能** panic：
/// 守护进程不能因为一条坏数据就整个挂掉。
pub fn encode_line<T: Serialize>(value: &T) -> Vec<u8> {
    let mut buf = serde_json::to_vec(value).unwrap_or_else(|err| {
        tracing::error!("本地 API 序列化失败：{err}");
        b"null".to_vec()
    });
    buf.push(b'\n');
    buf
}

/// 读一行 NDJSON。
///
/// * 读到 EOF 且没有残留 → `Ok(None)`；
/// * EOF 时有残留（半行）→ 协议错误；
/// * 行的内容不是合法 JSON → 协议错误。
///
/// 这个版本只要求 `AsyncRead`，所以是**逐字节**读的（正确，但慢）。
/// 内部（以及能拿到 [`AsyncBufRead`] 的调用方）请用 [`read_line_buf`]。
pub async fn read_line<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Value>> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let n = reader.read(&mut byte).await?;
        if n == 0 {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Err(ApiError::Protocol("连接在一行中途断开了".to_string()))
            };
        }
        if byte[0] == b'\n' {
            return parse_line(&buf).map(Some);
        }
        buf.push(byte[0]);
        if buf.len() > MAX_LINE {
            return Err(ApiError::Protocol(format!("一行超过 {MAX_LINE} 字节")));
        }
    }
}

/// 读一行 NDJSON（按块读）。
///
/// 与 [`read_line`] 一样，但要求 [`AsyncBufRead`]（例如 [`BufReader`]），
/// 这样一次 `read_until` 就能拿到一整行 —— 服务端和客户端内部都用它。
pub async fn read_line_buf<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<Value>> {
    let mut buf = Vec::new();
    let n = reader.read_until(b'\n', &mut buf).await?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > MAX_LINE {
        return Err(ApiError::Protocol(format!("一行超过 {MAX_LINE} 字节")));
    }
    if !buf.ends_with(b"\n") {
        return Err(ApiError::Protocol("连接在一行中途断开了".to_string()));
    }
    buf.pop();
    parse_line(&buf).map(Some)
}

/// 解析一行（去掉行尾空白）。
fn parse_line(buf: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(buf)
        .map_err(|err| ApiError::Protocol(format!("不是合法的 UTF-8：{err}")))?;
    let text = text.trim();
    if text.is_empty() {
        return Err(ApiError::Protocol("收到空行".to_string()));
    }
    Ok(serde_json::from_str(text)?)
}

/// 常量时间比较（令牌用）。
pub fn secret_eq(expected: &[u8], got: &[u8]) -> bool {
    if expected.len() != got.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in expected.iter().zip(got.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

// ------------------------------------------------------------------ //
// 处理器
// ------------------------------------------------------------------ //

/// 守护进程侧的处理器：把请求变成结果，把状态变化变成事件。
///
/// 守护进程实现它，然后交给 [`serve`] 起服务。
#[async_trait]
pub trait ApiHandler: Send + Sync {
    /// 处理一次请求。
    ///
    /// * `Ok(result)` → 回 `{"type":"ok","result":...}`；
    /// * `Err((code, message))` → 回 `{"type":"err","code":...,"message":...}`。
    ///
    /// `code` 建议用这几个之一（前端 `errorKindOf` 认得）：
    /// `not_joined`（还没加入网络）、`needs_admin`（要管理员权限）、`api`（其它）。
    async fn call(&self, req: Request) -> Result<Value, (String, String)>;

    /// 事件流。
    ///
    /// 返回值从**调用那一刻**开始接收事件（`watch::Sender::subscribe` 的语义），
    /// 所以守护进程的实现通常就是 `self.tx.subscribe()`。
    ///
    /// **推的是「快照」**（[`EventSnapshot`]：设备列表 + 状态，各自带版本号），
    /// 不是单个事件：`watch` 只有一个槽位，两条事件紧挨着发会互相覆盖
    /// （设备列表被状态吃掉 → 界面一直显示离线）。
    fn events(&self) -> watch::Receiver<Option<EventSnapshot>>;
}

// ------------------------------------------------------------------ //
// 服务端
// ------------------------------------------------------------------ //

/// 在 `addr` 上起本地 API 服务（一直跑到进程结束）。
///
/// 每个连接一个任务：握手 → 逐行处理请求 → 有订阅就把事件推下去。
pub async fn serve(addr: SocketAddr, token: &str, handler: Arc<dyn ApiHandler>) -> Result<()> {
    let listener = TcpListener::bind(addr).await?;
    tracing::info!("本地 API 监听在 {addr}");
    serve_with_listener(listener, token, handler).await
}

/// 用已经绑好的监听器起本地 API 服务。
///
/// 想监听随机端口（自检、测试）时先自己
/// `TcpListener::bind("127.0.0.1:0")`，再把 `local_addr()` 告诉调用方。
pub async fn serve_with_listener(
    listener: TcpListener,
    token: &str,
    handler: Arc<dyn ApiHandler>,
) -> Result<()> {
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(pair) => pair,
            Err(err) => {
                tracing::warn!("本地 API 接受连接失败：{err}");
                // 别把 accept 错误变成忙等。
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                continue;
            }
        };
        let token = token.to_string();
        let handler = Arc::clone(&handler);
        tokio::spawn(async move {
            if let Err(err) = handle_conn(stream, &token, handler).await {
                tracing::debug!("本地 API 连接结束（{peer}）：{err}");
            }
        });
    }
}

/// 处理一条连接：握手 → 请求循环。
async fn handle_conn(stream: TcpStream, token: &str, handler: Arc<dyn ApiHandler>) -> Result<()> {
    let _ = stream.set_nodelay(true);
    let (read_half, write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let writer = Arc::new(Mutex::new(write_half));

    // 握手：客户端第一行必须是 {"token":"..."}。
    let line = read_line_buf(&mut reader).await?;
    let Some(line) = line else {
        // 一句话都不说就断了 → 当成令牌不对。
        return Err(ApiError::Unauthorized);
    };
    let handshake: Handshake = serde_json::from_value(line).map_err(|_| ApiError::Unauthorized)?;
    if !secret_eq(token.as_bytes(), handshake.token.as_bytes()) {
        // 令牌不对：直接断开，不回业务错误（连接级的失败没有业务语义）。
        return Err(ApiError::Unauthorized);
    }
    write_response(
        &writer,
        &Response::Ok {
            result: serde_json::json!({}),
        },
    )
    .await?;

    // 请求循环。
    let mut subscribed = false;
    loop {
        let line = read_line_buf(&mut reader).await?;
        let Some(line) = line else {
            // 客户端断开。
            return Ok(());
        };
        let req: Request = match serde_json::from_value(line) {
            Ok(req) => req,
            Err(err) => {
                let response = Response::Err {
                    code: "api".to_string(),
                    message: format!("请求格式不对：{err}"),
                };
                write_response(&writer, &response).await?;
                continue;
            }
        };

        if let Request::Subscribe = req {
            // 先把订阅登记上、再回 ok —— 这样「回 ok 之后推的事件」一定收得到。
            if !subscribed {
                subscribed = true;
                let rx = handler.events();
                spawn_event_pump(rx, Arc::clone(&writer));
            }
            let response = Response::Ok {
                result: serde_json::json!({ "subscribed": true }),
            };
            write_response(&writer, &response).await?;
            continue;
        }

        match handler.call(req).await {
            Ok(result) => write_response(&writer, &Response::Ok { result }).await?,
            Err((code, message)) => {
                write_response(&writer, &Response::Err { code, message }).await?
            }
        }
    }
}

/// 把事件推给一个连接。
///
/// 订阅那一刻的「现值」也会推一次（守护进程把当前快照放在 watch 的初值里时，
/// 客户端一订阅就能拿到状态与设备列表，不用另外再问一次）。
///
/// **一份快照拆成两条事件**：设备列表与状态各自带版本号，
/// 哪一样的版本变了就推那一样 —— 两样都在一次发布里变了，就推两条，
/// 不会因为「后一条覆盖了前一条」而丢掉设备列表（那个 bug 让界面一直显示离线）。
fn spawn_event_pump(
    mut rx: watch::Receiver<Option<EventSnapshot>>,
    writer: Arc<Mutex<OwnedWriteHalf>>,
) {
    tokio::spawn(async move {
        // 已推送的版本（每个订阅方各一份）。
        let mut pushed = PushedVersions::default();
        let current: Option<EventSnapshot> = rx.borrow().clone();
        if let Some(snapshot) = current {
            if !push_snapshot(&writer, &snapshot, &mut pushed).await {
                return;
            }
        }
        while rx.changed().await.is_ok() {
            let current: Option<EventSnapshot> = rx.borrow().clone();
            if let Some(snapshot) = current {
                if !push_snapshot(&writer, &snapshot, &mut pushed).await {
                    return;
                }
            }
        }
    });
}

/// 订阅方已经推送过的版本。
#[derive(Debug, Clone, Default)]
pub struct PushedVersions {
    /// 设备列表版本。
    devices: u64,
    /// 状态版本。
    status: u64,
    /// 串流会话列表版本。
    desktop: u64,
    /// 已经推过的延迟样本（**边沿事件**：跟上次一样就不重复推）。
    latency: Option<super::LatencySample>,
}

/// 把一份快照拆成「这次该推的事件」：哪一样的版本变了就推那一样。
///
/// **NDJSON 与 Web 控制台共用这一份逻辑** —— 两边各写一份的话，
/// 迟早有一边漏掉「版本没变就别推」，界面就会一直显示离线
/// （这个 bug 踩过一次，见 docs/HANDOFF.md §4.5）。
pub fn snapshot_events(snapshot: &EventSnapshot, pushed: &mut PushedVersions) -> Vec<ApiEvent> {
    let mut out = Vec::new();
    if snapshot.devices_version != pushed.devices {
        pushed.devices = snapshot.devices_version;
        out.push(ApiEvent::Devices(snapshot.devices.clone()));
    }
    if snapshot.status_version != pushed.status {
        pushed.status = snapshot.status_version;
        out.push(ApiEvent::Status(snapshot.status.clone()));
    }
    if snapshot.desktop_version != pushed.desktop {
        pushed.desktop = snapshot.desktop_version;
        out.push(ApiEvent::Desktop(snapshot.sessions.clone()));
    }
    // **延迟是边沿事件**：跟上次推的一样就不重复推（数值没变就别刷界面）。
    if snapshot.latency != pushed.latency {
        pushed.latency = snapshot.latency.clone();
        if let Some(sample) = &snapshot.latency {
            out.push(ApiEvent::DesktopLatency {
                session_id: sample.session_id.clone(),
                rtt_ms: sample.rtt_ms,
            });
        }
    }
    out
}

/// 把一份快照拆成事件推出去：哪一样的版本变了就推那一样。
///
/// 返回 `false` = 连接写失败了（订阅方没了，任务收工）。
async fn push_snapshot(
    writer: &Arc<Mutex<OwnedWriteHalf>>,
    snapshot: &EventSnapshot,
    pushed: &mut PushedVersions,
) -> bool {
    for event in snapshot_events(snapshot, pushed) {
        let response = Response::Event(event);
        if write_response(writer, &response).await.is_err() {
            return false;
        }
    }
    true
}

/// 写一行响应。
async fn write_response(writer: &Arc<Mutex<OwnedWriteHalf>>, response: &Response) -> Result<()> {
    let bytes = encode_line(response);
    let mut guard = writer.lock().await;
    guard.write_all(&bytes).await?;
    guard.flush().await?;
    Ok(())
}

// ------------------------------------------------------------------ //
// 客户端
// ------------------------------------------------------------------ //

/// 本地 API 客户端（CLI 与 Tauri 后端都用它）。
///
/// 连接建立后自带一个后台读循环：事件进 [`Client::events`] 的通道，
/// 响应进内部队列，由 [`Client::call`] 按顺序取走。
pub struct Client {
    writer: Arc<Mutex<OwnedWriteHalf>>,
    /// 串行化请求：协议是一问一答，并发调用会串味。
    call_lock: Mutex<()>,
    /// 响应队列。
    responses: Mutex<mpsc::Receiver<Response>>,
    /// 「上一次调用被取消」的标记：它留下的响应要丢掉一个。
    skip_next: Arc<AtomicBool>,
    /// 事件接收端（只能取一次）。
    events_rx: std::sync::Mutex<Option<mpsc::Receiver<ApiEvent>>>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

impl Client {
    /// 连上守护进程并握手。
    ///
    /// 守护进程没在跑 → [`ApiError::NotRunning`]；
    /// 令牌不对 → [`ApiError::Unauthorized`]（服务端直接断开）。
    pub async fn connect(addr: SocketAddr, token: &str) -> Result<Self> {
        let stream = TcpStream::connect(addr).await.map_err(|err| {
            if err.kind() == std::io::ErrorKind::ConnectionRefused {
                ApiError::NotRunning(addr)
            } else {
                ApiError::Io(err)
            }
        })?;
        let _ = stream.set_nodelay(true);
        let (read_half, write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let writer = Arc::new(Mutex::new(write_half));

        // 握手：第一行必须是 {"token":"..."}。
        {
            let mut guard = writer.lock().await;
            guard
                .write_all(&encode_line(&Handshake {
                    token: token.to_string(),
                }))
                .await?;
            guard.flush().await?;
        }
        let line = read_line_buf(&mut reader).await?;
        let Some(line) = line else {
            // 服务端一句话不说就断了 → 令牌不对的概率最大。
            return Err(ApiError::Unauthorized);
        };
        match serde_json::from_value::<Response>(line)? {
            Response::Ok { .. } => {}
            Response::Err { code, message } => return Err(ApiError::Remote { code, message }),
            Response::Event(_) => return Err(ApiError::Protocol("握手阶段收到事件".to_string())),
        }

        // 后台读循环：事件和响应分开走。
        let (response_tx, response_rx) = mpsc::channel::<Response>(RESPONSE_BUFFER);
        let (event_tx, event_rx) = mpsc::channel::<ApiEvent>(EVENT_BUFFER);
        tokio::spawn(async move {
            loop {
                let line = match read_line_buf(&mut reader).await {
                    Ok(Some(line)) => line,
                    Ok(None) => break,
                    Err(err) => {
                        tracing::debug!("本地 API 连接结束：{err}");
                        break;
                    }
                };
                let response: Response = match serde_json::from_value(line) {
                    Ok(response) => response,
                    Err(err) => {
                        tracing::warn!("本地 API 收到看不懂的一行：{err}");
                        continue;
                    }
                };
                match response {
                    Response::Event(event) => match event_tx.try_send(event) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            tracing::warn!("本地 API 事件缓冲区满了，丢掉一个事件");
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => {}
                    },
                    other => {
                        if response_tx.send(other).await.is_err() {
                            // 客户端没了。
                            break;
                        }
                    }
                }
            }
        });

        Ok(Self {
            writer,
            call_lock: Mutex::new(()),
            responses: Mutex::new(response_rx),
            skip_next: Arc::new(AtomicBool::new(false)),
            events_rx: std::sync::Mutex::new(Some(event_rx)),
        })
    }

    /// 发一个请求，等它的响应。
    ///
    /// 成功返回业务结果（`Value`）；守护进程回错误时返回
    /// [`ApiError::Remote`]（带 `code` 和 `message`）。
    pub async fn call(&self, req: Request) -> Result<Value> {
        // 声明顺序有意义：`cancel_guard` 先于 `call_lock` 被 drop，
        // 所以「我被取消了」的标记一定在锁释放之前写好。
        let _lock = self.call_lock.lock().await;
        let skip = self.skip_next.swap(false, Ordering::SeqCst);
        let mut cancel_guard = CancelGuard {
            skip_next: Arc::clone(&self.skip_next),
            written: false,
        };

        {
            let mut guard = self.writer.lock().await;
            guard.write_all(&encode_line(&req)).await?;
            guard.flush().await?;
        }
        // 请求已经写出去了：万一这次调用被取消，服务端的响应得丢掉。
        cancel_guard.written = true;

        let mut rx = self.responses.lock().await;
        let mut skip = skip;
        let response = loop {
            let response = rx.recv().await.ok_or(ApiError::Closed)?;
            if skip {
                // 上一次被取消的调用留下的响应，丢掉。
                skip = false;
                continue;
            }
            break response;
        };
        cancel_guard.written = false;

        match response {
            Response::Ok { result } => Ok(result),
            Response::Err { code, message } => Err(ApiError::Remote { code, message }),
            Response::Event(_) => Err(ApiError::Protocol("收到的是事件，不是响应".to_string())),
        }
    }

    /// 订阅事件（等价于 `call(Request::Subscribe)`）。
    pub async fn subscribe(&self) -> Result<()> {
        self.call(Request::Subscribe).await.map(|_| ())
    }

    /// 查状态（`call(Request::Status)` 的带类型版本）。
    pub async fn status(&self) -> Result<super::Status> {
        let value = self.call(Request::Status).await?;
        Ok(serde_json::from_value(value)?)
    }

    /// 查设备列表（`call(Request::Devices)` 的带类型版本）。
    pub async fn devices(&self) -> Result<Vec<super::Device>> {
        let value = self.call(Request::Devices).await?;
        Ok(serde_json::from_value(value)?)
    }

    /// 取事件接收端。
    ///
    /// **只能取一次**：第二次调用拿到的是一个已经关闭的接收端
    /// （`recv()` 立刻返回 `None`），不会 panic。
    pub fn events(&self) -> mpsc::Receiver<ApiEvent> {
        self.events_rx
            .lock()
            .expect("事件接收端的锁中毒了")
            .take()
            .unwrap_or_else(|| {
                let (_tx, rx) = mpsc::channel(1);
                rx
            })
    }
}

/// 「这次调用被取消」的守卫。
///
/// 调用被取消（future 被 drop）时，如果请求已经写出去了，
/// 守护进程还会回一个响应 —— 下一个调用必须把它丢掉，
/// 否则会拿到别人的结果。
struct CancelGuard {
    skip_next: Arc<AtomicBool>,
    written: bool,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if self.written {
            self.skip_next.store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    use super::super::DesktopSessionView;

    /// 桌面会话列表变了 → 推一条 desktop 事件；没变 → 不推。
    #[test]
    fn 桌面会话变化才推事件() {
        let mut snapshot = EventSnapshot::default();
        let mut pushed = PushedVersions::default();
        assert!(snapshot_events(&snapshot, &mut pushed).is_empty());

        snapshot.sessions = vec![DesktopSessionView {
            session_id: "s1".into(),
            peer: "node.aaaa".into(),
            role: "viewer".into(),
            state: "open".into(),
            reason: None,
            w: Some(1920),
            h: Some(1080),
            fps: Some(30),
            monitors: Vec::new(),
            rtt_ms: None,
            host_stats: None,
            fps_actual: None,
            bitrate_kbps_actual: None,
            loss_percent: None,
            frame_delay_ms: None,
        }];
        snapshot.desktop_version = 1;
        let events = snapshot_events(&snapshot, &mut pushed);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], ApiEvent::Desktop(_)));

        // 版本没变 → 不再推。
        assert!(snapshot_events(&snapshot, &mut pushed).is_empty());
    }

    /// **延迟是边沿事件**：测到就推一次，数值没变就不重复推。
    #[test]
    fn 延迟变了才推延迟事件() {
        use super::super::LatencySample;
        let mut snapshot = EventSnapshot::default();
        let mut pushed = PushedVersions::default();
        // 没有样本 → 不推。
        assert!(snapshot_events(&snapshot, &mut pushed).is_empty());

        snapshot.latency = Some(LatencySample {
            session_id: "s1".into(),
            rtt_ms: 12.5,
        });
        let events = snapshot_events(&snapshot, &mut pushed);
        assert_eq!(events.len(), 1);
        match &events[0] {
            ApiEvent::DesktopLatency { session_id, rtt_ms } => {
                assert_eq!(session_id, "s1");
                assert_eq!(*rtt_ms, 12.5);
            }
            other => panic!("要的是延迟事件：{other:?}"),
        }

        // 同一个样本 → 不重复推。
        assert!(snapshot_events(&snapshot, &mut pushed).is_empty());

        // 新的样本 → 再推一次。
        snapshot.latency = Some(LatencySample {
            session_id: "s1".into(),
            rtt_ms: 13.0,
        });
        let events = snapshot_events(&snapshot, &mut pushed);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], ApiEvent::DesktopLatency { .. }));
    }

    /// 设备列表与状态的推送语义不受影响。
    #[test]
    fn 加了桌面槽不影响设备与状态事件() {
        let snapshot = EventSnapshot {
            devices_version: 1,
            status_version: 1,
            desktop_version: 1,
            ..Default::default()
        };
        let mut pushed = PushedVersions::default();
        let events = snapshot_events(&snapshot, &mut pushed);
        assert_eq!(events.len(), 3);
    }

    /// 快照拆事件：**版本没变的不推**（NDJSON 与 Web 控制台共用这一份）。
    #[test]
    fn snapshot_events_only_pushes_what_changed() {
        let snapshot = EventSnapshot {
            devices: Vec::new(),
            devices_version: 3,
            status: sample_status(),
            status_version: 7,
            ..Default::default()
        };
        let mut pushed = PushedVersions::default();

        let first = snapshot_events(&snapshot, &mut pushed);
        assert_eq!(first.len(), 2, "第一次要把两样都推出去");
        assert!(matches!(first[0], ApiEvent::Devices(_)));
        assert!(matches!(first[1], ApiEvent::Status(_)));

        // 版本没变 → 一条都不推。
        assert!(snapshot_events(&snapshot, &mut pushed).is_empty());

        // 只有状态变了 → 只推状态。
        let mut changed = snapshot.clone();
        changed.status_version = 8;
        let events = snapshot_events(&changed, &mut pushed);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], ApiEvent::Status(_)));
    }

    /// 回显处理器：把请求的方法名回给客户端，事件从 watch 里来。
    struct EchoHandler {
        events: watch::Sender<Option<EventSnapshot>>,
    }

    #[async_trait]
    impl ApiHandler for EchoHandler {
        async fn call(&self, req: Request) -> Result<Value, (String, String)> {
            let method = match &req {
                Request::Status => "status",
                Request::Join { .. } => "join",
                Request::Leave => "leave",
                Request::Devices => "devices",
                Request::Login { .. } => "login",
                Request::Register { .. } => "register",
                Request::Logout => "logout",
                Request::Account => "account",
                Request::SetAlias { .. } => "set_alias",
                Request::RenameDevice { .. } => "rename_device",
                Request::RemoveDevice { .. } => "remove_device",
                Request::Forward { .. } => "forward",
                Request::ForwardList => "forward_list",
                Request::ForwardRemove { .. } => "forward_remove",
                Request::ForwardPolicy => "forward_policy",
                Request::SetForwardPolicy { .. } => "set_forward_policy",
                Request::Subscribe => "subscribe",
                Request::FirewallStatus => "firewall_status",
                Request::EnsureFirewall => "ensure_firewall",
                Request::Doctor => "doctor",
                Request::SupportBundle { .. } => "support_bundle",
                Request::SpeedTest { .. } => "speed_test",
                Request::Resolve { .. } => "resolve",
                Request::Networks => "networks",
                Request::CreateNetwork { .. } => "create_network",
                Request::JoinNetwork { .. } => "join_network",
                Request::LeaveNetwork { .. } => "leave_network",
                Request::SwitchNetwork { .. } => "switch_network",
                Request::SwitchToPersonalRoom => "switch_to_personal_room",
                Request::Service { .. } => "service",
                Request::DesktopHostRegister { .. } => "desktop_host_register",
                Request::DesktopHostUnregister => "desktop_host_unregister",
                Request::DesktopSessionOpen { .. } => "desktop_session_open",
                Request::DesktopSessionInput { .. } => "desktop_session_input",
                Request::DesktopSessionKeyframe { .. } => "desktop_session_keyframe",
                Request::DesktopSessionFeedback { .. } => "desktop_session_feedback",
                Request::DesktopSessionDisplay { .. } => "desktop_session_display",
                Request::DesktopSessionDisplayMode { .. } => "desktop_session_display_mode",
                Request::DesktopSessionClose { .. } => "desktop_session_close",
                Request::DesktopSessionPing { .. } => "desktop_session_ping",
                Request::DesktopStatus => "desktop_status",
            };
            Ok(json!({ "echo": method }))
        }

        fn events(&self) -> watch::Receiver<Option<EventSnapshot>> {
            self.events.subscribe()
        }
    }

    struct Echo {
        addr: SocketAddr,
        token: String,
        events: watch::Sender<Option<EventSnapshot>>,
    }

    async fn spawn_echo() -> Echo {
        let (events, _rx) = watch::channel::<Option<EventSnapshot>>(None);
        let handler = Arc::new(EchoHandler {
            events: events.clone(),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let token = "test-token".to_string();
        let token_for_server = token.clone();
        tokio::spawn(async move {
            let _ = serve_with_listener(listener, &token_for_server, handler).await;
        });
        Echo {
            addr,
            token,
            events,
        }
    }

    fn sample_status() -> super::super::Status {
        super::super::Status {
            joined: true,
            room: Some("客厅".to_string()),
            node_id: "node.0123456789abcdef".to_string(),
            alias: "客厅 PC".to_string(),
            vip: Some("100.66.0.2".parse().unwrap()),
            public: Some("203.0.113.7:41234".parse().unwrap()),
            tun: Some(super::super::TunStatus {
                iface: "meshlink0".to_string(),
                addr: "100.66.0.1".parse().unwrap(),
                mtu: 1420,
            }),
            conflict: None,
            version: env!("CARGO_PKG_VERSION").to_string(),
            logged_in: true,
            firewall: None,
            join_rejected: None,
            network_id: None,
            server_connected: None,
            account: Some(super::super::AccountInfo {
                account_id: "acct.0123456789abcdef".to_string(),
                username: "alice".to_string(),
                device_id: "node.0123456789abcdef".to_string(),
                device_name: "客厅 PC".to_string(),
            }),
        }
    }

    #[tokio::test]
    async fn client_server_roundtrip_over_loopback() {
        let echo = spawn_echo().await;
        let client = Client::connect(echo.addr, &echo.token).await.unwrap();

        let value = client.call(Request::Status).await.unwrap();
        assert_eq!(value["echo"], "status");

        let value = client.call(Request::Devices).await.unwrap();
        assert_eq!(value["echo"], "devices");

        let value = client
            .call(Request::Join {
                server: "1.2.3.4:7000".to_string(),
                room: "客厅".to_string(),
                alias: "客厅 PC".to_string(),
            })
            .await
            .unwrap();
        assert_eq!(value["echo"], "join");
    }

    #[tokio::test]
    async fn wrong_token_is_rejected() {
        let echo = spawn_echo().await;
        let result =
            tokio::time::timeout(Duration::from_secs(2), Client::connect(echo.addr, "wrong")).await;
        assert!(result.is_ok(), "令牌不对时必须超时内有结论，不能干等");
        let err = result.unwrap().expect_err("令牌不对必须被拒");
        assert!(
            matches!(
                err,
                ApiError::Unauthorized | ApiError::Closed | ApiError::Protocol(_)
            ),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn events_are_pushed_to_subscribers() {
        let echo = spawn_echo().await;
        let client = Client::connect(echo.addr, &echo.token).await.unwrap();
        client.call(Request::Subscribe).await.unwrap();

        echo.events.send_replace(Some(EventSnapshot {
            devices: Vec::new(),
            devices_version: 0,
            status: sample_status(),
            status_version: 1,
            ..Default::default()
        }));

        let mut events = client.events();
        match tokio::time::timeout(Duration::from_secs(2), events.recv()).await {
            Ok(Some(ApiEvent::Status(status))) => {
                assert_eq!(status.alias, "客厅 PC");
                assert_eq!(status.tun.unwrap().iface, "meshlink0");
            }
            other => panic!("没收到事件：{other:?}"),
        }
    }

    #[tokio::test]
    async fn device_events_are_pushed_too() {
        let echo = spawn_echo().await;
        let client = Client::connect(echo.addr, &echo.token).await.unwrap();
        client.call(Request::Subscribe).await.unwrap();

        let device = super::super::Device {
            id: "node.0123456789abcdef".to_string(),
            alias: "书房".to_string(),
            vip: Some("100.66.0.3".parse().unwrap()),
            online: true,
            path: Some("direct".to_string()),
            path_family: None,
            rtt_ms: None,
            tx_bytes: 0,
            rx_bytes: 0,
            is_self: false,
        };
        echo.events.send_replace(Some(EventSnapshot {
            devices: vec![device],
            devices_version: 1,
            status: sample_status(),
            status_version: 0,
            ..Default::default()
        }));

        let mut events = client.events();
        match tokio::time::timeout(Duration::from_secs(2), events.recv()).await {
            Ok(Some(ApiEvent::Devices(devices))) => {
                assert_eq!(devices.len(), 1);
                assert_eq!(devices[0].alias, "书房");
                assert_eq!(devices[0].vip.unwrap().to_string(), "100.66.0.3");
            }
            other => panic!("没收到设备事件：{other:?}"),
        }
    }

    /// 设备列表与状态**同一次发布**里都变了 → 两条事件都要送到订阅方。
    ///
    /// 以前守护进程用一个 `watch` 槽位推事件，而 `watch` 只保留最新一条：
    /// 先推的设备列表会被紧随其后的状态覆盖 → 订阅方只收到状态，
    /// 设备列表从此不再更新（界面就一直显示「离线」，但其实能 ping 通）。
    #[tokio::test]
    async fn 设备列表与状态一起变时两条事件都送到() {
        let echo = spawn_echo().await;
        let client = Client::connect(echo.addr, &echo.token).await.unwrap();
        client.call(Request::Subscribe).await.unwrap();
        let mut events = client.events();

        let device = super::super::Device {
            id: "node.0123456789abcdef".to_string(),
            alias: "书房".to_string(),
            vip: Some("100.66.0.3".parse().unwrap()),
            online: true,
            path: Some("direct".to_string()),
            path_family: None,
            rtt_ms: None,
            tx_bytes: 0,
            rx_bytes: 0,
            is_self: false,
        };
        // 一次发布：两样都变了。
        echo.events.send_replace(Some(EventSnapshot {
            devices: vec![device],
            devices_version: 1,
            status: sample_status(),
            status_version: 1,
            ..Default::default()
        }));

        // 两条都要到（顺序不拘）。
        let mut kinds: Vec<&'static str> = Vec::new();
        for _ in 0..2 {
            let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
                .await
                .expect("超时没收到事件")
                .expect("事件流关了");
            kinds.push(match event {
                ApiEvent::Devices(_) => "devices",
                ApiEvent::Status(_) => "status",
                ApiEvent::Desktop(_) => "desktop",
                ApiEvent::DesktopLatency { .. } => "desktop_latency",
            });
        }
        assert!(
            kinds.contains(&"devices") && kinds.contains(&"status"),
            "设备列表与状态都要送到：{kinds:?}"
        );
    }

    /// 只有设备列表变了 → 只推设备列表事件（状态不变就不重复推）。
    #[tokio::test]
    async fn 只有设备列表变时只推设备列表事件() {
        let echo = spawn_echo().await;
        let client = Client::connect(echo.addr, &echo.token).await.unwrap();
        client.call(Request::Subscribe).await.unwrap();
        let mut events = client.events();

        // 先发一份基线（状态版本 1，设备版本 1）。
        echo.events.send_replace(Some(EventSnapshot {
            devices: Vec::new(),
            devices_version: 1,
            status: sample_status(),
            status_version: 1,
            ..Default::default()
        }));
        // 订阅时的现值：两条都要到。
        let first = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("超时没收到事件")
            .expect("事件流关了");
        let second = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("超时没收到第二条事件")
            .expect("事件流关了");
        let kinds = [&first, &second]
            .iter()
            .map(|e| match e {
                ApiEvent::Devices(_) => "devices",
                ApiEvent::Status(_) => "status",
                ApiEvent::Desktop(_) => "desktop",
                ApiEvent::DesktopLatency { .. } => "desktop_latency",
            })
            .collect::<Vec<_>>();
        assert!(
            kinds.contains(&"devices") && kinds.contains(&"status"),
            "订阅时要把当前值都推给订阅方：{kinds:?}"
        );

        // 接着只有设备列表变了（状态版本不变）。
        echo.events.send_replace(Some(EventSnapshot {
            devices: vec![super::super::Device {
                id: "node.0123456789abcdef".to_string(),
                alias: "书房".to_string(),
                vip: Some("100.66.0.3".parse().unwrap()),
                online: true,
                path: Some("direct".to_string()),
                path_family: None,
                rtt_ms: None,
                tx_bytes: 0,
                rx_bytes: 0,
                is_self: false,
            }],
            devices_version: 2,
            status: sample_status(),
            status_version: 1,
            ..Default::default()
        }));
        let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("超时没收到事件")
            .expect("事件流关了");
        match event {
            ApiEvent::Devices(devices) => assert_eq!(devices.len(), 1, "推的是新的设备列表"),
            other => panic!("状态没变，不该再推状态事件：{other:?}"),
        }
    }

    #[tokio::test]
    async fn read_line_returns_none_at_eof() {
        let mut empty: &[u8] = b"";
        assert!(read_line(&mut empty).await.unwrap().is_none());

        let mut two: &[u8] = b"{\"a\":1}\n{\"b\":2}\n";
        assert_eq!(read_line(&mut two).await.unwrap().unwrap()["a"], 1);
        assert_eq!(read_line(&mut two).await.unwrap().unwrap()["b"], 2);
        assert!(read_line(&mut two).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn encode_line_ends_with_newline_and_roundtrips() {
        let bytes = encode_line(&json!({ "method": "status" }));
        assert_eq!(bytes.last(), Some(&b'\n'), "行必须以 '\\n' 结尾");
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert_eq!(text.matches('\n').count(), 1, "一行只能有一个换行");

        let mut slice: &[u8] = &bytes;
        let value = read_line(&mut slice).await.unwrap().unwrap();
        assert_eq!(value["method"], "status");
        assert!(read_line(&mut slice).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn buf_reader_read_line_returns_none_at_eof() {
        let mut reader = BufReader::new(&b"{\"a\":1}\n"[..]);
        assert_eq!(read_line_buf(&mut reader).await.unwrap().unwrap()["a"], 1);
        assert!(read_line_buf(&mut reader).await.unwrap().is_none());
    }

    #[test]
    fn request_json_matches_frontend_contract() {
        assert_eq!(
            serde_json::to_value(Request::Status).unwrap(),
            json!({ "method": "status" })
        );
        assert_eq!(
            serde_json::to_value(Request::Leave).unwrap(),
            json!({ "method": "leave" })
        );
        assert_eq!(
            serde_json::to_value(Request::Devices).unwrap(),
            json!({ "method": "devices" })
        );
        assert_eq!(
            serde_json::to_value(Request::Subscribe).unwrap(),
            json!({ "method": "subscribe" })
        );
        assert_eq!(
            serde_json::to_value(Request::Join {
                server: "1.2.3.4:7000".to_string(),
                room: "客厅".to_string(),
                alias: "客厅 PC".to_string(),
            })
            .unwrap(),
            json!({
                "method": "join",
                "params": { "server": "1.2.3.4:7000", "room": "客厅", "alias": "客厅 PC" }
            })
        );
        assert_eq!(
            serde_json::to_value(Request::SetAlias {
                alias: "书房".to_string()
            })
            .unwrap(),
            json!({ "method": "set_alias", "params": { "alias": "书房" } })
        );
        assert_eq!(
            serde_json::to_value(Request::Forward {
                listen: "0.0.0.0:9000".parse().unwrap(),
                peer: "node.0123456789abcdef".to_string(),
                target: "127.0.0.1:3389".parse().unwrap(),
            })
            .unwrap(),
            json!({
                "method": "forward",
                "params": {
                    "listen": "0.0.0.0:9000",
                    "peer": "node.0123456789abcdef",
                    "target": "127.0.0.1:3389"
                }
            })
        );
    }

    #[test]
    fn request_deserializes_frontend_json() {
        let req: Request = serde_json::from_str(
            r#"{"method":"join","params":{"server":"s:1","room":"r","alias":"a"}}"#,
        )
        .unwrap();
        assert_eq!(
            req,
            Request::Join {
                server: "s:1".to_string(),
                room: "r".to_string(),
                alias: "a".to_string()
            }
        );

        let req: Request = serde_json::from_str(r#"{"method":"status"}"#).unwrap();
        assert_eq!(req, Request::Status);

        let req: Request = serde_json::from_str(r#"{"method":"subscribe"}"#).unwrap();
        assert_eq!(req, Request::Subscribe);
    }

    #[test]
    fn response_json_matches_frontend_contract() {
        assert_eq!(
            serde_json::to_value(Response::Ok {
                result: json!({ "joined": false })
            })
            .unwrap(),
            json!({ "type": "ok", "result": { "joined": false } })
        );
        assert_eq!(
            serde_json::to_value(Response::Err {
                code: "not_joined".to_string(),
                message: "还没有加入网络".to_string()
            })
            .unwrap(),
            json!({ "type": "err", "code": "not_joined", "message": "还没有加入网络" })
        );
        assert_eq!(
            serde_json::to_value(Response::Event(ApiEvent::Devices(vec![]))).unwrap(),
            json!({ "type": "event", "result": { "type": "devices", "devices": [] } })
        );

        let event =
            serde_json::to_value(Response::Event(ApiEvent::Status(sample_status()))).unwrap();
        assert_eq!(event["type"], "event");
        assert_eq!(event["result"]["type"], "status");
        assert_eq!(event["result"]["status"]["alias"], "客厅 PC");
        assert_eq!(event["result"]["status"]["vip"], "100.66.0.2");
        assert_eq!(event["result"]["status"]["public"], "203.0.113.7:41234");
        assert_eq!(event["result"]["status"]["tun"]["mtu"], 1420);
        assert!(event["result"]["status"]["conflict"].is_null());
    }

    #[test]
    fn response_deserializes_frontend_json() {
        let response: Response =
            serde_json::from_str(r#"{"type":"ok","result":{"joined":true}}"#).unwrap();
        assert_eq!(
            response,
            Response::Ok {
                result: json!({ "joined": true })
            }
        );

        let response: Response =
            serde_json::from_str(r#"{"type":"err","code":"api","message":"boom"}"#).unwrap();
        assert_eq!(
            response,
            Response::Err {
                code: "api".to_string(),
                message: "boom".to_string()
            }
        );

        let response: Response = serde_json::from_str(
            r#"{"type":"event","result":{"type":"devices","devices":[{"id":"node.1","alias":"a","vip":null,"online":true,"path":null,"is_self":true}]}}"#,
        )
        .unwrap();
        match response {
            Response::Event(ApiEvent::Devices(devices)) => {
                assert_eq!(devices.len(), 1);
                assert_eq!(devices[0].id, "node.1");
                assert!(devices[0].vip.is_none());
                assert!(devices[0].is_self);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[tokio::test]
    async fn remote_error_is_reported_with_code() {
        struct FailingHandler;
        #[async_trait]
        impl ApiHandler for FailingHandler {
            async fn call(&self, _req: Request) -> Result<Value, (String, String)> {
                Err(("not_joined".to_string(), "还没有加入网络".to_string()))
            }
            fn events(&self) -> watch::Receiver<Option<EventSnapshot>> {
                let (_tx, rx) = watch::channel(None);
                rx
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = serve_with_listener(listener, "t", Arc::new(FailingHandler)).await;
        });

        let client = Client::connect(addr, "t").await.unwrap();
        let err = client.call(Request::Status).await.unwrap_err();
        match err {
            ApiError::Remote { code, message } => {
                assert_eq!(code, "not_joined");
                assert_eq!(message, "还没有加入网络");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[tokio::test]
    async fn connecting_to_nothing_reports_not_running() {
        // 先占住端口再放开，保证这个端口现在没人听。
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let err = Client::connect(addr, "t").await.unwrap_err();
        assert!(
            matches!(err, ApiError::NotRunning(_) | ApiError::Io(_)),
            "unexpected: {err}"
        );
    }
}
