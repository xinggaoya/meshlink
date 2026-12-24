//! 串流远程桌面的**守护进程侧端到端**：被控桥 + 主控会话 + 帧端口，跑在一对真实 QUIC 连接上。
//!
//! 这一层是真机出问题最多的地方（桥接取连接、帧端口分帧、迟到订阅者），
//! 单元测试各管一段，这里把它们串起来：
//!
//! ```text
//! 假宿主(TCP) ⇄ HostBridge.serve_session ⇄ QUIC 0x04 ⇄ Viewer::open → FrameHub → 帧端口 → 客户端
//! ```

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use meshlink_core::desktop::frame::{
    decode_video, encode_video, read_frame, write_frame, Frame, FrameType,
};
use meshlink_core::desktop::negotiate::{Hello, HelloAck, MonitorInfo};
use meshlink_core::quic;
use meshlink_daemon::desktop::host::HostBridge;
use meshlink_daemon::desktop::viewer::{open_frame_port, FrameHub, ViewerSessions};
use tokio::io::AsyncWriteExt;

use tokio::net::TcpStream;

/// 建一对互相认证过的 QUIC 连接（服务端在随机端口）。
async fn quic_pair() -> (quinn::Connection, quinn::Connection, Vec<quinn::Endpoint>) {
    let server_ep = quinn::Endpoint::server(
        quic::server_config().unwrap(),
        "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
    )
    .unwrap();
    let addr = server_ep.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let incoming = server_ep.accept().await.unwrap();
        incoming.await.unwrap()
    });
    let mut client_ep = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    client_ep.set_default_client_config(quic::client_config().unwrap());
    let client_conn = quic::connect(&client_ep, addr).await.unwrap();
    let server_conn = server.await.unwrap();
    // 两边用同一个 secret 认证（与链路层一致）。
    let secret = b"test-secret-for-desktop-e2e".to_vec();
    let (c, s) = tokio::join!(
        quic::authenticate(&client_conn, &secret, true, "node.viewer"),
        quic::authenticate(&server_conn, &secret, false, "node.host")
    );
    c.unwrap();
    s.unwrap();
    (client_conn, server_conn, vec![client_ep])
}

/// 一个「假宿主」：连上宿主端口送令牌，等 Hello 后回 HelloAck + 三帧视频 + End。
async fn fake_host(port: u16, token: String) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let line = format!("{{\"token\":\"{token}\"}}\n");
        stream.write_all(line.as_bytes()).await.unwrap();
        let hello = read_frame(&mut stream).await.expect("宿主要收到 Hello");
        assert_eq!(hello.kind, FrameType::Hello);
        let ack = HelloAck {
            codec: "h264".into(),
            w: 1280,
            h: 720,
            fps: 30,
            encoder: "openh264".into(),
            monitors: vec![MonitorInfo {
                id: 0,
                x: 0,
                y: 0,
                w: 1280,
                h: 720,
            }],
            ..Default::default()
        };
        write_frame(
            &mut stream,
            &Frame {
                kind: FrameType::HelloAck,
                payload: serde_json::to_vec(&ack).unwrap(),
            },
        )
        .await
        .unwrap();
        for index in 0..3u8 {
            let payload = encode_video(&meshlink_core::desktop::frame::VideoPayload {
                seq: 0,
                pts_us: u64::from(index) * 33_000,
                keyframe: index == 0,
                data: vec![index; 16],
            });
            write_frame(
                &mut stream,
                &Frame {
                    kind: FrameType::Video,
                    payload,
                },
            )
            .await
            .unwrap();
        }
        write_frame(
            &mut stream,
            &Frame {
                kind: FrameType::End,
                payload: serde_json::json!({ "reason": "done" })
                    .to_string()
                    .into_bytes(),
            },
        )
        .await
        .unwrap();
        // 等桥这边关掉（不然宿主先断会让桥报错）。
        let mut sink = [0u8; 16];
        let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut sink).await;
    })
}

