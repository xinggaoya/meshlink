//! 被控宿主的**登记与会话供给**。
//!
//! ## 流程
//!
//! ```text
//! 桌面端启动
//!   → 向守护进程登记（NDJSON API 的 desktop_host_register）
//!   → 拿到 host_port 与一次性 host_token
//!   → ① 控制长连接：{"token","role":"control"}，一直开着 —— 它断了守护进程就知道宿主下线
//!   → ② 预连池：保持 N 条「已连好、已送令牌」的桥连接排在守护进程队列里
//!   → 每条被配给会话的桥连接 = 一个 Host::serve（抓屏器在**认领时**才建）
//! ```
//!
//! ## 真机踩过的三个坑
//!
//! 1. **串行 serve**：会话期间没人补连桥连接，下一次连接报「没有可用的桌面宿主」
//!    → 供给与服务拆成并发任务，每条桥连接独立跑。
//! 2. **建宿主失败毫秒级重试**：抓屏器建不起来时日志瞬间几 MB
//!    → 退避 + **不在预连阶段建抓屏器**，只有真正被配给会话才建。
//! 3. **登记连接断开即宿主下线**：以前登记走 NDJSON 的 `Client`（命令结束就断）
//!    → 现在有一条**专门的控制长连接**，由它承担「我还在」的语义。

use std::sync::Arc;
use std::time::Duration;

use meshlink_core::api;
use meshlink_core::error::{Error, Result};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::Semaphore;

/// 预连的桥连接数（会话数上限 + 备用）。
///
/// 与守护进程侧的 `PENDING_BRIDGES` 对齐：**本期只允许一个会话**，
/// 多备几条是为了「上一条还在收尾、下一条已经来了」时不用等。
const PRECONNECT: usize = 2;

/// 登记结果。
#[derive(Debug, Clone)]
pub struct Registration {
    /// 宿主端口。
    pub host_port: u16,
    /// 一次性令牌。
    pub host_token: String,
}

/// 本进程所在的**会话 ID**（`ProcessIdToSessionId`）。
///
/// 安全桌面 helper 必须起在这个会话里 —— 守护进程在 Session 0，
/// 拿不到用户会话的桌面。
#[cfg(windows)]
pub fn current_session_id() -> u32 {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    unsafe {
        let mut session = 0u32;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut session).is_err() {
            return 0;
        }
        session
    }
}

/// 非 Windows 上没有会话的概念（桌面端只被控，但协议要对齐）。
#[cfg(not(windows))]
pub fn current_session_id() -> u32 {
    0
}

/// 向守护进程登记被控宿主。
pub async fn register(client: &meshlink_core::api::ndjson::Client) -> Result<Registration> {
    // **能力位**：显示模式切换默认关 —— 用户在本地打开了才带上。
    let mut caps_bits = 0u32;
    if super::settings::Settings::load().allow_display_mode {
        caps_bits |= meshlink_core::desktop::frame::caps::DISPLAY_MODE;
    }
    // **隐私屏**：能力恒定有（开关是运行时的状态，不是能力本身）。
    caps_bits |= meshlink_core::desktop::frame::caps::PRIVACY_SCREEN;
    let caps = api::DesktopHostCaps {
        encoder: "openh264".to_string(),
        monitors: 0,
        capture: capture_name().to_string(),
        // 安全桌面 helper 必须起在这个会话里。
        session_id: current_session_id(),
        // 能力位（显示模式等）。
        caps: caps_bits,
    };
    // **顺便告诉守护进程自己在哪**：万一崩了，它能按这个路径把我们拉起来
    // （只有安装包里的那一份才会被拉，见守护进程的 `desktop::relaunch`）。
    let exe_path = std::env::current_exe()
        .ok()
        .map(|path| path.display().to_string());
    let result = client
        .call(api::Request::DesktopHostRegister { caps, exe_path })
        .await
        .map_err(|err| Error::Other(format!("登记桌面宿主失败：{err}")))?;
    let host_port = result
        .get("host_port")
        .and_then(|value| value.as_u64())
        .ok_or_else(|| Error::Other("守护进程没给宿主端口".to_string()))?
        as u16;
    let host_token = result
        .get("host_token")
        .and_then(|value| value.as_str())
        .ok_or_else(|| Error::Other("守护进程没给宿主令牌".to_string()))?
        .to_string();
    Ok(Registration {
        host_port,
        host_token,
    })
}

