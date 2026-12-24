//! 桌面端的**被控宿主**：抓屏 → 编码 → 送进本地桥。
//!
//! ## 为什么在桌面端进程里做
//!
//! 守护进程跑在 **Session 0**（Windows 的服务）/ 无图形会话（Linux 的 systemd）
//! / root（macOS 的 LaunchDaemon）—— 在那儿抓屏拿到的是**黑屏**，
//! 输入也注入不到用户的交互桌面。所以抓屏、编码、注入**全在桌面端进程**，
//! 它跑在**用户的会话里、用普通用户权限**。
//!
//! ## 管线
//!
//! ```text
//! Capturer（平台实现，DXGI / XShm / CoreDisplay）
//!   → RawFrame（BGRA）
//!   → bgra_to_i420_scaled（纯函数，整数定点运算 + 按协商分辨率等比下采样）
//!   → Encoder（OpenH264）
//!   → EncodedFrame（H.264 Annex-B，关键帧必带 SPS/PPS）
//!   → 帧协议 → 本地回环桥 → 守护进程 → QUIC 流
//! ```

use meshlink_core::error::Result;

#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "macos")]
mod macos;

pub mod host;
pub mod inject;
pub mod register;
pub mod secure;
pub mod writer;

/// **硬件资源测试锁**（DXGI 复制对象 / Media Foundation 硬编）。
///
/// 这两类测试都要**独占**同一块 GPU 的资源，并行跑会互相踢掉
/// （症状：名额测试拿不到复制对象、硬编测试建不出编码器 —— 随机挂，串行跑全绿）。
/// 用一把全局锁把它们错开。
///
/// 同步用例用 [`tokio::sync::Mutex::blocking_lock`]，异步用例用 `lock().await`。
#[cfg(test)]
pub static HW_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 一个显示器的位置与大小。
pub use meshlink_core::desktop::negotiate::MonitorInfo;

/// **锁屏**（断线自动锁屏用）。
///
/// **只锁屏**：不注销、不关机、不重启 —— 那是另一个量级的操作。
///
/// Windows 用 `LockWorkStation`；其它平台**不支持**（返回 `false`），
/// 降级而不是崩溃。
#[cfg(target_os = "windows")]
pub fn lock_workstation() -> bool {
    // SAFETY: `LockWorkStation` 没有参数，也没有前置条件。
    unsafe { ::windows::Win32::System::Shutdown::LockWorkStation().is_ok() }
}

/// **锁屏**（非 Windows 平台：不支持，返回 `false`）。
#[cfg(not(target_os = "windows"))]
pub fn lock_workstation() -> bool {
    false
}

/// 一帧原始画面（**BGRA**，每像素 4 字节）。
#[derive(Debug, Clone)]
pub struct RawFrame {
    /// 宽度（像素）。
    pub width: u32,
    /// 高度（像素）。
    pub height: u32,
    /// BGRA 像素数据（长度 = 宽 × 高 × 4）。
    pub data: Vec<u8>,
}

/// **光标状态**（热点位置 + 形状标识）。
///
/// **热点位置** = 鼠标指针尖在**被控端显示器**坐标系里的位置（相对显示器左上角）。
///
/// 为什么记热点而不是「图案左上角」：主控端拿到位置后要按形状的热点偏移摆放图案，
/// 用户看到的才是指针尖落在正确的点上。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorSample {
    /// 热点 X（相对本显示器左上角）。
    pub x: i32,
    /// 热点 Y（相对本显示器左上角）。
    pub y: i32,
    /// 形状标识（Windows 上是 GDI 句柄；换了这个值就是换了形状）。
    pub shape_handle: usize,
}

/// **光标图案的位图**（RGBA 原始像素 + 热点偏移）。
///
/// 被控端把远端光标的图案**一比一**传给主控端 —— 主控端不再用自己的系统箭头
/// 冒充远端光标（「远端是手型、本地还是箭头」的违和感就是这么来的）。
#[derive(Debug, Clone)]
pub struct CursorShapeInfo {
    /// 形状标识（与 CursorSample::shape_handle 对应）。
    pub handle: usize,
    /// 图案宽（像素）。
    pub width: u32,
    /// 图案高（像素）。
    pub height: u32,
    /// 热点 X（图案内的像素坐标）。
    pub hot_x: i32,
    /// 热点 Y（图案内的像素坐标）。
    pub hot_y: i32,
    /// RGBA 像素，行优先，长度 = width * height * 4。
    pub rgba: Vec<u8>,
}

/// 一帧的**色度格式**（NV12：Y 平面 + 交错的 UV 平面）。
///
/// **硬编码 MFT 要的是 NV12**（`MFVideoFormat_NV12`）——
/// 它是单平面半采样，交错比 I420 少一半的带宽。
#[derive(Debug, Clone)]
pub struct Nv12Frame {
    /// 宽度（像素，偶数）。
    pub width: u32,
    /// 高度（像素，偶数）。
    pub height: u32,
    /// Y 平面（宽 × 高，**行跨度就是宽**，没有 padding）。
    pub y: Vec<u8>,
    /// UV 平面（宽/2 × 高/2 × 2，**交错的 U、V**）。
    pub uv: Vec<u8>,
}

/// 一帧的**色度格式**（I420）。
#[derive(Debug, Clone)]
pub struct I420Frame {
    /// 宽度（像素，偶数）。
    pub width: u32,
    /// 高度（像素，偶数）。
    pub height: u32,
    /// Y 平面（宽 × 高）。
    pub y: Vec<u8>,
    /// U 平面（宽/2 × 高/2）。
    pub u: Vec<u8>,
    /// V 平面（宽/2 × 高/2）。
    pub v: Vec<u8>,
}

/// 编码后的一帧（**H.264 Annex-B**）。
#[derive(Debug, Clone)]
pub struct EncodedFrame {
    /// 采集时间戳（单调时钟的微秒数）。
    pub pts_us: u64,
    /// 是不是关键帧。
    pub keyframe: bool,
    /// 码流。
    pub data: Vec<u8>,
}

