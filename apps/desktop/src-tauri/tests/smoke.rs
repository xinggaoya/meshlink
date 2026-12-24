//! 契约测试：Rust 侧的类型与前端的 `packages/ui/src/api/types.ts` **逐字对齐**。
//!
//! 两个部分：
//!
//! 1. `rust_and_typescript_agree_on_field_names`（默认跑）：
//!    把 `Status` / `Device` / `TunStatus` 序列化成 JSON，
//!    再从 `packages/ui/src/api/types.ts` 里抽出 interface 的字段名，
//!    **逐字段比对**——字段名对不上，前端读到的就是 `undefined`。
//! 2. `talks_to_a_real_daemon`（`#[ignore]`）：手工冒烟，
//!    要对着一个真跑着的守护进程验一遍。

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use meshlink_core::api::{Device, Status, TunStatus};

/// 找 `packages/ui/src/api/types.ts`（从当前目录往上找仓库根）。
fn typescript_types_path() -> PathBuf {
    let start = std::env::current_dir().expect("拿不到当前目录");
    let mut dir = start.clone();
    loop {
        let candidate = dir
            .join("packages")
            .join("ui")
            .join("src")
            .join("api")
            .join("types.ts");
        if candidate.exists() {
            return candidate;
        }
        if !dir.pop() {
            panic!(
                "找不到 packages/ui/src/api/types.ts（从 {} 往上找过了）",
                start.display()
            );
        }
    }
}

/// 从 TS 源码里抽出某个 `export interface` 的字段名。
fn ts_interface_fields(source: &str, name: &str) -> BTreeSet<String> {
    let header = format!("export interface {name} {{");
    let start = source
        .find(&header)
        .unwrap_or_else(|| panic!("types.ts 里找不到 `{header}`"));
    let body = &source[start + header.len()..];
    let end = body
        .find("\n}")
        .unwrap_or_else(|| panic!("interface {name} 没有结束"));
    let mut fields = BTreeSet::new();
    for line in body[..end].lines() {
        let line = line.trim();
        // 注释、空行、结束括号都跳过。
        if line.is_empty() || line.starts_with('/') || line.starts_with('*') {
            continue;
        }
        let Some((key, _)) = line.split_once(':') else {
            continue;
        };
        // 可选字段写成 `error?: string | null` —— 去掉问号。
        let key = key.trim().trim_end_matches('?').trim();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        {
            continue;
        }
        fields.insert(key.to_string());
    }
    fields
}

/// JSON 对象的键集合。
fn json_fields(value: &serde_json::Value) -> BTreeSet<String> {
    value
        .as_object()
        .expect("序列化的结果应该是 JSON 对象")
        .keys()
        .cloned()
        .collect()
}

/// 比对两边的字段名。
///
/// * Rust 有的字段，TS 必须有（否则前端读不到）；
/// * TS 有的字段，Rust 必须有 —— 除非它在 `extra_ok` 里
///   （守护进程在响应里**额外**塞的字段）。
fn assert_same_fields(
    rust: &BTreeSet<String>,
    ts: &BTreeSet<String>,
    extra_ok: &[&str],
    what: &str,
) {
    for field in rust {
        assert!(
            ts.contains(field),
            "{what}: Rust 侧有字段 `{field}`，但 types.ts 里没有 —— 前端读到的会是 undefined"
        );
    }
    for field in ts {
        assert!(
            rust.contains(field) || extra_ok.contains(&field.as_str()),
            "{what}: types.ts 里有字段 `{field}`，Rust 侧没有（也不在已知的额外字段名单 {extra_ok:?} 里）"
        );
    }
}

/// 造一个填满的 `Status`。
fn sample_status() -> Status {
    Status {
        joined: true,
        room: Some("lab".to_string()),
        node_id: "node.0f1e2d3c4b5a6978".to_string(),
        alias: "本机".to_string(),
        vip: Some(Ipv4Addr::new(100, 66, 0, 1)),
        public: Some(SocketAddr::from(([203, 0, 113, 10], 41234))),
        tun: Some(TunStatus {
            iface: "meshlink0".to_string(),
            addr: Ipv4Addr::new(100, 66, 0, 1),
            mtu: 1380,
        }),
        conflict: None,
        version: "0.1.0".to_string(),
        logged_in: false,
        account: None,
        firewall: None,
        join_rejected: None,
        network_id: None,
        server_connected: None,
    }
}

/// 造一个填满的 `Device`。
fn sample_device() -> Device {
    Device {
        id: "node.0f1e2d3c4b5a6978".to_string(),
        alias: "笔记本".to_string(),
        vip: Some(Ipv4Addr::new(100, 66, 0, 2)),
        online: true,
        path: Some("direct".to_string()),
        path_family: Some("ipv4".to_string()),
        is_self: false,
        rtt_ms: Some(23),
        tx_bytes: 4096,
        rx_bytes: 8192,
    }
}

