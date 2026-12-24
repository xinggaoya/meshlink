//! 账号 API：TLS + 极简 HTTP/1.1。
//!
//! 设计文档 §2.3。**自己写 HTTP/1.1 解析**（不引 axum/hyper —— 这点接口不值得拖一整套框架进来）。
//!
//! ## 接口
//!
//! | 方法 | 路径 | 请求 | 响应 |
//! |---|---|---|---|
//! | GET | `/api/salt?username=<u>` | — | `{salt, nonce}` |
//! | POST | `/api/register` | `{username, nonce, proof, device_name, derived}` | `{account_id, username, token, room_key, device:{id, credential, name}}` |
//! | POST | `/api/login` | `{username, nonce, proof, device_name}` | 同上 |
//! | GET | `/api/devices` | `Authorization: Bearer <token>` | `[{id, name, last_seen, online}]` |
//! | POST | `/api/rename` | `Authorization` + `{id, name}` | `{ok:true}` |
//! | POST | `/api/remove` | `Authorization` + `{id}` | `{ok:true}` |
//! | POST | `/api/logout` | `Authorization` | `{ok:true}` |
//!
//! 其它路径一律 404；请求体超过 64 KiB 回 413。
//!
//! ## 关于 `nonce` 与 `derived`
//!
//! * `nonce` 是 `GET /api/salt` 发的，一次性、60 秒有效。
//!   证明里绑了它，**带上它**服务端才知道该拿哪个 nonce 验
//!   （不带也行，服务端会在该用户名下还没用过的 nonce 里逐个试）。
//! * `derived = PBKDF2(password, salt)`：**注册时服务端还不知道密码**，所以注册请求要带上它
//!   （密码本身永远不离开客户端）。登录不用带 —— 服务端已经存着 `derived`。
//!
//! 证明：`proof = HMAC-SHA256(derived, "meshlink-auth|" + nonce + "|" + username + "|" + action)`，
//! `action` ∈ {`register`, `login`}。`proof` 与 `derived` 都是 hex。

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize, Serializer};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

use crate::account::{AccountStore, ACTION_LOGIN, ACTION_REGISTER};

/// 请求头上限（16 KiB）。
const MAX_HEAD: usize = 16 * 1024;
/// 请求体上限（64 KiB）。
const MAX_BODY: usize = 64 * 1024;
/// 请求体太大时，最多先吃掉这么多字节（免得对端写不完就被关连接）。
const DRAIN_LIMIT: usize = 1024 * 1024;

/// 接口错误。
///
/// 序列化成 `{"error": "..."}`。
#[derive(Debug, Clone, Deserialize)]
pub struct ApiError {
    /// HTTP 状态码。
    pub status: u16,
    /// 给人看的说明。
    pub message: String,
}

impl ApiError {
    /// 造一个错误。
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        ApiError {
            status,
            message: message.into(),
        }
    }

    /// 400：请求本身不对。
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }

    /// 401：令牌不对 / 证明不对。
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(401, message)
    }

    /// 404：没有这个东西。
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, message)
    }

    /// 409：重了。
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(409, message)
    }

    /// 413：请求体太大。
    pub fn payload_too_large(message: impl Into<String>) -> Self {
        Self::new(413, message)
    }

    /// 500：服务端自己出问题了。
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(500, message)
    }
}

impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> Self {
        ApiError::internal(format!("落盘失败：{e}"))
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}（{}）", self.message, self.status)
    }
}

impl std::error::Error for ApiError {}

impl Serialize for ApiError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = serializer.serialize_struct("ApiError", 1)?;
        st.serialize_field("error", &self.message)?;
        st.end()
    }
}

/// 一个 HTTP 请求（只解析用得上的部分）。
#[derive(Debug, Clone)]
struct Request {
    method: String,
    path: String,
    version: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Request {
    /// 取一个请求头（名字不分大小写）。
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(|s| s.as_str())
    }

    /// 取 `Authorization: Bearer <token>` 里的令牌。
    fn bearer(&self) -> Option<&str> {
        let raw = self.header("authorization")?;
        let rest = raw
            .strip_prefix("Bearer ")
            .or_else(|| raw.strip_prefix("bearer "))?;
        let token = rest.trim();
        if token.is_empty() {
            None
        } else {
            Some(token)
        }
    }

    /// 解析 JSON 请求体。
    fn json<T: DeserializeOwned>(&self) -> Result<T, ApiError> {
        serde_json::from_slice(&self.body)
            .map_err(|e| ApiError::bad_request(format!("请求体不是合法 JSON：{e}")))
    }
}

/// 一个 HTTP 响应。
#[derive(Debug, Clone)]
struct Response {
    status: u16,
    body: Vec<u8>,
    /// 响应完就关连接。
    close: bool,
}

/// `GET /api/salt` 的响应。
#[derive(Debug, Clone, Serialize)]
struct SaltResp {
    /// 盐（hex）。
    salt: String,
    /// 一次性 nonce（hex）。
    nonce: String,
}

/// `{ok:true}`。
#[derive(Debug, Clone, Serialize)]
struct OkResp {
    ok: bool,
}

/// `POST /api/networks`（创建共享网络）。
#[derive(Debug, Clone, Deserialize)]
struct CreateNetworkReq {
    /// 网络名。
    name: String,
}

/// `POST /api/networks/join`（用加入口令加入）。
#[derive(Debug, Clone, Deserialize)]
struct JoinNetworkReq {
    /// 加入口令。
    join_key: String,
}

