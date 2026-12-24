//! 端到端：真会合服务器 + 两个/三个节点，验证「一张网」的行为。
//!
//! 走的是生产路径同一份代码：会合服务器（[`TestServer`]）按边着色分配中继端口、
//! 分配虚拟 IP、每秒推成员表；客户端这边是 [`Manager`]（一个板 + 一个端点，
//! 每个对端一条链路）。
//!
//! 断言三件事：
//!
//! 1. 两节点：先经中继建连（**立刻可用**），随后两端都升级到直连；
//! 2. 三节点：两两建连，各自独立升级；
//! 3. 每个节点拿到自己的虚拟 IP。

use std::collections::HashSet;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use meshlink_core::link::control;
use meshlink_core::link::manager::{
    LinkState, Manager, ManagerConfig, PathKind, PathState, PathVia, V6Override,
};
use meshlink_core::mesh::Mesh;
use meshlink_core::tun::{MemoryIo, MemoryTap};
use meshlink_server::test_support::{TestAccount, TestServer};

/// 造一个节点的配置。
///
/// `relay` 只给 IP（端口由会合服务器按「每对节点一个」分配，在 `/P` 里下发）。
///
/// **账号体系**：房间号与设备凭据都是服务端下发的，原样带进 `/R4` / `/U4`。
fn cfg(device: &TestAccount, server: &TestServer) -> ManagerConfig {
    ManagerConfig {
        servers: server.rendezvous.clone(),
        relay: Some(server.relay_ports[0]),
        room: device.room_id.clone(),
        room_id: Some(device.room_id.clone()),
        credential: device.credential.clone(),
        id: device.device_id.clone(),
        alias: format!("节点 {}", device.device_id),
        bind: "127.0.0.1:0".parse().unwrap(),
        budget: control::Budget::DEFAULT,
        upgrade_window: Duration::from_secs(30),
        upgrade: true,
        stun: Vec::new(),
        nat_override: None,
        bind_v6: None,
        v6_override: None,
        extra_candidates: Vec::new(),
    }
}

/// 在测试服务端上建一个账号 + `n` 台设备（登录即绑定设备）。
///
/// 顺带**跨实现对一次房间号**：客户端的
/// [`meshlink_core::api::account::derive_room_id`] 必须与服务端账号记录里存的
/// `room_id` 逐字节一致 —— 不一致两台设备就进不了同一个房间。
async fn devices(server: &TestServer, n: usize) -> Vec<TestAccount> {
    let mut out = vec![server.register_account("alice", "pw123").await.unwrap()];
    for _ in 1..n {
        out.push(server.login("alice", "pw123").await.unwrap());
    }
    let room_id = {
        let guard = server.accounts.lock().await;
        let account = guard.account_by_username("alice").expect("账号在库里");
        let derived = meshlink_core::api::account::derive_room_id(&account.room_key, &account.id);
        assert_eq!(
            derived, account.room_id,
            "客户端与服务端的房间号派生必须逐字节一致（room_key + account_id）"
        );
        derived
    };
    out.into_iter()
        .map(|device| TestAccount {
            room_id: room_id.clone(),
            ..device
        })
        .collect()
}

/// 找到某个对端的链路信息。
fn info_of(manager: &Manager, peer_id: &str) -> meshlink_core::link::manager::LinkInfo {
    manager
        .links()
        .into_iter()
        .find(|info| info.peer_id == peer_id)
        .unwrap_or_else(|| panic!("没有到 {peer_id} 的链路"))
}

/// 两节点：先经中继，后台升级到直连。
#[tokio::test]
async fn two_nodes_connect_via_relay_then_upgrade() {
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;
    let a = Manager::start(cfg(&devices[0], &server)).await.unwrap();
    let b = Manager::start(cfg(&devices[1], &server)).await.unwrap();
    let (id_a, id_b) = (devices[0].device_id.clone(), devices[1].device_id.clone());

    let _ = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(a.wait_link(&id_b), b.wait_link(&id_a))
    })
    .await
    .expect("15 秒内两端应当建好链路");

    assert_eq!(info_of(&a, &id_b).path.kind, PathKind::Relay, "先经中继");
    assert_eq!(info_of(&b, &id_a).path.kind, PathKind::Relay, "先经中继");

    tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            if info_of(&a, &id_b).path.kind == PathKind::Direct
                && info_of(&b, &id_a).path.kind == PathKind::Direct
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("20 秒内两端都应升级到直连");
}

/// 切到直连之后，**两个方向**都不能再经过中继。
///
/// 「路径显示直连」只说明本端把包发往了对端的直连地址。对端的回程要是还走中继，
/// 延迟一点都不会降（到美国中继一个来回 170 ms）—— 真机上就是这样露馅的：
/// 界面显示直连，远程桌面却卡得像在中继上。
///
/// 回环里走中继和走直连延迟一样，所以只能看「中继还转不转发这条连接的包」。
#[tokio::test]
async fn after_upgrade_nothing_flows_through_the_relay() {
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;
    let a = Manager::start(cfg(&devices[0], &server)).await.unwrap();
    let b = Manager::start(cfg(&devices[1], &server)).await.unwrap();
    let (id_a, id_b) = (devices[0].device_id.clone(), devices[1].device_id.clone());

    let _ = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(a.wait_link(&id_b), b.wait_link(&id_a))
    })
    .await
    .expect("两端应当建好链路");

    tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            if info_of(&a, &id_b).path.kind == PathKind::Direct
                && info_of(&b, &id_a).path.kind == PathKind::Direct
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("两端都应升级到直连");

    // 刚切过去时还有在途的包：等中继上的计数停下来（最多等 10 秒）。
    let baseline = settle_relay(&server).await;

    // 两端各每 10 秒保活一次：观察 12 秒，保证每一端都至少发过一个保活包
    // （保活间隔 10 秒 < 12 秒；否则「回程还走中继」这个 bug 会被漏掉）。
    tokio::time::sleep(Duration::from_secs(12)).await;

    assert_eq!(
        server.relay_forwarded(),
        baseline,
        "切到直连之后中继上还有这条连接的包：有一端的回程还在走中继"
    );
    assert_eq!(info_of(&a, &id_b).path.kind, PathKind::Direct);
    assert_eq!(info_of(&b, &id_a).path.kind, PathKind::Direct);
}

