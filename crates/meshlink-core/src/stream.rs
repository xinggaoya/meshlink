//! 应用流的类型标记与**隧道流首部**。
//!
//! 协议升到 `meshlink/2` 之后，一条 QUIC 双向流的首字节是**流类型**：
//!
//! | 标记 | 含义 |
//! |------|------|
//! | `0x01` | TCP 隧道（[`crate::tunnel`] 的 `open_tunnel` ↔ `accept_tunnel`） |
//! | `0x02` | IP 包（保留给虚拟 IP 隧道；IP 包实际走 QUIC 数据报） |
//!
//! 流 0 是认证流、流 1 是升级控制流（这两条不带标记），
//! 之后开的流首字节才是类型标记 —— 这样以后加新的流类型不用再动隧道代码。
//!
//! ## 隧道流首部
//!
//! TCP 隧道流的首部紧跟在流类型标记后面，格式是：
//!
//! ```text
//!   [0x01 类型标记][u16 host_len 大端][host（UTF-8 字节）][u16 port 大端]
//! ```
//!
//! | 字段 | 含义 |
//! |------|------|
//! | `0x01` | 流类型标记（[`TAG_TCP`]） |
//! | `host_len` | 主机文本的**字节数**（大端 u16） |
//! | `host` | 目标主机：域名或 IP 的文本形式（UTF-8） |
//! | `port` | 目标端口（大端 u16；**0 是非法的**） |
//!
//! 首部后面紧跟原始字节（TCP 载荷），双向原样搬运。
//!
//! **为什么首部要带目标地址**：两端都是守护进程，A 端只知道「我要去
//! B 端连 `target`」，B 端必须从流里读到它才知道该连谁 ——
//! 没有协商的余地，所以直接写进首部。**目标地址在隧道对端那台机器上解析。**
//!
//! 编解码在这里（[`encode_preamble`] / [`read_preamble`]），
//! 隧道本身在 [`crate::tunnel`] —— **core 里只有这一份实现**。

use std::net::SocketAddr;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{Error, Result};

/// TCP 隧道流。
pub const TAG_TCP: u8 = 0x01;
/// IP 包流（保留）。
pub const TAG_IP: u8 = 0x02;
/// **测速流**：发多少字节过去，对端收完回一个字节数。
///
/// 用来量「这条链路到底有多快」（直连 / 中继差别很大）。
/// 不是隧道流 —— 对端收到它只收字节、**不连任何目标**。
pub const TAG_PROBE: u8 = 0x03;

/// **串流远程桌面会话流**：一条双向流承载整个会话（控制 + 帧同流）。
///
/// 旧版本对端不认识这个类型，会按现有的「未知的流类型」路径
/// 丢掉这条流（**不影响别的流**）—— 所以加新功能不用改 ALPN。
pub const TAG_DESKTOP: u8 = 0x04;

/// **串流远程桌面的控制通道**（2026-12-02 加）：只走控制帧（小帧）。
///
/// **为什么要单开一条流**：视频帧和控制帧挤在同一条流上时，
/// 控制帧要排在**已经发出去的视频字节**后面 —— 慢链路上实测
/// 往返延迟从 0.4 秒涨到 4.6 秒（同一份代码，只因链路瞬时速率不同）。
/// 光标 / 回执 / Pong 排在视频后面，就是「光标卡顿」的根因。
///
/// **只给「被控端 → 主控端」这个方向单开**：QUIC 双向流的两个方向
/// 各自独立流控，所以「主控端 → 被控端」方向本来就没有视频排队。
///
/// 旧版本对端不认识这个类型，会按现有的「未知的流类型」路径丢掉这条流
/// （**不影响别的流**）—— 所以加新功能不用改 ALPN，也不破坏兼容性。
pub const TAG_DESKTOP_CONTROL: u8 = 0x05;

/// 隧道流首部里主机部分的长度上限（域名最多 253 字节，IP 文本最多 45）。
pub const MAX_HOST_LEN: usize = 1024;

