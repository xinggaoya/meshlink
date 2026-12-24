//! 最小 DNS 应答器：把 mesh 里的**名字**解析成**虚拟 IP**。
//!
//! 用户不该记 `100.66.0.7` 这种地址 —— 记 `书房机.meshlink` 就好。
//! 本模块只做一件事：**回答 A 查询**（名字 → 虚拟 IP）。
//!
//! ## 报文
//!
//! ```text
//! 查询： [头 12 字节][QNAME][QTYPE=1][QCLASS=1]
//! 应答： [头 12 字节][原样的 QNAME][答案：NAME(指针) TYPE=1 CLASS=1 TTL RDLENGTH=4 RDATA(4 字节 IP)]
//! ```
//!
//! * **只回 A 记录**（IPv4）：mesh 的虚拟网段是 IPv4 的。
//! * **别的类型照常回**（比如 AAAA）：回 NOERROR 但没有答案，
//!   这样对端知道「这个域名存在，但没有这个类型的记录」，
//!   而不是「域名不存在」。
//! * **不认识的域名回 NXDOMAIN**。
//!
//! ## 名字
//!
//! * 用户的**别名**（可能是中文）→ 走 **Punycode**（RFC 3492）：
//!   解析器（Windows / glibc）会把非 ASCII 的名字转成 `xn--…` 再发出来，
//!   所以我们也要按转码后的形式匹配（见 [`punycode`]）。
//! * **节点 ID**（`node.0123456789abcdef`，纯 ASCII）→ 直接用。
//! * 名字后面可以带后缀（`.meshlink`），带不带都认。

use std::net::Ipv4Addr;

/// DNS 头部长度。
const HEADER_LEN: usize = 12;

/// A 记录的类型码。
pub const TYPE_A: u16 = 1;

/// IN 类。
pub const CLASS_IN: u16 = 1;

/// 回答的 TTL（秒）。
///
/// **给 30 秒**：名字会变（设备改名、上下线），
/// 缓存太久会解析到过期结果。
pub const TTL: u32 = 30;

/// 一条查询。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    /// 事务 ID（应答要原样带回）。
    pub id: u16,
    /// 查询的名字（**去掉结尾的点**，原样的大小写）。
    pub name: String,
    /// 查询类型。
    pub qtype: u16,
    /// 查询类。
    pub qclass: u16,
    /// 整个查询报文的字节数（应答里要把问题原样带回去）。
    pub len: usize,
}

/// 解析一个 DNS 查询。
///
/// 认不出来的（太短、格式不对、压缩指针）返回 `None`
/// —— **宁可不应答，也不要答错**。
pub fn parse_query(buf: &[u8]) -> Option<Query> {
    if buf.len() < HEADER_LEN {
        return None;
    }
    let id = u16::from_be_bytes([buf[0], buf[1]]);
    // 只处理标准查询（opcode 0），且只处理一个���问。
    let flags = u16::from_be_bytes([buf[2], buf[3]]);
    if flags & 0x8000 != 0 {
        // QR 置位 = 这是**应答**，不是查询 → 不管。
        return None;
    }
    // 只处理标准查询（opcode 必须是 0）。
    if (flags >> 11) & 0xf != 0 {
        return None;
    }
    let qdcount = u16::from_be_bytes([buf[4], buf[5]]);
    if qdcount != 1 {
        return None;
    }
    // 跳过头部，读 QNAME（一串「长度 + 字节」）。
    let mut i = HEADER_LEN;
    let mut name = String::new();
    loop {
        let len = *buf.get(i)? as usize;
        i += 1;
        if len == 0 {
            break;
        }
        // 压缩指针：查询里不该出现，认不出来就不管。
        if len & 0xc0 != 0 {
            return None;
        }
        if len > 63 {
            return None;
        }
        let end = i + len;
        let label = buf.get(i..end)?;
        // 名字用 latin-1 解（DNS 的标签是字节；中文是 UTF-8 字节）。
        name.push_str(&String::from_utf8_lossy(label));
        name.push('.');
        i = end;
    }
    // 去掉结尾的点。
    if name.ends_with('.') {
        name.pop();
    }
    let qtype = u16::from_be_bytes([*buf.get(i)?, *buf.get(i + 1)?]);
    let qclass = u16::from_be_bytes([*buf.get(i + 2)?, *buf.get(i + 3)?]);
    let len = i + 4;
    Some(Query {
        id,
        name,
        qtype,
        qclass,
        len,
    })
}