/// **退出前**告诉守护进程「这次是我自己走的」。
///
/// 守护进程分不清「桌面端崩了」和「用户从托盘退出了」（两者都是控制连接断开）；
/// 主动退出时先发一条 `desktop_host_unregister`，它就不会当崩溃把我们再拉起来。
///
/// 在退出的回调里跑（没有 tokio 上下文），所以自带一个一次性的小运行时，并且限时 ——
/// 守护进程不在就当没这回事，绝不拖慢退出。
pub fn announce_exit() {
    use std::time::Duration;
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => return,
    };
    runtime.block_on(async {
        let token = match crate::state::api_token() {
            Ok(token) => token,
            Err(_) => return,
        };
        let Ok(Ok(client)) = tokio::time::timeout(
            Duration::from_millis(400),
            meshlink_core::api::ndjson::Client::connect(crate::state::api_addr(), &token),
        )
        .await
        else {
            return;
        };
        let _ = tokio::time::timeout(
            Duration::from_millis(400),
            client.call(api::Request::DesktopHostUnregister),
        )
        .await;
    });
}

/// 被控宿主的**常驻循环**：一直跑到 `shutdown` 变真。
///
/// 三件事并发跑：
///
/// 1. **控制连接**：保持一条 `role=control` 的长连接，断了就重连；
/// 2. **供给**：让守护进程手里的预连桥连接保持在 [`PRECONNECT`] 条；
/// 3. **服务**：每配给一条桥连接，起一个会话任务（`Host::serve`）。
///
/// **登记失效（守护进程重启）**时由调用方重新登记再调一次本函数。
pub async fn run_host_loop<F>(
    registration: Registration,
    shutdown: tokio::sync::watch::Receiver<bool>,
    mut on_registered: F,
) where
    F: FnMut(bool) + Send + 'static,
{
    on_registered(true);

    // 控制长连接任务。
    //
    // **必须看 shutdown**：守护进程重启后调用方会 abort 本函数，
    // 但 `tokio::spawn` 出来的子任务**不受父任务的 abort 影响** ——
    // 不看信号的话，它会一直拿**旧端口**重连，日志里每两秒刷一次
    // 「控制连接失败（稍后重试）」。
    let ctrl_registration = registration.clone();
    let mut ctrl_shutdown = shutdown.clone();
    tokio::spawn(async move {
        loop {
            if *ctrl_shutdown.borrow() {
                break;
            }
            match connect_control(&ctrl_registration).await {
                Ok(stream) => {
                    // 一直读到对端关闭（守护进程重启 / 退出）。
                    let mut sink = [0u8; 16];
                    let mut stream = stream;
                    loop {
                        match stream.read(&mut sink).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!("控制连接失败（稍后重试）：{err}");
                }
            }
            if !nap_or_shutdown(&mut ctrl_shutdown, Duration::from_secs(2)).await {
                break;
            }
        }
    });

    // 预连桥连接的许可：**最多同时存在 PRECONNECT 条**（已排队 + 正在会话里）。
    //
    // 每条桥连接从连上到会话结束都占着一个许可 —— 这样「排队里的 + 会话里的」
    // 总数恒等于 PRECONNECT，不会因为会话占着连接而无限补连。
    let permits = Arc::new(Semaphore::new(PRECONNECT));
    type Claimed = (TcpStream, tokio::sync::OwnedSemaphorePermit);
    let (session_tx, mut session_rx) = tokio::sync::mpsc::channel::<Claimed>(PRECONNECT.max(1));

    // 供给任务：持续把预连桥连接补到 PRECONNECT 条。
    //
    // 同样**要看 shutdown**（见上面控制任务的说明）：守护进程重启后，
    // 旧登记的端口已经作废，不停掉的话这里会一直连旧端口刷警告。
    let supply_registration = registration.clone();
    let supply_permits = permits.clone();
    let mut supply_shutdown = shutdown.clone();
    tokio::spawn(async move {
        loop {
            if *supply_shutdown.borrow() {
                break;
            }
            // 先拿一个许可再连（拿不到 = 已经够了，等会话结束归还）。
            let permit = match supply_permits.clone().acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => break,
            };
            let stream = match connect_bridge(&supply_registration).await {
                Ok(stream) => stream,
                Err(err) => {
                    tracing::warn!("连宿主端口失败（稍后重试）：{err}");
                    // 连不上就把许可还回去，否则退避期间许可全被占着。
                    drop(permit);
                    if !nap_or_shutdown(&mut supply_shutdown, Duration::from_secs(2)).await {
                        break;
                    }
                    continue;
                }
            };
            if session_tx.send((stream, permit)).await.is_err() {
                break;
            }
        }
    });

    // 服务任务：每条桥连接一个「读首帧认领 → 建宿主 → 跑会话」。
    // 许可随 `claimed` 一起 move 进任务，任务结束自动归还。
    let session_registration = registration.clone();
    let mut service_shutdown = shutdown.clone();
    loop {
        // 守护进程重启 / 宿主下线 → 停。
        if *service_shutdown.borrow() {
            break;
        }
        let claimed = tokio::select! {
            claimed = session_rx.recv() => match claimed {
                Some(claimed) => claimed,
                None => break,
            },
            changed = service_shutdown.changed() => {
                if changed.is_err() || *service_shutdown.borrow() {
                    break;
                }
                continue;
            }
        };
        let mut shutdown = shutdown.clone();
        let registration = session_registration.clone();
        tokio::spawn(async move {
            let (stream, _permit) = claimed;
            if let Err(err) = serve_claimed_bridge(stream, &mut shutdown, &registration).await {
                tracing::debug!("串流会话结束：{err}");
            }
        });
    }
}

