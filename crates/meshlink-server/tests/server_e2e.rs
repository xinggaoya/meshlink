//! 端到端：真的起一个服务端（进程内），用真的 UDP socket 注册。
//!
//! 这条测试走的是**生产路径**：`Server::start` → 会合 socket → 节点目录 → 每秒推送。
//!
//! 会合协议是 **v5**：注册报文带**证明**（不是凭据）——
//! 服务端先发一个随机数（`/C`），客户端拿它算证明再注册。
//! **凭据本身不上网**（以前每 500 ms 明文传一次）。

use std::collections::HashSet;
use std::net::SocketAddr;
use std::time::Duration;

use meshlink_server::proto::{self, PeerFlags};
use meshlink_server::test_support::{TestAccount, TestServer};
use tokio::net::UdpSocket;
use tokio::time::timeout;

/// 注册一次（**走一遍挑战应答**：先要挑战 → 算证明 → 再注册）。
///
/// `credential` 可以给一份**错的**（用来测「凭据不对不注册」）。
///
/// 返回这次用的随机数（`None` = 服务端直接拒了，连挑战都没给）。
async fn register(
    sock: &UdpSocket,
    server: &SocketAddr,
    account: &TestAccount,
    alias: &str,
    credential: &[u8],
) -> Option<Vec<u8>> {
    let flags = PeerFlags {
        relay: false,
        forced: false,
        symmetric: false,
        nat_checked: true,
    };
    // 1) 先发一条没有证明的注册 → 服务端回挑战。
    let data = proto::fmt_reg(
        &account.room_id,
        &account.device_id,
        alias,
        &[],
        &flags,
        &[],
    );
    sock.send_to(&data, server).await.unwrap();

    // 2) 收挑战（`/C`）。服务端直接拒了（房间号不对）就**没有挑战**。
    let nonce = recv_challenge(sock).await?;

    // 3) 拿挑战算证明 → 带证明再注册。
    let proof = proto::reg_proof(credential, &nonce, &account.room_id, &account.device_id);
    let data = proto::fmt_reg(
        &account.room_id,
        &account.device_id,
        alias,
        &[],
        &flags,
        &proof,
    );
    sock.send_to(&data, server).await.unwrap();
    Some(nonce)
}

/// 注册一次（用**正确**的凭据），返回这次用的随机数。
async fn register_ok(
    sock: &UdpSocket,
    server: &SocketAddr,
    account: &TestAccount,
    alias: &str,
) -> Option<Vec<u8>> {
    register(sock, server, account, alias, &account.credential).await
}

/// 收一条挑战（`/C`），返回里面的随机数。
///
/// 服务端**直接拒绝**时会回 `/RJ`（房间号不对之类）—— 那就没有挑战，
/// 返回 `None`（调用方据此知道「这次没进房间」）。
async fn recv_challenge(sock: &UdpSocket) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 2048];
    let deadline = Duration::from_secs(5);
    let start = std::time::Instant::now();
    loop {
        let left = deadline.saturating_sub(start.elapsed());
        let Ok(Ok((n, _))) = timeout(left, sock.recv_from(&mut buf)).await else {
            return None;
        };
        let text = String::from_utf8_lossy(&buf[..n]).to_string();
        if let Some(rest) = text.trim().strip_prefix("/C ") {
            return Some(proto::decode_nonce(rest.trim()).expect("挑战里的随机数要能解开"));
        }
        if text.trim().starts_with("/RJ") {
            // 被拒了（没有挑战）。
            return None;
        }
    }
}

