//! 端口隧道：把本地 TCP 连接搬到 QUIC 流上。
//!
//! 远程桌面只是这条隧道的一个用途——凡是 TCP 能做的事都能搬：
//!
//! * `mstsc 127.0.0.1:13389` → 隧道 → 对端的 `127.0.0.1:3389`（Windows 远程桌面）
//! * SSH / 数据库 / 任意自建服务，改一下目标端口即可
//!
//! 之后要做「自定义端口映射」「异地组网」，也是在这一层加东西：
//! 隧道已经跑在 P2P 直连上，加一种转发类型不需要再动打洞。
//!
//! ## 首部：目标地址在**对端**解析
//!
//! 一条隧道流是「本地 TCP ↔ QUIC 双向流」，首部（[`crate::stream`]）里带着
//! **目标地址**：
//!
//! ```text
//!   [0x01 类型标记][u16 host_len 大端][host（UTF-8 字节）][u16 port 大端]
//! ```
//!
//! 发送端（本机有转发规则的那一半）把目标写进首部，接收端（对端）读首部、
//! **在它自己那台机器上**把目标解析出来再连。所以：
//!
//! * A 端 `forward add 127.0.0.1:13389 <B> 127.0.0.1:19999` 表示
//!   「连 A 的 13389 → 流量走到 B → B 去连它自己的 127.0.0.1:19999」；
//! * **B 端不需要为这件事再配一条转发** —— B 只需要「接隧道」的那一半
//!   （[`accept_tunnel`]），而这半边与本机有没有转发规则无关。
//!
//! ## 两半
//!
//! * **发送半**：[`open_tunnel`]（开流 + 写首部）与 [`forward_tunnel`]
//!   （开流 + 写首部 + 双向搬运）。
//! * **接收半**：[`serve_tunnel`]（读首部 → 连目标 → 双向搬运）与
//!   [`accept_tunnel`]（接收循环：对端开来的每条流都起一个任务照上面处理）。
//!
//! **core 里只有这一份隧道实现** —— 守护进程（`meshlink forward add`）
//! 只负责「监听 TCP、找链路、调度」，搬运字节的事全在这儿。

use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

use crate::error::{Error, Result};
use crate::stream::{read_preamble, read_preamble_body, read_tag_raw, write_preamble, Preamble};

pub use crate::stream::{read_tag, write_tag, TAG_DESKTOP, TAG_IP, TAG_PROBE, TAG_TCP};

/// 「串流远程桌面流」的处理器。
///
/// **为什么要用钩子而不是直接在 core 里判**：core 不能依赖 daemon
/// （依赖方向反了）。守护进程把一个闭包传进来，core 只管「读到 `0x04`
/// 就把这条流交给它」。
///
/// 闭包收到的是**整条双向流**（写半部 + 读半部）：接管之后，
/// core 不再解析这条流里的任何东西。
pub type DesktopStreamHandler =
    Arc<dyn Fn(u8, quinn::SendStream, quinn::RecvStream) -> bool + Send + Sync>;

// ------------------------------------------------------------------ //
// 入站隧道的目标许可策略
// ------------------------------------------------------------------ //

/// **入站**隧道允许连的目标（**接收侧**决定）。
///
/// ## 为什么要有它
///
/// 隧道首部里的目标地址是**发送侧**写的，接收侧照着连。于是房间里任何
/// 一台设备都能让本机去连**任意它能访问的地址** —— 路由器管理页（`192.168.1.1`）、
/// NAS、内网服务……等于把本机变成了进内网的跳板。
///
/// 端到端加密挡不住这个：QUIC 里传的是密文，但**连不连那个目标**是接收侧
/// 自己的决定，攻击者不需要看内容。
///
/// ## 默认是「只允许回环」
///
/// 文档里写的用法（`mstsc 127.0.0.1:13389` → 对端的 `127.0.0.1:3389`）
/// 目标就在回环上，默认策略**不影响它**。要访问对端局域网里的东西，
/// 由**对端的主人**显式放开（[`TargetPolicy::Allow`] / [`TargetPolicy::All`]）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TargetPolicy {
    /// 只允许回环地址（`127.0.0.0/8`、`::1`）—— **默认**。
    #[default]
    LoopbackOnly,
    /// 允许指定的地址段（`(地址, 前缀长度)`）。
    Allow(Vec<(IpAddr, u8)>),
    /// 全允许（用户显式打开才能用）。
    All,
}

