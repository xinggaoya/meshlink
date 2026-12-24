//! Linux 的抓屏。
//!
//! ## 只支持 X11
//!
//! 用 [`xcap`]（X11 的 XShm / XGetImage）。**Wayland 不支持** ——
//! Wayland 的截图要走 `xdg-desktop-portal` 的 ScreenCast，
//! 要用户授权、要 portal 守护进程，本期没接。
//!
//! Wayland 上会返回**明确的错误**（而不是黑屏），
//! 让用户知道是「平台不支持」而不是「坏了」。
//!
//! ## RGBA → BGRA
//!
//! `xcap` 给的是 **RGBA**（`image` crate 的 `RgbaImage`），
//! 而编码器要 **BGRA** —— 这里换一下字节序。

use meshlink_core::error::{Error, Result};

use super::{Capturer, MonitorInfo, RawFrame};

/// Linux 抓屏器（X11）。
pub struct LinuxCapturer {
    /// 选中的显示器序号。
    selected: usize,
    /// 显示器（xcap 的）。
    monitors: Vec<xcap::Monitor>,
    /// 显示器信息（给界面看的）。
    infos: Vec<MonitorInfo>,
}

impl LinuxCapturer {
    /// 建一个抓屏器。
    pub fn with_monitor(monitor_id: Option<u32>) -> Result<Self> {
        // **Wayland 下直接说清楚**：不是「抓不到」，是「这个平台没接」。
        if std::env::var("WAYLAND_DISPLAY").is_ok() {
            return Err(Error::Other(
                "Wayland 下还没接屏幕捕获（要 xdg-desktop-portal 的 ScreenCast 授权）".to_string(),
            ));
        }
        let monitors =
            xcap::Monitor::all().map_err(|err| Error::Other(format!("枚举显示器失败：{err}")))?;
        let infos: Vec<MonitorInfo> = monitors
            .iter()
            .enumerate()
            .map(|(index, monitor)| MonitorInfo {
                id: index as u32,
                x: monitor.x().unwrap_or(0),
                y: monitor.y().unwrap_or(0),
                w: monitor.width().unwrap_or(0),
                h: monitor.height().unwrap_or(0),
            })
            .collect();
        let selected = monitor_id
            .map(|id| id as usize)
            .filter(|&idx| idx < monitors.len())
            .unwrap_or(0);
        Ok(Self {
            selected,
            monitors,
            infos,
        })
    }
}

impl Capturer for LinuxCapturer {
    fn monitors(&self) -> Vec<MonitorInfo> {
        self.infos.clone()
    }

    fn active_monitor(&self) -> Option<MonitorInfo> {
        self.infos.get(self.selected).copied()
    }

    fn capture(&mut self) -> Result<RawFrame> {
        let monitor = self
            .monitors
            .get(self.selected)
            .or_else(|| self.monitors.first())
            .ok_or_else(|| Error::Other("本机没有显示器".to_string()))?;
        let image = monitor
            .capture_image()
            .map_err(|err| Error::Other(format!("抓屏失败：{err}")))?;
        let rgba = image.as_raw();
        let width = image.width();
        let height = image.height();
        // **RGBA → BGRA**：换一下红蓝的字节序。
        //
        // **逐像素按位置取，不用 `chunks_exact`** ——
        // 新版 clippy 的 `chunks_exact_to_as_chunks` 会让常量的分块写法直接报错，
        // 而它建议的 `as_chunks` 要 Rust 1.88+（本仓库的 MSRV 是 1.85）。
        let pixels = width as usize * height as usize;
        let mut data = vec![0u8; pixels * 4];
        for index in 0..pixels.min(rgba.len() / 4) {
            let source = &rgba[index * 4..index * 4 + 4];
            let target = &mut data[index * 4..index * 4 + 4];
            target[0] = source[2]; // B
            target[1] = source[1]; // G
            target[2] = source[0]; // R
            target[3] = source[3]; // A
        }
        Ok(RawFrame {
            width,
            height,
            data,
        })
    }
}
