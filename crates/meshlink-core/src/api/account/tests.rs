//! `api::account` 的单测：口令派生与挑战应答、房间号常量向量、
//! 凭据文件、以及一个**真的 TLS 测试服务器**（自签证书 + 最小 HTTP 服务）。

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rand::Rng;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::server::TlsStream as ServerTlsStream;
use tokio_rustls::TlsAcceptor;

use super::*;

// ------------------------------------------------------------------ //
// 测试用的临时目录
// ------------------------------------------------------------------ //

/// 测试用的临时目录（`tempfile` 不在依赖里，自己造一个）。
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let mut rng = rand::thread_rng();
        let name = format!(
            "meshlink-account-{tag}-{}-{}",
            std::process::id(),
            rng.gen::<u64>()
        );
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ------------------------------------------------------------------ //
// 口令派生与挑战应答（固定向量）
// ------------------------------------------------------------------ //

/// 固定向量（由 Python 的 `hashlib.pbkdf2_hmac` 独立算出）：
///
/// ```text
/// password = "correct horse battery staple"
/// salt     = 00112233445566778899aabbccddeeff
/// derived  = PBKDF2-HMAC-SHA256(password, salt, 210_000)
///          = 482822af9008db02d89c1e832851adfe0c8c2d20c7200565d7eecad875cf43c3
/// ```
const VECTOR_PASSWORD: &str = "correct horse battery staple";
const VECTOR_SALT: &str = "00112233445566778899aabbccddeeff";
const VECTOR_DERIVED: &str = "482822af9008db02d89c1e832851adfe0c8c2d20c7200565d7eecad875cf43c3";
const VECTOR_NONCE: &str = "nonce-8f3c1a";
const VECTOR_PROOF_LOGIN: &str = "e42dfb739702ec8bf2cea0d848fd90241341c320d79487d92684ec1e3a115bff";
const VECTOR_PROOF_REGISTER: &str =
    "900383991d595f92710426161749cf13ef230eefe8194b435190b6ad9da10266";

#[test]
fn 口令派生与固定向量一致() {
    let derived = derive_password_key(VECTOR_PASSWORD, VECTOR_SALT).unwrap();
    assert_eq!(hex::encode(&derived), VECTOR_DERIVED);
    // 同一个口令派生两次必须一样
    let again = derive_password_key(VECTOR_PASSWORD, VECTOR_SALT).unwrap();
    assert_eq!(derived, again);
    // 换个口令就不一样
    let other = derive_password_key("别的口令", VECTOR_SALT).unwrap();
    assert_ne!(hex::encode(&other), VECTOR_DERIVED);
}

#[test]
fn 挑战应答与固定向量一致() {
    let derived = hex::decode(VECTOR_DERIVED).unwrap();
    assert_eq!(
        compute_proof(&derived, VECTOR_NONCE, "alice", AuthAction::Login),
        VECTOR_PROOF_LOGIN
    );
    assert_eq!(
        compute_proof(&derived, VECTOR_NONCE, "alice", AuthAction::Register),
        VECTOR_PROOF_REGISTER
    );
}

#[test]
fn 挑战应答绑住nonce用户名与动作() {
    let derived = hex::decode(VECTOR_DERIVED).unwrap();
    let base = compute_proof(&derived, VECTOR_NONCE, "alice", AuthAction::Login);
    // 换 nonce / 用户名 / 动作，proof 都得变
    assert_ne!(
        base,
        compute_proof(&derived, "别的-nonce", "alice", AuthAction::Login)
    );
    assert_ne!(
        base,
        compute_proof(&derived, VECTOR_NONCE, "bob", AuthAction::Login)
    );
    assert_ne!(
        base,
        compute_proof(&derived, VECTOR_NONCE, "alice", AuthAction::Register)
    );
}

#[test]
fn salt不是hex就报错() {
    assert!(derive_password_key(VECTOR_PASSWORD, "不是 hex").is_err());
}

// ------------------------------------------------------------------ //
// 房间号（与服务端共用的常量向量）
// ------------------------------------------------------------------ //

/// 固定向量（服务端那边照这个常量实现）：
///
/// ```text
/// room_key  = 3d1a2f0b9c8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b4a39281706f5e4   (32 字节)
/// account_id = acct.0123456789abcdef
/// room_id   = hex(HMAC-SHA256(room_key, "meshlink-room|" + account_id))
///           = 95ac71f567802d382a5c4f028019410b0f0d2c18aacb85edb3cea816ced03485
/// ```
const VECTOR_ROOM_KEY: &str = "3d1a2f0b9c8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b4a39281706f5e4";
const VECTOR_ACCOUNT_ID: &str = "acct.0123456789abcdef";
const VECTOR_ROOM_ID: &str = "95ac71f567802d382a5c4f028019410b0f0d2c18aacb85edb3cea816ced03485";