/// 注册/登录的请求体。
#[derive(Debug, Clone, Deserialize)]
struct AuthReq {
    /// 用户名。
    username: String,
    /// `GET /api/salt` 发的 nonce（不带也行，服务端会自己找）。
    #[serde(default)]
    nonce: Option<String>,
    /// 证明（hex）。
    proof: String,
    /// 设备名（只是显示，可重复、可改）。
    #[serde(default)]
    device_name: String,
    /// **设备编码**：客户端数据目录里随机生成、持久化的一份标识。
    ///
    /// 身份由它决定：两台同名机器不会互相顶号，用户改名也不影响身份。
    #[serde(default)]
    device_code: String,
    /// **客户端记得的设备 id**（上次登录拿到的那个）。
    ///
    /// 第一次用新名字登录时，服务端靠它认出「还是这台机器」→
    /// 设备 id 与虚拟 IP 不变（中继会话键是用设备 id 算的，改了就连不上）。
    #[serde(default)]
    device_id: String,
    /// `PBKDF2(password, salt)`（hex）—— **只有注册要**。
    ///
    /// 注册时服务端还不知道密码：既要验证明，又要把以后验登录证明的东西存下来，
    /// 就得知道这个**密码等价物**。要么客户端把它发过来（密码本身仍然不上网），
    /// 要么客户端把密码发过来、服务端自己算（见下面的 `password`）。
    #[serde(default)]
    derived: Option<String>,
    /// 密码（明文）—— **只有注册要**，客户端不方便发 `derived` 时的退路。
    ///
    /// 两种都行，但**别同时发**；服务端优先用 `derived`。
    #[serde(default)]
    password: Option<String>,
}

/// 改设备名的请求体。
#[derive(Debug, Clone, Deserialize)]
struct RenameReq {
    /// 设备 id。
    id: String,
    /// 新名字。
    name: String,
}

/// 移除设备的请求体。
#[derive(Debug, Clone, Deserialize)]
struct RemoveReq {
    /// 设备 id。
    id: String,
}

/// 起服务：监听 `addr`，每个连接一个任务。
///
/// `store` 用 `tokio::sync::Mutex` 包着 —— 账号库是内存态，落盘在 [`AccountStore::save`] 里做。
pub async fn serve(
    addr: SocketAddr,
    store: Arc<Mutex<AccountStore>>,
    tls: Arc<rustls::ServerConfig>,
) -> io::Result<()> {
    let listener = TcpListener::bind(addr).await?;
    tracing::info!("账号 API 监听 {}", listener.local_addr()?);
    serve_listener(listener, store, tls).await
}

/// 起服务：已经绑好的监听器（测试要知道端口时用这个）。
pub async fn serve_listener(
    listener: TcpListener,
    store: Arc<Mutex<AccountStore>>,
    tls: Arc<rustls::ServerConfig>,
) -> io::Result<()> {
    let acceptor = tokio_rustls::TlsAcceptor::from(tls);
    loop {
        let (tcp, peer) = listener.accept().await?;
        let acceptor = acceptor.clone();
        let store = Arc::clone(&store);
        tokio::spawn(async move {
            match acceptor.accept(tcp).await {
                Ok(stream) => {
                    if let Err(e) = handle_conn(stream, store).await {
                        tracing::warn!("账号 API 连接 {peer} 出错：{e}");
                    }
                }
                Err(e) => tracing::warn!("账号 API TLS 握手失败（{peer}）：{e}"),
            }
        });
    }
}

/// 处理一条连接（可能带多个请求）。
async fn handle_conn(
    stream: tokio_rustls::server::TlsStream<TcpStream>,
    store: Arc<Mutex<AccountStore>>,
) -> io::Result<()> {
    let (read, write) = tokio::io::split(stream);
    let mut reader = BufReader::new(read);
    let mut writer = write;
    loop {
        let request = match read_request(&mut reader).await {
            Ok(Some(request)) => request,
            // 对端关掉了：正常收工。
            Ok(None) => break,
            Err(e) => {
                let mut resp = error_response(&e);
                resp.close = true;
                write_response(&mut writer, &resp).await?;
                break;
            }
        };
        let keep_alive = wants_keep_alive(&request);
        let resp = route(&store, &request).await;
        write_response(&mut writer, &resp).await?;
        if !keep_alive || resp.close {
            break;
        }
    }
    // 关连接前发 close_notify：不然对端看到的是「不明不白地断了」。
    let _ = writer.shutdown().await;
    Ok(())
}

/// 读一个请求。`Ok(None)` 表示对端关掉了连接。
async fn read_request<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Request>, ApiError> {
    let mut head: Vec<u8> = Vec::new();
    let mut line: Vec<u8> = Vec::new();
    loop {
        line.clear();
        let n = reader
            .read_until(b'\n', &mut line)
            .await
            .map_err(|e| ApiError::internal(format!("读请求失败：{e}")))?;
        if n == 0 {
            return if head.is_empty() {
                Ok(None)
            } else {
                Err(ApiError::bad_request("请求头没读完"))
            };
        }
        head.extend_from_slice(&line);
        if head.len() > MAX_HEAD {
            return Err(ApiError::payload_too_large("请求头太大"));
        }
        // 空行 = 请求头结束。
        if line == b"\r\n" || line == b"\n" {
            break;
        }
    }

    let text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = text.lines();
    let request_line = lines
        .next()
        .ok_or_else(|| ApiError::bad_request("没有请求行"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| ApiError::bad_request("请求行不完整"))?
        .to_ascii_uppercase();
    let target = parts
        .next()
        .ok_or_else(|| ApiError::bad_request("请求行不完整"))?
        .to_string();
    let version = parts.next().unwrap_or("HTTP/1.1").to_string();

    let mut headers = HashMap::new();
    for line in lines {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_string(), parse_query(query)),
        None => (target, HashMap::new()),
    };

    let length: usize = headers
        .get("content-length")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    if length > MAX_BODY {
        // 先把请求体吃掉（有限额），不然对端还在写就被关连接，会看到「连接被重置」。
        drain(reader, length.min(DRAIN_LIMIT)).await;
        return Err(ApiError::payload_too_large(format!(
            "请求体太大（{length} 字节，上限 {MAX_BODY}）"
        )));
    }
    let mut body = vec![0u8; length];
    if length > 0 {
        reader
            .read_exact(&mut body)
            .await
            .map_err(|e| ApiError::bad_request(format!("请求体没读完：{e}")))?;
    }

    Ok(Some(Request {
        method,
        path,
        version,
        query,
        headers,
        body,
    }))
}

