//! IP 包在 QUIC 数据报里的封装、解封装与入站校验。
//!
//! IP 包不走流，走**数据报**（datagram）：每个 IP 包一个数据报，
//! 首字节是类型标记 [`TAG_IP`]（和 [`crate::stream`] 里流类型用的是同一个常量），
//! 后面就是原始的 IP 包：
//!
//! ```text
//!   ┌──────┬────────────────────────┐
//!   │ 0x02 │ 原始 IP 包（IPv4 头…） │
//!   └──────┴────────────────────────┘
//! ```
//!
//! 用数据报而不是流，是因为 IP 包是「要么完整到达、要么丢掉」的东西
//! （TCP 会重传，IP 不会），数据报正好是这个语义；
//! 而且数据报不会像流那样在连接上排队，延迟低得多。
//!
//! ## 入站校验（防欺骗）
//!
//! 收到一个数据报之后，除了看首字节，还要看 IP 包本身：
//!
//! * 必须是 IPv4（首字节高 4 位是 4）；
//! * 总长度字段必须等于实际包长（截断的包要丢掉）；
//! * **源地址必须等于这条链路对端的虚拟 IP** ——
//!   这一条是防欺骗的关键：不然任何人都能伪造源地址，
//!   让别人的包看起来像是从这个虚拟 IP 发出来的。

use std::net::Ipv4Addr;

use crate::stream::TAG_IP;

/// 类型标记占的字节数。
const TAG_LEN: usize = 1;

/// MTU 的余量：给 IP 头之外的东西留的（QUIC/UDP 头、封装等）。
const MTU_MARGIN: usize = 20;

/// 协议号：ICMP。
const PROTO_ICMP: u8 = 1;

/// ICMP 类型：目的不可达。
const ICMP_DEST_UNREACH: u8 = 3;

/// ICMP 码：需要分片（fragmentation needed）。
const ICMP_FRAG_NEEDED: u8 = 4;

/// ICMP 报文里带回来的原包长度（原包头 + 前 8 字节载荷）。
const ICMP_ECHO_LEN: usize = 28;

/// 「下一跳 MTU」的最小值（RFC 1191：不能小于 68）。
const MIN_NEXT_HOP_MTU: u16 = 68;

/// 把一个 IP 包封成数据报：`[0x02][原始 IP 包]`。
pub fn pack(pkt: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(TAG_LEN + pkt.len());
    out.push(TAG_IP);
    out.extend_from_slice(pkt);
    out
}

/// 解开一个数据报：首字节不是 [`TAG_IP`] 就返回 `None`。
///
/// 返回的是里面那个 IP 包（不含标记）。
/// 只有标记没有载荷时返回空切片 —— 是不是合法的 IP 包由 [`check_inbound`] 判。
pub fn unpack(buf: &[u8]) -> Option<&[u8]> {
    let (tag, rest) = buf.split_first()?;
    if *tag != TAG_IP {
        return None;
    }
    Some(rest)
}

/// 入站校验：这个 IP 包是不是这条链路的对端发来的。
///
/// 三条都要过：IPv4、总长度字段等于包长、**源地址等于对端的虚拟 IP**。
///
/// 校验和这一轮**不查** —— 内核的 TUN 已经把包原样交出来了，
/// 真要查也得按「可能开着硬件校验和」的情况处理，很容易误杀。
/// 源地址那一条比校验和更能防 spoof。
pub fn check_inbound(pkt: &[u8], peer_vip: Ipv4Addr) -> bool {
    // 至少要有一个完整的 IPv4 头（20 字节）
    if pkt.len() < 20 {
        return false;
    }
    // 版本必须是 4（高 4 位）
    if pkt[0] >> 4 != 4 {
        return false;
    }
    // 总长度字段必须等于实际包长（截断 / 多余都要丢掉）
    let total = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if total != pkt.len() {
        return false;
    }
    // 源地址必须是对端的虚拟 IP（防欺骗）
    pkt[12..16] == peer_vip.octets()
}

/// 推 TUN 的 MTU：取各条链路里**最小**的数据报大小，减去类型标记和余量。
///
/// `sizes` 是各条链路的 `max_datagram_size()`。
///
/// * 没有链路 → 0（还没有可用链路，别配 MTU）；
/// * 最小值比开销还小 → 0（配不出正数的 MTU）。
///
/// quinn 的 UDP 负载上限是 1340 → 数据报上限 1302 → 典型值是 `1302 − 1 − 20 = 1281`。
/// （Windows 要求网卡 MTU ≥ 1280，所以这个值不能再小——见 `quic.rs` 里 `MAX_UDP_PAYLOAD` 的说明。）
pub fn mtu_for(sizes: impl IntoIterator<Item = usize>) -> usize {
    let min = sizes.into_iter().min().unwrap_or(0);
    min.saturating_sub(TAG_LEN + MTU_MARGIN)
}

