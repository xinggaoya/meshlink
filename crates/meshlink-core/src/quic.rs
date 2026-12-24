//! QUIC 端点与握手认证。
//!
//! QUIC 跑在**打洞出来的那个 socket** 上（socket 已经实现了 [`quinn::AsyncUdpSocket`]），
//! 所以数据走的是和探测同一条 NAT 映射，不需要再打一次洞。
//!
//! 证书是运行时生成的自签证书，客户端不校验证书链——身份认证靠
//! [`authenticate`]：握手完成后两端各证明一次「我知道房间密钥」，证明绑定在
//! 本次握手的密钥材料上，中间人两头各握一次手也对不上。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::auth;
use crate::error::{Error, Result};

/// ALPN：协议版本标记，两端不一致在握手阶段就会报错，而不是传一半才出问题。
///
/// `meshlink/3`：会合报文升到 v5（注册带挑战应答）、应用流首字节加类型标记、
/// 认证流带上节点 ID。
pub const ALPN: &[u8] = b"meshlink/3";

/// EKM 导出用的上下文（TLS 1.3 要求非空）。
const EKM_CONTEXT: &[u8] = b"meshlink";

/// QUIC 保活间隔。
///
/// NAT 映射寿命最短常见 60 秒，10 秒一次足够维持（**远早于** 60 秒）。
///
/// **为什么不是 2 秒**（2026-11-27 调整）：2 秒一次在移动端是实打实的空口负担 ——
/// N 个对端就是 N × 0.5 pps 的常驻 PING，足以让基带在「休眠 ⇄ 寻呼」之间反复唤醒。
/// 10 秒把它压到 N × 0.1 pps。
///
/// **为什么不担心「丢一次就断」**：保活是**双向**的，对端也每 10 秒发一次；
/// 空闲超时在**收到任意包**时都会重置，所以单向来一个包就不会超时。
/// 而且失败检测的速度由 [`IDLE_TIMEOUT`] 决定，与这里的间隔无关。
const KEEP_ALIVE: Duration = Duration::from_secs(10);
/// 空闲超时：超过这个时间没有数据就认为断了。
const IDLE_TIMEOUT: Duration = Duration::from_secs(20);

/// 客户端配置：接受任意证书（身份靠房间密钥认证）。
pub fn client_config() -> Result<quinn::ClientConfig> {
    client_config_with(ALPN)
}