#[test]
fn 房间号与服务端常量一致() {
    assert_eq!(
        derive_room_id(VECTOR_ROOM_KEY, VECTOR_ACCOUNT_ID),
        VECTOR_ROOM_ID
    );
    // 严格版一样
    assert_eq!(
        derive_room_id_checked(VECTOR_ROOM_KEY, VECTOR_ACCOUNT_ID).unwrap(),
        VECTOR_ROOM_ID
    );
    // 与 auth::room_id_from_key 是同一套算法
    let key = hex::decode(VECTOR_ROOM_KEY).unwrap();
    assert_eq!(
        auth::room_id_from_key(&key, VECTOR_ACCOUNT_ID),
        VECTOR_ROOM_ID
    );
    // 房间号是 32 字节 HMAC 的完整 hex（64 个字符）
    assert_eq!(VECTOR_ROOM_ID.len(), 64);
    // 换账号 / 换密钥都不一样
    assert_ne!(
        derive_room_id(VECTOR_ROOM_KEY, "acct.ffffffffffffffff"),
        VECTOR_ROOM_ID
    );
    assert_ne!(
        derive_room_id(
            "0000000000000000000000000000000000000000000000000000000000000000",
            VECTOR_ACCOUNT_ID
        ),
        VECTOR_ROOM_ID
    );
}

#[test]
fn 房间号对坏room_key不崩() {
    // 不是 hex → 退回按原始字节算（不 panic）
    let id = derive_room_id("不是 hex", VECTOR_ACCOUNT_ID);
    assert_eq!(id.len(), 64);
    assert!(derive_room_id_checked("不是 hex", VECTOR_ACCOUNT_ID).is_err());
}

/// **凭据 → 房间号**（唯一的一份推导）。
///
/// 2026-11-26 加的：以前这段逻辑在守护进程、安卓端、登录流程里**各写了一份**，
/// 安卓端那份**少了共享网络的分支** —— 于是桌面端进了共享网络、
/// 安卓端还在个人房间，两台设备在不同的房间里（互相看不见）。
#[test]
fn 凭据对应的房间号_个人房间与共享网络两套规则() {
    let mut file = sample_account();

    // 个人房间：按账号 id 派生。
    assert_eq!(file.network_id, None);
    assert_eq!(
        room_id_of(&file),
        derive_room_id(&file.room_key, &file.account_id)
    );

    // 共享网络：按**网络 id** 派生（房间密钥也换成网络的）。
    file.network_id = Some("net.0123456789abcdef".to_string());
    file.room_key = "network-room-key".to_string();
    assert_eq!(
        room_id_of(&file),
        derive_room_id(&file.room_key, "net.0123456789abcdef")
    );
    assert_ne!(
        room_id_of(&file),
        derive_room_id("network-room-key", &file.account_id),
        "共享网络的组号不能与个人房间的相同"
    );
}

/// **账号自己的房间密钥**永远保留着（切进共享网络后还能切回去）。
#[test]
fn 账号自己的房间密钥保留着() {
    let mut file = sample_account();
    assert_eq!(own_room_key_of(&file), VECTOR_ROOM_KEY);

    // 切进共享网络：`room_key` 换成网络的，`own_room_key` 不动。
    file.room_key = "network-room-key".to_string();
    file.network_id = Some("net.0123456789abcdef".to_string());
    assert_eq!(
        own_room_key_of(&file),
        VECTOR_ROOM_KEY,
        "自己的房间密钥不能被覆盖（否则切不回去）"
    );
}

// ------------------------------------------------------------------ //
// 凭据文件
// ------------------------------------------------------------------ //

fn sample_account() -> AccountFile {
    AccountFile {
        network_id: None,
        account_id: "acct.0123456789abcdef".to_string(),
        username: "alice".to_string(),
        token: "a".repeat(64),
        room_key: VECTOR_ROOM_KEY.to_string(),
        own_room_key: VECTOR_ROOM_KEY.to_string(),
        device: AccountDevice {
            id: "node.0123456789abcdef".to_string(),
            credential: "b".repeat(64),
            name: "客厅 PC".to_string(),
        },
        server: "https://203.0.113.10:8443".to_string(),
        tls_fingerprint: "c".repeat(64),
    }
}

