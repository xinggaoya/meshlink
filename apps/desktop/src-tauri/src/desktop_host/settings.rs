//! **桌面端本地设置**（被控端的开关）。
//!
//! 存在 `<数据目录>/desktop-settings.json` ——
//! 只有用户在界面上显式打开的开关才会写进去。
//!
//! **显示模式切换默认关闭**：它会改被控端本机用户的显示设置，
//! 必须由用户自己打开，不能默认生效。

use meshlink_core::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 设置文件的内容。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    /// 允许主控端改被控端的显示模式（分辨率 / 刷新率）。
    ///
    /// **默认关** —— 改了会影响被控端本机用户的显示设置。
    #[serde(default)]
    pub allow_display_mode: bool,
    /// **允许主控端远程解锁**（往登录界面输密码）。
    ///
    /// **默认开**（与规格一致）；关掉时被控端就不声明
    /// `SECURE_DESKTOP` 能力位，主控端也就看不到锁屏状态。
    #[serde(default = "default_true")]
    pub allow_unlock: bool,
    /// **隐私屏**：被控端一键遮挡画面。
    ///
    /// 开着时**真实画面一个字节都不出网**（被控端直接不发视频帧）。
    ///
    /// **默认关**：关着时行为与之前完全一致。
    #[serde(default)]
    pub privacy_screen: bool,
    /// **断线后自动锁屏**。
    ///
    /// **默认关**：锁屏会打断被控端本机的人，必须由用户自己打开。
    #[serde(default)]
    pub disconnect_lock: bool,
    /// **被改之前的显示模式**（宽, 高, 刷新率）。
    ///
    /// 桌面端改了被控端的显示模式后记在这里 —— **崩溃了也能恢复**
    /// （下次启动时读出来恢复）。
    ///
    /// 恢复成功后清掉。
    #[serde(default)]
    pub original_display_mode: Option<(u32, u32, u32)>,
}

/// `allow_unlock` 的默认值（**默认开**）。
fn default_true() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        // **手写而不是 derive** —— `#[derive(Default)]` 会给 `bool` 用
        // `false`，而远程解锁**默认是开的**（规格 §6）。
        Self {
            allow_display_mode: false,
            allow_unlock: true,
            privacy_screen: false,
            disconnect_lock: false,
            original_display_mode: None,
        }
    }
}

impl Settings {
    /// 读设置（文件不存在就是默认）。
    pub fn load() -> Self {
        let path = settings_path();
        let Ok(bytes) = std::fs::read(&path) else {
            return Self::default();
        };
        // 解析失败就用默认值（**不让一个坏文件挡住启动**）。
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    /// 存设置。
    pub fn save(&self) -> Result<()> {
        let path = settings_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| Error::Other(format!("建设置目录失败：{err}")))?;
        }
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|err| Error::Other(format!("编设置失败：{err}")))?;
        std::fs::write(&path, bytes).map_err(|err| Error::Other(format!("写设置失败：{err}")))?;
        Ok(())
    }
}

/// 设置文件路径。
fn settings_path() -> PathBuf {
    meshlink_core::api::paths::data_dir(false, None).join("desktop-settings.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 默认不允许改显示模式但允许远程解锁() {
        let settings = Settings::default();
        assert!(!settings.allow_display_mode);
        // 远程解锁**默认开**（规格 §6）。
        assert!(settings.allow_unlock);
    }

    #[test]
    fn 老的设置文件没有_allow_unlock_时按默认开处理() {
        let settings: Settings = serde_json::from_slice(b"{}").unwrap_or_default();
        assert!(settings.allow_unlock);
    }

    #[test]
    fn 设置能编解码往返() {
        let settings = Settings {
            allow_display_mode: true,
            allow_unlock: true,
            privacy_screen: true,
            disconnect_lock: true,
            original_display_mode: None,
        };
        let bytes = serde_json::to_vec(&settings).expect("编设置");
        let back: Settings = serde_json::from_slice(&bytes).expect("解设置");
        assert!(back.allow_display_mode);
        assert!(back.privacy_screen);
        assert!(back.disconnect_lock);
    }

    #[test]
    fn 隐私屏和断线锁屏默认关() {
        let settings = Settings::default();
        // 两个都是「打断用户」的开关，必须由用户自己打开。
        assert!(!settings.privacy_screen);
        assert!(!settings.disconnect_lock);
    }

    #[test]
    fn 坏文件回落到默认() {
        let settings: Settings = serde_json::from_slice("{ 坏 json".as_bytes()).unwrap_or_default();
        assert!(!settings.allow_display_mode);
    }
}
