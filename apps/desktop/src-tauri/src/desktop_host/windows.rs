//! Windows 的抓屏（**DXGI Desktop Duplication** 为主，首帧静止或虚拟显卡用 **GDI BitBlt** 兜底）。
//!
//! ## 为什么用 DXGI 而不是 `windows-capture`
//!
//! `windows-capture` 走的是 `GraphicsCapture` API —— 它需要用户在系统 UI 里
//! **选一个窗口/显示器**，对「被控」场景不合适（被控的人不该被打断）。
//! DXGI Desktop Duplication 直接复制**整个桌面**，无声无息。
//!
//! ## 三个真机硬坑（已全部处理）
//!
//! 1. **设备与输出必须同属一个适配器，且传非空 `pAdapter` 时驱动类型必须是 `D3D_DRIVER_TYPE_UNKNOWN`**：
//!    传 `D3D_DRIVER_TYPE_HARDWARE` 会按 Win32 规范直接报 `E_INVALIDARG (0x80070057)`。
//! 2. **`AcquireNextFrame` 给的是默认 GPU 纹理，不能直接 `Map`**：
//!    必须先 `CopyResource` 到 `D3D11_USAGE_STAGING` + `D3D11_CPU_ACCESS_READ` 纹理再 `Map`，
//!    并且用 RAII 守卫确保任何分支都调用 `ReleaseFrame()`（否则后续全报 `0x887A0001`）。
//! 3. **屏幕完全静止时 DXGI 可能迟迟不出首帧，或遇到 `DXGI_ERROR_ACCESS_LOST`（分辨率切换 / 锁屏恢复）**：
//!    `ACCESS_LOST` 时自动重建复制对象；首帧等待超时时回退一次 GDI 抓屏填满首帧缓存，绝不黑屏。
//!
//! ## 二期真机又踩的三个（已全部处理）
//!
//! 4. **同一进程对同一块显示器只能有一个复制对象**：抓屏器活着期间持有进程级名额
//!    （[`duplication_slot`]），上一个没释放时新抓屏器异步等，而不是建出一个抓不到帧的。
//! 5. **桌面切走（锁屏的登录界面 / UAC）后 `AcquireNextFrame` 会一直报 `DXGI_ERROR_INVALID_CALL`**：
//!    必须丢掉复制对象退到 GDI 并按节流重试，不能「保留复制对象 + 每次返回没帧」。
//! 6. **这时 GDI `BitBlt` 也会报拒绝访问**：由抓屏循环按退避重试，画面改由安全桌面 helper 提供。

use meshlink_core::error::{Error, Result};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::{
    Common::{
        DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
    },
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIAdapter1, IDXGIDevice, IDXGIFactory4, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetObjectW, HBITMAP, HDC, HGDIOBJ,
    SelectObject,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo, HICON, ICONINFO,
};
use windows::core::Interface;

use super::{Capturer, CursorSample, CursorShapeInfo, MonitorInfo, RawFrame};

/// Staging 纹理缓存（尺寸或格式变了才重建）。
struct StagingCache {
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
}

/// RAII 放帧守卫：`AcquireNextFrame` 成功后无论如何都要 `ReleaseFrame`。
struct FrameGuard<'a>(&'a IDXGIOutputDuplication);

impl Drop for FrameGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ReleaseFrame();
        }
    }
}

/// DXGI 相关节流重试的间隔。
const DXGI_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// DXGI 失效 / 恢复的日志最少间隔。
///
/// 切到安全桌面期间 `AcquireNextFrame` 每隔几秒就报一次错，每次都记的话
/// 一小时就是上千行；30 秒记一条足够对时间线。
const DXGI_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// 进程级的「DXGI 复制对象」名额（容量 1）。
///
/// **同一进程对同一块显示器只能有一个 [`IDXGIOutputDuplication`]**：上一个会话的抓屏线程
/// 可能还卡在最后一次取帧调用里、复制对象没释放，这时新建必报 `E_INVALIDARG (0x80070057)`。
/// 建抓屏器前先拿到名额（异步等前一个释放），抓屏器活着期间一直持有。
fn duplication_slot() -> &'static tokio::sync::Semaphore {
    static SLOT: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    SLOT.get_or_init(|| tokio::sync::Semaphore::new(1))
}

/// DXGI 取帧出错后的处置（纯函数，测试直接钉住）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DxgiAction {
    /// 屏幕静止：没有新帧，不是错误。
    Static,
    /// 复制对象失效（分辨率切换 / 桌面切换）：丢掉它，按节流重建。
    Recreate,
    /// 其它错误（`DXGI_ERROR_INVALID_CALL` 等）：**丢掉复制对象**退到 GDI，按节流重建。
    ///
    /// 以前对这类错误只是「返回没帧」并保留复制对象 —— 于是每次取帧都报同一个错，
    /// 抓屏循环一毫秒转几百圈（真机刷了 1 亿行日志）。
    Drop,
}

fn dxgi_action(code: windows::core::HRESULT) -> DxgiAction {
    if code == DXGI_ERROR_WAIT_TIMEOUT {
        DxgiAction::Static
    } else if code == DXGI_ERROR_ACCESS_LOST {
        DxgiAction::Recreate
    } else {
        DxgiAction::Drop
    }
}

/// Windows 抓屏器。
pub struct WindowsCapturer {
    /// 选中的显示器序号。
    selected_index: usize,
    /// DXGI 复制对象（虚拟显示器不支持 DXGI 时为 `None`，退回 GDI）。
    duplication: Option<IDXGIOutputDuplication>,
    /// 设备上下文。
    context: Option<ID3D11DeviceContext>,
    /// D3D11 设备。
    device: Option<ID3D11Device>,
    /// CPU 可读的 Staging 纹理。
    staging: Option<StagingCache>,
    /// 本机所有显示器列表（物理像素宽高）。
    monitors: Vec<MonitorInfo>,
    /// 每块显示器在 Win32 虚拟桌面坐标系中的矩形 `(x, y, w, h)`（鼠标注入映射用）。
    desktop_rects: Vec<(i32, i32, i32, i32)>,
    /// 上一次抓到的画面（屏幕静止时重用）。
    last: Option<RawFrame>,
    /// 上一次**画进帧里**的指针（位置 / 形状变了才需要重新合成一帧）。
    drawn: Option<CursorSample>,
    /// 指针图案的几何信息（按句柄缓存：`GetIconInfo` 会创建 GDI 位图，不能每帧问）。
    cursor_geometry: Option<CursorGeometry>,
    /// 上次尝试重建 DXGI 复制对象的时间（节流重试：切回正常桌面后自动恢复 GPU 抓屏）。
    last_recreate_attempt: Option<std::time::Instant>,
    /// **光标要不要烤进帧**。
    ///
    /// `true` = 老行为（光标画进画面，光标一动就是一次整帧重编码）。
    /// `false` = 光标独立通道（光标不进画面，单独走 `CursorState` 帧）。
    cursor_in_frame: bool,
    /// 当前没有 DXGI（在用 GDI）：用来在「恢复」时记一条日志。
    dxgi_degraded: bool,
    /// 上次记 DXGI 失效 / 恢复日志的时间（限流）。
    last_dxgi_log: Option<std::time::Instant>,
    /// 上次重建失败的原因（建抓屏器时用来报「为什么退到 GDI」）。
    last_recreate_error: Option<String>,
    /// 进程级的 DXGI 名额（见 [`duplication_slot`]）：抓屏器活着期间一直持有。
    _slot: Option<tokio::sync::SemaphorePermit<'static>>,
}