/// 应答一条查询：给 `ip` 作为 A 记录。
///
/// * `qtype` 不是 A → 回「存在但没有这种记录」（NOERROR，零个答案）。
/// * 名字对不上 → 回 NXDOMAIN。
pub fn respond(query_bytes: &[u8], names: &[(String, Ipv4Addr)], q: &Query) -> Vec<u8> {
    // 找名字（大小写不敏感）。
    let wanted = q.name.to_ascii_lowercase();
    let hit = names
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(&wanted));
    match hit {
        Some((_, ip)) if q.qtype == TYPE_A && q.qclass == CLASS_IN => {
            build_response(query_bytes, q, Some(*ip))
        }
        // 名字对得上但类型不对 → 「存在但没有这个类型」。
        Some(_) => build_response(query_bytes, q, None),
        None => build_nxdomain(query_bytes, q),
    }
}

/// 造一个应答（`answer` 为 `None` = 没有答案记录）。
fn build_response(query_bytes: &[u8], q: &Query, answer: Option<Ipv4Addr>) -> Vec<u8> {
    let mut out = Vec::with_capacity(query_bytes.len() + 16);
    out.extend_from_slice(&q.id.to_be_bytes());
    // QR=1（应答）、AA=1（权威）、RD 照抄、RA=1。
    let flags = u16::from_be_bytes([query_bytes[2], query_bytes[3]]);
    let mut flags_out = 0x8400u16; // QR + AA
    flags_out |= flags & 0x0100; // RD 照抄
    out.extend_from_slice(&flags_out.to_be_bytes());
    // QDCOUNT=1，ANCOUNT=有答案就 1。
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&(if answer.is_some() { 1u16 } else { 0u16 }).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    out.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
                                                // 问题原样带回去。
    out.extend_from_slice(&query_bytes[HEADER_LEN..q.len]);
    if let Some(ip) = answer {
        // 答案的 NAME 用指针指回问题（0xC00C）。
        out.extend_from_slice(&[0xc0, 0x0c]);
        out.extend_from_slice(&TYPE_A.to_be_bytes());
        out.extend_from_slice(&CLASS_IN.to_be_bytes());
        out.extend_from_slice(&TTL.to_be_bytes());
        out.extend_from_slice(&4u16.to_be_bytes());
        out.extend_from_slice(&ip.octets());
    }
    out
}

/// 造一个 NXDOMAIN 应答（名字不存在）。
fn build_nxdomain(query_bytes: &[u8], q: &Query) -> Vec<u8> {
    let mut out = Vec::with_capacity(query_bytes.len() + 4);
    out.extend_from_slice(&q.id.to_be_bytes());
    // QR=1、AA=1、RCODE=3（名字不存在）。
    out.extend_from_slice(&0x8403u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&query_bytes[HEADER_LEN..q.len]);
    out
}

// ------------------------------------------------------------------ //
// Punycode（RFC 3492）
// ------------------------------------------------------------------ //

/// Punycode 编码（RFC 3492）。
///
/// **为什么需要**：解析器（Windows 的 DNS 客户端、glibc 的 getaddrinfo）
/// 会把非 ASCII 的域名先转成 `xn--…` 再发出去 ——
/// 我们要按**转码后**的形式匹配，否则中文别名永远解析不出来。
///
/// 返回的是**标签本体**（不带 `xn--` 前缀）。
pub mod punycode {
    /// 数字表：`a`–`z` 是 0–25，`0`–`9` 是 26–35。
    const DIGITS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

