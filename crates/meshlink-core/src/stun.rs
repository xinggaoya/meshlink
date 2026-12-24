//! STUN（RFC 5389 / 8489）Binding：问一个公网服务器「你看我是谁」，
//! 以及 NAT **映射行为**的分类。
//!
//! 打洞用哪种打法，取决于本机 NAT 怎么分配外部端口。测法很简单：
//! 用**同一个 socket** 分别向几个不同的目的地各问一次映射地址，比较端口：
//!
//! * 端口都一样 → **稳定映射**（俗称锥形）：不管发往哪里，对外都是同一个端口；
//! * 端口不一样 → **依赖映射**（俗称对称）：每换一个目的地，对外端口就变一次。
//!
//! 这个结论决定两端在「池式打洞」里各演什么角色（见 [`crate::link::pool`]），
//! 所以至少要有**两个不同目的地**的样本才下得了结论。
//! 会合服务器的 `/Y` 回执算一个目的地，这里再向公共 STUN 服务器多问几个。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

/// 默认使用的公共 STUN 服务器（`host:port`）。
///
/// 前几个在国内直连可达；不可达的会自动跳过，不影响其它样本。
pub const DEFAULT_SERVERS: &[&str] = &[
    "stun.miwifi.com:3478",
    "stun.qq.com:3478",
    "stun.chat.bilibili.com:3478",
    "stun.cloudflare.com:3478",
    "stun.l.google.com:19302",
];

/// 采样多久算过期。
///
/// NAT 的映射行为不是一成不变的（换基站、切 Wi-Fi、重启光猫都会变），
/// 打洞前只信最近这段时间内看到的。
pub const MAX_AGE: Duration = Duration::from_secs(15);

/// Binding Request 的报文类型。
const BINDING_REQUEST: u16 = 0x0001;
/// `MAPPED-ADDRESS` 属性（明文，老的兼容写法）。
const ATTR_MAPPED: u16 = 0x0001;
/// `XOR-MAPPED-ADDRESS` 属性（标准写法，端口和地址都和 magic cookie 做了异或）。
const ATTR_XOR_MAPPED: u16 = 0x0020;
/// STUN 固定头部：类型 2 + 长度 2 + cookie 4 + 事务 id 12。
const HEADER: usize = 20;
/// RFC 5389 规定的 magic cookie，用来把 STUN 和别的流量区分开。
const MAGIC: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];

/// 一次映射采样：`server` 眼里，本 socket 的外部地址是 `mapped`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MappingSample {
    /// 问的是谁（目的地）。
    pub server: SocketAddr,
    /// 它回答的映射地址。
    pub mapped: SocketAddr,
    /// 采样时刻。
    pub at: Instant,
}

/// NAT 映射行为。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MappingBehavior {
    /// 样本不足，还下不了结论。
    #[default]
    Unknown,
    /// 稳定映射：发往任何目的地都是同一个外部地址。
    Stable,
    /// 依赖映射：换一个目的地，外部地址就变。
    Dependent,
}

impl MappingBehavior {
    /// 日志用的中文名。
    pub fn label(self) -> &'static str {
        match self {
            MappingBehavior::Unknown => "未知",
            MappingBehavior::Stable => "稳定映射（锥形）",
            MappingBehavior::Dependent => "依赖映射（对称）",
        }
    }
}