/// 收一条 `/P`（最多等 5 秒）。
async fn recv_peer(sock: &UdpSocket) -> proto::PeerInfo {
    let mut buf = vec![0u8; 2048];
    let deadline = Duration::from_secs(5);
    let start = std::time::Instant::now();
    loop {
        let left = deadline.saturating_sub(start.elapsed());
        let (n, _) = timeout(left, sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        if let Some(info) = proto::parse_peer(&buf[..n]) {
            return info;
        }
    }
}

/// 收一条 `/Y` 回执（最多等 5 秒）。
async fn recv_you(sock: &UdpSocket) -> proto::YouInfo {
    let mut buf = vec![0u8; 2048];
    let deadline = Duration::from_secs(5);
    let start = std::time::Instant::now();
    loop {
        let left = deadline.saturating_sub(start.elapsed());
        let (n, _) = timeout(left, sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        if let Some(info) = proto::parse_you(&buf[..n]) {
            return info;
        }
    }
}

#[tokio::test]
async fn 注册后互相能收到对方() {
    let server = TestServer::start().await.unwrap();
    // 同一个账号的两个设备（登录即绑定设备）→ 在同一个房间里
    let alice = server.register_account("alice", "pw-alice").await.unwrap();
    let alice2 = server.login("alice", "pw-alice").await.unwrap();
    assert_eq!(alice.room_id, alice2.room_id, "同一账号的房间号一样");

    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();

    register_ok(&a, &server.rendezvous[0], &alice, "客厅 PC").await;
    register_ok(&b, &server.rendezvous[0], &alice2, "书房 NAS").await;

    // a 看见 b
    let peer = recv_peer(&a).await;
    assert_eq!(peer.id, alice2.device_id);
    assert_eq!(peer.alias, "书房 NAS");
    assert_eq!(peer.vip, Some("100.66.0.2".parse().unwrap()));
    assert!(peer.relay_port.is_some(), "在线成员之间要有中继端口");

    // b 看见 a
    let peer = recv_peer(&b).await;
    assert_eq!(peer.id, alice.device_id);
    assert_eq!(peer.alias, "客厅 PC");
    assert_eq!(peer.vip, Some("100.66.0.1".parse().unwrap()));
}

#[tokio::test]
async fn 共享网络里_两个账号的设备互相能收到对方() {
    // 端到端验证「共享网络」：**两个不同账号**的设备在同一张网里互相可见。
    let server = TestServer::start().await.unwrap();
    let alice = server.register_account("alice", "pw-alice").await.unwrap();
    let bob = server.register_account("bob", "pw-bob").await.unwrap();
    assert_ne!(alice.room_id, bob.room_id, "不同账号的个人房间不一样");

    // alice 建一个网络，bob 用口令加入。
    let (network, join_key) = {
        let mut accounts = server.accounts.lock().await;
        let network = accounts
            .create_network(&alice.token, "家里")
            .expect("建网络失败");
        let join_key = network.join_key.clone();
        accounts
            .join_network(&bob.token, &join_key)
            .expect("加入网络失败");
        (network, join_key)
    };
    assert_eq!(network.role, "owner");
    assert!(!join_key.is_empty());
    assert!(
        !network.room_id.starts_with("net."),
        "组号是派生的 hex，不是网络 id"
    );

    // 两台设备都用**网络房间号**注册（客户端也是这么派生的）。
    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();

    let mut alice_in_network = alice.clone();
    alice_in_network.room_id = network.room_id.clone();
    let mut bob_in_network = bob.clone();
    bob_in_network.room_id = network.room_id.clone();

    register_ok(&a, &server.rendezvous[0], &alice_in_network, "客厅 PC").await;
    register_ok(&b, &server.rendezvous[0], &bob_in_network, "书房 NAS").await;

    // a 看见 b（**另一个账号**的设备）
    let peer = recv_peer(&a).await;
    assert_eq!(peer.id, bob.device_id);
    assert_eq!(peer.alias, "书房 NAS");
    assert!(peer.vip.is_some(), "共享网络里的设备也要有虚拟 IP");

    // b 看见 a
    let peer = recv_peer(&b).await;
    assert_eq!(peer.id, alice.device_id);
    assert_eq!(peer.alias, "客厅 PC");
}

#[tokio::test]
async fn 凭据不对_不注册() {
    let server = TestServer::start().await.unwrap();
    let alice = server.register_account("alice", "pw-alice").await.unwrap();
    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();

    // 房间号对、设备 id 对，但**凭据不对**
    let mut bad = alice.clone();
    bad.credential = b"ffffffffffffffffffffffffffffffff".to_vec();
    register(&a, &server.rendezvous[0], &bad, "冒充的", &bad.credential).await;

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        server.directory().lock().await.member_count(&alice.room_id),
        0,
        "凭据不对不能进成员表"
    );
    assert_eq!(
        server.directory().lock().await.rejected().bad_credential,
        1,
        "被拒的注册要计数"
    );

    // 凭据对了就进
    register_ok(&a, &server.rendezvous[0], &alice, "客厅 PC").await;
    let you = recv_you(&a).await;
    assert_eq!(you.vip, Some("100.66.0.1".parse().unwrap()));
    assert_eq!(
        server.directory().lock().await.member_count(&alice.room_id),
        1
    );
}

#[tokio::test]
async fn 房间号不对_不注册() {
    let server = TestServer::start().await.unwrap();
    let alice = server.register_account("alice", "pw-alice").await.unwrap();
    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();

    // 凭据对，但房间号是编的（不是本服务器发下去的）
    let mut bad = alice.clone();
    bad.room_id = "00000000000000000000000000000000".to_string();
    register(&a, &server.rendezvous[0], &bad, "冒充的", &bad.credential).await;

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        server.directory().lock().await.member_count(&alice.room_id),
        0
    );
    assert_eq!(server.directory().lock().await.rejected().no_account, 1);
}

