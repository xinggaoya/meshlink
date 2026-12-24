//! 池式打洞的探测报文。
//!
//! 探测包是裸 UDP 直接打到对端公网地址上的，任何人都可能收到、也可能被伪造，所以：
//!
//! * 每个包都带 HMAC，密钥从**已建立的 QUIC 连接**里导出，第三方拿不到；
//! * 带「代」和「轮」两个编号：换了一条连接、或换了新一轮探测，旧包一律作废；
//! * 带序号和重放窗口：同一轮里重复收到的包只算一次。
//!
//! 固定 80 字节，格式（参考 MiniRTC 的 UDP punch 扩展）：
//!
//! ```text
//! 0  魔数 f3 4d 50 31     4  版本 1     5  类型（0x20 探测 / 0x21 回应）
//! 6  负载长度 20          8  代 16 字节  24 轮 16 字节   40 序号 4 字节
//! 44 端点编号 8 字节      52 随机数 12 字节             64 HMAC 前 16 字节
//! ```

use hmac::{Hmac, Mac};
use rand::Rng;
use sha2::Sha256;
use std::net::SocketAddr;

type HmacSha256 = Hmac<Sha256>;

/// 魔数：和 QUIC、会合报文（以 `/` 开头）、STUN 都不会撞。
pub const MAGIC: [u8; 4] = [0xf3, 0x4d, 0x50, 0x31];
/// 头部长度（不含负载和 HMAC）。
pub const HEADER_LEN: usize = 44;
/// HMAC 截断后的长度。
pub const TAG_LEN: usize = 16;
/// 整个探测包的长度。
pub const PACKET_LEN: usize = 80;
/// 头部 + 负载的长度，HMAC 就是对这一段算的。
const SIGNED_LEN: usize = 64;
const VERSION: u8 = 1;
const PAYLOAD_LEN: u16 = 20;

/// 报文类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 探测：「我在这儿，你收得到吗？」
    Probe = 0x20,
    /// 回应：把探测的负载原样带回来，表示「收到了」。
    Ack = 0x21,
}

impl Kind {
    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0x20 => Some(Kind::Probe),
            0x21 => Some(Kind::Ack),
            _ => None,
        }
    }
}

/// 一个探测报文的内容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    pub kind: Kind,
    /// 哪一轮打洞。
    pub round: [u8; 16],
    /// 发送方的序号（防重放）。
    pub seq: u32,
    /// 发起探测一方的端点编号（回应原样带回，用来核对）。
    pub socket: u64,
    /// 这一次探测的随机数（回应原样带回）。
    pub nonce: [u8; 12],
}

/// 发包的一方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sender {
    /// 拨号端（QUIC 客户端）。
    Dialer,
    /// 接听端（QUIC 服务端）。
    Listener,
}

/// 打洞用的密钥材料，从 QUIC 连接导出。
#[derive(Clone)]
pub struct Keys {
    /// 拨号端发包用的签名密钥。
    pub dialer: [u8; 32],
    /// 接听端发包用的签名密钥。
    pub listener: [u8; 32],
    /// 代：每条连接一个，换连接后旧包全部作废。
    pub generation: [u8; 16],
    /// IPv6 先行探测用的轮次。
    ///
    /// 与 `generation` 同一种做法：两端从同一份握手材料算出来必然一致，
    /// 第三方拿不到材料就伪造不出轮次；换一条连接轮次就变，旧包自动作废。
    pub v6_round: [u8; 16],
}

/// 从握手材料派生 IPv6 探测的轮次。
///
/// `SHA-256(材料 ‖ "meshlink v6 round")` 取前 16 字节。
pub fn derive_v6_round(material: &[u8; 64]) -> [u8; 16] {
    use sha2::Digest as _;
    let mut hasher = Sha256::new();
    hasher.update(material);
    hasher.update(b"meshlink v6 round");
    let digest = hasher.finalize();
    let mut round = [0u8; 16];
    round.copy_from_slice(&digest[..16]);
    round
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keys").finish_non_exhaustive()
    }
}

fn mac(key: &[u8; 32], data: &[u8]) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC 接受任意长度密钥");
    mac.update(data);
    let digest = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// 是不是探测报文（只看魔数和长度）。
pub fn is_probe(buf: &[u8]) -> bool {
    buf.len() == PACKET_LEN && buf[0..4] == MAGIC
}