/// 等中继上的转发计数安静下来（连续 2 秒没变），返回那时的计数。
///
/// 刚切到直连时还有在途的包，直接比较会误判。
async fn settle_relay(server: &TestServer) -> u64 {
    let mut last = server.relay_forwarded();
    let mut quiet_since = Instant::now();
    let settle_started = Instant::now();
    while settle_started.elapsed() < Duration::from_secs(10) {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let now = server.relay_forwarded();
        if now != last {
            last = now;
            quiet_since = Instant::now();
        } else if quiet_since.elapsed() >= Duration::from_secs(2) {
            break;
        }
    }
    server.relay_forwarded()
}

/// 带回环 IPv6 通道的节点：通道绑 `[::1]`，并把 `::1` 报成候选。
///
/// `::1` 是回环地址，按正常规则会被排除（不是公网地址），
/// 所以要用 `v6_override` 显式上报 —— 这正是这个钩子的用处。
fn cfg_v6(device: &TestAccount, server: &TestServer) -> ManagerConfig {
    let mut c = cfg(device, server);
    c.bind_v6 = Some("[::1]:0".parse().unwrap());
    c.v6_override = Some(V6Override::Addresses(vec![Ipv6Addr::LOCALHOST]));
    c
}

/// 回环测试里 IPv6 可用吗。
fn ipv6_loopback() -> Option<std::net::UdpSocket> {
    std::net::UdpSocket::bind("[::1]:0").ok().inspect(|s| {
        s.set_nonblocking(true).ok();
    })
}

/// 两台设备都有公网 IPv6 时，直连那一段走 IPv6。
#[tokio::test]
async fn two_nodes_upgrade_to_ipv6_direct() {
    let Some(_guard) = ipv6_loopback() else {
        eprintln!("环境不支持 IPv6 回环，跳过");
        return;
    };
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;
    let a = Manager::start(cfg_v6(&devices[0], &server)).await.unwrap();
    let b = Manager::start(cfg_v6(&devices[1], &server)).await.unwrap();
    let (id_a, id_b) = (devices[0].device_id.clone(), devices[1].device_id.clone());

    // 先等链路建起来（经中继），再等它升级到 IPv6 直连。
    wait_both(&a, &id_a, &b, &id_b).await;

    tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let (pa, pb) = (info_of(&a, &id_b).path, info_of(&b, &id_a).path);
            if pa.kind == PathKind::Direct
                && pb.kind == PathKind::Direct
                && pa.via == PathVia::V6
                && pb.via == PathVia::V6
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("两端都应走 IPv6 直连");
    assert_eq!(
        info_of(&a, &id_b).path.lane,
        a.board().v6_lane().unwrap(),
        "直连应该走 IPv6 通道"
    );

    // 与 after_upgrade_nothing_flows_through_the_relay 相同的写法：等中继计数安静，观察 6 秒
    let baseline = settle_relay(&server).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(
        server.relay_forwarded(),
        baseline,
        "IPv6 直连之后中继上不该再有这条连接的包"
    );
}

