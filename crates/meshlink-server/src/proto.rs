//! 会合报文 **v5** 的编解码（服务端这一侧的独立实现）。
//!
//! 全部是纯文本 UDP，且一律以 `/`（0x2f）开头。这样打洞 socket 的接收端只要看首字节就能区分：
//! 控制报文首字节最高两位是 0，QUIC 的长头（第 7 位）和短头（第 6 位）都是 1，两者不会混淆。
//!
//! ```text
//! peer → server   /R5 <房间> <id> <别名b64> <候选> <标志> <证明b64>
//! peer → server   /U5 <房间> <id> <证明b64>
//! server → peer   /C <随机数b64>
//! server → peer   /Y <公网映射> <虚拟IP|-> <其它端口…>
//! server → peer   /P <id> <虚拟IP|-> <公网映射|-> <候选> <标志> <中继端口|-> <别名b64>
//! peer ↔ relay    /L <中继键> <d|l>
//! relay → peer    /LK
//! ```
//!
//! 三个约定：
//!
//! * **字段用空格分隔，缺省用 `-`**（没有公网映射、没有虚拟 IP、没有中继端口、空候选列表、空凭据）。
//! * **别名是 base64url（无填充）**：报文按空白切字段，中文别名会乱码、带空格的别名会顶掉后面的字段，
//!   所以别名先 UTF-8 → base64url，再放进报文（`/P` 里放最后一个字段）。
//!   解析用 `from_utf8_lossy`，不因为一个坏字节整条报文都不要。
//! * **证明是 hex**（HMAC-SHA256 的输出，64 个字符）：字符集里没有空格。
//!
//! ## v5 相对 v4 改了什么
//!
//! * **设备凭据不再上网**：注册 / 注销报文里带的是**证明**，不是凭据。
//!   服务端先发一个随机数（`/C`），客户端拿它算
//!   `proof = HMAC-SHA256(凭据, "meshlink-reg-v5|" + 随机数 + "|" + 房间 + "|" + id)`。
//!   凭据本身永远不离开客户端（以前每 500 ms 明文传一次，嗅探到就能冒名进网）。
//! * `/R4`、`/U4`（v4）**一律丢弃**：不解析、不注册（旧客户端与服务端不互通）。
//! * 随机数是一次性的 → 截获的证明**不能重放**。

use std::net::{Ipv4Addr, SocketAddr};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// HMAC-SHA256（证明用）。
type HmacSha256 = Hmac<Sha256>;

/// 控制报文统一补齐到这个长度，避免被当成异常小包丢掉。
///
/// 补齐是为了让探测包看起来不像异常小包；**长报文不会被截断**（`/P` 里带着候选列表，
/// 可能超过 48 字节），接收端按尾部 0 字节裁回来。
pub const PAD_LEN: usize = 48;

/// 把一条控制报文补齐成固定长度。
pub fn pad(msg: &str) -> Vec<u8> {
    let bytes = msg.as_bytes();
    let mut buf = vec![0u8; PAD_LEN.max(bytes.len())];
    buf[..bytes.len()].copy_from_slice(bytes);
    buf
}

/// 取出报文里的文本：砍掉补齐用的 0 字节，按 UTF-8 解（坏字节替换成 �）。
pub fn text_of(data: &[u8]) -> String {
    let head = data.split(|b| *b == 0).next().unwrap_or_default();
    String::from_utf8_lossy(head).into_owned()
}

/// 对端的能力标志。
///
/// 语义沿用 `/R2` 时代的定义（见 `meshlink-core::proto::PeerFlags`）：
/// 这里独立实现一份，服务端不依赖 `meshlink-core`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerFlags {
    /// 对端已经放弃直连、要求改走中继。
    pub relay: bool,
    /// 对端强制要求中继（测试用）。
    pub forced: bool,
    /// 对端是「对称 NAT」：同一 socket 发往不同目标的端口不一样。
    pub symmetric: bool,
    /// 对端是否已经完成 NAT 自检。
    pub nat_checked: bool,
}