/// 互联网校验和（RFC 1071）。
///
/// IP 头与 ICMP 报文的校验和都用它 —— **算错的话内核会直接丢掉整个包**
/// （ICMP 的校验和错了，源主机根本收不到「需要分片」，于是照旧发大包，
/// 照样是黑洞）。
pub fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut chunks = data.chunks_exact(2);
    for chunk in &mut chunks {
        sum += u16::from_be_bytes([chunk[0], chunk[1]]) as u32;
    }
    // 奇数长度：最后一个字节当高位补上。
    if let Some(&last) = chunks.remainder().first() {
        sum += (last as u32) << 8;
    }
    // 折叠进位。
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// 这个包是不是 IP 分片（偏移非 0，或「更多分片」置位）。
///
/// **为什么要分清**：非首个分片不能回「需要分片」——
/// RFC 1191 只允许对**完整**的报文回这个 ICMP（否则源主机无法据此分片）。
pub fn is_fragment(pkt: &[u8]) -> bool {
    if pkt.len() < 20 || pkt[0] >> 4 != 4 {
        return false;
    }
    let flags_frag = u16::from_be_bytes([pkt[6], pkt[7]]);
    // 0x2000 = MF（更多分片），0x1fff = 片偏移。
    flags_frag & 0x2000 != 0 || flags_frag & 0x1fff != 0
}

/// 取 IP 包的源地址。
pub fn src_vip(pkt: &[u8]) -> Option<Ipv4Addr> {
    if pkt.len() < 20 || pkt[0] >> 4 != 4 {
        return None;
    }
    Some(Ipv4Addr::new(pkt[12], pkt[13], pkt[14], pkt[15]))
}

