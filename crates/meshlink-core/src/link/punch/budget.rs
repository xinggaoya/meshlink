//! 共享预算：同一台设备上，池式打洞最多同时进行几轮。
//!
//! 多台设备同时上线时，每条链路各自开 128 条通道、各 128 pps：
//! 后到的链路开不满通道（socket、带宽都不够），成功率跟着下降。
//! 这里的做法是**每台设备一个名额池**：
//!
//! * 同时进行的池式轮次最多 [`MAX_ACTIVE_POOL_ROUNDS`] 轮；
//! * 拿不到名额的一侧在窗口内一直等，等到就开通道；
//! * 过了「最晚开始时刻」还没拿到就放弃（原因 `budget`）。
//!
//! **只有池一侧申请名额**：它才是开 128 条通道、发大头流量的那一侧；
//! 锚点只有一条通道。两端都申请的话，A 链路的拨号端占着一个名额等对端就绪，
//! 而对端在等 B 链路占着的名额，B 链路又反过来等 A——两边各拿一个名额互相等，
//! 直到窗口尽头。

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

/// 同时进行的池式轮次上限。
pub(crate) const MAX_ACTIVE_POOL_ROUNDS: usize = 2;

/// 每台设备一个名额池。
pub struct SharedBudget {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    /// 已经拿到名额的票据号。
    active: BTreeSet<u64>,
    /// 排队等名额的票据号。
    waiting: BTreeSet<u64>,
    /// 下一个票据号。
    next: u64,
}

impl SharedBudget {
    /// 新建一个名额池。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
        }
    }

    /// 申请一个名额（排进先来先得的队列）。
    pub fn acquire(self: &Arc<Self>) -> Lease {
        let mut inner = self.inner.lock().unwrap();
        let ticket = inner.next;
        inner.next += 1;
        inner.waiting.insert(ticket);
        Lease {
            shared: self.clone(),
            ticket,
            held: false,
        }
    }

    /// 已经拿到名额的个数。
    pub fn active(&self) -> usize {
        self.inner.lock().unwrap().active.len()
    }

    /// 排队等名额的个数。
    pub fn waiting(&self) -> usize {
        self.inner.lock().unwrap().waiting.len()
    }
}

impl Default for SharedBudget {
    fn default() -> Self {
        Self::new()
    }
}

/// 一个名额的申请单。
///
/// 析构即归还（升级任务被中止也不会漏名额）。
pub struct Lease {
    shared: Arc<SharedBudget>,
    /// 排队用的票据号（越小越靠前）。
    ticket: u64,
    /// 已经拿到名额没有。
    held: bool,
}

impl Lease {
    /// 轮到我了吗（拿到之后一直是 `true`）。
    pub fn poll(&mut self) -> bool {
        if self.held {
            return true;
        }
        let mut inner = self.shared.inner.lock().unwrap();
        if !inner.waiting.contains(&self.ticket) {
            // 不该发生：排队中的票据只会被自己取走
            return false;
        }
        if inner.active.len() >= MAX_ACTIVE_POOL_ROUNDS {
            return false;
        }
        // 先来先得：只有队首能拿
        if inner.waiting.iter().next().copied() != Some(self.ticket) {
            return false;
        }
        inner.waiting.remove(&self.ticket);
        inner.active.insert(self.ticket);
        self.held = true;
        true
    }

    /// 已经拿到名额没有。
    pub fn held(&self) -> bool {
        self.held
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut inner = self.shared.inner.lock().unwrap();
        inner.active.remove(&self.ticket);
        inner.waiting.remove(&self.ticket);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 最多两轮同时进行_先来先得() {
        let shared = Arc::new(SharedBudget::new());
        let (mut a, mut b, mut c) = (shared.acquire(), shared.acquire(), shared.acquire());
        assert!(a.poll() && b.poll());
        assert!(!c.poll(), "第三个要排队");
        assert_eq!((shared.active(), shared.waiting()), (2, 1));
        drop(a);
        assert!(c.poll(), "空出名额就轮到它");
        assert!(c.poll(), "拿到之后一直是拿到");
        assert_eq!(shared.active(), 2);
    }

    #[test]
    fn 句柄销毁就归还() {
        let shared = Arc::new(SharedBudget::new());
        let mut a = shared.acquire();
        assert!(a.poll());
        drop(a);
        assert_eq!((shared.active(), shared.waiting()), (0, 0));
        let (mut x, mut y, mut z) = (shared.acquire(), shared.acquire(), shared.acquire());
        assert!(x.poll() && y.poll() && !z.poll());
        drop(z); // 排队中的句柄没了
        assert_eq!(shared.waiting(), 0);
    }
}
