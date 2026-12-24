//! UDP 中继：两端报到后互相转发。
//!
//! 转发出去的包源地址是中继 socket 自己的地址，两端看到的「对端」始终是中继，
//! 这样 QUIC 的连接迁移、路径验证都不受影响（和 TURN 的行为一致）。
//!
//! 端到端加密还在 QUIC 里，服务器看不到内容。
//!
//! 现在是**一组**端口（默认 7001 + 7011–7017）：房间里的节点两两成链路，
//! 每条链路固定用一个端口（端口由 [`crate::rendezvous::Directory`] 按边着色分配），
//! 这样每个 peer 的中继别名地址天然唯一，交换板不会把两个 peer 搞混。
//! 每个端口一个任务、一个会话表。

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;

use crate::proto;

/// 中继会话多久没包就回收。
pub const RELAY_TTL: Duration = Duration::from_secs(60);

/// 一个中继端口上最多同时有多少条边会话。
///
/// **必须有上限**：会话表是按「中继键」建的，键是来报到的报文里带的 ——
/// 没有上限的话，构造一批不同的键就能把内存吃光。
pub const MAX_SESSIONS: usize = 64;

/// 同一个源地址每秒最多能发多少条 `/L` 报到。
///
/// 正常客户端是 **2 条/秒**（每 500 ms 一次）。给 8 条的余量，
/// 超出就丢（不报错、不断开）。
const REG_PER_SEC: u32 = 8;

/// 换 IP 的宽限期：旧地址安静超过这么久，就认新地址。
///
/// **为什么要这个**：对端换了网络（Wi-Fi → 蜂窝）时它的公网 IP 变了，
/// 这时新的 `/L` 报到不该被当成「冒充」拒掉 —— 但也不能立刻放行
/// （那正是冒充者做的事）。
const IP_CHANGE_GRACE: Duration = Duration::from_secs(10);

/// 校验「这条边是不是真的分到了这个端口」。
///
/// **为什么要校验**：中继的 `/L` 报到原来**谁发都认** —— 知道中继键
/// （`房间|小 id|大 id`）的人就能顶掉已登记的地址，把这对节点的流量引走
/// （QUIC 是加密的，机密性不破，但可用性被破坏）。
///
/// 中继端口是会合服务器**按边分配**的，所以中继可以问一句：
/// 「这条边真的是我的吗」。会合服务器与中继在同一个进程里，
/// 查的是同一份端口分配表。
pub trait EdgeCheck: Send + Sync + 'static {
    /// 这条中继键是不是分到了 `port` 这个端口。
    fn check<'a>(
        &'a self,
        key: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>>;
}

/// 不校验（测试与单机场景用）。
pub struct AllowAnyEdge;

impl EdgeCheck for AllowAnyEdge {
    fn check<'a>(
        &'a self,
        _key: &'a str,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async { true })
    }
}

/// 中继里的一对端点。
#[derive(Debug)]
struct RelaySession {
    /// 发起端（QUIC 客户端）：地址 + 它最后一次露面的时刻。
    dialer: Option<(SocketAddr, Instant)>,
    /// 接收端（QUIC 服务端）：地址 + 它最后一次露面的时刻。
    listener: Option<(SocketAddr, Instant)>,
    paired: bool,
    last_seen: Instant,
}

impl Default for RelaySession {
    fn default() -> Self {
        Self {
            dialer: None,
            listener: None,
            paired: false,
            last_seen: Instant::now(),
        }
    }
}

/// 中继的转发计数。
///
/// 测试用它确认「切到直连之后，中继上不再有这条连接的包」——
/// 回环里走中继和走直连延迟一样，只有中继的转发量能暴露「有一端还走中继」。
#[derive(Debug, Default)]
pub struct RelayStats {
    /// 转发出去的数据报个数（`/L` 报到不算）。
    forwarded: AtomicU64,
}

impl RelayStats {
    /// 转发出去的数据报个数。
    pub fn forwarded(&self) -> u64 {
        self.forwarded.load(Ordering::Relaxed)
    }
}

/// UDP 中继：两端报到后互相转发（不统计转发量）。
pub async fn serve(socket: Arc<UdpSocket>) {
    serve_counted(socket, Arc::new(RelayStats::default())).await;
}

