//! **测速**：量一条链路到底有多快。
//!
//! 做法：在这条链路的 QUIC 连接上开一条**测速流**
//! （流类型 [`crate::stream::TAG_PROBE`]），往里写 N 字节，
//! 对端收完（**不连任何目标**，就是收字节）回一个 8 字节的字节数，
//! 发送端据此算出「写完 → 收到回执」这段时间里的吞吐。
//!
//! **为什么不用 TCP 隧道去测**：那样量到的是「本机到对端某个服务」的
//! 速度（还混着对端那个服务的性能）；测速流量的是**链路本身**。
//!
//! **为什么是单向**：回执只有 8 字节，所以量到的是「单向吞吐 + 一个 RTT」，
//! 正好是「这条链路能跑多快」的有意义数字（往返吞吐要除以二）。
//!
//! 协议（两端各有一份，必须一致）：
//!
//! ```text
//! 发送端 → 对端   [0x03][N 字节载荷]
//! 对端   → 发送端 [8 字节：收到的字节数（u64，大端）]
//! ```

use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use crate::stream::{write_tag, TAG_PROBE};

/// 回执的长度（8 字节：收到的字节数）。
const REPLY_LEN: usize = 8;

/// 测速的默认字节数（8 MiB）。
///
/// **为什么不是更大**：测速占的是**真实的链路带宽**，
/// 跑太久会拖慢正常的业务流量；8 MiB 在百兆链路上约 0.7 秒、
/// 在千兆链路上不到 0.1 秒，够看出差别又不碍事。
pub const DEFAULT_BYTES: u64 = 8 * 1024 * 1024;

/// 测速结果。
#[derive(Debug, Clone, Copy)]
pub struct ProbeResult {
    /// 实际发出的字节数。
    pub bytes: u64,
    /// 从开始写到收到回执，一共花了多久。
    pub elapsed: Duration,
}

impl ProbeResult {
    /// 吞吐（Mbps，十进制 megabit per second）。
    pub fn mbps(&self) -> f64 {
        let secs = self.elapsed.as_secs_f64();
        if secs <= 0.0 {
            return 0.0;
        }
        (self.bytes as f64 * 8.0) / secs / 1_000_000.0
    }
}

/// 跑一次测速（发送端那一半）。
///
/// `bytes` 是要发多少字节（`0` 用 [`DEFAULT_BYTES`]）。
pub async fn run(conn: &quinn::Connection, bytes: u64) -> Result<ProbeResult> {
    let bytes = if bytes == 0 { DEFAULT_BYTES } else { bytes };
    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|err| Error::Other(format!("开测速流失败：{err}")))?;
    write_tag(&mut send, TAG_PROBE)
        .await
        .map_err(|err| Error::Other(format!("写测速流标记失败：{err}")))?;

    let start = Instant::now();
    // 分块写：一块 64 KiB（写太大一次 `write_all` 会等到对端的流控窗口）。
    let chunk = vec![0x5au8; 64 * 1024];
    let mut left = bytes;
    while left > 0 {
        let n = left.min(chunk.len() as u64) as usize;
        send.write_all(&chunk[..n])
            .await
            .map_err(|err| Error::Other(format!("写测速数据失败：{err}")))?;
        left -= n as u64;
    }
    // 收尾：告诉对端「发完了」。
    send.finish()
        .map_err(|err| Error::Other(format!("结束测速流失败：{err}")))?;

    // 等回执（8 字节：对方收到的字节数）。
    let mut reply = [0u8; REPLY_LEN];
    recv.read_exact(&mut reply)
        .await
        .map_err(|err| Error::Other(format!("读测速回执失败：{err}")))?;
    let elapsed = start.elapsed();
    let got = u64::from_be_bytes(reply);
    if got != bytes {
        return Err(Error::Other(format!(
            "对端说收到了 {got} 字节，我们发的是 {bytes} 字节（对不上）"
        )));
    }
    Ok(ProbeResult { bytes, elapsed })
}

/// 对端那一半：把收到的字节数回回去。
///
/// **只收字节，不连任何目标** —— 所以这条流不经过本机的入站隧道策略
/// （那套策略管的是「对端能借本机连哪些地址」）。
pub async fn serve(mut recv: quinn::RecvStream, mut send: quinn::SendStream) -> Result<u64> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = recv
            .read(&mut buf)
            .await
            .map_err(|err| Error::Other(format!("读测速数据失败：{err}")))?;
        // 读到 0 = 对端收尾了（流结束）。
        let n = match n {
            Some(n) => n,
            None => break,
        };
        if n == 0 {
            break;
        }
        total += n as u64;
    }
    send.write_all(&total.to_be_bytes())
        .await
        .map_err(|err| Error::Other(format!("写测速回执失败：{err}")))?;
    send.finish()
        .map_err(|err| Error::Other(format!("结束测速流失败：{err}")))?;
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 吞吐换算：8 MiB 在 1 秒内 = 67.1 Mbps。
    #[test]
    fn 吞吐换算成_mbps() {
        let result = ProbeResult {
            bytes: 8 * 1024 * 1024,
            elapsed: Duration::from_secs(1),
        };
        assert!(
            (result.mbps() - 67.108_864).abs() < 0.001,
            "{}",
            result.mbps()
        );
    }

    /// 时间是 0 时不能除出无穷大。
    #[test]
    fn 时间为零_按零算() {
        let result = ProbeResult {
            bytes: 1024,
            elapsed: Duration::ZERO,
        };
        assert_eq!(result.mbps(), 0.0);
    }
}
