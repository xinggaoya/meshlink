//! 会合 / 打洞 / 中继三类报文的编解码。
//!
//! 全部是纯文本 UDP，且一律以 `/`（0x2f）开头。这样打洞 socket 的接收端只要看首字节就能区分：
//! 控制报文首字节最高两位是 0，QUIC 的长头（第 7 位）和短头（第 6 位）都是 1，两者不会混淆，
//! 于是同一个 UDP 端口既能跑打洞控制报文，又能直接交给 QUIC。
//!
//! ```text
//! peer → server   /R5 <房间号> <id> <别名b64> <候选列表> <标志> <证明b64>
//! peer → server   /U5 <房间号> <id> <证明b64>
//! server → peer   /C <随机数b64>
//! server → peer   /Y <公网映射> <虚拟IP|-> <其它端口…>
//! server → peer   /P <对方 id> <虚拟IP|-> <公网映射|-> <候选> <标志> <中继端口|-> <别名b64>
//! peer ↔ peer     /PP 探测    /PA 回应    /PN 提名
//! peer → relay    /L <中继键> <d|l>
//! relay → peer    /LK
//! ```
//!
//! **v5（凭据不再上网）**：注册 / 注销报文**不带设备凭据**，只带**证明**。
//! 证明 = `HMAC-SHA256(设备凭据, "meshlink-reg-v5|" + 随机数 + "|" + 房间号 + "|" + 节点ID)`
//! —— 服务端先发一个随机数（`/C`），客户端拿它算证明再注册。
//! **凭据本身永远不离开客户端**（以前每 500 ms 明文传一次，被嗅探到就能冒名进网）。
//! **旧的 `/R4`、`/U4` 一律不再解析**（服务端也只认 v5）。
//!
//! **别名的编码**：别名的内容是用户自己起的（中文、带空格都可能），
//! 直接塞进空格分隔的报文里会被切碎、也会被用来伪造报文。
//! 所以别名统一 UTF-8 → base64url（无填充）后放在**最后一个**字段：
//! base64url 的字符集里没有空格，天然切不开。
//! 解析一律用 `from_utf8_lossy` —— 老的 `*b as char`（Latin-1）会把中文变成乱码。

use std::net::{Ipv4Addr, SocketAddr};

use base64::Engine as _;

/// 探测：按前 3 字节识别。
pub const MSG_PUNCH: &str = "/PP";
/// 回应：对方的 NAT 收到探测后回这个，收到它说明这条路双向可通。
pub const MSG_ACK: &str = "/PA";
/// 提名：发起方告诉接收方「就用这条路径」。
pub const MSG_NOM: &str = "/PN";

/// 控制报文统一补齐到这个长度，避免被当成异常小包丢掉。
const PAD_LEN: usize = 48;

/// 缺省值：字段没有内容时用这个占位。
///
/// **不能留空**：空格分隔的报文里少一个字段，后面所有字段都会错位。
const NONE: &str = "-";

/// 把一条控制报文补齐成固定长度。
///
/// 补齐是为了让探测包看起来不像异常小包；**长报文不会被截断**（`/P` 里带着候选列表，
/// 可能超过 48 字节），接收端按尾部 0 字节裁回来。
pub fn pad(msg: &str) -> Vec<u8> {
    let bytes = msg.as_bytes();
    let mut buf = vec![0u8; PAD_LEN.max(bytes.len())];
    buf[..bytes.len()].copy_from_slice(bytes);
    buf
}

/// 判断一个 UDP 数据报是不是控制报文（而不是 QUIC 包）。
pub fn is_control(data: &[u8]) -> bool {
    data.first() == Some(&b'/')
}

/// 对端的能力标志。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerFlags {
    /// 对端已经放弃直连、要求改走中继。
    pub relay: bool,
    /// 对端强制要求中继（测试用）。
    pub forced: bool,
    /// 对端是「对称 NAT」：同一 socket 发往不同目标的端口不一样。
    ///
    /// 这个标志很重要：对称 NAT 的端口是按目的地分配的，
    /// 所以对端在服务器眼里面的端口，**不是**它发给我们时的端口。
    /// 对端知道这件事，才能在服务器看到的端口附近做端口预测，
    /// 否则探测包会被对端 NAT 的过滤直接丢掉（详见 README「端口预测」一节）。
    pub symmetric: bool,
    /// 对端是否已经完成 NAT 自检。
    ///
    /// 没自检过的对端，它的 NAT 行为是未知的 —— 保守起见也要做端口预测；
    /// 只有明确自检出「锥形 NAT」时才可以省掉这一步。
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
            NONE.to_string()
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