/// 隧道流首部：**目标地址**（在隧道对端那台机器上解析）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preamble {
    /// 目标主机：域名或 IP 的文本形式（UTF-8）。
    pub host: String,
    /// 目标端口（**0 非法**）。
    pub port: u16,
}

impl Preamble {
    /// 建一个首部（校验主机长度与端口）。
    pub fn new(host: impl Into<String>, port: u16) -> Result<Self> {
        let host = host.into();
        if host.len() > MAX_HOST_LEN {
            return Err(Error::Other(format!(
                "目标主机太长（{} 字节，上限 {MAX_HOST_LEN}）",
                host.len()
            )));
        }
        if port == 0 {
            return Err(Error::Other("目标端口不能是 0".to_string()));
        }
        Ok(Self { host, port })
    }

    /// 从 socket 地址建首部（主机用 IP 的文本形式）。
    pub fn from_addr(addr: SocketAddr) -> Result<Self> {
        Self::new(addr.ip().to_string(), addr.port())
    }

    /// 目标地址的文本形式（`host:port`），给日志用。
    pub fn target(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// 写流类型标记。
pub async fn write_tag<W: AsyncWrite + Unpin>(w: &mut W, tag: u8) -> Result<()> {
    w.write_all(&[tag]).await?;
    Ok(())
}

/// 读流类型标记。类型不认识就报错。
///
/// 认得出来的类型只有 [`TAG_TCP`] 和 [`TAG_IP`]；
/// 调用方自己决定这个类型要不要处理（隧道只处理 [`TAG_TCP`]）。
pub async fn read_tag<R: AsyncRead + Unpin>(r: &mut R) -> Result<u8> {
    let tag = read_tag_raw(r).await?;
    if tag != TAG_TCP
        && tag != TAG_IP
        && tag != TAG_PROBE
        && tag != TAG_DESKTOP
        && tag != TAG_DESKTOP_CONTROL
    {
        return Err(Error::Other(format!("未知的应用流类型 0x{tag:02X}")));
    }
    Ok(tag)
}

/// 只读标记字节，不校验类型。
///
/// 分派的一方要用它：读到的类型不认识时应当**丢掉这条流**，
/// 而不是把整个连接带崩。
pub async fn read_tag_raw<R: AsyncRead + Unpin>(r: &mut R) -> Result<u8> {
    let mut buf = [0u8; 1];
    r.read_exact(&mut buf).await?;
    Ok(buf[0])
}

// ------------------------------------------------------------------ //
// 隧道流首部
// ------------------------------------------------------------------ //

/// 编码隧道流首部（**含**流类型标记）。
///
/// 格式：`[0x01][u16 host_len][host][u16 port]`（多字节都是大端）。
///
/// * 主机太长（> [`MAX_HOST_LEN`] 字节）→ 报错；
/// * 端口为 0 → 报错（写出去的流对端一定不认，不如当场报错）。
pub fn encode_preamble(host: &str, port: u16) -> Result<Vec<u8>> {
    let bytes = host.as_bytes();
    if bytes.len() > MAX_HOST_LEN {
        return Err(Error::Other(format!(
            "目标主机太长（{} 字节，上限 {MAX_HOST_LEN}）",
            bytes.len()
        )));
    }
    if port == 0 {
        return Err(Error::Other("目标端口不能是 0".to_string()));
    }
    let mut out = Vec::with_capacity(3 + bytes.len() + 2);
    out.push(TAG_TCP);
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(bytes);
    out.extend_from_slice(&port.to_be_bytes());
    Ok(out)
}

/// 解码隧道流首部（**含**流类型标记）。
///
/// 认不出来的就报错，调用方据此**丢掉那条流**（不影响别的流）：
///
/// * 类型标记不是 TCP 隧道（`0x01`）；
/// * `host_len` 越界（> [`MAX_HOST_LEN`]）；
/// * 主机不是合法的 UTF-8；
/// * 端口为 0；
/// * 首部被截断（流读着读着就断了）。
pub async fn read_preamble<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Preamble> {
    let tag = read_tag_raw(reader)
        .await
        .map_err(|err| Error::Other(format!("隧道流首部读不出来：{err}")))?;
    if tag != TAG_TCP {
        return Err(Error::Other(format!("不是 TCP 隧道流（类型 0x{tag:02X}）")));
    }
    read_preamble_body(reader).await
}

/// 读首部里**目标地址**那一段（**不含**类型标记）。
///
/// 单独拆出来：分派的一方要先读标记、按类型分流
/// （测速流没有目标地址）。
pub async fn read_preamble_body<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Preamble> {
    let mut len_buf = [0u8; 2];
    reader
        .read_exact(&mut len_buf)
        .await
        .map_err(|err| Error::Other(format!("隧道流首部读不出来：{err}")))?;
    let len = u16::from_be_bytes(len_buf) as usize;
    if len > MAX_HOST_LEN {
        return Err(Error::Other(format!(
            "隧道流首部里的主机太长（{len} 字节，上限 {MAX_HOST_LEN}）"
        )));
    }
    let mut host = vec![0u8; len];
    reader
        .read_exact(&mut host)
        .await
        .map_err(|err| Error::Other(format!("隧道流首部读不出来：{err}")))?;
    let host = String::from_utf8(host)
        .map_err(|err| Error::Other(format!("隧道流首部里的主机不是合法的 UTF-8：{err}")))?;
    let mut port_buf = [0u8; 2];
    reader
        .read_exact(&mut port_buf)
        .await
        .map_err(|err| Error::Other(format!("隧道流首部读不出来：{err}")))?;
    let port = u16::from_be_bytes(port_buf);
    if port == 0 {
        return Err(Error::Other("隧道流首部里没有目标端口".to_string()));
    }
    Ok(Preamble { host, port })
}

/// 把首部写到流上（**含**流类型标记）。
pub async fn write_preamble<W: AsyncWrite + Unpin>(
    writer: &mut W,
    preamble: &Preamble,
) -> Result<()> {
    let bytes = encode_preamble(&preamble.host, preamble.port)?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tag_roundtrip() {
        let (mut a, mut b) = tokio::io::duplex(16);
        write_tag(&mut a, TAG_TCP).await.unwrap();
        assert_eq!(read_tag(&mut b).await.unwrap(), TAG_TCP);
    }

    #[tokio::test]
    async fn read_tag_rejects_unknown() {
        let (mut a, mut b) = tokio::io::duplex(16);
        a.write_all(&[0x07]).await.unwrap();
        assert!(read_tag(&mut b).await.is_err());
    }

    #[tokio::test]
    async fn 保留的_ip_标记读得出来但隧道不认() {
        let (mut a, mut b) = tokio::io::duplex(16);
        write_tag(&mut a, TAG_IP).await.unwrap();
        assert_eq!(read_tag(&mut b).await.unwrap(), TAG_IP);
    }

    // ── 隧道流首部 ──────────────────────────────────────────────────────────

    /// 首部编解码往返。
    #[tokio::test]
    async fn preamble_roundtrip() {
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        let bytes = encode_preamble("10.0.0.7", 8080).unwrap();
        assert_eq!(bytes[0], TAG_TCP, "首字节必须是流类型标记");
        // 格式：[0x01][u16 host_len 大端][host][u16 port 大端]
        assert_eq!(&bytes[1..3], &[0x00, 0x08], "host_len 是大端 u16");
        assert_eq!(&bytes[3..11], b"10.0.0.7");
        assert_eq!(&bytes[11..13], &[0x1f, 0x90], "端口是大端 u16");
        writer.write_all(&bytes).await.unwrap();

        let preamble = read_preamble(&mut reader).await.unwrap();
        assert_eq!(
            preamble,
            Preamble {
                host: "10.0.0.7".to_string(),
                port: 8080
            }
        );
    }

    /// 域名（多字节 UTF-8）也能往返。
    #[tokio::test]
    async fn preamble_roundtrip_with_a_domain() {
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        writer
            .write_all(&encode_preamble("例子.测试", 443).unwrap())
            .await
            .unwrap();
        let preamble = read_preamble(&mut reader).await.unwrap();
        assert_eq!(preamble.host, "例子.测试");
        assert_eq!(preamble.port, 443);
    }

    /// **控制通道的流标记**要能被认出来（主控端与被控端都靠它分流）。
    #[tokio::test]
    async fn 控制通道的流标记认得出来() {
        let (mut a, mut b) = tokio::io::duplex(16);
        write_tag(&mut a, TAG_DESKTOP_CONTROL).await.unwrap();
        assert_eq!(read_tag(&mut b).await.unwrap(), TAG_DESKTOP_CONTROL);
    }

    /// 类型标记不对 → 报错（调用方据此丢掉那条流）。
    #[tokio::test]
    async fn preamble_rejects_other_stream_types() {
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        writer.write_all(&[TAG_IP, 0x00, 0x00]).await.unwrap();
        let err = read_preamble(&mut reader).await.unwrap_err();
        assert!(
            err.to_string().contains("不是 TCP 隧道流"),
            "unexpected: {err}"
        );
    }

    /// 首部里的主机太长 → 报错。
    #[tokio::test]
    async fn preamble_rejects_an_oversized_host() {
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        // host_len = 0xFFFF，远超上限
        writer.write_all(&[TAG_TCP, 0xff, 0xff]).await.unwrap();
        let err = read_preamble(&mut reader).await.unwrap_err();
        assert!(err.to_string().contains("太长"), "unexpected: {err}");
    }

    /// 首部里的端口是 0 → 报错。
    #[tokio::test]
    async fn preamble_rejects_a_zero_port() {
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        let mut bytes = encode_preamble("10.0.0.7", 1).unwrap();
        let len = bytes.len();
        bytes[len - 2..].copy_from_slice(&0u16.to_be_bytes());
        writer.write_all(&bytes).await.unwrap();
        let err = read_preamble(&mut reader).await.unwrap_err();
        assert!(err.to_string().contains("端口"), "unexpected: {err}");
    }

    /// 首部被截断 → 报错（不能当成正常数据继续）。
    #[tokio::test]
    async fn preamble_rejects_truncated() {
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        writer.write_all(&[TAG_TCP, 0x00, 0x05]).await.unwrap();
        writer.shutdown().await.unwrap();
        let err = read_preamble(&mut reader).await.unwrap_err();
        assert!(err.to_string().contains("隧道流首部"), "unexpected: {err}");
    }

    /// 主机不是合法的 UTF-8 → 报错。
    #[tokio::test]
    async fn preamble_rejects_invalid_utf8() {
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        writer
            .write_all(&[TAG_TCP, 0x00, 0x02, 0xff, 0xfe, 0x00, 0x50])
            .await
            .unwrap();
        let err = read_preamble(&mut reader).await.unwrap_err();
        assert!(err.to_string().contains("UTF-8"), "unexpected: {err}");
    }

    /// 编码时：主机太长 / 端口为 0 → 报错。
    #[test]
    fn encode_rejects_bad_targets() {
        let long = "x".repeat(MAX_HOST_LEN + 1);
        let err = encode_preamble(&long, 80).unwrap_err();
        assert!(err.to_string().contains("太长"), "unexpected: {err}");
        let err = encode_preamble("10.0.0.7", 0).unwrap_err();
        assert!(err.to_string().contains("端口"), "unexpected: {err}");
        assert!(Preamble::new("10.0.0.7", 0).is_err());
        assert!(Preamble::new(long, 80).is_err());
    }

    /// 首部可以由 socket 地址建出来。
    #[test]
    fn preamble_from_addr() {
        let addr: SocketAddr = "127.0.0.1:19999".parse().unwrap();
        let preamble = Preamble::from_addr(addr).unwrap();
        assert_eq!(preamble.host, "127.0.0.1");
        assert_eq!(preamble.port, 19999);
        assert_eq!(preamble.target(), "127.0.0.1:19999");
    }
}