#[test]
fn 凭据文件读写往返() {
    let dir = TempDir::new("store");
    // 没登录过 → None
    assert!(load_account(dir.path()).unwrap().is_none());

    let acc = sample_account();
    save_account(dir.path(), &acc).unwrap();

    // 路径就是 `<dir>/account.json`
    assert_eq!(account_path(dir.path()), dir.path().join("account.json"));

    let loaded = load_account(dir.path()).unwrap().expect("应当读得到");
    assert_eq!(loaded, acc);

    // 字段名与设计文档 §3.1 逐字一致
    let text = std::fs::read_to_string(account_path(dir.path())).unwrap();
    let raw: serde_json::Value = serde_json::from_str(&text).unwrap();
    for key in [
        "account_id",
        "username",
        "token",
        "room_key",
        "device",
        "server",
        "tls_fingerprint",
    ] {
        assert!(raw.get(key).is_some(), "account.json 缺字段 {key}");
    }
    assert_eq!(raw["device"]["id"], "node.0123456789abcdef");
    assert_eq!(raw["device"]["credential"], "b".repeat(64));
    assert_eq!(raw["device"]["name"], "客厅 PC");

    // 删掉之后又变成 None
    clear_account(dir.path()).unwrap();
    assert!(load_account(dir.path()).unwrap().is_none());
    // 删两次也不报错（幂等）
    clear_account(dir.path()).unwrap();
}

#[test]
fn 凭据文件坏了不崩() {
    let dir = TempDir::new("broken");
    save_account(dir.path(), &sample_account()).unwrap();
    std::fs::write(account_path(dir.path()), "{ 这不是 json".as_bytes()).unwrap();

    // 报错，但不 panic
    let err = load_account(dir.path()).unwrap_err();
    assert!(matches!(err, AccountError::Invalid(_)), "得到 {err:?}");

    // 字段缺了也是 Invalid
    std::fs::write(account_path(dir.path()), b"{\"username\":\"alice\"}").unwrap();
    assert!(matches!(
        load_account(dir.path()).unwrap_err(),
        AccountError::Invalid(_)
    ));
}

/// 凭据文件里有令牌与设备凭据 → 权限必须 0600。
#[cfg(unix)]
#[test]
fn 凭据文件权限是0600() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("mode");
    save_account(dir.path(), &sample_account()).unwrap();
    let mode = std::fs::metadata(account_path(dir.path()))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(
        mode & 0o777,
        0o600,
        "account.json 含令牌与设备凭据，权限必须是 0600，实际 {:o}",
        mode & 0o777
    );
}

// ------------------------------------------------------------------ //
// TLS 测试服务器
// ------------------------------------------------------------------ //

/// 自签证书（服务端那边也是自签的）。
fn self_signed() -> rcgen::CertifiedKey<rcgen::KeyPair> {
    rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap()
}

/// 测试服务器里的账号。
struct TestAccount {
    /// `PBKDF2(password, salt)` 的结果（密码等价物）—— 服务端存的是它。
    derived: Vec<u8>,
    room_key: String,
    device_id: String,
    credential: String,
}

/// 测试服务器的状态。
#[derive(Default)]
struct ServerState {
    accounts: BTreeMap<String, TestAccount>,
    /// 令牌 → 用户名
    tokens: BTreeMap<String, String>,
    /// **服务端收到的设备编码**（注册 / 登录时各记一次，最后一次为准）。
    last_device_code: String,
}

/// 测试用的账号服务器（真 TLS + 最小 HTTP）。
struct TestServer {
    addr: SocketAddr,
    /// 切到第二张证书（用来测 TOFU：证书变了要报错）。
    use_second_cert: Arc<AtomicBool>,
    handle: tokio::task::JoinHandle<()>,
    /// 状态（看服务端收到了什么）。
    state: Arc<Mutex<ServerState>>,
}