/// 一条控制报文的内容。
#[derive(Debug, Clone)]
pub enum Ctrl {
    /// 服务器告诉本端：你在它眼里的公网映射地址，以及分给你的虚拟 IP。
    ///
    /// `extra` 是这个服务器的**其它**监听端口（同一个 IP、不同端口）。
    ///
    /// 客户端拿它做 NAT 画像：同一个 socket 分别向这些端口注册，
    /// 看回来的映射端口是不是一样 —— 一样就是锥形 NAT，不一样就是对称 NAT。
    /// 这是判断该用普通打洞还是池式打洞的依据。
    You {
        public: SocketAddr,
        /// 分给本端的虚拟 IP（`100.66.0.0/16` 段内）。
        vip: Option<Ipv4Addr>,
        extra: Vec<SocketAddr>,
    },
    /// 服务器告诉本端：房间里另一头是谁、在哪。
    Peer {
        id: String,
        /// 对端的虚拟 IP。
        vip: Option<Ipv4Addr>,
        public: Option<SocketAddr>,
        candidates: Vec<SocketAddr>,
        flags: PeerFlags,
        /// 对端该用的中继端口（`-` = 没有中继兜底）。
        relay_port: Option<u16>,
        /// 对端的别名（用户起的名字，可能是中文）。
        alias: String,
    },
    /// 对方发来的探测。
    Punch,
    /// 对方对探测的回应：双向可通。
    Ack,
    /// 对方的提名：路径已选定。
    Nom,
    /// 中继凑齐了两端。
    RelayReady,
    /// 一条注册报文 `/R5`（带**证明**，不带凭据）。
    Register {
        /// 房间号。
        room: String,
        /// 节点 ID。
        id: String,
        /// 别名（解码后的原文）。
        alias: String,
        /// 候选地址。
        candidates: Vec<SocketAddr>,
        /// 能力标志。
        flags: PeerFlags,
        /// 注册证明（原始字节；空 = 还没拿到挑战，等服务端发随机数）。
        proof: Vec<u8>,
    },
    /// 一条注销报文 `/U5`（带**证明**，不带凭据）。
    Unregister {
        /// 房间号。
        room: String,
        /// 节点 ID。
        id: String,
        /// 注销证明（原始字节；空 = 没带证明）。
        proof: Vec<u8>,
    },
    /// 服务端发来的**挑战**（`/C`）：客户端拿它算注册证明。
    ///
    /// **为什么要有它**：以前注册报文里带的是**设备凭据本身**（每 500 ms 一次），
    /// 任何能嗅探到会合 UDP 的人都能拿到长期凭据 → 冒名进网。
    /// 现在服务端先发一个随机数，客户端拿它算证明 —— **凭据不上网**。
    Challenge {
        /// 随机数（原始字节）。
        nonce: Vec<u8>,
    },
    /// 服务器拒绝了我的注册（`/RJ`）。
    ///
    /// **为什么要有它**：服务端拒绝注册时以前只记自己的日志，客户端一点都不知道，
    /// 于是**无限静默重试** —— 用户只看到「这台设备一直离线」，
    /// 根本猜不到是「房间密钥过期了，重新登录就能好」。
    ///
    /// 原因码：
    ///
    /// * `no-account`：这个房间号对不上任何账号（房间密钥过期 / 账号被重建）；
    /// * `bad-credential`：设备凭据不对（凭据被吊销 / 换了设备）。
    Reject {
        /// 原因码（见上面的说明）。
        reason: String,
    },
    /// 无法识别的报文（保留原文便于排查）。
    Unknown(String),
}

/// 收到的一条控制报文，连同来源地址。
///
/// 来源地址很重要：打洞阶段对端可能临时换端口（peer-reflexive），
/// 回应探测必须原路发回去，否则对方 NAT 不认。
#[derive(Debug, Clone)]
pub struct CtrlPacket {
    pub ctrl: Ctrl,
    pub from: SocketAddr,
}

/// 一条注册报文 `/R5` 的内容。
#[derive(Debug, Clone)]
pub struct RegInfo {
    /// 房间号（口令的 HMAC 派生值）。
    pub room: String,
    /// 节点 ID。
    pub id: String,
    /// 别名（解码后的原文）。
    pub alias: String,
    /// 候选地址。
    pub candidates: Vec<SocketAddr>,
    /// 能力标志。
    pub flags: PeerFlags,
    /// 注册证明（原始字节；空 = 还没拿到挑战）。
    pub proof: Vec<u8>,
}

