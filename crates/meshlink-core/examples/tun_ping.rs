//! 真网卡自检：建一块虚拟网卡，在用户态回 ICMP echo。
//!
//! 目的：**验证「IP 包真的能进出系统网络栈」**——
//! 上一轮的 [`MemoryIo`] 只在内存里搬包，这一轮是真的过网卡。
//!
//! 用法（**管理员** PowerShell / root 终端）：
//!
//! ```text
//! # Windows：先拿驱动（wintun.dll 放到 target\debug\ 与 target\release\）
//! pwsh scripts/fetch-wintun.ps1
//!
//! # 建网卡 + 回 echo
//! cargo run --example tun_ping --features tun
//!
//! # 另一个窗口
//! ping 10.250.0.2
//! ```
//!
//! `Ctrl+C` 退出时网卡被删掉（Windows 上连 WinTun 驱动一起卸，`ipconfig` 里不留残留）。
//!
//! ## ping 哪个地址
//!
//! 网卡自己的地址是 `10.250.0.1`，**ping 它 Windows 会本地应答**（根本不经过虚拟网卡），
//! 所以真正验证虚拟网卡的是 `ping 10.250.0.2`：这个地址没有主人，路由把它送到虚拟网卡，
//! 由本程序在用户态回一个 Echo Reply。

use std::net::Ipv4Addr;
use std::time::Duration;

use meshlink_core::router;
use meshlink_core::tun::tun_io::TunIo;
use meshlink_core::tun::PacketIo;

/// 网卡地址。
const ADDR: Ipv4Addr = Ipv4Addr::new(10, 250, 0, 1);
/// 前缀长度。
const PREFIX: u8 = 24;
/// 网段（加路由用）。
const NET: Ipv4Addr = Ipv4Addr::new(10, 250, 0, 0);
/// MTU。
const MTU: usize = 1400;
/// 缓冲区：MTU + 一点余量。
const BUFLEN: usize = MTU + 64;

/// IPv4 头最短长度（没有选项时）。
const IPV4_MIN_HDR: usize = 20;
/// IP 协议号：ICMP。
const PROTO_ICMP: u8 = 1;
/// ICMP 类型：Echo Request / Echo Reply。
const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_ECHO_REPLY: u8 = 0;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 建网卡。退出时删掉（Windows 上顺带把 WinTun 驱动卸了）。
    let io = TunIo::open_ephemeral("meshlink", ADDR, PREFIX, MTU).await?;
    println!("虚拟网卡已建好：{}（{ADDR}/{PREFIX}）", io.iface());

    // 网段路由：Windows 传 ifindex，Unix 传设备名（router 那层知道差别）。
    match router::add_cidr_route((NET, PREFIX), &io.route_target()) {
        Ok(()) => println!("已加网段路由：{NET}/{PREFIX} → {}", io.route_target()),
        // 已经有一条一样的路由不算错（比如内核自动加的那条），不致命。
        Err(e) => println!("加网段路由失败（可能有同名路由，不影响 ping）：{e}"),
    }

    println!("在另一个窗口 ping 10.250.0.2（走虚拟网卡）；Ctrl+C 退出并删网卡。");
    println!("（ping {ADDR} 是网卡自己的地址，Windows 会本地应答，不经过虚拟网卡）");

    let mut buf = vec![0u8; BUFLEN];
    loop {
        let n = tokio::select! {
            res = io.recv(&mut buf) => match res {
                Ok(n) => n,
                Err(e) => {
                    eprintln!("读包失败：{e}");
                    break;
                }
            },
            _ = tokio::signal::ctrl_c() => {
                println!("\n收到 Ctrl+C，删网卡…");
                break;
            }
        };

        if let Some(reply) = echo_reply(&buf[..n]) {
            let src = Ipv4Addr::from(<[u8; 4]>::try_from(&reply[12..16]).unwrap());
            let dst = Ipv4Addr::from(<[u8; 4]>::try_from(&reply[16..20]).unwrap());
            println!("收到 Echo Request {dst} → {src}，回一个 Echo Reply");
            io.send(&reply).await?;
        }
    }

    // 显式 drop：Windows 上删网卡要走 `WintunDeleteDriver`，
    // 而 tun-rs 的后台读线程可能还攥着句柄，得给它一点时间放掉。
    drop(io);
    tokio::time::sleep(Duration::from_millis(500)).await;
    println!("网卡已删除。");
    Ok(())
}