/// 睡一会儿，或者被 `shutdown` 打断。
///
/// 返回 `false` 表示「该停了」（shutdown 变真，或者发送端没了）。
///
/// **为什么要它**：退避的 `sleep` 原来是不设防的 —— 守护进程重启后
/// 调用方 abort 了外层任务，可这些子任务还在跑，于是每两秒醒一次去连
/// **已经作废的旧端口**，日志里一直刷「连接被拒绝」。
async fn nap_or_shutdown(shutdown: &mut tokio::sync::watch::Receiver<bool>, dur: Duration) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(dur) => !*shutdown.borrow(),
        changed = shutdown.changed() => {
            if changed.is_err() {
                return false;
            }
            !*shutdown.borrow()
        }
    }
}

/// 被配给会话的桥连接：读 `Hello` → 建宿主（此时才建抓屏器）→ 跑会话。
async fn serve_claimed_bridge(
    mut stream: TcpStream,
    shutdown: &mut tokio::sync::watch::Receiver<bool>,
    registration: &Registration,
) -> Result<()> {
    use meshlink_core::desktop::frame::read_frame;
    // 先读首帧（主控端的 Hello）—— 没读到就说明守护进程只是把连接收下了。
    let first = tokio::select! {
        _ = shutdown.changed() => return Ok(()),
        frame = read_frame(&mut stream) => frame?,
    };
    let hello = super::host::Host::parse_hello_frame(&first)?;
    // **认领了才建宿主**（抓屏器只在真正有会话时建，失败才值得退避）。
    let mut host = super::host::Host::for_hello(&hello).await?;
    // **控制桥**（2026-12-02）：主控端声明了控制通道能力位就单连一条。
    //
    // **为什么要有**：控制帧（光标 / 分辨率回执 / Pong）要和视频**分开排队** ——
    // 挤在同一条桥上时，它们要排在已经写出去的视频字节后面
    // （慢链路上实测往返延迟 0.4 秒 ~ 4.6 秒）。这就是「光标卡顿」的根因。
    //
    // **老主控端不会声明那个能力位** ⇒ 不连控制桥 ⇒ 行为与今天一致。
    let control = if hello.caps & meshlink_core::desktop::frame::caps::CONTROL_CHANNEL != 0 {
        match connect_control_session(registration).await {
            Ok(stream) => {
                tracing::info!("控制桥已连上");
                Some(stream)
            }
            Err(err) => {
                tracing::warn!("控制桥没连上（控制帧退回主桥）：{err}");
                None
            }
        }
    } else {
        None
    };
    // 接上安全桌面通道（`role=secure`）—— 守护进程那边 helper 可能还没连上管道，
    // 所以重试几秒。连不上不算致命（正常桌面用不到它）。
    match connect_secure(registration).await {
        Ok(secure_stream) => host.attach_secure(secure_stream),
        Err(err) => tracing::info!("安全桌面通道没连上（不影响正常桌面）：{err}"),
    }
    host.serve_with_hello(stream, hello, control).await
}