impl WindowsCapturer {
    /// 按显示器序号建抓屏器（`None` = 主显示器 / 第 0 块）。
    ///
    /// 先拿进程级的 DXGI 名额（见 [`duplication_slot`]），所以是**异步**的：
    /// 上一个抓屏器还没释放时这里会等，而不是建出一个抓不到帧的抓屏器。
    pub async fn with_monitor(monitor_id: Option<u32>) -> Result<Self> {
        let slot = duplication_slot()
            .acquire()
            .await
            .map_err(|_| Error::Other("DXGI 复制名额已关闭".to_string()))?;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let (monitors, desktop_rects, candidates) = enumerate_outputs_with_retry().await?;
        // **DXGI 枚举不到输出** ⇒ 退到 **GDI 兼容器**（用 Win32 的显示器枚举）。
        //
        // **为什么不能直接报错**：DXGI 的枚举在**会话切换 / 锁屏恢复 /
        // 虚拟机切显卡**时会瞬时空一次，而枚举失败 = **整场远程桌面直接死掉**
        // （主控端看到的是「握手时直接断开连接」，很容易误判成「对方版本太旧」）。
        //
        // GDI 只需要显示器矩形（Win32 的 `EnumDisplayMonitors` 给得到），
        // **画面能出来** —— 慢一点，但比会话死掉强得多。
        let (monitors, desktop_rects, candidates) = if candidates.is_empty() {
            match enumerate_monitors_fallback() {
                Some(fallback) => {
                    tracing::warn!(
                        "DXGI 枚举不到输出，改用 GDI 兜底（{} 块显示器，画面会明显变慢）",
                        fallback.len()
                    );
                    let rects = fallback
                        .iter()
                        .map(|mon| (mon.x, mon.y, mon.w as i32, mon.h as i32))
                        .collect();
                    (fallback, rects, Vec::new())
                }
                None => {
                    // **连 Win32 显示器都枚举不到** ⇒ 这个会话压根没有交互桌面
                    // （服务会话 / 无头会话）⇒ 抓不了屏，只能说清楚。
                    return Err(Error::Other(
                        "没有找到显示器：当前会话没有交互式桌面（DXGI 与 Win32 都枚举不到）"
                            .to_string(),
                    ));
                }
            }
        } else {
            (monitors, desktop_rects, candidates)
        };
        let selected_index = monitor_id
            .map(|id| id as usize)
            .filter(|&idx| idx < candidates.len())
            .unwrap_or(0);

        let mut capturer = Self {
            selected_index,
            duplication: None,
            context: None,
            device: None,
            staging: None,
            monitors,
            desktop_rects,
            last: None,
            drawn: None,
            cursor_geometry: None,
            cursor_in_frame: true,
            last_recreate_attempt: None,
            dxgi_degraded: true,
            last_dxgi_log: None,
            last_recreate_error: None,
            _slot: Some(slot),
        };
        if !capturer.try_recreate() {
            let reason = capturer.last_recreate_error.clone().unwrap_or_default();
            tracing::warn!("DXGI 桌面复制不可用（将使用 GDI 兜底）：{reason}");
        }
        Ok(capturer)
    }

    /// 距上次重建尝试是否已到节流间隔。
    fn recreate_due(&self) -> bool {
        self.last_recreate_attempt
            .is_none_or(|t| t.elapsed() >= DXGI_RETRY_INTERVAL)
    }

    /// 丢掉 DXGI 复制对象（连同设备），退到 GDI。
    ///
    /// `count_as_attempt`：把这次也算作一次重建尝试（用于「建得起来但取不了帧」的节流，
    /// 否则每帧都会重建一次 D3D 设备）。
    fn release_duplication(&mut self, count_as_attempt: bool) {
        self.duplication = None;
        self.staging = None;
        self.device = None;
        self.context = None;
        self.dxgi_degraded = true;
        if count_as_attempt {
            self.last_recreate_attempt = Some(std::time::Instant::now());
        }
    }

    /// 试着重键 DXGI 复制对象；成功返回 `true`。每次尝试都记时间（节流用）。
    fn try_recreate(&mut self) -> bool {
        self.last_recreate_attempt = Some(std::time::Instant::now());
        match self.recreate_duplication() {
            Ok(()) => {
                let recovered = self.dxgi_degraded;
                self.dxgi_degraded = false;
                if recovered {
                    self.note_dxgi("DXGI 桌面复制已自动恢复");
                }
                true
            }
            Err(err) => {
                self.dxgi_degraded = true;
                self.last_recreate_error = Some(err.to_string());
                false
            }
        }
    }

    /// 记一条 DXGI 失效 / 恢复的日志（限流：[`DXGI_LOG_INTERVAL`] 内只记第一条）。
    fn note_dxgi(&mut self, message: &str) {
        if self
            .last_dxgi_log
            .is_some_and(|t| t.elapsed() < DXGI_LOG_INTERVAL)
        {
            return;
        }
        self.last_dxgi_log = Some(std::time::Instant::now());
        tracing::info!("{message}");
    }

    /// 建立或重建 DXGI 桌面复制对象（`ACCESS_LOST` 后可重调）。
    fn recreate_duplication(&mut self) -> Result<()> {
        self.duplication = None;
        self.staging = None;
        let (monitors, desktop_rects, mut candidates) = enumerate_outputs()?;
        if !monitors.is_empty() {
            self.monitors = monitors;
            self.desktop_rects = desktop_rects;
        }
        if candidates.is_empty() {
            // **枚举不到输出** ⇒ 重建不成。
            //
            // **注意不要在这里覆盖 `self.monitors`**：那可能是
            // [`enumerate_monitors_fallback`] 给的 GDI 兜底显示器
            // （DXGI 枚举不到、但 Win32 枚举得到的那种情况）——
            // 覆盖掉就等于把「能用的 GDI 兜底」也弄没了。
            return Err(Error::Other(
                "没有找到显示器（DXGI 枚举不到输出）".to_string(),
            ));
        }
        let idx = self.selected_index.min(candidates.len() - 1);
        let (adapter, output) = candidates.swap_remove(idx);
        let (device, context) = create_device(Some(&adapter))?;
        let dxgi_device: IDXGIDevice = device
            .cast()
            .map_err(|err| Error::Other(format!("拿 D3D 设备的 DXGI 接口失败：{err}")))?;
        let output1: IDXGIOutput1 = output
            .cast()
            .map_err(|err| Error::Other(format!("拿 DXGI 输出接口失败：{err}")))?;
        let duplication = unsafe { output1.DuplicateOutput(&dxgi_device) }
            .map_err(|err| Error::Other(format!("建 DXGI 复制对象失败：{err}")))?;
        // 用复制对象的 ModeDesc 拿到该输出真实的物理像素宽高（不受进程 DPI 感知影响）。
        let dupl_desc = unsafe { duplication.GetDesc() };
        if dupl_desc.ModeDesc.Width > 0
            && dupl_desc.ModeDesc.Height > 0
            && let Some(mon) = self.monitors.get_mut(idx)
        {
            mon.w = dupl_desc.ModeDesc.Width;
            mon.h = dupl_desc.ModeDesc.Height;
        }
        self.device = Some(device);
        self.context = Some(context);
        self.duplication = Some(duplication);
        Ok(())
    }

