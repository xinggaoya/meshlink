//! meshlink 服务端：会合 + 节点目录 + 虚拟 IP + 中继端口组 + 账号。
//!
//! 分层：
//!
//! * [`proto`]：会合报文 **v4** 的编解码。服务端自带一份实现，**不依赖** `meshlink-core`：
//!   客户端与服务端是协议的两端，物理分开更不容易互相改坏；
//!   代价是两边各有一份实现，要靠真机联调保证逐字节一致。
//! * [`account`]：账号存储（账号 → 设备 → 凭据；会话侧靠它校验设备）。
//! * [`api`]：账号 API（TLS；注册/登录/设备列表）。
//! * [`tls`]：账号 API 用的自签证书（持久化到 `--data-dir/tls/`）。
//! * [`vip`]：虚拟 IP 表（`设备 id → IP`，**全局唯一**，持久化到 `--data-dir`）。
//! * [`coloring`]：圆桌法（factorization coloring）边着色 —— 中继端口组的分配依据。
//! * [`rendezvous`]：节点目录（房间 → 成员表）与中继端口的粘性分配。
//! * [`relay`]：UDP 中继转发。
//! * [`server`]：把上面这些装配成一个能跑的服务器（`main.rs` 与 [`test_support`] 都走这条路径）。
//!
//! 报文形状（v5）：
//!
//! ```text
//! peer → server   /R5 <房间> <id> <别名b64> <候选> <标志> <证明b64>
//! peer → server   /U5 <房间> <id> <证明b64>
//! server → peer   /C <随机数b64>
//! server → peer   /Y <公网映射> <虚拟IP|-> <其它端口…>
//! server → peer   /P <id> <虚拟IP|-> <公网映射|-> <候选> <标志> <中继端口|-> <别名b64>
//! peer ↔ relay    /L <键> <d|l>   relay → peer /LK
//! ```
//!
//! 字段用空格分隔，缺省用 `-`；别名是 UTF-8 → base64url（无填充），
//! 放在 `/P` 的**最后一个**字段（`/R5` 里别名是第四个、证明是最后一个），
//! 这样中文别名和带空格的别名都不会顶掉后面的字段。
//!
//! **v5 的关键变化：设备凭据不再上网**。注册 / 注销报文里带的是**证明**
//! （`HMAC(凭据, 随机数 | 房间 | id)` 的 hex），服务端先发一个随机数（`/C`），
//! 客户端拿它算证明 —— 凭据本身永远不离开客户端
//! （以前每 500 ms 明文传一次，嗅探到就能冒名进网）。
//!
//! **旧版（`/R3`、`/R4`）一律丢弃**：旧客户端与服务端不互通（规格 §4）。

pub mod account;
pub mod api;
pub mod coloring;
pub mod proto;
pub mod relay;
pub mod rendezvous;
pub mod server;
pub mod test_support;
pub mod tls;
pub mod vip;

pub use proto::PeerFlags;
pub use rendezvous::{AccountSource, Authorize, Directory, MemberInfo, Outgoing, Rejected};
pub use server::{Config, Server, SharedAccounts};
pub use vip::{parse_cidr, Cidr, VipTable};