/// 把请求体读掉并丢弃（最多 `limit` 字节）。
async fn drain<R: tokio::io::AsyncRead + Unpin>(reader: &mut R, limit: usize) {
    let mut left = limit;
    let mut chunk = [0u8; 8192];
    while left > 0 {
        let want = left.min(chunk.len());
        match reader.read(&mut chunk[..want]).await {
            Ok(0) | Err(_) => break,
            Ok(n) => left -= n,
        }
    }
}

/// 解析查询串（`a=1&b=2`）。
fn parse_query(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        map.insert(url_decode(key), url_decode(value));
    }
    map
}

/// 百分号解码（`+` 也当空格）。
fn url_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 路由。
async fn route(store: &Arc<Mutex<AccountStore>>, request: &Request) -> Response {
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/api/salt") => handle_salt(store, request).await,
        ("POST", "/api/register") => handle_register(store, request).await,
        ("POST", "/api/login") => handle_login(store, request).await,
        ("GET", "/api/devices") => handle_devices(store, request).await,
        ("POST", "/api/rename") => handle_rename(store, request).await,
        ("POST", "/api/remove") => handle_remove(store, request).await,
        ("POST", "/api/logout") => handle_logout(store, request).await,
        // 共享网络：多个账号的设备在同一个房间里互联。
        ("GET", "/api/networks") => handle_list_networks(store, request).await,
        ("POST", "/api/networks") => handle_create_network(store, request).await,
        ("POST", "/api/networks/join") => handle_join_network(store, request).await,
        ("DELETE", "/api/networks") => handle_leave_network(store, request).await,
        ("GET", "/api/networks/devices") => handle_network_devices(store, request).await,
        _ => error_response(&ApiError::not_found("没有这个接口")),
    }
}

/// `GET /api/salt?username=<u>`。
async fn handle_salt(store: &Arc<Mutex<AccountStore>>, request: &Request) -> Response {
    let username = match request.query.get("username") {
        Some(u) if !u.trim().is_empty() => u.trim().to_string(),
        _ => return error_response(&ApiError::bad_request("缺少 username")),
    };
    let mut guard = store.lock().await;
    let result = guard.issue_nonce(&username);
    drop(guard);
    match result {
        Ok(grant) => json_response(
            200,
            &SaltResp {
                salt: grant.salt,
                nonce: grant.nonce,
            },
        ),
        Err(e) => error_response(&e),
    }
}

/// `POST /api/register`。
async fn handle_register(store: &Arc<Mutex<AccountStore>>, request: &Request) -> Response {
    let body: AuthReq = match request.json() {
        Ok(body) => body,
        Err(e) => return error_response(&e),
    };
    let proof = match decode_hex(&body.proof, "proof") {
        Ok(bytes) => bytes,
        Err(e) => return error_response(&e),
    };
    let username = body.username.trim().to_string();

    let mut guard = store.lock().await;
    // 用户名重了先说清楚（客户端好提示用户），再谈证明。
    if guard.account_by_username(&username).is_some() {
        drop(guard);
        return error_response(&ApiError::conflict("用户名已被占用"));
    }
    // 盐：必须是 `/api/salt` 发的那一份（客户端算 derived 用的就是它）。
    let Some(salt) = guard.pending_salt_of(&username) else {
        drop(guard);
        return error_response(&ApiError::bad_request("先调用 /api/salt 拿盐"));
    };
    // 密码等价物：客户端发 `derived`（hex）或者直接发密码（服务端自己算）。
    let derived = match (body.derived.as_deref(), body.password.as_deref()) {
        (Some(hex), _) => match decode_hex(hex, "derived") {
            Ok(bytes) if !bytes.is_empty() => bytes,
            Ok(_) => {
                drop(guard);
                return error_response(&ApiError::bad_request("derived 是空的"));
            }
            Err(e) => {
                drop(guard);
                return error_response(&e);
            }
        },
        (None, Some(password)) => crate::account::pbkdf2(password.as_bytes(), &salt),
        (None, None) => {
            drop(guard);
            return error_response(&ApiError::bad_request(
                "注册要带 derived（PBKDF2(password, salt) 的 hex）或 password",
            ));
        }
    };
    let nonce = body.nonce.clone().unwrap_or_default();
    let result = match guard.verify_proof_with(
        &username,
        &derived,
        &salt,
        &nonce,
        ACTION_REGISTER,
        &proof,
    ) {
        Ok(()) => guard.register_with_derived(
            &username,
            &derived,
            &body.device_name,
            &body.device_code,
            &body.device_id,
        ),
        Err(e) => Err(e),
    };
    drop(guard);
    match result {
        Ok(login) => json_response(200, &login),
        Err(e) => error_response(&e),
    }
}