/// 连一条 `role=secure` 的通道（首行送令牌 + role=secure）。
///
/// 守护进程要等 helper 先连上命名管道，所以这里**重试几秒**。
async fn connect_secure(registration: &Registration) -> Result<TcpStream> {
    let mut last = Error::Other("还没试".to_string());
    for attempt in 0..15u64 {
        match try_connect_secure(registration).await {
            Ok(stream) => return Ok(stream),
            Err(err) => {
                last = err;
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        tracing::debug!("安全桌面通道第 {attempt} 次连接失败，重试");
    }
    Err(last)
}

/// 试连一次 `role=secure`。
async fn try_connect_secure(registration: &Registration) -> Result<TcpStream> {
    let mut stream = TcpStream::connect(("127.0.0.1", registration.host_port))
        .await
        .map_err(|err| Error::Other(format!("连宿主端口失败：{err}")))?;
    let handshake = format!(
        "{{\"token\":\"{}\",\"role\":\"secure\"}}\n",
        registration.host_token
    );
    stream.write_all_handshake(handshake.as_bytes()).await?;
    Ok(stream)
}

/// 连一条**控制桥**（首行送令牌 + role=session-control）。
///
/// 控制帧专用的一条桥：与视频桥分开排队，控制帧才不用排在视频字节后面。
async fn connect_control_session(registration: &Registration) -> Result<TcpStream> {
    let mut stream = connect_bridge_raw(registration).await?;
    let handshake = format!(
        "{{\"token\":\"{}\",\"role\":\"session-control\"}}\n",
        registration.host_token
    );
    stream.write_all_handshake(handshake.as_bytes()).await?;
    Ok(stream)
}

/// 连一条控制长连接（首行送令牌 + role=control）。
async fn connect_control(registration: &Registration) -> Result<TcpStream> {
    let mut stream = TcpStream::connect(("127.0.0.1", registration.host_port))
        .await
        .map_err(|err| Error::Other(format!("连宿主端口失败：{err}")))?;
    let handshake = format!(
        "{{\"token\":\"{}\",\"role\":\"control\"}}\n",
        registration.host_token
    );
    stream.write_all_handshake(handshake.as_bytes()).await?;
    Ok(stream)
}

/// 连一条桥连接（首行送令牌）。
async fn connect_bridge(registration: &Registration) -> Result<TcpStream> {
    let mut stream = connect_bridge_raw(registration).await?;
    let handshake = format!("{{\"token\":\"{}\"}}\n", registration.host_token);
    stream.write_all_handshake(handshake.as_bytes()).await?;
    Ok(stream)
}

/// **桥接 socket 的发送缓冲**（字节）。
///
/// 缓冲越小，桌面端这边积压的视频越少 —— 控制帧（分辨率回执 / 延迟应答）
/// 就不用排在几百 KB 的视频后面（实测延迟 9.3 秒）。
const BRIDGE_SOCK_BUF: u32 = 32 * 1024;

/// 连一条桥连接（**发送缓冲调小**）。
async fn connect_bridge_raw(registration: &Registration) -> Result<TcpStream> {
    let socket = tokio::net::TcpSocket::new_v4()
        .map_err(|err| Error::Other(format!("建桥接 socket 失败：{err}")))?;
    socket
        .set_send_buffer_size(BRIDGE_SOCK_BUF)
        .map_err(|err| Error::Other(format!("设桥接 socket 发送缓冲失败：{err}")))?;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], registration.host_port));
    let stream = socket
        .connect(addr)
        .await
        .map_err(|err| Error::Other(format!("连宿主端口失败：{err}")))?;
    Ok(stream)
}

/// 把握手行写出去（失败统一报「送宿主令牌失败」）。
trait WriteHandshake {
    async fn write_all_handshake(&mut self, bytes: &[u8]) -> Result<()>;
}

impl WriteHandshake for TcpStream {
    async fn write_all_handshake(&mut self, bytes: &[u8]) -> Result<()> {
        use tokio::io::AsyncWriteExt;
        self.write_all(bytes)
            .await
            .map_err(|err| Error::Other(format!("送宿主令牌失败：{err}")))
    }
}

/// 本机的采集方式名字（登记时上报）。
pub fn capture_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "dxgi"
    }
    #[cfg(target_os = "linux")]
    {
        "xshm"
    }
    #[cfg(target_os = "macos")]
    {
        "coredisplay"
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        "none"
    }
}

/// 等一会儿再重试（守护进程还没起来时用）。
pub async fn retry_delay() {
    tokio::time::sleep(Duration::from_secs(5)).await;
}

/// 退避要被 `shutdown` 打断：守护进程重启后，旧任务不能一直醒着去连旧端口。
#[cfg(test)]
mod shutdown_tests {
    use super::*;

    #[tokio::test]
    async fn 没人叫停就照睡() {
        let (_tx, mut rx) = tokio::sync::watch::channel(false);
        assert!(nap_or_shutdown(&mut rx, Duration::from_millis(10)).await);
    }

    #[tokio::test]
    async fn 被叫停就立刻返回() {
        let (tx, mut rx) = tokio::sync::watch::channel(false);
        let sender = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let _ = tx.send(true);
        });
        // 睡的是「很长一段」——被叫停后必须马上回来。
        assert!(!nap_or_shutdown(&mut rx, Duration::from_secs(30)).await);
        sender.await.ok();
    }

    #[tokio::test]
    async fn 发送端没了就当该停() {
        let (tx, mut rx) = tokio::sync::watch::channel(false);
        drop(tx);
        assert!(!nap_or_shutdown(&mut rx, Duration::from_secs(30)).await);
    }
}
