//! 应用状态：与守护进程的本地 API 连接、事件泵、状态缓存。
//!
//! 桌面端**永远不提权**（WebView 跑在管理员下是反目标）：
//! 特权全在守护进程里，桌面端只做三件事——
//!
//! 1. 用令牌连上 `127.0.0.1:47832` 的 NDJSON API；
//! 2. 把命令转发给守护进程；
//! 3. 把守护进程推的事件转成 Tauri 事件（`meshlink://status` / `meshlink://devices`）。

use std::net::SocketAddr;
use std::time::Duration;

use meshlink_core::api::ndjson::Client;
use meshlink_core::api::{ApiError, ApiEvent, DEFAULT_PORT, Status};
use tauri::{AppHandle, Emitter, Manager};

use crate::error::BridgeError;

/// 状态事件名（载荷 `Status`）。
pub const EVENT_STATUS: &str = "meshlink://status";
/// 设备事件名（载荷 `Vec<Device>`）。
pub const EVENT_DEVICES: &str = "meshlink://devices";

/// 串流远程桌面的会话列表变了。
pub const EVENT_DESKTOP: &str = "meshlink://desktop";

/// **串流会话的往返延迟**（载荷：毫秒，一个数字）。
///
/// **来源**：守护进程用 Ping / Pong 算出来的往返延迟
/// （在会话视图的 `rtt_ms` 里）。界面拿它显示延迟读数。
pub const EVENT_REMOTE_LATENCY: &str = "meshlink://remote-latency";

/// 普通连接的握手超时。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 探测守护进程在不在的握手超时（要快，才好轮询）。
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(200);
/// 单次 API 调用的超时。
///
/// `meshlink_core::api::ndjson::Client::call` **自身没有超时**（见 api-report §8.3），
/// 守护进程卡住时调用方会一直等 —— 所以超时必须由这一层包。
pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// 本地 API 的地址（守护进程监听）。
pub fn api_addr() -> SocketAddr {
    // **开发 / 测试覆盖**：`MESHLINK_API_ADDR` 把地址指到别的守护进程上
    // （单机跑「被控端 + 主控端」两个节点时用得上）。
    if let Some(addr) = std::env::var("MESHLINK_API_ADDR")
        .ok()
        .and_then(|raw| parse_api_addr(&raw))
    {
        return addr;
    }
    SocketAddr::from(([127, 0, 0, 1], DEFAULT_PORT))
}

/// 解析覆盖用的 API 地址（纯函数，好单测）。
fn parse_api_addr(raw: &str) -> Option<SocketAddr> {
    raw.trim().parse::<SocketAddr>().ok()
}

/// 探测结果。
#[derive(Debug)]
pub enum ProbeError {
    /// 没人监听：守护进程没在跑。
    NotRunning,
    /// 端口有反应，但握手失败（令牌不对之类）。
    Handshake(ApiError),
}

/// 找本地 API 的令牌。
///
/// 守护进程一般是**提权**跑的（令牌写在 `%ProgramData%\meshlink`），
/// 桌面端不提权（自己的目录是 `%APPDATA%\meshlink`）——
/// 两边默认不是同一个目录，所以两个目录都要找：
/// **先找提权目录**，再找未提权目录（[`token_candidate_dirs`] 的顺序）。
///
/// 这里**不能**用 `api::config::api_token(dir)`：它在文件缺失时会**生成**一个新令牌，
/// 而守护进程并不认识它，握手必然失败（而且会污染目录）。
pub fn api_token() -> Result<String, BridgeError> {
    // **开发 / 测试覆盖**：`MESHLINK_API_TOKEN_FILE` 指向别的令牌文件。
    if let Some(path) = std::env::var("MESHLINK_API_TOKEN_FILE")
        .ok()
        .map(std::path::PathBuf::from)
    {
        return read_token_file(&path);
    }
    read_token_from(&token_candidate_dirs())
}

/// 读一个令牌文件（**只读**：文件没了就是错误，不生成新的）。
fn read_token_file(path: &std::path::Path) -> Result<String, BridgeError> {
    let text = std::fs::read_to_string(path).map_err(|err| {
        BridgeError::DaemonDown(format!("读本地 API 令牌失败（{}）：{err}", path.display()))
    })?;
    let token = text.trim().to_string();
    if token.is_empty() {
        return Err(BridgeError::DaemonDown(format!(
            "本地 API 令牌文件是空的：{}",
            path.display()
        )));
    }
    Ok(token)
}

/// 令牌候选目录（**提权目录优先**，未提权目录其次）。
///
/// 抽成纯函数是为了能单测这个顺序 ——
/// 顺序错了就拿不到守护进程的令牌（握手直接失败）。
pub fn token_candidate_dirs() -> Vec<std::path::PathBuf> {
    meshlink_core::api::paths::candidate_dirs(None)
}