/// 把一个 ICMP Echo Request 变成 Echo Reply；不是 echo request 就返回 `None`。
///
/// 只动三样东西：源/目的地址对调、TTL 换成 64、两处校验和重算。
fn echo_reply(pkt: &[u8]) -> Option<Vec<u8>> {
    if pkt.len() < IPV4_MIN_HDR + 8 {
        return None;
    }
    // 版本必须是 IPv4
    if pkt[0] >> 4 != 4 {
        return None;
    }
    // IHL 是 32 位字个数，至少 5（20 字节）
    let ihl = (pkt[0] & 0x0f) as usize * 4;
    if ihl < IPV4_MIN_HDR || pkt.len() < ihl + 8 {
        return None;
    }
    // 总长度字段说了算（截断的包不管）
    let total_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if total_len < ihl + 8 || total_len > pkt.len() {
        return None;
    }
    // 只处理 ICMP 的 Echo Request
    if pkt[9] != PROTO_ICMP || pkt[ihl] != ICMP_ECHO_REQUEST {
        return None;
    }

    let mut out = pkt[..total_len].to_vec();

    // 源/目的地址对调（先取出原值，不然第二次拷贝读到的是已经换过的）
    let src = [out[12], out[13], out[14], out[15]];
    let dst = [out[16], out[17], out[18], out[19]];
    out[12..16].copy_from_slice(&dst);
    out[16..20].copy_from_slice(&src);

    // TTL 换成 64，IPv4 头校验和重算（先把校验和字段清零）
    out[8] = 64;
    out[10] = 0;
    out[11] = 0;
    let sum = checksum(&out[..ihl]);
    out[10..12].copy_from_slice(&sum.to_be_bytes());

    // ICMP 类型换成 Echo Reply，ICMP 校验和重算
    out[ihl] = ICMP_ECHO_REPLY;
    out[ihl + 2] = 0;
    out[ihl + 3] = 0;
    let icmp_len = total_len - ihl;
    let sum = checksum(&out[ihl..ihl + icmp_len]);
    out[ihl + 2..ihl + 4].copy_from_slice(&sum.to_be_bytes());

    Some(out)
}

/// Internet checksum（RFC 1071）：16 位一组求和，进位回卷，最后取反。
fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut chunks = data.chunks_exact(2);
    for c in &mut chunks {
        sum += u16::from_be_bytes([c[0], c[1]]) as u32;
    }
    // 奇数长度：最后一个字节当高字节
    if let Some(&last) = chunks.remainder().first() {
        sum += (last as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一个 ICMP Echo Request（IPv4 头 20 字节 + ICMP 头 8 字节）。
    ///
    /// ICMP Echo 的头：type(1) code(1) checksum(2) id(2) seq(2)。
    fn echo_request() -> Vec<u8> {
        let mut pkt = vec![0u8; 28];
        pkt[0] = 0x45; // 版本 4，IHL 5
        pkt[2..4].copy_from_slice(&(28u16).to_be_bytes()); // 总长度
        pkt[8] = 64; // TTL
        pkt[9] = PROTO_ICMP; // 协议号
        pkt[12..16].copy_from_slice(&[192, 168, 1, 100]); // 源
        pkt[16..20].copy_from_slice(&[10, 250, 0, 2]); // 目的
        pkt[20] = ICMP_ECHO_REQUEST;
        pkt[21] = 0; // code
        pkt[24..26].copy_from_slice(&0x1234u16.to_be_bytes()); // id
        pkt[26..28].copy_from_slice(&0x0001u16.to_be_bytes()); // seq
                                                               // IPv4 头校验和
        let sum = checksum(&pkt[..20]);
        pkt[10..12].copy_from_slice(&sum.to_be_bytes());
        // ICMP 校验和
        let sum = checksum(&pkt[20..]);
        pkt[22..24].copy_from_slice(&sum.to_be_bytes());
        pkt
    }

    #[test]
    fn 校验和自洽() {
        // 整个头（含校验和字段）求和应为 0xffff，取反后为 0
        let pkt = echo_request();
        assert_eq!(checksum(&pkt[..20]), 0);
        assert_eq!(checksum(&pkt[20..]), 0);
    }

    #[test]
    fn echo_request变成_echo_reply() {
        let req = echo_request();
        let reply = echo_reply(&req).expect("echo request 应该被识别");

        // 类型换成 Echo Reply
        assert_eq!(reply[20], ICMP_ECHO_REPLY);
        // 源/目的对调
        assert_eq!(&reply[12..16], &[10, 250, 0, 2]);
        assert_eq!(&reply[16..20], &[192, 168, 1, 100]);
        // TTL
        assert_eq!(reply[8], 64);
        // 总长度不变
        assert_eq!(&reply[2..4], &req[2..4]);
        // id / seq 原样带回（偏移 4..8 是 ICMP 里的 id/seq）
        assert_eq!(&reply[24..28], &req[24..28]);
        // 两处校验和都要对
        assert_eq!(checksum(&reply[..20]), 0);
        assert_eq!(checksum(&reply[20..]), 0);
    }

    #[test]
    fn 非_echo_request不管() {
        let mut req = echo_request();
        req[20] = 3; // ICMP Echo Request 之外的类型
        assert!(echo_reply(&req).is_none());

        let mut req = echo_request();
        req[9] = 6; // TCP
        assert!(echo_reply(&req).is_none());
    }

    #[test]
    fn 截断的包不管() {
        let req = echo_request();
        assert!(echo_reply(&req[..10]).is_none());
        assert!(echo_reply(&req[..20]).is_none());
    }
}
