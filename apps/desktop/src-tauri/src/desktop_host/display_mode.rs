//! **被控端显示模式切换**（Windows only）。
//!
//! 主控端可以让被控端把显示器切到另一个显示模式（分辨率 + 刷新率），
//! 或者恢复原状。**默认关闭** —— 改显示设置会影响被控端本机用户的体验。
//!
//! 安全约束：
//!
//! * 切换前先 `CDS_TEST` 试，失败就不切（避免黑屏）。
//! * 原模式由桌面端记录，**会话结束 / 桌面端退出时恢复**。
//! * 守护进程在 `host_gone` 时兜底恢复（桌面端崩了的场景）。

use meshlink_core::error::{Error, Result};

/// 一个显示模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayMode {
    /// 宽度（像素）。
    pub w: u32,
    /// 高度（像素）。
    pub h: u32,
    /// 刷新率（Hz）。
    pub fps: u32,
}

/// 解析显示模式列表（纯函数）。
///
/// 输入是 `宽x高@刷新率` 用 `|` 连接的文本，**去重并按分辨率排序**。
pub fn parse_display_modes(raw: &[u8]) -> Vec<DisplayMode> {
    let text = String::from_utf8_lossy(raw);
    let mut modes: Vec<DisplayMode> = Vec::new();
    for piece in text.split('|') {
        let piece = piece.trim();
        if piece.is_empty() {
            continue;
        }
        let Some((size, fps)) = piece.split_once('@') else {
            continue;
        };
        let Some((w, h)) = size.split_once('x') else {
            continue;
        };
        let (Ok(w), Ok(h), Ok(fps)) = (
            w.trim().parse::<u32>(),
            h.trim().parse::<u32>(),
            fps.trim().parse::<u32>(),
        ) else {
            continue;
        };
        if w == 0 || h == 0 || fps == 0 {
            continue;
        }
        let mode = DisplayMode { w, h, fps };
        if !modes.contains(&mode) {
            modes.push(mode);
        }
    }
    // 按分辨率排序（宽 → 高 → 刷新率）。
    modes.sort_by_key(|mode| (mode.w, mode.h, mode.fps));
    modes
}

/// 在可用模式里挑一个最接近目标的。
///
/// **先要分辨率完全对上**，再取刷新率最接近的（不超过目标优先）。
/// 找不到同分辨率的返回 `None` —— **不要退而求其次换分辨率**，
/// 换分辨率会让被控端本机用户的桌面布局突变。
///
/// **纯函数**（不碰平台接口）—— 跨平台都能测。
pub fn pick_mode(modes: &[DisplayMode], w: u32, h: u32, fps: u32) -> Option<DisplayMode> {
    let mut candidates: Vec<DisplayMode> = modes
        .iter()
        .copied()
        .filter(|mode| mode.w == w && mode.h == h)
        .collect();
    if candidates.is_empty() {
        return None;
    }
    // 取不超过目标的最大刷新率；都超过就取最小的。
    candidates.sort_by_key(|mode| mode.fps);
    let under = candidates.iter().rfind(|mode| mode.fps <= fps);
    under.copied().or_else(|| candidates.first().copied())
}

/// 把模式列表整理成 `宽x高@刷新率|…` 的文本。
pub fn format_display_modes(modes: &[DisplayMode]) -> String {
    modes
        .iter()
        .map(|mode| format!("{}x{}@{}", mode.w, mode.h, mode.fps))
        .collect::<Vec<_>>()
        .join("|")
}