    /// 基本码点的上界（不含）：128。
    const BASE: u32 = 128;
    /// 基数。
    const BASE_COUNT: u32 = 36;
    /// 阈值的下界。
    const TMIN: u32 = 1;
    /// 阈值的上界。
    const TMAX: u32 = 26;
    /// 偏置的初值。
    const INITIAL_BIAS: u32 = 72;
    /// 第一次适配时的除数。
    const DAMP: u32 = 700;
    /// 偏置的偏移。
    const SKEW: u32 = 38;

    /// 把字符串编码成 Punycode 标签本体（**不带** `xn--` 前缀）。
    ///
    /// 步骤（RFC 3492 §3）：
    ///
    /// 1. **分离**基本码点（ASCII）与扩展码点；
    /// 2. 扩展码点排序后，逐个算出「增量」（插入反排序编码）；
    /// 3. 每个增量按**偏置**编成若干位（广义变长整数）。
    ///
    /// 全 ASCII 的输入原样返回（IDNA 根本不会给这种标签加 `xn--`）。
    pub fn encode(input: &str) -> String {
        let chars: Vec<char> = input.chars().collect();
        // 1) 分离：基本码点按原序，扩展码点去重后排序。
        let mut base = String::new();
        let mut extended: Vec<char> = Vec::new();
        for &c in &chars {
            if (c as u32) < BASE {
                base.push(c);
            } else if !extended.contains(&c) {
                extended.push(c);
            }
        }
        extended.sort();
        // 全 ASCII → 原样返回（IDNA 根本不会给这种标签加 `xn--`）。
        if extended.is_empty() {
            return base;
        }
        // 2) 增量。
        let deltas = insertion_unsort(&chars, &extended);
        // 3) 编成数字串（偏置逐个适配）。
        let mut encoded = String::new();
        let mut bias = INITIAL_BIAS;
        for (points, delta) in deltas.iter().enumerate() {
            encoded.push_str(&generalized_integer(*delta, bias));
            bias = adapt(*delta, points == 0, base.len() + points + 1);
        }
        if base.is_empty() {
            encoded
        } else {
            format!("{base}-{encoded}")
        }
    }

    /// 插入反排序编码：算出每个扩展码点的「增量」。
    fn insertion_unsort(chars: &[char], extended: &[char]) -> Vec<u32> {
        let mut result = Vec::new();
        let mut old_char = 0x80u32;
        let mut old_index: i64 = -1;
        for &c in extended {
            let ch = c as u32;
            let cur_len = selective_len(chars, ch) as u32;
            let mut delta = (cur_len + 1).wrapping_mul(ch - old_char);
            let (mut index, mut pos) = (-1i64, -1i64);
            loop {
                let found = selective_find(chars, c, index, pos);
                index = found.0;
                pos = found.1;
                if index == -1 {
                    break;
                }
                delta = delta.wrapping_add((index - old_index) as u32);
                result.push(delta - 1);
                old_index = index;
                delta = 0;
            }
            old_char = ch;
        }
        result
    }

    /// 码点**小于** `max` 的个数（RFC 3492 §3.1：只看「小于」的）。
    fn selective_len(chars: &[char], max: u32) -> usize {
        chars.iter().filter(|&&c| (c as u32) < max).count()
    }

    /// 找下一个 `target` 的位置。
    ///
    /// 返回 `(选择性下标, 完整下标)`；找不到返回 `(-1, -1)`。
    /// 「选择性下标」= 完整串里**小于** `target` 的码点个数。
    fn selective_find(chars: &[char], target: char, index: i64, pos: i64) -> (i64, i64) {
        let mut index = index;
        let mut pos = pos;
        let len = chars.len() as i64;
        loop {
            pos += 1;
            if pos == len {
                return (-1, -1);
            }
            let c = chars[pos as usize];
            if c == target {
                return (index + 1, pos);
            } else if c < target {
                index += 1;
            }
        }
    }