/// 抓屏（平台实现）。
pub trait Capturer: Send {
    /// 本机有几个显示器。
    fn monitors(&self) -> Vec<MonitorInfo>;
    /// 当前被采集的显示器信息。
    fn active_monitor(&self) -> Option<MonitorInfo> {
        self.monitors().into_iter().next()
    }
    /// 当前被采集显示器在系统桌面坐标系中的矩形 `(x, y, w, h)`（鼠标注入映射用）。
    fn desktop_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        self.active_monitor()
            .map(|m| (m.x, m.y, m.w as i32, m.h as i32))
    }
    /// 抓一帧。
    fn capture(&mut self) -> Result<RawFrame>;
    /// 抓一帧**新**画面：画面没变（屏幕静止）时返回 `Ok(None)`，调用方不用再编码。
    ///
    /// 默认总是当新帧（Linux / macOS 的实现没有「有没有新帧」的信息）。
    fn capture_fresh(&mut self, timeout_ms: u32) -> Result<Option<RawFrame>> {
        let _ = timeout_ms;
        self.capture().map(Some)
    }

    /// **光标要不要烤进帧**。
    ///
    /// 默认 `true` = 老行为（光标画进画面，光标一动就是一次整帧重编码 ——
    /// 这正是「光标卡顿」的根因）。
    ///
    /// 协商了 `CURSOR_CHANNEL` 的被控端要设成 `false`：光标不进画面，
    /// 单独走 `CursorState` 帧。未协商的老对端保持 `true`。
    fn set_cursor_in_frame(&mut self, _value: bool) {}

    /// 取当前光标状态（热点位置 + 形状标识）。
    ///
    /// 默认 `None` = 这个平台拿不到光标。
    fn cursor_sample(&mut self) -> Option<CursorSample> {
        None
    }

    /// 取当前光标图案的 RGBA 像素。
    ///
    /// 默认 `None` = 这个平台拿不到光标图案。
    fn cursor_shape_rgba(&mut self) -> Option<CursorShapeInfo> {
        None
    }

    /// **当前用的采集方式**（给主控端的会话信息面板显示）。
    ///
    /// Windows 上是 `DXGI`（GPU 桌面复制，硬件加速）或 `GDI`（软件兜底）；
    /// 两者性能差别很大（真机：DXGI 22~38 ms/帧，GDI 214~281 ms/帧）。
    /// 其它平台暂时报一个笼统的名字。
    fn capture_method(&self) -> &'static str {
        "未知"
    }
}

/// **被控端的操作系统**（给主控端的会话信息面板显示）。
///
/// **要用户看得懂的说法**（参考同类远程桌面产品的「客户端系统」）——
/// `std::env::consts::OS` 只会给出 `windows` / `macos` / `linux`。
pub fn host_os() -> String {
    #[cfg(target_os = "windows")]
    {
        // **Windows 10 / 11 用版本号区分**（`RtlGetVersion` 拿真实的版本号）。
        // 读注册表容易（但要处理 WOW64 重定向），读系统 DLL 不用。
        let version = windows_version();
        let name = match version {
            // **Windows 11 在版本号上还是 10.0**（靠 build 号区分）——
            // 微软没改 major/minor，只看 build ≥ 22000。
            Some((10, 0)) => {
                if windows_build() >= 22000 {
                    "Windows 11"
                } else {
                    "Windows 10"
                }
            }
            Some((major, _)) if major > 10 => "Windows 11",
            Some((6, 3)) => "Windows 8.1",
            Some((6, 2)) => "Windows 8",
            Some((6, 1)) => "Windows 7",
            _ => "Windows",
        };
        let bit = if cfg!(target_pointer_width = "64") {
            " 64-bit"
        } else {
            " 32-bit"
        };
        return format!("{name}{bit}");
    }
    #[cfg(target_os = "macos")]
    {
        return format!("macOS {}", std::env::consts::ARCH);
    }
    #[cfg(target_os = "linux")]
    {
        return format!("Linux {}", std::env::consts::ARCH);
    }
    #[allow(unreachable_code)]
    {
        std::env::consts::OS.to_string()
    }
}

/// **Windows 的真实版本号**（`major, minor`）。
///
/// **为什么不用注册表**：WOW64 重定向会把 `SOFTWARE\Microsoft\Windows NT\CurrentVersion`
/// 重定向到 32 位视图，读到的版本号是假的。
/// **为什么不用 `GetVersionExW`**：它已被弃用 —— 没有 manifest 声明时
/// 会拿版本号谎报成 6.2（Win8）。
///
/// 这里直接调 `ntdll` 的 `RtlGetVersion`（系统内部但稳定的那个），
/// 动态取符号（**不用 `windows` crate 的类型** ——
/// 本模块里有个同名的子模块 `windows`，会遮蔽 crate 名）。
#[cfg(target_os = "windows")]
fn windows_version() -> Option<(u32, u32)> {
    use ::windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use ::windows::core::{PCSTR, PCWSTR};

    /// `RTL_OSVERSIONINFOW`（与 `OSVERSIONINFOW` 布局一致）。
    #[repr(C)]
    struct RtlOsVersionInfo {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
    }

    // **签名**：`NTSTATUS RtlGetVersion(PRTL_OSVERSIONINFOW)`。
    type RtlGetVersionFn = unsafe extern "system" fn(*mut RtlOsVersionInfo) -> i32;

    // `ntdll` 一定已经加载了（本进程自己就依赖它）。
    let ntdll: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    let handle = unsafe { GetModuleHandleW(PCWSTR(ntdll.as_ptr())) }.ok()?;
    // `RtlGetVersion` 是 ANSI 名字。
    let name = b"RtlGetVersion\0";
    let proc = unsafe { GetProcAddress(handle, PCSTR(name.as_ptr())) }?;
    let func: RtlGetVersionFn = unsafe { std::mem::transmute(proc) };
    let mut info = RtlOsVersionInfo {
        dw_os_version_info_size: std::mem::size_of::<RtlOsVersionInfo>() as u32,
        dw_major_version: 0,
        dw_minor_version: 0,
        dw_build_number: 0,
        dw_platform_id: 0,
        sz_csd_version: [0; 128],
    };
    // `STATUS_SUCCESS` = 0。
    let status = unsafe { func(&mut info) };
    if status == 0 {
        Some((info.dw_major_version, info.dw_minor_version))
    } else {
        None
    }
}

/// **Windows 的 build 号**（如 22631 = Win11 23H2）。
///
/// **为什么要它**：Windows 11 的 major/minor 还是 `10.0`
/// （微软没改版本号），只能靠 build 号区分（≥ 22000 是 Win11）。
#[cfg(target_os = "windows")]
fn windows_build() -> u32 {
    windows_version_full()
        .map(|(_, _, build)| build)
        .unwrap_or(0)
}