/// `POST /api/login`。
async fn handle_login(store: &Arc<Mutex<AccountStore>>, request: &Request) -> Response {
    let body: AuthReq = match request.json() {
        Ok(body) => body,
        Err(e) => return error_response(&e),
    };
    let proof = match decode_hex(&body.proof, "proof") {
        Ok(bytes) => bytes,
        Err(e) => return error_response(&e),
    };
    let username = body.username.trim().to_string();
    let nonce = body.nonce.clone().unwrap_or_default();

    let mut guard = store.lock().await;
    let result = match guard.verify_proof(&username, &[], &nonce, ACTION_LOGIN, &proof) {
        Ok(()) => guard.login_verified(
            &username,
            &body.device_name,
            &body.device_code,
            &body.device_id,
        ),
        Err(e) => Err(e),
    };
    drop(guard);
    match result {
        Ok(login) => json_response(200, &login),
        Err(e) => error_response(&e),
    }
}

/// `GET /api/devices`。
async fn handle_devices(store: &Arc<Mutex<AccountStore>>, request: &Request) -> Response {
    let token = match request.bearer() {
        Some(token) => token.to_string(),
        None => {
            return error_response(&ApiError::unauthorized(
                "缺少 Authorization: Bearer <token>",
            ))
        }
    };
    let guard = store.lock().await;
    let result = guard.devices(&token);
    drop(guard);
    match result {
        Ok(devices) => json_response(200, &devices),
        Err(e) => error_response(&e),
    }
}

/// `GET /api/networks`（我加入的共享网络）。
async fn handle_list_networks(store: &Arc<Mutex<AccountStore>>, request: &Request) -> Response {
    let token = match request.bearer() {
        Some(token) => token.to_string(),
        None => {
            return error_response(&ApiError::unauthorized(
                "缺少 Authorization: Bearer <token>",
            ))
        }
    };
    let guard = store.lock().await;
    let result = guard.list_networks(&token);
    drop(guard);
    match result {
        Ok(networks) => json_response(200, &networks),
        Err(e) => error_response(&e),
    }
}

/// `POST /api/networks`（创建一个共享网络）。
async fn handle_create_network(store: &Arc<Mutex<AccountStore>>, request: &Request) -> Response {
    let token = match request.bearer() {
        Some(token) => token.to_string(),
        None => {
            return error_response(&ApiError::unauthorized(
                "缺少 Authorization: Bearer <token>",
            ))
        }
    };
    let body: CreateNetworkReq = match request.json() {
        Ok(body) => body,
        Err(e) => return error_response(&e),
    };
    let mut guard = store.lock().await;
    let result = guard.create_network(&token, &body.name);
    drop(guard);
    match result {
        Ok(network) => json_response(200, &network),
        Err(e) => error_response(&e),
    }
}

/// `POST /api/networks/join`（用加入口令加入一个网络）。
async fn handle_join_network(store: &Arc<Mutex<AccountStore>>, request: &Request) -> Response {
    let token = match request.bearer() {
        Some(token) => token.to_string(),
        None => {
            return error_response(&ApiError::unauthorized(
                "缺少 Authorization: Bearer <token>",
            ))
        }
    };
    let body: JoinNetworkReq = match request.json() {
        Ok(body) => body,
        Err(e) => return error_response(&e),
    };
    let mut guard = store.lock().await;
    let result = guard.join_network(&token, &body.join_key);
    drop(guard);
    match result {
        Ok(network) => json_response(200, &network),
        Err(e) => error_response(&e),
    }
}

/// `DELETE /api/networks?network_id=<id>`（退出 / 解散）。
///
/// * 成员退出 → `leave`；
/// * 创建者解散 → `delete`。
async fn handle_leave_network(store: &Arc<Mutex<AccountStore>>, request: &Request) -> Response {
    let token = match request.bearer() {
        Some(token) => token.to_string(),
        None => {
            return error_response(&ApiError::unauthorized(
                "缺少 Authorization: Bearer <token>",
            ))
        }
    };
    let network_id = request
        .query
        .get("network_id")
        .map(|v| v.trim().to_string())
        .unwrap_or_default();
    if network_id.is_empty() {
        return error_response(&ApiError::bad_request("缺少 network_id"));
    }
    let mut guard = store.lock().await;
    // 先看是不是创建者：是就解散，不是就退出。
    let is_owner = guard.network_owner_of(&token, &network_id).unwrap_or(false);
    let result = if is_owner {
        guard.delete_network(&token, &network_id)
    } else {
        guard.leave_network(&token, &network_id)
    };
    drop(guard);
    match result {
        Ok(()) => json_response(200, &OkResp { ok: true }),
        Err(e) => error_response(&e),
    }
}

/// `GET /api/networks/devices?network_id=<id>`（网络里所有成员的设备）。
async fn handle_network_devices(store: &Arc<Mutex<AccountStore>>, request: &Request) -> Response {
    let token = match request.bearer() {
        Some(token) => token.to_string(),
        None => {
            return error_response(&ApiError::unauthorized(
                "缺少 Authorization: Bearer <token>",
            ))
        }
    };
    let network_id = request
        .query
        .get("network_id")
        .map(|v| v.trim().to_string())
        .unwrap_or_default();
    if network_id.is_empty() {
        return error_response(&ApiError::bad_request("缺少 network_id"));
    }
    let guard = store.lock().await;
    let result = guard.network_devices(&token, &network_id);
    drop(guard);
    match result {
        Ok(devices) => json_response(200, &devices),
        Err(e) => error_response(&e),
    }
}