    /// 取一帧新画面（DXGI 路径）。
    fn acquire_dxgi(
        &mut self,
        timeout_ms: u32,
    ) -> std::result::Result<Option<RawFrame>, windows::core::Error> {
        let Some(duplication) = self.duplication.as_ref() else {
            return Ok(None);
        };
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<windows::Win32::Graphics::Dxgi::IDXGIResource> = None;
        unsafe {
            duplication.AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource)?;
        }
        let guard = FrameGuard(duplication);
        let Some(resource) = resource else {
            return Ok(None);
        };
        let texture: ID3D11Texture2D = resource.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            texture.GetDesc(&mut desc);
        }
        if desc.Width == 0 || desc.Height == 0 {
            return Ok(None);
        }

        let device = self.device.as_ref().expect("有 duplication 必有 device");
        let context = self.context.as_ref().expect("有 duplication 必有 context");

        // 按需建 / 重建同尺寸 Staging 纹理（默认桌面纹理无 CPU 读权限，不能直接 Map）。
        let needs_recreate = match self.staging.as_ref() {
            Some(cache) => {
                cache.width != desc.Width
                    || cache.height != desc.Height
                    || cache.format != desc.Format
            }
            None => true,
        };
        if needs_recreate {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: desc.Width,
                Height: desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging_tex: Option<ID3D11Texture2D> = None;
            unsafe {
                device.CreateTexture2D(&staging_desc, None, Some(&mut staging_tex))?;
            }
            let staging_tex = staging_tex.expect("CreateTexture2D 成功必有纹理");
            self.staging = Some(StagingCache {
                texture: staging_tex,
                width: desc.Width,
                height: desc.Height,
                format: desc.Format,
            });
        }

        let staging = self.staging.as_ref().expect("刚建好的 staging 一定在");
        unsafe {
            context.CopyResource(&staging.texture, &texture);
        }
        // GPU 拷贝命令已入队，尽早把桌面帧还给 DWM。
        drop(guard);

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            context.Map(&staging.texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        let width = desc.Width as usize;
        let height = desc.Height as usize;
        let pitch = mapped.RowPitch as usize;
        let row_bytes = width * 4;
        let mut data = vec![0u8; row_bytes * height];
        let copy_len = row_bytes.min(pitch);
        let is_rgba = desc.Format == DXGI_FORMAT_R8G8B8A8_UNORM;

        for row in 0..height {
            let src_ptr = (mapped.pData as usize + row * pitch) as *const u8;
            let dst_slice = &mut data[row * row_bytes..row * row_bytes + copy_len];
            if copy_len > 0 {
                unsafe {
                    std::ptr::copy_nonoverlapping(src_ptr, dst_slice.as_mut_ptr(), copy_len);
                }
                if is_rgba {
                    for px in dst_slice.as_chunks_mut::<4>().0 {
                        px.swap(0, 2);
                    }
                }
            }
        }
        unsafe {
            context.Unmap(&staging.texture, 0);
        }
        // 用真实纹理像素尺寸同步更新当前显示器尺寸（防止 DPI 缩放造成逻辑/物理尺寸不一致）。
        if let Some(mon) = self.monitors.get_mut(self.selected_index) {
            mon.w = desc.Width;
            mon.h = desc.Height;
        }
        let _ = DXGI_FORMAT_B8G8R8A8_UNORM;
        Ok(Some(RawFrame {
            width: desc.Width,
            height: desc.Height,
            data,
        }))
    }
}

impl Capturer for WindowsCapturer {
    fn monitors(&self) -> Vec<MonitorInfo> {
        self.monitors.clone()
    }

    fn active_monitor(&self) -> Option<MonitorInfo> {
        self.monitors.get(self.selected_index).copied()
    }

    fn desktop_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        self.desktop_rects.get(self.selected_index).copied()
    }

    fn set_cursor_in_frame(&mut self, value: bool) {
        self.cursor_in_frame = value;
    }

    fn cursor_sample(&mut self) -> Option<CursorSample> {
        self.poll_cursor()
    }

    fn cursor_shape_rgba(&mut self) -> Option<CursorShapeInfo> {
        let sample = self.poll_cursor()?;
        let handle = sample.shape_handle;
        let (width, height, hot_x, hot_y, rgba) = cursor_bitmap_rgba(handle)?;
        Some(CursorShapeInfo {
            handle,
            width,
            height,
            hot_x,
            hot_y,
            rgba,
        })
    }

    fn capture(&mut self) -> Result<RawFrame> {
        match self.capture_fresh(16)? {
            Some(frame) => Ok(frame),
            // 静止：用上一帧底图重新合成（指针可能动了）。
            None => self
                .compose_from_last()
                .ok_or_else(|| Error::Other("还没有抓到过画面".to_string())),
        }
    }

    /// **当前用的采集方式**（给主控端的会话信息面板显示）。
    ///
    /// DXGI 与 GDI 的性能差一个数量级（真机：22~38 ms/帧 vs 214~281 ms/帧），
    /// 用户看到「采集方式：GDI」就知道画面卡是被控端这边慢。
    fn capture_method(&self) -> &'static str {
        if self.duplication.is_some() {
            "DXGI"
        } else {
            "GDI"
        }
    }

    fn capture_fresh(&mut self, timeout_ms: u32) -> Result<Option<RawFrame>> {
        // 首次还没有缓存帧时多等一会儿（150ms），后续按调用方给的节拍等。
        let timeout_ms = if self.last.is_none() {
            150.max(timeout_ms)
        } else {
            timeout_ms
        };
        // 没有 DXGI 复制对象时按节流重试（1 秒一次）：
        // 切回正常桌面 / 上一个抓屏器释放名额之后就能恢复 GPU 抓屏。
        if self.duplication.is_none() && self.recreate_due() {
            self.try_recreate();
        }
        if self.duplication.is_some() {
            match self.acquire_dxgi(timeout_ms) {
                Ok(Some(frame)) => return Ok(Some(self.compose(frame))),
                Ok(None) => {}
                Err(err) => match dxgi_action(err.code()) {
                    // **屏幕静止**：没有新帧 —— 告诉调用方别编码（远程桌面的常态，
                    // 白白编码一帧一模一样的画面既费 CPU 又没有意义）。
                    // **例外是指针**：DXGI 不为「只有指针动了」出帧（硬件光标由 DWM
                    // 单独合成），所以这里自己轮询一次，指针动了就用底图重新合成一帧。
                    DxgiAction::Static => {
                        if self.last.is_some() {
                            return Ok(self.cursor_update());
                        }
                        // 首帧桌面完全静止时走一次 GDI 兜底，立刻拿到桌面首帧！
                    }
                    DxgiAction::Recreate => {
                        self.note_dxgi("DXGI 桌面复制失效（分辨率变化或桌面切换），转 GDI 兜底");
                        self.release_duplication(false);
                        // 分辨率刚切换时立刻重建一次通常就能接着用；但重建最多每秒一次。
                        if self.recreate_due()
                            && self.try_recreate()
                            && let Ok(Some(frame)) = self.acquire_dxgi(100)
                        {
                            return Ok(Some(self.compose(frame)));
                        }
                    }
                    DxgiAction::Drop => {
                        self.note_dxgi(&format!("DXGI 取帧异常（{}），转 GDI 兜底", err.code()));
                        // 丢掉复制对象并节流：建得起来但取不了帧（桌面切走了）时，
                        // 不能每帧都重建一次 D3D 设备。
                        self.release_duplication(true);
                    }
                },
            }
        }

        // GDI 兜底路径（首帧全静止 / 远程虚拟显卡 / DXGI 暂不可用）。
        // 切到安全桌面期间这里会报拒绝访问 —— 由抓屏循环按退避重试，解锁后自动恢复。
        let mon = self
            .monitors
            .get(self.selected_index)
            .copied()
            .ok_or_else(|| Error::Other("没有可用的显示器信息".to_string()))?;
        // 底图也**不画指针**：指针统一在 `compose` 里合成（两条路径一个口径）。
        let frame = capture_gdi(&mon)?;
        Ok(Some(self.compose(frame)))
    }
}