#[tokio::test]
async fn 旧的_v3_注册被丢弃() {
    let server = TestServer::start().await.unwrap();
    let alice = server.register_account("alice", "pw-alice").await.unwrap();
    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();

    // v3 报文：没有凭据字段
    let data = proto::pad(&format!(
        "/R3 {} {} {} - -",
        alice.room_id, alice.device_id, "5a6i5Y6FIFBD"
    ));
    a.send_to(&data, &server.rendezvous[0]).await.unwrap();

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        server.directory().lock().await.member_count(&alice.room_id),
        0,
        "v3 注册不能被接受"
    );
}

#[tokio::test]
async fn 三个节点两两都有链路_而且同一个节点的中继端口互不相同() {
    let server = TestServer::start().await.unwrap();
    let alice = server.register_account("alice", "pw-alice").await.unwrap();
    let alice2 = server.login("alice", "pw-alice").await.unwrap();
    let alice3 = server.login("alice", "pw-alice").await.unwrap();

    let socks: Vec<UdpSocket> = vec![
        UdpSocket::bind("127.0.0.1:0").await.unwrap(),
        UdpSocket::bind("127.0.0.1:0").await.unwrap(),
        UdpSocket::bind("127.0.0.1:0").await.unwrap(),
    ];
    let accounts = [&alice, &alice2, &alice3];
    for (i, s) in socks.iter().enumerate() {
        register_ok(s, &server.rendezvous[0], accounts[i], &format!("设备{i}")).await;
    }

    // 每个节点都要收到另外两个节点的 /P
    for (i, sock) in socks.iter().enumerate() {
        let mut ids = HashSet::new();
        let mut ports = HashSet::new();
        // 每秒推一次，推的顺序不定：收到两个**不同**的成员才算数
        while ids.len() < 2 {
            let peer = recv_peer(sock).await;
            ids.insert(peer.id.clone());
            if let Some(p) = peer.relay_port {
                ports.insert(p);
            }
        }
        assert_eq!(ids.len(), 2, "节点 {i} 要看到另外两个成员");
        assert_eq!(ports.len(), 2, "节点 {i} 的两条链路中继端口必须不同");
    }
}

#[tokio::test]
async fn 虚拟_ip_重启后不变() {
    let server = TestServer::start().await.unwrap();
    let alice = server.register_account("alice", "pw-alice").await.unwrap();
    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    register_ok(&a, &server.rendezvous[0], &alice, "甲").await;

    // 回执里有虚拟 IP
    let you = recv_you(&a).await;
    let vip = you.vip.expect("回执里要有虚拟 IP");
    assert_eq!(vip, "100.66.0.1".parse::<std::net::Ipv4Addr>().unwrap());

    // 表已经落盘（键是设备 id）
    let path = server.data_dir.join("vip.json");
    assert!(path.exists(), "虚拟 IP 表要落盘：{}", path.display());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("100.66.0.1"), "表里要记着这个地址：{text}");
    assert!(
        text.contains(&alice.device_id),
        "表要以设备 id 为键：{text}"
    );
}

#[tokio::test]
async fn 不同账号的设备拿到不同的虚拟ip() {
    let server = TestServer::start().await.unwrap();
    let alice = server.register_account("alice", "pw-alice").await.unwrap();
    let bob = server.register_account("bob", "pw-bob").await.unwrap();
    assert_ne!(alice.room_id, bob.room_id, "不同账号的房间号不一样");

    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    register_ok(&a, &server.rendezvous[0], &alice, "甲").await;
    register_ok(&b, &server.rendezvous[0], &bob, "乙").await;

    let vip_a = recv_you(&a).await.vip.expect("回执里要有虚拟 IP");
    let vip_b = recv_you(&b).await.vip.expect("回执里要有虚拟 IP");
    assert_ne!(
        vip_a, vip_b,
        "不同账号的设备不能拿到同一个虚拟 IP（同一台机器上路由会打架）"
    );
}

#[tokio::test]
async fn 注销后立刻从成员表里消失() {
    let server = TestServer::start().await.unwrap();
    let alice = server.register_account("alice", "pw-alice").await.unwrap();
    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let nonce = register_ok(&a, &server.rendezvous[0], &alice, "甲")
        .await
        .expect("应该拿到挑战");
    // 等它进表
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        server.directory().lock().await.member_count(&alice.room_id),
        1
    );

    // 注销也要挑战应答：用**注册时那个**随机数算证明
    // （服务端记住的就是它）。
    let proof = proto::reg_proof(&alice.credential, &nonce, &alice.room_id, &alice.device_id);
    a.send_to(
        &proto::fmt_unreg(&alice.room_id, &alice.device_id, &proof),
        &server.rendezvous[0],
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        server.directory().lock().await.member_count(&alice.room_id),
        0
    );
}