/// **Windows 的完整版本号**（`major, minor, build`）。
#[cfg(target_os = "windows")]
fn windows_version_full() -> Option<(u32, u32, u32)> {
    use ::windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use ::windows::core::{PCSTR, PCWSTR};

    /// `RTL_OSVERSIONINFOW`（与 `OSVERSIONINFOW` 布局一致）。
    #[repr(C)]
    struct RtlOsVersionInfo {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
    }

    type RtlGetVersionFn = unsafe extern "system" fn(*mut RtlOsVersionInfo) -> i32;

    let ntdll: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    let handle = unsafe { GetModuleHandleW(PCWSTR(ntdll.as_ptr())) }.ok()?;
    let name = b"RtlGetVersion\0";
    let proc = unsafe { GetProcAddress(handle, PCSTR(name.as_ptr())) }?;
    let func: RtlGetVersionFn = unsafe { std::mem::transmute(proc) };
    let mut info = RtlOsVersionInfo {
        dw_os_version_info_size: std::mem::size_of::<RtlOsVersionInfo>() as u32,
        dw_major_version: 0,
        dw_minor_version: 0,
        dw_build_number: 0,
        dw_platform_id: 0,
        sz_csd_version: [0; 128],
    };
    let status = unsafe { func(&mut info) };
    if status == 0 {
        Some((
            info.dw_major_version,
            info.dw_minor_version,
            info.dw_build_number,
        ))
    } else {
        None
    }
}

/// **被控端桌面端的版本**（给主控端的会话信息面板显示）。
pub fn host_version() -> String {
    // **Cargo 的包版本**就是应用版本（tauri 的 `version` 与它一致）。
    env!("CARGO_PKG_VERSION").to_string()
}

/// 编码（本期为 OpenH264）。
/// 编码器的**输入帧**（信封）。
///
/// **为什么要有这个信封**：软编（OpenH264）吃平面 I420，硬编（MFT）吃 NV12。
/// 工厂按编码器选转换函数，适配器只管拆信封。
#[derive(Debug, Clone, Copy)]
pub enum YuvFrame<'a> {
    /// 平面 I420（软编用）。
    I420(&'a I420Frame),
    /// NV12（硬编 MFT 用）。
    Nv12(&'a Nv12Frame),
}

/// **拥有数据的 YUV 帧**（抓屏 → 编码两级之间传这个）。
///
/// 为什么要两种格式：软编（OpenH264）吃平面 I420，硬编（MFT）吃 NV12。
/// 抓屏那一级按**当前编码器要的格式**转换，编码那一级直接喂。
#[derive(Debug, Clone)]
pub enum OwnedYuv {
    /// 平面 I420（软编用）。
    I420(I420Frame),
    /// NV12（硬编 MFT 用）。
    Nv12(Nv12Frame),
}

impl OwnedYuv {
    /// 借用版的信封（喂给 `Encoder::encode`）。
    pub fn as_frame(&self) -> YuvFrame<'_> {
        match self {
            OwnedYuv::I420(frame) => YuvFrame::I420(frame),
            OwnedYuv::Nv12(frame) => YuvFrame::Nv12(frame),
        }
    }

    /// 是不是 NV12。
    pub fn is_nv12(&self) -> bool {
        matches!(self, OwnedYuv::Nv12(_))
    }
}

impl YuvFrame<'_> {
    /// 宽（像素）。
    pub fn width(&self) -> u32 {
        match self {
            YuvFrame::I420(frame) => frame.width,
            YuvFrame::Nv12(frame) => frame.width,
        }
    }

    /// 高（像素）。
    pub fn height(&self) -> u32 {
        match self {
            YuvFrame::I420(frame) => frame.height,
            YuvFrame::Nv12(frame) => frame.height,
        }
    }
}

/// NV12 → I420（把交错的 UV 拆成两个平面）。
pub fn nv12_to_i420(frame: &Nv12Frame) -> I420Frame {
    let chroma = frame.uv.len() / 2;
    let mut u = Vec::with_capacity(chroma);
    let mut v = Vec::with_capacity(chroma);
    for index in 0..chroma {
        u.push(frame.uv[index * 2]);
        v.push(frame.uv[index * 2 + 1]);
    }
    I420Frame {
        width: frame.width,
        height: frame.height,
        y: frame.y.clone(),
        u,
        v,
    }
}

pub trait Encoder: Send {
    /// 编码一帧；若编码器本帧决定跳帧则返回 `Ok(None)`。
    fn encode(
        &mut self,
        frame: &YuvFrame<'_>,
        pts_us: u64,
        force_key: bool,
    ) -> Result<Option<EncodedFrame>>;

    /// 动态调整目标码率（比特每秒）。
    fn set_bitrate_bps(&mut self, bps: u32);

    /// 编码器的能力上限（决定协商能到多大）。
    /// 编码器的能力上限（决定协商能到多大）。
    fn caps(&self) -> meshlink_core::desktop::negotiate::EncoderCaps {
        // 软编：1080p30 是实测能稳定跑满的上限（4K 只有十几帧）。
        // 更高的分辨率只用于**显式**的显示模式切换，不参与自动跟随。
        meshlink_core::desktop::negotiate::SOFT_CAPS
    }

    /// 请求下一帧是关键帧（硬编用；软编走 `encode` 的 `force_key` 参数）。
    fn request_keyframe(&mut self) {}

    /// 这个编码器**只接受**这个尺寸的帧（宽, 高）；`None` = 不限。
    ///
    /// 硬编的尺寸在建的时候就定死了：喂一帧别的尺寸进去，MFT 会按自己的行跨度
    /// 去读那块缓冲 —— 比它小就是越界读，Intel 的 DLL 当场访问冲突、整个进程没了。
    /// 软编按帧的尺寸自动重建，所以不限。
    fn expected_size(&self) -> Option<(u32, u32)> {
        None
    }

    /// **原地改尺寸**（不重建编码器）。
    ///
    /// 返回 `true` = 改成功（**画面不黑屏**）；
    /// 返回 `false` = 改不了，调用方要重建整个编码器。
    ///
    /// **默认实现返回 `false`** —— 不支持的编码器走重建路径。
    fn try_resize(&mut self, _width: u32, _height: u32, _fps: u32) -> bool {
        false
    }

    /// **编码器标识**（`openh264` / `hw-mft:<厂商>`）——
    /// 如实报给主控端，降级后也要准。
    fn name(&self) -> &str {
        "openh264"
    }

    /// **这个编码器要 NV12 吗**（`true` = 硬编 MFT，`false` = 软编 I420）。
    ///
    /// 抓屏那一级按它决定转换格式 —— 喂错格式硬编会直接报错。
    fn wants_nv12(&self) -> bool {
        false
    }
}

/// BGRA → I420（同尺寸特例）。
pub fn bgra_to_i420(bgra: &[u8], width: u32, height: u32) -> I420Frame {
    bgra_to_i420_scaled(bgra, width, height, width, height)
}