impl WindowsCapturer {
    /// 把一帧**干净底图**（不含指针）记为 `last`，返回一份画好指针的副本。
    fn compose(&mut self, clean: RawFrame) -> RawFrame {
        if !self.cursor_in_frame {
            // **光标独立通道**：底图保持干净，光标不走画面。
            self.last = Some(clean.clone());
            return clean;
        }
        self.drawn = self.poll_cursor();
        let mut out = clean.clone();
        self.last = Some(clean);
        if let Some(sample) = self.drawn {
            self.paint_cursor(&mut out, sample);
        }
        out
    }

    /// 用上一帧底图重新合成（指针可能动了）。
    fn compose_from_last(&mut self) -> Option<RawFrame> {
        if !self.cursor_in_frame {
            // 光标独立通道：直接复用底图，不重贴光标。
            return self.last.clone();
        }
        self.drawn = self.poll_cursor();
        let mut out = self.last.clone()?;
        if let Some(sample) = self.drawn {
            self.paint_cursor(&mut out, sample);
        }
        Some(out)
    }

    /// 屏幕静止时调用：指针的位置或形状变了才出一帧，否则 `None`。
    fn cursor_update(&mut self) -> Option<RawFrame> {
        if !self.cursor_in_frame {
            // 光标独立通道：光标移动**不出新帧**
            // （视频帧不因光标而重编码 —— 这正是「光标卡顿」的根因）。
            return None;
        }
        let sample = self.poll_cursor();
        if sample == self.drawn {
            return None;
        }
        self.drawn = sample;
        let mut out = self.last.clone()?;
        if let Some(sample) = sample {
            self.paint_cursor(&mut out, sample);
        }
        Some(out)
    }

    /// 轮询当前指针：返回**热点位置**（鼠标指针尖）相对本显示器左上角的位置。
    ///
    /// **不用 DXGI 的指针信息**：它只在「有新帧」时才带指针位置，而只有指针动时
    /// 桌面复制不出帧；形状也只有变化时才报一次（第一次没赶上就一直画不出来）。
    /// `GetCursorInfo` 每次都能问到，和有没有新帧无关。
    fn poll_cursor(&mut self) -> Option<CursorSample> {
        let origin = self
            .desktop_rects
            .get(self.selected_index)
            .map(|r| (r.0, r.1))?;
        let info = cursor_info()?;
        let handle = info.hCursor.0 as usize;
        // 形状变了才重新取几何信息（图案大小与热点）。
        if self.cursor_geometry.map(|geometry| geometry.handle) != Some(handle) {
            self.cursor_geometry = cursor_geometry(handle);
        }
        Some(CursorSample {
            // **热点位置**（鼠标指针尖）：屏幕坐标 - 显示器原点。
            x: info.ptScreenPos.x - origin.0,
            y: info.ptScreenPos.y - origin.1,
            shape_handle: handle,
        })
    }

    /// 把指针画进帧里（原位）。
    fn paint_cursor(&mut self, frame: &mut RawFrame, sample: CursorSample) {
        let Some(geometry) = self.cursor_geometry else {
            return;
        };
        // 热点位置 → 图案左上角。
        let left = sample.x - geometry.hot_x;
        let top = sample.y - geometry.hot_y;
        if let Err(err) = draw_cursor(
            &mut frame.data,
            frame.width,
            frame.height,
            geometry,
            left,
            top,
        ) {
            tracing::debug!("画指针失败：{err}");
        }
    }
}

/// 指针图案的几何信息（按句柄缓存）。
#[derive(Debug, Clone, Copy)]
struct CursorGeometry {
    handle: usize,
    width: u32,
    height: u32,
    /// 热点（图案内的像素坐标）。
    hot_x: i32,
    hot_y: i32,
}

/// 问系统当前指针（不可见 / 问不到 → `None`）。
fn cursor_info() -> Option<CURSORINFO> {
    // SAFETY: `CURSORINFO` 按 `cbSize` 填好，指针有效。
    unsafe {
        let mut info = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if GetCursorInfo(&mut info).is_err()
            || (info.flags.0 & CURSOR_SHOWING.0) == 0
            || info.hCursor.is_invalid()
        {
            return None;
        }
        Some(info)
    }
}

/// 取指针图案的大小与热点。`GetIconInfo` 会创建两张 GDI 位图，所以调用方要缓存结果。
fn cursor_geometry(handle: usize) -> Option<CursorGeometry> {
    // SAFETY: 句柄来自 `GetCursorInfo`（或测试里的 `LoadCursor`），是有效的光标句柄。
    unsafe {
        let mut info = ICONINFO::default();
        let icon = HICON(handle as *mut core::ffi::c_void);
        if GetIconInfo(icon, &mut info).is_err() {
            return None;
        }
        let (mask, color) = (info.hbmMask, info.hbmColor);
        let source = if !color.is_invalid() { color } else { mask };
        let mut bitmap = BITMAP::default();
        let counted = !source.is_invalid()
            && GetObjectW(
                source.into(),
                std::mem::size_of::<BITMAP>() as i32,
                Some((&mut bitmap as *mut BITMAP).cast()),
            ) > 0;
        if !mask.is_invalid() {
            let _ = DeleteObject(mask.into());
        }
        if !color.is_invalid() {
            let _ = DeleteObject(color.into());
        }
        if !counted || bitmap.bmWidth <= 0 || bitmap.bmHeight <= 0 {
            return None;
        }
        Some(CursorGeometry {
            handle,
            width: bitmap.bmWidth as u32,
            // 单色指针：掩码图上下两半（AND / XOR），高度要除以 2。
            height: if color.is_invalid() {
                bitmap.bmHeight as u32 / 2
            } else {
                bitmap.bmHeight as u32
            },
            hot_x: info.xHotspot as i32,
            hot_y: info.yHotspot as i32,
        })
    }
}

/// 指针图案与本帧的交集：`(帧内左上角 x, y, 宽, 高)`；完全在帧外 → `None`。
fn cursor_clip(
    frame_w: u32,
    frame_h: u32,
    geometry: &CursorGeometry,
    left: i32,
    top: i32,
) -> Option<(usize, usize, usize, usize)> {
    let x0 = left.max(0) as usize;
    let y0 = top.max(0) as usize;
    let x1 = (left + geometry.width as i32).min(frame_w as i32).max(0) as usize;
    let y1 = (top + geometry.height as i32).min(frame_h as i32).max(0) as usize;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some((x0, y0, x1 - x0, y1 - y0))
}