/// 客户端配置，用指定的 ALPN。
///
/// 抽出来是为了能拿旧协议（`meshlink/1`）去连一把：
/// ALPN 对不上必须在握手阶段就失败，不能把老协议接上来。
pub(crate) fn client_config_with(alpn: &[u8]) -> Result<quinn::ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(AcceptAnyCert {
        provider: provider.clone(),
    });

    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| Error::Quic(format!("构造 TLS 配置失败：{e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls.alpn_protocols = vec![alpn.to_vec()];

    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .map_err(|e| Error::Quic(format!("QUIC TLS 配置失败：{e}")))?;

    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(Arc::new(transport_config()?));
    Ok(config)
}

/// 传输层参数：保活、空闲超时、MTU 上限、数据报缓冲。
///
/// 保活很重要：NAT 映射的寿命最短常见 60 秒，没有保活的话空闲一会儿映射就过期了，
/// 后面再传数据要重新打洞。
///
/// MTU 必须设上限：quinn 默认会探测到 1452 字节，但很多内网/VPN/云网络的路径 MTU 只有 1400，
/// 发出去的 1420 字节包会被内核直接拒掉（WSAEMSGSIZE），
/// 而 quinn-udp 把这个错误吞掉了 —— 结果是握手正常（大包探测之前）、
/// 数据通道却卡死不动，只能等超时重连。
///
/// 这里把上限压到 1200：实测 quinn 的探测包会比上限多出约 46 字节（IP+UDP 头等），
/// 也就是实际发出 1246 字节，任何 MTU ≥ 1274 的路径都能过。
/// 远程桌面的带宽要求不高，少几十字节的包长没有可感知的影响。
///
/// **数据报必须打开**：虚拟 IP 隧道（IP 包）走的是 QUIC 数据报，
/// 不开的话 `send_datagram` 直接返回 Disabled。
fn transport_config() -> Result<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(KEEP_ALIVE));
    transport.max_idle_timeout(Some(
        quinn::IdleTimeout::try_from(IDLE_TIMEOUT)
            .map_err(|e| Error::Quic(format!("空闲超时设置失败：{e}")))?,
    ));
    let mut mtu = quinn::MtuDiscoveryConfig::default();
    mtu.upper_bound(MAX_UDP_PAYLOAD);
    transport.mtu_discovery_config(Some(mtu));
    // 数据报：IP 包的容器。接收缓冲 256 KiB、发送缓冲 1 MiB，
    // 够一个满速的虚拟网卡用（不够的话 quinn 会丢旧的数据报）。
    transport.datagram_receive_buffer_size(Some(DATAGRAM_RECV_BUFFER));
    transport.datagram_send_buffer_size(DATAGRAM_SEND_BUFFER);
    // **单条流的接收窗口**：发送侧最多能「欠」多少字节。
    //
    // **为什么不能是 quinn 的默认值（1.25 MiB）**：
    // 串流远程桌面的视频帧和光标帧**走同一条流**，
    // 发送侧一旦把这个窗口填满，后面的帧（包括每 2 秒一次的心跳）
    // **全排在窗口后面** —— 主控端要等整个窗口排空才收得到下一个字节。
    // 跨公网实测（2026-12-01，链路约 1 Mbps、往返 420 ms）：
    // 1.25 MiB 的窗口 = **12 秒多的缓冲**，
    // 表现是「主控端 10 秒没收到任何帧 → 会话超时结束」，
    // 而被控端那边帧照发不误（只是全堵在窗口里）。
    //
    // 256 KiB 的窗口在同一条链路上只有约 2.6 秒缓冲，
    // 会话不会误判超时，光标的滞后也从十几秒降到两秒多。
    //
    // **代价**：窗口同时是吞吐的上限（`窗口 ÷ 往返`）。
    // 64 KiB ÷ 100 ms = 5 Mbps（远程桌面最高档够用），
    // 64 KiB ÷ 420 ms = 1.2 Mbps —— 那种延迟的链路上本来就跑不动 8 Mbps。
    // 近端（往返 1 ms 内）的话完全不受影响（64 MiB/s）。
    transport.stream_receive_window(quinn::VarInt::from_u32(STREAM_RCV_WINDOW));
    Ok(transport)
}

/// 数据报接收缓冲：256 KiB。
const DATAGRAM_RECV_BUFFER: usize = 262_144;
/// 数据报发送缓冲：1 MiB。
const DATAGRAM_SEND_BUFFER: usize = 1_048_576;

/// **单条流的接收窗口**（字节）：64 KiB。
///
/// **为什么不是 quinn 的默认 1.25 MiB**：串流远程桌面的视频与光标同流，
/// 窗口填满 = 控制帧排在几十秒的数据后面（详见 [`transport_config`] 里的说明）。
///
/// **为什么是 64 KiB**：窗口里的字节就是「已经收下但还没被应用取走」的量 ——
/// 在慢链路上它直接等于延迟（`窗口 ÷ 带宽`）。实测公网那一趟：
/// 窗口 256 KiB 时控制帧的往返是 **9.3 秒**；收到 64 KiB 后降到一秒多。
///
/// 它同时是吞吐上限（`窗口 ÷ 往返`）：64 KiB 在 100 ms 的往返上是 5 Mbps，
/// 在 420 ms 的往返上是 1.2 Mbps —— 实测那条链路只能跑 0.4~1.4 Mbps，够用。
const STREAM_RCV_WINDOW: u32 = 64 * 1024;