/// **BGRA → YUV（BT.601 limited range，全整数定点）**，顺便按目标尺寸缩放。
///
/// * `Y  = (( 66*R + 129*G +  25*B + 128) >> 8) + 16`
/// * `U  = ((-38*R -  74*G + 112*B + 128) >> 8) + 128`
/// * `V  = ((112*R -  94*G -  18*B + 128) >> 8) + 128`
///
/// **limited range（H.264 默认）**：黑 = 16、白 = 235、色度中性 = 128。
/// 解码器**不配任何颜色范围**就能显示对。产 full-range 而不在 SPS 里声明
/// `video_full_range_flag`，解码器会把 0 当「低于黑」→ 整体发灰泛白（真机踩过）。
///
/// 一次遍历 2×2 宏块同时算完 4 个 Y 和 1 组 U / V；色度按 [`Chroma`] 落盘 ——
/// 软编要 I420（U、V 各一个平面），硬编要 NV12（U、V 交错），**同一份代码直接写出**，
/// 不再「先转 I420 再交错一遍」。4K 一帧 800 万像素，以前单线程要 30~45 ms，
/// 现在按行分块多线程并行。
pub fn bgra_to_i420_scaled(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> I420Frame {
    let (width, height, y, u, v) =
        convert_bgra(bgra, src_w, src_h, dst_w, dst_h, ChromaLayout::Planar);
    I420Frame {
        width,
        height,
        y,
        u,
        v,
    }
}

/// 色度在输出缓冲里的排布。
pub enum ChromaLayout {
    /// I420：U、V 各一个平面（`宽/2 × 高/2`）。
    Planar,
    /// NV12：U、V 交错在一个平面（`宽/2 × 高/2 × 2`）。
    Interleaved,
}

/// 一段输出缓冲里色度平面的可变借用（每个线程各管一段，互不相交）。
enum Chroma<'a> {
    Planar(&'a mut [u8], &'a mut [u8]),
    Interleaved(&'a mut [u8]),
}

impl Chroma<'_> {
    /// 写一个色度采样（`at` 是这一行里的第几个采样）。
    #[inline]
    fn put(&mut self, at: usize, u: u8, v: u8) {
        match self {
            Chroma::Planar(plane_u, plane_v) => {
                plane_u[at] = u;
                plane_v[at] = v;
            }
            Chroma::Interleaved(plane) => {
                plane[at * 2] = u;
                plane[at * 2 + 1] = v;
            }
        }
    }
}

/// 转换线程数的上限：再多就被内存带宽卡住，白占 CPU。
const CONVERT_THREADS_MAX: usize = 8;
/// 小于这个像素数就不值得开线程（线程开销比转换本身还贵）。
const CONVERT_PARALLEL_MIN_PIXELS: u64 = 640 * 480;