/// 把指针画进一帧 BGRA（**原位**）。
///
/// 只在指针盖住的那一小块上开一张 32 位 DIB：把这一块像素拷进去、`DrawIconEx`
/// 画上去、再拷回来 —— 4K 一帧 33 MB，不能为了画一个 32×32 的指针整帧过一遍 GDI。
/// DI_NORMAL 会按图案自带的 alpha 混合，彩色 / 单色指针都对。
fn draw_cursor(
    data: &mut [u8],
    frame_w: u32,
    frame_h: u32,
    geometry: CursorGeometry,
    left: i32,
    top: i32,
) -> Result<()> {
    let Some((x, y, w, h)) = cursor_clip(frame_w, frame_h, &geometry, left, top) else {
        return Ok(());
    };
    let stride = frame_w as usize * 4;
    let row = w * 4;
    // SAFETY: 下面每个 GDI 调用都检查返回值，失败就原样返回，帧内容不会被动过。
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                // 负高度 = 自上而下，和帧的行序一致。
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|err| Error::Other(format!("建指针画布失败：{err}")))?;
        let _guard = GdiObject(dib.into());
        if bits.is_null() {
            return Err(Error::Other("指针画布没有像素".to_string()));
        }
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.is_invalid() {
            return Err(Error::Other("建指针画布的 DC 失败".to_string()));
        }
        let _dc_guard = DcGuard(mem_dc);
        let old = SelectObject(mem_dc, dib.into());
        // SAFETY: `bits` 指向 `w × h × 4` 字节（32 位 DIB 每行天然 4 字节对齐）。
        let canvas = std::slice::from_raw_parts_mut(bits as *mut u8, row * h);
        for line in 0..h {
            let src = (y + line) * stride + x * 4;
            canvas[line * row..line * row + row].copy_from_slice(&data[src..src + row]);
        }
        // 画在「被裁掉的部分落在画布外」的位置：越界裁剪交给 GDI。
        let _ = DrawIconEx(
            mem_dc,
            left - x as i32,
            top - y as i32,
            HICON(geometry.handle as *mut core::ffi::c_void),
            0,
            0,
            0,
            None,
            DI_NORMAL,
        );
        // GDI 是批量执行的：读回像素之前先冲掉。
        let _ = GdiFlush();
        for line in 0..h {
            let dst = (y + line) * stride + x * 4;
            data[dst..dst + row].copy_from_slice(&canvas[line * row..line * row + row]);
        }
        SelectObject(mem_dc, old);
    }
    Ok(())
}

/// 取光标图案的 RGBA 像素（行优先）。
///
/// 返回 `(宽, 高, 热点 x, 热点 y, RGBA)`。
///
/// **彩色光标**（现代 Windows 的默认箭头就是 32 位带 alpha 的彩色光标）：
/// `GetIconInfo` 给的彩色位图就是图案本身的 ARGB —— 直接读它的像素。
///
/// **单色光标**（老式）：没有彩色位图，只有 1 位掩码（上下两半分别是 AND / XOR 平面），
/// 按经典规则还原成黑白不透明像素。
fn cursor_bitmap_rgba(handle: usize) -> Option<(u32, u32, i32, i32, Vec<u8>)> {
    // SAFETY: 句柄来自 `GetCursorInfo`（或测试里的 `LoadCursor`），是有效的光标句柄。
    unsafe {
        let mut info = ICONINFO::default();
        let icon = HICON(handle as *mut core::ffi::c_void);
        if GetIconInfo(icon, &mut info).is_err() {
            return None;
        }
        let (mask, color) = (info.hbmMask, info.hbmColor);
        let hot_x = info.xHotspot as i32;
        let hot_y = info.yHotspot as i32;
        let result = if !color.is_invalid() {
            color_cursor_rgba(color)
        } else {
            mono_cursor_rgba(mask)
        };
        // `GetIconInfo` 创建的位图归我们 —— 用完必须删。
        if !mask.is_invalid() {
            let _ = DeleteObject(mask.into());
        }
        if !color.is_invalid() {
            let _ = DeleteObject(color.into());
        }
        result.map(|(width, height, rgba)| (width, height, hot_x, hot_y, rgba))
    }
}

/// 问一块位图的宽高。
fn bitmap_size(hbm: HBITMAP) -> Option<(u32, u32)> {
    let mut bitmap = BITMAP::default();
    // SAFETY: `hbm` 是有效的位图句柄，`bitmap` 按 `BITMAP` 大小分配。
    let counted = unsafe {
        GetObjectW(
            hbm.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some((&mut bitmap as *mut BITMAP).cast()),
        ) > 0
    };
    if !counted || bitmap.bmWidth <= 0 || bitmap.bmHeight <= 0 {
        return None;
    }
    Some((bitmap.bmWidth as u32, bitmap.bmHeight as u32))
}

/// 读一块位图的像素（32 位 BGRA，自上而下）。
///
/// `GetIconInfo` 给的位图是**设备相关位图**（`bmBits` 是空的）—— 读不到裸指针，
/// 只能靠 `GetDIBits` 拷进自己的缓冲。
fn dib_bgra(hbm: HBITMAP, width: i32, height: i32) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Gdi::{GetDC, GetDIBits, ReleaseDC};
    let mut data = vec![0u8; (width as usize) * (height as usize) * 4];
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // 负高度 = 自上而下，和帧的行序一致。
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: 缓冲按 `width * height * 4` 分配，`bmi` 按 32 位 BI_RGB 填好。
    let lines = unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let lines = GetDIBits(
            screen_dc,
            hbm,
            0,
            height as u32,
            Some(data.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = ReleaseDC(None, screen_dc);
        lines
    };
    if lines == 0 {
        return None;
    }
    Some(data)
}

/// 彩色光标的图案像素（RGBA）。
///
/// 彩色位图就是图案本身的 ARGB —— 读出来交换 R 与 B 才是 RGBA。
fn color_cursor_rgba(color: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let (width, height) = bitmap_size(color)?;
    let mut rgba = dib_bgra(color, width as i32, height as i32)?;
    bgra_to_rgba(&mut rgba);
    Some((width, height, rgba))
}