/// Windows 实现。
#[cfg(windows)]
mod windows_impl {
    use super::{DisplayMode, Error, Result};
    use windows::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, DEVMODEW, DISP_CHANGE_FAILED, DISP_CHANGE_SUCCESSFUL,
        DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICEW, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT,
        DM_PELSWIDTH, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS,
        ENUM_DISPLAY_SETTINGS_MODE, ENUM_REGISTRY_SETTINGS, EnumDisplayDevicesW,
        EnumDisplaySettingsExW,
    };
    use windows::core::PCWSTR;

    /// 当前的显示设置（用来恢复）。
    #[derive(Clone)]
    pub struct OriginalMode {
        /// 设备名（`\\.\DISPLAY1`，宽字符带结尾零）。
        pub device: Vec<u16>,
        /// 原始的 `DEVMODE`。
        pub devmode: DEVMODEW,
    }

    impl std::fmt::Debug for OriginalMode {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("OriginalMode")
                .field("device", &String::from_utf16_lossy(&self.device))
                .field("w", &self.devmode.dmPelsWidth)
                .field("h", &self.devmode.dmPelsHeight)
                .field("fps", &self.devmode.dmDisplayFrequency)
                .finish()
        }
    }

    impl OriginalMode {
        /// 当前的显示设置（拿不到就返回 `None`）。
        pub fn capture() -> Option<Self> {
            let (device, devmode) = current_devmode()?;
            Some(Self { device, devmode })
        }

        /// 原始的尺寸（宽、高、帧率）—— **平台无关的取法**。
        ///
        /// 共享代码（`host.rs`）要用它，所以不能直接把 `DEVMODE` 的字段
        /// 露出去 —— 那是 Windows 独有的类型。
        pub fn size(&self) -> (u32, u32, u32) {
            (
                self.devmode.dmPelsWidth,
                self.devmode.dmPelsHeight,
                self.devmode.dmDisplayFrequency,
            )
        }

        /// 恢复原状。
        pub fn restore(&self) -> Result<()> {
            let devmode = self.devmode;
            // `CDS_UPDATEREGISTRY` = 同步注册表；`CDS_RESET` = 回到注册表里的设置。
            let flags = windows::Win32::Graphics::Gdi::CDS_UPDATEREGISTRY
                | windows::Win32::Graphics::Gdi::CDS_RESET;
            let result = unsafe {
                ChangeDisplaySettingsExW(
                    PCWSTR::from_raw(self.device.as_ptr()),
                    Some(&devmode),
                    None,
                    flags,
                    None,
                )
            };
            if result == DISP_CHANGE_SUCCESSFUL {
                Ok(())
            } else {
                Err(Error::Other(format!(
                    "恢复显示模式失败（DISP_CHANGE = {}）",
                    result.0
                )))
            }
        }
    }

    /// 读第一块显示器的设备名与当前 `DEVMODE`。
    fn current_devmode() -> Option<(Vec<u16>, DEVMODEW)> {
        let device = first_device()?;
        let mut devmode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let ok = unsafe {
            EnumDisplaySettingsExW(
                PCWSTR::from_raw(device.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut devmode,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
        };
        if ok.as_bool() {
            Some((device, devmode))
        } else {
            None
        }
    }

    /// 第一块显示器的设备名（宽字符带结尾零）。
    fn first_device() -> Option<Vec<u16>> {
        let mut device = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        let attached = unsafe {
            EnumDisplayDevicesW(
                PCWSTR::null(),
                0,
                &mut device,
                DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0,
            )
        };
        if !attached.as_bool() {
            return None;
        }
        let mut name: Vec<u16> = device
            .DeviceName
            .iter()
            .copied()
            .take_while(|c| *c != 0)
            .collect();
        name.push(0);
        Some(name)
    }

    /// 枚举显示器支持的显示模式。
    pub fn enumerate() -> Vec<DisplayMode> {
        let Some(device) = first_device() else {
            return Vec::new();
        };
        let mut modes: Vec<DisplayMode> = Vec::new();
        let mut index = 0u32;
        loop {
            let mut devmode = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let ok = unsafe {
                EnumDisplaySettingsExW(
                    PCWSTR::from_raw(device.as_ptr()),
                    ENUM_DISPLAY_SETTINGS_MODE(index),
                    &mut devmode,
                    ENUM_DISPLAY_SETTINGS_FLAGS(0),
                )
            };
            if !ok.as_bool() {
                break;
            }
            index += 1;
            let has_w = devmode.dmFields.contains(DM_PELSWIDTH);
            let has_h = devmode.dmFields.contains(DM_PELSHEIGHT);
            let has_f = devmode.dmFields.contains(DM_DISPLAYFREQUENCY);
            if !has_w || !has_h || !has_f {
                continue;
            }
            let mode = DisplayMode {
                w: devmode.dmPelsWidth as u32,
                h: devmode.dmPelsHeight as u32,
                fps: devmode.dmDisplayFrequency as u32,
            };
            if mode.w > 0 && mode.h > 0 && mode.fps > 0 && !modes.contains(&mode) {
                modes.push(mode);
            }
        }
        modes.sort_by_key(|mode| (mode.w, mode.h, mode.fps));
        modes
    }

    /// 切到指定显示模式。
    ///
    /// **先 `CDS_TEST` 试**（不真正切），成功才真正切 —— 避免切到不支持的模式导致黑屏。
    pub fn apply(mode: &DisplayMode) -> Result<()> {
        let Some(device) = first_device() else {
            return Err(Error::Other("找不到显示器".to_string()));
        };

        // 找到匹配的 `DEVMODE`（分辨率 + 刷新率）。
        let mut target: Option<DEVMODEW> = None;
        let mut index = 0u32;
        while target.is_none() {
            let mut devmode = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let ok = unsafe {
                EnumDisplaySettingsExW(
                    PCWSTR::from_raw(device.as_ptr()),
                    ENUM_DISPLAY_SETTINGS_MODE(index),
                    &mut devmode,
                    ENUM_DISPLAY_SETTINGS_FLAGS(0),
                )
            };
            if !ok.as_bool() {
                break;
            }
            index += 1;
            if devmode.dmPelsWidth as u32 == mode.w
                && devmode.dmPelsHeight as u32 == mode.h
                && devmode.dmDisplayFrequency as u32 == mode.fps
            {
                target = Some(devmode);
            }
        }
        let Some(devmode) = target else {
            return Err(Error::Other(format!(
                "显示器不支持 {}x{}@{}",
                mode.w, mode.h, mode.fps
            )));
        };

        // **先试**（`CDS_TEST`）—— 不真正切，只验证能不能切。
        let tested = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR::from_raw(device.as_ptr()),
                Some(&devmode),
                None,
                windows::Win32::Graphics::Gdi::CDS_TEST,
                None,
            )
        };
        if tested == DISP_CHANGE_FAILED {
            return Err(Error::Other(format!(
                "显示器不接受 {}x{}@{}",
                mode.w, mode.h, mode.fps
            )));
        }

        // 真正切。
        //
        // **`dwFlags = 0`** —— 只在**当前会话**生效，**不写注册表**。
        //
        // 写注册表的话，桌面端一旦崩溃，被控端用户的分辨率就永久变了
        // （只有手工改回来）。不写的话，注销 / 重启会自动回默认值，
        // 再加上「原模式持久化 + 下次启动恢复」，崩溃也能恢复。
        let applied = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR::from_raw(device.as_ptr()),
                Some(&devmode),
                None,
                windows::Win32::Graphics::Gdi::CDS_TYPE(0),
                None,
            )
        };
        if applied == DISP_CHANGE_SUCCESSFUL {
            Ok(())
        } else {
            Err(Error::Other(format!(
                "切换显示模式失败（DISP_CHANGE = {}）",
                applied.0
            )))
        }
    }

    /// **按尺寸恢复**（原模式的宽高刷新率已知时用）。
    ///
    /// 桌面端崩溃后，原模式记在设置文件里 —— 下次启动时用它恢复。
    pub fn restore_size(w: u32, h: u32, fps: u32) -> Result<()> {
        let mode = DisplayMode { w, h, fps };
        apply(&mode)
    }

    /// 从注册表里读当前设置（用于「恢复」时的兜底）。
    pub fn from_registry() -> Option<OriginalMode> {
        let device = first_device()?;
        let mut devmode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let ok = unsafe {
            EnumDisplaySettingsExW(
                PCWSTR::from_raw(device.as_ptr()),
                ENUM_REGISTRY_SETTINGS,
                &mut devmode,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
        };
        if ok.as_bool() {
            Some(OriginalMode { device, devmode })
        } else {
            None
        }
    }
}

