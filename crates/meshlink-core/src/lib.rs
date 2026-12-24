//! `meshlink-core`：P2P 直连组网的公共库。
//!
//! 分层（自下而上）：
//!
//! ```text
//!   tunnel     TCP ↔ QUIC 流 的端口转发（远程桌面走这一层）
//!   link       链路层：会合 → 建连 → 后台把路径从「中继」换成「直连」
//!     manager    节点编排：会合 → 建连 → 每 peer 一条 Link
//!     punch      打洞状态机（普通打洞 + 池式打洞）
//!     control    升级控制流的消息
//!     probe      探测报文（HMAC 签名）
//!     board      多通道交换板：让同一条 QUIC 连接换路走
//!     sampler    STUN 采样：测本机 NAT 的映射行为
//!   quic       QUIC 端点（跑在交换板上）+ 房间密钥认证
//!   stream     应用流的类型标记（首字节：TCP 隧道 / IP 包）
//!   candidate  候选地址收集（本机网卡地址）
//!   proto      会合 / 打洞 / 中继报文格式
//!   stun       STUN Binding 与 NAT 映射分类
//!   auth       房间密钥派生、房间号、握手认证
//! ```
//!
//! 关键约束：**QUIC 连接建立后不重建**。路径从中继换成直连时，
//! 由 [`link::board`] 在底层改写收发地址，QUIC 本身毫不知情。

pub mod auth;
pub mod candidate;
pub mod cli;
pub mod desktop;
pub mod dns;
pub mod dnsconf;
pub mod error;
pub mod firewall;
pub mod link;
pub mod mesh;
pub mod probe;
pub mod proto;
pub mod quic;
pub mod stream;
pub mod stun;
pub mod tun;
pub mod tunnel;
pub mod updater;

// ---- 并行开发中的新模块（每个执行者只加自己那一行）----
pub mod api;
pub mod router;

pub use error::{Error, Result};