impl TestServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let acceptor_a = acceptor_for(&self_signed());
        let acceptor_b = acceptor_for(&self_signed());
        let state = Arc::new(Mutex::new(ServerState::default()));
        let use_second_cert = Arc::new(AtomicBool::new(false));
        let state_for_return = state.clone();

        let state_task = state.clone();
        let flag_task = use_second_cert.clone();
        let handle = tokio::spawn(async move {
            loop {
                let (tcp, _) = match listener.accept().await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let acceptor = if flag_task.load(Ordering::SeqCst) {
                    acceptor_b.clone()
                } else {
                    acceptor_a.clone()
                };
                let state = state_task.clone();
                tokio::spawn(async move {
                    let mut tls = match acceptor.accept(tcp).await {
                        Ok(s) => s,
                        Err(_) => return,
                    };
                    let _ = serve_conn(&mut tls, state).await;
                });
            }
        });

        Self {
            addr,
            use_second_cert,
            handle,
            state: state_for_return,
        }
    }

    fn url(&self) -> String {
        format!("https://127.0.0.1:{}", self.addr.port())
    }

    /// 换成第二张证书（同一个端口）。
    fn switch_certificate(&self) {
        self.use_second_cert.store(true, Ordering::SeqCst);
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// 用自签证书造一个 TLS 接受端。
fn acceptor_for(certified: &rcgen::CertifiedKey<rcgen::KeyPair>) -> TlsAcceptor {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![certified.cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(certified.signing_key.serialize_der().into()),
        )
        .unwrap();
    TlsAcceptor::from(Arc::new(config))
}

/// 服务端给某个用户名的 salt（固定派生，测试可复现）。
fn salt_for(username: &str) -> String {
    let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
    sha2::Digest::update(&mut hasher, username.as_bytes());
    hex::encode(sha2::Digest::finalize(hasher))[..32].to_string()
}

/// 处理一条连接（读请求 → 路由 → 回响应）。
async fn serve_conn(stream: &mut ServerTlsStream<TcpStream>, state: Arc<Mutex<ServerState>>) {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_len = loop {
        if let Some(pos) = find_head_end(&buf) {
            break pos;
        }
        let n = match stream.read(&mut chunk).await {
            Ok(n) => n,
            Err(_) => return,
        };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_len]).to_string();
    let mut body = buf[head_len + 4..].to_vec();

    let mut content_length = 0usize;
    let mut token: Option<String> = None;
    {
        let mut lines = head.split("\r\n");
        lines.next(); // 请求行
        for line in lines {
            if let Some((name, value)) = line.split_once(':') {
                let name = name.trim();
                let value = value.trim();
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.parse().unwrap_or(0);
                } else if name.eq_ignore_ascii_case("authorization") {
                    token = value.strip_prefix("Bearer ").map(|s| s.to_string());
                }
            }
        }
    }
    while body.len() < content_length {
        let n = match stream.read(&mut chunk).await {
            Ok(n) => n,
            Err(_) => return,
        };
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }

    let mut parts = head.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();

    let (status, payload) = route(&method, &path, &body, token, &state);
    let response = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.flush().await;
}

/// 路由（服务端那侧的最小实现）。
fn route(
    method: &str,
    path: &str,
    body: &[u8],
    token: Option<String>,
    state: &Arc<Mutex<ServerState>>,
) -> (u16, String) {
    let path_only = path.split('?').next().unwrap_or(path);
    match (method, path_only) {
        ("GET", "/api/salt") => {
            let username = query_value(path, "username").unwrap_or_default();
            (
                200,
                json!({"salt": salt_for(&username), "nonce": VECTOR_NONCE}).to_string(),
            )
        }
        ("POST", "/api/register") | ("POST", "/api/login") => {
            let request: serde_json::Value = match serde_json::from_slice(body) {
                Ok(v) => v,
                Err(_) => return (400, json!({"error":"请求体不是 JSON"}).to_string()),
            };
            let username = request["username"].as_str().unwrap_or_default().to_string();
            let proof = request["proof"].as_str().unwrap_or_default().to_string();
            let nonce = request["nonce"]
                .as_str()
                .unwrap_or(VECTOR_NONCE)
                .to_string();
            let device_name = request["device_name"]
                .as_str()
                .unwrap_or("设备")
                .to_string();
            // **设备编码**：身份由它决定（服务端按编码绑定设备）。
            // 客户端没带就当旧客户端（服务端退回按名字复用）。
            let device_code = request["device_code"].as_str().unwrap_or("").to_string();
            let action = if path_only.ends_with("register") {
                AuthAction::Register
            } else {
                AuthAction::Login
            };

            let mut state = state.lock().unwrap();
            state.last_device_code = device_code.clone();
            // 注册：客户端把 `derived`（密码等价物）一并发过来；
            // 登录：服务端用库里存的 `derived` 重算一遍。
            let (derived, room_key, device_id, credential) = match state.accounts.get(&username) {
                Some(account) => (
                    account.derived.clone(),
                    account.room_key.clone(),
                    account.device_id.clone(),
                    account.credential.clone(),
                ),
                None => {
                    if action == AuthAction::Login {
                        return (401, json!({"error":"账号不存在"}).to_string());
                    }
                    let raw = request["derived"].as_str().unwrap_or_default();
                    let bytes = match hex::decode(raw) {
                        Ok(bytes) if !bytes.is_empty() => bytes,
                        _ => return (
                            400,
                            json!({"error":"注册要带 derived（PBKDF2(password, salt) 的 hex）"})
                                .to_string(),
                        ),
                    };
                    (
                        bytes,
                        "11".repeat(32),
                        "node.0123456789abcdef".to_string(),
                        "22".repeat(32),
                    )
                }
            };

            let expected = compute_proof(&derived, &nonce, &username, action);
            if expected != proof {
                return (401, json!({"error":"proof 不对"}).to_string());
            }

            state
                .accounts
                .entry(username.clone())
                .or_insert(TestAccount {
                    derived: derived.clone(),
                    room_key: room_key.clone(),
                    device_id: device_id.clone(),
                    credential: credential.clone(),
                });

            let new_token = format!("token-{}", state.tokens.len());
            state.tokens.insert(new_token.clone(), username.clone());
            (
                200,
                json!({
                    "account_id": "acct.0123456789abcdef",
                    "username": username,
                    "token": new_token,
                    "room_key": room_key,
                    "device": {"id": device_id, "credential": credential, "name": device_name},
                })
                .to_string(),
            )
        }
        ("GET", "/api/devices") => {
            let token = match token {
                Some(t) => t,
                None => return (401, json!({"error":"缺少令牌"}).to_string()),
            };
            let state = state.lock().unwrap();
            let username = match state.tokens.get(&token) {
                Some(u) => u.clone(),
                None => return (401, json!({"error":"令牌无效"}).to_string()),
            };
            let account = match state.accounts.get(&username) {
                Some(a) => a,
                None => return (401, json!({"error":"账号不存在"}).to_string()),
            };
            (
                200,
                json!([{
                    "id": account.device_id,
                    "name": "客厅 PC",
                    "last_seen": "2026-11-24T08:00:00Z",
                    "online": true,
                }])
                .to_string(),
            )
        }
        ("POST", "/api/rename") | ("POST", "/api/remove") | ("POST", "/api/logout") => {
            if token.is_none() {
                return (401, json!({"error":"缺少令牌"}).to_string());
            }
            (200, json!({"ok": true}).to_string())
        }
        _ => (404, json!({"error":"没有这个接口"}).to_string()),
    }
}