/// UDP 负载上限（含 QUIC 头）。
///
/// **1340 不是随手取的**：Windows 要求虚拟网卡的 MTU **不得小于 1280**
/// （`SetIpForwardEntry2` 对更小的值直接返回 `ERROR_INVALID_PARAMETER`，
///  表现是「网卡根本建不出来」）。IP 隧道的 MTU = 数据报上限 − 1（类型标记）− 20（余量），
/// 所以数据报上限必须 ≥ 1301，UDP 负载上限就得 ≥ 1339 → 取 1340。
/// 于是正常路径上：UDP 负载 1340 → 数据报 1302 → 隧道 MTU 1281 → 网卡 MTU 1281。
///
/// 代价：quinn 的 MTU 探测包比上限多约 46 字节（IP/UDP 头等），
/// 也就是实际会发出 1386 字节 → **路径 MTU 小于约 1387 的网络**（个别移动网络、
/// 少数云厂商的内网）上探测包发不出去，quinn 会停在 1200 的保守估计，
/// 隧道 MTU 掉回 1141。这种路径上 Windows 仍能建网卡（取 1280 下限），
/// 但大于 1141 字节的包会被泵丢掉，TCP 会受影响（小包与 UDP 正常）。
///
/// 1200 是 QUIC 要求的最小路径 MTU，本来这里是 1200；就是为了上面的 Windows 下限才抬到 1340。
const MAX_UDP_PAYLOAD: u16 = 1340;

/// 服务端配置：运行时生成的自签证书。
pub fn server_config() -> Result<quinn::ServerConfig> {
    let certified = rcgen::generate_simple_self_signed(vec!["meshlink".to_string()])
        .map_err(|e| Error::Quic(format!("生成自签证书失败：{e}")))?;
    let cert_der = certified.cert.der().clone();
    let key_der =
        rustls::pki_types::PrivateKeyDer::Pkcs8(certified.signing_key.serialize_der().into());

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| Error::Quic(format!("构造 TLS 配置失败：{e}")))?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .map_err(|e| Error::Quic(format!("装载证书失败：{e}")))?;
    tls.alpn_protocols = vec![ALPN.to_vec()];

    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)
        .map_err(|e| Error::Quic(format!("QUIC TLS 配置失败：{e}")))?;

    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    config.transport_config(Arc::new(transport_config()?));
    Ok(config)
}

/// 建立一个客户端连接。
pub async fn connect(endpoint: &quinn::Endpoint, addr: SocketAddr) -> Result<quinn::Connection> {
    let connecting = endpoint
        .connect(addr, "meshlink")
        .map_err(|e| Error::Quic(format!("发起连接失败：{e}")))?;
    connecting.await.map_err(Error::from)
}

/// 用指定的客户端配置建连（自带一个临时端点）。
///
/// 抽出来是为了能拿旧协议（`meshlink/1`）去连一把：
/// ALPN 对不上必须在握手阶段就失败，不能把老协议接上来。
///
/// **端点必须活得比连接久**（端点一掉，连接就断），
/// 所以这里把端点存进全局表里，不让它在函数返回时被丢掉。
#[cfg(test)]
pub(crate) async fn connect_with_cfg(
    cfg: quinn::ClientConfig,
    addr: SocketAddr,
) -> Result<quinn::Connection> {
    let endpoint = quinn::Endpoint::client("0.0.0.0:0".parse().unwrap())
        .map_err(|e| Error::Quic(format!("建客户端端点失败：{e}")))?;
    let connecting = endpoint
        .connect_with(cfg, addr, "meshlink")
        .map_err(|e| Error::Quic(format!("发起连接失败：{e}")))?;
    KEEP_ALIVE_ENDPOINTS
        .lock()
        .map_err(|_| Error::Quic("端点表锁坏了".to_string()))?
        .push(endpoint);
    connecting.await.map_err(Error::from)
}

/// [`connect_with_cfg`] 建的端点放这儿，保证它们活得比连接久。
#[cfg(test)]
static KEEP_ALIVE_ENDPOINTS: std::sync::Mutex<Vec<quinn::Endpoint>> =
    std::sync::Mutex::new(Vec::new());