/// 一条注销报文 `/U5` 的内容。
#[derive(Debug, Clone)]
pub struct UnregInfo {
    /// 房间号。
    pub room: String,
    /// 节点 ID。
    pub id: String,
    /// 注销证明（原始字节；空 = 没带证明）。
    pub proof: Vec<u8>,
}

/// 解析控制报文。无法识别的返回 [`Ctrl::Unknown`]，不当作错误。
pub fn parse_ctrl(data: &[u8]) -> Ctrl {
    // 去掉补齐用的 0 字节，再按空白切分。
    // **必须按 UTF-8 解**：老的 `*b as char` 是 Latin-1，中文别名会变成乱码。
    let text = text_of(data);
    let mut fields = text.split_whitespace();

    match fields.next() {
        Some("/Y") => match fields.next().and_then(parse_addr) {
            Some(public) => {
                // 第二个字段是虚拟 IP；再往后是这个服务器的其它端口。
                // 老格式（没有虚拟 IP）这里会是 `ip:port`，认出来就当备用端口，
                // 这样升级期间老服务端发来的回执也能解析。
                let mut vip = None;
                let mut extra = Vec::new();
                let mut first = true;
                for field in fields {
                    if first {
                        first = false;
                        if let Some(ip) = parse_ipv4_opt(field) {
                            vip = Some(ip);
                            continue;
                        }
                        if field.trim() == NONE {
                            continue;
                        }
                    }
                    if let Some(addr) = parse_addr(field) {
                        extra.push(addr);
                    }
                }
                Ctrl::You { public, vip, extra }
            }
            None => Ctrl::Unknown(text.clone()),
        },
        Some("/RJ") => {
            // 拒绝注册：原因码是第二个字段。
            let reason = fields.next().unwrap_or_default().to_string();
            Ctrl::Reject { reason }
        }
        Some("/P") => {
            let id = fields.next().unwrap_or_default().to_string();
            let vip = fields.next().and_then(parse_ipv4_opt);
            let public = fields.next().and_then(parse_addr);
            let candidates = fields.next().map(parse_candidates).unwrap_or_default();
            let flags = PeerFlags::parse(fields.next().unwrap_or(NONE));
            let relay_port = fields.next().and_then(parse_port);
            // 别名解不出来（缺字段 / 不是合法 base64）就当没有别名
            let alias = fields.next().and_then(decode_alias).unwrap_or_default();
            Ctrl::Peer {
                id,
                vip,
                public,
                candidates,
                flags,
                relay_port,
                alias,
            }
        }
        Some(MSG_PUNCH) => Ctrl::Punch,
        Some(MSG_ACK) => Ctrl::Ack,
        Some(MSG_NOM) => Ctrl::Nom,
        Some("/LK") => Ctrl::RelayReady,
        Some("/R5") => match parse_reg(data) {
            Some(reg) => Ctrl::Register {
                room: reg.room,
                id: reg.id,
                alias: reg.alias,
                candidates: reg.candidates,
                flags: reg.flags,
                proof: reg.proof,
            },
            None => Ctrl::Unknown(text.clone()),
        },
        Some("/U5") => match parse_unreg(data) {
            Some(unreg) => Ctrl::Unregister {
                room: unreg.room,
                id: unreg.id,
                proof: unreg.proof,
            },
            None => Ctrl::Unknown(text.clone()),
        },
        Some("/C") => match decode_nonce(fields.next().unwrap_or("")) {
            Some(nonce) => Ctrl::Challenge { nonce },
            None => Ctrl::Unknown(text.clone()),
        },
        _ => Ctrl::Unknown(text.clone()),
    }
}

/// 解析注册报文 `/R5 <房间号> <id> <别名b64> <候选> <标志> <证明b64>`。
///
/// 服务器用它读客户端的注册包；客户端用不到，但对不上就是协议 bug。
///
/// **只认 v5**：旧的 `/R4` 一律返回 `None`（不再解析）。
pub fn parse_reg(data: &[u8]) -> Option<RegInfo> {
    let text = text_of(data);
    // 这里用 `split(' ')` 而不是 `split_whitespace`：**要保留空字段**，
    // 别名是第 3 个字段，它要是空着，后面几个字段的位置不能跟着往前挪。
    let mut segs = text.split(' ');
    if segs.next()? != "/R5" {
        return None;
    }
    let room = segs.next()?.to_string();
    let id = segs.next()?.to_string();
    let rest: Vec<&str> = segs.collect();
    // 字段数：4 = 别名 + 候选 + 标志 + 证明（少一个就不是合法的 v5 注册报文）
    let (alias, cands, flags, proof) = match rest.as_slice() {
        [alias, cands, flags, proof] => (
            decode_alias(alias).unwrap_or_default(),
            *cands,
            *flags,
            decode_proof(proof)?,
        ),
        _ => return None,
    };
    Some(RegInfo {
        room,
        id,
        alias,
        candidates: parse_candidates(cands),
        flags: PeerFlags::parse(flags),
        proof,
    })
}