/// 取查询串里的一个值。
fn query_value(path: &str, key: &str) -> Option<String> {
    let query = path.split_once('?')?.1;
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            Some(v.to_string())
        } else {
            None
        }
    })
}

/// 注册 / 登录 / 设备列表：**真的走一遍 TLS**。
#[tokio::test]
async fn 注册登录设备列表走真_tls() {
    let server = TestServer::start().await;
    let dir = TempDir::new("tls");

    // 首次连接：TOFU 接受证书，并把指纹记下来
    let mut client = AccountClient::new_in(&server.url(), dir.path())
        .await
        .unwrap();
    assert_eq!(client.tls_fingerprint().len(), 64, "指纹是 64 个 hex 字符");

    // 注册
    let session = client
        .register("alice", VECTOR_PASSWORD, "客厅 PC")
        .await
        .unwrap();
    // **设备编码**：客户端自动带上（身份由它决定，服务端按编码绑定设备）。
    let expected_code = super::device_code(dir.path()).expect("编码");
    assert_eq!(
        server.state.lock().unwrap().last_device_code,
        expected_code,
        "注册请求要带设备编码"
    );
    assert_eq!(session.account_id, "acct.0123456789abcdef");
    assert_eq!(session.username, "alice");
    assert_eq!(session.room_key.len(), 64);
    assert_eq!(session.device.id, "node.0123456789abcdef");
    assert_eq!(session.device.name, "客厅 PC");
    assert!(!session.token.is_empty());

    // 房间号能派出来（与服务端同一个常量向量）
    let room_id = derive_room_id(&session.room_key, &session.account_id);
    assert_eq!(room_id.len(), 64);

    // 登录（同一台设备再登一次 → 令牌换新的）
    let again = client
        .login("alice", VECTOR_PASSWORD, "客厅 PC")
        .await
        .unwrap();
    assert_eq!(again.account_id, session.account_id);
    assert_eq!(again.device.id, session.device.id);

    // 设备列表
    let devices = client.devices(&again.token).await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].id, "node.0123456789abcdef");
    assert_eq!(devices[0].name, "客厅 PC");
    assert!(devices[0].online);

    // 改名 / 移除 / 注销
    client
        .rename(&again.token, "node.0123456789abcdef", "书房")
        .await
        .unwrap();
    client
        .remove(&again.token, "node.0123456789abcdef")
        .await
        .unwrap();
    client.logout(&again.token).await.unwrap();

    // 令牌作废后再查 → Unauthorized
    let err = client.devices("token-不存在").await.unwrap_err();
    assert!(matches!(err, AccountError::Unauthorized), "得到 {err:?}");
}

