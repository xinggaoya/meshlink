//! 配置与身份的集成测试（临时目录）。
//!
//! 规则本身都写在 core 的 `api::config` 里（守护进程 / CLI / 桌面端共用一份），
//! 这里验证的是「守护进程真的按那套规则用」。
//!
//! **账号**那条线：设备名的格式（带机器标识）、账号服务器地址的解析、
//! 组号的派生 —— 都是纯函数，直接测。

use std::path::Path;

use meshlink_core::api;
use meshlink_core::api::config::Config;
use meshlink_daemon::account;
use meshlink_daemon::app::App;

/// 节点 ID：持久化 + 格式 `node.<16 hex>`。
#[test]
fn node_id_is_persisted_and_well_formed() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path().to_path_buf(), true).unwrap();
    let node_id = app.node_id().to_string();

    assert!(node_id.starts_with("node."), "节点 ID 前缀：{node_id}");
    let hex_part = &node_id["node.".len()..];
    assert_eq!(hex_part.len(), 16, "随机部分必须 16 个字符：{node_id}");
    assert!(
        hex_part
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "随机部分必须是小写 hex：{node_id}"
    );

    // 文件在，内容一致。
    let on_disk = std::fs::read_to_string(api::paths::node_id_path(dir.path())).unwrap();
    assert_eq!(on_disk.trim(), node_id);

    // 再起一个守护进程（同一个目录）→ 节点 ID 不变。
    let again = App::new(dir.path().to_path_buf(), true).unwrap();
    assert_eq!(again.node_id(), node_id, "重启不能换节点 ID");
}

/// API 令牌：64 个 hex 字符 + 持久化。
#[test]
fn api_token_is_64_hex_and_persisted() {
    let dir = tempfile::tempdir().unwrap();
    App::new(dir.path().to_path_buf(), true).unwrap();

    let token = api::config::api_token(dir.path()).unwrap();
    assert_eq!(token.len(), 64, "令牌必须是 64 个 hex 字符");
    assert!(token.chars().all(|c| c.is_ascii_hexdigit()));

    let on_disk = std::fs::read_to_string(api::paths::api_token_path(dir.path())).unwrap();
    assert_eq!(on_disk.trim(), token);
}

/// 配置往返：写进去再读出来一样。
#[test]
fn config_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        server: "127.0.0.1:7000".parse().unwrap(),
        room: "客厅".to_string(),
        alias: "客厅 PC".to_string(),
    };
    config.save(dir.path()).unwrap();

    let loaded = Config::load(dir.path()).unwrap();
    assert_eq!(loaded, config);

    // 字段名就是 JSON 字段名。
    let text = std::fs::read_to_string(Config::path(dir.path())).unwrap();
    let raw: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(raw["server"], "127.0.0.1:7000");
    assert_eq!(raw["room"], "客厅");
    assert_eq!(raw["alias"], "客厅 PC");
}

/// 别名规则（core 里的那一份）：去空白、按字符截到 32 个、全空白非法。
#[test]
fn alias_rules() {
    assert_eq!(
        api::config::clamp_alias(&"a".repeat(40)).unwrap(),
        "a".repeat(32)
    );
    assert_eq!(api::config::clamp_alias("  客厅 PC  ").unwrap(), "客厅 PC");
    let emojis = "😀".repeat(40);
    assert_eq!(
        api::config::clamp_alias(&emojis).unwrap().chars().count(),
        32
    );
    assert!(api::config::clamp_alias("   ").is_err());
    assert!(api::config::clamp_alias("").is_err());
}

/// 设备名：**不带编号**（编号只用于服务端区分同名设备，界面也不显示它）。
///
/// 身份由「设备编码 + 设备 id」决定 → 改名字不会丢身份，
/// 设备 id 与虚拟 IP 不变 → 中继会话键不变 → 两端不会连不上。
#[test]
fn the_device_name_has_no_number() {
    let node_id = "node.0123456789abcdef";

    // 设备名就是别名本身。
    assert_eq!(account::resolve_device_name("客厅 PC", node_id), "客厅 PC");
    // 别名（`/R4` 的 alias 上报用）同样如此。
    assert_eq!(account::resolve_alias("客厅 PC", node_id), "客厅 PC");

    // **旧账号文件**里的设备名带编号，读的时候要剥掉（界面显示用）。
    assert_eq!(account::alias_of_device_name("客厅 PC (abcdef)"), "客厅 PC");
    // 不是那个格式就原样返回。
    assert_eq!(account::alias_of_device_name("客厅 PC"), "客厅 PC");
    assert_eq!(
        account::alias_of_device_name("客厅 PC (xyz)"),
        "客厅 PC (xyz)"
    );
}

/// 账号服务器地址：空 → 默认地址；填了 → 用它（自建服务器）。
#[test]
fn the_account_server_address_is_resolved() {
    assert_eq!(
        account::resolve_server(None).unwrap(),
        account::DEFAULT_ACCOUNT_API
    );
    assert_eq!(
        account::resolve_server(Some("")).unwrap(),
        account::DEFAULT_ACCOUNT_API
    );
    // 自建服务器。
    assert_eq!(
        account::resolve_server(Some("https://192.168.1.10:8443")).unwrap(),
        "https://192.168.1.10:8443"
    );
    // 不带协议 → 报错（不能悄悄用默认地址）。
    assert!(account::resolve_server(Some("192.168.1.10:8443")).is_err());
}

