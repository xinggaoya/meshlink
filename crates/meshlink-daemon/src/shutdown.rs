//! 进程级「请退出」信号。
//!
//! **为什么需要它**：Windows 服务被 SCM 停掉时，通知走的是**服务控制回调**，
//! 不是操作系统信号 —— `ctrl_c` 收不到，`SIGTERM` 也没有。
//! 以前只能在那个回调里直接 `process::exit(0)`：进程瞬间消失，
//! 守护进程**不收摊** —— 不向会合服务器发注销、不删主机路由、不关虚拟网卡，
//! 残留的路由要等下次启动才回收。
//!
//! 现在改成「回调只**请求**退出，真正收摊的是守护进程本体」：
//! 本体走 [`crate::app::App::shutdown`] 的正常流程（停链路层 → 删路由 → 关网卡），
//! 然后才把状态报给 SCM（报「已停止」，而不是「意外停止」）。
//!
//! 顺便也解决了 Linux / macOS 上 `systemctl stop` 之外的退出路径
//! （比如桌面端要停守护进程）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use tokio::sync::watch;

/// 请求退出的信号通道（`(发送端, 接收端)`）。
static CHANNEL: OnceLock<(watch::Sender<bool>, watch::Receiver<bool>)> = OnceLock::new();

/// 收摊是否已完成。
static COMPLETED: AtomicBool = AtomicBool::new(false);

fn channel() -> &'static (watch::Sender<bool>, watch::Receiver<bool>) {
    CHANNEL.get_or_init(|| watch::channel(false))
}

/// 请求退出（幂等，可以调多次）。
pub fn request_shutdown() {
    let (tx, _) = channel();
    // 没有接收端时 `send` 返回 `Err`（值本身还是带过去了），忽略即可。
    let _ = tx.send(true);
}

/// 是否已经有人请求过退出。
pub fn shutdown_requested() -> bool {
    let (_, rx) = channel();
    *rx.borrow()
}

/// 等到有人请求退出。
///
/// **不会漏掉已经发出的请求**：`watch` 的值是保留的 ——
/// 请求先到、等待后开始，也能立刻返回（`borrow_and_update` 读到 `true`）。
/// 每个等待者拿的是自己的接收端副本（`clone`），
/// 所以多个等待者不会互相抢掉通知。
pub async fn wait_for_shutdown() {
    let (_, rx) = channel();
    let mut rx = rx.clone();
    if *rx.borrow_and_update() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow_and_update() {
            return;
        }
    }
}

/// 收摊完成（守护进程本体把清理跑完了）。
///
/// 服务那边的看门狗靠它判断「可以放心退出」还是「收摊卡住了，强制退」。
pub fn mark_shutdown_completed() {
    COMPLETED.store(true, Ordering::SeqCst);
}

/// 收摊是否已完成。
pub fn shutdown_completed() -> bool {
    COMPLETED.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 请求之后，等待者立刻返回（**不会漏掉已经发出的请求**）。
    #[tokio::test]
    async fn 请求之后等待立刻返回() {
        request_shutdown();
        assert!(shutdown_requested());
        // 超时兜底：万一实现坏了，测试不会永远挂着。
        tokio::time::timeout(std::time::Duration::from_secs(2), wait_for_shutdown())
            .await
            .expect("等待退出请求超时");
    }

    /// 收摊完成的标记能读回来。
    ///
    /// **不查初始值**：这个标记是进程级全局的，别的用例可能已经置过。
    #[test]
    fn 收摊完成的标记能读回来() {
        mark_shutdown_completed();
        assert!(shutdown_completed());
    }
}