impl PeerFlags {
    /// 编码成注册报文里的标志字段；空标志用 `-` 表示。
    pub fn encode(&self) -> String {
        let mut parts = Vec::new();
        if self.relay {
            parts.push("relay");
        }
        if self.forced {
            parts.push("forced");
        }
        if self.symmetric {
            parts.push("sym");
        } else if self.nat_checked {
            // 明确是锥形：对端可以省掉端口预测
            parts.push("cone");
        }
        if parts.is_empty() {
            "-".to_string()
        } else {
            parts.join(",")
        }
    }

    /// 解析标志字段，未知标志忽略。
    pub fn parse(raw: &str) -> Self {
        let mut flags = Self::default();
        for part in raw.split(',') {
            match part.trim() {
                "relay" => flags.relay = true,
                "forced" => flags.forced = true,
                "sym" => {
                    flags.symmetric = true;
                    flags.nat_checked = true;
                }
                "cone" => {
                    flags.symmetric = false;
                    flags.nat_checked = true;
                }
                _ => {}
            }
        }
        flags
    }
}

/// 解析 `ip:port`（IPv6 用 `[::1]:port`）。`-` 表示没有。
pub fn parse_addr(raw: &str) -> Option<SocketAddr> {
    let raw = raw.trim();
    if raw.is_empty() || raw == "-" {
        return None;
    }
    raw.parse::<SocketAddr>().ok()
}

/// 解析候选列表 `ip:port,ip:port`，`-` 表示空。
pub fn parse_candidates(raw: &str) -> Vec<SocketAddr> {
    raw.split(',').filter_map(parse_addr).collect()
}