/// 等两端都升级到直连，返回两端各自的路径状态。
async fn wait_both_direct(
    a: &Manager,
    id_a: &str,
    b: &Manager,
    id_b: &str,
) -> (PathState, PathState) {
    tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let (pa, pb) = (info_of(a, id_b).path, info_of(b, id_a).path);
            if pa.kind == PathKind::Direct && pb.kind == PathKind::Direct {
                return (pa, pb);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("两端都应升级到直连")
}

/// 某个对端这一对节点的中继地址（会合服务器 `/P` 下发的端口 + 中继的 IP）。
fn relay_addr_of(manager: &Manager, peer_id: &str, server: &TestServer) -> Option<SocketAddr> {
    manager
        .members()
        .into_iter()
        .find(|m| m.id == peer_id)?
        .relay_port
        .map(|port| SocketAddr::new(server.relay_ports[0].ip(), port))
}

/// 等两个节点互相建好链路（谁拨号都一样）。
async fn wait_both(a: &Manager, id_a: &str, b: &Manager, id_b: &str) {
    tokio::time::timeout(Duration::from_secs(30), async {
        tokio::try_join!(a.wait_link(id_b), b.wait_link(id_a))
    })
    .await
    .expect("两端应当建好链路")
    .expect("两端的链路都建好了");
}

/// 等两个节点都升级到直连（谁先切都一样）。
async fn wait_direct(a: &Manager, id_b: &str, b: &Manager, id_a: &str) {
    tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            let both_direct = info_of(a, id_b).path.kind == PathKind::Direct
                && info_of(b, id_a).path.kind == PathKind::Direct;
            if both_direct {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("两端都应升级到直连");
}

/// 一条**直连**链路断开之后，它在交换板上留下的「中继地址 → 直连地址」改道必须一起撤掉。
///
/// 中继端口是会合服务器按边分配、对端注销后就收回的：下一个加入的设备很可能拿到
/// 刚刚被收回的那个端口。旧链路的改道要是不撤，发往这个中继地址的包会被原样转给
/// 早已不在的旧对端 —— 新链路连 QUIC 握手都完不成，而 `/L` 报到走的是另一条发送路径，
/// 中继照常「凑齐两端」，日志里看不出任何异常。
///
/// 2026-11-24 真机：HOME 的直连断开后，它用过的中继端口 7001 被收回、转给了小米那条边，
/// MINI 与小米此后一直「未连接」。
#[tokio::test]
async fn relay_port_recycled_by_a_dropped_direct_link_still_works() {
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 3).await;
    let a = Manager::start(cfg(&devices[0], &server)).await.unwrap();
    let b = Manager::start(cfg(&devices[1], &server)).await.unwrap();
    let (id_a, id_b, id_c) = (
        devices[0].device_id.clone(),
        devices[1].device_id.clone(),
        devices[2].device_id.clone(),
    );

    // 甲 ↔ 乙：经中继建连，升级到直连
    wait_both(&a, &id_a, &b, &id_b).await;
    wait_direct(&a, &id_b, &b, &id_a).await;

    let relay_ab = relay_addr_of(&a, &id_b, &server).expect("甲–乙之间有中继端口");

    // 乙下线：连接关闭，甲这边的链路跟着断开
    b.shutdown().await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let still_up = a
                .links()
                .iter()
                .any(|l| l.peer_id == id_b && l.state == LinkState::Connected);
            if !still_up {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("乙下线后甲这边的链路应当断开");

    // **还要等会合服务器把乙从房间里移除，并把甲–乙那条边占的中继端口收回来**。
    //
    // 中继端口是按边着色分配的，而且**粘性**：分给一条边之后成员进出都不改它；
    // 只有这条边的两端不再都活跃时，服务器下一次 tick 才会把它收回。
    // 「链路断开」（本地事件）与「服务器处理 `/U4` 注销」（要等一个 UDP 报文）
    // 是两件事、并行发生：资源紧张时两者会被拉开。端口还没收回时，
    // 甲–丙那条边就分不到甲–乙刚用过的那个端口 —— 前提不成立，测不到「端口回收」。
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let directory = server.directory().lock().await;
            let members = directory.member_count(&devices[0].room_id);
            let ports = directory.pair_port_count(&devices[0].room_id);
            drop(directory);
            if members == 1 && ports == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("会合服务器应当把乙从房间里移除，并收回甲–乙那条边的中继端口");

    // 发往旧中继地址的包不能再被转给乙的直连地址
    assert_eq!(
        a.board().hop_for(relay_ab),
        (0, relay_ab),
        "链路断了，交换板上却还留着它的改道"
    );

    // 丙上线。乙注销时把它占的中继端口还了回去，房间成员序列变成 [甲, 丙]，
    // 甲–丙这条边按边着色拿到的正是甲–乙刚用过的那个端口。
    let c = Manager::start(cfg(&devices[2], &server)).await.unwrap();
    let relay_ac = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(addr) = relay_addr_of(&a, &id_c, &server) {
                break addr;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("甲应当看到丙");
    assert_eq!(
        relay_ac, relay_ab,
        "前提：甲–丙这条边拿到了甲–乙用过的中继端口（没造出「端口收回再分配」的现场）"
    );
    // 甲–丙建链要经中继建连、再升级到直连，整套流程比建一条普通链路慢。
    // 全 workspace 并行跑时 CPU 紧张，给足时间（单跑时 ~8 秒就够了）。
    tokio::time::timeout(Duration::from_secs(120), async {
        tokio::try_join!(a.wait_link(&id_c), c.wait_link(&id_a))
    })
    .await
    .expect("旧链路的残留改道把发往这个中继端口的包劫走了：甲–丙建不起链路")
    .expect("甲–丙两端的链路都建好了");

    a.shutdown().await;
    c.shutdown().await;
}

/// 对端重连之后，新链路仍然能升级到直连。
///
/// 中继端口是**按边粘住**的：对端重连时拿到的还是同一个中继端口，也就是同一个别名。
/// 旧链路留在交换板上的改道如果不撤（或者撤晚了），新链路发往这个中继地址的包
/// 就被劫走 —— 表现是「重连上了但建不起链路 / 永远走中继」。
#[tokio::test]
async fn reconnect_after_direct_keeps_working() {
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;
    let (id_a, id_b) = (devices[0].device_id.clone(), devices[1].device_id.clone());
    let a = Manager::start(cfg(&devices[0], &server)).await.unwrap();

    // 第一条链路：经中继建连后升级到直连
    let mut b = Manager::start(cfg(&devices[1], &server)).await.unwrap();
    wait_both(&a, &id_a, &b, &id_b).await;
    wait_direct(&a, &id_b, &b, &id_a).await;

    // 乙下线：甲这边的链路跟着断开
    b.shutdown().await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let still_up = a
                .links()
                .iter()
                .any(|l| l.peer_id == id_b && l.state == LinkState::Connected);
            if !still_up {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("乙下线后甲这边的链路应当断开");

    // 乙带着**同一个设备身份**回来：拿到的中继端口与刚才是同一个（别名相同）
    b = Manager::start(cfg(&devices[1], &server)).await.unwrap();
    wait_both(&a, &id_a, &b, &id_b).await;
    wait_direct(&a, &id_b, &b, &id_a).await;

    a.shutdown().await;
    b.shutdown().await;
}

/// 三节点：两两建连，各自独立升级，三个不同的虚拟 IP。
#[tokio::test]
async fn three_nodes_full_mesh() {
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 3).await;
    let mut nodes = Vec::new();
    for device in &devices {
        nodes.push(Manager::start(cfg(device, &server)).await.unwrap());
    }

    tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let ok = nodes.iter().all(|n| {
                n.links()
                    .iter()
                    .filter(|l| l.state == LinkState::Connected)
                    .count()
                    == 2
            });
            if ok {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("三节点应两两建连");

    // 每个节点都能看到另外两个
    let a = &nodes[0];
    let peers: HashSet<String> = a
        .links()
        .iter()
        .filter(|l| l.state == LinkState::Connected)
        .map(|l| l.peer_id.clone())
        .collect();
    assert_eq!(peers.len(), 2, "第一个节点应当看到另外两个节点");
    assert!(peers.contains(&devices[1].device_id) && peers.contains(&devices[2].device_id));

    // 三个节点拿到三个不同的虚拟 IP
    let vips: HashSet<Ipv4Addr> = nodes.iter().filter_map(|n| n.vip()).collect();
    assert_eq!(vips.len(), 3, "三个节点拿到三个不同的虚拟 IP");

    // 各自独立升级：每条链路最后都应该是直连
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let all_direct = nodes.iter().all(|n| {
                n.links()
                    .iter()
                    .filter(|l| l.state == LinkState::Connected)
                    .all(|l| l.path.kind == PathKind::Direct)
            });
            if all_direct {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("三条链路都应各自升级到直连");
}

// ── Mesh 泵：IP 包经 QUIC 数据报在对端之间流动 ─────────────────────────

/// 造一个节点 + 一对内存「网线」。
///
/// 返回 `(链路层, 网卡那一侧, 测试那一侧)`：
/// `tap.send()` 往设备注入包，`tap.recv()` 取设备发出来的包。
async fn node_with_memory_io(
    device: &TestAccount,
    server: &TestServer,
) -> (Arc<Manager>, Arc<MemoryIo>, MemoryTap) {
    let manager = Manager::start(cfg(device, server)).await.unwrap();
    let (io, tap) = MemoryIo::new();
    (manager, io, tap)
}

/// 等到每个节点都有一条连上的链路。
async fn wait_links(nodes: &[&Manager]) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let ok = nodes
                .iter()
                .all(|n| n.links().iter().any(|l| l.state == LinkState::Connected));
            if ok {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("15 秒内应当建好链路");
}

/// 等到虚拟 IP 分配下来。
async fn wait_vip(manager: &Manager) -> Ipv4Addr {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(vip) = manager.vip() {
                break vip;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("15 秒内应当分到虚拟 IP")
}

/// 造一个 IPv4 包：20 字节头 + 载荷。
///
/// 总长度字段填对了（`check_inbound` 要对）；校验和填 0（不查校验和）。
fn ipv4(src: Ipv4Addr, dst: Ipv4Addr, proto: u8, payload: &[u8]) -> Vec<u8> {
    let mut pkt = vec![0u8; 20];
    pkt[0] = 0x45; // 版本 4，头长 5 个 32 位字
    pkt[1] = 0; // DSCP / ECN
    let total = (20 + payload.len()) as u16;
    pkt[2..4].copy_from_slice(&total.to_be_bytes());
    pkt[4..6].copy_from_slice(&0u16.to_be_bytes()); // 标识
    pkt[6..8].copy_from_slice(&0u16.to_be_bytes()); // 分片偏移
    pkt[8] = 64; // TTL
    pkt[9] = proto; // 协议号
    pkt[10..12].copy_from_slice(&0u16.to_be_bytes()); // 校验和（不查）
    pkt[12..16].copy_from_slice(&src.octets());
    pkt[16..20].copy_from_slice(&dst.octets());
    pkt.extend_from_slice(payload);
    pkt
}

/// ICMP 报文：8 字节（类型、代码、校验和、标识、序号）。
///
/// 类型 8 = 回显请求，类型 0 = 回显应答。
fn icmp_echo(kind: u8, id: u16, seq: u16) -> Vec<u8> {
    vec![
        kind,
        0,
        0,
        0,
        (id >> 8) as u8,
        id as u8,
        (seq >> 8) as u8,
        seq as u8,
    ]
}

/// 两个节点之间：IP 包原封不动地流过去（两个方向都试）。
#[tokio::test]
async fn ip_packets_flow_between_two_nodes_over_memory_io() {
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;
    let (a, io_a, tap_a) = node_with_memory_io(&devices[0], &server).await;
    let (b, io_b, tap_b) = node_with_memory_io(&devices[1], &server).await;
    let mesh_a = Mesh::start(a.clone(), io_a);
    let mesh_b = Mesh::start(b.clone(), io_b);
    wait_links(&[a.as_ref(), b.as_ref()]).await;

    // 泵跟上了链路：MTU 算出来了（各链路数据报上限的最小值减去开销）
    tokio::time::timeout(Duration::from_secs(30), async {
        while mesh_a.mtu() == 0 || mesh_b.mtu() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("泵应当在 10 秒内算出 MTU");
    // MTU = 路径数据报上限 − 标记 1 − 余量 20。
    // 环回上 quinn 的路径估计停在 1200（不出网就不会涨）→ 1141；
    // 真实网络（路径 MTU 1500）上会涨到 1302 → 1281。
    // 两条路径都必须 **≤ 1281**（网卡 MTU 的下限是 1280，超过就装不进网卡）。
    assert!(
        mesh_a.mtu() <= 1281,
        "MTU 不能超过 1281（1302 − 标记 1 − 余量 20），实际 {}",
        mesh_a.mtu()
    );

    let (va, vb) = (wait_vip(&a).await, wait_vip(&b).await);

    // A → B：ICMP 回显请求
    let echo_req = ipv4(va, vb, 1, &icmp_echo(8, 1, 1));
    tap_a.send(echo_req.clone()).await;
    let got = tokio::time::timeout(Duration::from_secs(30), tap_b.recv())
        .await
        .expect("B 应当在 30 秒内收到 A 的包");
    assert_eq!(got, echo_req, "B 的虚拟网卡应当原样收到 A 的包");

    // B → A：ICMP 回显应答
    let echo_rep = ipv4(vb, va, 1, &icmp_echo(0, 1, 1));
    tap_b.send(echo_rep.clone()).await;
    let got = tokio::time::timeout(Duration::from_secs(30), tap_a.recv())
        .await
        .expect("A 应当在 30 秒内收到 B 的包");
    assert_eq!(got, echo_rep, "A 的虚拟网卡应当原样收到 B 的包");

    assert!(mesh_a.stats().tx >= 1, "A 应当发出去过包");
    assert!(mesh_b.stats().tx >= 1, "B 应当发出去过包");
    assert!(mesh_a.stats().rx >= 1, "A 应当收进来过包");
    assert!(mesh_b.stats().rx >= 1, "B 应当收进来过包");
}

/// 超过路径 MTU 的包：**丢掉并回一条「需要分片」的 ICMP**（PMTUD）。
///
/// 不回 ICMP 的话就是「PMTU 黑洞」：小包能通、大包凭空消失，
/// 源主机不知道路径 MTU 变了，还按老 MTU 发大包。
#[tokio::test]
async fn oversize_packet_triggers_pmtud_icmp_back_to_the_sender() {
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;
    let (a, io_a, tap_a) = node_with_memory_io(&devices[0], &server).await;
    let (b, io_b, _tap_b) = node_with_memory_io(&devices[1], &server).await;
    let mesh_a = Mesh::start(a.clone(), io_a);
    let _mesh_b = Mesh::start(b.clone(), io_b);
    wait_links(&[a.as_ref(), b.as_ref()]).await;

    // 等 MTU 算出来。
    tokio::time::timeout(Duration::from_secs(30), async {
        while mesh_a.mtu() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("泵应当在 30 秒内算出 MTU");
    let mtu = mesh_a.mtu();

    let (va, vb) = (wait_vip(&a).await, wait_vip(&b).await);

    // 一个比 MTU 大的包（UDP，载荷补到超过 MTU）。
    let payload = vec![0u8; mtu + 100 - 20];
    let big = ipv4(va, vb, 17, &payload);
    assert!(big.len() > mtu, "这个包必须超过 MTU");
    tap_a.send(big).await;

    // A 的虚拟网卡应当收到一条 ICMP「需要分片」。
    let icmp = tokio::time::timeout(Duration::from_secs(30), tap_a.recv())
        .await
        .expect("A 应当在 30 秒内收到「需要分片」的 ICMP");
    assert!(icmp.len() >= 28, "ICMP 报文太短：{} 字节", icmp.len());
    assert_eq!(icmp[0] >> 4, 4, "外层必须是 IPv4");
    assert_eq!(icmp[9], 1, "协议号必须是 ICMP");
    assert_eq!(icmp[20], 3, "ICMP 类型要是「目的不可达」");
    assert_eq!(icmp[21], 4, "ICMP 码要是「需要分片」");
    // 下一跳 MTU = 路径 MTU。
    assert_eq!(
        u16::from_be_bytes([icmp[26], icmp[27]]) as usize,
        mtu,
        "下一跳 MTU 要等于路径 MTU"
    );
    // 目的地址是本机虚拟 IP（这条 ICMP 是给本机协议栈的）。
    assert_eq!(&icmp[16..20], &va.octets());
    // 校验和要对（内核会验 ICMP 校验和，不对就丢）。
    assert_eq!(
        meshlink_core::mesh::ip::checksum(&icmp[20..]),
        0,
        "ICMP 校验和不对"
    );
    assert_eq!(
        meshlink_core::mesh::ip::checksum(&icmp[..20]),
        0,
        "IP 头校验和不对"
    );

    assert!(mesh_a.dropped_oversize() >= 1, "应当记一次超 MTU 丢弃");
    assert!(mesh_a.pmtud_sent() >= 1, "应当记一次 PMTUD");
}

/// **测速**：两个节点之间能测出吞吐（测速流走的是同一条 QUIC 连接）。
#[tokio::test]
async fn speed_test_measures_throughput_between_two_nodes() {
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;
    let (a, io_a, _tap_a) = node_with_memory_io(&devices[0], &server).await;
    let (b, io_b, _tap_b) = node_with_memory_io(&devices[1], &server).await;
    let _mesh_a = Mesh::start(a.clone(), io_a);
    let _mesh_b = Mesh::start(b.clone(), io_b);
    wait_links(&[a.as_ref(), b.as_ref()]).await;

    let id_a = devices[0].device_id.clone();
    let id_b = devices[1].device_id.clone();

    // 对端起「接流」那一半（测速流就是它接的）。
    let link_b = b.wait_link(&id_a).await.unwrap();
    let policy =
        meshlink_core::tunnel::shared_policy(meshlink_core::tunnel::TargetPolicy::LoopbackOnly);
    tokio::spawn(async move {
        let _ = meshlink_core::tunnel::accept_tunnel(link_b.conn.clone(), policy, None).await;
    });

    // 本端发起测速：发 1 MiB，看回执。
    let link_a = a.wait_link(&id_b).await.unwrap();
    let result = meshlink_core::probe::run(&link_a.conn, 1024 * 1024)
        .await
        .expect("测速要成功");
    assert_eq!(result.bytes, 1024 * 1024, "字节数要对");
    assert!(result.elapsed.as_millis() > 0, "耗时不能是 0");
    assert!(result.mbps() > 0.0, "吞吐要大于 0");
}

/// 源地址不是自己虚拟 IP 的包：对端必须丢掉，不能进虚拟网卡。
#[tokio::test]
async fn spoofed_source_is_dropped_at_receiver() {
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;
    let (a, io_a, tap_a) = node_with_memory_io(&devices[0], &server).await;
    let (b, io_b, tap_b) = node_with_memory_io(&devices[1], &server).await;
    let _mesh_a = Mesh::start(a.clone(), io_a);
    let mesh_b = Mesh::start(b.clone(), io_b);
    wait_links(&[a.as_ref(), b.as_ref()]).await;

    let va = wait_vip(&a).await;
    let vb = wait_vip(&b).await;

    // 源地址是 100.66.0.77，不是 A 自己的虚拟 IP
    let spoofed = ipv4(Ipv4Addr::new(100, 66, 0, 77), vb, 1, &icmp_echo(8, 2, 2));
    tap_a.send(spoofed).await;

    // 等对端处理完（而不是死等固定时间）
    tokio::time::timeout(Duration::from_secs(30), async {
        while mesh_b.stats().dropped_spoof == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("对端应当记一次防欺骗丢弃");

    assert!(
        tap_b.try_recv().is_none(),
        "伪造来源（{va} 之外的地址）的包不能进 B 的虚拟网卡"
    );
    assert!(mesh_b.stats().dropped_spoof >= 1);
}

// ------------------------------------------------------------------ //
// IPv6 先行阶段的回归守卫
// ------------------------------------------------------------------ //

/// 对端没有 IPv6 候选 → 不该多等，直接走 IPv4。
///
/// 「有 IPv6 通道、但对端没有 IPv6 候选」是最常见的情况（大多数设备没有公网 IPv6）。
/// 这种时候不能多等、不能改方案。
#[tokio::test]
async fn peer_without_ipv6_candidates_falls_back_to_ipv4() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("meshlink_core=info"))
        .with_test_writer()
        .try_init();
    let Some(_guard) = ipv6_loopback() else {
        eprintln!("环境不支持 IPv6 回环，跳过");
        return;
    };
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;
    let a = Manager::start(cfg_v6(&devices[0], &server)).await.unwrap();
    let b = Manager::start(cfg(&devices[1], &server)).await.unwrap();
    let (id_a, id_b) = (devices[0].device_id.clone(), devices[1].device_id.clone());

    wait_both(&a, &id_a, &b, &id_b).await;
    let (pa, pb) = wait_both_direct(&a, &id_a, &b, &id_b).await;
    assert_eq!(
        (pa.via, pb.via),
        (PathVia::V4, PathVia::V4),
        "对端没有 IPv6 候选 → 走 IPv4"
    );
}

/// 单边可达的 IPv6 命中要作废，IPv4 直连照常。
///
/// **这里造的是真的单边命中**：
///
/// * 甲报 `[::1]:<甲的 IPv6 通道端口>` —— 乙探得到它；
/// * 乙报 `[::1]:7` —— **端口 7 上没人监听**，甲探过去打不通。
///
/// 于是：乙收到了甲的探测（来源 `::1` 在乙已知的对端 IP 集合里）→ 乙回应 →
/// 乙「自己的探测拿到了回应」；但甲的探测打不通，乙**收不到甲的探测**。
/// 这就是单向可达：**两端如果各自按「自己的探测有回应」就切，会选到不同的路**
/// （一方切 IPv6、另一方切 IPv4）→ 方向不对称 → 两边验证都超时 → 直连彻底坏掉。
///
/// 所以命中必须是**双向**的：既收到了对端的探测，自己的探测也拿到了回应，
/// 而且两者来自同一个地址。
#[tokio::test]
async fn one_sided_ipv6_hit_is_discarded_and_ipv4_still_works() {
    let Some(_guard) = ipv6_loopback() else {
        eprintln!("环境不支持 IPv6 回环，跳过");
        return;
    };
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;
    let a = Manager::start(cfg_v6(&devices[0], &server)).await.unwrap();
    let mut cfg_b = cfg_v6(&devices[1], &server);
    // 报一个「IP 一样、端口是黑洞」的候选：
    // 乙探得到甲（IP 对得上），甲探乙打不通（端口没人监听）。
    cfg_b.v6_override = Some(V6Override::Endpoints(vec!["[::1]:7".parse().unwrap()]));
    let b = Manager::start(cfg_b).await.unwrap();
    let (id_a, id_b) = (devices[0].device_id.clone(), devices[1].device_id.clone());

    wait_both(&a, &id_a, &b, &id_b).await;
    let (pa, pb) = wait_both_direct(&a, &id_a, &b, &id_b).await;
    assert_eq!(
        (pa.via, pb.via),
        (PathVia::V4, PathVia::V4),
        "单边可达的 IPv6 命中要作废（两端会选到不同的地址族），IPv4 直连照常"
    );
}

/// 急着协商的对端（这里用一个「报了 IPv6 端点但没有 IPv6 通道」的节点模拟旧客户端）
/// 不能被互探阶段拖死。
///
/// 它会在我们还没准备好打洞状态机的时候就把协商消息发过来 ——
/// 这些消息必须缓存下来回放，丢了对端协商超时，连 IPv4 直连也建不起来。
#[tokio::test]
async fn hello_from_eager_peer_survives_the_ipv6_phase() {
    let Some(_guard) = ipv6_loopback() else {
        eprintln!("环境不支持 IPv6 回环，跳过");
        return;
    };
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;
    let a = Manager::start(cfg_v6(&devices[0], &server)).await.unwrap();
    let mut cfg_b = cfg(&devices[1], &server);
    // 报一个 IPv6 端点，但**没有 IPv6 通道** —— 模拟旧客户端
    cfg_b.v6_override = Some(V6Override::Endpoints(vec!["[2001:db8::1]:7"
        .parse()
        .unwrap()]));
    let b = Manager::start(cfg_b).await.unwrap();
    let (id_a, id_b) = (devices[0].device_id.clone(), devices[1].device_id.clone());

    wait_both(&a, &id_a, &b, &id_b).await;
    let (pa, pb) = wait_both_direct(&a, &id_a, &b, &id_b).await;
    assert_eq!(
        (pa.via, pb.via),
        (PathVia::V4, PathVia::V4),
        "急着协商的对端不能被拖死"
    );
}

/// **串流远程桌面**：两个节点之间能跑完一整个会话
/// （Hello → HelloAck → 若干视频帧 → End）。
///
/// 这是串流协议的**端到端**验证：帧走的是那条 QUIC 连接
/// （中继 ↔ 直连换路对会话透明）。
#[tokio::test]
async fn 串流会话能在两个节点之间跑完() {
    use meshlink_core::desktop::frame::{
        decode_video, encode_video, read_frame, write_frame, Frame, FrameType,
    };
    use meshlink_core::desktop::negotiate::Hello;

    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;
    let (a, io_a, _tap_a) = node_with_memory_io(&devices[0], &server).await;
    let (b, io_b, _tap_b) = node_with_memory_io(&devices[1], &server).await;
    let _mesh_a = Mesh::start(a.clone(), io_a);
    let _mesh_b = Mesh::start(b.clone(), io_b);
    wait_links(&[a.as_ref(), b.as_ref()]).await;

    let id_a = devices[0].device_id.clone();
    let id_b = devices[1].device_id.clone();

    // 被控端（B）：接住 `0x04` 流，扮演「桌面端宿主」。
    //
    // **流是主控端开的**（A 开、B 接）—— 与真实实现一致。
    let link_b = b.wait_link(&id_a).await.unwrap();
    let host = tokio::spawn(async move {
        let (mut send, mut recv) = link_b.conn.accept_bi().await.unwrap();
        // **先读流类型标记**（真实实现里是 `accept_tunnel` 消费的）。
        let mut tag = [0u8; 1];
        recv.read_exact(&mut tag).await.unwrap();
        assert_eq!(tag[0], meshlink_core::stream::TAG_DESKTOP);
        // 读 Hello。
        let hello = read_frame(&mut recv).await.unwrap();
        assert_eq!(hello.kind, FrameType::Hello);
        // 回 HelloAck。
        let ack = meshlink_core::desktop::negotiate::HelloAck {
            codec: "h264".into(),
            w: 1920,
            h: 1080,
            fps: 30,
            encoder: "openh264".into(),
            monitors: vec![],
            ..Default::default()
        };
        write_frame(
            &mut send,
            &Frame {
                kind: FrameType::HelloAck,
                payload: serde_json::to_vec(&ack).unwrap(),
            },
        )
        .await
        .unwrap();
        // 发三帧（第一帧是关键帧）。
        for index in 0..3u8 {
            let payload = encode_video(&meshlink_core::desktop::frame::VideoPayload {
                seq: 0,
                pts_us: u64::from(index) * 33_000,
                keyframe: index == 0,
                data: vec![index; 16],
            });
            write_frame(
                &mut send,
                &Frame {
                    kind: FrameType::Video,
                    payload,
                },
            )
            .await
            .unwrap();
        }
        // 收尾。
        write_frame(
            &mut send,
            &Frame {
                kind: FrameType::End,
                payload: serde_json::json!({ "reason": "done" })
                    .to_string()
                    .into_bytes(),
            },
        )
        .await
        .unwrap();
    });

    // 主控端（A）：开流 → 握手 → 收帧 → 收 End。
    let link_a = a.wait_link(&id_b).await.unwrap();
    let (mut send, mut recv) = link_a.conn.open_bi().await.unwrap();
    send.write_all(&[meshlink_core::stream::TAG_DESKTOP])
        .await
        .unwrap();
    let hello = Hello {
        ver: 1,
        codec: "h264".into(),
        max_w: 1920,
        max_h: 1080,
        max_fps: 30,
        bitrate_kbps: 4000,
        monitor: None,
        controls: true,
        ..Default::default()
    };
    write_frame(
        &mut send,
        &Frame {
            kind: FrameType::Hello,
            payload: serde_json::to_vec(&hello).unwrap(),
        },
    )
    .await
    .unwrap();

    // HelloAck。
    let ack_frame = read_frame(&mut recv).await.unwrap();
    assert_eq!(ack_frame.kind, FrameType::HelloAck);
    let ack: meshlink_core::desktop::negotiate::HelloAck =
        serde_json::from_slice(&ack_frame.payload).unwrap();
    assert_eq!((ack.w, ack.h, ack.fps), (1920, 1080, 30));

    // 三帧。
    for index in 0..3u8 {
        let frame = read_frame(&mut recv).await.unwrap();
        assert_eq!(frame.kind, FrameType::Video);
        let video = decode_video(&frame.payload).unwrap();
        assert_eq!(video.pts_us, u64::from(index) * 33_000);
        assert_eq!(video.keyframe, index == 0);
        assert_eq!(video.data, vec![index; 16]);
    }

    // End。
    let end = read_frame(&mut recv).await.unwrap();
    assert_eq!(end.kind, FrameType::End);
    host.await.unwrap();
}

/// **对端不支持串流时**（没有接 `0x04` 的消费者）：主控端开流不会把连接搞坏。
///
/// 旧版本对端收到 `0x04` 会丢掉那条流（`warn + stop`）—— 连接要还能用。
#[tokio::test]
async fn 对端不认识串流流时连接照旧能用() {
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;
    let (a, io_a, _tap_a) = node_with_memory_io(&devices[0], &server).await;
    let (b, io_b, _tap_b) = node_with_memory_io(&devices[1], &server).await;
    let _mesh_a = Mesh::start(a.clone(), io_a);
    let _mesh_b = Mesh::start(b.clone(), io_b);
    wait_links(&[a.as_ref(), b.as_ref()]).await;

    let id_a = devices[0].device_id.clone();
    let id_b = devices[1].device_id.clone();

    // 对端只接隧道流（不认识 `0x04`）—— 它会把那条流丢掉。
    let link_b = b.wait_link(&id_a).await.unwrap();
    let policy =
        meshlink_core::tunnel::shared_policy(meshlink_core::tunnel::TargetPolicy::LoopbackOnly);
    tokio::spawn(async move {
        let _ = meshlink_core::tunnel::accept_tunnel(link_b.conn.clone(), policy, None).await;
    });

    // 主控端开一条 `0x04` 流并写点什么。
    use meshlink_core::desktop::frame::{write_frame, Frame, FrameType};
    let link_a = a.wait_link(&id_b).await.unwrap();
    let (mut send, mut recv) = link_a.conn.open_bi().await.unwrap();
    send.write_all(&[meshlink_core::stream::TAG_DESKTOP])
        .await
        .unwrap();
    write_frame(
        &mut send,
        &Frame {
            kind: FrameType::Hello,
            payload: b"{}".to_vec(),
        },
    )
    .await
    .unwrap();

    // 对端把它丢掉 → 读会结束（流被 stop 了）。
    let _ = recv.read_to_end(64 * 1024).await;

    // **连接还活着**：测速照样能跑。
    let result = meshlink_core::probe::run(&link_a.conn, 64 * 1024)
        .await
        .expect("连接没被搞坏，测速要成功");
    assert_eq!(result.bytes, 64 * 1024);
}
/// **强制留在中继**时，链路要扛得住 bulk 流量（串流远程桌面的真实负载）。
///
/// **为什么必须单独钉在中继上测**：直连路径在回环里秒通，看不出中继数据面的毛病；
/// 真机（跨公网）打不通洞时链路**只能**走中继 —— 那里要是传不动大流量，
/// 表现就是「握手正常（Hello / HelloAck 都是小包），一上视频帧就一帧都收不到」，
/// 而心跳还在按 2 秒的节奏发（所以看不出是链路断了）。
///
/// `upgrade: false` ⇒ 不开升级控制流 ⇒ 链路保持当前路径（中继），见
/// `Manager::start` 里「已关闭后台升级，连接保持当前路径」那一支。
#[tokio::test]
async fn 留在中继时也能扛住bulk流量() {
    let server = TestServer::start().await.unwrap();
    let devices = devices(&server, 2).await;

    // 钉在中继上：关掉后台升级。
    let mut cfg_a = cfg(&devices[0], &server);
    cfg_a.upgrade = false;
    let mut cfg_b = cfg(&devices[1], &server);
    cfg_b.upgrade = false;

    let a = Manager::start(cfg_a).await.unwrap();
    let b = Manager::start(cfg_b).await.unwrap();
    let (id_a, id_b) = (devices[0].device_id.clone(), devices[1].device_id.clone());

    let _ = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(a.wait_link(&id_b), b.wait_link(&id_a))
    })
    .await
    .expect("30 秒内两端应当建好链路");

    assert_eq!(
        info_of(&a, &id_b).path.kind,
        PathKind::Relay,
        "应当留在中继上"
    );
    assert_eq!(
        info_of(&b, &id_a).path.kind,
        PathKind::Relay,
        "应当留在中继上"
    );

    // 对端起「接流」那一半（测速流就是它接的）。
    let link_b = b.wait_link(&id_a).await.unwrap();
    let policy =
        meshlink_core::tunnel::shared_policy(meshlink_core::tunnel::TargetPolicy::LoopbackOnly);
    tokio::spawn(async move {
        let _ = meshlink_core::tunnel::accept_tunnel(link_b.conn.clone(), policy, None).await;
    });

    // 发 4 MiB —— 远大于单个 UDP 数据报，
    // 够暴露「中继按包转发时截断大包」「回程被丢」这类只在大流量下才现形的问题。
    let link_a = a.wait_link(&id_b).await.unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(60),
        meshlink_core::probe::run(&link_a.conn, 4 * 1024 * 1024),
    )
    .await
    .expect("bulk 流量不该超时")
    .expect("测速要成功");
    assert_eq!(result.bytes, 4 * 1024 * 1024, "字节数要对");
}
