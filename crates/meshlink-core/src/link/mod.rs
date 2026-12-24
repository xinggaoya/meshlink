//! 链路层：两个节点之间的一条连接，以及它怎么从「经中继」变成「直连」。
//!
//! ```text
//! manager   多链路管理：一个板 + 一个端点，每个对端一条 Link
//!   ├ board    多通道交换板：让同一条 QUIC 连接换路走
//!   ├ control  升级控制流的消息（协商、路径验证）
//!   ├ nat      NAT 分析：映射行为、端口模式、端口预测
//!   ├ punch/   打洞：negotiate（协商）/ schedule（调度）/ targets（目标）
//!   │          ports（端口）/ budget（共享预算）
//!   ├ probe    探测报文（HMAC 签名）
//!   ├ v6       IPv6 先行探测的状态机
//!   ├ sampler  STUN 采样：测本机 NAT 的映射行为（解析域名、启动连发）
//!   └ upgrade  单条链路的后台升级（打洞 → 切换 → 验证）
//! ```

pub mod board;
pub mod control;
pub mod manager;
pub mod nat;
pub mod probe;
pub mod punch;
pub mod sampler;
pub(crate) mod upgrade;
pub(crate) mod v6;

pub use board::Switchboard;
pub use manager::{
    CtrlStats, Link, LinkInfo, LinkState, Manager, ManagerConfig, Member, PathKind, PathState,
    PathVia, V6Override, DEFAULT_BIND_V6,
};