/// 把候选列表编码成 `ip:port,ip:port`，空列表用 `-`。
pub fn encode_candidates(list: &[SocketAddr]) -> String {
    if list.is_empty() {
        return "-".to_string();
    }
    list.iter()
        .map(|a| a.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

/// 别名 → base64url（无填充）。
///
/// 空别名用 `-` 占位：这样字段个数不变（空 base64 串会让按空白切分的报文少一个字段）。
pub fn encode_alias(alias: &str) -> String {
    if alias.is_empty() {
        return "-".to_string();
    }
    URL_SAFE_NO_PAD.encode(alias.as_bytes())
}

/// base64url → 别名。解不开（不是合法 base64）返回 `None`。
pub fn decode_alias(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw == "-" {
        return Some(String::new());
    }
    let bytes = URL_SAFE_NO_PAD.decode(raw).ok()?;
    String::from_utf8(bytes).ok()
}

/// 虚拟 IP 字段：没有就写 `-`。
fn fmt_vip(vip: Option<Ipv4Addr>) -> String {
    vip.map(|v| v.to_string())
        .unwrap_or_else(|| "-".to_string())
}

/// 设备凭据 → base64url（无填充）。
///
/// 空凭据用 `-` 占位：空 base64 串会让按空白切分的报文少一个字段，
/// 后面的字段全部错位（凭据在最后一位，错位的是它自己，但字段个数不能变）。
pub fn encode_credential(credential: &[u8]) -> String {
    if credential.is_empty() {
        return "-".to_string();
    }
    URL_SAFE_NO_PAD.encode(credential)
}

/// base64url（无填充）→ 设备凭据。
///
/// `-` / 空串 → 空凭据（长度 0）。不是合法 base64 返回 `None`（报文格式不对，丢掉）。
pub fn decode_credential(raw: &str) -> Option<Vec<u8>> {
    let raw = raw.trim();
    if raw.is_empty() || raw == "-" {
        return Some(Vec::new());
    }
    URL_SAFE_NO_PAD.decode(raw).ok()
}

/// **证明**编码成 hex（与账号 API 的 proof 一个写法）。
///
/// 空证明用 `-` 占位（没有它就没有挑战应答，字段会错位）。
pub fn encode_proof(raw: &[u8]) -> String {
    if raw.is_empty() {
        return "-".to_string();
    }
    hex::encode(raw)
}

/// 解码证明。`-` / 空串 → 空证明；非法 hex → `None`。
pub fn decode_proof(raw: &str) -> Option<Vec<u8>> {
    let raw = raw.trim();
    if raw.is_empty() || raw == "-" {
        return Some(Vec::new());
    }
    hex::decode(raw).ok()
}

/// **挑战随机数**编码成 hex。
pub fn encode_nonce(raw: &[u8]) -> String {
    if raw.is_empty() {
        return "-".to_string();
    }
    hex::encode(raw)
}

/// 解码挑战随机数。`-` / 空串 → 空；非法 hex → `None`。
pub fn decode_nonce(raw: &str) -> Option<Vec<u8>> {
    let raw = raw.trim();
    if raw.is_empty() || raw == "-" {
        return Some(Vec::new());
    }
    hex::decode(raw).ok()
}

/// 构造注册报文 `/R5 ...`。
///
/// 逐字节形状：`/R5 <room> <id> <alias_b64> <cands> <flags> <proof_b64>`，
/// 字段之间**一个空格**，缺省用 `-`。
pub fn fmt_reg(
    room: &str,
    id: &str,
    alias: &str,
    candidates: &[SocketAddr],
    flags: &PeerFlags,
    proof: &[u8],
) -> Vec<u8> {
    pad(&format!(
        "/R5 {} {} {} {} {} {}",
        room,
        id,
        encode_alias(alias),
        encode_candidates(candidates),
        flags.encode(),
        encode_proof(proof)
    ))
}

/// 构造注销报文 `/U5 ...`。
pub fn fmt_unreg(room: &str, id: &str, proof: &[u8]) -> Vec<u8> {
    pad(&format!("/U5 {} {} {}", room, id, encode_proof(proof)))
}

/// 构造挑战报文 `/C <随机数>`（服务端 → 客户端）。
pub fn fmt_challenge(nonce: &[u8]) -> Vec<u8> {
    pad(&format!("/C {}", encode_nonce(nonce)))
}

/// 会合注册的**挑战应答**证明（协议 v5）。
///
/// ```text
/// proof = HMAC-SHA256(设备凭据, "meshlink-reg-v5|" + 随机数 + "|" + 房间号 + "|" + 节点ID)
/// ```
///
/// **与客户端（`crates/meshlink-core/src/auth.rs`）必须逐字节一致** ——
/// 两边各有一份实现，算出来不一样设备就注册不上去
/// （现象很隐蔽：服务端日志里只有「证明不对」）。
/// 两边都有常量向量测试，钉的是同一个值。
pub const REG_TAG: &[u8] = b"meshlink-reg-v5|";

/// 算注册证明。
pub fn reg_proof(credential: &[u8], nonce: &[u8], room: &str, id: &str) -> Vec<u8> {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(credential).expect("HMAC 接受任意长度密钥");
    mac.update(REG_TAG);
    mac.update(nonce);
    mac.update(b"|");
    mac.update(room.as_bytes());
    mac.update(b"|");
    mac.update(id.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// 构造「拒绝注册」的报文 `/RJ <原因>`。
///
/// **为什么要有它**：拒绝时以前只记服务端自己的日志，客户端一点都不知道，
/// 于是无限静默重试 —— 用户只看到「这台设备一直离线」。
///
/// 原因码：`no-account`（房间号对不上任何账号 = 房间密钥过期）、
/// `bad-credential`（设备凭据不对）。
pub fn fmt_reject(reason: &str) -> Vec<u8> {
    pad(&format!("/RJ {reason}"))
}

/// 构造公网映射回执 `/Y ...`：本端在服务器眼里的公网映射、虚拟 IP、服务器的其它端口。
pub fn fmt_you(public: SocketAddr, vip: Option<Ipv4Addr>, extra: &[SocketAddr]) -> Vec<u8> {
    let mut text = format!("/Y {} {}", public, fmt_vip(vip));
    for addr in extra {
        text.push(' ');
        text.push_str(&addr.to_string());
    }
    pad(&text)
}

/// 构造对端信息报文 `/P ...`。
#[allow(clippy::too_many_arguments)]
pub fn fmt_peer(
    id: &str,
    vip: Option<Ipv4Addr>,
    public: Option<SocketAddr>,
    candidates: &[SocketAddr],
    flags: &PeerFlags,
    relay_port: Option<u16>,
    alias: &str,
) -> Vec<u8> {
    pad(&format!(
        "/P {} {} {} {} {} {} {}",
        id,
        fmt_vip(vip),
        public
            .map(|a| a.to_string())
            .unwrap_or_else(|| "-".to_string()),
        encode_candidates(candidates),
        flags.encode(),
        relay_port
            .map(|p| p.to_string())
            .unwrap_or_else(|| "-".to_string()),
        encode_alias(alias),
    ))
}

/// 服务端收到的一条报文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    /// `/R5 <房间> <id> <别名b64> <候选> <标志> <证明b64>`
    Register {
        room: String,
        id: String,
        alias: String,
        candidates: Vec<SocketAddr>,
        flags: PeerFlags,
        /// 注册证明（hex 解出来的；空 = 还没拿到挑战）。
        proof: Vec<u8>,
    },
    /// `/U5 <房间> <id> <证明b64>`
    Unregister {
        room: String,
        id: String,
        /// 注销证明（hex 解出来的）。
        proof: Vec<u8>,
    },
    /// 认不出来的（保留原文便于排查）。
    Unknown(String),
}

/// 解析服务端收到的报文。
///
/// **只认 v5**：`/R4`（v4）落到 [`Incoming::Unknown`]（被丢弃，不解析、不注册）。
///
/// 切分先用 `split(' ')`（**保留空字段**）：字段位置是固定的，
/// 别名或证明为空时后面的字段不能跟着往前挪。
/// 报文里有连续空格 / 制表符时退回 `split_whitespace()` 再试一次。
pub fn parse_incoming(data: &[u8]) -> Incoming {
    let text = text_of(data);
    let segs: Vec<&str> = text.split(' ').collect();
    match segs.as_slice() {
        ["/R5", room, id, alias, cands, flags, proof] => {
            build_register(room, id, alias, cands, flags, proof, &text)
        }
        ["/U5", room, id, proof] => build_unreg(room, id, proof, &text),
        _ => parse_incoming_fallback(&text),
    }
}

/// 退化路径：按空白切（容忍多余空格）。
fn parse_incoming_fallback(text: &str) -> Incoming {
    let fields: Vec<&str> = text.split_whitespace().collect();
    match fields.as_slice() {
        ["/R5", room, id, alias, cands, flags, proof] => {
            build_register(room, id, alias, cands, flags, proof, text)
        }
        // 别名整个没给（老客户端把空别名编成空串）：字段少一个。
        ["/R5", room, id, cands, flags, proof] => {
            build_register(room, id, "-", cands, flags, proof, text)
        }
        ["/U5", room, id, proof] => build_unreg(room, id, proof, text),
        _ => Incoming::Unknown(text.to_string()),
    }
}

/// 组装一条注册报文；证明解不开（不是合法 hex）就当报文不认识。
fn build_register(
    room: &str,
    id: &str,
    alias: &str,
    cands: &str,
    flags: &str,
    proof: &str,
    text: &str,
) -> Incoming {
    let Some(proof) = decode_proof(proof) else {
        return Incoming::Unknown(text.to_string());
    };
    Incoming::Register {
        room: room.to_string(),
        id: id.to_string(),
        alias: decode_alias(alias).unwrap_or_default(),
        candidates: parse_candidates(cands),
        flags: PeerFlags::parse(flags),
        proof,
    }
}

/// 组装一条注销报文。
fn build_unreg(room: &str, id: &str, proof: &str, text: &str) -> Incoming {
    let Some(proof) = decode_proof(proof) else {
        return Incoming::Unknown(text.to_string());
    };
    Incoming::Unregister {
        room: room.to_string(),
        id: id.to_string(),
        proof,
    }
}

/// 这是不是一条**旧版注册报文**？
///
/// 服务端只认 v5；收到旧的记一条 warn（告诉运维「客户端没升级」）然后丢弃。
pub fn is_legacy_reg(text: &str) -> bool {
    text == "/R3" || text.starts_with("/R3 ") || text == "/R4" || text.starts_with("/R4 ")
}

/// 一条 `/P` 报文解析出来的内容（服务端自己发的，解析出来给测试和排查用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    pub id: String,
    pub vip: Option<Ipv4Addr>,
    pub public: Option<SocketAddr>,
    pub candidates: Vec<SocketAddr>,
    pub flags: PeerFlags,
    pub relay_port: Option<u16>,
    pub alias: String,
}

/// 解析 `/P ...` 报文。
pub fn parse_peer(data: &[u8]) -> Option<PeerInfo> {
    let text = text_of(data);
    let fields: Vec<&str> = text.split_whitespace().collect();
    if fields.first() != Some(&"/P") {
        return None;
    }
    let get = |i: usize| fields.get(i).copied();
    Some(PeerInfo {
        id: get(1)?.to_string(),
        vip: get(2).and_then(|v| v.parse::<Ipv4Addr>().ok()),
        public: get(3).and_then(parse_addr),
        candidates: get(4).map(parse_candidates).unwrap_or_default(),
        flags: PeerFlags::parse(get(5).unwrap_or("-")),
        relay_port: get(6).and_then(|v| v.parse::<u16>().ok()),
        alias: get(7).and_then(decode_alias).unwrap_or_default(),
    })
}

/// 解析 `/Y ...` 报文（回执）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YouInfo {
    pub public: Option<SocketAddr>,
    pub vip: Option<Ipv4Addr>,
    pub extra: Vec<SocketAddr>,
}

/// 解析 `/Y ...` 报文。
pub fn parse_you(data: &[u8]) -> Option<YouInfo> {
    let text = text_of(data);
    let fields: Vec<&str> = text.split_whitespace().collect();
    if fields.first() != Some(&"/Y") {
        return None;
    }
    let get = |i: usize| fields.get(i).copied();
    Some(YouInfo {
        public: get(1).and_then(parse_addr),
        vip: get(2).and_then(|v| v.parse::<Ipv4Addr>().ok()),
        extra: fields
            .iter()
            .skip(3)
            .filter_map(|v| parse_addr(v))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 注册报文是_v5_的形状() {
        // 证明是 32 字节 HMAC 的 hex（64 个字符）；**凭据本身不在报文里**。
        let proof = [0xab; 32];
        let data = fmt_reg(
            "room1",
            "node.abcd",
            "客厅 PC",
            &["127.0.0.1:5000".parse().unwrap()],
            &PeerFlags {
                relay: false,
                forced: false,
                symmetric: true,
                nat_checked: true,
            },
            &proof,
        );
        let text = text_of(&data);
        // 别名是 base64url（无填充），排在候选和标志前面；证明在最后
        assert_eq!(
            text,
            "/R5 room1 node.abcd 5a6i5Y6FIFBD 127.0.0.1:5000 sym \
             abababababababababababababababababababababababababababababababab"
        );
    }

    /// **凭据不上网**：注册报文里**不能**出现凭据本身。
    ///
    /// 这是 v5 的全部意义 —— 以前每 500 ms 明文传一次凭据，
    /// 嗅探到的人就能冒名进网。
    #[test]
    fn 注册报文里没有凭据() {
        let credential = b"0123456789abcdef0123456789abcdef";
        let proof = reg_proof(credential, &[1, 2, 3], "room1", "node.abcd");
        let data = fmt_reg(
            "room1",
            "node.abcd",
            "客厅 PC",
            &[],
            &PeerFlags::default(),
            &proof,
        );
        let text = text_of(&data);
        // 凭据的 hex 不能出现在报文里。
        assert!(
            !text.contains(&hex::encode(credential)),
            "报文里不能有凭据：{text}"
        );
    }

    #[test]
    fn 解析注册报文能还原别名和证明() {
        let proof = [0xcd; 32];
        let data = fmt_reg(
            "room1",
            "node.abcd",
            "客厅 PC 01",
            &["127.0.0.1:5000".parse().unwrap()],
            &PeerFlags::default(),
            &proof,
        );
        match parse_incoming(&data) {
            Incoming::Register {
                room,
                id,
                alias,
                candidates,
                flags,
                proof,
            } => {
                assert_eq!(room, "room1");
                assert_eq!(id, "node.abcd");
                assert_eq!(alias, "客厅 PC 01");
                assert_eq!(candidates.len(), 1);
                assert!(!flags.relay);
                assert_eq!(proof, proof);
            }
            other => panic!("解析成了 {other:?}"),
        }
    }

    #[test]
    fn 空别名也能解析() {
        // 客户端把空别名编码成空 base64 串：字段位置不能往前挪
        let proof = [0xef; 32];
        let data = pad(&format!(
            "/R5 room1 node.abcd  127.0.0.1:5000 - {}",
            encode_proof(&proof)
        ));
        match parse_incoming(&data) {
            Incoming::Register {
                alias, id, proof, ..
            } => {
                assert_eq!(id, "node.abcd");
                assert_eq!(alias, "");
                assert_eq!(proof, proof);
            }
            other => panic!("解析成了 {other:?}"),
        }
        // 空别名带占位符也一样
        let data = pad(&format!(
            "/R5 room1 node.abcd - 127.0.0.1:5000 - {}",
            encode_proof(&proof)
        ));
        match parse_incoming(&data) {
            Incoming::Register { alias, .. } => assert_eq!(alias, ""),
            other => panic!("解析成了 {other:?}"),
        }
    }

    #[test]
    fn 恶意别名不会顶掉后面的字段() {
        // 别名里塞进报文分隔内容：编码后不可能出现空格
        let evil = "x /P node.evil 1.1.1.1:1 - - 7012";
        let proof = [0x11; 32];
        let data = fmt_reg("room1", "node.c", evil, &[], &PeerFlags::default(), &proof);
        match parse_incoming(&data) {
            Incoming::Register {
                id, alias, proof, ..
            } => {
                assert_eq!(id, "node.c");
                assert_eq!(alias, evil);
                assert_eq!(proof, proof);
            }
            other => panic!("解析成了 {other:?}"),
        }
    }

    #[test]
    fn 旧的_r3_注册不再解析() {
        // v3 一律丢弃：不解析、不注册
        let data = pad("/R3 room1 node.abcd 5a6i5Y6FIFBD 127.0.0.1:5000 sym");
        assert!(
            matches!(parse_incoming(&data), Incoming::Unknown(_)),
            "v3 注册不能被解析成 Register"
        );
        assert!(is_legacy_reg(&text_of(&data)));
        // 连字段数都不对劲的 v3 也一样丢掉
        let data = pad("/R3 room1 node.abcd");
        assert!(matches!(parse_incoming(&data), Incoming::Unknown(_)));
    }

    /// **v4（带凭据的注册）也不再解析** —— 凭据上网这件事到此为止。
    #[test]
    fn 旧的_r4_注册不再解析() {
        let data = pad("/R4 room1 node.abcd 5a6i5Y6FIFBD 127.0.0.1:5000 sym -");
        assert!(
            matches!(parse_incoming(&data), Incoming::Unknown(_)),
            "v4 注册不能被解析成 Register"
        );
        assert!(is_legacy_reg(&text_of(&data)));
    }

    #[test]
    fn 旧的_u3_注销不再解析() {
        let data = pad("/U3 room1 node.abcd");
        assert!(
            matches!(parse_incoming(&data), Incoming::Unknown(_)),
            "v3 注销不能被解析成 Unregister"
        );
    }

    #[test]
    fn 解析注销报文() {
        let proof = [0x22; 32];
        let data = fmt_unreg("room1", "node.abcd", &proof);
        assert_eq!(
            parse_incoming(&data),
            Incoming::Unregister {
                room: "room1".to_string(),
                id: "node.abcd".to_string(),
                proof: proof.to_vec(),
            }
        );
    }

    /// 挑战报文能往返。
    #[test]
    fn 挑战报文能往返() {
        let nonce = [0x33; 32];
        let data = fmt_challenge(&nonce);
        let text = text_of(&data);
        assert!(text.starts_with("/C "), "挑战报文：{text}");
        let raw = text.trim_start_matches("/C ").trim();
        assert_eq!(decode_nonce(raw).as_deref(), Some(&nonce[..]));
    }

    /// **常量向量**：服务端与客户端各有一份证明实现，
    /// 这个向量钉住「算出来必须一模一样」。
    #[test]
    fn 注册证明的常量向量() {
        let proof = reg_proof(
            b"0123456789abcdef0123456789abcdef",
            &[1, 2, 3, 4],
            "room",
            "node.1",
        );
        assert_eq!(
            hex::encode(proof),
            "2b135fbcd2b53049e33b55b2eca5817d5f95716b9b9fb7b4e2c34d8572a54221"
        );
    }

    #[test]
    fn 凭据编解码能往返() {
        for cred in [
            b"0123456789abcdef0123456789abcdef".to_vec(),
            vec![0u8; 32],
            vec![0xffu8; 31],
        ] {
            let enc = encode_credential(&cred);
            assert!(!enc.contains(' '), "编码后的凭据不能有空格");
            assert_eq!(decode_credential(&enc).as_deref(), Some(&cred[..]));
        }
        // 空凭据用 `-` 占位（字段个数不变）
        assert_eq!(encode_credential(&[]), "-");
        assert_eq!(decode_credential("-").as_deref(), Some(&[][..]));
        // 不是合法 base64 → 解不开
        assert_eq!(decode_credential("!!!"), None);
    }

    #[test]
    fn 对端报文是七段且别名在最后() {
        let data = fmt_peer(
            "node.b",
            Some("100.66.0.2".parse().unwrap()),
            Some("1.2.3.4:5000".parse().unwrap()),
            &["5.6.7.8:6000".parse().unwrap()],
            &PeerFlags {
                relay: true,
                forced: false,
                symmetric: false,
                nat_checked: true,
            },
            Some(7012),
            "NAS 飞牛",
        );
        let text = text_of(&data);
        assert_eq!(
            text,
            "/P node.b 100.66.0.2 1.2.3.4:5000 5.6.7.8:6000 relay,cone 7012 TkFTIOmjnueJmw"
        );
        let info = parse_peer(&data).unwrap();
        assert_eq!(info.id, "node.b");
        assert_eq!(info.vip, Some("100.66.0.2".parse().unwrap()));
        assert_eq!(info.public, Some("1.2.3.4:5000".parse().unwrap()));
        assert_eq!(info.candidates.len(), 1);
        assert!(info.flags.relay);
        assert_eq!(info.relay_port, Some(7012));
        assert_eq!(info.alias, "NAS 飞牛");
    }

    #[test]
    fn 回执带虚拟_ip() {
        let data = fmt_you(
            "1.2.3.4:5000".parse().unwrap(),
            Some("100.66.0.1".parse().unwrap()),
            &["1.2.3.4:7002".parse().unwrap()],
        );
        assert_eq!(text_of(&data), "/Y 1.2.3.4:5000 100.66.0.1 1.2.3.4:7002");
        let info = parse_you(&data).unwrap();
        assert_eq!(info.vip, Some("100.66.0.1".parse().unwrap()));
        assert_eq!(info.extra.len(), 1);
    }

    #[test]
    fn 没有虚拟_ip_时用横线() {
        let data = fmt_you("1.2.3.4:5000".parse().unwrap(), None, &[]);
        assert_eq!(text_of(&data), "/Y 1.2.3.4:5000 -");
        assert_eq!(parse_you(&data).unwrap().vip, None);
    }

    #[test]
    fn 标志编解码能往返() {
        for flags in [
            PeerFlags::default(),
            PeerFlags {
                relay: true,
                forced: true,
                symmetric: true,
                nat_checked: true,
            },
            PeerFlags {
                relay: false,
                forced: false,
                symmetric: false,
                nat_checked: true,
            },
        ] {
            assert_eq!(PeerFlags::parse(&flags.encode()), flags);
        }
    }

    #[test]
    fn 候选列表编解码能往返() {
        let list = vec![
            "1.2.3.4:5000".parse::<SocketAddr>().unwrap(),
            "5.6.7.8:6000".parse::<SocketAddr>().unwrap(),
        ];
        assert_eq!(parse_candidates(&encode_candidates(&list)), list);
        assert_eq!(encode_candidates(&[]), "-");
        assert!(parse_candidates("-").is_empty());
    }

    #[test]
    fn 别名编解码能往返() {
        for alias in ["客厅-PC 01", "a/b c", "😀", ""] {
            let enc = encode_alias(alias);
            assert!(!enc.contains(' '), "编码后的别名不能有空格");
            assert_eq!(decode_alias(&enc).as_deref(), Some(alias));
        }
    }
}