/// 单色光标的图案像素（RGBA）。
///
/// 单色光标的掩码位图**高度是光标高度的两倍**：上半是 AND 平面、下半是 XOR 平面。
/// 经典还原规则：AND 位为 0 的像素透明；AND 位为 1 的像素不透明，
/// XOR 位为 1 是白色、为 0 是黑色。
fn mono_cursor_rgba(mask: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let (width, full_height) = bitmap_size(mask)?;
    if full_height % 2 != 0 {
        return None;
    }
    let half = (full_height / 2) as usize;
    // 1 位掩码读成 32 位：每个像素是 0x00000000 或 0xFFFFFFFF（位被展开到各通道）。
    let plane = dib_bgra(mask, width as i32, full_height as i32)?;
    let stride = (width as usize) * 4;
    let mut rgba = Vec::with_capacity((width as usize) * half * 4);
    for row in 0..half {
        // 自上而下：AND 平面在上半、XOR 平面在下半。
        let and_row = &plane[row * stride..row * stride + stride];
        let xor_row = &plane[(half + row) * stride..(half + row) * stride + stride];
        for column in 0..width as usize {
            let and_bit = and_row[column * 4] != 0;
            let xor_bit = xor_row[column * 4] != 0;
            if !and_bit {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else if !xor_bit {
                rgba.extend_from_slice(&[0, 0, 0, 255]);
            } else {
                rgba.extend_from_slice(&[255, 255, 255, 255]);
            }
        }
    }
    Some((width, half as u32, rgba))
}

/// **BGRA → RGBA**：交换 R 与 B 两个通道（纯函数，测试直接钉住）。
fn bgra_to_rgba(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

/// 退出作用域时删掉一个 GDI 位图。
struct GdiObject(HGDIOBJ);

impl Drop for GdiObject {
    fn drop(&mut self) {
        // SAFETY: 句柄由 `CreateDIBSection` 返回且只在这里删一次。
        unsafe {
            let _ = DeleteObject(self.0);
        }
    }
}

/// 退出作用域时删掉一个内存 DC。
struct DcGuard(HDC);

impl Drop for DcGuard {
    fn drop(&mut self) {
        // SAFETY: 句柄由 `CreateCompatibleDC` 返回且只在这里删一次。
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

/// GDI `BitBlt` 兜底抓屏：即使屏幕 100% 静止也能立刻读出当前桌面像素（含光标）。
fn capture_gdi(mon: &MonitorInfo) -> Result<RawFrame> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
        CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC,
        SRCCOPY, SelectObject,
    };
    let width = mon.w.max(1) as i32;
    let height = mon.h.max(1) as i32;
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err(Error::Other("GetDC(桌面) 失败".to_string()));
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return Err(Error::Other("CreateCompatibleDC 失败".to_string()));
        }
        let bitmap = CreateCompatibleBitmap(screen_dc, width, height);
        if bitmap.is_invalid() {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return Err(Error::Other("CreateCompatibleBitmap 失败".to_string()));
        }
        let old = SelectObject(mem_dc, bitmap.into());
        let blt_ok = BitBlt(
            mem_dc,
            0,
            0,
            width,
            height,
            Some(screen_dc),
            mon.x,
            mon.y,
            SRCCOPY | CAPTUREBLT,
        );
        if let Err(err) = blt_ok {
            let _ = SelectObject(mem_dc, old);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return Err(Error::Other(format!("GDI BitBlt 失败：{err}")));
        }
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // 负高度表示 top-down 位图（第 0 行在顶部，无需上下翻转）。
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut data = vec![0u8; (width as usize) * (height as usize) * 4];
        let lines = GetDIBits(
            mem_dc,
            bitmap,
            0,
            height as u32,
            Some(data.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = SelectObject(mem_dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        if lines == 0 {
            return Err(Error::Other("GDI GetDIBits 失败".to_string()));
        }
        Ok(RawFrame {
            width: width as u32,
            height: height as u32,
            data,
        })
    }
}

/// 输出枚举结果：显示器信息（物理像素）、各显示器在桌面坐标系的矩形、可复制的 (适配器, 输出) 对。
type EnumeratedOutputs = (
    Vec<MonitorInfo>,
    Vec<(i32, i32, i32, i32)>,
    Vec<(IDXGIAdapter1, IDXGIOutput)>,
);

/// **枚举不到输出时的兼容器**：用 Win32 的 `EnumDisplayMonitors` 拿显示器矩形。
///
/// **为什么要它**：DXGI 的枚举依赖 `IDXGIFactory`，在某些会话状态
/// （会话刚切换、锁屏恢复、虚拟机切换显卡）下会**瞬时枚举不到任何输出**。
/// 而枚举不到输出 = **整个串流会话直接死掉**（主控端看到「握手时直接断开」）。
///
/// GDI 的 `BitBlt` 只需要**显示器矩形**，不需要 DXGI 的输出对象 ——
/// 所以用 Win32 的显示器枚举做兼容器，**画面能出来**（比 DXGI 慢一个数量级，
/// 但比「整个会话死掉」强得多）。
///
/// **返回 `None`** = 连 Win32 显示器都枚举不到（真的没有交互桌面）。
fn enumerate_monitors_fallback() -> Option<Vec<MonitorInfo>> {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
    };

    /// 回调要往里塞的上下文（用 `LPARAM` 传指针 —— Win32 回调不能捕获环境）。
    struct Ctx {
        monitors: Vec<MonitorInfo>,
    }

    unsafe extern "system" fn callback(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> windows::core::BOOL {
        // **指针只在这次调用期间有效**（栈上的 `Ctx`）⇒ 这里解引用是安全的。
        let Some(ctx) = (unsafe { (data.0 as *mut Ctx).as_mut() }) else {
            return windows::core::BOOL(0);
        };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hmonitor, &mut info) }.as_bool() {
            let rc = info.rcMonitor;
            let w = (rc.right - rc.left).max(1);
            let h = (rc.bottom - rc.top).max(1);
            ctx.monitors.push(MonitorInfo {
                id: ctx.monitors.len() as u32,
                x: rc.left,
                y: rc.top,
                w: w as u32,
                h: h as u32,
            });
        }
        windows::core::BOOL(1)
    }

    unsafe {
        let mut ctx = Ctx {
            monitors: Vec::new(),
        };
        let data = LPARAM(&mut ctx as *mut Ctx as isize);
        let ok = EnumDisplayMonitors(None, None, Some(callback), data);
        if !ok.as_bool() {
            return None;
        }
        // **一块都没有** ⇒ 这个会话压根没有交互桌面（服务会话 / 无头会话）。
        if ctx.monitors.is_empty() {
            return None;
        }
        Some(ctx.monitors)
    }
}

/// 枚举所有硬件适配器的连接输出（**带重试**）。
///
/// **为什么要重试**：DXGI 的枚举在**会话切换 / 锁屏 / 显示器热插拔**时会瞬时失败
/// （枚举到一个都没有）。而枚举失败 = **整个串流会话直接死掉**
/// （主控端看到的是「握手时直接断开连接」）—— 一次瞬时抖动就废掉一整场远程桌面。
///
/// 真机踩过：连着几场会话都正常，某一次会话开始时枚举空了，
/// 之后每一场都直接死掉（看起来像「对方版本太旧」）。
///
/// **重试节奏**：共 5 次、每次隔 200ms（合计约 1 秒）——
/// 覆盖住「会话刚切换完、DXGI 还没恢复」那个窗口。
async fn enumerate_outputs_with_retry() -> Result<EnumeratedOutputs> {
    const ATTEMPTS: usize = 5;
    const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(200);
    let mut last = None;
    for attempt in 0..ATTEMPTS {
        match enumerate_outputs() {
            Ok(outputs) if !outputs.2.is_empty() => return Ok(outputs),
            Ok(outputs) => {
                last = Some(outputs);
                tracing::warn!(
                    "DXGI 枚举不到输出（第 {} 次，共 {} 次）",
                    attempt + 1,
                    ATTEMPTS
                );
            }
            Err(err) => {
                tracing::warn!(
                    "DXGI 枚举失败（第 {} 次，共 {} 次）：{err}",
                    attempt + 1,
                    ATTEMPTS
                );
                last = None;
            }
        }
        if attempt + 1 < ATTEMPTS {
            tokio::time::sleep(RETRY_DELAY).await;
        }
    }
    // **重试全失败**：把最后一次的（空）枚举结果交回去，
    // 让调用方按「枚举不到输出」处理（错误信息里点明会话上下文的可能）。
    Ok(last.unwrap_or_else(|| (Vec::new(), Vec::new(), Vec::new())))
}

/// 枚举所有硬件适配器的连接输出。
fn enumerate_outputs() -> Result<EnumeratedOutputs> {
    let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory1() }
        .map_err(|err| Error::Other(format!("建 DXGI 工厂失败：{err}")))?;
    let mut monitors = Vec::new();
    let mut desktop_rects = Vec::new();
    let mut candidates: Vec<(IDXGIAdapter1, IDXGIOutput)> = Vec::new();
    for adapter_index in 0..8u32 {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(adapter_index) }) else {
            break;
        };
        for output_index in 0..8u32 {
            let Ok(output) = (unsafe { adapter.EnumOutputs(output_index) }) else {
                break;
            };
            let desc = unsafe { output.GetDesc() }.unwrap_or_default();
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            let rect = desc.DesktopCoordinates;
            let dw = rect.right - rect.left;
            let dh = rect.bottom - rect.top;
            if dw <= 0 || dh <= 0 {
                continue;
            }
            let id = monitors.len() as u32;
            monitors.push(MonitorInfo {
                id,
                x: rect.left,
                y: rect.top,
                w: dw as u32,
                h: dh as u32,
            });
            desktop_rects.push((rect.left, rect.top, dw, dh));
            candidates.push((adapter.clone(), output));
        }
    }
    Ok((monitors, desktop_rects, candidates))
}