impl TargetPolicy {
    /// 解析命令行 / 配置里的写法：
    ///
    /// * `loopback`（默认）—— 只允许回环；
    /// * `all` —— 全允许；
    /// * `allow:127.0.0.1,10.0.0.0/8,192.168.1.10` —— 允许列表。
    ///
    /// **解析不出来就返回 `None`**（调用方要报错，别默默退回默认值 ——
    /// 那样用户以为放开了、实际没放开）。
    pub fn parse(raw: &str) -> Option<Self> {
        let text = raw.trim();
        if text.is_empty() {
            return None;
        }
        if text.eq_ignore_ascii_case("loopback") {
            return Some(TargetPolicy::LoopbackOnly);
        }
        if text.eq_ignore_ascii_case("all") {
            return Some(TargetPolicy::All);
        }
        let list = text.strip_prefix("allow:")?;
        let mut allowed = Vec::new();
        for item in list.split(',') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            allowed.push(parse_network(item)?);
        }
        if allowed.is_empty() {
            return None;
        }
        Some(TargetPolicy::Allow(allowed))
    }

    /// 显示用的写法（与 [`TargetPolicy::parse`] 互逆）。
    pub fn as_string(&self) -> String {
        match self {
            TargetPolicy::LoopbackOnly => "loopback".to_string(),
            TargetPolicy::All => "all".to_string(),
            TargetPolicy::Allow(list) => {
                let mut parts = Vec::with_capacity(list.len());
                for (addr, prefix) in list {
                    parts.push(match prefix {
                        32 => addr.to_string(),
                        128 => addr.to_string(),
                        other => format!("{addr}/{other}"),
                    });
                }
                format!("allow:{}", parts.join(","))
            }
        }
    }

    /// 这个目标允许连吗。
    ///
    /// **判的是解析后的地址**（域名先解析成 IP 再判）——
    /// 否则「`allow:evil.example.com`」这种写法会被绕过。
    pub fn allows(&self, addr: IpAddr) -> bool {
        match self {
            TargetPolicy::LoopbackOnly => addr.is_loopback(),
            TargetPolicy::All => true,
            TargetPolicy::Allow(list) => list
                .iter()
                .any(|(net, prefix)| in_network(addr, *net, *prefix)),
        }
    }
}

/// 共享的策略（接收侧可能要在运行中改它）。
pub type SharedPolicy = Arc<RwLock<TargetPolicy>>;

/// 建一个共享策略。
pub fn shared_policy(policy: TargetPolicy) -> SharedPolicy {
    Arc::new(RwLock::new(policy))
}

/// 解析 `10.0.0.0/8` 或 `192.168.1.10`（不带前缀就是 /32 或 /128）。
fn parse_network(raw: &str) -> Option<(IpAddr, u8)> {
    let (addr_part, prefix_part) = match raw.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (raw, None),
    };
    let addr: IpAddr = addr_part.parse().ok()?;
    let max = if addr.is_ipv4() { 32 } else { 128 };
    let prefix = match prefix_part {
        Some(p) => {
            let value: u8 = p.parse().ok()?;
            if value > max {
                return None;
            }
            value
        }
        None => max,
    };
    Some((addr, prefix))
}

/// 地址在不在这个网段里。
fn in_network(addr: IpAddr, net: IpAddr, prefix: u8) -> bool {
    match (addr, net) {
        (IpAddr::V4(addr), IpAddr::V4(net)) => {
            let mask = v4_mask(prefix);
            u32::from(addr) & mask == u32::from(net) & mask
        }
        (IpAddr::V6(addr), IpAddr::V6(net)) => {
            let mask = v6_mask(prefix);
            u128::from(addr) & mask == u128::from(net) & mask
        }
        // v4 与 v6 不混。
        _ => false,
    }
}