/// 构造一个 Binding Request。`txid` 是事务 id，用来把响应和请求对上。
pub fn make_request(txid: &[u8; 12]) -> [u8; HEADER] {
    let mut out = [0u8; HEADER];
    out[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    // 长度 0：请求不带任何属性
    out[4..8].copy_from_slice(&MAGIC);
    out[8..20].copy_from_slice(txid);
    out
}

/// 是不是 STUN Binding 响应。
///
/// QUIC 包不可能同时满足「首字节 0x01」且「第 5~8 字节正好是 magic cookie」。
pub fn is_response(buf: &[u8]) -> bool {
    buf.len() >= HEADER && buf[0] == 0x01 && matches!(buf[1], 0x01 | 0x11) && buf[4..8] == MAGIC
}

/// 解析 Binding 响应，返回事务 id 和映射地址。解析不了返回 `None`。
pub fn parse_response(buf: &[u8]) -> Option<([u8; 12], SocketAddr)> {
    if !is_response(buf) {
        return None;
    }
    let body_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    let end = (HEADER + body_len).min(buf.len());
    let mut txid = [0u8; 12];
    txid.copy_from_slice(&buf[8..20]);

    let mut plain = None;
    let mut offset = HEADER;
    while offset + 4 <= end {
        let attr = u16::from_be_bytes([buf[offset], buf[offset + 1]]);
        let len = u16::from_be_bytes([buf[offset + 2], buf[offset + 3]]) as usize;
        let start = offset + 4;
        if start + len > end {
            break;
        }
        let value = &buf[start..start + len];
        match attr {
            // 标准属性优先；有的服务器只发明文的老属性，留作兜底
            ATTR_XOR_MAPPED => {
                let mapped = parse_address(value, &txid, true)?;
                return Some((txid, mapped));
            }
            ATTR_MAPPED => {
                if let Some(mapped) = parse_address(value, &txid, false) {
                    plain = Some(mapped);
                }
            }
            _ => {}
        }
        // 属性按 4 字节对齐
        offset = (start + (len + 3)) & !3;
    }
    plain.map(|mapped| (txid, mapped))
}

/// 解析地址类属性的值：`0x00 | family | port | ip`。
fn parse_address(value: &[u8], txid: &[u8; 12], xor: bool) -> Option<SocketAddr> {
    if value.len() < 4 {
        return None;
    }
    let mut port = u16::from_be_bytes([value[2], value[3]]);
    match value[1] {
        0x01 if value.len() >= 8 => {
            let mut octets = [0u8; 4];
            octets.copy_from_slice(&value[4..8]);
            if xor {
                port ^= u16::from_be_bytes([MAGIC[0], MAGIC[1]]);
                for (byte, mask) in octets.iter_mut().zip(MAGIC) {
                    *byte ^= mask;
                }
            }
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(octets)), port))
        }
        0x02 if value.len() >= 20 => {
            let mut bytes = [0u8; 16];
            bytes.copy_from_slice(&value[4..20]);
            if xor {
                port ^= u16::from_be_bytes([MAGIC[0], MAGIC[1]]);
                let mask = MAGIC.iter().chain(txid.iter());
                for (byte, mask) in bytes.iter_mut().zip(mask) {
                    *byte ^= mask;
                }
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(bytes)), port))
        }
        _ => None,
    }
}

/// 根据采样判断 NAT 映射行为。
///
/// 每个目的地只看最新的一条；有效样本（未过期）来自至少两个不同目的地才下结论。
pub fn classify(samples: &[MappingSample], now: Instant, max_age: Duration) -> MappingBehavior {
    let mut latest: Vec<MappingSample> = Vec::new();
    for sample in samples.iter().copied() {
        if now.saturating_duration_since(sample.at) > max_age {
            continue;
        }
        match latest.iter_mut().find(|s| s.server == sample.server) {
            Some(known) => {
                if sample.at > known.at {
                    *known = sample;
                }
            }
            None => latest.push(sample),
        }
    }
    if latest.len() < 2 {
        return MappingBehavior::Unknown;
    }
    let first = latest[0].mapped;
    if latest.iter().all(|s| s.mapped == first) {
        MappingBehavior::Stable
    } else {
        MappingBehavior::Dependent
    }
}

/// 采样距今多久（毫秒），给对端报 `age` 用。
pub fn age_ms(at: Instant, now: Instant) -> u32 {
    now.saturating_duration_since(at)
        .as_millis()
        .min(u32::MAX as u128) as u32
}