/// 建 D3D11 设备与上下文。
///
/// **Win32 硬性规定**：`adapter` 非空时驱动类型**必须**传 `D3D_DRIVER_TYPE_UNKNOWN`，
/// 传 `D3D_DRIVER_TYPE_HARDWARE` 会直接返回 `E_INVALIDARG (0x80070057)`！
fn create_device(adapter: Option<&IDXGIAdapter1>) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let adapter_param: Option<windows::Win32::Graphics::Dxgi::IDXGIAdapter> = match adapter {
        Some(a) => Some(
            a.cast()
                .map_err(|err| Error::Other(format!("拿 DXGI 适配器接口失败：{err}")))?,
        ),
        None => None,
    };
    let driver_type = if adapter_param.is_some() {
        D3D_DRIVER_TYPE_UNKNOWN
    } else {
        D3D_DRIVER_TYPE_HARDWARE
    };
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    unsafe {
        D3D11CreateDevice(
            adapter_param.as_ref(),
            driver_type,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|err| Error::Other(format!("建 D3D 设备失败：{err}")))?;
    let device = device.ok_or_else(|| Error::Other("D3D 设备是空的".to_string()))?;
    let context = context.ok_or_else(|| Error::Other("D3D 设备上下文是空的".to_string()))?;
    Ok((device, context))
}

/// 只在测试里用的构造与访问口。
#[cfg(test)]
impl WindowsCapturer {
    /// 造一个测试用抓屏器（不做真实的 DXGI 初始化）。
    pub fn for_test(rects: Vec<(i32, i32, i32, i32)>, selected: usize) -> Self {
        Self {
            selected_index: selected,
            duplication: None,
            context: None,
            device: None,
            staging: None,
            monitors: Vec::new(),
            desktop_rects: rects,
            last: None,
            drawn: None,
            cursor_geometry: None,
            cursor_in_frame: true,
            last_recreate_attempt: None,
            dxgi_degraded: true,
            last_dxgi_log: None,
            last_recreate_error: None,
            _slot: None,
        }
    }

    /// 暴露 `compose` 给测试。
    pub fn compose_for_test(&mut self, clean: RawFrame) -> RawFrame {
        self.compose(clean)
    }

    /// 暴露缓存的底图。
    pub fn last_for_test(&self) -> Option<&RawFrame> {
        self.last.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use windows::Win32::UI::WindowsAndMessaging::{IDC_ARROW, LoadCursorW};

    fn geometry(width: u32, height: u32) -> CursorGeometry {
        CursorGeometry {
            handle: 0,
            width,
            height,
            hot_x: 0,
            hot_y: 0,
        }
    }

    /// 指针越界时只画交集；完全在帧外就什么都不画。
    #[test]
    fn 指针裁剪() {
        let cursor = geometry(32, 32);
        assert_eq!(
            cursor_clip(100, 80, &cursor, 10, 20),
            Some((10, 20, 32, 32))
        );
        // 左上角超出帧。
        assert_eq!(cursor_clip(100, 80, &cursor, -8, -4), Some((0, 0, 24, 28)));
        // 右下角超出帧。
        assert_eq!(
            cursor_clip(100, 80, &cursor, 90, 70),
            Some((90, 70, 10, 10))
        );
        // 完全在帧外（四个方向）。
        assert_eq!(cursor_clip(100, 80, &cursor, -32, 10), None);
        assert_eq!(cursor_clip(100, 80, &cursor, 100, 10), None);
        assert_eq!(cursor_clip(100, 80, &cursor, 10, -32), None);
        assert_eq!(cursor_clip(100, 80, &cursor, 10, 80), None);
    }

    /// 系统箭头光标（任何会话里都能加载）。
    fn arrow() -> Option<CursorGeometry> {
        // SAFETY: `IDC_ARROW` 是系统预定义光标。
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.ok()?;
        if cursor.is_invalid() {
            return None;
        }
        cursor_geometry(cursor.0 as usize)
    }

    fn frame(width: u32, height: u32) -> Vec<u8> {
        // 挑一个既不是黑也不是白的底色，指针画上去一定看得出变化。
        core::iter::repeat_n([200u8, 120, 60, 255], (width * height) as usize)
            .flatten()
            .collect()
    }

    /// 改动过的像素里，落在矩形 `inside` 之外的有几个。
    fn changed_outside(
        before: &[u8],
        after: &[u8],
        width: usize,
        inside: (usize, usize, usize, usize),
    ) -> (usize, usize) {
        let (mut inside_changed, mut outside_changed) = (0, 0);
        for (index, (old, new)) in before
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after.as_chunks::<4>().0)
            .enumerate()
        {
            if old == new {
                continue;
            }
            let (x, y) = (index % width, index / width);
            let within = x >= inside.0
                && y >= inside.1
                && x < inside.0 + inside.2
                && y < inside.1 + inside.3;
            if within {
                inside_changed += 1;
            } else {
                outside_changed += 1;
            }
        }
        (inside_changed, outside_changed)
    }

    /// **回归：指针要真的画进帧里，而且只动画到的那一小块。**
    ///
    /// 以前指针靠 DXGI 的指针信息合成，屏幕静止时一个像素都送不出去 ——
    /// 主控端又把自己的指针藏了，看起来就是「没有鼠标但点得到」。
    #[test]
    fn 系统箭头能画进帧里_且只动指针盖住的像素() {
        let Some(cursor) = arrow() else {
            eprintln!("这个环境加载不了系统光标，跳过");
            return;
        };
        let (w, h) = (64u32, 64u32);
        let before = frame(w, h);
        let mut data = before.clone();
        draw_cursor(&mut data, w, h, cursor, 20, 10).expect("画指针");
        let (inside, outside) = changed_outside(
            &before,
            &data,
            w as usize,
            (20, 10, cursor.width as usize, cursor.height as usize),
        );
        assert!(inside > 10, "指针区域几乎没有像素变化：{inside}");
        assert_eq!(outside, 0, "指针没盖住的像素被动了");

        // 贴着左上角（一半在帧外）：只画交集，不能越界、不能崩。
        let mut data = before.clone();
        draw_cursor(&mut data, w, h, cursor, -8, -8).expect("画指针");
        let (_, outside) = changed_outside(
            &before,
            &data,
            w as usize,
            (
                0,
                0,
                (cursor.width as i32 - 8).max(0) as usize,
                (cursor.height as i32 - 8).max(0) as usize,
            ),
        );
        assert_eq!(outside, 0);
        assert_ne!(&data[..], &before[..], "露在帧里的那一半要画出来");

        // 完全在帧外：帧原样不动。
        let mut data = before.clone();
        draw_cursor(&mut data, w, h, cursor, 100, 100).expect("画指针");
        assert_eq!(&data[..], &before[..]);
    }

