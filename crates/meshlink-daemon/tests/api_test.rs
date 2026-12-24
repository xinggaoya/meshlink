//! 本地 API 的集成测试：拿 core 的 `Client` 连自己的守护进程，逐个请求对答案。
//!
//! 这同时验证了「桌面端 / CLI 能用的那条路」：同样的握手、同样的 NDJSON 行格式。
//!
//! **账号**那条线用的是**假的账号服务**（不连网络、不连真的账号服务器）。

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use meshlink_core::api::account::{AccountDevice, AccountDeviceView, AccountSession};
use meshlink_core::api::ndjson::{serve_with_listener, Client};
use meshlink_core::api::{ApiError, ApiEvent, Request};
use meshlink_daemon::account::{FakeAccountFactory, FakeAccountService};
use meshlink_daemon::app::App;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// 起一个守护进程 + 本地 API 服务，返回地址与令牌。
async fn spawn(dir: &Path) -> (SocketAddr, String, Arc<App>) {
    spawn_with(dir, None).await
}

/// 起一个守护进程（**账号服务换成假的**）。
async fn spawn_with(
    dir: &Path,
    service: Option<Arc<FakeAccountService>>,
) -> (SocketAddr, String, Arc<App>) {
    let app = match &service {
        Some(service) => App::new_with_account(
            dir.to_path_buf(),
            true,
            Arc::new(FakeAccountFactory::new(service.clone())),
        )
        .unwrap(),
        None => App::new(dir.to_path_buf(), true).unwrap(),
    };
    let token = "0123456789abcdef".repeat(4);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler: Arc<dyn meshlink_core::api::ApiHandler> = app.clone();
    let token_for_server = token.clone();
    tokio::spawn(async move {
        let _ = serve_with_listener(listener, &token_for_server, handler).await;
    });
    (addr, token, app)
}

/// 连上去。
async fn connect(addr: SocketAddr, token: &str) -> Client {
    Client::connect(addr, token).await.expect("连不上守护进程")
}

/// 造一个会话（假的账号服务会回它）。
fn session() -> AccountSession {
    AccountSession {
        networks: Vec::new(),
        account_id: "acct.0123456789abcdef".to_string(),
        username: "alice".to_string(),
        token: "token-hex".to_string(),
        room_key: "room-key-hex".to_string(),
        device: AccountDevice {
            id: "node.0123456789abcdef".to_string(),
            credential: "00".repeat(32),
            // 服务端把客户端报的名字原样存下来 → 回的也是带标识的那个。
            name: "客厅 PC (abcdef)".to_string(),
        },
    }
}

/// 造一条「登录」请求。
///
/// **走 JSON**：core 的 `Request::Login` 里「登录」与「注册」暂时是同一个变体
/// （区分靠 `register` 标志），core 加上字段之后这里就能用上。
fn login_request(username: &str, password: &str, register: bool) -> Request {
    serde_json::from_value(json!({
        "method": "login",
        "params": {
            "username": username,
            "password": password,
            "device_name": "客厅 PC",
            "server": "https://127.0.0.1:8443",
            "register": register,
        },
    }))
    .expect("造登录请求")
}

/// 状态：字段齐全、没加入网络、没登录。
#[tokio::test]
async fn status_reports_the_daemon_state() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, token, app) = spawn(dir.path()).await;
    let client = connect(addr, &token).await;

    let status = client.status().await.unwrap();
    assert!(!status.joined);
    assert_eq!(status.node_id, app.node_id());
    assert!(status.vip.is_none());
    assert!(status.public.is_none());
    assert!(status.tun.is_none());
    assert!(status.conflict.is_none());
    assert_eq!(status.version, env!("CARGO_PKG_VERSION"));
    // 账号：没登录。
    assert!(!status.logged_in);
    assert!(status.account.is_none());
}