    /// 阈值：第 `j` 位用多大的阈值。
    fn threshold(j: u32, bias: u32) -> u32 {
        // 用有符号算：`36 * (j + 1)` 可能比偏置小（j=0、bias=72 时是 −36）。
        let res = BASE_COUNT as i64 * (j as i64 + 1) - bias as i64;
        res.clamp(TMIN as i64, TMAX as i64) as u32
    }

    /// 广义变长整数：把 `n` 编成若干位（RFC 3492 §3.3）。
    fn generalized_integer(n: u32, bias: u32) -> String {
        let mut n = n;
        let mut out = String::new();
        let mut j = 0u32;
        loop {
            let t = threshold(j, bias);
            if n < t {
                out.push(DIGITS[n as usize] as char);
                return out;
            }
            out.push(DIGITS[(t + ((n - t) % (BASE_COUNT - t))) as usize] as char);
            n = (n - t) / (BASE_COUNT - t);
            j += 1;
        }
    }

    /// 偏置适配（RFC 3492 §3.4）。
    fn adapt(delta: u32, first: bool, num_chars: usize) -> u32 {
        let mut delta = if first { delta / DAMP } else { delta / 2 };
        delta += delta / num_chars.max(1) as u32;
        let mut divisions = 0u32;
        while delta > 455 {
            delta /= 35;
            divisions += 36;
        }
        divisions + (36 * delta) / (delta + SKEW)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// RFC 3492 的样例：`bücher` → `bcher-kva`。
        #[test]
        fn 编码_与_rfc3492_一致() {
            assert_eq!(encode("bücher"), "bcher-kva");
        }

        /// 全 ASCII 的名字原样返回（**不加分隔符**）。
        #[test]
        fn 全_ascii_原样返回() {
            assert_eq!(encode("server"), "server");
            assert_eq!(encode("node-1"), "node-1");
        }

        /// 单个非 ASCII 字符：`ü` → `tda`。
        #[test]
        fn 单个非_ascii_字符() {
            assert_eq!(encode("ü"), "tda");
        }

        /// 没有基本码点时不用分隔符。
        #[test]
        fn 没有基本码点_不加分隔符() {
            let encoded = encode("书房机");
            assert!(!encoded.starts_with('-'), "{encoded}");
            assert!(encoded.is_ascii());
        }

        /// 中文名：编码要稳定（非 ASCII 且不报错）。
        #[test]
        fn 中文名能编码() {
            let encoded = encode("书房机");
            assert!(!encoded.is_empty());
            assert!(encoded.is_ascii(), "编码后必须是 ASCII：{encoded}");
        }
    }
}