/// IPv4 的前缀掩码。
fn v4_mask(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    }
}

/// IPv6 的前缀掩码。
fn v6_mask(prefix: u8) -> u128 {
    if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - prefix)
    }
}

/// 便捷构造：回环策略。
pub fn loopback_policy() -> TargetPolicy {
    TargetPolicy::LoopbackOnly
}

/// 一条 QUIC 双向流，包装成 `AsyncRead + AsyncWrite`，方便直接和 TCP 对拷。
pub struct BiStream {
    send: quinn::SendStream,
    recv: quinn::RecvStream,
}

impl BiStream {
    /// 把 QUIC 的两半拼成一条双向流。
    pub fn new(send: quinn::SendStream, recv: quinn::RecvStream) -> Self {
        Self { send, recv }
    }
}

impl AsyncRead for BiStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        AsyncRead::poll_read(Pin::new(&mut self.recv), cx, buf)
    }
}

impl AsyncWrite for BiStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        AsyncWrite::poll_write(Pin::new(&mut self.send), cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<std::io::Result<()>> {
        AsyncWrite::poll_flush(Pin::new(&mut self.send), cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<std::io::Result<()>> {
        AsyncWrite::poll_shutdown(Pin::new(&mut self.send), cx)
    }
}

// ------------------------------------------------------------------ //
// 发送半
// ------------------------------------------------------------------ //

/// 开一条隧道流并把首部（目标地址）写进去。
///
/// 返回的流可以直接和本地 TCP 对拷（[`forward_tunnel`] 就是这么干的）。
pub async fn open_tunnel(conn: &quinn::Connection, preamble: &Preamble) -> Result<BiStream> {
    let (mut send, recv) = conn
        .open_bi()
        .await
        .map_err(|err| Error::Other(format!("开隧道流失败：{err}")))?;
    write_preamble(&mut send, preamble)
        .await
        .map_err(|err| Error::Other(format!("写隧道流首部失败：{err}")))?;
    Ok(BiStream::new(send, recv))
}

/// 发送半：一条本地连接 → 一条隧道流（开流、写首部、双向搬运）。
///
/// `local` 是本地那侧的连接（通常是 `tokio::net::TcpStream`），
/// 首部里的目标**在隧道对端那台机器上**解析。
pub async fn forward_tunnel<L>(
    conn: &quinn::Connection,
    mut local: L,
    preamble: &Preamble,
) -> Result<()>
where
    L: AsyncRead + AsyncWrite + Unpin,
{
    let mut stream = open_tunnel(conn, preamble).await?;
    tokio::io::copy_bidirectional(&mut local, &mut stream)
        .await
        .map_err(|err| Error::Other(format!("隧道结束：{err}")))?;
    Ok(())
}

// ------------------------------------------------------------------ //
// 接收半
// ------------------------------------------------------------------ //

/// 接收半：读首部 → 连目标 → 双向搬运。
///
/// 目标在**本机**（隧道对端那台机器）解析。
///
/// `policy` 决定**允许连哪些目标**（见 [`TargetPolicy`]）——
/// 默认只允许回环，对端不能借隧道把本机变成进内网的跳板。
pub async fn serve_tunnel<S>(mut stream: S, policy: &SharedPolicy) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let preamble = read_preamble(&mut stream).await?;
    serve_tunnel_to(stream, &preamble, policy).await
}

/// 接收半（首部已经读出来了）：连目标 → 双向搬运。
pub async fn serve_tunnel_to<S>(
    mut stream: S,
    preamble: &Preamble,
    policy: &SharedPolicy,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let target = resolve_target(&preamble.host, preamble.port).await?;
    // **许可校验在解析之后**：域名先解析成 IP 再判，
    // 否则「允许某个域名」会被解析到别处绕过。
    let allowed = policy
        .read()
        .map(|policy| policy.allows(target.ip()))
        .unwrap_or(false);
    if !allowed {
        return Err(Error::Other(format!(
            "目标 {target} 不在允许范围内（本机只允许 {}）",
            policy
                .read()
                .map(|policy| policy.as_string())
                .unwrap_or_else(|_| "未知".to_string())
        )));
    }
    let mut tcp = TcpStream::connect(target)
        .await
        .map_err(|err| Error::Other(format!("连不上目标 {target}：{err}")))?;
    tokio::io::copy_bidirectional(&mut tcp, &mut stream)
        .await
        .map_err(|err| Error::Other(format!("隧道结束：{err}")))?;
    Ok(())
}

/// 接收循环：对端开来的每条流都读首部、连目标、双向搬运。
///
/// 一条 TCP 连接对应一条 QUIC 流，RDP 的多条 TCP 连接自然就是多条流。
///
/// 流的首字节是流类型标记：
///
/// * TCP 隧道（`0x01`）：读首部里的目标地址，连过去搬字节；
/// * 测速（`0x03`）：只收字节、回一个字节数；
/// * 串流远程桌面（`0x04`）：交给 `desktop` 处理器（不给处理器就丢掉这条流）。
///
/// 别的类型（以后是 IP 包）直接丢掉那条流 —— **不影响别的流**。
///
/// `desktop` 是**可选的**：不给就没有串流能力，收到 `0x04` 只会丢掉那条流
/// （旧版本守护进程就是这个行为）。
pub async fn accept_tunnel(
    conn: quinn::Connection,
    policy: SharedPolicy,
    desktop: Option<DesktopStreamHandler>,
) -> Result<()> {
    loop {
        let (send, mut recv) = conn.accept_bi().await.map_err(Error::from)?;
        // **先读流类型标记**，按类型分流：
        // * 测速流（0x03）：只收字节、回一个字节数 —— **不连任何目标**
        //   （所以不经过本机的入站隧道策略：那套策略管的是「对端能借本机连哪些地址」）；
        // * TCP 隧道（0x01）：读首部里的目标地址，连过去搬字节。
        let tag = match read_tag_raw(&mut recv).await {
            Ok(tag) => tag,
            Err(err) => {
                tracing::warn!("对端发来的流读不出类型标记：{err}");
                let _ = recv.stop(0u32.into());
                continue;
            }
        };
        if tag == crate::stream::TAG_PROBE {
            tokio::spawn(async move {
                match crate::probe::serve(recv, send).await {
                    Ok(total) => tracing::debug!("测速流：收到 {total} 字节"),
                    Err(err) => tracing::warn!("测速流失败：{err}"),
                }
            });
            continue;
        }
        if tag == crate::stream::TAG_DESKTOP || tag == crate::stream::TAG_DESKTOP_CONTROL {
            // 串流远程桌面：整条流交给处理器（core 不再解析里面的东西）。
            //
            // **流类型标记一起交给处理器**：主流（0x04）走视频桥，
            // 控制流（0x05）走控制桥 —— 处理器据此分开接。
            let Some(handler) = desktop.clone() else {
                tracing::warn!("对端发来了串流流，但这台机器没有串流能力，丢掉");
                let _ = recv.stop(0u32.into());
                continue;
            };
            tokio::spawn(async move {
                handler(tag, send, recv);
            });
            continue;
        }
        if tag != crate::stream::TAG_TCP {
            tracing::warn!("对端发来的流类型不认识（0x{tag:02X}），丢掉");
            let _ = recv.stop(0u32.into());
            continue;
        }
        // 首部：目标地址（不认就丢这条流）。
        let preamble = match read_preamble_body(&mut recv).await {
            Ok(preamble) => preamble,
            Err(err) => {
                tracing::warn!("对端发来的隧道流不认：{err}");
                let _ = recv.stop(0u32.into());
                continue;
            }
        };
        let stream = BiStream::new(send, recv);
        let policy = policy.clone();
        tokio::spawn(async move {
            match serve_tunnel_to(stream, &preamble, &policy).await {
                Ok(()) => tracing::info!("隧道流已接到 {}", preamble.target()),
                Err(err) => tracing::warn!("隧道流失败：{err}"),
            }
        });
    }
}

// ------------------------------------------------------------------ //
// 目标解析
// ------------------------------------------------------------------ //

/// 把「主机 + 端口」解析成能连的地址（域名要解析一次）。
///
/// IP 文本直接用；域名走一次 DNS（**在对端那台机器上**解析）。
pub async fn resolve_target(host: &str, port: u16) -> Result<SocketAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    let mut addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|err| Error::Other(format!("解析目标 {host}:{port} 失败：{err}")))?;
    addrs
        .next()
        .ok_or_else(|| Error::Other(format!("目标 {host}:{port} 解析不出地址")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// 起一个本地回显服务，返回它的地址。
    async fn echo_server() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            loop {
                let n = tcp.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                tcp.write_all(&buf[..n]).await.unwrap();
                tcp.flush().await.unwrap();
            }
        });
        addr
    }

    /// 建一对 QUIC 连接（测试用）。
    ///
    /// 端点必须活得比连接久（端点一掉连接就断），所以泄漏掉它。
    async fn pair() -> (quinn::Connection, quinn::Connection) {
        let server = quinn::Endpoint::server(
            crate::quic::server_config().unwrap(),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let addr = server.local_addr().unwrap();
        let mut client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        client.set_default_client_config(crate::quic::client_config().unwrap());
        let connecting = client.connect(addr, "meshlink").unwrap();
        let server = Box::leak(Box::new(server));
        let _client = Box::leak(Box::new(client));
        let (client_conn, server_conn) = tokio::join!(async { connecting.await.unwrap() }, async {
            let incoming = server.accept().await.unwrap();
            incoming.await.unwrap()
        });
        (client_conn, server_conn)
    }

    /// 隧道：首部之后的字节原样搬到目标，目标的回程也原样回来。
    #[tokio::test]
    async fn tunnel_carries_bytes_to_the_target() {
        let target = echo_server().await;

        // 隧道流：一对内存管道（模拟 QUIC 双向流）。
        let (mut client, server_stream) = tokio::io::duplex(1024);
        let payload = b"hello tunnel";
        client
            .write_all(
                &crate::stream::encode_preamble(&target.ip().to_string(), target.port()).unwrap(),
            )
            .await
            .unwrap();
        client.write_all(payload).await.unwrap();
        client.flush().await.unwrap();

        // 接收半：读首部 → 连目标 → 双向搬。
        let policy = shared_policy(TargetPolicy::LoopbackOnly);
        let handle = tokio::spawn(async move {
            serve_tunnel(server_stream, &policy).await.unwrap();
        });

        // 回程：目标收到什么，原样回来。
        let mut got = vec![0u8; payload.len()];
        client.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, payload);

        // 收摊。
        client.shutdown().await.unwrap();
        handle.await.unwrap();
    }

    /// 隧道：目标连不上 → 明确报错。
    #[tokio::test]
    async fn tunnel_reports_unreachable_target() {
        // 找一个没人听的端口。
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = listener.local_addr().unwrap();
        drop(listener);

        let preamble = Preamble::from_addr(target).unwrap();
        let policy = shared_policy(TargetPolicy::LoopbackOnly);
        let err = serve_tunnel_to(tokio::io::duplex(16).0, &preamble, &policy)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("连不上目标"), "unexpected: {err}");
    }

    /// 隧道：首部不认（类型标记不对）→ 报错。
    #[tokio::test]
    async fn tunnel_rejects_a_foreign_stream_type() {
        let (mut client, server_stream) = tokio::io::duplex(1024);
        client.write_all(&[TAG_IP, 0x00, 0x00]).await.unwrap();
        let policy = shared_policy(TargetPolicy::LoopbackOnly);
        let err = serve_tunnel(server_stream, &policy).await.unwrap_err();
        assert!(
            err.to_string().contains("不是 TCP 隧道流"),
            "unexpected: {err}"
        );
    }

    /// 真链路：开一条 QUIC 流走隧道，首部里的目标在**对端**解析、字节原样过去。
    #[tokio::test]
    async fn quic_tunnel_carries_bytes_end_to_end() {
        let target = echo_server().await;
        let (client, server) = pair().await;

        // 接收半：接对端开来的流。
        let policy = shared_policy(TargetPolicy::LoopbackOnly);
        let acceptor = tokio::spawn(async move {
            let _ = accept_tunnel(server, policy, None).await;
        });

        // 发送半：本地连接 ↔ 隧道流。
        let (mut local_a, local_b) = tokio::io::duplex(1024);
        let preamble = Preamble::from_addr(target).unwrap();
        let forwarder = tokio::spawn(async move {
            forward_tunnel(&client, local_b, &preamble).await.unwrap();
        });

        let payload = b"hello quic tunnel";
        local_a.write_all(payload).await.unwrap();
        local_a.flush().await.unwrap();
        let mut got = vec![0u8; payload.len()];
        local_a.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, payload);

        // 收摊。
        local_a.shutdown().await.unwrap();
        acceptor.abort();
        let _ = forwarder.await;
    }

    // ---------------------------------------------------------------- //
    // 目标许可策略
    // ---------------------------------------------------------------- //

    /// 默认只允许回环。
    #[test]
    fn 默认策略只允许回环() {
        let policy = TargetPolicy::default();
        assert_eq!(policy, TargetPolicy::LoopbackOnly);
        assert!(policy.allows("127.0.0.1".parse().unwrap()));
        assert!(policy.allows("::1".parse().unwrap()));
        assert!(!policy.allows("192.168.1.1".parse().unwrap()));
        assert!(!policy.allows("10.0.0.5".parse().unwrap()));
        assert!(!policy.allows("0.0.0.0".parse().unwrap()));
    }

    /// 允许列表：精确地址与网段都认。
    #[test]
    fn 允许列表认精确地址与网段() {
        let policy = TargetPolicy::parse("allow:192.168.1.10,10.0.0.0/8").unwrap();
        assert!(policy.allows("192.168.1.10".parse().unwrap()));
        assert!(!policy.allows("192.168.1.11".parse().unwrap()));
        assert!(policy.allows("10.1.2.3".parse().unwrap()));
        assert!(!policy.allows("11.1.2.3".parse().unwrap()));
    }

    /// 写法解析：认得三种形式，认不出来就返回 `None`（不默默退回默认）。
    #[test]
    fn 写法解析认得三种形式() {
        assert_eq!(
            TargetPolicy::parse("loopback"),
            Some(TargetPolicy::LoopbackOnly)
        );
        assert_eq!(TargetPolicy::parse("all"), Some(TargetPolicy::All));
        assert!(TargetPolicy::parse("allow:10.0.0.0/8").is_some());
        // 认不出来的写法一律 `None`。
        assert_eq!(TargetPolicy::parse(""), None);
        assert_eq!(TargetPolicy::parse("allow:"), None);
        assert_eq!(TargetPolicy::parse("allow:不是地址"), None);
        assert_eq!(TargetPolicy::parse("allow:10.0.0.0/99"), None);
        assert_eq!(TargetPolicy::parse("随便写"), None);
    }

    /// 写法与显示互逆（配置要能存下来再读回去）。
    #[test]
    fn 写法与显示互逆() {
        for raw in ["loopback", "all", "allow:10.0.0.0/8", "allow:192.168.1.10"] {
            let policy = TargetPolicy::parse(raw).unwrap();
            let text = policy.as_string();
            let again = TargetPolicy::parse(&text).unwrap();
            assert_eq!(policy, again, "{raw} → {text}");
        }
    }

    /// **安全上的关键一条**：目标不在允许范围内时，隧道**不连**，
    /// 而且错误里说清楚是哪个目标被拒了。
    #[tokio::test]
    async fn 目标不在允许范围内时不连() {
        // 目标是个真的回环服务（会被允许策略挡住，但确实在监听）。
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = listener.local_addr().unwrap();
        drop(listener);

        // 只允许「全允许」以外的东西：用 Allow 列一个别的网段。
        let policy = shared_policy(TargetPolicy::parse("allow:10.0.0.0/8").unwrap());
        let preamble = Preamble::from_addr(target).unwrap();
        let err = serve_tunnel_to(tokio::io::duplex(16).0, &preamble, &policy)
            .await
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("不在允许范围内"), "unexpected: {text}");
        assert!(
            text.contains(&target.to_string()),
            "要说清是哪个目标：{text}"
        );
    }
}
