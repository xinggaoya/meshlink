//! 守护进程侧的串流远程桌面：**被控侧**（本机被看）。
//!
//! ## 守护进程不抓屏
//!
//! 抓屏与编码**必须在用户会话里的进程做**（桌面端进程），守护进程负责持有 QUIC 连接。
//! 两者之间通过本地回环桥对接：
//!
//! * **登记请求**：桌面端调 `DesktopHostRegister`，拿到 `host_port` 与一次性 `host_token`；
//!   若本机已有旧登记（例如桌面端重启），新登记自动顶替旧登记。
//! * **控制连接**：桌面端连上 `host_port` 发 `{"token":"...","role":"control"}` 并保持打开；
//!   桌面端退出或崩溃时内核立即断开该连接，守护进程自动清理宿主状态。
//! * **桥连接池**：桌面端预连若干条桥连接排在队列里；会话到来时取一条健康连接做双向转发。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use meshlink_core::api;
use meshlink_core::desktop::frame::{write_frame, Frame, FrameType};
use meshlink_core::error::{Error, Result};
use meshlink_core::tunnel::DesktopStreamHandler;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::watch;

/// 桌面端预连的桥连接数上限（会话数上限 + 备用）。
const PENDING_BRIDGES: usize = 3;

/// **桥接 socket 的收发缓冲**（字节）。
///
/// 桥是本机回环，带宽不是问题；但缓冲里的字节就是「已经排进链路、还没送出去」的量 ——
/// 缓冲越大，控制帧（分辨率回执 / 延迟应答）排在视频后面的延迟越长。
const BRIDGE_SOCK_BUF: u32 = 32 * 1024;

/// helper 崩溃后**重拉的最大次数**。
#[cfg(windows)]
const HELPER_RECONNECT_ATTEMPTS: u32 = 3;
/// 重拉之间的间隔（毫秒）。
#[cfg(windows)]
const HELPER_RECONNECT_INTERVAL_MS: u64 = 1000;

/// 宿主登记信息。
struct HostRegistration {
    /// 登记代数（防旧控制连接断开时误删新登记）。
    generation: u64,
    /// 宿主的能力。
    caps: api::DesktopHostCaps,
    /// 宿主监听端口（`127.0.0.1` 上的随机端口）。
    port: u16,
    /// 预连的桥连接（每条对应一个将来要接的会话）。
    pending: Vec<TcpStream>,
    /// **控制桥连接**（role=session-control）：控制帧专用。
    ///
    /// **为什么要单独一条**：控制帧要和视频**分开排队** ——
    /// 挤在同一条桥上时，控制帧要排在已经写出去的视频字节后面
    /// （慢链路上实测往返延迟 0.4 秒 ~ 4.6 秒，就看链路瞬时速率）。
    pending_control: Vec<TcpStream>,
    /// 关闭旧监听与控制看门狗的信号。
    shutdown: watch::Sender<bool>,
    /// 桌面端自己所在的会话 ID（安全桌面 helper 要起在这个会话里）。
    session_id: u32,
    /// 桌面端的可执行文件路径（登记时上报；**崩溃后**守护进程据此把它拉起来）。
    exe_path: Option<String>,
}

/// 「这个对端能不能控我」的判定器（fail-closed）。
pub type TrustCheck = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// 被控侧的桥。
pub struct HostBridge {
    /// 宿主登记（没登记时是 `None`）。
    host: Mutex<Option<HostRegistration>>,
    /// 登记代数计数器。
    generation: AtomicU64,
    /// 「这个对端能不能控我」的判定器（由 `App` 注入）。
    trust: Mutex<TrustCheck>,
    /// 当前正在进行的会话（peer → 会话 ID）。
    sessions: Mutex<HashMap<String, String>>,
    /// 会话 ID 的计数器。
    counter: AtomicU64,
    /// 自己的弱引用（给 accept 任务用，避免 `Arc` 环）。
    me: Mutex<Option<std::sync::Weak<HostBridge>>>,
    /// 安全桌面 helper 的当前状态（管道名、挑战码、管道连接）。
    #[cfg(windows)]
    secure: Mutex<Option<SecureSession>>,
    /// 桌面端**主动退出**时置位（它退出前会调 `DesktopHostUnregister`）——
    /// 之后控制连接断开就不算崩溃，不再拉起它。下次登记时清掉。
    exit_announced: AtomicBool,
    /// 拉起桌面端的限频（拉了又崩也不能变成无限重启）。
    relaunch: Mutex<super::relaunch::RelaunchPolicy>,
}

/// 一个安全桌面 helper 的会话状态。
#[cfg(windows)]
struct SecureSession {
    /// 管道名（helper 连它）。
    pipe_name: String,
    /// 一次性挑战码。
    challenge: String,
    /// helper 连上来的管道连接。
    conn: Option<crate::desktop::secure::pipe::NamedPipeConn>,
    /// 持有期间保证 helper 存活，释放时由内核兜底清理 helper 进程。
    job: Option<crate::desktop::secure::windows_impl::HelperJob>,
    /// helper 启动/重拉全部失败或会话已关闭。
    failed: bool,
    /// 通知正在等 `conn` 就绪的 `accept_secure` 任务（消除桌面端 80ms 内抢连的启动竞态）。
    ready: Arc<tokio::sync::Notify>,
}

impl HostBridge {
    /// 新建一个桥（还没有宿主，也没有信任判定器）。
    pub fn new() -> Arc<Self> {
        let bridge = Arc::new(Self {
            host: Mutex::new(None),
            generation: AtomicU64::new(0),
            trust: Mutex::new(Arc::new(|_| false)),
            sessions: Mutex::new(HashMap::new()),
            counter: AtomicU64::new(0),
            me: Mutex::new(None),
            #[cfg(windows)]
            secure: Mutex::new(None),
            exit_announced: AtomicBool::new(false),
            relaunch: Mutex::new(super::relaunch::RelaunchPolicy::new()),
        });
        *bridge.me.lock().expect("弱引用锁中毒了") = Some(Arc::downgrade(&bridge));
        bridge
    }

    /// 拿到自己的 `Arc`（弱引用升级回来）。
    fn clone_arc(&self) -> Arc<HostBridge> {
        self.me
            .lock()
            .expect("弱引用锁中毒了")
            .as_ref()
            .and_then(|weak| weak.upgrade())
            .expect("桥没有 bind 过")
    }

    /// 装上信任判定器（`App` 在启动时注入）。
    pub fn set_trust_check(&self, check: TrustCheck) {
        *self.trust.lock().expect("信任判定器锁中毒了") = check;
    }