/// 口令不对 → 服务端拒绝（401 → Unauthorized）。
#[tokio::test]
async fn 口令不对会被拒绝() {
    let server = TestServer::start().await;
    let dir = TempDir::new("tls-bad-pw");
    let mut client = AccountClient::new_in(&server.url(), dir.path())
        .await
        .unwrap();

    // 先注册一次（把账号建出来）
    client
        .register("alice", VECTOR_PASSWORD, "客厅 PC")
        .await
        .unwrap();

    // 密码错 → 401
    let err = client
        .login("alice", "错的密码", "客厅 PC")
        .await
        .unwrap_err();
    assert!(matches!(err, AccountError::Unauthorized), "得到 {err:?}");
}

/// TOFU：证书换了要报错（`CertificateChanged`）。
#[tokio::test]
async fn 证书变了要报错() {
    let server = TestServer::start().await;
    let dir = TempDir::new("tofu");

    // 第一次：接受证书 A，记下指纹
    let client = AccountClient::new_in(&server.url(), dir.path())
        .await
        .unwrap();
    let first = client.tls_fingerprint().to_string();

    // 服务端换成证书 B（同一个端口）
    server.switch_certificate();

    let err = AccountClient::new_in(&server.url(), dir.path())
        .await
        .unwrap_err();
    assert!(
        matches!(err, AccountError::CertificateChanged(_)),
        "得到 {err:?}"
    );

    // 已固定的指纹没被动过
    let pinned = read_pinned(dir.path(), &format!("127.0.0.1:{}", server.addr.port()));
    assert_eq!(pinned.as_deref(), Some(first.as_str()));
}

