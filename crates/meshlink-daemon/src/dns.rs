//! 本机 DNS 应答器：把 mesh 里的**名字**解析到**虚拟 IP**。
//!
//! 起了它之后，用户就能直接用名字访问对端：
//!
//! ```text
//! 书房机.meshlink      → 100.66.0.7
//! node.0123456789abcdef.meshlink → 100.66.0.7
//! ```
//!
//! * 名字表来自**成员表**（别名 + 节点 ID → 虚拟 IP），成员变了立刻生效；
//! * 别名可能是中文 → 匹配时按 **Punycode**（解析器发过来的是 `xn--…`）；
//! * 监听 **127.0.0.1**（只对本机有用，不对外暴露）；
//! * 端口优先用 **53**（系统解析器的默认端口），抢不到就退到 **5354**
//!   （这时需要手工把 DNS 指过来，界面会提示）。

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use meshlink_core::dns::{self, dns_name};
use tokio::net::UdpSocket;

/// DNS 的标准端口（只在本机监听）。
pub const DNS_PORT: u16 = 53;

/// 退路端口（53 被系统解析器占了时用这个）。
pub const FALLBACK_PORT: u16 = 5354;

/// 名字表的来源（每次查询时取一次 —— 成员会变）。
pub type NameSource = Arc<dyn Fn() -> Vec<(String, Ipv4Addr)> + Send + Sync>;

/// 起一个 DNS 应答器（返回实际监听的地址）。
///
/// 绑 **53** 失败（端口被占 / 没权限）就退到 **5354**。
pub async fn serve(source: NameSource) -> Result<SocketAddr, String> {
    let socket = match UdpSocket::bind(("127.0.0.1", DNS_PORT)).await {
        Ok(socket) => socket,
        Err(err) => {
            tracing::warn!("绑 127.0.0.1:{DNS_PORT} 失败（{err}），退到 {FALLBACK_PORT}");
            UdpSocket::bind(("127.0.0.1", FALLBACK_PORT))
                .await
                .map_err(|err| format!("绑 127.0.0.1:{FALLBACK_PORT} 失败：{err}"))?
        }
    };
    let addr = socket
        .local_addr()
        .map_err(|err| format!("查 DNS 监听地址失败：{err}"))?;
    serve_on(socket, source).await;
    Ok(addr)
}

/// 在**已经绑好**的 socket 上跑应答循环（测试用得上：能绑随机端口）。
pub async fn serve_on(socket: UdpSocket, source: NameSource) {
    tokio::spawn(async move {
        let mut buf = vec![0u8; 1500];
        loop {
            let (n, from) = match socket.recv_from(&mut buf).await {
                Ok(v) => v,
                Err(err) => {
                    tracing::debug!("DNS 收包失败：{err}");
                    continue;
                }
            };
            let query = &buf[..n];
            let Some(parsed) = dns::parse_query(query) else {
                // 认不出来的查询不应答（别乱回）。
                continue;
            };
            let names = source();
            let reply = dns::respond(query, &names, &parsed);
            if let Err(err) = socket.send_to(&reply, from).await {
                tracing::debug!("DNS 应答发不出去：{err}");
            }
        }
    });
}