/// 解析注销报文 `/U5 <房间号> <id> <证明b64>`。
///
/// **只认 v5**：旧的 `/U4` 一律返回 `None`（不再解析）。
pub fn parse_unreg(data: &[u8]) -> Option<UnregInfo> {
    let text = text_of(data);
    let mut segs = text.split_whitespace();
    if segs.next()? != "/U5" {
        return None;
    }
    let room = segs.next()?.to_string();
    let id = segs.next()?.to_string();
    let proof = decode_proof(segs.next()?)?;
    Some(UnregInfo { room, id, proof })
}

/// 把报文解成文本：截掉补齐用的 0 字节，按 UTF-8 解码。
fn text_of(data: &[u8]) -> String {
    String::from_utf8_lossy(data.split(|b| *b == 0).next().unwrap_or_default()).into_owned()
}

/// 解析 `ip:port`（IPv6 用 `[::1]:port`）。`-` 表示没有。
pub fn parse_addr(raw: &str) -> Option<SocketAddr> {
    let raw = raw.trim();
    if raw.is_empty() || raw == NONE {
        return None;
    }
    raw.parse::<SocketAddr>().ok()
}

/// 解析裸 IPv4（虚拟 IP）。`-` 表示没有。
pub fn parse_ipv4_opt(raw: &str) -> Option<Ipv4Addr> {
    let raw = raw.trim();
    if raw.is_empty() || raw == NONE {
        return None;
    }
    raw.parse::<Ipv4Addr>().ok()
}

/// 解析端口号。`-` 表示没有。
pub fn parse_port(raw: &str) -> Option<u16> {
    let raw = raw.trim();
    if raw.is_empty() || raw == NONE {
        return None;
    }
    raw.parse::<u16>().ok()
}

/// 解析候选列表 `ip:port,ip:port`，`-` 表示空。
pub fn parse_candidates(raw: &str) -> Vec<SocketAddr> {
    raw.split(',').filter_map(parse_addr).collect()
}