/// 生成「需要分片」的 ICMP 报文（RFC 1191），带完整的 IP 头。
///
/// **用途：路径 MTU 发现（PMTUD）**。超过路径 MTU 的包被丢掉时，
/// 回这么一条报文，把「下一跳 MTU」告诉源主机 —— 源主机就会按这个 MTU
/// 重新分片（或者干脆改发小包）。
///
/// **不发的话是什么症状**：小包能通、大包凭空消失（PMTU 黑洞）——
/// 表现为「能 ping 通，但 SSH / 文件传输一卡一卡」或「大文件传到一半就不动了」。
/// 源主机不知道路径 MTU 变了，还按老 MTU 发大包，全被丢掉。
///
/// * `src` / `dst`：ICMP 报文的源 / 目的（`src` 是我们自己的虚拟 IP，
///   `dst` 是被丢那个包的源地址）；
/// * `original`：被丢掉的包（取它的头 + 前 8 字节载荷放进 ICMP 里，
///   源主机靠这段认出是哪个连接出的问题）；
/// * `mtu`：下一跳 MTU（这条路径能承载的最大 IP 包长）。
pub fn icmp_frag_needed(src: Ipv4Addr, dst: Ipv4Addr, original: &[u8], mtu: usize) -> Vec<u8> {
    let mtu = (mtu.min(u16::MAX as usize) as u16).max(MIN_NEXT_HOP_MTU);

    // ICMP 报文：8 字节头 + 原包的前 28 字节（头 + 8 字节载荷）。
    let mut icmp = Vec::with_capacity(8 + ICMP_ECHO_LEN);
    icmp.push(ICMP_DEST_UNREACH);
    icmp.push(ICMP_FRAG_NEEDED);
    icmp.extend_from_slice(&[0, 0]); // 校验和（下面算）
    icmp.extend_from_slice(&[0, 0]); // 未用
    icmp.extend_from_slice(&mtu.to_be_bytes()); // 下一跳 MTU
    let take = original.len().min(ICMP_ECHO_LEN);
    icmp.extend_from_slice(&original[..take]);
    // 校验和覆盖整条 ICMP 报文（含原包那截）。
    let sum = checksum(&icmp);
    icmp[2..4].copy_from_slice(&sum.to_be_bytes());

    // 外层 IP 头：源是我们，目的是被丢包的源地址。
    let total = 20 + icmp.len();
    let mut ip = vec![0u8; 20];
    ip[0] = 0x45; // 版本 4，头长 5×4=20
    ip[1] = 0; // TOS
    ip[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    ip[4..6].copy_from_slice(&[0, 1]); // 标识
    ip[6..8].copy_from_slice(&[0, 0]); // 不分片
    ip[8] = 64; // TTL
    ip[9] = PROTO_ICMP;
    ip[12..16].copy_from_slice(&src.octets());
    ip[16..20].copy_from_slice(&dst.octets());
    let sum = checksum(&ip);
    ip[10..12].copy_from_slice(&sum.to_be_bytes());

    ip.extend_from_slice(&icmp);
    ip
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    /// 构造一个 IPv4 包：20 字节头 + 载荷。
    fn ipv4(src: [u8; 4], dst: [u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut pkt = vec![0u8; 20];
        pkt[0] = 0x45;
        pkt[1] = 0;
        let total = (20 + payload.len()) as u16;
        pkt[2..4].copy_from_slice(&total.to_be_bytes());
        pkt[8] = 64;
        pkt[9] = 17;
        pkt[12..16].copy_from_slice(&src);
        pkt[16..20].copy_from_slice(&dst);
        pkt.extend_from_slice(payload);
        pkt
    }

    #[test]
    fn pack_unpack_roundtrip() {
        let p = ipv4([1; 4], [2; 4], b"x");
        assert_eq!(unpack(&pack(&p)), Some(&p[..]));
    }

    #[test]
    fn unpack_rejects_other_tags() {
        assert_eq!(unpack(&[0x01, 1, 2]), None);
        assert_eq!(unpack(&[]), None);
    }

    #[test]
    fn check_inbound_rejects_spoofed_source() {
        let vip = Ipv4Addr::new(100, 66, 0, 2);
        assert!(check_inbound(
            &ipv4([100, 66, 0, 2], [100, 66, 0, 1], b"hi"),
            vip
        ));
        assert!(!check_inbound(
            &ipv4([100, 66, 0, 9], [100, 66, 0, 1], b"hi"),
            vip
        ));
        assert!(!check_inbound(
            &ipv4([100, 66, 0, 2], [100, 66, 0, 1], b"hi"),
            Ipv4Addr::new(100, 66, 0, 3)
        ));
    }

    #[test]
    fn check_inbound_rejects_non_ipv4_and_bad_length() {
        let vip = Ipv4Addr::new(100, 66, 0, 2);
        assert!(!check_inbound(&[0x60; 40], vip));
        let mut p = ipv4([100, 66, 0, 2], [100, 66, 0, 1], b"hi");
        p[3] = 99;
        assert!(!check_inbound(&p, vip));
        assert!(!check_inbound(&[0x45], vip));
    }

    #[test]
    fn mtu_for_takes_min_and_leaves_margin() {
        assert_eq!(mtu_for([1302, 1302]), 1281);
        assert_eq!(mtu_for([1302, 1240]), 1219);
        assert_eq!(mtu_for([]), 0);
    }

    #[test]
    fn pack_uses_the_ip_stream_tag() {
        assert_eq!(pack(&[])[0], crate::stream::TAG_IP);
        assert_eq!(pack(&[1, 2])[0], 0x02);
    }

    #[test]
    fn unpack_rejects_empty_buffer() {
        assert_eq!(unpack(&[]), None);
    }

    #[test]
    fn unpack_of_tag_only_yields_empty_payload() {
        // 只有标记没有载荷：解出来是空包（合不合法由 check_inbound 判）
        assert_eq!(unpack(&[0x02]), Some(&[][..]));
    }

    #[test]
    fn check_inbound_rejects_empty_and_truncated_packets() {
        let vip = Ipv4Addr::new(100, 66, 0, 2);
        assert!(!check_inbound(&[], vip));
        assert!(!check_inbound(&[0x45], vip));
        assert!(!check_inbound(&[0x45; 19], vip));
    }

    #[test]
    fn check_inbound_accepts_a_well_formed_packet() {
        let vip = Ipv4Addr::new(100, 66, 0, 2);
        assert!(check_inbound(
            &ipv4([100, 66, 0, 2], [100, 66, 0, 1], b"hi"),
            vip
        ));
    }

    #[test]
    fn check_inbound_rejects_length_that_does_not_match() {
        let vip = Ipv4Addr::new(100, 66, 0, 2);
        let mut p = ipv4([100, 66, 0, 2], [100, 66, 0, 1], b"hi");
        // 总长度字段比实际长度小
        p[3] = 21;
        assert!(!check_inbound(&p, vip));
    }

    #[test]
    fn mtu_for_handles_tiny_and_empty_link_sets() {
        assert_eq!(mtu_for([]), 0);
        assert_eq!(mtu_for([10]), 0);
        assert_eq!(mtu_for([1302, 1340]), 1281);
        assert_eq!(mtu_for([1340, 1302]), 1281);
    }

    /// 校验和：自己算一遍等于 0（互联网校验和的标准性质）。
    #[test]
    fn 校验和自检等于零() {
        let data = [0x45u8, 0x00, 0x00, 0x1c, 0x00, 0x01, 0x00, 0x00, 0x40, 0x01];
        let sum = checksum(&data);
        // 把校验和填回去再算一次，结果应该是 0。
        let mut with_sum = data.to_vec();
        with_sum.extend_from_slice(&sum.to_be_bytes());
        assert_eq!(checksum(&with_sum), 0);
    }

    /// 校验和：奇数长度也要算对（补一个 0 字节）。
    #[test]
    fn 校验和_奇数长度也算得对() {
        let mut with_sum = vec![0x45u8, 0x00, 0x00, 0x1c];
        with_sum.extend_from_slice(&checksum(&[0x45, 0x00, 0x00, 0x1c]).to_be_bytes());
        assert_eq!(checksum(&with_sum), 0);
    }

    /// 「需要分片」的 ICMP：结构对，两个校验和都对。
    #[test]
    fn icmp_需要分片_结构与校验和都对() {
        let src = Ipv4Addr::new(100, 66, 0, 1);
        let dst = Ipv4Addr::new(100, 66, 0, 2);
        let original = ipv4([100, 66, 0, 2], [100, 66, 0, 9], &[0u8; 1400]);
        let msg = icmp_frag_needed(src, dst, &original, 1281);

        // 外层是 IP 头（20 字节）+ ICMP 报文。
        assert_eq!(msg[0] >> 4, 4, "外层必须是 IPv4");
        assert_eq!(msg[9], 1, "协议号必须是 ICMP");
        let total = u16::from_be_bytes([msg[2], msg[3]]) as usize;
        assert_eq!(total, msg.len(), "总长度字段要等于实际长度");
        assert_eq!(&msg[12..16], &src.octets());
        assert_eq!(&msg[16..20], &dst.octets());
        // IP 头校验和。
        assert_eq!(checksum(&msg[..20]), 0, "IP 头校验和不对");
        // ICMP：类型 3、码 4，校验和覆盖整条报文。
        assert_eq!(msg[20], 3, "ICMP 类型要是「目的不可达」");
        assert_eq!(msg[21], 4, "ICMP 码要是「需要分片」");
        assert_eq!(checksum(&msg[20..]), 0, "ICMP 校验和不对");
        // 下一跳 MTU。
        assert_eq!(u16::from_be_bytes([msg[26], msg[27]]), 1281);
    }

    /// 下一跳 MTU 不能小于 68（RFC 1191）。
    #[test]
    fn icmp_下一跳_mtu_有下限() {
        let msg = icmp_frag_needed(
            Ipv4Addr::new(100, 66, 0, 1),
            Ipv4Addr::new(100, 66, 0, 2),
            &[0x45u8; 20],
            10,
        );
        assert_eq!(u16::from_be_bytes([msg[26], msg[27]]), 68);
    }

    /// ICMP 里要带上原包的头 + 前 8 字节载荷（源主机靠它认出是哪个连接）。
    #[test]
    fn icmp_带原包的头与载荷() {
        let original = ipv4([100, 66, 0, 2], [100, 66, 0, 9], b"12345678abcdefgh");
        let msg = icmp_frag_needed(
            Ipv4Addr::new(100, 66, 0, 1),
            Ipv4Addr::new(100, 66, 0, 2),
            &original,
            1281,
        );
        // 28 字节头之后是原包的前 28 字节。
        let echo = &msg[28..];
        assert_eq!(echo.len(), 28);
        assert_eq!(&echo[..20], &original[..20], "要带上原包的 IP 头");
        assert_eq!(&echo[20..28], &original[20..28], "要带上前 8 字节载荷");
    }

    /// 分片识别：带偏移的包 / MF 置位的包都算分片。
    #[test]
    fn 认得出_ip_分片() {
        let mut pkt = ipv4([100, 66, 0, 2], [100, 66, 0, 9], b"x");
        assert!(!is_fragment(&pkt));
        // 片偏移非 0。
        pkt[6..8].copy_from_slice(&0x0001u16.to_be_bytes());
        assert!(is_fragment(&pkt));
        // MF（更多分片）置位。
        pkt[6..8].copy_from_slice(&0x2000u16.to_be_bytes());
        assert!(is_fragment(&pkt));
        // 不是 IPv4 / 太短 → 不算分片。
        assert!(!is_fragment(&[]));
        assert!(!is_fragment(&[0x60; 40]));
    }

    /// 取源地址。
    #[test]
    fn 取源地址() {
        let pkt = ipv4([100, 66, 0, 2], [100, 66, 0, 9], b"x");
        assert_eq!(src_vip(&pkt), Some(Ipv4Addr::new(100, 66, 0, 2)));
        assert_eq!(src_vip(&[]), None);
        assert_eq!(src_vip(&[0x45; 19]), None);
    }
}