/// 完整链路：宿主登记 → 预连 → 主控开会话 → 帧端口客户端收齐帧 → End。
#[tokio::test]
async fn 被控桥_主控会话_帧端口_全链路能跑通() {
    let (client_conn, server_conn, _eps) = quic_pair().await;

    // 被控侧：桥 + 信任判定器（放行所有测试节点）。
    let bridge = HostBridge::new();
    bridge.set_trust_check(Arc::new(|_: &str| true));
    let (host_port, host_token) = bridge
        .register_host(meshlink_core::api::DesktopHostCaps::default())
        .await
        .unwrap();
    // 被控侧接住 0x04 流：先读掉流类型标记（真实实现里是 `accept_tunnel` 消费的），
    // 再把流交给桥 —— 与 `forward.rs` 的分派路径一致。
    let bridge_for_accept = bridge.clone();
    tokio::spawn(async move {
        let (send, mut recv) = server_conn.accept_bi().await.unwrap();
        let mut tag = [0u8; 1];
        recv.read_exact(&mut tag).await.unwrap();
        assert_eq!(tag[0], meshlink_core::stream::TAG_DESKTOP);
        bridge_for_accept
            .serve_session("node.viewer", send, recv)
            .await
            .unwrap();
    });

    // 假宿主预连。
    let host = fake_host(host_port, host_token).await;
    // 等它排进队列。
    for _ in 0..100 {
        if bridge.has_host().await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 主控侧：会话表 + 帧端口。
    let sessions = Arc::new(ViewerSessions::new());
    let (frame_port, frame_token) = open_frame_port(sessions.hub_inner()).await.unwrap();

    // 帧端口客户端**先订阅**（真实桌面端是握手后才连，这里两种顺序都覆盖）。
    let hello = Hello {
        ver: 1,
        codec: "h264".into(),
        max_w: 1280,
        max_h: 720,
        max_fps: 30,
        bitrate_kbps: 4000,
        monitor: None,
        controls: true,
        ..Default::default()
    };
    let (session_id, ack) = Viewer::open(&sessions, &client_conn, "node.host", &hello)
        .await
        .unwrap();
    assert_eq!((ack.w, ack.h, ack.fps), (1280, 720, 30));
    assert_eq!(ack.monitors.len(), 1);

    // 握手刚完成时视图是 open、带分辨率与显示器（假宿主发得很快，之后会立刻变 closed）。
    let view = sessions.view(&session_id).unwrap();
    assert_eq!(view.state, "open");
    assert_eq!((view.w, view.h), (Some(1280), Some(720)));
    assert_eq!(view.monitors.len(), 1);

    // 现在才连帧端口（迟到的订阅者）。
    let mut frames = TcpStream::connect(("127.0.0.1", frame_port)).await.unwrap();
    let handshake = format!("{{\"token\":\"{frame_token}\"}}\n{session_id}\n");
    frames.write_all(handshake.as_bytes()).await.unwrap();

    // 要收到 3 帧视频（第一帧必须是关键帧）+ 1 帧 End。
    let mut got = Vec::new();
    let deadline = tokio::time::sleep(Duration::from_secs(5));
    tokio::pin!(deadline);
    loop {
        let frame = tokio::select! {
            _ = &mut deadline => panic!("帧端口超时，只收到 {got:?}"),
            frame = read_frame(&mut frames) => frame.expect("帧要是合法的帧协议"),
        };
        match frame.kind {
            FrameType::Video => got.push(decode_video(&frame.payload).unwrap()),
            FrameType::End => break,
            other => panic!("不该收到 {other:?}"),
        }
    }
    assert_eq!(got.len(), 3, "三帧视频都要到");
    assert!(got[0].keyframe, "第一帧必须是关键帧");
    assert_eq!(got[0].data, vec![0; 16]);
    assert_eq!(got[2].data, vec![2; 16]);
    assert!(!got[1].keyframe);

    host.await.unwrap();
    // 收尾：End 之后会话关闭。
    for _ in 0..50 {
        if sessions
            .view(&session_id)
            .map(|v| v.state == "closed")
            .unwrap_or(false)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("会话没有在 End 之后关闭");
}

/// 一个「假宿主」：回 HelloAck 后等主控端的 `SetDisplay`，回 `SetDisplayAck`。
///
/// `caps` 是被控端声明的能力位（决定主控端能不能发新帧类型）。
async fn fake_host_display(port: u16, token: String, caps: u32) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let line = format!(
            "{{\"token\":\"{token}\"}}
"
        );
        stream.write_all(line.as_bytes()).await.unwrap();
        let hello = read_frame(&mut stream).await.expect("宿主要收到 Hello");
        assert_eq!(hello.kind, FrameType::Hello);
        let ack = HelloAck {
            codec: "h264".into(),
            w: 1280,
            h: 720,
            fps: 30,
            encoder: "openh264".into(),
            caps,
            monitors: vec![MonitorInfo {
                id: 0,
                x: 0,
                y: 0,
                w: 1280,
                h: 720,
            }],
            ..Default::default()
        };
        write_frame(
            &mut stream,
            &Frame {
                kind: FrameType::HelloAck,
                payload: serde_json::to_vec(&ack).unwrap(),
            },
        )
        .await
        .unwrap();
        // 等主控端的 `SetDisplay` → 回 `SetDisplayAck`。
        loop {
            let frame = match read_frame(&mut stream).await {
                Ok(frame) => frame,
                Err(_) => break,
            };
            if frame.kind != FrameType::SetDisplay {
                continue;
            }
            let request =
                meshlink_core::desktop::frame::decode_set_display(&frame.payload).unwrap();
            let reply = meshlink_core::desktop::frame::SetDisplayAck {
                w: request.w,
                h: request.h,
                fps: request.fps,
                bitrate_kbps: request.bitrate_kbps,
                encoder: "openh264".into(),
            };
            write_frame(
                &mut stream,
                &Frame {
                    kind: FrameType::SetDisplayAck,
                    payload: meshlink_core::desktop::frame::encode_set_display_ack(&reply),
                },
            )
            .await
            .unwrap();
        }
    })
}