/// 把候选列表编码成 `ip:port,ip:port`，空列表用 `-`。
pub fn encode_candidates(list: &[SocketAddr]) -> String {
    if list.is_empty() {
        return NONE.to_string();
    }
    list.iter()
        .map(|a| a.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

/// 别名编码成 base64url（无填充）。
///
/// base64url 的字符集是 `A–Z a–z 0–9 - _`，**没有空格**，
/// 所以别名再难看（中文、带空格、带 `/P` 字样）也不会把报文切碎或伪造出别的字段。
///
/// 空别名用 `-` 占位：空 base64 串会让按空白切分的报文少一个字段，后面的字段全错位。
pub fn encode_alias(alias: &str) -> String {
    if alias.is_empty() {
        return NONE.to_string();
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(alias.as_bytes())
}

/// 解码别名。解不出来（不是合法 base64 / 不是合法 UTF-8）返回 `None`。
///
/// 空别名（`-` 或空串）解出来是空串。
pub fn decode_alias(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw == NONE {
        return Some(String::new());
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw)
        .ok()?;
    String::from_utf8(bytes).ok()
}

/// 设备凭据编码成 base64url（无填充）。
///
/// 凭据是 32 字节随机数（账号体系里以 hex 存在 `account.json` 里，
/// 上报文前先 hex 解码）。base64url 的字符集里没有空格，天然切不开。
///
/// 空凭据用 `-` 占位：空格分隔的报文里少一个字段，后面全错位。
///
/// **v5 起这个函数不再上报文**（凭据只留在本地算证明）——
/// 留着是因为账号体系里还有别的地方用它编码会话材料。
pub fn encode_credential(raw: &[u8]) -> String {
    if raw.is_empty() {
        return NONE.to_string();
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

/// 解码设备凭据。`-` / 空串 → 空凭据；非法 base64 → `None`。
pub fn decode_credential(raw: &str) -> Option<Vec<u8>> {
    let raw = raw.trim();
    if raw.is_empty() || raw == NONE {
        return Some(Vec::new());
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw)
        .ok()
}

/// **证明**编码成 hex（与账号 API 的 proof 一个写法）。
///
/// 空证明用 `-` 占位（没有它就没有挑战应答，字段会错位）。
///
/// **为什么是 hex 而不是 base64url**：证明是 HMAC-SHA256 的输出（32 字节），
/// hex 的字符集（`0-9a-f`）里既没有空格也没有别的特殊字符；
/// 而账号 API 那边已经在用 hex 的证明 —— 两边一个写法，少一处心照不宣。
pub fn encode_proof(raw: &[u8]) -> String {
    if raw.is_empty() {
        return NONE.to_string();
    }
    hex::encode(raw)
}

/// 解码证明。`-` / 空串 → 空证明；非法 hex → `None`。
pub fn decode_proof(raw: &str) -> Option<Vec<u8>> {
    let raw = raw.trim();
    if raw.is_empty() || raw == NONE {
        return Some(Vec::new());
    }
    hex::decode(raw).ok()
}

/// **挑战随机数**编码成 hex。
///
/// 空随机数用 `-` 占位（**不能发空随机数**——那会让证明变成可重放的静态值）。
pub fn encode_nonce(raw: &[u8]) -> String {
    if raw.is_empty() {
        return NONE.to_string();
    }
    hex::encode(raw)
}

/// 解码挑战随机数。`-` / 空串 → 空；非法 hex → `None`。
pub fn decode_nonce(raw: &str) -> Option<Vec<u8>> {
    let raw = raw.trim();
    if raw.is_empty() || raw == NONE {
        return Some(Vec::new());
    }
    hex::decode(raw).ok()
}

/// 虚拟 IP 字段：没有用 `-` 占位。
fn vip_field(vip: Option<Ipv4Addr>) -> String {
    vip.map(|ip| ip.to_string())
        .unwrap_or_else(|| NONE.to_string())
}

/// 造一条「拒绝注册」的报文（`/RJ`）。
pub fn fmt_reject(reason: &str) -> Vec<u8> {
    pad(&format!("/RJ {reason}"))
}

/// 构造注册报文 `/R5 ...`（**带证明**，不带凭据）。
///
/// 第一次注册时证明是空的（还没拿到挑战）——服务端会回一个随机数（`/C`）。
pub fn fmt_reg_v5(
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

/// 构造注销报文 `/U5 ...`（**带证明**，不带凭据）。
pub fn fmt_unreg_v5(room: &str, id: &str, proof: &[u8]) -> Vec<u8> {
    pad(&format!("/U5 {} {} {}", room, id, encode_proof(proof)))
}

/// 构造挑战报文 `/C <随机数>`（服务端 → 客户端）。
pub fn fmt_challenge(nonce: &[u8]) -> Vec<u8> {
    pad(&format!("/C {}", encode_nonce(nonce)))
}

/// 构造公网映射回执 `/Y ...`：本端公网映射、分到的虚拟 IP、这个服务器的其它监听端口。
pub fn fmt_you(public: SocketAddr, vip: Option<Ipv4Addr>, extra: &[SocketAddr]) -> Vec<u8> {
    let mut text = format!("/Y {public} {}", vip_field(vip));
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
        vip_field(vip),
        public
            .map(|a| a.to_string())
            .unwrap_or_else(|| NONE.to_string()),
        encode_candidates(candidates),
        flags.encode(),
        relay_port
            .map(|p| p.to_string())
            .unwrap_or_else(|| NONE.to_string()),
        encode_alias(alias)
    ))
}

/// 构造中继报到报文 `/L <键> <d|l>`。`d` 是发起端（QUIC 客户端），`l` 是接收端。
pub fn fmt_relay_reg(key: &str, dialer: bool) -> Vec<u8> {
    pad(&format!("/L {} {}", key, if dialer { "d" } else { "l" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 取出报文里的文本：砍掉补齐用的 0 字节，按 UTF-8 解。
    fn text_of(data: &[u8]) -> String {
        String::from_utf8_lossy(data.split(|b| *b == 0).next().unwrap_or_default()).into_owned()
    }

    /// 拒绝报文要能解析出原因码。
    #[test]
    fn 解析拒绝注册的报文() {
        let data = fmt_reject("no-account");
        match parse_ctrl(&data) {
            Ctrl::Reject { reason } => assert_eq!(reason, "no-account"),
            other => panic!("解析成了 {other:?}"),
        }
        // 老客户端不认识这个报文 → 当成未知报文忽略（不报错）。
        let text = text_of(&data);
        assert!(text.starts_with("/RJ"));
    }

    #[test]
    fn 解析公网映射回执与备用端口() {
        let data = pad("/Y 1.2.3.4:5000 100.66.0.1 1.2.3.4:5002 1.2.3.4:5004");
        match parse_ctrl(&data) {
            Ctrl::You { public, vip, extra } => {
                assert_eq!(public, "1.2.3.4:5000".parse().unwrap());
                assert_eq!(vip, Some("100.66.0.1".parse().unwrap()));
                assert_eq!(extra.len(), 2);
                assert_eq!(extra[1], "1.2.3.4:5004".parse().unwrap());
            }
            other => panic!("解析成了 {other:?}"),
        }
        // 没有虚拟 IP、也没有备用端口时也能解析
        match parse_ctrl(&pad("/Y 1.2.3.4:5000 -")) {
            Ctrl::You { public, vip, extra } => {
                assert_eq!(public, "1.2.3.4:5000".parse().unwrap());
                assert!(vip.is_none());
                assert!(extra.is_empty());
            }
            other => panic!("解析成了 {other:?}"),
        }
    }

    #[test]
    fn 解析注册与对端报文_v5() {
        // 报文是补齐过的（尾部有 0 字节），取文本时要先砍掉补齐的部分
        let text = text_of(&fmt_reg_v5(
            "room1",
            "node.abcd",
            "主机",
            &["127.0.0.1:5000".parse().unwrap()],
            &PeerFlags::default(),
            &[],
        ));
        assert!(text.starts_with("/R5 room1 node.abcd "));
        // 最后一个字段是**证明**（还没有证明时是 `-`）
        assert!(text.ends_with(" 127.0.0.1:5000 - -"));
    }

    #[test]
    fn 解析对端信息() {
        let data = fmt_peer(
            "node.b",
            Some("100.66.0.2".parse().unwrap()),
            Some("1.2.3.4:5000".parse().unwrap()),
            &["5.6.7.8:6000".parse().unwrap()],
            &PeerFlags::default(),
            Some(7011),
            "NAS 飞牛",
        );
        match parse_ctrl(&data) {
            Ctrl::Peer {
                id,
                vip,
                public,
                candidates,
                relay_port,
                alias,
                ..
            } => {
                assert_eq!(id, "node.b");
                assert_eq!(vip, Some("100.66.0.2".parse().unwrap()));
                assert_eq!(public, Some("1.2.3.4:5000".parse().unwrap()));
                assert_eq!(candidates.len(), 1);
                assert_eq!(relay_port, Some(7011));
                assert_eq!(alias, "NAS 飞牛");
            }
            other => panic!("解析成了 {other:?}"),
        }
    }

    #[test]
    fn 解析公网映射() {
        match parse_ctrl(&fmt_you(
            "1.2.3.4:5000".parse().unwrap(),
            Some("100.66.0.1".parse().unwrap()),
            &["1.2.3.4:5002".parse().unwrap()],
        )) {
            Ctrl::You { public, vip, extra } => {
                assert_eq!(vip, Some("100.66.0.1".parse().unwrap()));
                assert_eq!(extra.len(), 1);
                let _ = public;
            }
            other => panic!("解析成了 {other:?}"),
        }
    }

    #[test]
    fn peer_frame_survives_hostile_alias() {
        let data = fmt_peer(
            "node.c",
            None,
            None,
            &[],
            &PeerFlags::default(),
            None,
            "x /P node.evil 1.1.1.1:1 - - 7012 e2ls",
        );
        match parse_ctrl(&data) {
            Ctrl::Peer {
                id,
                alias,
                relay_port,
                ..
            } => {
                assert_eq!(id, "node.c");
                assert_eq!(relay_port, None);
                assert_eq!(alias, "x /P node.evil 1.1.1.1:1 - - 7012 e2ls");
            }
            other => panic!("解析成了 {other:?}"),
        }
    }

    #[test]
    fn alias_roundtrip_unicode_and_spaces() {
        for alias in ["客厅-PC 01", "a/b c", "😀", ""] {
            assert_eq!(decode_alias(&encode_alias(alias)).as_deref(), Some(alias));
        }
        let enc = encode_alias("客厅 PC");
        assert!(!enc.contains(char::is_whitespace));
    }

    #[test]
    fn 解析注册报文_v5() {
        let proof = [0x5a; 32];
        let data = fmt_reg_v5(
            "room1",
            "node.abcd",
            "客厅 PC",
            &["127.0.0.1:5000".parse().unwrap()],
            &PeerFlags::default(),
            &proof,
        );
        let reg = parse_reg(&data).expect("应当解析出注册报文");
        assert_eq!(reg.room, "room1");
        assert_eq!(reg.id, "node.abcd");
        assert_eq!(reg.alias, "客厅 PC");
        assert_eq!(reg.candidates.len(), 1);
        assert_eq!(reg.proof, proof);

        // 注销也一样带证明
        let unreg =
            parse_unreg(&fmt_unreg_v5("room1", "node.abcd", &proof)).expect("应当解析出注销报文");
        assert_eq!(unreg.room, "room1");
        assert_eq!(unreg.id, "node.abcd");
        assert_eq!(unreg.proof, proof);

        // 没有证明时（还没拿到挑战）也能解析
        let plain = parse_reg(&fmt_reg_v5(
            "room1",
            "node.abcd",
            "客厅 PC",
            &["127.0.0.1:5000".parse().unwrap()],
            &PeerFlags::default(),
            &[],
        ))
        .expect("应当解析出注册报文");
        assert!(plain.proof.is_empty());
    }

    /// **凭据不上网**（v5 的全部意义）：注册报文里不能出现凭据本身。
    #[test]
    fn 注册报文里没有凭据() {
        let credential =
            hex::decode("3d1a2f0b9c8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b4a39281706f5e4")
                .unwrap();
        let proof = crate::auth::reg_proof(&credential, &[9, 9, 9], "room1", "node.abcd");
        let data = fmt_reg_v5(
            "room1",
            "node.abcd",
            "客厅 PC",
            &[],
            &PeerFlags::default(),
            &proof,
        );
        let text = text_of(&data);
        assert!(
            !text.contains(&hex::encode(&credential)),
            "报文里不能有凭据：{text}"
        );
    }

    /// 挑战报文能解析（`/C`）。
    #[test]
    fn 解析挑战() {
        let nonce = [0x77; 32];
        let data = fmt_challenge(&nonce);
        match parse_ctrl(&data) {
            Ctrl::Challenge { nonce: parsed } => assert_eq!(parsed, nonce),
            other => panic!("解析成了 {other:?}"),
        }
    }

    /// **旧版不再被解析**：服务端只认 v5。
    #[test]
    fn 旧版_r3_r4_u3_u4_不再被解析() {
        let old_reg = pad("/R3 room1 node.abcd 5a6i5Y6FIFBD 127.0.0.1:5000 -");
        assert!(parse_reg(&old_reg).is_none(), "/R3 不该再被解析");
        assert!(matches!(parse_ctrl(&old_reg), Ctrl::Unknown(_)));

        // **v4（带凭据的注册）也不再解析** —— 凭据上网这件事到此为止。
        let old_reg4 = pad("/R4 room1 node.abcd 5a6i5Y6FIFBD 127.0.0.1:5000 - -");
        assert!(parse_reg(&old_reg4).is_none(), "/R4 不该再被解析");
        assert!(matches!(parse_ctrl(&old_reg4), Ctrl::Unknown(_)));

        let old_unreg = pad("/U3 room1 node.abcd");
        assert!(parse_unreg(&old_unreg).is_none(), "/U3 不该再被解析");
        assert!(matches!(parse_ctrl(&old_unreg), Ctrl::Unknown(_)));

        let old_unreg4 = pad("/U4 room1 node.abcd -");
        assert!(parse_unreg(&old_unreg4).is_none(), "/U4 不该再被解析");
        assert!(matches!(parse_ctrl(&old_unreg4), Ctrl::Unknown(_)));
    }

    /// v5 的注册 / 注销报文能往返（编 → 解 → 编）。
    #[test]
    fn v5报文往返() {
        let proof = [0x3c; 32];
        let flags = PeerFlags {
            relay: true,
            forced: false,
            symmetric: true,
            nat_checked: true,
        };
        let data = fmt_reg_v5(
            "room1",
            "node.abcd",
            "客厅 PC",
            &["127.0.0.1:5000".parse().unwrap()],
            &flags,
            &proof,
        );
        match parse_ctrl(&data) {
            Ctrl::Register {
                room,
                id,
                alias,
                candidates,
                flags: parsed_flags,
                proof: parsed,
            } => {
                assert_eq!(room, "room1");
                assert_eq!(id, "node.abcd");
                assert_eq!(alias, "客厅 PC");
                assert_eq!(candidates.len(), 1);
                assert_eq!(parsed_flags, flags);
                assert_eq!(parsed, proof);
            }
            other => panic!("解析成了 {other:?}"),
        }

        match parse_ctrl(&fmt_unreg_v5("room1", "node.abcd", &proof)) {
            Ctrl::Unregister {
                room,
                id,
                proof: parsed,
            } => {
                assert_eq!(room, "room1");
                assert_eq!(id, "node.abcd");
                assert_eq!(parsed, proof);
            }
            other => panic!("解析成了 {other:?}"),
        }
    }

    /// 凭据的 base64url 编码（无填充）。
    #[test]
    fn 凭据编码往返() {
        let credential =
            hex::decode("3d1a2f0b9c8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b4a39281706f5e4")
                .unwrap();
        let encoded = encode_credential(&credential);
        assert_eq!(encoded, "PRovC5yOfWxbSjkoFwb15NPCsaCfjn1sW0o5KBcG9eQ");
        assert!(!encoded.contains('='), "base64url 无填充");
        assert!(!encoded.contains(char::is_whitespace), "凭据里不能有空格");
        assert_eq!(decode_credential(&encoded).unwrap(), credential);
        // 空凭据用 `-` 占位
        assert_eq!(encode_credential(&[]), "-");
        assert_eq!(decode_credential("-").unwrap(), Vec::<u8>::new());
        // 非法 base64 → None
        assert!(decode_credential("不合法!!").is_none());
    }

    #[test]
    fn 空候选用横线表示() {
        let data = pad("/P peer.1 - - - - -");
        match parse_ctrl(&data) {
            Ctrl::Peer {
                public,
                candidates,
                vip,
                relay_port,
                alias,
                ..
            } => {
                assert!(public.is_none());
                assert!(vip.is_none());
                assert!(relay_port.is_none());
                assert!(alias.is_empty());
                assert!(candidates.is_empty());
            }
            other => panic!("解析成了 {other:?}"),
        }
    }

    #[test]
    fn 与服务端逐字节一致() {
        // 服务端那边有一份独立的实现（crates/meshlink-server/src/proto.rs），
        // 两边各写一份就得逐字节对得上。这几个期望值就是服务端那边断言的字符串。
        let reg = fmt_reg_v5(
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
            &[],
        );
        assert_eq!(
            text_of(&reg),
            "/R5 room1 node.abcd 5a6i5Y6FIFBD 127.0.0.1:5000 sym -"
        );

        // 带**证明**的注册报文（证明 = HMAC 的 hex）
        let proof = [0x9f; 32];
        let reg_with_proof = fmt_reg_v5(
            "room1",
            "node.abcd",
            "客厅 PC",
            &["127.0.0.1:5000".parse().unwrap()],
            &PeerFlags::default(),
            &proof,
        );
        let proof_hex = "9f".repeat(32);
        assert_eq!(
            text_of(&reg_with_proof),
            format!("/R5 room1 node.abcd 5a6i5Y6FIFBD 127.0.0.1:5000 - {proof_hex}")
        );
        assert_eq!(
            text_of(&fmt_unreg_v5("room1", "node.abcd", &proof)),
            format!("/U5 room1 node.abcd {proof_hex}")
        );

        // 挑战报文
        assert_eq!(
            text_of(&fmt_challenge(&[0x11; 16])),
            "/C 11111111111111111111111111111111"
        );

        let peer = fmt_peer(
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
        assert_eq!(
            text_of(&peer),
            "/P node.b 100.66.0.2 1.2.3.4:5000 5.6.7.8:6000 relay,cone 7012 TkFTIOmjnueJmw"
        );

        let you = fmt_you(
            "1.2.3.4:5000".parse().unwrap(),
            Some("100.66.0.1".parse().unwrap()),
            &["1.2.3.4:7002".parse().unwrap()],
        );
        assert_eq!(text_of(&you), "/Y 1.2.3.4:5000 100.66.0.1 1.2.3.4:7002");

        // 空别名用 `-` 占位（字段个数不变）
        let empty = fmt_reg_v5("room1", "node.abcd", "", &[], &PeerFlags::default(), &[]);
        assert_eq!(text_of(&empty), "/R5 room1 node.abcd - - - -");
    }

    #[test]
    fn 打洞报文互相识别() {
        assert!(matches!(parse_ctrl(&pad(MSG_PUNCH)), Ctrl::Punch));
        assert!(matches!(parse_ctrl(&pad(MSG_ACK)), Ctrl::Ack));
        assert!(matches!(parse_ctrl(&pad(MSG_NOM)), Ctrl::Nom));
        assert!(matches!(parse_ctrl(&pad("/LK")), Ctrl::RelayReady));
    }

    #[test]
    fn 控制报文不会和_quic_混淆() {
        // QUIC 长头首字节最高位为 1，短头第 6 位为 1，都不是 '/'
        assert!(!is_control(&[0xc0, 0x00, 0x00, 0x00]));
        assert!(!is_control(&[0x40, 0x01, 0x02]));
        assert!(is_control(&pad(MSG_PUNCH)));
    }
}