    /// 登记一个桌面宿主（若已有旧宿主则平滑顶替）。
    pub async fn register_host(&self, caps: api::DesktopHostCaps) -> Result<(u16, String)> {
        self.register_host_with_path(caps, None).await
    }

    /// 登记一个桌面宿主，并记下它的可执行文件路径（崩溃后据此拉起）。
    pub async fn register_host_with_path(
        &self,
        caps: api::DesktopHostCaps,
        exe_path: Option<String>,
    ) -> Result<(u16, String)> {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let token = random_token();
        // **桥接 socket 的缓冲要小**：内核的收发缓冲（Windows 默认几十 KB 到几百 KB）
        // 会把「已经排队、还没发出去的视频字节」留在链路上 ——
        // 控制帧（分辨率回执 / 延迟应答）要排在它们后面（实测延迟 9.3 秒）。
        // 桥是**本机回环**，带宽不是问题，缓冲越小延迟越低。
        let socket = TcpSocket::new_v4()
            .map_err(|err| Error::Other(format!("建宿主 socket 失败：{err}")))?;
        socket
            .set_recv_buffer_size(BRIDGE_SOCK_BUF)
            .map_err(|err| Error::Other(format!("设宿主 socket 接收缓冲失败：{err}")))?;
        socket
            .set_send_buffer_size(BRIDGE_SOCK_BUF)
            .map_err(|err| Error::Other(format!("设宿主 socket 发送缓冲失败：{err}")))?;
        // **必须显式 bind 到回环**：`TcpSocket::listen` 会绑到 `local_addr()`，
        // 而没绑过的 socket 的 `local_addr()` 是 `0.0.0.0:0` ——
        // 那样宿主端口就**暴露到网卡上了**（本地回环才该有的东西）。
        socket
            .bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
            .map_err(|err| Error::Other(format!("绑宿主端口失败：{err}")))?;
        let listener = socket
            .listen(64)
            .map_err(|err| Error::Other(format!("开宿主端口失败：{err}")))?;
        let port = listener
            .local_addr()
            .map_err(|err| Error::Other(format!("读宿主端口失败：{err}")))?
            .port();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let session_id = caps.session_id;

        {
            let mut guard = self.host.lock().expect("宿主锁中毒了");
            if let Some(old) = guard.take() {
                let _ = old.shutdown.send(true);
                tracing::info!(
                    "新桌面宿主顶替了旧登记（旧端口 {} → 新端口 {}）",
                    old.port,
                    port
                );
            }
            *guard = Some(HostRegistration {
                generation,
                caps,
                port,
                pending: Vec::new(),
                pending_control: Vec::new(),
                shutdown: shutdown_tx,
                session_id,
                exe_path,
            });
            // 新登记 = 桌面端又回来了，之前那次退出一页翻篇。
            self.exit_announced.store(false, Ordering::Release);
        }
        self.sessions.lock().expect("会话表锁中毒了").clear();

        let accept_token = token.clone();
        let bridge = self.clone_arc();
        tokio::spawn(async move {
            accept_bridges(listener, accept_token, generation, shutdown_rx, bridge).await;
        });
        Ok((port, token))
    }

    /// 桌面端**主动退出**（它退出前调了 `DesktopHostUnregister`）。
    ///
    /// 记下「这次是自己走的」：之后控制连接断开时 [`Self::host_gone_for_generation`]
    /// 就不会把它当崩溃去拉起。
    pub async fn host_gone(&self) {
        self.exit_announced.store(true, Ordering::Release);
        let mut guard = self.host.lock().expect("宿主锁中毒了");
        if let Some(registration) = guard.take() {
            let _ = registration.shutdown.send(true);
            tracing::info!("桌面端退出了，宿主下线（端口 {}）", registration.port);
        }
        self.sessions.lock().expect("会话表锁中毒了").clear();
    }

    /// 指定代数的控制连接断开时清理宿主（防旧连接晚断误杀新登记）。
    fn host_gone_for_generation(&self, generation: u64) {
        let mut cleared = false;
        let mut gone: Option<(Option<String>, u32)> = None;
        {
            let mut guard = self.host.lock().expect("宿主锁中毒了");
            if guard
                .as_ref()
                .is_some_and(|reg| reg.generation == generation)
            {
                if let Some(registration) = guard.take() {
                    let _ = registration.shutdown.send(true);
                    tracing::info!("桌面宿主连接已断开，清理登记（端口 {}）", registration.port);
                    gone = Some((registration.exe_path, registration.session_id));
                    cleared = true;
                }
            }
        }
        if cleared {
            self.sessions.lock().expect("会话表锁中毒了").clear();
            if let Some((exe_path, session_id)) = gone {
                self.schedule_relaunch(exe_path, session_id);
            }
        }
    }