/// 登录：凭据落盘、状态里出现账号。
#[tokio::test]
async fn login_stores_the_credentials_and_updates_the_status() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(FakeAccountService::new(session()));
    let (addr, token, _app) = spawn_with(dir.path(), Some(service.clone())).await;
    let client = connect(addr, &token).await;

    let result = client
        .call(login_request("alice", "pw", false))
        .await
        .unwrap();
    assert_eq!(result["logged_in"], true);
    assert_eq!(result["account"]["username"], "alice");

    // 状态：登录了，账号信息在。
    let status = client.status().await.unwrap();
    assert!(status.logged_in);
    let account = status.account.expect("状态里要有账号");
    assert_eq!(account.username, "alice");
    assert_eq!(account.account_id, "acct.0123456789abcdef");
    assert_eq!(account.device_id, "node.0123456789abcdef");

    // 凭据真的写进了数据目录（`account.json`）。
    let path = dir.path().join("account.json");
    assert!(path.exists(), "凭据文件要写出来：{}", path.display());
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(raw["username"], "alice");
    assert_eq!(raw["token"], "token-hex");
    assert_eq!(raw["device"]["id"], "node.0123456789abcdef");
    assert_eq!(raw["server"], "https://127.0.0.1:8443");

    // 组号是派生出来的（不是口令）。
    let config = meshlink_core::api::config::Config::load(dir.path()).unwrap();
    assert_eq!(
        config.room,
        meshlink_core::api::account::derive_room_id("room-key-hex", "acct.0123456789abcdef")
    );
    assert_eq!(
        config.server,
        "127.0.0.1:7000".parse::<SocketAddr>().unwrap()
    );
}

/// 注册：走的是账号服务的 `register`（**登录与注册是分开的两个动作**）。
///
/// 这里直接调守护进程的登录入口（不经过本地 API）：
/// core 的 `Request::Login` 还没加 `register` 字段时，
/// 从 API 过来的「注册」会被当成「登录」（见下面那个测试）。
#[tokio::test]
async fn register_uses_the_register_path() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(FakeAccountService::new(session()));
    let app = App::new_with_account(
        dir.path().to_path_buf(),
        true,
        Arc::new(FakeAccountFactory::new(service.clone())),
    )
    .unwrap();

    let request = meshlink_daemon::account::LoginRequest {
        network_id: None,
        username: "alice".to_string(),
        password: "pw".to_string(),
        device_name: "客厅 PC".to_string(),
        server: Some("https://127.0.0.1:8443".to_string()),
        mode: meshlink_daemon::account::LoginMode::Register,
    };
    app.login(&request).await.expect("注册要成功");

    let calls = service.calls();
    assert!(
        calls.iter().any(|call| call.starts_with("register:")),
        "注册要走 register：{calls:?}"
    );
    assert!(
        !calls.iter().any(|call| call.starts_with("login:")),
        "注册不能走 login：{calls:?}"
    );
}

/// 「注册」请求从本地 API 过来时：守护进程**如实回报**它是登录还是注册。
///
/// core 的 `Request::Login` 还没加 `register` 字段 → 「注册」会被当成「登录」，
/// 守护进程回报 `registered = false`（客户端靠它告诉用户「你的注册没生效」）。
/// core 加上字段之后，这里就会是 `true`。
#[tokio::test]
async fn the_daemon_reports_whether_it_registered_or_logged_in() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(FakeAccountService::new(session()));
    let (addr, token, _app) = spawn_with(dir.path(), Some(service)).await;
    let client = connect(addr, &token).await;

    let result = client
        .call(login_request("alice", "pw", true))
        .await
        .unwrap();
    assert_eq!(result["logged_in"], true);
    // 有「registered」这个字段（值取决于 core 有没有加 `register` 字段）。
    assert!(
        result.get("registered").and_then(|v| v.as_bool()).is_some(),
        "要如实回报：{result}"
    );
}

/// 设备列表：账号的设备列表（全集）+ 链路层的信息，合并后输出。
#[tokio::test]
async fn devices_are_merged_with_the_account_list() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(FakeAccountService::new(session()));
    service.set_devices(vec![
        AccountDeviceView {
            id: "node.0123456789abcdef".to_string(),
            name: "客厅 PC".to_string(),
            last_seen: "2026-11-24T00:00:00Z".to_string(),
            online: true,
        },
        AccountDeviceView {
            id: "node.aaaaaaaaaaaaaaaa".to_string(),
            name: "卧室手机".to_string(),
            last_seen: "2026-11-23T00:00:00Z".to_string(),
            online: false,
        },
    ]);
    let (addr, token, _app) = spawn_with(dir.path(), Some(service.clone())).await;
    let client = connect(addr, &token).await;

    client
        .call(login_request("alice", "pw", false))
        .await
        .unwrap();

    let devices = client.devices().await.unwrap();
    // 本机 + 账号里的另一台设备（离线的那台也要在）。
    assert_eq!(devices.len(), 2, "unexpected: {devices:?}");
    assert!(devices[0].is_self, "本机排第一个：{devices:?}");
    let offline = devices
        .iter()
        .find(|d| d.id == "node.aaaaaaaaaaaaaaaa")
        .unwrap();
    assert!(!offline.online, "离线设备：{devices:?}");
    assert_eq!(offline.vip, None);
    assert_eq!(offline.path, None);
    assert_eq!(offline.alias, "卧室手机");
}