/// 造一个 Binding Success 响应（带 `XOR-MAPPED-ADDRESS`）。
///
/// 只给测试用：模拟一个公共 STUN 服务器的回应。
#[cfg(test)]
pub(crate) fn mapping_response(txid: &[u8; 12], mapped: SocketAddr) -> Vec<u8> {
    let mut value = Vec::new();
    match mapped {
        SocketAddr::V4(v4) => {
            value.push(0);
            value.push(1);
            value.extend_from_slice(&(v4.port() ^ 0x2112).to_be_bytes());
            for (byte, mask) in v4.ip().octets().iter().zip(MAGIC) {
                value.push(byte ^ mask);
            }
        }
        SocketAddr::V6(v6) => {
            value.push(0);
            value.push(2);
            value.extend_from_slice(&(v6.port() ^ 0x2112).to_be_bytes());
            let mut mask = MAGIC.to_vec();
            mask.extend_from_slice(txid);
            for (byte, m) in v6.ip().octets().iter().zip(mask) {
                value.push(byte ^ m);
            }
        }
    }
    let mut out = vec![0x01, 0x01, 0, 0];
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(txid);
    out.extend_from_slice(&ATTR_XOR_MAPPED.to_be_bytes());
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(&value);
    // 头部里的长度只算属性部分（属性头 4 字节 + 属性值）
    let len = (out.len() - HEADER) as u16;
    out[2..4].copy_from_slice(&len.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(port: u16, with_xor: bool) -> Vec<u8> {
        let txid = [7u8; 12];
        if with_xor {
            let mapped: SocketAddr = format!("203.0.113.40:{port}").parse().unwrap();
            return mapping_response(&txid, mapped);
        }
        let (attr, value) = (ATTR_MAPPED, {
            let mut v = vec![0, 1];
            v.extend_from_slice(&port.to_be_bytes());
            v.extend_from_slice(&[203, 0, 113, 40]);
            v
        });
        // 头部里的长度只算属性部分：这里是一个属性头 4 字节 + 地址 8 字节
        let mut out = vec![0x01, 0x01, 0, 12];
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&txid);
        out.extend_from_slice(&attr.to_be_bytes());
        out.extend_from_slice(&(value.len() as u16).to_be_bytes());
        out.extend_from_slice(&value);
        out
    }

    #[test]
    fn 解析异或地址属性() {
        let (txid, mapped) = parse_response(&response(51234, true)).unwrap();
        assert_eq!(txid, [7u8; 12]);
        assert_eq!(mapped, "203.0.113.40:51234".parse().unwrap());
    }

    #[test]
    fn 解析明文地址属性() {
        let (_, mapped) = parse_response(&response(51234, false)).unwrap();
        assert_eq!(mapped, "203.0.113.40:51234".parse().unwrap());
    }

    #[test]
    fn quic_包不会被当成_stun_响应() {
        assert!(!is_response(&[0xc0, 0, 0, 1, 1, 2, 3, 4]));
        assert!(!is_response(&[0x40, 1, 2, 3]));
        assert!(is_response(&response(1, true)));
    }

    #[test]
    fn 请求能构造且不丢字节() {
        let txid = [9u8; 12];
        let req = make_request(&txid);
        assert_eq!(&req[0..2], &[0, 1]);
        assert_eq!(&req[4..8], &MAGIC);
        assert_eq!(&req[8..20], &txid);
    }

    #[test]
    fn 样本不足时不下结论() {
        let now = Instant::now();
        let a = "1.1.1.1:3478".parse().unwrap();
        let one = [MappingSample {
            server: a,
            mapped: "9.9.9.9:100".parse().unwrap(),
            at: now,
        }];
        assert_eq!(classify(&one, now, MAX_AGE), MappingBehavior::Unknown);
        assert_eq!(classify(&[], now, MAX_AGE), MappingBehavior::Unknown);
    }

    #[test]
    fn 同一目的地只留最新且过期作废() {
        let now = Instant::now();
        let a: SocketAddr = "1.1.1.1:3478".parse().unwrap();
        let b: SocketAddr = "8.8.8.8:3478".parse().unwrap();
        let sample = |server, port, age| MappingSample {
            server,
            mapped: format!("9.9.9.9:{port}").parse().unwrap(),
            at: now - Duration::from_millis(age),
        };
        // 同一个服务器的新旧两条 + 另一个服务器一条：按最新的算 → 端口相同 → 稳定
        let stable = [
            sample(a, 100, 9000),
            sample(a, 200, 1000),
            sample(b, 200, 500),
        ];
        assert_eq!(classify(&stable, now, MAX_AGE), MappingBehavior::Stable);
        // 两个目的地端口不同 → 依赖
        let dependent = [sample(a, 200, 1000), sample(b, 300, 500)];
        assert_eq!(
            classify(&dependent, now, MAX_AGE),
            MappingBehavior::Dependent
        );
        // 第二个目的地已过期，只剩一个有效样本 → 未知
        let stale = [sample(a, 200, 1000), sample(b, 200, 20_000)];
        assert_eq!(classify(&stale, now, MAX_AGE), MappingBehavior::Unknown);
    }
}