/// 指纹算法：`sha256(叶子证书 DER)` 的小写 hex。
#[test]
fn 指纹是sha256的hex() {
    let certified = self_signed();
    let fingerprint = cert_fingerprint(certified.cert.der());
    assert_eq!(fingerprint.len(), 64);
    assert!(fingerprint.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(
        fingerprint,
        fingerprint.to_ascii_lowercase(),
        "指纹必须是写 hex"
    );
    // 同一张证书算两次一样
    assert_eq!(fingerprint, cert_fingerprint(certified.cert.der()));
    // 换一张证书就不一样
    let other = cert_fingerprint(self_signed().cert.der());
    assert_ne!(fingerprint, other);
}

/// 服务器地址解析。
#[test]
fn 服务器地址解析() {
    assert_eq!(
        parse_server("https://203.0.113.10:8443").unwrap(),
        ("203.0.113.10".to_string(), 8443)
    );
    assert_eq!(
        parse_server("203.0.113.10:8443").unwrap(),
        ("203.0.113.10".to_string(), 8443)
    );
    // 没写端口 → 默认 8443
    assert_eq!(
        parse_server("mesh.example.com").unwrap(),
        ("mesh.example.com".to_string(), DEFAULT_API_PORT)
    );
    // **写了协议就没端口** → 按协议走标准端口（域名反代就是这么部署的）
    assert_eq!(
        parse_server("https://mesh.example.com").unwrap(),
        ("mesh.example.com".to_string(), 443)
    );
    assert_eq!(
        parse_server("http://mesh.example.com").unwrap(),
        ("mesh.example.com".to_string(), 80)
    );
    // 带路径也认
    assert_eq!(
        parse_server("https://mesh.example.com:9443/api").unwrap(),
        ("mesh.example.com".to_string(), 9443)
    );
    // 端口不合法 → 报错
    assert!(parse_server("host:not-a-port").is_err());
    assert!(parse_server("  ").is_err());
}

/// 查询串编码（用户名里有中文 / 空格也得能发出去）。
#[test]
fn 查询串百分号编码() {
    assert_eq!(percent_encode("alice"), "alice");
    assert_eq!(percent_encode("a b"), "a%20b");
    assert_eq!(percent_encode("中文"), "%E4%B8%AD%E6%96%87");
    assert!(!percent_encode("a/b?c").contains(' '));
}

/// 指纹变了、但**系统信任库认这张证书** → 当正常续期：接受 + 标记重新固定。
///
/// 这条路径是「内置账号服务器用 CA 通配证书，续期后指纹会变」的对策：
/// 客户端不该因为证书正常续期就掉线。
#[test]
fn 指纹变了但系统信任库认就重新固定() {
    use std::sync::Arc;

    use rustls::client::danger::ServerCertVerifier as _;

    /// 什么都认的假校验器（模拟系统信任库通过）。
    #[derive(Debug)]
    struct AcceptAll;

    impl rustls::client::danger::ServerCertVerifier for AcceptAll {
        fn verify_server_cert(
            &self,
            _end_entity: &rustls::pki_types::CertificateDer<'_>,
            _intermediates: &[rustls::pki_types::CertificateDer<'_>],
            _server_name: &rustls::pki_types::ServerName<'_>,
            _ocsp_response: &[u8],
            _now: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &rustls::pki_types::CertificateDer<'_>,
            _dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Err(rustls::Error::General("测试里不用".to_string()))
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &rustls::pki_types::CertificateDer<'_>,
            _dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Err(rustls::Error::General("测试里不用".to_string()))
        }

        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            Vec::new()
        }
    }

    let cert = self_signed();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let observed = Arc::new(Mutex::new(None::<String>));
    let changed = Arc::new(Mutex::new(None::<String>));
    let repin = Arc::new(Mutex::new(false));

    let verifier = PinnedVerifier {
        // 故意写一个对不上的指纹（模拟证书换了）。
        expected: Some("0".repeat(64)),
        observed: observed.clone(),
        changed: changed.clone(),
        repin: repin.clone(),
        platform: Some(Arc::new(AcceptAll)),
        provider: provider.clone(),
    };

    let server_name = rustls::pki_types::ServerName::try_from("example.com").unwrap();
    let result = verifier.verify_server_cert(
        cert.cert.der(),
        &[],
        &server_name,
        &[],
        rustls::pki_types::UnixTime::now(),
    );
    assert!(result.is_ok(), "系统信任库认 → 应该通过：{result:?}");
    assert!(*repin.lock().unwrap(), "应该标记「要重新固定」");
    assert!(changed.lock().unwrap().is_none(), "不该报「证书指纹变了」");
    assert_eq!(
        observed.lock().unwrap().as_deref(),
        Some(cert_fingerprint(cert.cert.der()).as_str())
    );
}

// ------------------------------------------------------------------ //
// 设备编码
// ------------------------------------------------------------------ //

/// 设备编码：**生成一次就固定**，重启还在；清掉数据目录 → 重新生成（当成新设备）。
#[test]
fn 设备编码生成一次就固定() {
    let dir = TempDir::new("code");
    let path = dir.path();

    let first = super::device_code(path).expect("第一次生成");
    assert_eq!(first.len(), 32, "16 字节的 hex");
    assert!(first.chars().all(|c| c.is_ascii_hexdigit()));

    let again = super::device_code(path).expect("第二次读");
    assert_eq!(again, first, "编码要稳定：重启后还是同一台设备");

    // 清掉数据目录 → 重新生成（重装系统的语义）
    std::fs::remove_file(super::paths::device_code_path(path)).unwrap();
    let fresh = super::device_code(path).expect("重新生成");
    assert_ne!(fresh, first, "数据目录清空 → 当成新设备");
}

// ------------------------------------------------------------------ //
// 设备列表合并（桌面端与安卓端共用）
// ------------------------------------------------------------------ //

/// 造一条账号设备视图。
fn view(id: &str, name: &str, online: bool) -> AccountDeviceView {
    AccountDeviceView {
        id: id.to_string(),
        name: name.to_string(),
        last_seen: "2026-11-24T00:00:00Z".to_string(),
        online,
    }
}

/// 造一条链路层的设备。
fn device(
    id: &str,
    alias: &str,
    vip: Option<&str>,
    online: bool,
    path: Option<&str>,
    path_family: Option<&str>,
) -> Device {
    Device {
        id: id.to_string(),
        alias: alias.to_string(),
        vip: vip.map(|v| v.parse().expect("虚拟 IP")),
        online,
        path: path.map(str::to_string),
        path_family: path_family.map(str::to_string),
        rtt_ms: None,
        tx_bytes: 0,
        rx_bytes: 0,
        is_self: false,
    }
}

/// 账号说它在线、但链路层还没有它 → **仍然显示在线**。
///
/// 以前一律当成离线：设备明明就在网里（账号服务器看得见它），
/// 只是链路还在建，界面就显示「离线」—— 用户以为掉线了。
#[test]
fn 账号说在线时显示在线() {
    let account = vec![view("node.peer", "书房本", true)];
    let merged = merge_devices(&account, &[], "node.self");

    assert_eq!(merged.len(), 1);
    assert!(merged[0].online, "账号服务器说它活着 → 在线");
    assert_eq!(merged[0].path, None, "没有链路 → 没有链路状态");
    assert_eq!(merged[0].vip, None);
}

/// 链路层说它在线、但**账号服务器说它不在线** → **以本地链路为准**（在线）。
///
/// 2026-11-26 改了口径：以前一律以远程为准，于是会出现
/// 「**离线 + 直连**」这种自相矛盾的状态（现场：HOME-PC
/// 同时显示「离线」「直连」和延迟）。
///
/// **本地有活链路时，它就是在线**：链路通着就说明对端确实在网里；
/// 远程的 `last_seen` 过期只说明「服务端那边没看到它」，
/// 不能反过来否定本地**看得见**的事实。
#[test]
fn 链路层说在线但账号说离线时以本地为准() {
    let account = vec![view("node.peer", "书房本", false)];
    let local = vec![device(
        "node.peer",
        "书房本",
        Some("100.66.0.5"),
        true,
        Some("relay"),
        None,
    )];
    let merged = merge_devices(&account, &local, "node.self");

    assert_eq!(merged.len(), 1);
    assert!(
        merged[0].online,
        "本地有活链路 → 在线（不能显示「离线 + 直连」这种矛盾状态）"
    );
    // 链路信息仍然来自本地（只有本地知道）。
    assert_eq!(merged[0].path.as_deref(), Some("relay"));
}

/// **回归测试**：本地有活链路 + 远程说离线 → **不能**显示「离线 + 直连」。
///
/// 这是现场真机看到的那个状态（2026-11-26）：
/// `离线设备  HOME-PC  100.66.0.9  离线  直连  395 ms`。
#[test]
fn 本地有活链路时不显示离线加直连的矛盾状态() {
    let account = vec![view("node.peer", "HOME-PC", false)];
    let local = vec![device(
        "node.peer",
        "HOME-PC",
        Some("100.66.0.9"),
        true,
        Some("direct"),
        Some("ipv4"),
    )];
    let merged = merge_devices(&account, &local, "node.self");

    assert_eq!(merged.len(), 1);
    assert!(merged[0].online, "链路是直连的 → 在线");
    assert_eq!(merged[0].path.as_deref(), Some("direct"));
}

/// **本地没有链路** + 远程说离线 → 离线（上一条规则的另一半）。
///
/// 「有活链路就算在线」不能反过来变成「永远在线」：
/// 链路真的断了、本地也看不见它时，就该显示离线。
#[test]
fn 本地没有链路且远程说离线时仍是离线() {
    let account = vec![view("node.peer", "书房本", false)];
    let local = vec![device(
        "node.peer",
        "书房本",
        Some("100.66.0.5"),
        false,
        None,
        None,
    )];
    let merged = merge_devices(&account, &local, "node.self");

    assert_eq!(merged.len(), 1);
    assert!(!merged[0].online, "没有链路、远程也说离线 → 离线");
}

/// 链路层有它时：**链路信息**照旧取本地（只有本地知道）。
#[test]
fn 链路层有它时链路信息取本地() {
    let account = vec![view("node.peer", "书房本", true)];
    let local = vec![device(
        "node.peer",
        "书房本",
        Some("100.66.0.5"),
        true,
        Some("relay"),
        None,
    )];
    let merged = merge_devices(&account, &local, "node.self");

    assert_eq!(merged.len(), 1);
    assert!(merged[0].online, "账号说在线 → 在线");
    assert_eq!(merged[0].path.as_deref(), Some("relay"));
    assert_eq!(merged[0].vip.unwrap().to_string(), "100.66.0.5");
}

/// 路径族和链路一样**只有本地知道**：合并时要一起带过去。
#[test]
fn 合并设备列表时带上路径族() {
    let account = vec![view("node.peer", "书房本", true)];
    let local = vec![device(
        "node.peer",
        "书房本",
        Some("100.66.0.5"),
        true,
        Some("direct"),
        Some("ipv6"),
    )];
    let merged = merge_devices(&account, &local, "node.self");

    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].path.as_deref(), Some("direct"));
    assert_eq!(
        merged[0].path_family.as_deref(),
        Some("ipv6"),
        "路径族和链路一样只有本地知道"
    );
}

/// 账号里的设备离线了、链路层也没有 → 离线。
#[test]
fn 两边都没有时是离线() {
    let account = vec![view("node.peer", "书房本", false)];
    let merged = merge_devices(&account, &[], "node.self");

    assert_eq!(merged.len(), 1);
    assert!(!merged[0].online);
}