/// 账号服务器连不上 → 设备列表**不能空**（退回链路层的成员表）。
#[tokio::test]
async fn devices_fall_back_to_the_link_layer() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(FakeAccountService::new(session()));
    // 只有设备列表拉不到（登录照常成功）。
    service.fail_devices_with("连不上");
    let (addr, token, _app) = spawn_with(dir.path(), Some(service.clone())).await;
    let client = connect(addr, &token).await;

    client
        .call(login_request("alice", "pw", false))
        .await
        .unwrap();

    // 拉不到账号的设备列表 → **请求本身不能失败**，
    // 列表退回本地链路层的成员表（这里至少有本机）。
    let devices = client.devices().await.unwrap();
    assert!(
        !devices.is_empty(),
        "不能因为账号服务器挂了整个列表就空：{devices:?}"
    );
    assert!(devices[0].is_self, "本机排第一个：{devices:?}");
}

/// 注销：令牌作废 + 凭据清掉 + 状态变成「没登录」。
#[tokio::test]
async fn logout_clears_the_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(FakeAccountService::new(session()));
    let (addr, token, _app) = spawn_with(dir.path(), Some(service.clone())).await;
    let client = connect(addr, &token).await;

    client
        .call(login_request("alice", "pw", false))
        .await
        .unwrap();
    assert!(dir.path().join("account.json").exists());

    let result = client.call(Request::Logout).await.unwrap();
    assert_eq!(result["logged_in"], false);

    // 凭据文件没了。
    assert!(!dir.path().join("account.json").exists());
    // 账号服务器那边也通知过了。
    assert!(
        service.calls().iter().any(|call| call == "logout"),
        "要通知账号服务器：{:?}",
        service.calls()
    );
    // 状态：没登录。
    let status = client.status().await.unwrap();
    assert!(!status.logged_in);
    assert!(status.account.is_none());
}

/// 账号信息：查当前账号与设备。
#[tokio::test]
async fn account_reports_the_account_and_devices() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(FakeAccountService::new(session()));
    let (addr, token, _app) = spawn_with(dir.path(), Some(service)).await;
    let client = connect(addr, &token).await;

    client
        .call(login_request("alice", "pw", false))
        .await
        .unwrap();

    let raw = client.call(Request::Account).await.unwrap();
    assert_eq!(raw["account"]["username"], "alice");
    assert_eq!(raw["account"]["device_name"], "客厅 PC (abcdef)");
    assert!(raw["devices"].is_array());
}

/// 启动时自动登录：数据目录里有凭据 → 状态里就是「已登录」。
#[tokio::test]
async fn the_daemon_logs_in_automatically_on_startup() {
    let dir = tempfile::tempdir().unwrap();
    // 先登录一次，把凭据写进数据目录。
    {
        let service = Arc::new(FakeAccountService::new(session()));
        let (addr, token, _app) = spawn_with(dir.path(), Some(service)).await;
        let client = connect(addr, &token).await;
        client
            .call(login_request("alice", "pw", false))
            .await
            .unwrap();
    }

    // 再起一个守护进程（同一个数据目录）→ 自动登录。
    let (addr, token, _app) = spawn(dir.path()).await;
    let client = connect(addr, &token).await;
    let status = client.status().await.unwrap();
    assert!(status.logged_in, "有凭据就该自动登录");
    let account = status.account.expect("状态里要有账号");
    assert_eq!(account.username, "alice");
}

/// 离开网络：**账号留着**。
#[tokio::test]
async fn leave_keeps_the_account() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(FakeAccountService::new(session()));
    let (addr, token, _app) = spawn_with(dir.path(), Some(service)).await;
    let client = connect(addr, &token).await;

    client
        .call(login_request("alice", "pw", false))
        .await
        .unwrap();
    client.call(Request::Leave).await.unwrap();

    // 凭据还在（离开 ≠ 注销）。
    assert!(dir.path().join("account.json").exists());
    let status = client.status().await.unwrap();
    assert!(status.logged_in, "离开网络不该把账号踢掉");
    assert!(!status.joined, "离开网络后不入网");
}