    /// 宿主的控制连接断了、又没收到注销 → 多半是桌面端崩了：等一会儿再决定要不要拉起它。
    ///
    /// * 等 2 秒：给 `DesktopHostUnregister` 留出先后手的余地（注销请求和控制连接的 EOF
    ///   走的是两条连接，谁先到没有保证）；
    /// * 这期间桌面端自己又登记上了（用户手动打开）就不拉；
    /// * 只拉「安装包里的那一份」，并按限频策略来（见 [`super::relaunch`]）。
    fn schedule_relaunch(&self, exe_path: Option<String>, session_id: u32) {
        let Some(exe_path) = exe_path else {
            return;
        };
        let bridge = self.clone_arc();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if bridge.exit_announced.load(Ordering::Acquire) {
                tracing::debug!("桌面端是自己退出的，不拉");
                return;
            }
            if bridge.host.lock().expect("宿主锁中毒了").is_some() {
                tracing::debug!("桌面端已经自己回来了，不用拉");
                return;
            }
            let daemon_exe = match std::env::current_exe() {
                Ok(path) => path,
                Err(err) => {
                    tracing::warn!("不知道自己在哪，拉不了桌面端：{err}");
                    return;
                }
            };
            if !super::relaunch::is_expected_desktop_exe(&exe_path, &daemon_exe) {
                tracing::info!("桌面端断了，但它不是安装包里的那一份（{exe_path}），不自动拉起");
                return;
            }
            let admitted = {
                let mut policy = bridge.relaunch.lock().expect("重启限频锁中毒了");
                policy.admit(std::time::Instant::now())
            };
            if !admitted {
                tracing::warn!("桌面端反复消失，已到自动拉起的上限，不再拉");
                return;
            }
            tracing::warn!("桌面端不见了（没有注销就断了，多半是崩了），拉起它");
            let path = std::path::PathBuf::from(exe_path);
            let launched =
                tokio::task::spawn_blocking(move || super::relaunch::relaunch(&path, session_id))
                    .await;
            match launched {
                Ok(Ok(())) => tracing::info!("桌面端已拉起（会话 {session_id}）"),
                Ok(Err(err)) => tracing::warn!("拉起桌面端失败：{err}"),
                Err(err) => tracing::warn!("拉起桌面端的任务崩了：{err}"),
            }
        });
    }

    /// 本机有没有被控宿主。
    pub async fn has_host(&self) -> bool {
        self.host.lock().expect("宿主锁中毒了").is_some()
    }

    /// 宿主的能力（没宿主时是 `None`）。
    pub async fn host_caps(&self) -> Option<api::DesktopHostCaps> {
        self.host
            .lock()
            .expect("宿主锁中毒了")
            .as_ref()
            .map(|registration| registration.caps.clone())
    }

    /// 接受一条 `role=secure` 的连接（桌面端连上来的安全桌面通道）。
    ///
    /// **字节透明**：把桌面端连接与 helper 的命名管道对接，两边都不解帧。
    /// 桌面端负责把管道的帧翻译成协议帧，helper 只管抓屏与注入。
    #[cfg(windows)]
    pub async fn accept_secure(&self, stream: TcpStream) -> Result<()> {
        let _ = stream.set_nodelay(true);
        // **等待 helper 连上命名管道**（消除桌面端收到 Hello 后立刻连 `role=secure`，
        // 而新拉起的 helper 进程还在初始化的启动竞态）。
        let conn = tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                let ready = {
                    let guard = self.secure.lock().expect("安全桌面锁中毒了");
                    let Some(session) = guard.as_ref() else {
                        return Err(Error::Other(
                            "没有正在运行的安全桌面会话，无法接入安全桌面通道".to_string(),
                        ));
                    };
                    session.ready.clone()
                };
                let notified = ready.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                {
                    let mut guard = self.secure.lock().expect("安全桌面锁中毒了");
                    let Some(session) = guard.as_mut() else {
                        return Err(Error::Other("安全桌面会话已结束".to_string()));
                    };
                    if let Some(conn) = session.conn.take() {
                        return Ok(conn);
                    }
                    if session.failed {
                        return Err(Error::Other("安全桌面 helper 未能连上命名管道".to_string()));
                    }
                }
                notified.await;
            }
        })
        .await
        .map_err(|_| Error::Other("等待安全桌面 helper 就绪超时".to_string()))??;
        // **别在 tokio worker 上阻塞** —— 管道那边是阻塞的 Win32 句柄，
        // 整个会话期间会占住一个 worker。搬到专用线程上。
        tokio::task::spawn_blocking(move || bridge_pipe_and_tcp(stream, conn));
        Ok(())
    }

    /// 拉起安全桌面 helper（会话开始时调用）。
    ///
    /// **Windows only** —— 其它平台的特权路径完全不同（见设计文档 §1）。
    #[cfg(windows)]
    pub async fn start_secure_helper(&self) -> Result<()> {
        let (session_id, exe_path) = {
            let guard = self.host.lock().expect("宿主锁中毒了");
            let registration = guard
                .as_ref()
                .ok_or_else(|| Error::Other("没有桌面宿主".to_string()))?;
            (registration.session_id, std::env::current_exe()?)
        };
        if session_id == 0 {
            return Err(Error::Other("宿主没有上报会话 ID".to_string()));
        }
        let challenge = crate::desktop::secure::pipe::random_challenge();
        let pipe_name = crate::desktop::secure::pipe_name_for(session_id, &challenge);
        let spec = crate::desktop::secure::SecureHelperSpec {
            exe_path: exe_path.display().to_string(),
            pipe_name: pipe_name.clone(),
            challenge: challenge.clone(),
            session_id,
        };
        // 先建管道（helper 连不上就白起了），再拉 helper，并把 `HelperJob` 留在会话里保活。
        let server = crate::desktop::secure::pipe::NamedPipeServer::create(&pipe_name)?;
        let job = crate::desktop::secure::windows_impl::spawn_helper(&spec)?;
        let ready = Arc::new(tokio::sync::Notify::new());
        {
            let mut guard = self.secure.lock().expect("安全桌面锁中毒了");
            *guard = Some(SecureSession {
                pipe_name,
                challenge,
                conn: None,
                job,
                failed: false,
                ready: ready.clone(),
            });
        }
        // 等 helper 连上来（阻塞，放到专用线程）。
        let bridge = self.clone_arc();
        let spec = spec.clone();
        std::thread::spawn(move || {
            let challenge = bridge
                .secure
                .lock()
                .expect("安全桌面锁中毒了")
                .as_ref()
                .map(|session| session.challenge.clone())
                .unwrap_or_default();
            let server = server;
            for attempt in 1..=HELPER_RECONNECT_ATTEMPTS {
                match server.accept(&challenge) {
                    Ok(conn) => {
                        let mut guard = bridge.secure.lock().expect("安全桌面锁中毒了");
                        if let Some(session) = guard.as_mut() {
                            session.conn = Some(conn);
                        }
                        drop(guard);
                        ready.notify_waiters();
                        tracing::info!("安全桌面 helper 已连上管道");
                        return;
                    }
                    Err(err) => {
                        // 若会话已被 `stop_secure_helper` 收掉，直接退出不再重拉。
                        let still_active = {
                            let guard = bridge.secure.lock().expect("安全桌面锁中毒了");
                            guard
                                .as_ref()
                                .is_some_and(|s| s.challenge == challenge && !s.failed)
                        };
                        if !still_active {
                            return;
                        }
                        tracing::warn!("安全桌面 helper 连管道失败（第 {attempt} 次）：{err}");
                        if attempt < HELPER_RECONNECT_ATTEMPTS {
                            server.disconnect();
                            match crate::desktop::secure::windows_impl::spawn_helper(&spec) {
                                Ok(new_job) => {
                                    let mut guard = bridge.secure.lock().expect("安全桌面锁中毒了");
                                    if let Some(session) = guard.as_mut() {
                                        if session.challenge == challenge {
                                            session.job = new_job;
                                        }
                                    }
                                }
                                Err(err) => {
                                    tracing::warn!("重拉安全桌面 helper 失败：{err}");
                                }
                            }
                            std::thread::sleep(std::time::Duration::from_millis(
                                HELPER_RECONNECT_INTERVAL_MS,
                            ));
                        }
                    }
                }
            }
            let mut guard = bridge.secure.lock().expect("安全桌面锁中毒了");
            if let Some(session) = guard.as_mut() {
                if session.challenge == challenge {
                    session.failed = true;
                }
            }
            drop(guard);
            ready.notify_waiters();
        });
        Ok(())
    }

    /// 从预连池里取一条**仍然存活**的桥连接（剔除已被对端关闭的死连接）。
    ///
    /// control = 从控制池取（控制帧专用），否则从视频池取。
    fn pop_healthy_bridge(&self, control: bool) -> (bool, Option<TcpStream>) {
        let mut guard = self.host.lock().expect("宿主锁中毒了");
        let Some(registration) = guard.as_mut() else {
            return (false, None);
        };
        let pool = if control {
            &mut registration.pending_control
        } else {
            &mut registration.pending
        };
        while !pool.is_empty() {
            // **控制池从末尾取**：最新连上的那条才是本场的。
            //
            // **为什么不能「从头上取 + 在 serve_session 里清空」**：
            // 清空的时刻与「桌面端连控制桥」的时刻**赛跑** ——
            // 清早了没用（本场的还没连上），清晚了会把本场的也清掉。
            // 实测踩过：控制桥被 RST（os error 10054），
            // 控制帧（心跳 / 光标状态 / 回执 / Pong）**全丢**，
            // 而视频帧正常 —— 看着像「界面没画」，其实是通道没接上。
            let candidate = if control {
                // **控制池不做健康探测**（2026-12-02 实测踩到的坑）：
                // 控制桥上**本来就有控制帧等着** —— 控制帧先于控制流建立而到，
                // 此时 try_read 读到的是数据，不是「死连接」。
                // 误判成死连接就会把它丢掉 ⇒ 桌面端立刻收到 RST
                // （os error 10054）⇒ 控制帧全丢、整个会话被掐断。
                pool.pop()
            } else {
                Some(pool.remove(0))
            };
            let Some(candidate) = candidate else {
                break;
            };
            if control {
                // 控制桥直接给出去（探测会把上面说的控制帧吃掉）。
                return (true, Some(candidate));
            }
            let mut probe = [0u8; 1];
            match candidate.try_read(&mut probe) {
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    return (true, Some(candidate));
                }
                _ => {
                    // 读到 EOF(0)、意外字节或连接重置：丢弃死连接继续找下一条。
                    tracing::info!("丢掉一条死桥连接");
                    continue;
                }
            }
        }
        (true, None)
    }

    /// 等待最多 800ms 取一条可用桥连接（兼容快速重连瞬间预连尚未补齐的间隙）。
    async fn acquire_bridge(&self) -> Option<TcpStream> {
        self.acquire_bridge_of(false).await
    }

    /// 等一条**控制桥**连接（控制帧专用）。
    ///
    /// **等待更久**（3 秒）：控制桥是桌面端在**会话开始时**才连的
    /// （主控端看到 HelloAck 里的能力位才会开控制流），
    /// 比预连池的补齐慢一拍。
    async fn acquire_control_bridge(&self) -> Option<TcpStream> {
        for _ in 0..120 {
            let (has_host, stream) = self.pop_healthy_bridge(true);
            if let Some(stream) = stream {
                // **本场的控制桥拿到了**：更旧的残留（上一场的）一并退休。
                //
                // **为什么现在才清**：清空会与「桌面端连控制桥」赛跑，
                // 在会话开始时清会把本场的也清掉（实测控制帧全丢）。
                {
                    let mut guard = self.host.lock().expect("宿主锁中毒了");
                    if let Some(registration) = guard.as_mut() {
                        let stale = registration.pending_control.len();
                        registration.pending_control.clear();
                        if stale > 0 {
                            tracing::info!("退休了 {stale} 条上一场残留的控制桥");
                        }
                    }
                }
                return Some(stream);
            }
            if !has_host {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        None
    }

    /// 取一条可用桥连接（control = 控制池）。
    async fn acquire_bridge_of(&self, control: bool) -> Option<TcpStream> {
        for _ in 0..32 {
            let (has_host, stream) = self.pop_healthy_bridge(control);
            if let Some(stream) = stream {
                return Some(stream);
            }
            if !has_host {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        None
    }

    /// 给 [`meshlink_core::tunnel::accept_tunnel`] 用的处理器。
    pub fn stream_handler(self: &Arc<Self>, peer_id: String) -> DesktopStreamHandler {
        let bridge = self.clone();
        Arc::new(move |tag, send, recv| {
            let bridge = bridge.clone();
            let peer_id = peer_id.clone();
            tokio::spawn(async move {
                // **按流类型分两条桥**：主流走视频，控制流走控制桥。
                let result = if tag == meshlink_core::stream::TAG_DESKTOP_CONTROL {
                    bridge.serve_control_session(&peer_id, send, recv).await
                } else {
                    bridge.serve_session(&peer_id, send, recv).await
                };
                if let Err(err) = result {
                    tracing::debug!("串流会话结束：{err}");
                }
            });
            true
        })
    }

    /// 处理一条**控制流**（流类型 0x05）：把控制帧接到控制桥上。
    ///
    /// **为什么要单独一条流**：控制帧（光标 / 分辨率回执 / Pong）
    /// 跟视频挤在同一条流上时，要排在**已经发出去的视频字节**后面 ——
    /// 慢链路上实测往返延迟在 0.4 秒 ~ 4.6 秒之间飘（同一份代码，
    /// 只因链路瞬时速率不同）。这就是「光标卡顿」的根因。
    /// 单独一条流 + 单独一条桥 ⇒ 控制帧不再排在视频后面。
    pub async fn serve_control_session(
        &self,
        peer_id: &str,
        mut send: quinn::SendStream,
        recv: quinn::RecvStream,
    ) -> Result<()> {
        // **信任校验（fail-closed）**：与视频流同一条规则。
        //
        // 控制桥里跑的是控制帧（光标 / 回执 / Pong）——
        // 不在信任范围里的对端连这条流都不许开。
        let trusted = {
            let check = self.trust.lock().expect("信任判定器锁中毒了").clone();
            check(peer_id)
        };
        if !trusted {
            tracing::warn!("对端 {peer_id} 不在信任范围里，拒绝控制通道");
            // **不写 End**：End 是「整个会话结束」的信号，
            // 而这条流被拒并不代表会话结束（视频流那边自己会拒）。
            // 这里安静地收掉这条流就行。
            let _ = send.finish();
            return Ok(());
        }
        let Some(bridge) = self.acquire_control_bridge().await else {
            tracing::info!("对端 {peer_id} 要开控制通道，但本机没有控制桥（桌面端是旧版本？）");
            // **不要写 End 帧**：那是给主控端看的「会话结束」信号，
            // 这里只是这条流没法用，别的流（视频）还好着呢。
            // 干净地收掉这条流（对端看到 EOF）。
            let _ = send.finish();
            return Ok(());
        };
        tracing::info!("对端 {peer_id} 的控制通道接上了");
        bridge_quic_and_tcp(send, recv, bridge).await
    }

    /// 处理一条串流会话（被控侧）。
    pub async fn serve_session(
        &self,
        peer_id: &str,
        mut send: quinn::SendStream,
        recv: quinn::RecvStream,
    ) -> Result<()> {
        // 1. 信任校验（fail-closed）。
        let trusted = {
            let check = self.trust.lock().expect("信任判定器锁中毒了").clone();
            check(peer_id)
        };
        if !trusted {
            tracing::warn!("对端 {peer_id} 不在信任范围里，拒绝串流");
            return reject(&mut send, "denied").await;
        }
        // 2. 先判忙不忙（只允许一个并发被控会话）。
        let session_guard = {
            let mut sessions = self.sessions.lock().expect("会话表锁中毒了");
            if sessions.is_empty() {
                let session_id =
                    format!("ds.{:016x}", self.counter.fetch_add(1, Ordering::Relaxed));
                sessions.insert(peer_id.to_string(), session_id);
                true
            } else {
                false
            }
        };
        if !session_guard {
            tracing::info!("已经有串流会话了，拒绝 {peer_id}");
            return reject(&mut send, "busy").await;
        }
        // 3. 取一条健康的桥连接。
        let Some(bridge) = self.acquire_bridge().await else {
            self.sessions
                .lock()
                .expect("会话表锁中毒了")
                .remove(peer_id);
            tracing::info!("对端 {peer_id} 要连串流，但本机没有可用的桌面宿主");
            return reject(&mut send, "no_host").await;
        };
        tracing::info!("对端 {peer_id} 的串流会话接上了");
        // **这里不再清控制池**：清空与「桌面端连控制桥」赛跑，
        // 输了就会把本场的控制桥也清掉（见 [`Self::pop_healthy_bridge`]）。
        // 改成「取最新的那条」，上一场的残留自然退休。
        // 4. 拉起安全桌面 helper（锁屏 / UAC 时用）。
        //    失败不致命 —— 正常桌面根本用不到它。
        #[cfg(windows)]
        if let Err(err) = self.start_secure_helper().await {
            tracing::info!("安全桌面 helper 没起来（不影响正常桌面串流）：{err}");
        }
        // 5. 桥接：QUIC 流 ⇄ 回环 TCP，字节透明且双向传递半关闭。
        let result = bridge_quic_and_tcp(send, recv, bridge).await;
        // 6. 收尾：会话表里去掉，安全桌面 helper 也收掉。
        self.sessions
            .lock()
            .expect("会话表锁中毒了")
            .remove(peer_id);
        #[cfg(windows)]
        self.stop_secure_helper();
        result
    }

    /// 收掉安全桌面 helper（会话结束 / 宿主下线时）。
    #[cfg(windows)]
    fn stop_secure_helper(&self) {
        let session = {
            let mut guard = self.secure.lock().expect("安全桌面锁中毒了");
            if let Some(session) = guard.as_mut() {
                session.failed = true;
            }
            guard.take()
        };
        if let Some(mut session) = session {
            session.ready.notify_waiters();
            if let Some(mut conn) = session.conn.take() {
                let _ = conn.write_frame(crate::desktop::secure::pipe_frame::STOP, &[]);
            } else {
                // 若 accept 线程仍阻塞在 `ConnectNamedPipe` 上，轻触一下管道让它立刻苏醒收工。
                crate::desktop::secure::pipe::wake_pipe_accept(&session.pipe_name);
            }
            tracing::info!("安全桌面 helper 收掉（管道 {}）", session.pipe_name);
            // `session` 在此处 drop → `HelperJob` 随之关闭 → 内核确保 helper 进程终止。
        }
    }
}

/// 把一条回环 TCP 与一个命名管道接起来（**字节透明**，两边都不解帧）。
///
/// 管道那边是阻塞的 Win32 句柄 —— 用两个专用 OS 线程搬，不碰 tokio worker。
#[cfg(windows)]
fn bridge_pipe_and_tcp(stream: TcpStream, conn: crate::desktop::secure::pipe::NamedPipeConn) {
    use std::io::{Read, Write};
    let Ok(std_stream) = stream.into_std() else {
        return;
    };
    // **必须设回阻塞模式**。tokio 的 `TcpStream::into_std()` 只是把 socket 交出来，
    // nonblocking 仍然是 `true`（文档原话）—— 不设回去，下面的 `read()` 在没数据时
    // 立刻返回 `WouldBlock`，被当成「桌面端断开」而给 helper 发 `STOP`。
    // 真机上就是这样把刚连上 18ms 的 helper 杀掉的（整条安全桌面通路因此从未通过）。
    if std_stream.set_nonblocking(false).is_err() {
        return;
    }
    let _ = std_stream.set_nodelay(true);
    let Ok(mut tcp_write) = std_stream.try_clone() else {
        return;
    };
    let mut tcp_read = std_stream;
    let (mut pipe_read, mut pipe_write) = conn.split();

    // TCP → 管道（桌面端断开时顺手给 helper 发一帧 STOP，让它优雅退出）。
    let to_pipe = std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        let reason = loop {
            match tcp_read.read(&mut buf) {
                Ok(0) => break "桌面端关闭了安全桌面通道",
                Ok(n) => {
                    if pipe_write.write_all(&buf[..n]).is_err() {
                        break "helper 的管道断了";
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break "桌面端的安全桌面通道读失败",
            }
        };
        let _ = pipe_write.write_frame(crate::desktop::secure::pipe_frame::STOP, &[]);
        reason
    });

    // 管道 → TCP
    let to_tcp = std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        let reason = loop {
            match pipe_read.read(&mut buf) {
                Ok(0) => break "helper 断开了管道",
                Ok(n) => {
                    if tcp_write.write_all(&buf[..n]).is_err() {
                        break "桌面端的安全桌面通道写失败";
                    }
                }
                Err(err) => {
                    tracing::warn!("读安全桌面 helper 的管道失败：{err}");
                    break "读 helper 的管道失败";
                }
            }
        };
        reason
    });

    let to_pipe_reason = to_pipe.join().unwrap_or("TCP → 管道线程异常退出");
    let to_tcp_reason = to_tcp.join().unwrap_or("管道 → TCP 线程异常退出");
    tracing::info!("安全桌面通道结束：{to_pipe_reason}；{to_tcp_reason}");
}

/// 把一条 QUIC 流与一条回环 TCP 接起来（传递半关闭，任一端结束后宽限对向冲刷最多 500ms，绝不挂死）。
async fn bridge_quic_and_tcp(
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    tcp: TcpStream,
) -> Result<()> {
    let _ = tcp.set_nodelay(true);
    let (mut tcp_read, mut tcp_write) = tcp.into_split();

    let quic_to_tcp = async {
        let res = tokio::io::copy(&mut recv, &mut tcp_write).await;
        let _ = tcp_write.shutdown().await;
        res
    };
    let tcp_to_quic = async {
        let res = tokio::io::copy(&mut tcp_read, &mut send).await;
        let _ = send.finish();
        res
    };

    tokio::pin!(quic_to_tcp);
    tokio::pin!(tcp_to_quic);

    tokio::select! {
        r1 = &mut quic_to_tcp => {
            let _ = tokio::time::timeout(Duration::from_millis(500), &mut tcp_to_quic).await;
            r1?;
        }
        r2 = &mut tcp_to_quic => {
            let _ = tokio::time::timeout(Duration::from_millis(500), &mut quic_to_tcp).await;
            r2?;
        }
    }
    Ok(())
}

/// 拒绝一条会话：写 `End{reason}` 然后关流。
async fn reject(send: &mut quinn::SendStream, reason: &str) -> Result<()> {
    let payload = serde_json::json!({ "reason": reason }).to_string();
    let frame = Frame {
        kind: FrameType::End,
        payload: payload.into_bytes(),
    };
    write_frame(send, &frame).await?;
    let _ = send.finish();
    Ok(())
}

/// 接受桥连接与控制连接。
async fn accept_bridges(
    listener: TcpListener,
    token: String,
    generation: u64,
    mut shutdown_rx: watch::Receiver<bool>,
    bridge: Arc<HostBridge>,
) {
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let Ok((stream, _peer)) = accepted else {
                    break;
                };
                let token = token.clone();
                let bridge = bridge.clone();
                let shutdown = shutdown_rx.clone();
                tokio::spawn(async move {
                    if let Err(err) = verify_and_dispatch(stream, token, generation, shutdown, bridge).await {
                        tracing::warn!("桥连接校验失败：{err}");
                    }
                });
            }
        }
    }
}