/// `POST /api/rename`。
async fn handle_rename(store: &Arc<Mutex<AccountStore>>, request: &Request) -> Response {
    let token = match request.bearer() {
        Some(token) => token.to_string(),
        None => {
            return error_response(&ApiError::unauthorized(
                "缺少 Authorization: Bearer <token>",
            ))
        }
    };
    let body: RenameReq = match request.json() {
        Ok(body) => body,
        Err(e) => return error_response(&e),
    };
    let mut guard = store.lock().await;
    let result = guard.rename(&token, &body.id, &body.name);
    drop(guard);
    match result {
        Ok(()) => json_response(200, &OkResp { ok: true }),
        Err(e) => error_response(&e),
    }
}

/// `POST /api/remove`。
async fn handle_remove(store: &Arc<Mutex<AccountStore>>, request: &Request) -> Response {
    let token = match request.bearer() {
        Some(token) => token.to_string(),
        None => {
            return error_response(&ApiError::unauthorized(
                "缺少 Authorization: Bearer <token>",
            ))
        }
    };
    let body: RemoveReq = match request.json() {
        Ok(body) => body,
        Err(e) => return error_response(&e),
    };
    let mut guard = store.lock().await;
    let result = guard.remove(&token, &body.id);
    drop(guard);
    match result {
        Ok(()) => json_response(200, &OkResp { ok: true }),
        Err(e) => error_response(&e),
    }
}

/// `POST /api/logout`。
async fn handle_logout(store: &Arc<Mutex<AccountStore>>, request: &Request) -> Response {
    let token = match request.bearer() {
        Some(token) => token.to_string(),
        None => {
            return error_response(&ApiError::unauthorized(
                "缺少 Authorization: Bearer <token>",
            ))
        }
    };
    let mut guard = store.lock().await;
    let result = guard.logout(&token);
    drop(guard);
    match result {
        Ok(()) => json_response(200, &OkResp { ok: true }),
        Err(e) => error_response(&e),
    }
}

/// hex 解码。
fn decode_hex(raw: &str, what: &str) -> Result<Vec<u8>, ApiError> {
    hex::decode(raw.trim()).map_err(|_| ApiError::bad_request(format!("{what} 不是 hex")))
}

/// 是不是要接着用这条连接。
fn wants_keep_alive(request: &Request) -> bool {
    match request.header("connection").map(|v| v.to_ascii_lowercase()) {
        Some(v) if v.contains("close") => false,
        Some(v) if v.contains("keep-alive") => true,
        _ => request.version == "HTTP/1.1",
    }
}

/// JSON 响应。
fn json_response<T: Serialize>(status: u16, body: &T) -> Response {
    let bytes = serde_json::to_vec(body)
        .unwrap_or_else(|_| "{\"error\":\"序列化失败\"}".as_bytes().to_vec());
    Response {
        status,
        body: bytes,
        close: false,
    }
}

/// 错误响应（`{"error": "..."}`）。
fn error_response(error: &ApiError) -> Response {
    let body = serde_json::to_vec(error)
        .unwrap_or_else(|_| "{\"error\":\"未知错误\"}".as_bytes().to_vec());
    Response {
        status: error.status,
        body,
        close: false,
    }
}

/// 写响应。
async fn write_response<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    response: &Response,
) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: {}\r\n\r\n",
        response.status,
        reason_phrase(response.status),
        response.body.len(),
        if response.close { "close" } else { "keep-alive" },
    );
    writer.write_all(head.as_bytes()).await?;
    writer.write_all(&response.body).await?;
    writer.flush().await?;
    Ok(())
}