/// 端口转发：还没加入网络 → `not_joined`。
#[tokio::test]
async fn forward_requires_being_joined() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, token, _app) = spawn(dir.path()).await;
    let client = connect(addr, &token).await;

    let err = client
        .call(Request::Forward {
            listen: "127.0.0.1:13389".parse().unwrap(),
            peer: "node.0123456789abcdef".to_string(),
            target: "127.0.0.1:3389".parse().unwrap(),
        })
        .await
        .unwrap_err();
    match err {
        ApiError::Remote { code, message } => {
            assert_eq!(code, "not_joined");
            assert!(message.contains("加入网络"), "unexpected: {message}");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

/// 端口转发：列表一开始是空的。
#[tokio::test]
async fn forward_list_is_empty_at_first() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, token, _app) = spawn(dir.path()).await;
    let client = connect(addr, &token).await;

    let result = client.call(Request::ForwardList).await.unwrap();
    let forwards = result["forwards"].as_array().expect("forwards 要是数组");
    assert!(forwards.is_empty(), "unexpected: {result}");
}

/// 服务管理：查状态要给出合法的状态字符串（CLI 与 Web 都靠它）。
#[tokio::test]
async fn 服务请求能查状态() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, token, _app) = spawn(dir.path()).await;
    let client = connect(addr, &token).await;

    let result = client
        .call(Request::Service {
            action: meshlink_core::api::ServiceAction::Status,
            copy: false,
        })
        .await
        .unwrap();
    let state = result["state"].as_str().expect("state 要是字符串");
    assert!(
        matches!(state, "running" | "stopped" | "not_installed" | "unknown"),
        "unexpected: {result}"
    );
    assert_eq!(result["supported"], json!(true), "unexpected: {result}");
    assert!(
        !result["message"].as_str().unwrap_or_default().is_empty(),
        "unexpected: {result}"
    );
}

/// 端口转发：删一条不存在的 → 报错（不能静悄悄地成功）。
#[tokio::test]
async fn forward_remove_reports_a_missing_forward() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, token, _app) = spawn(dir.path()).await;
    let client = connect(addr, &token).await;

    let err = client
        .call(Request::ForwardRemove {
            listen: "0.0.0.0:9000".parse().unwrap(),
        })
        .await
        .unwrap_err();
    match err {
        ApiError::Remote { code, message } => {
            assert_eq!(code, "api");
            assert!(message.contains("没有找到"), "unexpected: {message}");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

/// 入站隧道策略：默认是「只允许回环」。
///
/// **这是安全默认值**：房间里的对端能开隧道让本机去连目标地址，
/// 默认不许它碰本机所在的内网。
#[tokio::test]
async fn the_forward_policy_defaults_to_loopback() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, token, _app) = spawn(dir.path()).await;
    let client = connect(addr, &token).await;

    let result = client.call(Request::ForwardPolicy).await.unwrap();
    assert_eq!(result["policy"], serde_json::json!("loopback"));
}

/// 入站隧道策略：能改，改完立刻生效并落盘。
#[tokio::test]
async fn the_forward_policy_can_be_changed_and_is_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, token, _app) = spawn(dir.path()).await;
    let client = connect(addr, &token).await;

    let result = client
        .call(Request::SetForwardPolicy {
            policy: "allow:10.0.0.0/8".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(result["policy"], serde_json::json!("allow:10.0.0.0/8"));

    // 再查一次：新值。
    let result = client.call(Request::ForwardPolicy).await.unwrap();
    assert_eq!(result["policy"], serde_json::json!("allow:10.0.0.0/8"));

    // 落盘了：文件里就是这个值。
    let saved = std::fs::read_to_string(dir.path().join("forward-policy")).unwrap();
    assert_eq!(saved.trim(), "allow:10.0.0.0/8");
}

/// 诊断：返回一份逐项有结论的报告。
///
/// 报告是**结构化**的（不是一段文字）：界面与脚本都要能按项读。
#[tokio::test]
async fn the_doctor_report_lists_checks_with_conclusions() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, token, _app) = spawn(dir.path()).await;
    let client = connect(addr, &token).await;

    let result = client.call(Request::Doctor).await.unwrap();
    let checks = result["checks"].as_array().expect("报告里要有 checks 数组");
    assert!(!checks.is_empty(), "报告不能是空的");

    // 每一项都要有名字、结论与说明。
    for check in checks {
        assert!(check["name"].is_string(), "检查项要有名字：{check}");
        assert!(check["status"].is_string(), "检查项要有结论：{check}");
        assert!(check["detail"].is_string(), "检查项要有说明：{check}");
    }

    // 没登录时，「账号」这一项是失败的（并给得出下一步）。
    let account = checks
        .iter()
        .find(|check| check["name"] == json!("账号"))
        .expect("报告里要有「账号」这一项");
    assert_eq!(account["status"], json!("fail"));
    assert!(account["hint"].is_string(), "失败项要给建议");
}