    /// `WAIT_TIMEOUT` 是「屏幕静止」，`ACCESS_LOST` 要重建，其它错误必须丢掉复制对象。
    #[test]
    fn dxgi_错误处置表() {
        assert_eq!(dxgi_action(DXGI_ERROR_WAIT_TIMEOUT), DxgiAction::Static);
        assert_eq!(dxgi_action(DXGI_ERROR_ACCESS_LOST), DxgiAction::Recreate);
        // `DXGI_ERROR_INVALID_CALL`：桌面切走后取帧一直报的就是它。
        assert_eq!(
            dxgi_action(windows::core::HRESULT::from_win32(0x887A_0001)),
            DxgiAction::Drop
        );
    }

    /// **回归：DXGI 名额同时只给一个抓屏器**（同进程同显示器只能有一个复制对象）。
    ///
    /// 以前会话结束后旧抓屏器还占着复制对象，新会话一上来就报 `0x80070057`。
    #[tokio::test]
    async fn dxgi_名额同时只给一个抓屏器_释放后才能建下一个() {
        // **独占 GPU**：别和硬编用例并行（两边会互相踢掉）。
        let _guard = crate::desktop_host::HW_TEST_LOCK.lock().await;
        let first = WindowsCapturer::with_monitor(None)
            .await
            .expect("建第一个抓屏器");
        let second = tokio::time::timeout(
            Duration::from_millis(300),
            WindowsCapturer::with_monitor(None),
        )
        .await;
        assert!(second.is_err(), "第一个还活着，第二个不该拿到名额");
        drop(first);
        let second =
            tokio::time::timeout(Duration::from_secs(2), WindowsCapturer::with_monitor(None))
                .await
                .expect("第一个释放后名额要能拿到")
                .expect("建第二个抓屏器");
        assert!(!second.monitors().is_empty());
    }

    #[tokio::test]
    async fn 交互桌面下能初始化抓屏器并抓出首帧() {
        // **独占 GPU**：别和硬编用例并行（两边会互相踢掉）。
        let _guard = crate::desktop_host::HW_TEST_LOCK.lock().await;
        let mut capturer = match WindowsCapturer::with_monitor(None).await {
            Ok(capturer) => capturer,
            Err(err) => {
                let text = err.to_string();
                if text.contains("没有找到显示器") || text.contains("0x80070005") {
                    eprintln!("跳过无交互桌面的 CI 环境：{text}");
                    return;
                }
                panic!("初始化 WindowsCapturer 失败：{text}");
            }
        };
        assert!(!capturer.monitors().is_empty(), "至少要枚举出一块显示器");
        let frame = match capturer.capture() {
            Ok(frame) => frame,
            Err(err) => {
                let text = err.to_string();
                // 锁屏 / 安全桌面上 DXGI 与 GDI 都拿不到（句柄无效 / 拒绝访问）——
                // 这不是代码问题，是这台机器此刻的状态。
                if text.contains("0x80070006")
                    || text.contains("0x80070005")
                    || text.contains("DXGI")
                {
                    eprintln!("跳过（桌面不可访问，可能锁屏中）：{text}");
                    return;
                }
                panic!("真实桌面应该能抓出第一帧画面：{text}");
            }
        };
        assert!(frame.width > 0 && frame.height > 0);
        assert_eq!(
            frame.data.len(),
            (frame.width as usize) * (frame.height as usize) * 4
        );
        // 连续抓第 2 帧（验证 ReleaseFrame 没有漏调导致 0x887A0001）。
        let frame2 = capturer.capture().expect("连续抓第二帧也必须成功");
        assert_eq!(frame2.width, frame.width);
        assert_eq!(frame2.height, frame.height);
        println!(
            "实机抓屏验证通过：{}x{}（共 {} 块显示器，DXGI={}）",
            frame.width,
            frame.height,
            capturer.monitors().len(),
            capturer.duplication.is_some()
        );
        // **单帧抓屏耗时**：DXGI 拿不到时 GDI 兜底就是主力路径，
        // 它的耗时直接决定被控端的帧率上限 —— 要能一眼看见。
        //
        // **抓不到不算失败**（CI 上没有交互桌面）：这里只量耗时。
        let rounds = 10;
        let started = std::time::Instant::now();
        for _ in 0..rounds {
            let _ = capturer.capture();
        }
        println!(
            "抓屏单帧均值：{:.1} ms（连续 {rounds} 帧）",
            started.elapsed().as_secs_f64() * 1000.0 / rounds as f64
        );
    }

    /// 造一个测试用抓屏器（不做真实的 DXGI 初始化）。
    fn test_capturer(cursor_in_frame: bool) -> WindowsCapturer {
        let mut capturer = WindowsCapturer::for_test(vec![(0, 0, 4, 4)], 0);
        capturer.set_cursor_in_frame(cursor_in_frame);
        capturer
    }

    /// **光标独立通道：光标不进画面。**
    #[test]
    fn 光标不烤进帧时_输出就是干净底图() {
        let clean = RawFrame {
            width: 4,
            height: 4,
            data: vec![0u8; 4 * 4 * 4],
        };
        let mut capturer = test_capturer(false);
        let out = capturer.compose_for_test(clean.clone());
        assert_eq!(out.data, clean.data, "光标不该被画进帧");
    }

    #[test]
    fn 光标不烤进帧时_底图也不被污染() {
        let clean = RawFrame {
            width: 4,
            height: 4,
            data: vec![0u8; 4 * 4 * 4],
        };
        let mut capturer = test_capturer(false);
        let _ = capturer.compose_for_test(clean.clone());
        let cached = capturer.last_for_test().expect("有缓存帧");
        assert_eq!(cached.data, clean.data, "缓存的底图不能含光标");
    }

    #[test]
    fn 光标烤进帧时_底图缓存仍然干净() {
        let clean = RawFrame {
            width: 4,
            height: 4,
            data: vec![0u8; 4 * 4 * 4],
        };
        let mut capturer = test_capturer(true);
        let _ = capturer.compose_for_test(clean.clone());
        let cached = capturer.last_for_test().expect("有缓存帧");
        assert_eq!(cached.data, clean.data, "缓存的底图不能含光标");
    }

    /// **BGRA → RGBA 要交换红蓝通道。**
    #[test]
    fn bgra_转_rgba_要交换红蓝通道() {
        let mut pixels = vec![0u8; 8];
        pixels[0..4].copy_from_slice(&[10, 20, 30, 40]);
        pixels[4..8].copy_from_slice(&[50, 60, 70, 80]);
        bgra_to_rgba(&mut pixels);
        assert_eq!(&pixels[0..4], &[30, 20, 10, 40]);
        assert_eq!(&pixels[4..8], &[70, 60, 50, 80]);
    }

    /// **回归：系统光标图案能取出 RGBA。**
    ///
    /// 取的是**图案本身**的像素（带 alpha），不是屏幕上画过的那一块 ——
    /// 主控端要拿它一比一还原远端光标。
    #[test]
    fn 系统光标能取出_rgba_图案() {
        let Some(cursor) = arrow() else {
            eprintln!("这个环境加载不了系统光标，跳过");
            return;
        };
        let (width, height, hot_x, hot_y, rgba) =
            cursor_bitmap_rgba(cursor.handle).expect("取出光标图案");
        assert!(width > 0 && height > 0);
        assert_eq!(rgba.len(), (width as usize) * (height as usize) * 4);
        assert!(
            (hot_x as u32) < width && (hot_y as u32) < height,
            "热点 ({hot_x}, {hot_y}) 应该在 {width}x{height} 的图案里"
        );
        assert!(
            rgba.as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0),
            "光标图案全是透明的 —— 远端会看不到光标"
        );
    }
}