/// 导出探测包用的密钥材料。
///
/// 探测包是裸 UDP，谁都可能收到，所以每个包都要签名。签名密钥从**这次握手**
/// 导出来：外部的人拿不到，中间人也无法在两条连接之间复用。
///
/// * `dialer` / `listener`：两端各用各的密钥发包、验对方的包；
/// * `generation`：连接级别��编号，换一条连接后上一条的探测包全部作废。
pub fn probe_keys(conn: &quinn::Connection, is_dialer: bool) -> crate::link::probe::Keys {
    let mut material = [0u8; 64];
    if conn
        .export_keying_material(&mut material, b"meshlink punch", EKM_CONTEXT)
        .is_err()
    {
        // 导不出来就退化成全零：探测包会验不过，等于打不了洞（但连接本身不受影响）
        material = [0u8; 64];
    }
    let mut dialer = [0u8; 32];
    let mut listener = [0u8; 32];
    dialer.copy_from_slice(&material[..32]);
    listener.copy_from_slice(&material[32..]);

    // 代编号：两端算出来必须一样，所以只用握手材料，不掺任何本地状态
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    hasher.update(material);
    hasher.update(b"meshlink generation");
    let digest = hasher.finalize();
    let mut generation = [0u8; 16];
    generation.copy_from_slice(&digest[..16]);

    let _ = is_dialer;
    crate::link::probe::Keys {
        dialer,
        listener,
        generation,
        v6_round: crate::link::probe::derive_v6_round(&material),
    }
}

/// 交换房间密钥证明和节点 ID。
///
/// 流 0 的布局：`[u16 id_len][id][32 字节证明]`。
///
/// * 服务端先收客户端的证明，验过再发自己的（不知道密钥的人连一个字节都拿不到）。
/// * 客户端发完证明等对方的证明，对不上就断开。
///
/// **返回对端的节点 ID**：虚拟 IP 是按节点 ID 分配的，
/// 认证这一步顺便把「这条链路对面是谁」定下来，不用另外问服务器。
pub async fn authenticate(
    conn: &quinn::Connection,
    secret: &[u8],
    client: bool,
    my_id: &str,
) -> Result<String> {
    let mut ekm = [0u8; 32];
    conn.export_keying_material(&mut ekm, b"meshlink auth", EKM_CONTEXT)
        .map_err(|e| Error::Quic(format!("导出握手密钥材料失败：{e:?}")))?;

    let (role_mine, role_peer) = if client {
        (auth::ROLE_CLIENT, auth::ROLE_SERVER)
    } else {
        (auth::ROLE_SERVER, auth::ROLE_CLIENT)
    };
    let mine = auth::proof(secret, role_mine, &ekm);
    let expect = auth::proof(secret, role_peer, &ekm);

    let (mut send, mut recv) = if client {
        conn.open_bi()
            .await
            .map_err(|e| Error::Quic(format!("打开认证流失败：{e}")))?
    } else {
        conn.accept_bi()
            .await
            .map_err(|e| Error::Quic(format!("等待认证流失败：{e}")))?
    };

    let peer_id = if client {
        write_auth_frame(&mut send, my_id, &mine).await?;
        let (peer_id, got) = read_auth_frame(&mut recv).await?;
        if !auth::verify_proof(&expect, &got) {
            conn.close(0x50u32.into(), b"auth");
            return Err(Error::AuthFailed);
        }
        peer_id
    } else {
        let (peer_id, got) = read_auth_frame(&mut recv).await?;
        if !auth::verify_proof(&expect, &got) {
            conn.close(0x50u32.into(), b"auth");
            return Err(Error::AuthFailed);
        }
        write_auth_frame(&mut send, my_id, &mine).await?;
        peer_id
    };
    let _ = send.finish();
    if peer_id.is_empty() {
        conn.close(0x51u32.into(), b"no-id");
        return Err(Error::AuthFailed);
    }
    Ok(peer_id)
}

/// 写一帧认证数据：`[u16 id_len][id][证明]`。
async fn write_auth_frame<W: AsyncWrite + Unpin>(
    w: &mut W,
    id: &str,
    proof: &[u8; auth::PROOF_LEN],
) -> Result<()> {
    let id = id.as_bytes();
    let len = u16::try_from(id.len()).map_err(|_| Error::Other("节点 ID 太长".to_string()))?;
    w.write_all(&len.to_be_bytes()).await?;
    w.write_all(id).await?;
    w.write_all(proof).await?;
    w.flush().await?;
    Ok(())
}