fn key_of(keys: &Keys, sender: Sender) -> &[u8; 32] {
    match sender {
        Sender::Dialer => &keys.dialer,
        Sender::Listener => &keys.listener,
    }
}

/// 对端身份：本端是拨号端时，对端就是接听端，反之亦然。
impl Sender {
    /// 对端是谁。
    pub fn peer_of(self) -> Sender {
        match self {
            Sender::Dialer => Sender::Listener,
            Sender::Listener => Sender::Dialer,
        }
    }
}

/// 编码并签名。
pub fn encode(packet: &Probe, keys: &Keys, sender: Sender) -> [u8; PACKET_LEN] {
    let mut out = [0u8; PACKET_LEN];
    out[0..4].copy_from_slice(&MAGIC);
    out[4] = VERSION;
    out[5] = packet.kind as u8;
    out[6..8].copy_from_slice(&PAYLOAD_LEN.to_be_bytes());
    out[8..24].copy_from_slice(&keys.generation);
    out[24..40].copy_from_slice(&packet.round);
    out[40..44].copy_from_slice(&packet.seq.to_be_bytes());
    out[44..52].copy_from_slice(&packet.socket.to_be_bytes());
    out[52..64].copy_from_slice(&packet.nonce);
    let tag = mac(key_of(keys, sender), &out[..SIGNED_LEN]);
    out[SIGNED_LEN..].copy_from_slice(&tag[..TAG_LEN]);
    out
}

/// 验签并解析。签名不对、代不对、内容非法都返回 `None`。
///
/// `sender` 是**这份包声称的发送方**：用它的密钥验，拿别的密钥签的包过不来。
pub fn decode(buf: &[u8], keys: &Keys, sender: Sender) -> Option<Probe> {
    if !is_probe(buf)
        || buf[4] != VERSION
        || u16::from_be_bytes([buf[6], buf[7]]) != PAYLOAD_LEN
        || buf[8..24] != keys.generation
    {
        return None;
    }
    let tag = mac(key_of(keys, sender), &buf[..SIGNED_LEN]);
    let mut diff = 0u8;
    for (a, b) in tag[..TAG_LEN].iter().zip(&buf[SIGNED_LEN..]) {
        diff |= a ^ b;
    }
    if diff != 0 {
        return None;
    }

    let kind = Kind::from_byte(buf[5])?;
    let mut round = [0u8; 16];
    round.copy_from_slice(&buf[24..40]);
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&buf[52..64]);
    Some(Probe {
        kind,
        round,
        seq: u32::from_be_bytes([buf[40], buf[41], buf[42], buf[43]]),
        socket: u64::from_be_bytes(buf[44..52].try_into().ok()?),
        nonce,
    })
}

/// 序号重放窗口：记住最近 256 个序号，重复的只认第一次。
#[derive(Debug, Default)]
pub struct ReplayWindow {
    high: u32,
    seen: [u64; 4],
}
impl ReplayWindow {
    /// 收到一个序号。第一次见返回 `true`；重复、太旧、序号为 0 都返回 `false`。
    pub fn accept(&mut self, seq: u32) -> bool {
        if seq == 0 {
            return false;
        }
        if seq > self.high {
            let shift = seq - self.high;
            if shift >= 256 {
                self.seen = [0; 4];
            } else {
                Self::shift_left(&mut self.seen, shift);
            }
            self.high = seq;
        }
        let offset = self.high - seq;
        if offset >= 256 {
            return false;
        }
        let (word, bit) = ((offset / 64) as usize, offset % 64);
        if self.seen[word] & (1 << bit) != 0 {
            return false;
        }
        self.seen[word] |= 1 << bit;
        true
    }

    fn shift_left(words: &mut [u64; 4], shift: u32) {
        for i in (0..4).rev() {
            let (whole, part) = ((shift / 64) as usize, shift % 64);
            let mut value = if i >= whole {
                words[i - whole] << part
            } else {
                0
            };
            if part != 0 && i > whole {
                value |= words[i - whole - 1] >> (64 - part);
            }
            words[i] = value;
        }
    }
}

/// 收到一个探测包之后的处理结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// 收到一个探测包：对方在试探这条路，该回一个确认。
    ///
    /// 确认必须**从收到探测的那条通道发回去**：换了通道，源端口就变了，
    /// 对端 NAT 上「放行这一条」的规则对不上，回包会被丢掉。
    Probe { to: SocketAddr, echo: Probe },
    /// 收到对我某个探测的确认：这条路双向可通。
    Hit { peer: SocketAddr },
}

