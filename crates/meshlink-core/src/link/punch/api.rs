//! 打洞状态机对外的接口类型。
//!
//! * [`Step`]：状态机要求外层做的事（发消息 / 发探测 / 开通道 / 关通道）；
//! * [`Event`]：状态机通知外层的事（打通了 / 结束了）；
//! * [`Stats`]：一次打洞的收发统计（给日志用）。

use std::net::SocketAddr;

use super::control::Msg;
use super::probe;

/// 状态机要求外层做的事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// 往升级控制流上发一条消息。
    Send(Msg),
    /// 从 `lane` 号通道往 `to` 发一个探测报文。
    SendProbe {
        lane: usize,
        to: SocketAddr,
        packet: probe::Probe,
    },
    /// 开 `count` 条备用通道，开好了用 [`super::Punch::lanes_opened`] 告诉它。
    OpenLanes(usize),
    /// 这次打洞结束了，关掉不再需要的备用通道。
    CloseLanes,
}

/// 状态机通知外层的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// 发现一条双向可达的直连：从 `lane` 号通道可以打通对端的 `peer`。
    Punched { lane: usize, peer: SocketAddr },
    /// 这次打洞结束了。
    Finished { reason: String },
}

/// 一次打洞的收发统计（给日志用：一眼看出包到了哪一步）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// 发出去了多少个探测包。
    pub probes_sent: u64,
    /// 收到了多少个对端的探测包。
    pub probes_rx: u64,
    /// 收到了多少个对端的回应（命中）。
    pub acks_rx: u64,
    /// 打通了多少条直连。
    pub hits: usize,
    /// 打了第几轮（从 1 数起）。
    pub rounds: u8,
    /// 本端参与打洞的通道数。
    pub lanes: usize,
}

impl Stats {
    /// 统计的一句话描述。
    pub fn summary(&self) -> String {
        format!(
            "发出探测 {}，收到对端探测 {}，收到回应 {}；直连 {} 条；{} 轮；通道 {} 条",
            self.probes_sent, self.probes_rx, self.acks_rx, self.hits, self.rounds, self.lanes
        )
    }
}
