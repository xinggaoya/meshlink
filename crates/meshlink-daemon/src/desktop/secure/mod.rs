//! **安全桌面 helper** 的拉起与通道（被控侧）。
//!
//! ## 为什么要 helper
//!
//! Windows 的锁屏有两个阶段：
//!
//! * **锁屏画面**（LockApp）跑在普通桌面（`Default`）上 —— 桌面端（用户进程）
//!   自己就能抓能点，**不需要** helper；
//! * **登录界面**（LogonUI 的 PIN / 密码框）与 **UAC 同意框**跑在 `Winlogon`
//!   安全桌面上 —— 普通进程碰不到（`OpenInputDesktop` 会被拒、`SendInput`
//!   注入不进去）。
//!
//! 所以 helper 是个**特权子进程**：守护进程（SYSTEM，Session 0）用自己的 token
//! 复制一份、改成目标会话，在 `winsta0\\Winlogon` 桌面上起它。
//!
//! ## 分工
//!
//! | 谁 | 做什么 |
//! | --- | --- |
//! | 守护进程 | 拉 helper、做命名管道 server、把管道字节**原样**桥给桌面端 |
//! | helper | 探测输入桌面、抓 Winlogon 桌面、注入按键 |
//! | 桌面端 | **编码**（硬编/软编）、决定帧来源与输入路由 |
//!
//! **守护进程不解帧** —— 它只搬字节（一期的不变式继续成立）。

use std::fmt;

#[cfg(windows)]
pub mod helper;
#[cfg(windows)]
pub mod inject;
#[cfg(windows)]
pub mod pipe;
#[cfg(windows)]
pub mod probe;
#[cfg(windows)]
pub mod windows_impl;

/// helper 的启动参数（守护进程 → helper）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecureHelperSpec {
    /// helper 用的可执行文件路径（**必须是守护进程自己**，
    /// 它装在 `Program Files` 这样的受保护路径下 —— SYSTEM 绝不能加载
    /// 用户可改写的代码）。
    pub exe_path: String,
    /// 命名管道名（helper 连它）。
    pub pipe_name: String,
    /// 一次性挑战码（helper 连上后回显，证明对面确实是拉起它的守护进程）。
    pub challenge: String,
    /// 目标会话 ID（helper 要跑在这个会话里）。
    pub session_id: u32,
}

impl fmt::Display for SecureHelperSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "exe={} pipe={} session={}",
            self.exe_path, self.pipe_name, self.session_id
        )
    }
}

/// 命名管道名（纯函数）。
///
/// 格式：`\\.\pipe\meshlink-secure-desktop-<会话>-<随机后缀>`。
///
/// **随机后缀只防「猜名字」**，真正的边界是管道的 ACL
/// （只有 SYSTEM 与管理员能连）。
pub fn pipe_name_for(session_id: u32, nonce: &str) -> String {
    format!(r"\\.\pipe\meshlink-secure-desktop-{session_id}-{nonce}")
}

/// helper 的命令行（纯函数）。
///
/// 格式：`"<exe>" secure-desktop-helper --pipe "<管道名>" --challenge <码> --session <id>`
///
/// **注意**：命令行对同会话的其它进程可读（`NtQueryInformationProcess` → PEB），
/// 所以挑战码只能证明身份、不能当密钥。
pub fn helper_command_line(spec: &SecureHelperSpec) -> String {
    format!(
        r#""{}" secure-desktop-helper --pipe "{}" --challenge {} --session {}"#,
        spec.exe_path, spec.pipe_name, spec.challenge, spec.session_id
    )
}

/// 管道帧类型（转发自 core —— 两端要一致）。
pub use meshlink_core::desktop::secure::pipe_frame;

/// **跑安全桌面 helper**（守护进程以 SYSTEM 身份起它）。
///
/// helper 是纯同步的 —— 只有一个阻塞线程 + Win32 管道。
#[cfg(windows)]
pub use helper::run_helper;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 管道名带会话与随机后缀() {
        let name = pipe_name_for(1, "abcd");
        assert!(name.starts_with(r"\\.\pipe\meshlink-secure-desktop-1-"));
        assert!(name.ends_with("abcd"));
    }

    #[test]
    fn 不同会话的管道名不同() {
        assert_ne!(pipe_name_for(1, "abcd"), pipe_name_for(2, "abcd"));
    }

    #[test]
    fn helper_命令行带上管道名与挑战码() {
        let spec = SecureHelperSpec {
            exe_path: r"C:\Program Files\meshlink\meshlinkd.exe".into(),
            pipe_name: pipe_name_for(1, "abcd"),
            challenge: "deadbeef".into(),
            session_id: 1,
        };
        let cmd = helper_command_line(&spec);
        assert!(cmd.contains("--pipe"), "{cmd}");
        assert!(cmd.contains("meshlink-secure-desktop-1-abcd"), "{cmd}");
        assert!(cmd.contains("--challenge"), "{cmd}");
        assert!(cmd.contains("deadbeef"), "{cmd}");
        assert!(cmd.contains("--session 1"), "{cmd}");
    }

    #[test]
    fn 管道帧号与_quic_流独立() {
        use meshlink_core::desktop::frame::FrameType;
        // 线上的 SecureState 是 0x09，管道里的是 0x11 —— 桌面端做翻译。
        assert_eq!(pipe_frame::SECURE_STATE, 0x11);
        assert_ne!(
            pipe_frame::SECURE_STATE,
            FrameType::SecureState as u8,
            "管道与线上是两套协议，编号不能撞"
        );
    }

    #[test]
    fn 管道帧上限比_quic_流大() {
        // 4K 的 BGRA 一帧（33 MB）要能过。
        const _: () = assert!(pipe_frame::MAX_FRAME > meshlink_core::desktop::frame::MAX_FRAME);
        const _: () = assert!(pipe_frame::MAX_FRAME >= 3840 * 2160 * 4);
    }
}