/// 一条「探测往来」：发探测、收探测、回确认、认命中。
///
/// 普通打洞和池式打洞的报文处理完全一样，只是探测的目标和用了几条通道不同，
/// 所以这部分共用一个实现。
pub struct Channel {
    keys: Keys,
    sender: Sender,
    seq: u32,
    replay: ReplayWindow,
    /// 发出去的探测：随机数 → 目标地址。收到带这个随机数的确认就说明路通了。
    outstanding: std::collections::HashMap<[u8; 12], SocketAddr>,
    /// 待发的确认：`(通道, 目标地址, 报文)`。
    acks: std::collections::VecDeque<(usize, SocketAddr, Probe)>,
    /// 确认过的对端地址（已经双向可通的）。
    hits: Vec<SocketAddr>,
}

impl Channel {
    /// 新建一条探测往来。`sender` 是本端的身份。
    pub fn new(keys: Keys, sender: Sender) -> Self {
        Self {
            keys,
            sender,
            seq: 0,
            replay: ReplayWindow::default(),
            outstanding: std::collections::HashMap::new(),
            acks: std::collections::VecDeque::new(),
            hits: Vec::new(),
        }
    }

    /// 本端身份。
    pub fn sender(&self) -> Sender {
        self.sender
    }

    /// 把一个探测包编码成可以发出去的字节。
    pub fn encode(&self, packet: &Probe) -> [u8; PACKET_LEN] {
        encode(packet, &self.keys, self.sender)
    }

    /// 下一个序号。
    pub fn next_seq(&mut self) -> u32 {
        self.seq = self.seq.wrapping_add(1);
        if self.seq == 0 {
            self.seq = 1;
        }
        self.seq
    }

    /// 造一个探测包。
    pub fn make_probe(&mut self, round: [u8; 16], socket: u64) -> Probe {
        let mut nonce = [0u8; 12];
        nonce.copy_from_slice(&rand::thread_rng().gen::<[u8; 12]>());
        Probe {
            kind: Kind::Probe,
            round,
            seq: self.next_seq(),
            socket,
            nonce,
        }
    }

    /// 造一个确认包：把探测的负载原样带回去。
    pub fn make_ack(&mut self, round: [u8; 16], echo: &Probe) -> Probe {
        Probe {
            kind: Kind::Ack,
            round,
            seq: self.next_seq(),
            socket: echo.socket,
            nonce: echo.nonce,
        }
    }

    /// 记下「我往这个地址发过一个探测」。
    pub fn record_sent(&mut self, nonce: [u8; 12], to: SocketAddr) {
        self.outstanding.insert(nonce, to);
    }

    /// 收到一个包。验签、轮次、重放都对上了才有结果。
    pub fn on_packet(&mut self, from: SocketAddr, buf: &[u8], round: [u8; 16]) -> Option<Outcome> {
        let packet = decode(buf, &self.keys, self.sender.peer_of())?;
        if packet.round != round || !self.replay.accept(packet.seq) {
            return None;
        }
        match packet.kind {
            Kind::Probe => {
                let echo = self.make_ack(round, &packet);
                Some(Outcome::Probe { to: from, echo })
            }
            Kind::Ack => {
                // 确认必须对得上我发出去过的某个探测：随机数是唯一的凭据。
                // 第三方拿不到 HMAC 密钥，伪造不出带正确随机数的确认。
                let target = self.outstanding.remove(&packet.nonce)?;
                // **不要求回包来源等于探测目标**。
                //
                // 为什么：对端完全可能从**另一个地址**回包 ——
                // 多网卡设备挑源地址、运营商的临时地址轮换、
                // NAT 的映射端口变了…… 这时候路其实是通的，
                // 但因为「地址对不上」就把回包丢掉，直连永远建不起来。
                //
                // 随机数对得上就足够证明「这条路是通的」；
                // 而**回包的来源地址**就是能用的直连地址（对端确实从那儿发过包）。
                if target != from {
                    tracing::debug!(
                        "探测回包来源与探测目标不同：目标 {target}，回包来自 {from}（按回包来源记账）"
                    );
                }
                if !self.hits.contains(&from) {
                    self.hits.push(from);
                }
                Some(Outcome::Hit { peer: from })
            }
        }
    }

    /// 排队一个待发的确认（`lane` 是收到探测的那条通道）。
    pub fn queue_ack(&mut self, lane: usize, to: SocketAddr, ack: Probe) {
        if self.acks.len() < 32 {
            self.acks.push_back((lane, to, ack));
        }
    }