#[cfg(windows)]
pub use windows_impl::{OriginalMode, apply, enumerate, from_registry, restore_size};

/// 非 Windows：没有显示模式可切 —— 但**类型得在**。
///
/// 共享代码（`host.rs`）会拿它记「原来的显示模式」，
/// 所以这里给一个**空的**版本：`capture()` 拿不到东西，
/// `restore()` 直接报错。
///
/// **为什么不给非 Windows 也实现切换**：改显示模式要走平台的原生接口
/// （Windows 的 `ChangeDisplaySettingsExW`），别的平台没有对应的东西；
/// 硬写一个「改不了但假装改了」的版本，只会让界面上的尺寸与真实屏幕对不上。
#[cfg(not(windows))]
#[derive(Debug, Clone)]
pub struct OriginalMode;

#[cfg(not(windows))]
impl OriginalMode {
    /// 非 Windows 没有「原来的显示模式」可记。
    pub fn capture() -> Option<OriginalMode> {
        None
    }

    /// 非 Windows 切不了显示模式，自然也恢复不了。
    pub fn restore(&self) -> Result<()> {
        Err(Error::Other("本平台不支持切换显示模式".to_string()))
    }

    /// 原始的尺寸（宽、高、帧率）—— 非 Windows 没有。
    pub fn size(&self) -> (u32, u32, u32) {
        (0, 0, 0)
    }
}

