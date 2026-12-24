//! 其它平台的桩实现。
//!
//! **行为降级，不崩溃**（AGENTS.md 的要求）：只有 Windows / Linux / macOS
//! 实现了服务托管（SCM / systemd / LaunchDaemon），其它平台（BSD 等）
//! 的这些动作只报一句「不支持」。
//!
//! Linux 走 **systemd 单元**（`packaging/linux/meshlinkd.service`），
//! macOS 走 **LaunchDaemon**（`packaging/macos/cn.meshlink.daemon.plist`）——
//! 跟 Windows 服务是三套等价的东西。

use std::path::Path;

use super::ServiceState;
use crate::error::{Error, Result};

/// 装服务：不支持。
pub(super) fn install(_exe: &Path, _forward_lan_listen: bool, _copy: bool) -> Result<()> {
    Err(Error::Other(
        "这个平台不支持服务托管（只实现了 Windows / Linux / macOS）".to_string(),
    ))
}

/// 停服务 + 删服务：不支持。
pub(super) fn uninstall() -> Result<()> {
    Err(Error::Other(
        "这个平台不支持服务托管（只实现了 Windows / Linux / macOS）".to_string(),
    ))
}

/// 启动服务：不支持。
pub(super) fn start() -> Result<()> {
    Err(Error::Other(
        "这个平台不支持服务托管（只实现了 Windows / Linux / macOS）".to_string(),
    ))
}

/// 停服务：不支持。
pub(super) fn stop() -> Result<()> {
    Err(Error::Other(
        "这个平台不支持服务托管（只实现了 Windows / Linux / macOS）".to_string(),
    ))
}

/// 当前服务有没有开着「允许对外监听」：这个平台没有服务 → 否。
pub(super) fn current_forward_lan_listen() -> bool {
    false
}

/// 服务状态：这个平台上没有这个概念 → 「未安装」。
pub(super) fn status() -> Result<ServiceState> {
    Ok(ServiceState::NotInstalled)
}

/// 服务入口：不支持。
pub(super) fn run_as_service(_forward_lan_listen: bool) -> Result<()> {
    Err(Error::Other(
        "这个平台不支持服务托管（只实现了 Windows / Linux / macOS）".to_string(),
    ))
}