/// BGRA → NV12 并按目标尺寸缩放（硬编 MFT 的输入格式）。
///
/// NV12 的 UV 平面是 `宽 × 高/2` 字节（每行 `宽` 字节、共 `高/2` 行，U、V 交错），
/// 总大小 `宽×高 × 3/2` —— 与 MFT 的输入缓冲一致。
pub fn bgra_to_nv12_scaled(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Nv12Frame {
    let (width, height, y, u, _v) =
        convert_bgra(bgra, src_w, src_h, dst_w, dst_h, ChromaLayout::Interleaved);
    Nv12Frame {
        width,
        height,
        y,
        uv: u,
    }
}

/// BGRA → YUV 的主体：按「2×2 块行」把画面切成若干段，多线程并行转换。
///
/// 返回 `(宽, 高, Y 平面, 色度缓冲 1, 色度缓冲 2)`；色度是 I420 时两个缓冲分别是
/// U、V 平面，是 NV12 时第一个缓冲是交错的 UV 平面、第二个为空。
///
/// `sh` 只是给缩放区间表用的源图高度。
#[allow(clippy::type_complexity)]
fn convert_bgra(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    layout: ChromaLayout,
) -> (u32, u32, Vec<u8>, Vec<u8>, Vec<u8>) {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = (dst_w as usize) & !1;
    let dh = (dst_h as usize) & !1;
    let half_w = dw / 2;
    let pairs = dh / 2;
    let mut y = vec![16u8; dw * dh];
    let (mut u, mut v) = match layout {
        ChromaLayout::Planar => (vec![128u8; half_w * pairs], vec![128u8; half_w * pairs]),
        // 交错模式用不到 V 平面；仍然分一块同样长度的占位缓冲（不碰它，不花时间）——
        // 下面的并行循环是「Y、U、V 三段 zip」起来的，少一段就一项都出不来
        //（真机踩过：色度整块是 128，画面发灰）。
        ChromaLayout::Interleaved => (vec![128u8; half_w * pairs * 2], vec![0u8; half_w * pairs]),
    };
    if dw == 0 || dh == 0 || sw == 0 || sh == 0 || bgra.len() < sw * sh * 4 {
        return (dw as u32, dh as u32, y, u, v);
    }
    let same_size = sw == dw && sh == dh;
    // 缩放时每个目标像素对应的源图区间（**面积平均**）。
    //
    // 以前是最近邻（每个目标像素取源图里的 1 个像素）：4K 缩到 1680 宽时是
    // 「约 2.3 个像素里挑 1 个、其余全丢」，细线和文字笔画被随机扔掉 ——
    // 画面看着又糊又有锯齿（真机反馈「基本不可用」）。面积平均把落在这个
    // 目标像素里的源像素全部加权平均，缩小多少倍都不丢信息。
    let spans = |src: usize, dst: usize| -> Vec<(usize, usize)> {
        (0..dst)
            .map(|d| {
                let start = (d * src / dst).min(src - 1);
                // 放大时区间可能是空的（多个目标像素共用一个源像素）→ 至少 1 个。
                let end = (((d + 1) * src / dst).max(start + 1)).min(src);
                (start, end)
            })
            .collect()
    };
    let x_spans = (!same_size).then(|| spans(sw, dw));
    let y_spans = (!same_size).then(|| spans(sh, dh));

    // 分段：每段 `rows_per_thread` 个块行（最后一段可能短一些）；只有大画面才开线程。
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(1, CONVERT_THREADS_MAX);
    let threads = if u64::from(dst_w) * u64::from(dst_h) >= CONVERT_PARALLEL_MIN_PIXELS {
        threads
    } else {
        1
    };
    let rows_per_thread = pairs.div_ceil(threads).max(1);

    // 把各段的可变借用先切出来，再交给作用域线程 —— 各段互不相交。
    let interleaved = matches!(layout, ChromaLayout::Interleaved);
    let mut y_chunks: Vec<&mut [u8]> = y.chunks_mut(rows_per_thread * 2 * dw).collect();
    // **色度段的块数必须与亮度段一样多** —— 三段要 zip 在一起。
    //
    // I420 的色度平面是 `半宽 × 块行数`；NV12 的还要再乘 2（U、V 交错）。
    // 段数对不上时 zip 会截断 —— **下半张画面根本没转换**（亮度还是初始的 16，等于黑）。
    let u_chunk_len = if interleaved {
        rows_per_thread * half_w * 2
    } else {
        rows_per_thread * half_w
    };
    let mut u_chunks: Vec<&mut [u8]> = u.chunks_mut(u_chunk_len).collect();
    let mut v_chunks: Vec<&mut [u8]> = v.chunks_mut(rows_per_thread * half_w).collect();
    std::thread::scope(|scope| {
        for (index, ((y_chunk, u_chunk), v_chunk)) in y_chunks
            .iter_mut()
            .zip(u_chunks.iter_mut())
            .zip(v_chunks.iter_mut())
            .enumerate()
        {
            let first = index * rows_per_thread;
            let count = y_chunk.len() / (2 * dw);
            let chroma = if interleaved {
                Chroma::Interleaved(&mut u_chunk[..count * half_w * 2])
            } else {
                Chroma::Planar(
                    &mut u_chunk[..count * half_w],
                    &mut v_chunk[..count * half_w],
                )
            };
            let x_spans = x_spans.as_deref();
            let y_spans = y_spans.as_deref();
            if threads == 1 {
                convert_block(
                    bgra, sw, dw, first, count, y_chunk, chroma, x_spans, y_spans,
                );
            } else {
                scope.spawn(move || {
                    convert_block(
                        bgra, sw, dw, first, count, y_chunk, chroma, x_spans, y_spans,
                    );
                });
            }
        }
    });
    (dw as u32, dh as u32, y, u, v)
}

/// 转换 [`first`]..[`first`]` + `[`count`] 这些块行（每个块行 = 2 行像素）。
///
/// `x_spans` / `y_spans` 为 `Some` 表示要缩放（面积平均），为 `None` 表示同尺寸。
#[allow(clippy::too_many_arguments)]
fn convert_block(
    bgra: &[u8],
    sw: usize,
    dw: usize,
    first: usize,
    count: usize,
    y_out: &mut [u8],
    mut chroma: Chroma<'_>,
    x_spans: Option<&[(usize, usize)]>,
    y_spans: Option<&[(usize, usize)]>,
) {
    let half_w = dw / 2;
    let stride = sw * 4;
    // 同尺寸时逐像素取；缩放时这一段里两行目标像素的平均 RGB（累加和 + 个数）。
    let mut sums: Vec<[u32; 4]> = Vec::new();
    for local in 0..count {
        let cy = first + local;
        let (y_row0, y_row1) = y_out[local * 2 * dw..(local + 1) * 2 * dw].split_at_mut(dw);
        match x_spans {
            // 同尺寸快路径：源图和目标一一对应，不需要累加。
            None => {
                let r0 = cy * 2;
                let r1 = r0 + 1;
                let row0 = &bgra[r0 * stride..r0 * stride + dw * 4];
                let row1 = &bgra[r1 * stride..r1 * stride + dw * 4];
                for cx in 0..half_w {
                    let x0 = cx * 8;
                    let (b00, g00, r00) =
                        (row0[x0] as i32, row0[x0 + 1] as i32, row0[x0 + 2] as i32);
                    let (b01, g01, r01) = (
                        row0[x0 + 4] as i32,
                        row0[x0 + 5] as i32,
                        row0[x0 + 6] as i32,
                    );
                    let (b10, g10, r10) =
                        (row1[x0] as i32, row1[x0 + 1] as i32, row1[x0 + 2] as i32);
                    let (b11, g11, r11) = (
                        row1[x0 + 4] as i32,
                        row1[x0 + 5] as i32,
                        row1[x0 + 6] as i32,
                    );
                    emit_block(
                        y_row0,
                        y_row1,
                        &mut chroma,
                        cx,
                        // **色度是整块行共享一个平面**：写入索引要带上块行偏移。
                        // 少了它，每个块行都写进同一行色度，其余色度行一直是初始的 128
                        // （中性）—— 解码出来整幅画面**没有色彩**（真机踩过：画面全灰）。
                        local * half_w,
                        [
                            (r00, g00, b00),
                            (r01, g01, b01),
                            (r10, g10, b10),
                            (r11, g11, b11),
                        ],
                    );
                }
            }
            Some(x_spans) => {
                let y_spans = y_spans.expect("要缩放时两个方向的区间表都要有");
                sums.clear();
                sums.resize(dw * 2, [0; 4]);
                for (line, dy) in [cy * 2, cy * 2 + 1].iter().enumerate() {
                    let acc = &mut sums[line * dw..line * dw + dw];
                    for slot in acc.iter_mut() {
                        *slot = [0; 4];
                    }
                    let (sy_start, sy_end) = y_spans[*dy];
                    for sy in sy_start..sy_end {
                        let row = &bgra[sy * stride..sy * stride + stride];
                        for (dx, &(sx_start, sx_end)) in x_spans.iter().enumerate() {
                            let slot = &mut acc[dx];
                            for sx in sx_start..sx_end {
                                let at = sx * 4;
                                slot[0] += u32::from(row[at]);
                                slot[1] += u32::from(row[at + 1]);
                                slot[2] += u32::from(row[at + 2]);
                                slot[3] += 1;
                            }
                        }
                    }
                }
                let (row0, row1) = sums.split_at(dw);
                // 累加和 → 平均值（四舍五入）。
                let mean = |slot: &[u32; 4]| -> (i32, i32, i32) {
                    let half = slot[3] / 2;
                    (
                        ((slot[2] + half) / slot[3]) as i32,
                        ((slot[1] + half) / slot[3]) as i32,
                        ((slot[0] + half) / slot[3]) as i32,
                    )
                };
                for cx in 0..half_w {
                    emit_block(
                        y_row0,
                        y_row1,
                        &mut chroma,
                        cx,
                        local * half_w,
                        [
                            mean(&row0[cx * 2]),
                            mean(&row0[cx * 2 + 1]),
                            mean(&row1[cx * 2]),
                            mean(&row1[cx * 2 + 1]),
                        ],
                    );
                }
            }
        }
    }
}

/// 写出一个 2×2 块：4 个 Y 和 1 组 U / V（色度取 4 个像素 RGB 的平均）。
#[inline]
fn emit_block(
    y_row0: &mut [u8],
    y_row1: &mut [u8],
    chroma: &mut Chroma<'_>,
    cx: usize,
    chroma_row_base: usize,
    px: [(i32, i32, i32); 4],
) {
    let [
        (r00, g00, b00),
        (r01, g01, b01),
        (r10, g10, b10),
        (r11, g11, b11),
    ] = px;
    y_row0[cx * 2] = (((66 * r00 + 129 * g00 + 25 * b00 + 128) >> 8) + 16).clamp(0, 255) as u8;
    y_row0[cx * 2 + 1] = (((66 * r01 + 129 * g01 + 25 * b01 + 128) >> 8) + 16).clamp(0, 255) as u8;
    y_row1[cx * 2] = (((66 * r10 + 129 * g10 + 25 * b10 + 128) >> 8) + 16).clamp(0, 255) as u8;
    y_row1[cx * 2 + 1] = (((66 * r11 + 129 * g11 + 25 * b11 + 128) >> 8) + 16).clamp(0, 255) as u8;

    let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
    let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
    let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;
    let u = (((-38 * r_avg - 74 * g_avg + 112 * b_avg + 128) >> 8) + 128).clamp(0, 255) as u8;
    let v = (((112 * r_avg - 94 * g_avg - 18 * b_avg + 128) >> 8) + 128).clamp(0, 255) as u8;
    // **色度索引 = 块行偏移 + 列**（色度是整块行共享一个平面）。
    chroma.put(chroma_row_base + cx, u, v);
}

/// 提取 Annex-B 字节流中的所有 H.264 NAL 单元类型（`nal_unit_type = byte & 0x1F`）。
pub fn annex_b_nal_types(data: &[u8]) -> Vec<u8> {
    let mut types = Vec::new();
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                types.push(data[i + 3] & 0x1F);
                i += 4;
                continue;
            } else if i + 4 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                types.push(data[i + 4] & 0x1F);
                i += 5;
                continue;
            }
        }
        i += 1;
    }
    types
}