/// 主控端发 `SetDisplay` → 被控端回 `SetDisplayAck`（**能力位协商通过才允许**）。
#[tokio::test]
async fn 协商出_set_display_能力后能改分辨率并收到_ack() {
    use meshlink_core::desktop::frame::caps;
    let (client_conn, server_conn, _eps) = quic_pair().await;

    let bridge = HostBridge::new();
    bridge.set_trust_check(Arc::new(|_: &str| true));
    let (host_port, host_token) = bridge
        .register_host(meshlink_core::api::DesktopHostCaps::default())
        .await
        .unwrap();
    let bridge_for_accept = bridge.clone();
    tokio::spawn(async move {
        let (send, mut recv) = server_conn.accept_bi().await.unwrap();
        let mut tag = [0u8; 1];
        recv.read_exact(&mut tag).await.unwrap();
        bridge_for_accept
            .serve_session("node.viewer", send, recv)
            .await
            .unwrap();
    });

    // 被控端声明支持 `SET_DISPLAY`。
    let host = fake_host_display(host_port, host_token, caps::SET_DISPLAY).await;
    for _ in 0..100 {
        if bridge.has_host().await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let sessions = Arc::new(ViewerSessions::new());
    let hello = Hello {
        ver: 1,
        codec: "h264".into(),
        max_w: 1280,
        max_h: 720,
        max_fps: 30,
        bitrate_kbps: 4000,
        monitor: None,
        controls: true,
        ..Default::default()
    };
    let (session_id, ack) = Viewer::open(&sessions, &client_conn, "node.host", &hello)
        .await
        .unwrap();
    assert_eq!(
        ack.caps & caps::SET_DISPLAY,
        caps::SET_DISPLAY,
        "能力位要协商出来"
    );

    // 主控端改分辨率。
    let value = meshlink_core::desktop::frame::SetDisplay {
        scale_mode: "custom".into(),
        w: 1920,
        h: 1080,
        fps: 60,
        bitrate_kbps: 8000,
    };
    sessions.set_display(&session_id, &value).await.unwrap();

    // 被控端回的 `SetDisplayAck` 要能被主控端看到（经帧分发中心）。
    let mut frames = sessions.hub_inner().subscribe(&session_id);
    let mut reply_payload: Option<Vec<u8>> = None;
    let deadline = tokio::time::sleep(Duration::from_secs(5));
    tokio::pin!(deadline);
    while reply_payload.is_none() {
        let frame = tokio::select! {
            _ = &mut deadline => panic!("等 SetDisplayAck 超时"),
            frame = frames.recv() => frame.expect("帧端口的通道不该关"),
        };
        if frame.kind == FrameType::SetDisplayAck {
            reply_payload = Some(frame.payload);
        }
    }
    let reply =
        meshlink_core::desktop::frame::decode_set_display_ack(&reply_payload.unwrap()).unwrap();
    assert_eq!((reply.w, reply.h, reply.fps), (1920, 1080, 60));
    assert_eq!(reply.bitrate_kbps, 8000);

    host.abort();
}

/// **能力位为零时**，主控端不能发新帧类型（老对端会直接拆流）。
#[tokio::test]
async fn caps_为零时主控端不发新帧类型() {
    use meshlink_core::desktop::frame::caps;
    let (client_conn, server_conn, _eps) = quic_pair().await;

    let bridge = HostBridge::new();
    bridge.set_trust_check(Arc::new(|_: &str| true));
    let (host_port, host_token) = bridge
        .register_host(meshlink_core::api::DesktopHostCaps::default())
        .await
        .unwrap();
    let bridge_for_accept = bridge.clone();
    tokio::spawn(async move {
        let (send, mut recv) = server_conn.accept_bi().await.unwrap();
        let mut tag = [0u8; 1];
        recv.read_exact(&mut tag).await.unwrap();
        bridge_for_accept
            .serve_session("node.viewer", send, recv)
            .await
            .unwrap();
    });

    // 被控端**不声明任何能力**（一期对端）。
    let host = fake_host_display(host_port, host_token, 0).await;
    for _ in 0..100 {
        if bridge.has_host().await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let sessions = Arc::new(ViewerSessions::new());
    let hello = Hello {
        ver: 1,
        codec: "h264".into(),
        max_w: 1280,
        max_h: 720,
        max_fps: 30,
        bitrate_kbps: 4000,
        monitor: None,
        controls: true,
        ..Default::default()
    };
    let (_session_id, ack) = Viewer::open(&sessions, &client_conn, "node.host", &hello)
        .await
        .unwrap();
    assert_eq!(ack.caps & caps::ALL, 0, "一期对端的能力位必须是 0");

    // **发 `SetDisplay` 要被拒绝**（能力位没协商出来）。
    let value = meshlink_core::desktop::frame::SetDisplay {
        scale_mode: "custom".into(),
        w: 1920,
        h: 1080,
        fps: 60,
        bitrate_kbps: 8000,
    };
    assert!(
        sessions.set_display(&_session_id, &value).await.is_err(),
        "能力位为零时不能发 SetDisplay"
    );

    host.abort();
}

/// **安全桌面状态能从被控端传到主控端**（锁屏远程解锁的前提）。
///
/// 被控端声明了 `SECURE_DESKTOP` → 发一帧 `SecureState` →
/// 主控端在帧分发中心里收到它。
///
/// **这条链路断了，锁屏远程解锁就完全不通**（主控端看不到锁屏、
/// 密码框永远不出现）。
#[tokio::test]
async fn 安全桌面状态能从被控端传到主控端() {
    use meshlink_core::desktop::frame::caps;
    let (client_conn, server_conn, _eps) = quic_pair().await;

    let bridge = HostBridge::new();
    bridge.set_trust_check(Arc::new(|_: &str| true));
    let (host_port, host_token) = bridge
        .register_host(meshlink_core::api::DesktopHostCaps::default())
        .await
        .unwrap();
    let bridge_for_accept = bridge.clone();
    tokio::spawn(async move {
        let (send, mut recv) = server_conn.accept_bi().await.unwrap();
        let mut tag = [0u8; 1];
        recv.read_exact(&mut tag).await.unwrap();
        bridge_for_accept
            .serve_session("node.viewer", send, recv)
            .await
            .unwrap();
    });

    // 假被控端：声明 `SECURE_DESKTOP`，握手后发一帧 `SecureState`（锁屏画面）。
    let host = tokio::spawn(async move {
        let mut stream = TcpStream::connect(("127.0.0.1", host_port)).await.unwrap();
        let line = format!(
            "{{\"token\":\"{host_token}\"}}
"
        );
        stream.write_all(line.as_bytes()).await.unwrap();
        let hello = read_frame(&mut stream).await.expect("宿主要收到 Hello");
        assert_eq!(hello.kind, FrameType::Hello);
        let ack = HelloAck {
            codec: "h264".into(),
            w: 1280,
            h: 720,
            fps: 30,
            encoder: "openh264".into(),
            caps: caps::SECURE_DESKTOP | caps::SET_DISPLAY,
            ..Default::default()
        };
        write_frame(
            &mut stream,
            &Frame {
                kind: FrameType::HelloAck,
                payload: serde_json::to_vec(&ack).unwrap(),
            },
        )
        .await
        .unwrap();
        // 发一帧「锁屏画面」状态。
        write_frame(
            &mut stream,
            &Frame {
                kind: FrameType::SecureState,
                payload: vec![1],
            },
        )
        .await
        .unwrap();
        // 等主控端关。
        let mut sink = [0u8; 16];
        let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut sink).await;
    });
    for _ in 0..100 {
        if bridge.has_host().await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let sessions = Arc::new(ViewerSessions::new());
    let hello = Hello {
        ver: 1,
        codec: "h264".into(),
        max_w: 1280,
        max_h: 720,
        max_fps: 30,
        bitrate_kbps: 4000,
        monitor: None,
        controls: true,
        ..Default::default()
    };
    let (session_id, ack) = Viewer::open(&sessions, &client_conn, "node.host", &hello)
        .await
        .unwrap();
    // 被控端声明了 `SECURE_DESKTOP` → 主控端知道能收这个帧类型。
    assert_eq!(ack.caps & caps::SECURE_DESKTOP, caps::SECURE_DESKTOP);

    // 主控端订阅帧 → 应当收到 `SecureState`。
    let mut frames = sessions.hub_inner().subscribe(&session_id);
    let mut got_state = false;
    let deadline = tokio::time::sleep(Duration::from_secs(5));
    tokio::pin!(deadline);
    while !got_state {
        let frame = tokio::select! {
            _ = &mut deadline => panic!("等 SecureState 超时"),
            frame = frames.recv() => frame.expect("通道不该关"),
        };
        if frame.kind == FrameType::SecureState {
            assert_eq!(frame.payload, vec![1], "状态字节要原样传过来");
            got_state = true;
        }
    }
    host.abort();
}

/// **隐私屏状态能从被控端传到主控端**。
///
/// 被控端开启隐私屏 → 发一帧 `PrivacyState` → 主控端在帧分发中心里收到它，
/// 界面据此盖占位（**不再显示最后一帧** —— 那一帧是隐私开启之前的画面）。
#[tokio::test]
async fn 隐私屏状态能从被控端传到主控端() {
    use meshlink_core::desktop::frame::caps;
    let (client_conn, server_conn, _eps) = quic_pair().await;

    let bridge = HostBridge::new();
    bridge.set_trust_check(Arc::new(|_: &str| true));
    let (host_port, host_token) = bridge
        .register_host(meshlink_core::api::DesktopHostCaps::default())
        .await
        .unwrap();
    let bridge_for_accept = bridge.clone();
    tokio::spawn(async move {
        let (send, mut recv) = server_conn.accept_bi().await.unwrap();
        let mut tag = [0u8; 1];
        recv.read_exact(&mut tag).await.unwrap();
        bridge_for_accept
            .serve_session("node.viewer", send, recv)
            .await
            .unwrap();
    });

    // 假被控端：声明 `PRIVACY_SCREEN`，握手后发一帧「隐私屏开着」。
    let host = tokio::spawn(async move {
        let mut stream = TcpStream::connect(("127.0.0.1", host_port)).await.unwrap();
        let line = format!("{{\"token\":\"{host_token}\"}}\n");
        stream.write_all(line.as_bytes()).await.unwrap();
        let hello = read_frame(&mut stream).await.expect("宿主要收到 Hello");
        assert_eq!(hello.kind, FrameType::Hello);
        let ack = HelloAck {
            codec: "h264".into(),
            w: 1280,
            h: 720,
            fps: 30,
            encoder: "openh264".into(),
            caps: caps::PRIVACY_SCREEN,
            ..Default::default()
        };
        write_frame(
            &mut stream,
            &Frame {
                kind: FrameType::HelloAck,
                payload: serde_json::to_vec(&ack).unwrap(),
            },
        )
        .await
        .unwrap();
        write_frame(
            &mut stream,
            &Frame {
                kind: FrameType::PrivacyState,
                payload: vec![1],
            },
        )
        .await
        .unwrap();
        let mut sink = [0u8; 16];
        let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut sink).await;
    });
    for _ in 0..100 {
        if bridge.has_host().await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let sessions = Arc::new(ViewerSessions::new());
    let hello = Hello {
        ver: 1,
        codec: "h264".into(),
        max_w: 1280,
        max_h: 720,
        max_fps: 30,
        bitrate_kbps: 4000,
        monitor: None,
        controls: true,
        // 主控端声明能收 `PrivacyState`。
        caps: caps::PRIVACY_SCREEN,
        ..Default::default()
    };
    let (session_id, ack) = Viewer::open(&sessions, &client_conn, "node.host", &hello)
        .await
        .unwrap();
    assert_eq!(ack.caps & caps::PRIVACY_SCREEN, caps::PRIVACY_SCREEN);

    // 主控端订阅帧 → 应当收到 `PrivacyState`。
    let mut frames = sessions.hub_inner().subscribe(&session_id);
    let mut got = false;
    let deadline = tokio::time::sleep(Duration::from_secs(5));
    tokio::pin!(deadline);
    while !got {
        let frame = tokio::select! {
            _ = &mut deadline => panic!("等 PrivacyState 超时"),
            frame = frames.recv() => frame.expect("通道不该关"),
        };
        if frame.kind == FrameType::PrivacyState {
            assert_eq!(frame.payload, vec![1], "状态字节要原样传过来");
            got = true;
        }
    }
    host.abort();
}

/// **能力位没协商出来时，状态帧要被丢掉**（老对端不能收到新帧类型）。
#[tokio::test]
async fn 能力位没协商出来时状态帧被丢掉() {
    use meshlink_core::desktop::frame::caps;
    assert!(
        !meshlink_daemon::desktop::viewer::frame_allowed(FrameType::SecureState, 0),
        "caps=0 时不能发 SecureState"
    );
    assert!(
        meshlink_daemon::desktop::viewer::frame_allowed(
            FrameType::SecureState,
            caps::SECURE_DESKTOP
        ),
        "声明了 SECURE_DESKTOP 才发"
    );
}

/// 没有宿主时，主控端拿到的是**人话**错误（不是裸 `no_host`）。
#[tokio::test]
async fn 没有宿主时主控端拿到看得懂的错误() {
    use meshlink_daemon::desktop::viewer::describe_end_reason;
    assert!(describe_end_reason("no_host").contains("桌面端"));
    // 帧分发中心与桥在没有宿主时也能各自工作。
    let hub = FrameHub::new();
    assert!(!hub.has_subscribers("nope"));
}

// 让上面的测试能用 `Viewer::open`。
use meshlink_daemon::desktop::viewer::Viewer;

/// **回归：4K 档的大帧要能按时穿过「桥 → QUIC → 帧端口」。**
///
/// 真机上 4K 会话每 10 秒断一次（主控端「10 秒没收到帧」），而 1080p 没事 ——
/// 差别只在帧的大小（4K 关键帧 3 MB 级、P 帧 150 KB 级）。这条测试用同样量级的帧
/// 把整条链路压一遍：30 帧、80 ms 一帧，必须在 8 秒内收齐。
#[tokio::test]
async fn 四k量级的大帧能按时穿过全链路() {
    const FRAMES: usize = 30;
    let (client_conn, server_conn, _eps) = quic_pair().await;
    let bridge = HostBridge::new();
    bridge.set_trust_check(Arc::new(|_: &str| true));
    let (host_port, host_token) = bridge
        .register_host(meshlink_core::api::DesktopHostCaps::default())
        .await
        .unwrap();
    let bridge_for_accept = bridge.clone();
    tokio::spawn(async move {
        let (send, mut recv) = server_conn.accept_bi().await.unwrap();
        let mut tag = [0u8; 1];
        recv.read_exact(&mut tag).await.unwrap();
        bridge_for_accept
            .serve_session("node.viewer", send, recv)
            .await
            .unwrap();
    });

    let host = tokio::spawn(async move {
        let mut stream = TcpStream::connect(("127.0.0.1", host_port)).await.unwrap();
        let line = format!("{{\"token\":\"{host_token}\"}}\n");
        stream.write_all(line.as_bytes()).await.unwrap();
        let hello = read_frame(&mut stream).await.expect("宿主要收到 Hello");
        assert_eq!(hello.kind, FrameType::Hello);
        let ack = HelloAck {
            codec: "h264".into(),
            w: 3840,
            h: 2160,
            fps: 30,
            encoder: "hw-mft:intel".into(),
            monitors: vec![MonitorInfo {
                id: 0,
                x: 0,
                y: 0,
                w: 3840,
                h: 2160,
            }],
            ..Default::default()
        };
        write_frame(
            &mut stream,
            &Frame {
                kind: FrameType::HelloAck,
                payload: serde_json::to_vec(&ack).unwrap(),
            },
        )
        .await
        .unwrap();
        for index in 0..FRAMES {
            let keyframe = index.is_multiple_of(25);
            // 关键帧 3 MB 级，P 帧 150 KB 级（真机 4K 的量级）。
            let len = if keyframe {
                3 * 1024 * 1024
            } else {
                150 * 1024
            };
            let payload = encode_video(&meshlink_core::desktop::frame::VideoPayload {
                seq: 0,
                pts_us: (index as u64) * 80_000,
                keyframe,
                data: vec![(index % 251) as u8; len],
            });
            let t = std::time::Instant::now();
            write_frame(
                &mut stream,
                &Frame {
                    kind: FrameType::Video,
                    payload,
                },
            )
            .await
            .unwrap();
            eprintln!(
                "宿主发第 {index} 帧（{} 字节）用了 {} ms",
                len,
                t.elapsed().as_millis()
            );
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        write_frame(
            &mut stream,
            &Frame {
                kind: FrameType::End,
                payload: serde_json::json!({ "reason": "done" })
                    .to_string()
                    .into_bytes(),
            },
        )
        .await
        .unwrap();
        let mut sink = [0u8; 16];
        let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut sink).await;
    });

    for _ in 0..100 {
        if bridge.has_host().await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let sessions = Arc::new(ViewerSessions::new());
    let (frame_port, frame_token) = open_frame_port(sessions.hub_inner()).await.unwrap();
    let hello = Hello {
        ver: 1,
        codec: "h264".into(),
        max_w: 3840,
        max_h: 2160,
        max_fps: 30,
        bitrate_kbps: 22000,
        monitor: None,
        controls: true,
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let (session_id, ack) = Viewer::open(&sessions, &client_conn, "node.host", &hello)
        .await
        .unwrap();
    assert_eq!((ack.w, ack.h), (3840, 2160));
    let mut frames = TcpStream::connect(("127.0.0.1", frame_port)).await.unwrap();
    let handshake = format!("{{\"token\":\"{frame_token}\"}}\n{session_id}\n");
    frames.write_all(handshake.as_bytes()).await.unwrap();

    let mut got = Vec::new();
    let mut last = std::time::Instant::now();
    let deadline = tokio::time::sleep(Duration::from_secs(8));
    tokio::pin!(deadline);
    let mut keyframe_at: Option<std::time::Duration> = None;
    loop {
        let frame = tokio::select! {
            _ = &mut deadline => panic!("帧端口超时：只收到 {} 帧（首帧 {:?}）", got.len(), keyframe_at),
            frame = read_frame(&mut frames) => frame.expect("帧要是合法的帧协议"),
        };
        match frame.kind {
            FrameType::Video => {
                let video = decode_video(&frame.payload).unwrap();
                if got.is_empty() {
                    keyframe_at = Some(started.elapsed());
                    eprintln!(
                        "主控端首帧（{} 字节）在 {} ms 到达",
                        video.data.len(),
                        started.elapsed().as_millis()
                    );
                    assert!(video.keyframe, "第一帧必须是关键帧");
                }
                got.push(video.data.len());
                eprintln!(
                    "主控端第 {} 帧，距上一帧 {} ms",
                    got.len(),
                    last.elapsed().as_millis()
                );
                last = std::time::Instant::now();
            }
            FrameType::End => break,
            other => panic!("不该收到 {other:?}"),
        }
    }
    assert_eq!(got.len(), FRAMES, "所有帧都要到");
    host.await.unwrap();
}

/// 假宿主侧看到的东西（回传给测试断言）。
#[derive(Debug, Clone, Copy)]
enum Observed {
    /// 收到一帧反馈。
    Feedback(meshlink_core::desktop::frame::Feedback),
}

/// 记录延迟通知的出口。
#[derive(Default)]
struct RecordingSink {
    /// 测到的往返延迟（会话 ID → 毫秒）。
    latency: std::sync::Mutex<Vec<(String, f32)>>,
}

impl meshlink_daemon::desktop::viewer::DesktopEventSink for RecordingSink {
    fn on_sessions_changed(&self) {}

    fn on_latency(&self, session_id: &str, rtt_ms: f32) {
        self.latency
            .lock()
            .expect("延迟记录锁中毒了")
            .push((session_id.to_string(), rtt_ms));
    }
}

/// 一个「假宿主」（四期）：回 HelloAck 后**等一道闸**再发光标帧与视频帧，
/// 之后回应 `Ping`、收 `Feedback`。
///
/// **闸**是为了让测试先订阅帧分发中心 —— 光标帧不进 GOP 缓存，
/// 订阅晚了就收不到（视频帧会补发，光标帧不会）。
async fn fake_host_v4(
    port: u16,
    token: String,
    caps: u32,
    send_cursor: bool,
    gate: tokio::sync::oneshot::Receiver<()>,
    observed: tokio::sync::mpsc::UnboundedSender<Observed>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let line = format!("{{\"token\":\"{token}\"}}\n");
        stream.write_all(line.as_bytes()).await.unwrap();
        let hello = read_frame(&mut stream).await.expect("宿主要收到 Hello");
        assert_eq!(hello.kind, FrameType::Hello);
        let ack = HelloAck {
            codec: "h264".into(),
            w: 1280,
            h: 720,
            fps: 30,
            encoder: "openh264".into(),
            caps,
            monitors: vec![MonitorInfo {
                id: 0,
                x: 0,
                y: 0,
                w: 1280,
                h: 720,
            }],
            ..Default::default()
        };
        write_frame(
            &mut stream,
            &Frame {
                kind: FrameType::HelloAck,
                payload: serde_json::to_vec(&ack).unwrap(),
            },
        )
        .await
        .unwrap();
        // **等闸**：测试订阅好了再发。
        let _ = gate.await;
        // **形状帧先于状态帧** —— 主控端要先有图案才知道怎么画。
        if send_cursor {
            let shape = meshlink_core::desktop::frame::cursor_shape::CursorShape {
                shape_id: 1,
                width: 2,
                height: 2,
                hot_x: 0,
                hot_y: 0,
                rgba: vec![
                    255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
                ],
            };
            write_frame(
                &mut stream,
                &Frame {
                    kind: FrameType::CursorShape,
                    payload: meshlink_core::desktop::frame::cursor_shape::encode(&shape),
                },
            )
            .await
            .unwrap();
            let state = meshlink_core::desktop::frame::cursor_state::CursorState {
                x: 640,
                y: 360,
                shape_id: 1,
                visible: true,
            };
            write_frame(
                &mut stream,
                &Frame {
                    kind: FrameType::CursorState,
                    payload: meshlink_core::desktop::frame::cursor_state::encode(&state),
                },
            )
            .await
            .unwrap();
        }
        // 一帧视频：用来证明「后面的帧到了，但前面的光标帧被丢了」。
        let video = encode_video(&meshlink_core::desktop::frame::VideoPayload {
            seq: 0,
            pts_us: 0,
            keyframe: true,
            data: vec![7u8; 8],
        });
        write_frame(
            &mut stream,
            &Frame {
                kind: FrameType::Video,
                payload: video,
            },
        )
        .await
        .unwrap();
        // 之后：回 `Ping`、收 `Feedback`。
        loop {
            let frame = match read_frame(&mut stream).await {
                Ok(frame) => frame,
                Err(_) => break,
            };
            match frame.kind {
                FrameType::Ping => {
                    let seq = meshlink_core::desktop::frame::ping::decode(&frame.payload).unwrap();
                    write_frame(
                        &mut stream,
                        &Frame {
                            kind: FrameType::Pong,
                            payload: meshlink_core::desktop::frame::pong::encode(seq, 0, 0, 0),
                        },
                    )
                    .await
                    .unwrap();
                }
                FrameType::Feedback => {
                    let feedback =
                        meshlink_core::desktop::frame::decode_feedback(&frame.payload).unwrap();
                    let _ = observed.send(Observed::Feedback(feedback));
                }
                _ => {}
            }
        }
    })
}

/// 起一套四期端到端环境：宿主桥 + 假宿主 + 主控会话。
///
/// 返回的闸要**在订阅帧分发中心之后**才放行 —— 光标帧不进 GOP 缓存。
async fn setup_v4(
    caps: u32,
    send_cursor: bool,
) -> (
    Arc<ViewerSessions>,
    String,
    tokio::sync::mpsc::UnboundedReceiver<Observed>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (client_conn, server_conn, _eps) = quic_pair().await;
    let bridge = HostBridge::new();
    bridge.set_trust_check(Arc::new(|_: &str| true));
    let (host_port, host_token) = bridge
        .register_host(meshlink_core::api::DesktopHostCaps::default())
        .await
        .unwrap();
    let bridge_for_accept = bridge.clone();
    tokio::spawn(async move {
        let (send, mut recv) = server_conn.accept_bi().await.unwrap();
        let mut tag = [0u8; 1];
        recv.read_exact(&mut tag).await.unwrap();
        assert_eq!(tag[0], meshlink_core::stream::TAG_DESKTOP);
        bridge_for_accept
            .serve_session("node.viewer", send, recv)
            .await
            .unwrap();
    });
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (gate_tx, gate_rx) = tokio::sync::oneshot::channel();
    let _host = fake_host_v4(host_port, host_token, caps, send_cursor, gate_rx, tx).await;
    for _ in 0..100 {
        if bridge.has_host().await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let sessions = Arc::new(ViewerSessions::new());
    let hello = Hello {
        ver: 1,
        codec: "h264".into(),
        max_w: 1280,
        max_h: 720,
        max_fps: 30,
        bitrate_kbps: 4000,
        monitor: None,
        controls: true,
        ..Default::default()
    };
    let (session_id, _ack) = Viewer::open(&sessions, &client_conn, "node.host", &hello)
        .await
        .unwrap();
    (sessions, session_id, rx, gate_tx)
}

/// **光标帧能从被控端传到主控端**（四期光标通道的前提）。
///
/// 被控端声明 `CURSOR_CHANNEL` → 发形状帧与状态帧 →
/// 主控端在帧分发中心里收到它们（界面据此单独画光标）。
#[tokio::test]
async fn 光标帧能从被控端传到主控端() {
    use meshlink_core::desktop::frame::caps;
    let (sessions, session_id, _rx, gate) = setup_v4(caps::CURSOR_CHANNEL, true).await;

    let mut frames = sessions.hub_inner().subscribe(&session_id);
    let _ = gate.send(());

    let deadline = tokio::time::sleep(Duration::from_secs(5));
    tokio::pin!(deadline);
    let mut got_shape = false;
    let mut got_state = false;
    while !(got_shape && got_state) {
        let frame = tokio::select! {
            _ = &mut deadline => panic!("等光标帧超时（形状 {got_shape} 状态 {got_state}）"),
            frame = frames.recv() => frame.expect("帧通道不该关"),
        };
        match frame.kind {
            FrameType::CursorShape => {
                let shape =
                    meshlink_core::desktop::frame::cursor_shape::decode(&frame.payload).unwrap();
                assert_eq!(shape.shape_id, 1);
                assert_eq!((shape.width, shape.height), (2, 2));
                assert_eq!(shape.rgba.len(), 16, "2×2 的 RGBA 是 16 字节");
                got_shape = true;
            }
            FrameType::CursorState => {
                let state =
                    meshlink_core::desktop::frame::cursor_state::decode(&frame.payload).unwrap();
                assert_eq!((state.x, state.y), (640, 360));
                assert!(state.visible);
                assert_eq!(state.shape_id, 1);
                got_state = true;
            }
            _ => {}
        }
    }
}

/// **能力位为零时光标帧被丢掉** —— 老对端收到不认识的帧类型会直接拆会话，
/// 所以主控端必须自己先挡一道。
#[tokio::test]
async fn 能力位为零时光标帧被丢掉() {
    let (sessions, session_id, _rx, gate) = setup_v4(0, true).await;

    let mut frames = sessions.hub_inner().subscribe(&session_id);
    let _ = gate.send(());

    let deadline = tokio::time::sleep(Duration::from_secs(5));
    tokio::pin!(deadline);
    // **后面那帧视频必须到** —— 证明不是「帧流断了」，而是光标帧被丢了。
    loop {
        let frame = tokio::select! {
            _ = &mut deadline => panic!("等视频帧超时"),
            frame = frames.recv() => frame.expect("帧通道不该关"),
        };
        match frame.kind {
            FrameType::CursorState | FrameType::CursorShape => {
                panic!("能力位为零时光标帧不该被转发")
            }
            FrameType::Video => break,
            _ => {}
        }
    }
}

/// **延迟探测能算出往返延迟**（ping/pong 走完整链路）。
///
/// 延迟**必须由守护进程算** —— 界面只能看到「事件到达界面」的时刻。
#[tokio::test]
async fn 延迟探测能算出往返延迟() {
    use meshlink_core::desktop::frame::caps;
    let (sessions, session_id, _rx, gate) = setup_v4(caps::LATENCY_PROBE, false).await;
    let sink = Arc::new(RecordingSink::default());
    sessions.set_sink(sink.clone());
    let _ = gate.send(());

    sessions.send_ping(&session_id).await.unwrap();

    // 会话视图上要有延迟。
    let mut rtt = None;
    for _ in 0..100 {
        if let Some(view) = sessions.view(&session_id) {
            if let Some(value) = view.rtt_ms {
                rtt = Some(value);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let rtt = rtt.expect("测不到往返延迟");
    assert!(rtt >= 0.0, "往返延迟不能是负的");

    // 事件出口也要收到通知（界面靠它显示延迟）。
    let notified = sink.latency.lock().unwrap().clone();
    assert_eq!(notified.len(), 1, "延迟要通知一次");
    assert_eq!(notified[0].0, session_id);
}

/// **反馈帧带上守护进程测到的往返延迟**（被控端据此判断链路抖不抖）。
#[tokio::test]
async fn 反馈帧带上守护进程测到的往返延迟() {
    use meshlink_core::desktop::frame::caps;
    let (sessions, session_id, mut rx, gate) = setup_v4(caps::LATENCY_PROBE, false).await;
    let _ = gate.send(());

    // 先探一次延迟（守护进程测出来的）。
    sessions.send_ping(&session_id).await.unwrap();
    for _ in 0..100 {
        if sessions
            .view(&session_id)
            .and_then(|view| view.rtt_ms)
            .is_some()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 再上报反馈 —— 帧里应该带着刚才测到的延迟。
    let feedback = meshlink_core::api::DesktopSessionFeedback {
        session_id: session_id.clone(),
        recv_frames: 100,
        lost_frames: 2,
        dec_ms: 3,
        queue_ms: 1,
        rtt_us: 0,
        jitter_us: 0,
    };
    sessions
        .send_feedback(&session_id, &feedback)
        .await
        .unwrap();

    let observed = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("等反馈帧超时")
        .expect("反馈通道不该关");
    let Observed::Feedback(got) = observed;
    assert_eq!(got.recv_frames, 100);
    assert_eq!(got.lost_frames, 2);
    assert!(got.rtt_us > 0, "反馈帧要带上守护进程测到的往返延迟");
}
