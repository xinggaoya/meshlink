//! macOS 的抓屏与输入注入。
//!
//! ## 抓屏：`CGDisplayCreateImage`
//!
//! 用 CoreGraphics 的旧接口直接复制显示器。**不需要 ScreenCaptureKit 的
//! 授权弹窗**，但 macOS 14+ 上它已标记废弃（仍可用）。
//!
//! ## 注入：`CGEventPost`
//!
//! **需要 TCC「辅助功能」授权**（按 bundle 授予）——
//! 未签名的包要用户手动在「系统设置 → 隐私与安全性 → 辅助功能」里勾。
//! 这是仓库已知的缺口（见 `docs/HANDOFF.md`）。
//!
//! ## 像素格式
//!
//! `CGDisplayCreateImage` 给的是 **32 位 BGRA**（小端 + 跳过 alpha），
//! 编码器要 **BGRA**（带 alpha）—— 这里补上 alpha 字节。

use core_graphics::display::CGDisplay;
use meshlink_core::error::{Error, Result};

use super::{Capturer, MonitorInfo, RawFrame};

/// macOS 抓屏器。
pub struct MacCapturer {
    /// 选中的显示器序号。
    selected: usize,
    /// 显示器 ID。
    displays: Vec<u32>,
    /// 显示器信息。
    infos: Vec<MonitorInfo>,
}

impl MacCapturer {
    /// 建一个抓屏器。
    pub fn with_monitor(monitor_id: Option<u32>) -> Result<Self> {
        let active = CGDisplay::active_displays()
            .map_err(|err| Error::Other(format!("枚举显示器失败：{err}")))?;
        let mut displays = Vec::new();
        let mut infos = Vec::new();
        for id in active {
            let display = CGDisplay::new(id);
            let bounds = display.bounds();
            displays.push(id);
            infos.push(MonitorInfo {
                id: infos.len() as u32,
                x: bounds.origin.x as i32,
                y: bounds.origin.y as i32,
                w: pixel_width(&display),
                h: pixel_height(&display),
            });
        }
        if displays.is_empty() {
            return Err(Error::Other("本机没有显示器".to_string()));
        }
        let selected = monitor_id
            .map(|id| id as usize)
            .filter(|&idx| idx < displays.len())
            .unwrap_or(0);
        Ok(Self {
            selected,
            displays,
            infos,
        })
    }
}

impl Capturer for MacCapturer {
    fn monitors(&self) -> Vec<MonitorInfo> {
        self.infos.clone()
    }

    fn active_monitor(&self) -> Option<MonitorInfo> {
        self.infos.get(self.selected).copied()
    }

    fn capture(&mut self) -> Result<RawFrame> {
        let id = *self
            .displays
            .get(self.selected)
            .or_else(|| self.displays.first())
            .ok_or_else(|| Error::Other("本机没有显示器".to_string()))?;
        let display = CGDisplay::new(id);
        let image = display
            .image()
            .ok_or_else(|| Error::Other("抓屏失败（可能缺「屏幕录制」授权）".to_string()))?;
        let width = image.width();
        let height = image.height();
        // **只认 32 位**：抓屏拿到的是 32 位 BGRA（小端 + 跳过 alpha）。
        // 别的位深（10 位 HDR、索引色）这里不认 —— 认错了宁可报错，
        // 也不要给编码器喂一堆错位的像素。
        if image.bits_per_pixel() != 32 {
            return Err(Error::Other(format!(
                "抓到的图像是 {} 位，本机只处理 32 位",
                image.bits_per_pixel()
            )));
        }
        // **取到原始字节**。`CGImage::data()` 给的就是内存里的像素。
        let raw = image.data();
        let bytes = raw.bytes();
        // **行跨度**：一行的字节数可能比 `宽 × 4` 多（对齐）。
        let stride = image.bytes_per_row();
        if stride < width * 4 {
            return Err(Error::Other("抓到的图像行跨度不对".to_string()));
        }
        // **BGRA（跳过 alpha）→ BGRA（带 alpha）**：字节序不变，
        // 第四个字节（原本被跳过）补成不透明。
        //
        // **逐像素按位置取，不用 `chunks_exact`** ——
        // 新版 clippy 的 `chunks_exact_to_as_chunks` 会让常量的分块写法直接报错，
        // 而它建议的 `as_chunks` 要 Rust 1.88+（本仓库的 MSRV 是 1.85）。
        let mut data = vec![0u8; width * height * 4];
        for row in 0..height {
            let start = row * stride;
            let Some(line) = bytes.get(start..start + width * 4) else {
                break;
            };
            let row_start = row * width * 4;
            for index in 0..width {
                let source = &line[index * 4..index * 4 + 4];
                let target = &mut data[row_start + index * 4..row_start + index * 4 + 4];
                target[0] = source[0];
                target[1] = source[1];
                target[2] = source[2];
                target[3] = 255;
            }
        }
        Ok(RawFrame {
            width: width as u32,
            height: height as u32,
            data,
        })
    }
}

/// 显示器的**像素宽**（不是点数 —— Retina 下点数是像素的一半）。
///
/// 拿不到显示模式时退回 `bounds()` 的尺寸（点数）——
/// 宁可给个粗略的值，也不要让整个抓屏起不来。
fn pixel_width(display: &CGDisplay) -> u32 {
    display
        .display_mode()
        .map(|mode| mode.pixel_width() as u32)
        .unwrap_or_else(|| display.bounds().size.width as u32)
}

/// 显示器的**像素高**（见 [`pixel_width`]）。
fn pixel_height(display: &CGDisplay) -> u32 {
    display
        .display_mode()
        .map(|mode| mode.pixel_height() as u32)
        .unwrap_or_else(|| display.bounds().size.height as u32)
}