/// UDP 中继：两端报到后互相转发，转发量记进 `stats`。
pub async fn serve_counted(socket: Arc<UdpSocket>, stats: Arc<RelayStats>) {
    serve_checked(socket, stats, Arc::new(AllowAnyEdge)).await;
}

/// UDP 中继：两端报到后互相转发，**并校验每条边是不是真的分到了这个端口**。
pub async fn serve_checked(
    socket: Arc<UdpSocket>,
    stats: Arc<RelayStats>,
    checker: Arc<dyn EdgeCheck>,
) {
    let mut sessions: HashMap<String, RelaySession> = HashMap::new();
    // 源地址 → 会话键：用来把后续的数据包路由到对端
    let mut by_addr: HashMap<SocketAddr, String> = HashMap::new();
    // 报到限速：源地址 → (本秒计数, 本秒起点)。
    let mut reg_rate: HashMap<SocketAddr, (u32, Instant)> = HashMap::new();
    // **缓冲区必须能装下最大的 UDP 数据报**（65535 字节）。
    //
    // **为什么不能是 2048**：UDP 数据报的上界本来就是 65535 字节，
    // `recv_from` 的缓冲区比数据报小的话会**静默截断**（`recvmsg` 不带 `MSG_TRUNC`，
    // 既不报错也不告警），对端收到的是残包 → 校验失败 → 整包丢掉。
    // 2048 这个值是当年随手写的，**只因为 meshlink 自己的 QUIC 包都 ≤ 1472 字节
    // 才没出事** —— 中继是「对端发什么就转什么」的通用转发，
    // 不该替对端的报文大小做假设。
    //
    // **代价可以忽略**：一个中继端口一个 64 KiB 缓冲，端口组一共十来个。
    let mut buf = vec![0u8; 65_535];
    // 本端口自己的端口号（校验用；绑定 0 端口时以实际绑定的为准）。
    let port = socket.local_addr().map(|addr| addr.port()).unwrap_or(0);

    loop {
        // 定期回收
        let now = Instant::now();
        sessions.retain(|key, s| {
            if now.duration_since(s.last_seen) > RELAY_TTL {
                tracing::info!("中继会话 {key} 超时回收");
                for addr in [s.dialer, s.listener].into_iter().flatten() {
                    by_addr.remove(&addr.0);
                }
                false
            } else {
                true
            }
        });
        // 限速表也要清（不然源地址越积越多）。
        reg_rate.retain(|_, (_, since)| now.duration_since(*since) < Duration::from_secs(2));

        let (n, from) = match socket.recv_from(&mut buf).await {
            Ok(v) => v,
            // 之前的客户端进程退出后，内核会回一个 ICMP「端口不可达」，
            // 在 Windows 上表现为下一次收包报 10054。这是正常现象，忽略即可。
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
            Err(e) => {
                tracing::warn!("中继端口读取失败：{e}");
                continue;
            }
        };
        let text = proto::text_of(&buf[..n]);
        let fields: Vec<&str> = text.split_whitespace().collect();

        if fields.len() == 3 && fields[0] == "/L" {
            let key = fields[1].to_string();
            let dialer = fields[2] == "d";

            // **报到限速**：正常客户端 2 条/秒；超了就丢（不报错、不断开）。
            {
                let entry = reg_rate.entry(from).or_insert((0, Instant::now()));
                if entry.1.elapsed() >= Duration::from_secs(1) {
                    *entry = (0, Instant::now());
                }
                entry.0 += 1;
                if entry.0 > REG_PER_SEC {
                    continue;
                }
            }

            // **这条边真的是这个端口的吗**：端口是会合服务器按边分配的，
            // 不是分配给本端口的键一律不认（防住「知道中继键就顶掉别人」）。
            if !checker.check(&key, port).await {
                tracing::warn!("中继 {key} 的报到被拒：这条边不归本端口（{port}）管");
                continue;
            }

            // **会话数有上限**：键是报文里带的，没有上限就能把内存吃光。
            if !sessions.contains_key(&key) && sessions.len() >= MAX_SESSIONS {
                tracing::warn!("中继会话数已到上限（{MAX_SESSIONS}），不收新的了");
                continue;
            }

            let now = Instant::now();
            let session = sessions.entry(key.clone()).or_default();
            let slot = if dialer {
                &mut session.dialer
            } else {
                &mut session.listener
            };
            // **换 IP 要当心**：同一个键、换个 IP 来报到 —— 可能是冒充者
            // （它知道中继键就能试着顶掉真的那一端）。
            // 但对端**换了网络**时 IP 真的会变 —— 那时它的旧地址已经安静了
            // （超过宽限期），就认新地址。
            //
            // **端口变了不算换 IP**（NAT 重绑定、进程重启换端口），
            // 那种情况直接认 —— 对端确实还是它。
            if let Some((old, seen_at)) = *slot {
                if old.ip() != from.ip() && seen_at.elapsed() < IP_CHANGE_GRACE {
                    tracing::warn!(
                        "中继 {key} 的报到被拒：地址从 {old} 换成了 {from}，而旧地址还很活跃"
                    );
                    continue;
                }
            }
            // 旧地址的映射要撤掉（不然老地址上的包还会被转给对端）。
            if let Some((old, _)) = *slot {
                if old != from {
                    by_addr.remove(&old);
                }
            }
            *slot = Some((from, now));
            by_addr.insert(from, key.clone());
            session.last_seen = now;

            if let (Some((dialer, _)), Some((listener, _))) = (session.dialer, session.listener) {
                if session.paired {
                    continue;
                }
                session.paired = true;
                tracing::info!("中继 {key} 两端凑齐：{dialer} ↔ {listener}");
                // 两边一起通知：免得先收到的一端把对方的首包当成无关报文
                if let Some((d, _)) = session.dialer {
                    let _ = socket.send_to(&proto::pad("/LK"), d).await;
                }
                if let Some((l, _)) = session.listener {
                    let _ = socket.send_to(&proto::pad("/LK"), l).await;
                }
            }
            continue;
        }

        // 其余的包：按源地址找到会话，转发给对端
        if let Some(key) = by_addr.get(&from).cloned() {
            if let Some(session) = sessions.get_mut(&key) {
                session.last_seen = Instant::now();
                let target = match (session.dialer, session.listener) {
                    (Some((d, _)), Some((l, _))) => {
                        if from == d {
                            Some(l)
                        } else if from == l {
                            Some(d)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(target) = target {
                    let _ = socket.send_to(&buf[..n], target).await;
                    stats.forwarded.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    #[tokio::test]
    async fn 中继能在两端之间转发() {
        let relay = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let relay_addr = relay.local_addr().unwrap();
        tokio::spawn(serve(relay.clone()));

        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();

        // 两端报到
        a.send_to(&proto::pad("/L key1 d"), relay_addr)
            .await
            .unwrap();
        b.send_to(&proto::pad("/L key1 l"), relay_addr)
            .await
            .unwrap();

        // 两端都要收到 /LK
        let mut buf = vec![0u8; 64];
        for sock in [&a, &b] {
            let (n, _) = timeout(Duration::from_secs(5), sock.recv_from(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(proto::text_of(&buf[..n]), "/LK");
        }

        // 之后的数据包互相转发
        a.send_to(b"hello", relay_addr).await.unwrap();
        let (n, from) = timeout(Duration::from_secs(5), b.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..n], b"hello");
        assert_eq!(from, relay_addr, "转发出去的包源地址是中继自己");
    }

    /// 校验器：只认白名单里的键。
    struct OnlyKeys(Vec<&'static str>);

    impl EdgeCheck for OnlyKeys {
        fn check<'a>(
            &'a self,
            key: &'a str,
            _port: u16,
        ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
            let allowed = self.0.contains(&key);
            Box::pin(async move { allowed })
        }
    }

    /// **不归本端口的键一律不认**。
    ///
    /// 中继端口是会合服务器按边分配的：不是分配给本端口的边，
    /// 它的两端不该在这个端口上报到（否则知道中继键的人可以往
    /// 任意端口灌会话，把内存吃光）。
    /// **大报文要原样转发**（UDP 数据报最大能到 65535 字节）。
    ///
    /// 缓冲区比数据报小的话，`recv_from` 会**静默截断** → 对端收到残包 →
    /// 校验失败 → 整包丢掉。
    #[tokio::test]
    async fn 大报文要原样转发() {
        let relay = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let relay_addr = relay.local_addr().unwrap();
        tokio::spawn(serve(relay.clone()));

        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        a.send_to(&proto::pad("/L key2 d"), relay_addr)
            .await
            .unwrap();
        b.send_to(&proto::pad("/L key2 l"), relay_addr)
            .await
            .unwrap();

        // 等两端凑齐（各自收到一个 /LK）
        let mut small = vec![0u8; 64];
        for sock in [&a, &b] {
            let _ = timeout(Duration::from_secs(5), sock.recv_from(&mut small))
                .await
                .unwrap()
                .unwrap();
        }

        // **大报文**：60 KB —— 比原来的 2048 缓冲区大得多
        let payload = vec![0x5au8; 60_000];
        a.send_to(&payload, relay_addr).await.unwrap();
        let mut buf = vec![0u8; 65_535];
        let (n, _) = timeout(Duration::from_secs(5), b.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(n, payload.len(), "大报文被截断了");
        assert_eq!(&buf[..n], &payload[..], "大报文的内容必须原样转发");
    }

    #[tokio::test]
    async fn 不归本端口的键不认() {
        let relay = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let relay_addr = relay.local_addr().unwrap();
        // 只认 `key1`。
        tokio::spawn(serve_checked(
            relay.clone(),
            Arc::new(RelayStats::default()),
            Arc::new(OnlyKeys(vec!["key1"])),
        ));

        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();

        // 不认的键：两端都报到，但**收不到** `/LK`（没配对）。
        a.send_to(&proto::pad("/L other d"), relay_addr)
            .await
            .unwrap();
        b.send_to(&proto::pad("/L other l"), relay_addr)
            .await
            .unwrap();

        // 认的键：正常配对。
        a.send_to(&proto::pad("/L key1 d"), relay_addr)
            .await
            .unwrap();
        b.send_to(&proto::pad("/L key1 l"), relay_addr)
            .await
            .unwrap();

        let mut buf = vec![0u8; 64];
        // `a` 先收到的是 `key1` 的 `/LK`（不认的那个键不会发）。
        let (n, _) = timeout(Duration::from_secs(5), a.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(proto::text_of(&buf[..n]), "/LK");
    }

    /// **换 IP 的报到**：旧地址还很活跃时拒掉（那是冒充者的做法）。
    ///
    /// 冒充者知道中继键就能试着顶掉真的那一端 —— 但它得从**另一个 IP** 发，
    /// 而真的那一端刚刚还在活跃（宽限期内），所以拒掉。
    #[tokio::test]
    async fn 换_ip_但旧地址还活跃时不认() {
        let relay = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let relay_addr = relay.local_addr().unwrap();
        tokio::spawn(serve(relay.clone()));

        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();

        // 两端报到 → 配对。
        a.send_to(&proto::pad("/L key1 d"), relay_addr)
            .await
            .unwrap();
        b.send_to(&proto::pad("/L key1 l"), relay_addr)
            .await
            .unwrap();
        let mut buf = vec![0u8; 64];
        for sock in [&a, &b] {
            let _ = timeout(Duration::from_secs(5), sock.recv_from(&mut buf))
                .await
                .unwrap()
                .unwrap();
        }

        // **另一个 IP**（127.0.0.2：回环网段的另一个地址）来报到 → 不认。
        //
        // **macOS 上 127.0.0.2 默认没绑**（lo0 上只有 127.0.0.1；别的地址要
        // `ifconfig lo0 alias 127.0.0.2` 手动加）—— 绑不上就跳过这条断言。
        // Linux 的回环是整个 127.0.0.0/8，Windows 也是，所以那边照跑。
        let Ok(impostor) = UdpSocket::bind("127.0.0.2:0").await else {
            eprintln!("本机没有 127.0.0.2（macOS 默认如此），跳过");
            return;
        };
        impostor
            .send_to(&proto::pad("/L key1 l"), relay_addr)
            .await
            .unwrap();

        // 原配对仍然有效：`a` 的数据仍然到 `b`。
        a.send_to(b"still-here", relay_addr).await.unwrap();
        let (n, _) = timeout(Duration::from_secs(5), b.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..n], b"still-here");

        // 冒充者什么都没收到。
        let mut small = vec![0u8; 64];
        assert!(
            timeout(Duration::from_millis(500), impostor.recv_from(&mut small))
                .await
                .is_err(),
            "冒充者的地址不该被当成对端"
        );
    }
}
