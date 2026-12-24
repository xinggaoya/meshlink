//! **安全桌面状态**的判定（纯函数，跨平台）。
//!
//! 「安全桌面」指 Windows 上那些**普通用户进程碰不到**的界面：
//!
//! * **锁屏画面**（LockApp）—— 跑在普通桌面（`Default`）上，**桌面端自己能抓能点**；
//! * **登录界面**（LogonUI 的 PIN / 密码框）—— 跑在 `Winlogon` 安全桌面上，
//!   要靠特权 helper；
//! * **UAC 提权同意框**（Consent）—— 同样在 `Winlogon` 桌面上。
//!
//! ## 为什么判定要放在 helper 里做
//!
//! 守护进程跑在 **Session 0**，`OpenInputDesktop` 拿到的是 **Session 0 自己的**
//! 输入桌面，看不到用户会话的 `Winlogon`。跨会话唯一可靠的信号是
//! **WTS 会话状态**（`WTSQuerySessionInformation(WTSSessionInfoEx).SessionFlags`）。
//! 而输入桌面名只能在**用户会话内**的进程（helper）里查 —— 所以判定在 helper 里做。
//!
//! ## 为什么单一信号不可靠
//!
//! 实测（2026-11-28）：普通用户进程在锁屏期间 `OpenInputDesktop` 拿到的仍是
//! `Default`，而 WTS 已经报 `WTS_SESSIONSTATE_LOCK`。**两个信号要合起来看**。

/// 安全桌面状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecureState {
    /// 正常桌面（用户已登录，桌面端自己能抓能注入）。
    Normal = 0,
    /// 锁屏画面（LockApp，在普通桌面上 —— 桌面端自己就能抓能点）。
    LockApp = 1,
    /// 登录界面（LogonUI，在 Winlogon 安全桌面上 —— 要靠 helper）。
    LogonUi = 2,
    /// UAC 提权同意框（Consent，也在 Winlogon 桌面上 —— 要靠 helper）。
    Consent = 3,
}

impl SecureState {
    /// 从字节还原（不认识的值返回 `None`）。
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(SecureState::Normal),
            1 => Some(SecureState::LockApp),
            2 => Some(SecureState::LogonUi),
            3 => Some(SecureState::Consent),
            _ => None,
        }
    }

    /// 编码成字节。
    pub fn to_u8(self) -> u8 {
        self as u8
    }
}

/// 判定当前是哪个安全桌面状态。
///
/// * `input_desktop` —— 当前**输入桌面**的名字（`Default` / `Winlogon` / …）；
///   `None` 表示**读不到**（`OpenInputDesktop` 被拒），此时返回 `None`（保持上一状态）。
/// * `wts_locked` —— WTS 报会话是否锁定（`None` 表示查不到）。
/// * `logonui_running` —— 该会话里有没有 `LogonUI.exe`。
/// * `consent_running` —— 该会话里有没有 `Consent.exe`。
///
/// 返回 `None` 表示**保持上一状态**（不要抖动）。
///
/// 判定顺序：
///
/// 1. 输入桌面是 `Winlogon` → 安全桌面（`Consent` 优先于 `LogonUI`：
///    UAC 弹窗时 LogonUI 也可能在跑）；
/// 2. 输入桌面是 `Default` + WTS 说锁了 → 锁屏画面；
/// 3. 输入桌面是 `Default` → 正常桌面；
/// 4. 其它桌面名（`Screen-saver` 之类）→ 保持上一状态。
pub fn classify(
    input_desktop: Option<&str>,
    wts_locked: Option<bool>,
    logonui_running: bool,
    consent_running: bool,
) -> Option<SecureState> {
    let desktop = input_desktop?;
    if desktop.eq_ignore_ascii_case("winlogon") {
        // UAC 同意框优先：它在 LogonUI 之前弹，两者都在 Winlogon 桌面上。
        return Some(if consent_running {
            SecureState::Consent
        } else {
            // 认不出是 LogonUI 还是 Consent 时，按 LogonUi 算 —— 两者对
            // 帧来源与输入去向的要求完全一样（都要 helper）。
            let _ = logonui_running;
            SecureState::LogonUi
        });
    }
    if desktop.eq_ignore_ascii_case("default") {
        return Some(match wts_locked {
            Some(true) => SecureState::LockApp,
            _ => SecureState::Normal,
        });
    }
    None
}