/// 诊断：登录之后，「账号」这一项就正常了。
#[tokio::test]
async fn the_doctor_report_turns_green_after_login() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(FakeAccountService::new(session()));
    let (addr, token, _app) = spawn_with(dir.path(), Some(service)).await;
    let client = connect(addr, &token).await;

    client
        .call(login_request("alice", "pw12345678", false))
        .await
        .unwrap();

    let result = client.call(Request::Doctor).await.unwrap();
    let account = result["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["name"] == json!("账号"))
        .expect("报告里要有「账号」这一项")
        .clone();
    assert_eq!(account["status"], json!("ok"));
}

/// 支持包：导出一个 zip，里面有体检报告与设备信息，**且不含凭据**。
#[tokio::test]
async fn the_support_bundle_is_a_zip_without_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, token, _app) = spawn(dir.path()).await;
    let client = connect(addr, &token).await;

    // 先造一份「带凭据」的账号文件：包里**不能**出现它。
    let account_file = dir.path().join("account.json");
    std::fs::write(
        &account_file,
        r#"{"server":"127.0.0.1:8443","account_id":"alice","credential":"secret-credential","device_id":"node.1"}"#,
    )
    .unwrap();

    let out = dir.path().join("bundle.zip");
    let result = client
        .call(Request::SupportBundle {
            out: Some(out.to_string_lossy().to_string()),
        })
        .await
        .unwrap();

    let path = result["path"].as_str().expect("要返回包的路径");
    assert!(Path::new(path).exists(), "包要真的写出来：{path}");
    let files = result["files"].as_array().expect("要返回文件清单");
    assert!(
        files.iter().any(|f| f == "doctor.json"),
        "包里要有体检报告：{files:?}"
    );

    // **脱敏**：凭据不能出现在包里。
    let raw = std::fs::read(path).unwrap();
    let text = String::from_utf8_lossy(&raw);
    assert!(!text.contains("secret-credential"), "包里不该出现凭据明文");
}

/// 入站隧道策略：看不懂的写法 → **报错**，不默默退回默认。
///
/// 默默退回默认的话，用户以为放开了、实际没放开（或反过来）。
#[tokio::test]
async fn an_unparsable_forward_policy_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, token, _app) = spawn(dir.path()).await;
    let client = connect(addr, &token).await;

    let err = client
        .call(Request::SetForwardPolicy {
            policy: "随便写".to_string(),
        })
        .await
        .unwrap_err();
    match err {
        ApiError::Remote { code, message } => {
            assert_eq!(code, "invalid");
            assert!(message.contains("loopback"), "要说清怎么写：{message}");
        }
        other => panic!("unexpected: {other:?}"),
    }

    // 策略没变（还是默认那个）。
    let result = client.call(Request::ForwardPolicy).await.unwrap();
    assert_eq!(result["policy"], serde_json::json!("loopback"));
}