/// 名字表：别名、节点 ID → 虚拟 IP。
///
/// * **别名**：原样 + **Punycode** 形式各一份
///   （解析器发过来的是 `xn--…`；直接用原样那份匹配不到中文别名）；
/// * **节点 ID**（`node.0123456789abcdef`）：纯 ASCII，直接用；
/// * 名字后面带不带 `.meshlink` 都认（带后缀的那份也放进去）。
pub fn name_table(
    peers: &[(String, String, Option<Ipv4Addr>)],
    self_entry: Option<(String, Option<Ipv4Addr>)>,
) -> Vec<(String, Ipv4Addr)> {
    let mut out: Vec<(String, Ipv4Addr)> = Vec::new();
    let push = |name: &str, vip: Ipv4Addr, out: &mut Vec<(String, Ipv4Addr)>| {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        for candidate in [
            name.to_string(),
            format!("{name}.{}", meshlink_core::dnsconf::MESH_DOMAIN),
        ] {
            if !out.iter().any(|(n, _)| n == &candidate) {
                out.push((candidate, vip));
            }
        }
    };
    for (id, alias, vip) in peers {
        let Some(vip) = vip else { continue };
        push(alias, *vip, &mut out);
        // 非 ASCII 的别名再加一份 punycode 形式。
        let puny = dns_name(alias);
        if puny != *alias {
            push(&puny, *vip, &mut out);
        }
        push(id, *vip, &mut out);
    }
    if let Some((alias, Some(vip))) = self_entry {
        push(&alias, vip, &mut out);
        let puny = dns_name(&alias);
        if puny != alias {
            push(&puny, vip, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 名字表：别名、节点 ID、带后缀的形式都要在。
    #[test]
    fn 名字表_含别名_节点_id_与后缀形式() {
        let peers = vec![(
            "node.0123456789abcdef".to_string(),
            "书房机".to_string(),
            Some(Ipv4Addr::new(100, 66, 0, 7)),
        )];
        let table = name_table(&peers, None);
        let names: Vec<&str> = table.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"书房机"), "{names:?}");
        assert!(names.contains(&"书房机.meshlink"), "{names:?}");
        assert!(names.contains(&"node.0123456789abcdef"), "{names:?}");
        assert!(
            names.contains(&"node.0123456789abcdef.meshlink"),
            "{names:?}"
        );
        // 中文别名还要有 punycode 形式。
        assert!(names.iter().any(|n| n.starts_with("xn--")), "{names:?}");
        // IP 要对。
        assert_eq!(table[0].1, Ipv4Addr::new(100, 66, 0, 7));
    }

    /// 没有虚拟 IP 的成员不进表（解析出来也没用）。
    #[test]
    fn 没有虚拟_ip_的成员不进表() {
        let peers = vec![("node.1".to_string(), "乙".to_string(), None)];
        assert!(name_table(&peers, None).is_empty());
    }

    /// 端到端：起一个应答器，发一个查询，拿到 A 记录。
    #[tokio::test]
    async fn 应答器_回_a_记录() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let source: NameSource =
            Arc::new(|| vec![("书房机.meshlink".to_string(), Ipv4Addr::new(100, 66, 0, 7))]);
        serve_on(socket, source).await;

        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut query = Vec::new();
        query.extend_from_slice(&0x1234u16.to_be_bytes());
        query.extend_from_slice(&0x0100u16.to_be_bytes());
        query.extend_from_slice(&1u16.to_be_bytes());
        query.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        // 标签长度按**字节数**算（中文是 UTF-8，3 个字 = 9 字节）。
        query.push(9);
        query.extend_from_slice("书房机".as_bytes());
        query.push(8);
        query.extend_from_slice("meshlink".as_bytes());
        query.push(0);
        query.extend_from_slice(&1u16.to_be_bytes());
        query.extend_from_slice(&1u16.to_be_bytes());
        client.send_to(&query, addr).await.unwrap();

        let mut buf = vec![0u8; 1500];
        let (n, _) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.recv_from(&mut buf),
        )
        .await
        .expect("5 秒内要收到应答")
        .unwrap();
        let reply = &buf[..n];
        // 事务 ID 原样带回 + 有一条答案。
        assert_eq!(&reply[0..2], &query[0..2]);
        assert_eq!(u16::from_be_bytes([reply[6], reply[7]]), 1, "要有一条答案");
        // 答案的 RDATA 是那 4 字节 IP。
        assert_eq!(&reply[reply.len() - 4..], &[100, 66, 0, 7]);
    }

    /// 本机也在表里（能用自己的名字访问自己）。
    #[test]
    fn 本机也在表里() {
        let table = name_table(
            &[],
            Some(("本机".to_string(), Some(Ipv4Addr::new(100, 66, 0, 1)))),
        );
        assert!(table.iter().any(|(n, _)| n == "本机"));
    }
}