/// 校验首行令牌，并按 `role` 区分控制长连接与会话预连桥连接。
async fn verify_and_dispatch(
    mut stream: TcpStream,
    token: String,
    generation: u64,
    mut shutdown_rx: watch::Receiver<bool>,
    bridge: Arc<HostBridge>,
) -> Result<()> {
    let _ = stream.set_nodelay(true);
    // 循环 peek 直到读出完整首行换行符（防止极端情况下握手分片）。
    let newline = tokio::time::timeout(Duration::from_secs(5), async {
        let mut buf = [0u8; 256];
        loop {
            let read = stream
                .peek(&mut buf)
                .await
                .map_err(|err| Error::Other(format!("读桥连接的头失败：{err}")))?;
            if read == 0 {
                return Err(Error::Other("桥连接未发令牌即断开".to_string()));
            }
            if let Some(pos) = buf[..read].iter().position(|b| *b == b'\n') {
                return Ok(pos);
            }
            if read >= buf.len() {
                return Err(Error::Other("桥连接的头过长，不是合法握手行".to_string()));
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .map_err(|_| Error::Other("桥连接发令牌超时".to_string()))??;

    let mut handshake = vec![0u8; newline + 1];
    stream
        .read_exact(&mut handshake)
        .await
        .map_err(|err| Error::Other(format!("消费令牌行失败：{err}")))?;
    let line = std::str::from_utf8(&handshake[..newline])
        .map_err(|err| Error::Other(format!("桥连接的头不是 UTF-8：{err}")))?;
    let parsed = serde_json::from_str::<serde_json::Value>(line)
        .map_err(|err| Error::Other(format!("桥连接的头不是合法 JSON：{err}")))?;
    let provided = parsed
        .get("token")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if !constant_time_eq(provided.as_bytes(), token.as_bytes()) {
        return Err(Error::Other("令牌不对".to_string()));
    }

    let role = parsed
        .get("role")
        .and_then(|v| v.as_str())
        .unwrap_or("bridge");
    if role == "secure" {
        // 安全桌面通道：桌面端连上来，等着与 helper 的管道对接。
        // **守护进程不解帧** —— 只把两边的字节原样搬来搬去。
        #[cfg(windows)]
        return bridge.accept_secure(stream).await;
        #[cfg(not(windows))]
        {
            // 非 Windows 没有安全桌面通路（命名管道是 Win32 的东西）。
            let _ = stream;
            return Err(Error::Other("本平台不支持安全桌面通道".to_string()));
        }
    }
    if role == "session-control" {
        // **控制桥**：控制帧专用的一条桥连接（桌面端在会话开始时连的）。
        // 与视频桥分池 —— 免得会话把控制桥当视频桥用了。
        let mut guard = bridge.host.lock().expect("宿主锁中毒了");
        if let Some(registration) = guard.as_mut() {
            if registration.generation == generation {
                registration.pending_control.push(stream);
                tracing::info!(
                    "控制桥已排队（池里 {} 条）",
                    registration.pending_control.len()
                );
            } else {
                // **代数对不上** ⇒ 这条桥会被直接丢掉（桌面端收到 RST）。
                tracing::warn!("控制桥的登记代数对不上，丢掉");
            }
        }
        return Ok(());
    }
    if role == "control" {
        // 控制连接：盯着对端是否断开（桌面端进程退出或崩溃）。
        let mut sink = [0u8; 16];
        tokio::select! {
            _ = shutdown_rx.changed() => {}
            _ = async {
                loop {
                    match stream.read(&mut sink).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
            } => {
                bridge.host_gone_for_generation(generation);
            }
        }
        return Ok(());
    }

    // 普通桥连接：放入当前代数的预连队列。
    let mut guard = bridge.host.lock().expect("宿主锁中毒了");
    if let Some(registration) = guard.as_mut() {
        if registration.generation == generation {
            if registration.pending.len() >= PENDING_BRIDGES {
                registration.pending.remove(0);
            }
            registration.pending.push(stream);
            tracing::debug!("桥连接已排队（{} 条待用）", registration.pending.len());
        }
    }
    Ok(())
}

/// 常量时间比较（避免令牌比较的时序侧信道）。
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// 32 字节随机令牌（hex 编码）。
fn random_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn 宿主登记后能拿到端口与令牌() {
        let bridge = HostBridge::new();
        let (port, token) = bridge
            .register_host(api::DesktopHostCaps::default())
            .await
            .unwrap();
        assert_ne!(port, 0);
        assert_eq!(token.len(), 64, "令牌是 32 字节的 hex");
        assert!(bridge.has_host().await);
    }

    #[tokio::test]
    async fn 重新登记会顶替旧宿主而不是死锁() {
        let bridge = HostBridge::new();
        let (port1, _token1) = bridge
            .register_host(api::DesktopHostCaps {
                encoder: "openh264".into(),
                monitors: 1,
                capture: "old".into(),
                session_id: 1,

                caps: 0,
            })
            .await
            .unwrap();
        let (port2, _token2) = bridge
            .register_host(api::DesktopHostCaps {
                encoder: "openh264".into(),
                monitors: 2,
                capture: "new".into(),
                session_id: 1,

                caps: 0,
            })
            .await
            .expect("桌面端重启再登记必须能顶替旧登记");
        assert_ne!(port1, port2);
        assert_eq!(bridge.host_caps().await.unwrap().capture, "new");
    }

    #[tokio::test]
    async fn 控制连接断开后自动触发宿主下线() {
        let bridge = HostBridge::new();
        let (port, token) = bridge
            .register_host(api::DesktopHostCaps::default())
            .await
            .unwrap();
        let mut ctrl = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let line = format!("{{\"token\":\"{token}\",\"role\":\"control\"}}\n");
        tokio::io::AsyncWriteExt::write_all(&mut ctrl, line.as_bytes())
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(bridge.has_host().await);
        drop(ctrl);
        for _ in 0..50 {
            if !bridge.has_host().await {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("控制连接断开后宿主应该自动下线");
    }

    #[tokio::test]
    async fn 宿主下线后可以重新登记() {
        let bridge = HostBridge::new();
        bridge
            .register_host(api::DesktopHostCaps::default())
            .await
            .unwrap();
        bridge.host_gone().await;
        assert!(!bridge.has_host().await);
        assert!(bridge
            .register_host(api::DesktopHostCaps::default())
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn 没有宿主时返回空能力() {
        let bridge = HostBridge::new();
        assert!(!bridge.has_host().await);
        assert!(bridge.host_caps().await.is_none());
    }

    /// **桌面端主动退出（`host_gone`）要留下标记**：之后控制连接断开就不算崩溃，不去拉它；
    /// 再次登记时标记清掉（桌面端又回来了）。
    #[tokio::test]
    async fn 主动退出会留下标记_再登记时清掉() {
        let bridge = HostBridge::new();
        assert!(!bridge.exit_announced.load(Ordering::Acquire));
        bridge
            .register_host_with_path(api::DesktopHostCaps::default(), None)
            .await
            .expect("登记");
        bridge.host_gone().await;
        assert!(
            bridge.exit_announced.load(Ordering::Acquire),
            "主动退出后必须留下标记（否则崩溃恢复会把它拉回来）"
        );
        bridge
            .register_host_with_path(api::DesktopHostCaps::default(), None)
            .await
            .expect("再登记");
        assert!(
            !bridge.exit_announced.load(Ordering::Acquire),
            "重新登记后标记要清掉"
        );
    }

    /// 建一对本地 QUIC 连接（测试用）。
    ///
    /// 端点必须活得比连接久（端点一掉连接就断），所以泄漏掉它。
    async fn quic_pair() -> (quinn::Connection, quinn::Connection) {
        let server = quinn::Endpoint::server(
            meshlink_core::quic::server_config().unwrap(),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let addr = server.local_addr().unwrap();
        let mut client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        client.set_default_client_config(meshlink_core::quic::client_config().unwrap());
        let connecting = client.connect(addr, "meshlink").unwrap();
        let server = Box::leak(Box::new(server));
        let _client = Box::leak(Box::new(client));
        let (client_conn, server_conn) = tokio::join!(async { connecting.await.unwrap() }, async {
            let incoming = server.accept().await.unwrap();
            incoming.await.unwrap()
        });
        (client_conn, server_conn)
    }

    /// 往控制池里排一条控制桥（模拟桌面端连了控制桥）。
    async fn queue_control_bridge(bridge: &HostBridge) {
        let (port, token) = bridge
            .register_host(api::DesktopHostCaps::default())
            .await
            .unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let line = format!("{{\"token\":\"{token}\",\"role\":\"session-control\"}}\n");
        tokio::io::AsyncWriteExt::write_all(&mut stream, line.as_bytes())
            .await
            .unwrap();
        for _ in 0..100 {
            let queued = bridge
                .host
                .lock()
                .unwrap()
                .as_ref()
                .map(|registration| registration.pending_control.len())
                .unwrap_or(0);
            if queued > 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("控制桥没有排进控制池");
    }

    /// **控制通道也要信任校验**（fail-closed）。
    ///
    /// 控制桥里跑的是控制帧 —— 不在信任范围里的对端连这条流都不许开。
    #[tokio::test]
    async fn 控制通道对不受信任的对端是关着的() {
        let bridge = HostBridge::new();
        queue_control_bridge(&bridge).await;

        // 端点必须活得比连接久（_server 不 drop，连接才不会立刻断）。
        let (client, _server) = quic_pair().await;
        let (send, recv) = client.open_bi().await.unwrap();
        // **默认的信任判定器是「谁都不信」**。
        bridge.stream_handler("不受信的对端".to_string())(
            meshlink_core::stream::TAG_DESKTOP_CONTROL,
            send,
            recv,
        );
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;

        let control = bridge
            .host
            .lock()
            .unwrap()
            .as_ref()
            .map(|registration| registration.pending_control.len())
            .unwrap_or(0);
        assert_eq!(control, 1, "不受信任的对端不该拿到控制桥");
    }

    /// **受信任的对端能拿到控制桥**（正向：信任校验不能把路堵死）。
    #[tokio::test]
    async fn 受信任的对端能拿到控制桥() {
        let bridge = HostBridge::new();
        bridge.set_trust_check(Arc::new(|peer: &str| peer == "可信的对端"));
        queue_control_bridge(&bridge).await;

        // 端点必须活得比连接久（_server 不 drop，连接才不会立刻断）。
        let (client, _server) = quic_pair().await;
        let (send, recv) = client.open_bi().await.unwrap();
        bridge.stream_handler("可信的对端".to_string())(
            meshlink_core::stream::TAG_DESKTOP_CONTROL,
            send,
            recv,
        );
        for _ in 0..100 {
            let control = bridge
                .host
                .lock()
                .unwrap()
                .as_ref()
                .map(|registration| registration.pending_control.len())
                .unwrap_or(0);
            if control == 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("受信任的对端该拿到控制桥");
    }

    /// **控制桥要排进控制池**，不能混进视频池。
    ///
    /// 混了的话会话会把控制桥当视频桥用 ⇒ 控制帧又排在视频后面
    /// （光标卡顿的根因）。
    #[tokio::test]
    async fn 控制桥排进控制池不混进视频池() {
        let bridge = HostBridge::new();
        let (port, token) = bridge
            .register_host(api::DesktopHostCaps::default())
            .await
            .unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let line = format!("{{\"token\":\"{token}\",\"role\":\"session-control\"}}\n");
        tokio::io::AsyncWriteExt::write_all(&mut stream, line.as_bytes())
            .await
            .unwrap();
        for _ in 0..100 {
            let (control, video) = bridge
                .host
                .lock()
                .unwrap()
                .as_ref()
                .map(|registration| {
                    (
                        registration.pending_control.len(),
                        registration.pending.len(),
                    )
                })
                .unwrap_or((0, 0));
            if control > 0 {
                assert_eq!(video, 0, "控制桥不能混进视频池");
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("控制桥连接没有排进控制池");
    }

    #[tokio::test]
    async fn 令牌对的桥连接能排进队列() {
        let bridge = HostBridge::new();
        let (port, token) = bridge
            .register_host(api::DesktopHostCaps::default())
            .await
            .unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let line = format!("{{\"token\":\"{token}\"}}\n");
        tokio::io::AsyncWriteExt::write_all(&mut stream, line.as_bytes())
            .await
            .unwrap();
        for _ in 0..100 {
            let queued = bridge
                .host
                .lock()
                .unwrap()
                .as_ref()
                .map(|registration| registration.pending.len())
                .unwrap_or(0);
            if queued > 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("桥连接没有排进队列");
    }

    #[tokio::test]
    async fn 令牌不对的桥连接被拒() {
        let bridge = HostBridge::new();
        let (port, _token) = bridge
            .register_host(api::DesktopHostCaps::default())
            .await
            .unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let line = "{\"token\":\"错的\"}\n";
        tokio::io::AsyncWriteExt::write_all(&mut stream, line.as_bytes())
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let queued = bridge
            .host
            .lock()
            .unwrap()
            .as_ref()
            .map(|registration| registration.pending.len())
            .unwrap_or(0);
        assert_eq!(queued, 0, "令牌不对的连接不能进队列");
    }

    #[test]
    fn 令牌比较能认出不一样的() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn accept_secure_会等_helper_连上管道而不是立即竞态报错() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let bridge = HostBridge::new();
        let challenge = crate::desktop::secure::pipe::random_challenge();
        let pipe_name = crate::desktop::secure::pipe_name_for(1, &challenge);
        let server = crate::desktop::secure::pipe::NamedPipeServer::create_with_sddl(
            &pipe_name,
            "D:(A;;GA;;;WD)",
        )
        .expect("建管道");
        let ready = Arc::new(tokio::sync::Notify::new());
        {
            let mut guard = bridge.secure.lock().unwrap();
            *guard = Some(SecureSession {
                pipe_name: pipe_name.clone(),
                challenge: challenge.clone(),
                conn: None,
                job: None,
                failed: false,
                ready: ready.clone(),
            });
        }
        // 模拟 helper 120ms 后才完成进程启动并连上管道（真实日志里桌面端 81ms 就抢先连 role=secure）。
        let bridge_for_accept = bridge.clone();
        let expected = challenge.clone();
        std::thread::spawn(move || {
            let conn = server.accept(&expected).expect("helper 连上");
            let mut guard = bridge_for_accept.secure.lock().unwrap();
            if let Some(s) = guard.as_mut() {
                s.conn = Some(conn);
            }
            drop(guard);
            ready.notify_waiters();
        });
        let client_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            let mut c = crate::desktop::secure::pipe::connect_and_challenge(&pipe_name, &challenge)
                .expect("模拟 helper 连管道");
            c.write_all(b"ok!").expect("写管道");
        });

        // 桌面端此刻立刻连上来（早于 helper 120ms）—— `accept_secure` 必须等住并成功桥接。
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut desktop_client = TcpStream::connect(addr).await.unwrap();
        let (daemon_side, _) = listener.accept().await.unwrap();
        bridge
            .accept_secure(daemon_side)
            .await
            .expect("accept_secure 应等待 helper 就绪而不是竞态失败");

        let mut got = [0u8; 3];
        desktop_client.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"ok!");
        let _ = desktop_client.shutdown().await;
        client_thread.join().unwrap();
    }

    /// **回归：桌面端 → helper 方向的字节必须原样送达**（`into_std()` 之后要设回阻塞模式）。
    ///
    /// tokio 的 `TcpStream::into_std()` **不会**把 socket 设成阻塞
    /// （文档原话：返回的 `std::net::TcpStream` 的 nonblocking 仍然是 `true`）。
    /// 不设回阻塞，`to_pipe` 线程的第一次 `read()` 立刻返回 `WouldBlock`，
    /// 旧代码把它当「桌面端断开」→ 给 helper 发 `STOP` → **helper 连上 18ms 就被杀**
    /// （真机现象：锁屏不能操作、登录界面黑屏、横幅「对方已锁定」）。
    #[cfg(windows)]
    #[tokio::test]
    async fn 桌面端写到安全通道的字节能原样送到_helper() {
        use crate::desktop::secure::pipe::{connect_and_challenge, random_challenge};
        const PAYLOAD: &[u8] = b"hello-pipe";
        let challenge = random_challenge();
        let pipe_name = crate::desktop::secure::pipe_name_for(1, &challenge);
        let server = crate::desktop::secure::pipe::NamedPipeServer::create_with_sddl(
            &pipe_name,
            "D:(A;;GA;;;WD)",
        )
        .expect("建管道");

        // helper 那头：连上管道后等 `hello-pipe` 这几个字节。
        let helper_name = pipe_name.clone();
        let helper_challenge = challenge.clone();
        let helper = std::thread::spawn(move || {
            let mut client =
                connect_and_challenge(&helper_name, &helper_challenge).expect("helper 连管道");
            let mut got = Vec::new();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            // 最多等到 deadline（读本身是阻塞的，没有数据就一直等）。
            while got.len() < PAYLOAD.len() && std::time::Instant::now() < deadline {
                let mut buf = [0u8; 64];
                let n = client.read(&mut buf).expect("helper 读管道");
                got.extend_from_slice(&buf[..n]);
            }
            got
        });
        let conn = server.accept(&challenge).expect("accept");

        // 桌面端那头：普通 TCP 连接。
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut desktop_client = TcpStream::connect(addr).await.unwrap();
        let (daemon_side, _) = listener.accept().await.unwrap();
        // 与生产路径一致：在阻塞线程池上调桥接函数（`into_std()` 需要运行时上下文）。
        tokio::task::spawn_blocking(move || bridge_pipe_and_tcp(daemon_side, conn));

        desktop_client
            .write_all(PAYLOAD)
            .await
            .expect("桌面端写安全通道");
        let got = helper.join().expect("helper 线程不该 panic");
        // 旧实现里 helper 收到的是 `STOP` 帧（`00 00 00 01 13`），不是桌面端写的字节。
        assert_eq!(got, PAYLOAD, "桌面端写的字节必须原样送到 helper");
    }
}