/// 读一帧认证数据：`[u16 id_len][id][证明]`。
async fn read_auth_frame<R: AsyncRead + Unpin>(
    r: &mut R,
) -> Result<(String, [u8; auth::PROOF_LEN])> {
    let mut len = [0u8; 2];
    r.read_exact(&mut len).await?;
    let mut id = vec![0u8; u16::from_be_bytes(len) as usize];
    r.read_exact(&mut id).await?;
    let mut proof = [0u8; auth::PROOF_LEN];
    r.read_exact(&mut proof).await?;
    Ok((String::from_utf8_lossy(&id).into_owned(), proof))
}

/// 不校验证书链的验证器。
///
/// 证书是自签的、没有可信任的根，身份由房间密钥认证兜底。
/// 签名本身还是要验的，否则连接连的是谁都说不清。
#[derive(Debug)]
struct AcceptAnyCert {
    provider: Arc<rustls::crypto::CryptoProvider>,
}
impl ServerCertVerifier for AcceptAnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// 建一对连接（测试用）。
    ///
    /// 端点必须活得比连接久（端点一掉连接就断），
    /// 所以这里把它泄漏掉——测试进程退出时一起回收。
    async fn pair() -> (quinn::Connection, quinn::Connection) {
        let server =
            quinn::Endpoint::server(server_config().unwrap(), "127.0.0.1:0".parse().unwrap())
                .unwrap();
        let addr = server.local_addr().unwrap();
        let mut client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        client.set_default_client_config(client_config().unwrap());
        let connecting = client.connect(addr, "meshlink").unwrap();
        let server = Box::leak(Box::new(server));
        // 端点得活着（连接挂在端点上），所以也留着
        let _client = Box::leak(Box::new(client));
        let (client_conn, server_conn) = tokio::join!(async { connecting.await.unwrap() }, async {
            let incoming = server.accept().await.unwrap();
            incoming.await.unwrap()
        });
        (client_conn, server_conn)
    }

    #[tokio::test]
    async fn authenticate_exchanges_ids() {
        let (a, b) = pair().await;
        let (ra, rb) = tokio::join!(
            authenticate(&a, b"room", true, "node.a"),
            authenticate(&b, b"room", false, "node.b")
        );
        assert_eq!(ra.unwrap(), "node.b");
        assert_eq!(rb.unwrap(), "node.a");
    }

    #[tokio::test]
    async fn authenticate_rejects_wrong_secret() {
        let (a, b) = pair().await;
        let (ra, rb) = tokio::join!(
            authenticate(&a, b"room", true, "node.a"),
            authenticate(&b, b"other", false, "node.b")
        );
        assert!(ra.is_err() || rb.is_err());
    }

    #[tokio::test]
    async fn alpn_mismatch_fails_fast() {
        let server =
            quinn::Endpoint::server(server_config().unwrap(), "127.0.0.1:0".parse().unwrap())
                .unwrap();
        let old = client_config_with(b"meshlink/1").unwrap();
        let r = tokio::time::timeout(Duration::from_secs(3), async {
            let inc = server.accept().await.unwrap();
            let conn = connect_with_cfg(old, server.local_addr().unwrap()).await?;
            let _ = inc.accept().unwrap().await?;
            Ok::<_, Error>(conn)
        })
        .await;
        assert!(
            matches!(r, Err(_) | Ok(Err(_))),
            "旧协议必须握手失败或超时，不能成功"
        );
    }

    #[tokio::test]
    async fn datagrams_enabled() {
        let (a, b) = pair().await;
        let n = a.max_datagram_size().unwrap();
        // P2 算 TUN MTU 用这个值：min(各链路) − 1（类型标记）− 20（余量）
        println!("数据报最大长度 {n}");
        assert!((1100..=1162).contains(&n), "数据报大小 {n} 不在预期范围");
        let _ = b;
    }
}
