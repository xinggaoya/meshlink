//! 虚拟网卡的抽象：读一个 IP 包 / 写一个 IP 包。
//!
//! 这一层只管「把一个完整的 IP 包搬来搬去」，不管这个包往哪儿走
//! （转发、路由、收发循环是 [`crate::mesh`] 的事）。
//!
//! * [`PacketIo`]：设备那一侧的接口。真 TUN（tun-rs）以后实现它，
//!   现在只有测试用的 [`MemoryIo`]。
//! * [`MemoryIo`] + [`MemoryTap`]：一对内存「网线」。
//!   [`MemoryIo`] 是**节点**那一侧（实现 [`PacketIo`]），
//!   [`MemoryTap`] 是**测试**手里那一头（往里塞包、从里取包）。
//!
//! ## 缓冲与背压
//!
//! 两个方向各有 [`CAPACITY`]（256）条的缓冲。
//! **写满了会等**（背压），不会丢包 —— 队列满说明对端消费不过来，
//! 让写方等着才是对的（真 TUN 的内核队列满了也是这么处理的）。
//!
//! ## 关闭
//!
//! 通道关闭之后：
//!
//! * 设备侧 [`PacketIo::recv`] 返回 `UnexpectedEof`（网卡没了）；
//! * 设备侧 [`PacketIo::send`] 返回 `BrokenPipe`（网线另一头没了）。

use std::io;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::mpsc;

/// 每个方向的缓冲容量（条）。
pub const CAPACITY: usize = 256;

/// IP 包的读写接口。
///
/// 收发的是**完整的 IP 包**（含 IPv4 头），不是字节流：
/// 一次 [`PacketIo::recv`] 恰好一个包，一次 [`PacketIo::send`] 恰好一个包。
#[async_trait]
pub trait PacketIo: Send + Sync {
    /// 读出一个 IP 包，写进 `buf`，返回包长。
    ///
    /// 包长超过 `buf` 容量时返回 `InvalidInput`，**这个包会被丢掉**
    /// （缓冲区太小是调用方的错，重试也没有意义）。
    ///
    /// 设备没了（通道关闭）时返回 `UnexpectedEof`。
    async fn recv(&self, buf: &mut [u8]) -> io::Result<usize>;

    /// 写出一个 IP 包。
    ///
    /// 对端没了（通道关闭）时返回 `BrokenPipe`；
    /// 对端只是慢（缓冲满了）时会等，不丢包。
    async fn send(&self, pkt: &[u8]) -> io::Result<()>;
}

/// 内存实现的虚拟网卡：**节点**那一侧。
///
/// 收包来自 [`MemoryTap`]，发包也发给 [`MemoryTap`]。
pub struct MemoryIo {
    /// 测试注入进来的包（网线 → 设备）。
    inbound: tokio::sync::Mutex<mpsc::Receiver<Vec<u8>>>,
    /// 设备发出去的包（设备 → 网线）。
    outbound: mpsc::Sender<Vec<u8>>,
}

/// 内存实现的「网线」另一头：**测试**那一侧。
///
/// [`MemoryTap::send`] 往设备注入包，
/// [`MemoryTap::recv`] / [`MemoryTap::try_recv`] 取设备发出来的包。
pub struct MemoryTap {
    /// 设备发出去的包（设备 → 网线）。
    outbound: tokio::sync::Mutex<mpsc::Receiver<Vec<u8>>>,
    /// 注入给设备的包（网线 → 设备）。
    inbound: mpsc::Sender<Vec<u8>>,
}

impl MemoryIo {
    /// 造一对「网线」：返回 `(设备那一侧, 测试那一侧)`。
    ///
    /// 设备那一侧是 [`Arc`]：泵（收发循环）和别的持有者可以共用它。
    pub fn new() -> (Arc<MemoryIo>, MemoryTap) {
        let (inbound_tx, inbound_rx) = mpsc::channel(CAPACITY);
        let (outbound_tx, outbound_rx) = mpsc::channel(CAPACITY);
        let io = MemoryIo {
            inbound: tokio::sync::Mutex::new(inbound_rx),
            outbound: outbound_tx,
        };
        let tap = MemoryTap {
            outbound: tokio::sync::Mutex::new(outbound_rx),
            inbound: inbound_tx,
        };
        (Arc::new(io), tap)
    }
}

