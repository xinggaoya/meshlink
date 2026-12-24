//! 串流远程桌面的**协议与算法**（纯逻辑，无平台代码）。
//!
//! 分工：
//!
//! * [`frame`] —— 帧的编解码（两端各一份，必须逐字节一致）。
//! * [`keys`] —— 跨平台语义键码表与各平台翻译。
//! * [`control`] —— 接收端反馈 → 编码参数决策。
//! * [`negotiate`] —— Hello / HelloAck 的参数合并。
//! * [`trust`] —— 「谁可以控我」的判定。
//!
//! **这里没有平台代码也没有网络代码**：全是纯函数，
//! 所以 Windows CI 上就能测出三个平台的行为。

pub mod control;
pub mod frame;
pub mod keys;
pub mod negotiate;
pub mod secure;
pub mod trust;