    /// 看一眼队首的确认（发不出去时留在原地，下一轮再发）。
    pub fn peek_ack(&self) -> Option<(usize, SocketAddr, Probe)> {
        self.acks.front().copied()
    }

    /// 取走队首的确认。
    pub fn pop_ack(&mut self) -> Option<(usize, SocketAddr, Probe)> {
        self.acks.pop_front()
    }

    /// 忘掉「我发出去过哪些探测」——换一轮时用。
    pub fn clear_outstanding(&mut self) {
        self.outstanding.clear();
    }

    /// 取走待发的确认（发送方按速率取，一次别取太多）。
    pub fn take_acks(&mut self, limit: usize) -> Vec<(usize, SocketAddr, Probe)> {
        let mut out = Vec::with_capacity(limit.min(self.acks.len()));
        for _ in 0..limit {
            match self.acks.pop_front() {
                Some(item) => out.push(item),
                None => break,
            }
        }
        out
    }

    /// 已经确认双向可通的对端地址。
    pub fn hits(&self) -> &[SocketAddr] {
        &self.hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> Keys {
        Keys {
            dialer: [1; 32],
            listener: [2; 32],
            generation: [3; 16],
            v6_round: [9; 16],
        }
    }

    #[test]
    fn 两端用同一份材料算出的_v6_轮次相同() {
        assert_eq!(derive_v6_round(&[7; 64]), derive_v6_round(&[7; 64]));
        assert_ne!(derive_v6_round(&[7; 64]), derive_v6_round(&[8; 64]));
    }

    fn sample(seq: u32) -> Probe {
        Probe {
            kind: Kind::Probe,
            round: [4; 16],
            seq,
            socket: 7,
            nonce: [5; 12],
        }
    }

    #[test]
    fn 编码后能原样解回来() {
        let keys = keys();
        let bytes = encode(&sample(9), &keys, Sender::Dialer);
        assert_eq!(bytes.len(), PACKET_LEN);
        assert!(is_probe(&bytes));
        assert_eq!(decode(&bytes, &keys, Sender::Dialer), Some(sample(9)));
    }

    #[test]
    fn 换个密钥就验不过() {
        let keys = keys();
        let bytes = encode(&sample(1), &keys, Sender::Dialer);
        // 用接听端的密钥去验拨号端的包
        assert_eq!(decode(&bytes, &keys, Sender::Listener), None);
        // 第三方拿自己的密钥签的包
        let forged = Keys {
            dialer: [9; 32],
            ..keys.clone()
        };
        let bytes = encode(&sample(1), &forged, Sender::Dialer);
        assert_eq!(decode(&bytes, &keys, Sender::Dialer), None);
    }

    #[test]
    fn 代不对就作废() {
        let keys = keys();
        let bytes = encode(&sample(1), &keys, Sender::Listener);
        let other = Keys {
            generation: [8; 16],
            ..keys.clone()
        };
        assert_eq!(decode(&bytes, &other, Sender::Listener), None);
    }

    #[test]
    fn 改一个字节就验不过() {
        let keys = keys();
        for i in 0..PACKET_LEN {
            let mut bytes = encode(&sample(3), &keys, Sender::Dialer);
            bytes[i] ^= 0x01;
            assert_eq!(
                decode(&bytes, &keys, Sender::Dialer),
                None,
                "第 {i} 字节被改"
            );
        }
    }

    #[test]
    fn 重放窗口_重复不认_太旧不认() {
        let mut window = ReplayWindow::default();
        assert!(!window.accept(0), "序号 0 非法");
        assert!(window.accept(1));
        assert!(!window.accept(1), "重复");
        assert!(window.accept(5));
        assert!(window.accept(3), "乱序到达的第一次仍然有效");
        assert!(!window.accept(3));
        // 跳出窗口后，窗口外的旧序号一律作废
        assert!(window.accept(1000));
        assert!(!window.accept(3));
        assert!(!window.accept(744), "1000 - 744 = 256，刚好在窗口之外");
        // 窗口之内、但从没见过的序号，仍然是有效的新包
        assert!(window.accept(745), "1000 - 745 = 255，在窗口之内");
        assert!(!window.accept(745));
        assert!(window.accept(1001));
    }

    #[test]
    fn 重放窗口_跨多个字也能正确移位() {
        let mut window = ReplayWindow::default();
        for seq in [10, 300, 100_000, u32::MAX] {
            assert!(window.accept(seq), "第一次见到 {seq}");
            assert!(!window.accept(seq), "{seq} 重复");
        }
        // 离最新的序号只差 2：还在窗口里，而且从没见过
        assert!(window.accept(u32::MAX - 2));
    }

    #[test]
    fn 通道_探测与确认构成一次命中() {
        let keys = keys();
        let mut dialer = Channel::new(keys.clone(), Sender::Dialer);
        let mut listener = Channel::new(keys, Sender::Listener);
        let round = [7; 16];
        let peer: SocketAddr = "9.9.9.9:5000".parse().unwrap();

        // 拨号端发探测
        let probe = dialer.make_probe(round, 0);
        dialer.record_sent(probe.nonce, peer);
        let bytes = encode(&probe, &dialer.keys, Sender::Dialer);

        // 接听端收到：要求回应
        let listener_to = "1.2.3.4:6000".parse().unwrap();
        let Some(Outcome::Probe { to, echo }) = listener.on_packet(listener_to, &bytes, round)
        else {
            panic!("接听端应该收到一个探测");
        };
        assert_eq!(to, listener_to);
        listener.queue_ack(0, to, echo);

        // 接听端把确认发回去
        let (lane, to, ack) = listener.take_acks(1).remove(0);
        assert_eq!(lane, 0);
        assert_eq!(to, listener_to);
        let ack_bytes = encode(&ack, &listener.keys, Sender::Listener);

        // 拨号端收到确认：命中
        let Some(Outcome::Hit { peer: hit }) = dialer.on_packet(peer, &ack_bytes, round) else {
            panic!("拨号端应该收到确认");
        };
        assert_eq!(hit, peer);
        assert_eq!(dialer.hits(), &[peer]);
    }

    #[test]
    fn 通道_对不上的确认不算命中() {
        let keys = keys();
        let mut dialer = Channel::new(keys.clone(), Sender::Dialer);
        let round = [7; 16];
        let peer: SocketAddr = "9.9.9.9:5000".parse().unwrap();

        let probe = dialer.make_probe(round, 0);
        dialer.record_sent(probe.nonce, peer);
        // 确认的随机数对不上（别人重放的）
        let mut ack = probe;
        ack.kind = Kind::Ack;
        ack.nonce = [1; 12];
        let bytes = encode(&ack, &dialer.keys, Sender::Dialer);
        assert!(
            dialer.on_packet(peer, &bytes, round).is_none(),
            "随机数对不上"
        );
    }

    #[test]
    fn 通道_回包来源与探测目标不同也算命中() {
        // 对端可能从另一个地址回包（多网卡挑源地址、临时地址轮换、
        // NAT 映射端口变了……）。路是通的，不能因为「地址对不上」丢掉回包。
        let keys = keys();
        let mut dialer = Channel::new(keys.clone(), Sender::Dialer);
        let round = [7; 16];
        let target: SocketAddr = "9.9.9.9:5000".parse().unwrap();
        let from: SocketAddr = "9.9.9.9:5001".parse().unwrap();

        let probe = dialer.make_probe(round, 0);
        dialer.record_sent(probe.nonce, target);
        let bytes = encode(&probe, &dialer.keys, Sender::Dialer);

        let mut listener = Channel::new(keys, Sender::Listener);
        let Some(Outcome::Probe { to, echo }) = listener.on_packet(from, &bytes, round) else {
            panic!("接听端应该收到探测");
        };
        assert_eq!(to, from);
        let ack_bytes = encode(&echo, &listener.keys, Sender::Listener);

        let Some(Outcome::Hit { peer }) = dialer.on_packet(from, &ack_bytes, round) else {
            panic!("回包来源与探测目标不同也应该算命中");
        };
        assert_eq!(peer, from, "记账用回包的来源（那才是能用的直连地址）");
    }

    #[test]
    fn 通道_轮次不对的包一律无效() {
        let keys = keys();
        let mut listener = Channel::new(keys.clone(), Sender::Listener);
        let probe = Probe {
            kind: Kind::Probe,
            round: [1; 16],
            seq: 1,
            socket: 0,
            nonce: [2; 12],
        };
        let bytes = encode(&probe, &keys, Sender::Dialer);
        assert!(listener
            .on_packet("1.2.3.4:5".parse().unwrap(), &bytes, [2; 16])
            .is_none());
    }
}