/// 会合服务器地址：账号 API 的主机 + 7000。
#[test]
fn the_rendezvous_address_comes_from_the_account_server() {
    assert_eq!(
        account::rendezvous_addr("https://203.0.113.10:8443").unwrap(),
        "203.0.113.10:7000".parse::<std::net::SocketAddr>().unwrap()
    );
    assert_eq!(
        account::rendezvous_addr("https://192.168.1.10:8443").unwrap(),
        "192.168.1.10:7000".parse::<std::net::SocketAddr>().unwrap()
    );
}

/// 组号：由 `room_key` + `account_id` 派生（**不是口令**）。
#[test]
fn the_room_id_is_derived_from_the_account() {
    let file = meshlink_core::api::account::AccountFile {
        network_id: None,
        account_id: "acct.0123456789abcdef".to_string(),
        username: "alice".to_string(),
        token: "token".to_string(),
        room_key: "a".repeat(64),
        own_room_key: "a".repeat(64),
        device: meshlink_core::api::account::AccountDevice {
            id: "node.0123456789abcdef".to_string(),
            credential: "00".repeat(32),
            name: "客厅 PC (abcdef)".to_string(),
        },
        server: "https://203.0.113.10:8443".to_string(),
        tls_fingerprint: "fingerprint".to_string(),
    };
    assert_eq!(
        account::room_id(&file),
        meshlink_core::api::account::derive_room_id(&file.room_key, &file.account_id)
    );
    // 不同的账号 → 不同的组号。
    let mut other = file.clone();
    other.account_id = "acct.fedcba9876543210".to_string();
    assert_ne!(account::room_id(&file), account::room_id(&other));
}

/// 配置变了要不要重建链路层（纯函数）。
#[test]
fn link_restart_is_needed_when_room_server_or_alias_changes() {
    let base = Config {
        server: "127.0.0.1:7000".parse().unwrap(),
        room: "t".to_string(),
        alias: "a".to_string(),
    };

    // 第一次加入 → 要建。
    assert!(meshlink_daemon::app::needs_link_restart(None, &base));

    // 什么都没改 → 不用建。
    assert!(!meshlink_daemon::app::needs_link_restart(
        Some(&base),
        &base
    ));

    // 只改别名 → **也要**建：别名是 `/R4` 里报给会合服务器的，
    // 链路层重建才对端生效（core 的 `Manager::shutdown()` 现在能干净地停掉旧的）。
    let renamed = Config {
        alias: "b".to_string(),
        ..base.clone()
    };
    assert!(meshlink_daemon::app::needs_link_restart(
        Some(&base),
        &renamed
    ));

    // 改组号 → 要建。
    let other_room = Config {
        room: "u".to_string(),
        ..base.clone()
    };
    assert!(meshlink_daemon::app::needs_link_restart(
        Some(&base),
        &other_room
    ));

    // 改会合服务器 → 要建。
    let other_server = Config {
        server: "127.0.0.1:7002".parse().unwrap(),
        ..base.clone()
    };
    assert!(meshlink_daemon::app::needs_link_restart(
        Some(&base),
        &other_server
    ));
}

/// NAT 行为解析（`--nat-behavior` / `MESHLINK_NAT_BEHAVIOR`）。
#[test]
fn nat_behavior_parsing() {
    use meshlink_core::stun::MappingBehavior;

    // 默认：不覆盖（按实测自动判断）。
    assert_eq!(
        meshlink_daemon::app::parse_nat_behavior("auto").unwrap(),
        None
    );
    assert_eq!(meshlink_daemon::app::parse_nat_behavior("").unwrap(), None);

    // 对称 NAT（池式打洞那条路）。
    assert_eq!(
        meshlink_daemon::app::parse_nat_behavior("dependent").unwrap(),
        Some(MappingBehavior::Dependent)
    );
    assert_eq!(
        meshlink_daemon::app::parse_nat_behavior("symmetric").unwrap(),
        Some(MappingBehavior::Dependent)
    );

    // 锥形 NAT。
    assert_eq!(
        meshlink_daemon::app::parse_nat_behavior("stable").unwrap(),
        Some(MappingBehavior::Stable)
    );
    assert_eq!(
        meshlink_daemon::app::parse_nat_behavior("cone").unwrap(),
        Some(MappingBehavior::Stable)
    );

    // 取错值要报错（别默默按默认值跑）。
    let err = meshlink_daemon::app::parse_nat_behavior("nonsense").unwrap_err();
    assert!(
        err.to_string().contains("nat-behavior"),
        "unexpected: {err}"
    );
}

/// 没登录过时：joined = false、没登录、版本号有值。
#[test]
fn fresh_daemon_is_not_joined() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path().to_path_buf(), true).unwrap();
    let status = app.status();

    assert!(!status.joined);
    assert!(status.room.is_none());
    assert!(status.vip.is_none());
    assert!(status.public.is_none());
    assert!(status.tun.is_none());
    assert!(status.conflict.is_none());
    assert_eq!(status.version, env!("CARGO_PKG_VERSION"));
    assert!(!status.logged_in);
    assert!(status.account.is_none());
    assert!(app.devices().is_empty());
}

/// 配置文件坏了要报错，不能悄悄兜底（免得把用户的配置吃掉）。
#[test]
fn broken_config_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(Config::path(dir.path()), b"{ not json").unwrap();
    assert!(App::new(dir.path().to_path_buf(), true).is_err());
}

/// 数据目录会被自动建出来。
#[test]
fn data_dir_is_created() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("a").join("b").join("meshlink");
    App::new(nested.clone(), true).unwrap();
    assert!(nested.is_dir());
    assert!(api::paths::node_id_path(&nested).exists());
    assert!(Path::new(&nested).join("api-token").exists());
}