#[async_trait]
impl PacketIo for MemoryIo {
    async fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        let mut rx = self.inbound.lock().await;
        let pkt = rx.recv().await.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "虚拟网卡已关闭（网线那头没了）",
            )
        })?;
        if pkt.len() > buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "缓冲区太小：包长 {} 字节，缓冲区 {} 字节（这个包被丢掉）",
                    pkt.len(),
                    buf.len()
                ),
            ));
        }
        buf[..pkt.len()].copy_from_slice(&pkt);
        Ok(pkt.len())
    }

    async fn send(&self, pkt: &[u8]) -> io::Result<()> {
        self.outbound
            .send(pkt.to_vec())
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "网线另一头没了（tap 已丢弃）"))
    }
}

impl MemoryTap {
    /// 注入一个包给设备。
    ///
    /// 设备那一侧的缓冲满了就等（背压）。
    /// 设备已经没了的话这个包会被丢掉（没有返回值可报）。
    pub async fn send(&self, pkt: Vec<u8>) {
        let _ = self.inbound.send(pkt).await;
    }

    /// 取设备发出来的一个包。
    ///
    /// 设备没了（通道关闭）时返回空 `Vec` —— IP 包不可能是空的，
    /// 所以空 vec 就是「链路断了」的信号。
    pub async fn recv(&self) -> Vec<u8> {
        let mut rx = self.outbound.lock().await;
        rx.recv().await.unwrap_or_default()
    }

    /// 不等地取一个包。
    ///
    /// 队列是空的（或者设备没了）时返回 `None`。
    /// 注意：另一个任务正在 [`MemoryTap::recv`] 时这里会拿不到锁，
    /// 也返回 `None`（这种情况说明有人在等包，不急）。
    pub fn try_recv(&self) -> Option<Vec<u8>> {
        let mut rx = self.outbound.try_lock().ok()?;
        rx.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn memory_io_roundtrip() {
        let (io, tap) = MemoryIo::new();
        tap.send(vec![1, 2, 3]).await;
        let mut buf = [0u8; 1500];
        let n = io.recv(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], &[1, 2, 3]);
        io.send(&[9]).await.unwrap();
        assert_eq!(tap.recv().await, vec![9]);
    }

    #[tokio::test]
    async fn memory_io_recv_rejects_short_buffer() {
        let (io, tap) = MemoryIo::new();
        tap.send(vec![1, 2, 3]).await;
        let mut buf = [0u8; 2];
        let err = io.recv(&mut buf).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn memory_io_recv_after_tap_dropped_reports_eof() {
        let (io, tap) = MemoryIo::new();
        drop(tap);
        let mut buf = [0u8; 16];
        let err = io.recv(&mut buf).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[tokio::test]
    async fn memory_io_send_after_tap_dropped_reports_broken_pipe() {
        let (io, tap) = MemoryIo::new();
        drop(tap);
        let err = io.send(&[1]).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    #[tokio::test]
    async fn memory_tap_try_recv_is_none_when_empty() {
        let (_io, tap) = MemoryIo::new();
        assert_eq!(tap.try_recv(), None);
    }

    #[tokio::test]
    async fn memory_io_send_blocks_when_tap_buffer_is_full() {
        let (io, tap) = MemoryIo::new();
        let io2 = io.clone();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            for _ in 0..=CAPACITY {
                io2.send(&[0]).await.unwrap();
            }
            let _ = tx.send(());
        });
        // 缓冲只装 CAPACITY 条，第 CAPACITY+1 条必须等 tap 取走才能发出去
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut rx)
                .await
                .is_err(),
            "缓冲满了应该阻塞，而不是丢包"
        );
        for _ in 0..=CAPACITY {
            tap.recv().await;
        }
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .expect("排空缓冲后应当发完")
            .unwrap();
    }

    #[tokio::test]
    async fn memory_tap_recv_returns_empty_when_device_is_gone() {
        let (io, tap) = MemoryIo::new();
        drop(io);
        assert_eq!(tap.recv().await, Vec::<u8>::new());
    }
}

#[cfg(feature = "tun")]
pub mod tun_io;