/// 管道帧类型（**与 QUIC 流上的帧编号独立** —— 两套协议不是一回事）。
///
/// 管道是**守护进程 ↔ 安全桌面 helper** 与**守护进程 ↔ 桌面端**之间的
/// 本机通道；QUIC 流是**主控端 ↔ 被控端**之间的远端通道。两者编号刻意分开，
/// 免得搞混（线上的 `SecureState` 是 0x09，管道里的是 0x11）。
pub mod pipe_frame {
    /// helper → 桌面端：一帧原始画面（BGRA）。
    pub const RAW_FRAME: u8 = 0x10;
    /// helper → 桌面端：安全桌面状态变了。
    pub const SECURE_STATE: u8 = 0x11;
    /// 桌面端 → helper：一个输入事件（**负载与 QUIC 流上的 Input 逐字节相同**）。
    pub const INPUT: u8 = 0x05;
    /// 桌面端 → helper：改抓屏尺寸。
    pub const SET_CAPTURE_SIZE: u8 = 0x12;
    /// 守护进程 → helper：退出。
    pub const STOP: u8 = 0x13;

    /// 管道帧长上限（**比 QUIC 流的 16 MiB 大**）。
    ///
    /// 4K 的 BGRA 一帧约 33 MB —— helper 是**按编码尺寸抓**的，
    /// 正常会话最多 4K×4K×4 = 33 MB，所以给 64 MiB。
    pub const MAX_FRAME: usize = 64 * 1024 * 1024;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 默认桌面且未锁屏是正常() {
        assert_eq!(
            classify(Some("Default"), Some(false), false, false),
            Some(SecureState::Normal)
        );
    }

    #[test]
    fn 默认桌面但已锁屏是锁屏画面() {
        assert_eq!(
            classify(Some("Default"), Some(true), false, false),
            Some(SecureState::LockApp)
        );
    }

    #[test]
    fn winlogon_桌面是登录界面() {
        assert_eq!(
            classify(Some("Winlogon"), Some(true), true, false),
            Some(SecureState::LogonUi)
        );
    }

    #[test]
    fn winlogon_加同意进程是_uac_同意框() {
        assert_eq!(
            classify(Some("Winlogon"), Some(true), false, true),
            Some(SecureState::Consent)
        );
    }

    #[test]
    fn 认不出是登录还是提权时按登录界面算() {
        // 两者对帧来源与输入去向的要求一样（都要 helper）。
        assert_eq!(
            classify(Some("Winlogon"), Some(true), false, false),
            Some(SecureState::LogonUi)
        );
    }

    #[test]
    fn 桌面名大小写不敏感() {
        assert_eq!(
            classify(Some("winlogon"), Some(true), true, false),
            Some(SecureState::LogonUi)
        );
        assert_eq!(
            classify(Some("DEFAULT"), Some(false), false, false),
            Some(SecureState::Normal)
        );
    }

    #[test]
    fn 拿不到输入桌面时保持上一状态() {
        assert_eq!(classify(None, Some(true), false, false), None);
    }

    #[test]
    fn 其它桌面名保持上一状态() {
        assert_eq!(
            classify(Some("Screen-saver"), Some(true), false, false),
            None
        );
    }

    #[test]
    fn 状态值与线上一致() {
        assert_eq!(SecureState::Normal.to_u8(), 0);
        assert_eq!(SecureState::LockApp.to_u8(), 1);
        assert_eq!(SecureState::LogonUi.to_u8(), 2);
        assert_eq!(SecureState::Consent.to_u8(), 3);
        assert_eq!(SecureState::from_u8(3), Some(SecureState::Consent));
        assert_eq!(SecureState::from_u8(9), None);
    }
}