/// 当前平台的默认抓屏实现（主显示器）。
pub async fn platform_capturer() -> Result<Box<dyn Capturer>> {
    platform_capturer_for(None).await
}

/// 按显示器序号创建抓屏器。
///
/// **异步**：Windows 上要先拿进程级的 DXGI 名额（见 `windows::duplication_slot`），
/// 上一个抓屏器还没释放时会等它。
pub async fn platform_capturer_for(monitor_id: Option<u32>) -> Result<Box<dyn Capturer>> {
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(
            windows::WindowsCapturer::with_monitor(monitor_id).await?,
        ))
    }
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::LinuxCapturer::with_monitor(monitor_id)?))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(macos::MacCapturer::with_monitor(monitor_id)?))
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = monitor_id;
        Err(meshlink_core::error::Error::Other(
            "这个平台还没有抓屏实现".to_string(),
        ))
    }
}

/// 当前平台的编码器。
pub fn platform_encoder(
    prefer_hw: bool,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> (Box<dyn Encoder>, String) {
    encoder::pick_encoder(prefer_hw, width, height, fps, bitrate_bps)
}

/// OpenH264 编码器（**三个平台共用** —— 软编不挑平台）。
pub mod encoder;

/// **被控端显示模式切换**（Windows 才有实际实现）。
pub mod display_mode;

/// **桌面端本地设置**（被控端的开关）。
pub mod settings;

#[cfg(test)]
mod tests {
    use super::*;

    /// 4K 一帧的转换耗时（看趋势用，不设阈值：机器不一样）。
    #[test]
    #[ignore = "性能参考，不是断言"]
    fn 四k_转换耗时参考() {
        let (sw, sh) = (3840u32, 2160u32);
        let bgra: Vec<u8> = (0..sw * sh * 4).map(|i| (i % 251) as u8).collect();
        for (dw, dh) in [(3840u32, 2160u32), (2560, 1440), (1920, 1080), (1680, 944)] {
            let mut best = u64::MAX;
            for _ in 0..5 {
                let t = std::time::Instant::now();
                let nv12 = bgra_to_nv12_scaled(&bgra, sw, sh, dw, dh);
                best = best.min(t.elapsed().as_micros() as u64);
                assert_eq!(nv12.y.len(), (dw * dh) as usize);
            }
            eprintln!("{sw}x{sh} → {dw}x{dh}：{best} µs");
        }
    }

    /// **回归：缩小要用面积平均，不能是最近邻。**
    ///
    /// 4×4 缩到 2×2：每个目标像素应该是源图里 2×2 的平均值。左上角放一个白点、
    /// 其余是黑 —— 最近邻会整个丢掉它（看它挑中哪个像素），面积平均会得到 1/4 亮度。
    #[test]
    fn 缩小用面积平均_不丢细节() {
        // BGRA：左上角 (0,0) 白，其余黑。
        let mut bgra = vec![0u8; 4 * 4 * 4];
        bgra[0..3].copy_from_slice(&[255, 255, 255]);
        let frame = bgra_to_i420_scaled(&bgra, 4, 4, 2, 2);
        assert_eq!((frame.width, frame.height), (2, 2));
        // 亮度：Y = 0.299·R + 0.571·G' + 0.114·B' ... 灰 64 → 16 + 0.25·235 ≈ 75；
        // 纯黑是 16。左上角必须明显亮于右下角，而且不是「全有或全无」。
        let (top_left, bottom_right) = (frame.y[0] as u32, frame.y[3] as u32);
        assert_eq!(bottom_right, 16, "纯黑应该是 Y=16");
        assert!(
            (66..84).contains(&top_left),
            "左上角应该是 2×2 的平均（白点占 1/4）：实际 {top_left}"
        );
        // 同一帧用最近邻的话，左上角只可能是 16 或 255。
        assert_ne!(top_left, 255);
    }

    #[test]
    fn bgra_转_nv12_的平面大小对() {
        // NV12：Y 平面 `宽×高`，UV 平面 `宽×高/2`（4:2:0 的色度采样数与 I420 相同）。
        let width = 8u32;
        let height = 4u32;
        let bgra = vec![128u8; (width * height * 4) as usize];
        let nv12 = bgra_to_nv12_scaled(&bgra, width, height, width, height);
        assert_eq!(nv12.width, width);
        assert_eq!(nv12.height, height);
        assert_eq!(nv12.y.len(), (width * height) as usize);
        assert_eq!(nv12.uv.len(), (width * height / 2) as usize);
    }

    #[test]
    fn bgra_转_i420_的尺寸对() {
        let bgra = vec![0u8; 4 * 2 * 2];
        let frame = bgra_to_i420(&bgra, 2, 2);
        assert_eq!(frame.width, 2);
        assert_eq!(frame.height, 2);
        assert_eq!(frame.y.len(), 4);
        assert_eq!(frame.u.len(), 1);
        assert_eq!(frame.v.len(), 1);
    }

    #[test]
    fn 纯黑转成亮度_16() {
        // **limited range**（H.264 默认）：黑是 16、白是 235 —— 解码器不配任何
        // 颜色范围也能显示对。产 full-range 会让解码器把 0 当「低于黑」，
        // 整体发灰泛白（真机踩过）。
        let bgra = vec![0u8; 4 * 2 * 2];
        let frame = bgra_to_i420(&bgra, 2, 2);
        assert!(
            frame.y.iter().all(|value| (15..=17).contains(value)),
            "unexpected: {:?}",
            frame.y
        );
        assert!(
            (126..=130).contains(&frame.u[0]),
            "unexpected: {}",
            frame.u[0]
        );
        assert!(
            (126..=130).contains(&frame.v[0]),
            "unexpected: {}",
            frame.v[0]
        );
    }

    #[test]
    fn 纯白转成亮度_235() {
        let bgra = vec![255u8; 4 * 2 * 2];
        let frame = bgra_to_i420(&bgra, 2, 2);
        assert!(
            frame.y.iter().all(|value| (234..=236).contains(value)),
            "unexpected: {:?}",
            frame.y
        );
    }

    #[test]
    fn 中灰转成亮度_126_左右() {
        // RGB(128,128,128) → limited range Y ≈ 126：既不压到黑也不飘到白。
        let bgra = vec![128u8; 4 * 2 * 2];
        let frame = bgra_to_i420(&bgra, 2, 2);
        assert!(
            frame.y.iter().all(|value| (125..=127).contains(value)),
            "unexpected: {:?}",
            frame.y
        );
    }

    #[test]
    fn nv12_的亮度与_i420_一致() {
        let w = 4u32;
        let h = 4u32;
        let bgra = vec![0u8; (w * h * 4) as usize]; // 全黑
        let i420 = bgra_to_i420_scaled(&bgra, w, h, w, h);
        let nv12 = bgra_to_nv12_scaled(&bgra, w, h, w, h);
        assert_eq!(nv12.y, i420.y, "Y 平面必须与 I420 一致");
        assert_eq!(nv12.uv.len(), (w * h / 2) as usize);
        // 中性色度 128（limited range）。
        assert!(
            nv12.uv.iter().all(|&v| (120..=136).contains(&v)),
            "色度应该中性：{:?}",
            &nv12.uv[..4]
        );
    }

    #[test]
    fn nv12_交错顺序是_uv_不是_vu() {
        // 纯红（B=0 G=0 R=255）limited range：Y ≈ 82，U ≈ 90，V ≈ 240。
        let mut bgra = vec![0u8; 4 * 2 * 2];
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel[2] = 255;
        }
        let nv12 = bgra_to_nv12_scaled(&bgra, 2, 2, 2, 2);
        assert!((88..=92).contains(&nv12.uv[0]), "U={}", nv12.uv[0]);
        assert!(nv12.uv[1] >= 238, "V={}", nv12.uv[1]);
    }

    #[test]
    fn nv12_的_y_平面与_i420_的_一致_缩放后也是() {
        let mut bgra = vec![0u8; 4 * 4 * 4];
        for (index, pixel) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            pixel[0] = (index * 13 % 256) as u8;
            pixel[1] = (index * 29 % 256) as u8;
            pixel[2] = (index * 47 % 256) as u8;
        }
        let i420 = bgra_to_i420_scaled(&bgra, 4, 4, 2, 2);
        let nv12 = bgra_to_nv12_scaled(&bgra, 4, 4, 2, 2);
        assert_eq!(nv12.y, i420.y);
    }

    #[test]
    fn 红色只影响色度() {
        // 纯红（B=0 G=0 R=255）limited range：Y ≈ 82，U ≈ 90，V ≈ 240。
        let mut bgra = vec![0u8; 4 * 2 * 2];
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel[2] = 255;
        }
        let frame = bgra_to_i420(&bgra, 2, 2);
        assert!(
            (80..=84).contains(&frame.y[0]),
            "unexpected: {}",
            frame.y[0]
        );
        assert!(
            (88..=92).contains(&frame.u[0]),
            "unexpected: {}",
            frame.u[0]
        );
        assert!(frame.v[0] >= 238, "unexpected: {}", frame.v[0]);
    }

    #[test]
    fn 数据不够时交回空画面() {
        let frame = bgra_to_i420(&[0u8; 4], 10, 10);
        assert_eq!(frame.width, 10);
        assert_eq!(frame.y.len(), 100);
        assert!(frame.y.iter().all(|value| *value == 16));
    }

    #[test]
    fn 奇数宽高向下取整() {
        let bgra = vec![0u8; 4 * 3 * 3];
        let frame = bgra_to_i420(&bgra, 3, 3);
        assert_eq!(frame.width, 2);
        assert_eq!(frame.height, 2);
    }

    #[test]
    fn 缩放转换保持色彩并输出目标偶数尺寸() {
        let mut bgra = vec![0u8; 4 * 4 * 4];
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel[2] = 255;
        }
        let scaled = bgra_to_i420_scaled(&bgra, 4, 4, 2, 2);
        assert_eq!((scaled.width, scaled.height), (2, 2));
        assert_eq!(scaled.y.len(), 4);
        assert_eq!(scaled.u.len(), 1);
        assert_eq!(scaled.v.len(), 1);
        assert!((80..=84).contains(&scaled.y[0]), "y={}", scaled.y[0]);
        assert!(scaled.v[0] >= 238, "v={}", scaled.v[0]);
    }

    /// **基准（手动跑）**：用真实桌面帧比较两种 usage 的编码耗时与码率。
    ///
    /// `cargo test 编码基准 -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn 编码基准_分辨率与_usage_在真实桌面帧上的耗时与码率() {
        let mut capturer = match platform_capturer().await {
            Ok(c) => c,
            Err(err) => {
                eprintln!("跳过（没有交互桌面）：{err}");
                return;
            }
        };
        // 抓原始分辨率的帧（本机 4K），各档位再缩放。
        let raws: Vec<RawFrame> = (0..30).map(|_| capturer.capture().expect("抓屏")).collect();
        use ::openh264::encoder::UsageType;
        // 分辨率档位：1080p / 1440p / 4K —— 评估「4K 144Hz」软编能不能扛住。
        for (w, h) in [(1920u32, 1080u32), (2560, 1440), (3840, 2160)] {
            let frames: Vec<I420Frame> = raws
                .iter()
                .map(|raw| bgra_to_i420_scaled(&raw.data, raw.width, raw.height, w, h))
                .collect();
            for usage in [
                UsageType::ScreenContentRealTime,
                UsageType::CameraVideoRealTime,
            ] {
                let mut encoder =
                    encoder::OpenH264Encoder::with_usage(20_000_000, usage).expect("建编码器");
                let mut total_bytes = 0usize;
                let mut key_bytes = 0usize;
                let start = std::time::Instant::now();
                for (index, frame) in frames.iter().enumerate() {
                    let out = encoder
                        .encode(&YuvFrame::I420(frame), index as u64 * 33_000, index == 0)
                        .expect("编码")
                        .expect("不该跳帧");
                    total_bytes += out.data.len();
                    if index == 0 {
                        key_bytes = out.data.len();
                    }
                }
                let total_ms = start.elapsed().as_secs_f32() * 1000.0;
                eprintln!(
                    "[{w}x{h} {usage:?}] 均值 {:.1} ms/帧（≈{:.0} fps 上限），关键帧 {} KB，均值 {:.0} kbps",
                    total_ms / frames.len() as f32,
                    frames.len() as f32 / (total_ms / 1000.0),
                    key_bytes / 1024,
                    total_bytes as f32 * 8.0 / 1000.0 / (total_ms / 1000.0)
                );
            }
        }
    }

    #[test]
    fn openh264_首帧即产出带_sps_pps_的关键帧且支持动态码率() {
        let mut encoder = encoder::OpenH264Encoder::new().expect("建编码器");
        encoder.set_bitrate_bps(2_000_000);
        let mut bgra = vec![0u8; 640 * 360 * 4];
        for (idx, px) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[0] = (idx % 255) as u8;
            px[1] = ((idx / 640) % 255) as u8;
            px[2] = 120;
            px[3] = 255;
        }
        let i420 = bgra_to_i420_scaled(&bgra, 640, 360, 640, 360);
        let first = encoder
            .encode(&YuvFrame::I420(&i420), 0, false)
            .expect("编码成功")
            .expect("首帧不能被跳过");
        assert!(first.keyframe, "首帧必须是关键帧");
        assert!(!first.data.is_empty());
        let nals = annex_b_nal_types(&first.data);
        assert!(nals.contains(&7), "关键帧必须带 SPS (NAL 7): {nals:?}");
        assert!(nals.contains(&8), "关键帧必须带 PPS (NAL 8): {nals:?}");
        assert!(nals.contains(&5), "关键帧必须带 IDR (NAL 5): {nals:?}");
    }

    /// **回归：每一行色度都要写上，不能只写第一行。**
    ///
    /// 色度是**整块行共享一个平面**，写入索引必须带上块行偏移：
    /// `块行 × 半宽 + 列`。少了偏移的话，**每个块行都写进同一行色度**，
    /// 其余色度行一直是初始的 128（中性）——
    /// 解码出来就是**整幅画面没有色彩**（真机踩过：画面全灰，只有几道彩条）。
    #[test]
    fn nv12_色度每一行都要写上_不能只写第一行() {
        let w = 8u32;
        let h = 8u32;
        // 纯红：limited range 下 U ≈ 90、V ≈ 240。
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel[2] = 255;
        }
        let nv12 = bgra_to_nv12_scaled(&bgra, w, h, w, h);
        let half_w = (w / 2) as usize;
        for row in 0..(h / 2) as usize {
            let base = row * half_w * 2;
            let u = nv12.uv[base];
            let v = nv12.uv[base + 1];
            assert!(
                (88..=92).contains(&u),
                "色度第 {row} 行的 U={u}（应该 ~90）"
            );
            assert!(v >= 238, "色度第 {row} 行的 V={v}（应该 ~240）");
        }
    }

    /// **回归：I420 的色度每一行都要写上。**
    #[test]
    fn i420_色度每一行都要写上_不能只写第一行() {
        let w = 8u32;
        let h = 8u32;
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel[2] = 255;
        }
        let frame = bgra_to_i420_scaled(&bgra, w, h, w, h);
        let half_w = (w / 2) as usize;
        for row in 0..(h / 2) as usize {
            let u = frame.u[row * half_w];
            let v = frame.v[row * half_w];
            assert!(
                (88..=92).contains(&u),
                "色度第 {row} 行的 U={u}（应该 ~90）"
            );
            assert!(v >= 238, "色度第 {row} 行的 V={v}（应该 ~240）");
        }
    }

    /// **回归：大画面（会开线程）整帧都要转换过。**
    ///
    /// 分段时三段的**块数必须一样多**：
    /// I420 的色度平面是 `半宽 × 块行数`，NV12 的还要再乘 2（U/V 交错）。
    /// 段数对不上时 zip 会截断 —— **下半张画面根本没转换**（亮度还是 16，等于黑）。
    #[test]
    fn 大画面整帧都要转换过_不能下半张是黑的() {
        let w = 1280u32;
        let h = 720u32;
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel[0] = 255; // 纯蓝：Y ≈ 41
        }
        let frame = bgra_to_i420_scaled(&bgra, w, h, w, h);
        assert!(
            frame.y.iter().all(|&y| y != 16),
            "有亮度还是 16（黑）—— 那部分根本没转换"
        );
        let half_w = (w / 2) as usize;
        for row in 0..(h / 2) as usize {
            assert!(
                (236..=244).contains(&frame.u[row * half_w]),
                "色度第 {row} 行的 U={}（应该 ~240）",
                frame.u[row * half_w]
            );
        }
    }

    /// **交叉验证：NV12 与 I420 两条独立路径必须逐字节一致。**
    ///
    /// 两条路径的色度排布完全不同（交错 vs 平面），但描述的是同一张画面。
    /// 拆开再拼回去必须完全相等 —— 这能钉住「色度行的位置」这种最容易错的地方。
    #[test]
    fn nv12_拆回_i420_必须与直接转_i420_完全一致() {
        for (w, h) in [(8u32, 8u32), (1280, 720)] {
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            for (index, pixel) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                pixel[0] = (index % 256) as u8;
                pixel[1] = ((index / 7) % 256) as u8;
                pixel[2] = ((index / 13) % 256) as u8;
                pixel[3] = 255;
            }
            let nv12 = bgra_to_nv12_scaled(&bgra, w, h, w, h);
            let from_nv12 = nv12_to_i420(&nv12);
            let direct = bgra_to_i420_scaled(&bgra, w, h, w, h);
            assert_eq!(from_nv12.y, direct.y, "{w}x{h}：亮度平面不一致");
            assert_eq!(from_nv12.u, direct.u, "{w}x{h}：U 平面不一致");
            assert_eq!(from_nv12.v, direct.v, "{w}x{h}：V 平面不一致");
        }
    }
}