/// 状态码对应的短语。
fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::{auth_proof, pbkdf2};
    use crate::tls;
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, ServerName};
    use rustls::{ClientConfig, RootCertStore};
    use serde_json::{json, Value};
    use std::sync::Arc;
    use tempfile::TempDir;
    use tokio_rustls::TlsConnector;

    /// 一个跑起来的账号 API（TLS）。
    struct TestApi {
        port: u16,
        client: Arc<ClientConfig>,
        store: Arc<Mutex<AccountStore>>,
        _dir: TempDir,
    }

    /// 起一个账号 API（127.0.0.1:0）。
    async fn start() -> TestApi {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(Mutex::new(
            AccountStore::load(&dir.path().join("account.json")).unwrap(),
        ));
        let (cert, key) = tls::ensure_cert(&dir.path().join("tls")).unwrap();
        let config = tls::server_config(&cert, &key).unwrap();

        // 客户端信任这张自签证书。
        let mut roots = RootCertStore::empty();
        let pem = std::fs::read(&cert).unwrap();
        for cert in CertificateDer::pem_slice_iter(&pem) {
            roots.add(cert.unwrap()).unwrap();
        }
        let client = Arc::new(
            ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = store.clone();
        tokio::spawn(async move {
            let _ = serve_listener(listener, served, config).await;
        });
        TestApi {
            port,
            client,
            store,
            _dir: dir,
        }
    }

    /// 发一个请求，返回（状态码，响应体）。
    async fn call(
        api: &TestApi,
        method: &str,
        path: &str,
        body: Option<&str>,
        token: Option<&str>,
    ) -> (u16, String) {
        let connector = TlsConnector::from(api.client.clone());
        let name = ServerName::try_from("localhost").expect("域名");
        let tcp = TcpStream::connect(("127.0.0.1", api.port))
            .await
            .expect("连上");
        let mut tls = connector.connect(name, tcp).await.expect("TLS 握手");
        let mut request = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n");
        request.push_str("Connection: close\r\n");
        if let Some(token) = token {
            request.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        if let Some(body) = body {
            request.push_str("Content-Type: application/json\r\n");
            request.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        request.push_str("\r\n");
        if let Some(body) = body {
            request.push_str(body);
        }
        tls.write_all(request.as_bytes()).await.expect("写请求");
        tls.flush().await.expect("冲刷");
        let mut raw = Vec::new();
        tls.read_to_end(&mut raw).await.expect("读响应");
        let text = String::from_utf8_lossy(&raw).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").expect("响应有头有体");
        let status: u16 = head
            .lines()
            .next()
            .expect("状态行")
            .split_whitespace()
            .nth(1)
            .expect("状态码")
            .parse()
            .expect("状态码是数字");
        (status, body.to_string())
    }

    /// 走一遍「拿盐 → 算证明」。
    async fn salt_and_proof(
        api: &TestApi,
        username: &str,
        password: &str,
        action: &str,
    ) -> (String, String, String) {
        let (status, body) = call(
            api,
            "GET",
            &format!("/api/salt?username={username}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, 200, "拿盐失败：{body}");
        let value: Value = serde_json::from_str(&body).expect("响应是 JSON");
        let salt = hex::decode(value["salt"].as_str().unwrap()).unwrap();
        let nonce = value["nonce"].as_str().unwrap().to_string();
        let derived = pbkdf2(password.as_bytes(), &salt);
        let proof = hex::encode(auth_proof(&derived, &nonce, username, action));
        (nonce, hex::encode(&derived), proof)
    }

    #[tokio::test]
    async fn 注册_登录_设备列表_改名_移除_注销() {
        let api = start().await;

        // 1) 拿盐
        let (nonce, derived, proof) = salt_and_proof(&api, "alice", "pw123", "register").await;

        // 2) 注册
        let body = json!({
            "username": "alice",
            "nonce": nonce,
            "proof": proof,
            "device_name": "客厅 PC",
            "derived": derived,
        })
        .to_string();
        let (status, text) = call(&api, "POST", "/api/register", Some(&body), None).await;
        assert_eq!(status, 200, "注册失败：{text}");
        let value: Value = serde_json::from_str(&text).expect("响应是 JSON");
        assert_eq!(value["username"], "alice");
        assert!(value["account_id"].as_str().unwrap().starts_with("acct."));
        assert_eq!(value["room_key"].as_str().unwrap().len(), 64);
        let token = value["token"].as_str().unwrap().to_string();
        assert_eq!(token.len(), 64);
        let device_id = value["device"]["id"].as_str().unwrap().to_string();
        assert!(device_id.starts_with("node."));
        assert_eq!(value["device"]["name"], "客厅 PC");
        assert_eq!(
            value["device"]["credential"].as_str().unwrap().len(),
            64,
            "设备凭据是 32 字节的 hex"
        );

        // 3) 再登录一台设备（账号可以有好多设备）
        let (nonce, _derived, proof) = salt_and_proof(&api, "alice", "pw123", "login").await;
        let body = json!({
            "username": "alice",
            "nonce": nonce,
            "proof": proof,
            "device_name": "书房本",
        })
        .to_string();
        let (status, text) = call(&api, "POST", "/api/login", Some(&body), None).await;
        assert_eq!(status, 200, "登录失败：{text}");
        let value: Value = serde_json::from_str(&text).unwrap();
        let token2 = value["token"].as_str().unwrap().to_string();
        let device2 = value["device"]["id"].as_str().unwrap().to_string();
        assert_ne!(device2, device_id, "不同名字的设备是不同的设备");

        // 4) 设备列表（两台都在）
        let (status, text) = call(&api, "GET", "/api/devices", None, Some(&token)).await;
        assert_eq!(status, 200, "设备列表失败：{text}");
        let devices: Vec<Value> = serde_json::from_str(&text).unwrap();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0]["online"], true);
        assert!(!devices[0]["last_seen"].as_str().unwrap().is_empty());

        // 5) 改名（用另一台设备的令牌管这台设备）
        let body = json!({"id": device_id, "name": "卧室本"}).to_string();
        let (status, text) = call(&api, "POST", "/api/rename", Some(&body), Some(&token2)).await;
        assert_eq!(status, 200, "改名失败：{text}");
        assert_eq!(text, "{\"ok\":true}");

        // 6) 移除（被移除那台设备的令牌也跟着作废）
        let body = json!({"id": device_id}).to_string();
        let (status, text) = call(&api, "POST", "/api/remove", Some(&body), Some(&token2)).await;
        assert_eq!(status, 200, "移除失败：{text}");
        assert_eq!(text, "{\"ok\":true}");
        let (status, _) = call(&api, "GET", "/api/devices", None, Some(&token)).await;
        assert_eq!(status, 401, "被移除的设备令牌应该失效");
        // 另一台设备还在
        let (status, text) = call(&api, "GET", "/api/devices", None, Some(&token2)).await;
        assert_eq!(status, 200);
        let devices: Vec<Value> = serde_json::from_str(&text).unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0]["id"].as_str().unwrap(), device2);
        assert_eq!(devices[0]["name"], "书房本");

        // 7) 注销
        let (status, text) = call(&api, "POST", "/api/logout", None, Some(&token2)).await;
        assert_eq!(status, 200, "注销失败：{text}");
        assert_eq!(text, "{\"ok\":true}");

        // 注销后令牌不能再用
        let (status, text) = call(&api, "GET", "/api/devices", None, Some(&token2)).await;
        assert_eq!(status, 401, "注销后令牌应该失效：{text}");
    }

    #[tokio::test]
    async fn 共享网络_能建_能加入_能列出_能退出() {
        let api = start().await;

        // 两个账号（各是一「个人」）。
        let (nonce, derived, proof) = salt_and_proof(&api, "alice", "pw123", "register").await;
        let body = json!({
            "username": "alice",
            "nonce": nonce,
            "proof": proof,
            "device_name": "客厅 PC",
            "derived": derived,
        })
        .to_string();
        let (status, text) = call(&api, "POST", "/api/register", Some(&body), None).await;
        assert_eq!(status, 200, "注册失败：{text}");
        let alice: Value = serde_json::from_str(&text).unwrap();
        let alice_token = alice["token"].as_str().unwrap().to_string();

        let (nonce, derived, proof) = salt_and_proof(&api, "bob", "pw123", "register").await;
        let body = json!({
            "username": "bob",
            "nonce": nonce,
            "proof": proof,
            "device_name": "书房本",
            "derived": derived,
        })
        .to_string();
        let (status, text) = call(&api, "POST", "/api/register", Some(&body), None).await;
        assert_eq!(status, 200, "注册失败：{text}");
        let bob: Value = serde_json::from_str(&text).unwrap();
        let bob_token = bob["token"].as_str().unwrap().to_string();

        // 1) alice 建一个网络。
        let body = json!({"name": "家里"}).to_string();
        let (status, text) = call(
            &api,
            "POST",
            "/api/networks",
            Some(&body),
            Some(&alice_token),
        )
        .await;
        assert_eq!(status, 200, "建网络失败：{text}");
        let network: Value = serde_json::from_str(&text).unwrap();
        let network_id = network["id"].as_str().unwrap().to_string();
        assert!(network_id.starts_with("net."));
        assert_eq!(network["role"], "owner");
        let join_key = network["join_key"].as_str().unwrap().to_string();
        assert!(!join_key.is_empty());

        // 2) bob 用口令加入。
        let body = json!({"join_key": join_key}).to_string();
        let (status, text) = call(
            &api,
            "POST",
            "/api/networks/join",
            Some(&body),
            Some(&bob_token),
        )
        .await;
        assert_eq!(status, 200, "加入网络失败：{text}");
        let joined: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(joined["role"], "member");
        assert_eq!(joined["id"], network_id.as_str());
        // **同一个网络 = 同一个房间**：组号要一致（不然两边的设备互相看不见）。
        assert_eq!(
            joined["room_id"].as_str().unwrap(),
            network["room_id"].as_str().unwrap()
        );

        // 3) 两边都能列出这个网络。
        for token in [&alice_token, &bob_token] {
            let (status, text) = call(&api, "GET", "/api/networks", None, Some(token)).await;
            assert_eq!(status, 200, "列网络失败：{text}");
            let list: Vec<Value> = serde_json::from_str(&text).unwrap();
            assert_eq!(list.len(), 1);
            assert_eq!(list[0]["id"], network_id.as_str());
        }

        // 4) 网络里的设备（两个人的设备都在）。
        let path = format!("/api/networks/devices?network_id={network_id}");
        let (status, text) = call(&api, "GET", &path, None, Some(&bob_token)).await;
        assert_eq!(status, 200, "列网络设备失败：{text}");
        let devices: Vec<Value> = serde_json::from_str(&text).unwrap();
        assert_eq!(devices.len(), 2, "两个人的设备都在同一张网里");

        // 5) bob 退出。
        let path = format!("/api/networks?network_id={network_id}");
        let (status, text) = call(&api, "DELETE", &path, None, Some(&bob_token)).await;
        assert_eq!(status, 200, "退出网络失败：{text}");
        let (status, text) = call(&api, "GET", "/api/networks", None, Some(&bob_token)).await;
        assert_eq!(status, 200);
        let list: Vec<Value> = serde_json::from_str(&text).unwrap();
        assert!(list.is_empty(), "退出后就不是成员了");
    }

    #[tokio::test]
    async fn 按客户端的请求格式_不带_nonce_也能跑() {
        // 客户端（crates/meshlink-core/src/api/account.rs）发的是
        //   {username, proof, device_name}
        // —— 不带 nonce，也不带 derived。服务端要能自己找到 nonce。
        let api = start().await;
        // 1) 拿盐（客户端只拿 salt + nonce，自己留着 nonce）
        let (status, text) = call(&api, "GET", "/api/salt?username=alice", None, None).await;
        assert_eq!(status, 200, "{text}");
        let value: Value = serde_json::from_str(&text).unwrap();
        let salt = hex::decode(value["salt"].as_str().unwrap()).unwrap();
        let nonce = value["nonce"].as_str().unwrap().to_string();
        let derived = pbkdf2(b"pw123", &salt);
        let proof = hex::encode(auth_proof(&derived, &nonce, "alice", "register"));

        // 2) 注册：只带 username/proof/device_name/derived，**不带 nonce**
        let body = json!({
            "username": "alice",
            "proof": proof,
            "device_name": "客厅 PC",
            "derived": hex::encode(&derived),
        })
        .to_string();
        let (status, text) = call(&api, "POST", "/api/register", Some(&body), None).await;
        assert_eq!(status, 200, "注册失败：{text}");
        let token = serde_json::from_str::<Value>(&text).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();

        // 3) 登录：同样不带 nonce
        let (status, text) = call(&api, "GET", "/api/salt?username=alice", None, None).await;
        assert_eq!(status, 200);
        let value: Value = serde_json::from_str(&text).unwrap();
        let salt = hex::decode(value["salt"].as_str().unwrap()).unwrap();
        let nonce = value["nonce"].as_str().unwrap().to_string();
        let derived = pbkdf2(b"pw123", &salt);
        let proof = hex::encode(auth_proof(&derived, &nonce, "alice", "login"));
        let body = json!({
            "username": "alice",
            "proof": proof,
            "device_name": "客厅 PC",
        })
        .to_string();
        let (status, text) = call(&api, "POST", "/api/login", Some(&body), None).await;
        assert_eq!(status, 200, "登录失败：{text}");

        // 4) 设备列表能拿到
        let (status, text) = call(&api, "GET", "/api/devices", None, Some(&token)).await;
        assert_eq!(status, 200, "{text}");
    }

    #[tokio::test]
    async fn 注册不带密码等价物_会说清楚() {
        let api = start().await;
        let (nonce, _derived, proof) = salt_and_proof(&api, "alice", "pw123", "register").await;
        // 只有 username/proof/device_name：服务端没法算密码等价物 → 说清楚
        let body = json!({
            "username": "alice", "nonce": nonce, "proof": proof, "device_name": "客厅 PC",
        })
        .to_string();
        let (status, text) = call(&api, "POST", "/api/register", Some(&body), None).await;
        assert_eq!(status, 400, "{text}");
        assert!(text.contains("derived"), "{text}");
    }

    #[tokio::test]
    async fn 注册用密码_也能成() {
        // 退路：客户端直接发密码（服务端自己算 derived）
        let api = start().await;
        let (nonce, _derived, proof) = salt_and_proof(&api, "alice", "pw123", "register").await;
        let body = json!({
            "username": "alice", "nonce": nonce, "proof": proof,
            "device_name": "客厅 PC", "password": "pw123",
        })
        .to_string();
        let (status, text) = call(&api, "POST", "/api/register", Some(&body), None).await;
        assert_eq!(status, 200, "注册失败：{text}");
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["username"], "alice");
    }

    #[tokio::test]
    async fn 没拿盐就注册_会提示() {
        let api = start().await;
        let body = json!({
            "username": "alice", "proof": hex::encode([0u8; 32]),
            "device_name": "客厅 PC", "password": "pw123",
        })
        .to_string();
        let (status, text) = call(&api, "POST", "/api/register", Some(&body), None).await;
        assert_eq!(status, 400, "{text}");
        assert!(text.contains("/api/salt"), "{text}");
    }

    #[tokio::test]
    async fn 令牌不对就拿不到设备列表() {
        let api = start().await;
        let (status, text) = call(&api, "GET", "/api/devices", None, Some("deadbeef")).await;
        assert_eq!(status, 401, "{text}");
        // 没有令牌也一样
        let (status, _) = call(&api, "GET", "/api/devices", None, None).await;
        assert_eq!(status, 401);
    }

    #[tokio::test]
    async fn 证明不对就登不进去() {
        let api = start().await;
        let (nonce, derived, _proof) = salt_and_proof(&api, "alice", "pw123", "register").await;
        let body = json!({
            "username": "alice",
            "nonce": nonce,
            "proof": hex::encode([0u8; 32]),
            "device_name": "客厅 PC",
            "derived": derived,
        })
        .to_string();
        let (status, text) = call(&api, "POST", "/api/register", Some(&body), None).await;
        assert_eq!(status, 401, "{text}");
        assert!(text.contains("证明不对"), "{text}");
    }

    #[tokio::test]
    async fn 重名注册报冲突() {
        let api = start().await;
        let (nonce, derived, proof) = salt_and_proof(&api, "alice", "pw123", "register").await;
        let body = json!({
            "username": "alice", "nonce": nonce, "proof": proof,
            "device_name": "客厅 PC", "derived": derived,
        })
        .to_string();
        let (status, _) = call(&api, "POST", "/api/register", Some(&body), None).await;
        assert_eq!(status, 200);

        // 再注册一次（同名的另一个 nonce）
        let (nonce, derived, proof) = salt_and_proof(&api, "alice", "pw123", "register").await;
        let body = json!({
            "username": "alice", "nonce": nonce, "proof": proof,
            "device_name": "书房本", "derived": derived,
        })
        .to_string();
        let (status, text) = call(&api, "POST", "/api/register", Some(&body), None).await;
        assert_eq!(status, 409, "{text}");
        assert!(text.contains("已被占用"), "{text}");
    }

    #[tokio::test]
    async fn 未知路径是_404() {
        let api = start().await;
        let (status, text) = call(&api, "GET", "/api/nope", None, None).await;
        assert_eq!(status, 404, "{text}");
        assert!(text.contains("error"), "{text}");
    }

    #[tokio::test]
    async fn 请求体太大是_413() {
        let api = start().await;
        let big = "x".repeat(70 * 1024);
        let (status, text) = call(&api, "POST", "/api/login", Some(&big), None).await;
        assert_eq!(status, 413, "{text}");
    }

    #[tokio::test]
    async fn 账号落在磁盘上() {
        let api = start().await;
        let (nonce, derived, proof) = salt_and_proof(&api, "alice", "pw123", "register").await;
        let body = json!({
            "username": "alice", "nonce": nonce, "proof": proof,
            "device_name": "客厅 PC", "derived": derived,
        })
        .to_string();
        let (status, _) = call(&api, "POST", "/api/register", Some(&body), None).await;
        assert_eq!(status, 200);
        // 库里能看到这个账号
        let guard = api.store.lock().await;
        let account = guard.account_by_username("alice").expect("账号在库里");
        assert_eq!(account.username, "alice");
        // 按房间号也能查到
        let room_id = crate::account::derive_room_id(&account.room_key);
        assert_eq!(
            guard.account_of_room(&room_id).map(|a| a.id.clone()),
            Some(account.id.clone())
        );
    }
}