/// 订阅：一订阅就能拿到当前状态，状态再变还会继续推。
#[tokio::test]
async fn subscribers_get_status_events() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, token, _app) = spawn(dir.path()).await;
    let client = connect(addr, &token).await;

    client.call(Request::Subscribe).await.unwrap();
    let mut events = client.events();

    // 订阅时立刻推一次「当前状态」（还没登录）。
    let first = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("超时没收到事件")
        .expect("事件流关了");
    match first {
        ApiEvent::Status(status) => assert!(!status.joined, "订阅时的现值应该是当前状态"),
        other => panic!("unexpected: {other:?}"),
    }

    // 登录 → 状态变了 → 继续推。
    let service = Arc::new(FakeAccountService::new(session()));
    let (addr, token, _app) = spawn_with(dir.path(), Some(service)).await;
    let client = connect(addr, &token).await;
    client.call(Request::Subscribe).await.unwrap();
    let mut events = client.events();
    client
        .call(login_request("alice", "pw", false))
        .await
        .unwrap();

    let mut logged_in = false;
    for _ in 0..4 {
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("超时没收到事件")
            .expect("事件流关了");
        match event {
            ApiEvent::Status(status) => {
                if status.logged_in {
                    logged_in = true;
                    break;
                }
            }
            other => panic!("unexpected: {other:?}"),
        }
    }
    assert!(logged_in, "登录后应该推一次 logged_in=true 的状态");
}

/// 设备列表变了 → 要推一条**设备列表事件**。
///
/// 以前设备列表事件会被紧跟着的状态事件覆盖（`watch` 只有一个槽位），
/// 界面收不到设备列表 → 一直显示「离线」（其实链路是通的，能 ping 通）。
#[tokio::test]
async fn 设备列表变了会推设备列表事件() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(FakeAccountService::new(session()));
    // 账号里有两台设备（本机 + 一台不在本地的）。
    service.set_devices(vec![
        AccountDeviceView {
            id: "node.0123456789abcdef".to_string(),
            name: "客厅 PC (abcdef)".to_string(),
            last_seen: "2026-11-24T00:00:00Z".to_string(),
            online: true,
        },
        AccountDeviceView {
            id: "node.fedcba9876543210".to_string(),
            name: "书房本 (123456)".to_string(),
            last_seen: "2026-11-24T00:00:00Z".to_string(),
            online: false,
        },
    ]);
    let (addr, token, _app) = spawn_with(dir.path(), Some(service)).await;
    let client = connect(addr, &token).await;
    client.call(Request::Subscribe).await.unwrap();
    let mut events = client.events();

    // 登录 → 设备列表从空变成两台 → 必须推设备列表事件。
    client
        .call(login_request("alice", "pw", false))
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let event = tokio::time::timeout_at(deadline, events.recv())
            .await
            .expect("超时没收到设备列表事件")
            .expect("事件流关了");
        if let ApiEvent::Devices(devices) = event {
            assert!(
                devices.iter().any(|d| d.id == "node.fedcba9876543210"),
                "设备列表里要有账号里的那台设备：{devices:?}"
            );
            break;
        }
    }
}

/// 令牌不对：连接直接被拒。
#[tokio::test]
async fn wrong_token_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, _token, _app) = spawn(dir.path()).await;

    let result =
        tokio::time::timeout(Duration::from_secs(5), Client::connect(addr, "wrong-token")).await;
    assert!(result.is_ok(), "令牌不对时必须很快有结论");
    let err = result.unwrap().expect_err("令牌不对必须被拒");
    assert!(
        matches!(
            err,
            ApiError::Unauthorized | ApiError::Closed | ApiError::Protocol(_)
        ),
        "unexpected: {err}"
    );
}