/// 非 Windows：没有显示模式可切。
#[cfg(not(windows))]
pub fn restore_size(_w: u32, _h: u32, _fps: u32) -> Result<()> {
    Err(Error::Other("本平台不支持切换显示模式".to_string()))
}

/// 非 Windows：没有显示模式可切。
#[cfg(not(windows))]
pub fn enumerate() -> Vec<DisplayMode> {
    Vec::new()
}

/// 非 Windows：切显示模式直接报错。
#[cfg(not(windows))]
pub fn apply(_mode: &DisplayMode) -> Result<()> {
    Err(Error::Other("本平台不支持切换显示模式".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 显示模式列表去重并按分辨率排序() {
        let raw = b"1920x1080@60|1280x720@60|1920x1080@60";
        let modes = parse_display_modes(raw);
        assert_eq!(modes.len(), 2);
        assert_eq!(
            modes[0],
            DisplayMode {
                w: 1280,
                h: 720,
                fps: 60
            }
        );
        assert_eq!(
            modes[1],
            DisplayMode {
                w: 1920,
                h: 1080,
                fps: 60
            }
        );
    }

    #[test]
    fn 显示模式列表忽略垃圾输入() {
        let raw = b"|1920x1080@60|abc|1920x1080|0x0@60|3840x2160@30|";
        let modes = parse_display_modes(raw);
        assert_eq!(modes.len(), 2);
        assert_eq!(
            modes[0],
            DisplayMode {
                w: 1920,
                h: 1080,
                fps: 60
            }
        );
        assert_eq!(
            modes[1],
            DisplayMode {
                w: 3840,
                h: 2160,
                fps: 30
            }
        );
    }

    #[test]
    fn 选目标模式要分辨率和刷新率都对上() {
        let modes = vec![
            DisplayMode {
                w: 1920,
                h: 1080,
                fps: 60,
            },
            DisplayMode {
                w: 1920,
                h: 1080,
                fps: 30,
            },
            DisplayMode {
                w: 1280,
                h: 720,
                fps: 60,
            },
        ];
        let picked = pick_mode(&modes, 1920, 1080, 60);
        assert_eq!(
            picked,
            Some(DisplayMode {
                w: 1920,
                h: 1080,
                fps: 60
            })
        );
    }

    #[test]
    fn 找不到匹配模式时选分辨率相同刷新率最接近的() {
        let modes = vec![
            DisplayMode {
                w: 1920,
                h: 1080,
                fps: 60,
            },
            DisplayMode {
                w: 1920,
                h: 1080,
                fps: 30,
            },
        ];
        // 要 144Hz 但只有 60/30 → 取刷新率最高的（不超过目标的最大值）。
        let picked = pick_mode(&modes, 1920, 1080, 144);
        assert_eq!(
            picked,
            Some(DisplayMode {
                w: 1920,
                h: 1080,
                fps: 60
            })
        );
    }

    #[test]
    fn 目标刷新率低于所有可用模式时取最低的() {
        let modes = vec![
            DisplayMode {
                w: 1920,
                h: 1080,
                fps: 60,
            },
            DisplayMode {
                w: 1920,
                h: 1080,
                fps: 30,
            },
        ];
        let picked = pick_mode(&modes, 1920, 1080, 24);
        assert_eq!(
            picked,
            Some(DisplayMode {
                w: 1920,
                h: 1080,
                fps: 30
            })
        );
    }

    #[test]
    fn 找不到同分辨率时返回_none() {
        let modes = vec![DisplayMode {
            w: 1920,
            h: 1080,
            fps: 60,
        }];
        assert_eq!(pick_mode(&modes, 1280, 720, 60), None);
        // 空列表也没有。
        assert_eq!(pick_mode(&[], 1920, 1080, 60), None);
    }

    #[test]
    fn 显示模式列表格式化回去能再解析() {
        let modes = vec![
            DisplayMode {
                w: 1280,
                h: 720,
                fps: 60,
            },
            DisplayMode {
                w: 1920,
                h: 1080,
                fps: 60,
            },
        ];
        let text = format_display_modes(&modes);
        assert_eq!(parse_display_modes(text.as_bytes()), modes);
    }
}