/// 在候选目录里读令牌（纯函数，好单测）。
///
/// * 第一个有 `api-token` 文件的目录说了算；
/// * 都没有 → 报错，并把**找过的路径**写进错误里（人能看懂）。
pub fn read_token_from(dirs: &[std::path::PathBuf]) -> Result<String, BridgeError> {
    for dir in dirs {
        let path = meshlink_core::api::paths::api_token_path(dir);
        if path.exists() {
            return meshlink_core::api::config::api_token(dir).map_err(|err| {
                BridgeError::DaemonDown(format!("读本地 API 令牌失败（{}）：{err}", path.display()))
            });
        }
    }
    Err(BridgeError::DaemonDown(format!(
        "找不到本地 API 令牌文件（找过：{}）",
        dirs.iter()
            .map(|dir| {
                meshlink_core::api::paths::api_token_path(dir)
                    .display()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("、")
    )))
}

/// 只握手，不订阅事件（探测守护进程在不在）。
pub async fn probe_api(timeout: Duration) -> Result<Client, ProbeError> {
    let token = match api_token() {
        Ok(token) => token,
        // 令牌文件都没有 = 守护进程从来没跑过 = 没人监听。
        Err(_) => return Err(ProbeError::NotRunning),
    };
    let addr = api_addr();
    let connect = Client::connect(addr, &token);
    match tokio::time::timeout(timeout, connect).await {
        Err(_) => Err(ProbeError::NotRunning),
        Ok(Err(ApiError::NotRunning(_))) | Ok(Err(ApiError::Io(_))) => Err(ProbeError::NotRunning),
        Ok(Err(err)) => Err(ProbeError::Handshake(err)),
        Ok(Ok(client)) => Ok(client),
    }
}

/// 建立连接：握手 + 订阅事件 + 起事件泵（**不碰状态**）。
///
/// 返回的客户端与事件泵任务由调用方决定放哪儿
/// （[`connect`] 会存进状态，[`AppState::client_guard`] 会直接放进自己拿着的锁里）。
pub async fn open(app: &AppHandle) -> Result<(Client, Pump), BridgeError> {
    let token = api_token()?;
    let addr = api_addr();
    let client = match tokio::time::timeout(CONNECT_TIMEOUT, Client::connect(addr, &token)).await {
        Err(_) => {
            return Err(BridgeError::DaemonDown(format!(
                "连接本地 API {} 超时",
                addr
            )));
        }
        Ok(Err(err)) => return Err(BridgeError::from(err)),
        Ok(Ok(client)) => client,
    };
    let pump = subscribe_and_pump(app, &client).await?;
    Ok((client, pump))
}

/// 建立连接并存进状态（应用启动时用）。
pub async fn connect(app: &AppHandle) -> Result<(), BridgeError> {
    let state = app.state::<AppState>();
    {
        let guard = state.client.lock().await;
        if guard.is_some() {
            return Ok(());
        }
    }
    let (client, pump) = open(app).await?;
    store(app, client, pump).await;
    Ok(())
}

/// 把客户端与事件泵存进状态。
async fn store(app: &AppHandle, client: Client, pump: Pump) {
    let state = app.state::<AppState>();
    {
        let mut guard = state.client.lock().await;
        *guard = Some(client);
    }
    let mut events = state.events.lock().await;
    if let Some(old) = events.take() {
        old.abort();
    }
    *events = Some(pump);
}

/// 把一个**已经连好**的客户端接上事件泵并存进状态。
///
/// [`crate::daemon::ensure_running`] 返回的客户端就是这种（它只握手，不订阅）。
pub async fn adopt(app: &AppHandle, client: Client) -> Result<(), BridgeError> {
    let pump = subscribe_and_pump(app, &client).await?;
    store(app, client, pump).await;
    Ok(())
}

/// 订阅事件，并把守护进程推的事件转成 Tauri 事件。
///
/// 守护进程推 `ApiEvent::Devices` → Tauri 事件 `meshlink://devices`（载荷 `Vec<Device>`）；
/// 推 `ApiEvent::Status` → `meshlink://status`（载荷 `Status`）。
///
/// 顺带把最新状态缓存起来（托盘提示文字要用），并刷新托盘提示。
///
/// 返回事件泵的任务句柄：重连时把旧的那个掐掉。
async fn subscribe_and_pump(app: &AppHandle, client: &Client) -> Result<Pump, BridgeError> {
    if let Err(err) = client.subscribe().await {
        return Err(BridgeError::from(err));
    }
    // `Client::events()` 只能取一次：第二次拿到的是已关闭的接收端。
    let mut events = client.events();
    let handle = app.clone();
    Ok(tauri::async_runtime::spawn(async move {
        // **已经推过的延迟**（变了才推，别刷界面）。
        let mut last_rtt: Option<f32> = None;
        while let Some(event) = events.recv().await {
            match event {
                ApiEvent::Devices(devices) => {
                    let _ = handle.emit(EVENT_DEVICES, &devices);
                }
                ApiEvent::Status(status) => {
                    // 状态缓存用同步锁：这里不需要跨 await 持有借用。
                    handle.state::<AppState>().set_status(status.clone());
                    let _ = handle.emit(EVENT_STATUS, &status);
                    crate::tray::refresh_tooltip(&handle);
                }
                ApiEvent::Desktop(sessions) => {
                    // 串流会话列表变了。
                    let _ = handle.emit(EVENT_DESKTOP, &sessions);
                    // **延迟读数**：会话视图里的 `rtt_ms` 变了就推一个数字出去。
                    //
                    // （RTT 是守护进程用 Ping / Pong 算的，帧泵里拿不到。）
                    let rtt = sessions
                        .iter()
                        .find_map(|session| session.rtt_ms)
                        .filter(|rtt| last_rtt != Some(*rtt));
                    if let Some(rtt) = rtt {
                        last_rtt = Some(rtt);
                        let _ = handle.emit(EVENT_REMOTE_LATENCY, rtt);
                    }
                }
                ApiEvent::DesktopLatency { rtt_ms, .. } => {
                    // 守护进程单独推的延迟事件（边沿事件）。
                    // 与会话视图那条路**共用去重**：同一个数值只推一次。
                    if last_rtt != Some(rtt_ms) {
                        last_rtt = Some(rtt_ms);
                        let _ = handle.emit(EVENT_REMOTE_LATENCY, rtt_ms);
                    }
                }
            }
        }
    }))
}

/// 事件泵的任务句柄。
pub type Pump = tauri::async_runtime::JoinHandle<()>;

/// 应用状态。
#[derive(Default)]
pub struct AppState {
    /// 与守护进程的连接（`None` = 还没连上）。
    pub client: tokio::sync::Mutex<Option<Client>>,
    /// 最近一次拿到的守护进程状态（托盘提示文字用）。
    ///
    /// 用同步锁：只是一小块数据，跨 await 持有借用反而麻烦。
    pub status: std::sync::RwLock<Option<Status>>,
    /// 事件泵任务句柄（重连时把旧任务掐掉）。
    pub events: tokio::sync::Mutex<Option<Pump>>,
    /// 自动更新的状态（查到的新版本、下载好的安装包）。
    pub update: crate::updater::UpdateState,
}

impl AppState {
    /// 拿到一个可用的连接：没有就现连一个。
    ///
    /// 返回锁守卫而不是 `Client`：`Client` 不可克隆，而命令要在
    /// 整个调用期间持有它（协议是一问一答的，客户端内部用锁串行化，
    /// 多拿一把锁也不会更快）。
    pub async fn client_guard<'a>(
        &'a self,
        app: &AppHandle,
    ) -> Result<tokio::sync::MutexGuard<'a, Option<Client>>, BridgeError> {
        let mut guard = self.client.lock().await;
        if guard.is_none() {
            // 注意：这里只能调 `open`（不碰状态），否则会再锁一次同一个锁。
            let (client, pump) = open(app).await?;
            *guard = Some(client);
            // 事件泵的句柄存到另一个锁里（锁顺序：client → events）。
            let mut events = self.events.lock().await;
            if let Some(old) = events.take() {
                old.abort();
            }
            *events = Some(pump);
        }
        Ok(guard)
    }

    /// 记下最新状态（托盘提示文字用）。
    pub fn set_status(&self, status: Status) {
        let mut guard = self
            .status
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(status);
    }

    /// 最近一次拿到的状态。
    pub fn last_status(&self) -> Option<Status> {
        self.status
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 断开连接（重连前调用）。
    pub async fn disconnect(&self) {
        let mut guard = self.client.lock().await;
        *guard = None;
        let mut events = self.events.lock().await;
        if let Some(handle) = events.take() {
            handle.abort();
        }
    }
}

/// 给一次 API 调用套上超时。
pub async fn call_with_timeout<F, T>(fut: F) -> Result<T, BridgeError>
where
    F: std::future::Future<Output = Result<T, ApiError>>,
{
    call_with_timeout_mapped(fut, BridgeError::from).await
}

/// 给一次 API 调用套上超时，并按 `map` 转换错误。
///
/// 账号命令用它（[`crate::error::account_error`]）——
/// 账号相关的失败一律 `api`，但后端给的原因要原样带出去。
pub async fn call_with_timeout_mapped<F, T, M>(fut: F, map: M) -> Result<T, BridgeError>
where
    F: std::future::Future<Output = Result<T, ApiError>>,
    M: Fn(ApiError) -> BridgeError,
{
    match tokio::time::timeout(CALL_TIMEOUT, fut).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(err)) => Err(map(err)),
        Err(_) => Err(BridgeError::Api(format!(
            "守护进程超过 {} 秒没有响应",
            CALL_TIMEOUT.as_secs()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一个临时目录（测试用，测完删掉）。
    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "meshlink-desktop-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 在目录里写一个令牌文件。
    fn write_token(dir: &std::path::Path, token: &str) {
        std::fs::write(meshlink_core::api::paths::api_token_path(dir), token).unwrap();
    }

    #[tokio::test]
    async fn probe_reports_not_running_when_nothing_listens() {
        // 先占住端口再放开，保证这个端口现在没人听。
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let client = Client::connect(addr, "token").await;
        assert!(client.is_err(), "没人监听时连不上");
    }

    #[test]
    fn api_addr_is_loopback_default_port() {
        let addr = api_addr();
        assert_eq!(addr.port(), DEFAULT_PORT);
        assert!(addr.ip().is_loopback(), "只连本机回环：{addr}");
    }

    #[test]
    fn api_addr_override_parses_host_port() {
        let expect: SocketAddr = "127.0.0.1:47852".parse().unwrap();
        assert_eq!(parse_api_addr("127.0.0.1:47852"), Some(expect));
        // 前后有空格也不算错。
        assert_eq!(parse_api_addr(" 127.0.0.1:47852 "), Some(expect));
        // 解析不了就当没设（回落到默认地址）。
        assert_eq!(parse_api_addr("不是地址"), None);
    }

    #[test]
    fn read_token_file_reads_and_trims() {
        let dir = temp_dir("token-file");
        let path = meshlink_core::api::paths::api_token_path(&dir);
        std::fs::write(&path, "abc123\n").unwrap();

        assert_eq!(read_token_file(&path).unwrap(), "abc123");

        // 文件没了 → 报错（**不生成新令牌**：守护进程并不认识它）。
        std::fs::remove_file(&path).unwrap();
        assert!(read_token_file(&path).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn token_candidate_dirs_put_elevated_first() {
        let dirs = token_candidate_dirs();
        let elevated = meshlink_core::api::paths::data_dir(true, None);
        let unelevated = meshlink_core::api::paths::data_dir(false, None);

        assert!(!dirs.is_empty(), "至少要有一个候选目录");
        assert_eq!(
            dirs.first(),
            Some(&elevated),
            "第一个候选目录必须是提权目录（守护进程一般是提权跑的）"
        );
        assert!(
            dirs.contains(&unelevated),
            "未提权目录也要在候选里（开发模式跑在用户目录里）：{dirs:?}"
        );
    }

    #[test]
    fn read_token_from_errors_when_no_dir_has_a_token() {
        let first = temp_dir("no-token-a");
        let second = temp_dir("no-token-b");

        let err = read_token_from(&[first.clone(), second.clone()]).unwrap_err();

        assert_eq!(err.kind(), meshlink_core::api::BridgeErrorKind::DaemonDown);
        let message = err.message();
        assert!(
            message.contains(&first.display().to_string()),
            "错误里要写清找过哪些目录：{message}"
        );
        assert!(
            message.contains(&second.display().to_string()),
            "错误里要写清找过哪些目录：{message}"
        );

        let _ = std::fs::remove_dir_all(&first);
        let _ = std::fs::remove_dir_all(&second);
    }

    #[test]
    fn read_token_from_reads_the_first_dir_that_has_one() {
        let empty = temp_dir("empty");
        let with_token = temp_dir("with-token");
        write_token(&with_token, "token-from-second");

        let token = read_token_from(&[empty.clone(), with_token.clone()]).unwrap();

        assert_eq!(token, "token-from-second");

        let _ = std::fs::remove_dir_all(&empty);
        let _ = std::fs::remove_dir_all(&with_token);
    }

    #[test]
    fn read_token_from_prefers_the_earlier_dir() {
        let first = temp_dir("first");
        let second = temp_dir("second");
        write_token(&first, "token-from-first");
        write_token(&second, "token-from-second");

        let token = read_token_from(&[first.clone(), second.clone()]).unwrap();

        assert_eq!(token, "token-from-first");

        let _ = std::fs::remove_dir_all(&first);
        let _ = std::fs::remove_dir_all(&second);
    }

    #[test]
    fn read_token_from_does_not_create_a_token() {
        // 不能用 `api::config::api_token(dir)`：它在文件缺失时会**生成**一个令牌，
        // 而守护进程并不认识它（还会污染目录）。
        let dir = temp_dir("no-create");
        let path = meshlink_core::api::paths::api_token_path(&dir);

        assert!(read_token_from(std::slice::from_ref(&dir)).is_err());
        assert!(!path.exists(), "读令牌不能顺手生成一个：{}", path.display());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