/// CLI 走的那条「原始 NDJSON」路：`forward_list` / `forward_remove` 也要被认识。
#[tokio::test]
async fn raw_forward_methods_are_recognized() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, token, _app) = spawn(dir.path()).await;

    // `forward_list`：认得，回 ok（列表是空的）。
    {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let mut writer = stream.split().1;
        writer
            .write_all(format!("{{\"token\":\"{token}\"}}\n").as_bytes())
            .await
            .unwrap();
        writer
            .write_all(b"{\"method\":\"forward_list\"}\n")
            .await
            .unwrap();
        writer.flush().await.unwrap();

        let mut reader = BufReader::new(stream.split().0);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let handshake: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(handshake["type"], "ok", "握手必须成功");

        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let response: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(response["type"], "ok", "forward_list 要成功");
        assert!(response["result"]["forwards"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    // `forward_remove`：认得，但没有这一条 → 回业务错误（不是「请求格式不对」）。
    {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let mut writer = stream.split().1;
        writer
            .write_all(format!("{{\"token\":\"{token}\"}}\n").as_bytes())
            .await
            .unwrap();
        writer
            .write_all(
                b"{\"method\":\"forward_remove\",\"params\":{\"listen\":\"0.0.0.0:9000\"}}\n",
            )
            .await
            .unwrap();
        writer.flush().await.unwrap();

        let mut reader = BufReader::new(stream.split().0);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let handshake: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(handshake["type"], "ok", "握手必须成功");

        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let response: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(response["type"], "err");
        assert_eq!(
            response["code"], "api",
            "不认识的方法会回「请求格式不对」，认识的但没这一条转发回业务错误"
        );
        assert!(response["message"].as_str().unwrap().contains("没有找到"));
    }
}

/// 房间模式没了：`join` 请求要明确报错（而不是偷偷按口令入网）。
/// 共享网络：列表 / 新建 / 加入 / 退出 / 切换。
#[tokio::test]
async fn the_shared_networks_can_be_managed_through_the_api() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(FakeAccountService::new(session()));
    let (addr, token, _app) = spawn_with(dir.path(), Some(service.clone())).await;
    let client = connect(addr, &token).await;

    // 登录（存下凭据，之后的网络操作才有账号可用）。
    client
        .call(login_request("alice", "pw", false))
        .await
        .expect("登录失败");

    // 列表：刚建的网络在里头。
    let created = client
        .call(Request::CreateNetwork {
            name: "家里".to_string(),
        })
        .await
        .expect("建网络失败");
    let created_id = created["id"].as_str().expect("网络没有 ID").to_string();
    assert_eq!(created["name"], "家里");
    assert_eq!(created["role"], "owner");

    let networks = client.call(Request::Networks).await.expect("列网络失败");
    let list = networks.as_array().expect("网络列表不是数组");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], created_id.as_str());

    // 加入：用口令加入别人的网络。
    let joined = client
        .call(Request::JoinNetwork {
            join_key: "口令-1".to_string(),
        })
        .await
        .expect("加入网络失败");
    assert_eq!(joined["role"], "member");

    // 切换：换组（不用密码）。
    client
        .call(Request::SwitchNetwork {
            network_id: created_id.clone(),
        })
        .await
        .expect("切换网络失败");

    // 退出。
    client
        .call(Request::LeaveNetwork {
            network_id: created_id,
        })
        .await
        .expect("退出网络失败");
}

/// **切回个人房间**（退出共享网络，回到「同账号设备都在这里」那张网）。
///
/// 2026-11-26 加的：以前切进共享网络后**切不回来**
/// （房间密钥被覆盖成网络的，账号自己的那份丢了）。
#[tokio::test]
async fn 可以切回个人房间() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(FakeAccountService::new(session()));
    let (addr, token, _app) = spawn_with(dir.path(), Some(service.clone())).await;
    let client = connect(addr, &token).await;

    client
        .call(login_request("alice", "pw", false))
        .await
        .expect("登录失败");

    // 登录后在**个人房间**（没进任何共享网络）。
    let status = client.status().await.expect("查状态失败");
    assert_eq!(
        status.network_id, None,
        "登录默认在个人房间（同账号的设备天然在一起）"
    );

    // 建一个网络 → **建完就进去**。
    let created = client
        .call(Request::CreateNetwork {
            name: "家里".to_string(),
        })
        .await
        .expect("建网络失败");
    let created_id = created["id"].as_str().expect("网络没有 ID").to_string();
    let status = client.status().await.expect("查状态失败");
    assert_eq!(
        status.network_id.as_deref(),
        Some(created_id.as_str()),
        "建完就进去"
    );

    // 切回个人房间。
    client
        .call(Request::SwitchToPersonalRoom)
        .await
        .expect("切回个人房间失败");
    let status = client.status().await.expect("查状态失败");
    assert_eq!(
        status.network_id, None,
        "切回个人房间后不再属于任何共享网络"
    );
}

#[tokio::test]
async fn the_room_mode_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, token, _app) = spawn(dir.path()).await;
    let client = connect(addr, &token).await;

    let err = client
        .call(Request::Join {
            server: "127.0.0.1:7000".to_string(),
            room: "客厅".to_string(),
            alias: "客厅 PC".to_string(),
        })
        .await
        .unwrap_err();
    match err {
        ApiError::Remote { message, .. } => {
            assert!(message.contains("login"), "unexpected: {message}");
        }
        other => panic!("unexpected: {other:?}"),
    }
}
