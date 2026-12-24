//! 守护进程侧的串流远程桌面。
//!
//! 分成两半：
//!
//! * [`host`] —— **被控侧**：本机被看。桌面端（用户会话里的进程）登记自己，
//!   守护进程把对端开来的 `0x04` 流桥到它。
//! * [`viewer`] —— **主控侧**：本机看别台机器。守护进程代开流、收帧，
//!   帧经**帧通道**给到界面。
//!
//! ## 为什么守护进程不抓屏
//!
//! Windows 的守护进程跑成 Session 0 的服务（抓到黑屏），
//! Linux 的 systemd 单元进不了用户的图形会话，
//! macOS 的 LaunchDaemon 是 root 且 TCC 权限按用户会话授予 ——
//! **抓屏与注入只能在桌面端进程里做**。

pub mod host;
pub mod relaunch;
pub mod secure;
pub mod viewer;

pub use host::HostBridge;
pub use viewer::ViewerSessions;