#[test]
fn rust_and_typescript_agree_on_field_names() {
    let path = typescript_types_path();
    let source = std::fs::read_to_string(&path).expect("读 types.ts");

    // Status：守护进程组网出错时会**额外**塞一个 `error` 字段
    // （见 crates/meshlink-daemon/src/app.rs），所以 TS 那边多一个字段是允许的。
    let ts_status = ts_interface_fields(&source, "Status");
    assert!(
        ts_status.contains("error"),
        "types.ts 的 Status 应当有守护进程额外塞的 `error` 字段：{ts_status:?}"
    );
    let status_fields = json_fields(&serde_json::to_value(sample_status()).unwrap());
    // `joined` / `room` 是房间模式留下来的字段：界面层不再读它们
    // （界面改用 `logged_in` 判定「有没有账号」），Rust 侧留着不影响
    // （多余字段被前端忽略）。
    let status_fields: BTreeSet<String> = status_fields
        .into_iter()
        .filter(|field| field != "joined" && field != "room")
        .collect();
    assert_same_fields(&status_fields, &ts_status, &["error"], "Status");

    let ts_device = ts_interface_fields(&source, "Device");
    assert!(
        ts_device.contains("path") && ts_device.contains("is_self"),
        "types.ts 的 Device 字段没解析出来：{ts_device:?}"
    );
    let device_fields = json_fields(&serde_json::to_value(sample_device()).unwrap());
    assert_same_fields(&device_fields, &ts_device, &[], "Device");

    let ts_tun = ts_interface_fields(&source, "TunStatus");
    let tun_fields = json_fields(&serde_json::to_value(sample_status().tun.unwrap()).unwrap());
    assert_same_fields(&tun_fields, &ts_tun, &[], "TunStatus");
}

#[test]
fn status_serializes_the_expected_json_shape() {
    let value = serde_json::to_value(sample_status()).unwrap();

    assert_eq!(value["joined"], serde_json::json!(true));
    assert_eq!(value["room"], serde_json::json!("lab"));
    assert_eq!(value["vip"], serde_json::json!("100.66.0.1"));
    assert_eq!(value["public"], serde_json::json!("203.0.113.10:41234"));
    assert_eq!(value["tun"]["iface"], serde_json::json!("meshlink0"));
    assert_eq!(value["tun"]["mtu"], serde_json::json!(1380));
    assert_eq!(value["conflict"], serde_json::json!(null));
    assert_eq!(value["version"], serde_json::json!("0.1.0"));
}

#[test]
fn device_serializes_the_expected_json_shape() {
    let value = serde_json::to_value(sample_device()).unwrap();

    assert_eq!(value["alias"], serde_json::json!("笔记本"));
    assert_eq!(value["vip"], serde_json::json!("100.66.0.2"));
    assert_eq!(value["online"], serde_json::json!(true));
    assert_eq!(value["path"], serde_json::json!("direct"));
    assert_eq!(value["is_self"], serde_json::json!(false));
    // 可观测数据：延迟与流量。
    assert_eq!(value["rtt_ms"], serde_json::json!(23));
    assert_eq!(value["tx_bytes"], serde_json::json!(4096));
    assert_eq!(value["rx_bytes"], serde_json::json!(8192));
}

/// 手工冒烟：拿**真跑着的守护进程**验一遍本地 API。
///
/// 默认**不跑**（`#[ignore]`）：它需要环境里有一个跑着的守护进程，
/// CI 上没有。手工跑法：
///
/// ```sh
/// # 1) 起一个守护进程（仓库根目录）
/// cargo build -p meshlink-daemon
/// ./target/debug/meshlinkd.exe run --no-tun
///
/// # 2) 跑这个测试
/// cd apps/desktop/src-tauri
/// cargo test --test smoke -- --ignored --nocapture
/// ```
#[tokio::test]
#[ignore = "手工冒烟：需要真跑着的守护进程（cargo test -- --ignored）"]
async fn talks_to_a_real_daemon() {
    use meshlink_core::api::ndjson::Client;

    use meshlink_desktop_lib::state;

    let Ok(token) = state::api_token() else {
        panic!("没有本地 API 令牌：守护进程是不是还没跑过？");
    };
    let addr = state::api_addr();
    let Ok(client) = Client::connect(addr, &token).await else {
        panic!("守护进程没在 {addr} 上跑");
    };

    // 状态：字段名与前端 `types.ts` 一一对应。
    let status = client.status().await.expect("查状态");
    println!("状态：{status:?}");
    assert!(!status.node_id.is_empty(), "节点 ID 不能是空的");
    assert!(!status.version.is_empty(), "版本不能是空的");

    // 设备列表。
    let devices = client.devices().await.expect("查设备");
    println!("设备：{devices:?}");
}