/// 把用户给的名字变成**可以放进 DNS 查询**的形式。
///
/// * 全 ASCII → 原样；
/// * 有非 ASCII → `xn--` + [`punycode::encode`]。
pub fn dns_name(alias: &str) -> String {
    if alias.is_ascii() {
        alias.to_string()
    } else {
        format!("xn--{}", punycode::encode(alias))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一个 A 查询。
    fn query(name: &str) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&0x1234u16.to_be_bytes());
        buf.extend_from_slice(&0x0100u16.to_be_bytes()); // 标准查询 + RD
        buf.extend_from_slice(&1u16.to_be_bytes());
        buf.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        for label in name.split('.').filter(|l| !l.is_empty()) {
            buf.push(label.len() as u8);
            buf.extend_from_slice(label.as_bytes());
        }
        buf.push(0);
        buf.extend_from_slice(&TYPE_A.to_be_bytes());
        buf.extend_from_slice(&CLASS_IN.to_be_bytes());
        buf
    }

    /// 解析：名字、类型、类都要对。
    #[test]
    fn 解析查询() {
        let q = parse_query(&query("server.meshlink")).unwrap();
        assert_eq!(q.id, 0x1234);
        assert_eq!(q.name, "server.meshlink");
        assert_eq!(q.qtype, TYPE_A);
        assert_eq!(q.qclass, CLASS_IN);
    }

    /// 认不出来的报文不解析（宁可不应答）。
    #[test]
    fn 解析不了的不应答() {
        assert!(parse_query(&[]).is_none());
        assert!(parse_query(&[0u8; 5]).is_none());
        // 应答报文（QR 置位）不管。
        let mut resp = query("a.b");
        resp[2] |= 0x80;
        assert!(parse_query(&resp).is_none());
    }

    /// 应答：名字对得上 → 回一条 A 记录，IP 正确。
    #[test]
    fn 应答_a_记录() {
        let q = query("server.meshlink");
        let parsed = parse_query(&q).unwrap();
        let names = vec![("server.meshlink".to_string(), Ipv4Addr::new(100, 66, 0, 7))];
        let out = respond(&q, &names, &parsed);

        assert_eq!(&out[0..2], &q[0..2], "事务 ID 要原样带回");
        // QR + AA。
        assert_eq!(u16::from_be_bytes([out[2], out[3]]) & 0x8400, 0x8400);
        // ANCOUNT = 1。
        assert_eq!(u16::from_be_bytes([out[6], out[7]]), 1);
        // 答案的 RDATA 是那 4 字节 IP。
        let rdata = &out[out.len() - 4..];
        assert_eq!(rdata, &[100, 66, 0, 7]);
    }

    /// 名字对不上 → NXDOMAIN（rcode 3）。
    #[test]
    fn 不认识的_名字回_nxdomain() {
        let q = query("nobody.meshlink");
        let parsed = parse_query(&q).unwrap();
        let names = vec![("server.meshlink".to_string(), Ipv4Addr::new(100, 66, 0, 7))];
        let out = respond(&q, &names, &parsed);
        let rcode = u16::from_be_bytes([out[2], out[3]]) & 0x000f;
        assert_eq!(rcode, 3, "rcode 要是 3（名字不存在）");
        assert_eq!(u16::from_be_bytes([out[6], out[7]]), 0, "没有答案");
    }

    /// 类型不对（问 AAAA）→ 「存在但没这个类型」（rcode 0、零答案）。
    #[test]
    fn 类型不对_回_存在但没有该类型() {
        let mut q = query("server.meshlink");
        // 改成 AAAA。
        let len = q.len();
        q[len - 4..len - 2].copy_from_slice(&28u16.to_be_bytes());
        let parsed = parse_query(&q).unwrap();
        let names = vec![("server.meshlink".to_string(), Ipv4Addr::new(100, 66, 0, 7))];
        let out = respond(&q, &names, &parsed);
        let rcode = u16::from_be_bytes([out[2], out[3]]) & 0x000f;
        assert_eq!(rcode, 0, "rcode 要是 0（不是「不存在」）");
        assert_eq!(u16::from_be_bytes([out[6], out[7]]), 0, "没有答案");
    }

    /// 名字大小写不敏感。
    #[test]
    fn 名字大小写不敏感() {
        let q = query("Server.MeshLink");
        let parsed = parse_query(&q).unwrap();
        let names = vec![("server.meshlink".to_string(), Ipv4Addr::new(100, 66, 0, 7))];
        let out = respond(&q, &names, &parsed);
        assert_eq!(u16::from_be_bytes([out[6], out[7]]), 1, "大小写不同也要认");
    }

    /// DNS 名：ASCII 原样，非 ASCII 转 punycode。
    #[test]
    fn dns_名() {
        assert_eq!(dns_name("server"), "server");
        assert!(dns_name("书房机").starts_with("xn--"));
    }
}
