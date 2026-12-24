//! 安全桌面 helper 的本体。
//!
//! helper 是个**特权子进程**：由守护进程（SYSTEM）用改过会话的令牌拉起，
//! 从诞生起就在 `winsta0\\Winlogon` 桌面上。
//!
//! 它只做三件事：
//!
//! 1. **探测**桌面状态（每 200 ms），变了就告诉桌面端；
//! 2. **抓屏**（只有 `LogonUi` / `Consent` 态才抓 —— 锁屏画面在普通桌面上，
//!    桌面端自己能抓）；
//! 3. **注入**输入（`SendInput`）。
//!
//! ## 管道协议
//!
//! 帧 = `[u32 len 大端][u8 type][payload]`，**与 QUIC 帧协议同构但编号独立**
//! （见 [`super::pipe_frame`]）。管道帧长上限 64 MiB（4K 的 BGRA 一帧约 33 MB）。

use std::time::Duration;

use meshlink_core::desktop::secure::SecureState;
use meshlink_core::error::{Error, Result};

use super::inject;
use super::pipe::{self, NamedPipeConn};
use super::pipe_frame;
use super::probe;

/// 探测间隔（毫秒）—— 100ms 保证锁屏 / 解锁桌面切换瞬间迅速跟上。
const PROBE_INTERVAL_MS: u64 = 100;

/// 开启当前进程的 Per-Monitor V2 DPI 感知（最佳努力）。
///
/// `meshlinkd.exe` 是命令行程序，没有 GUI manifest —— 不主动开启的话，
/// 在 150%/200% 缩放的高分屏（如 3200×1440）上 GDI 与 `GetSystemMetrics`
/// 会退化为虚拟逻辑像素，导致安全桌面画面发糊且鼠标点击坐标错位。
fn enable_per_monitor_dpi_awareness() {
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// 输入桌面绑定器：让 helper 主线程始终附着在当前活跃输入桌面（`Default` 或 `Winlogon`）上。
///
/// * 锁屏画面（`Default` 桌面上的 SYSTEM 窗口）与管理员提权窗口需要绑定 `Default` 才能注入；
/// * 登录界面（`LogonUI`）与 UAC（`Consent`）需要绑定 `Winlogon` 才能抓屏与注入；
/// * 只在输入桌面名字真正变化时切换，并在切换成功后释放旧桌面句柄，零句柄泄漏。
struct DesktopBinder {
    current: Option<windows::Win32::System::StationsAndDesktops::HDESK>,
    name: String,
}

impl DesktopBinder {
    fn new() -> Self {
        Self {
            current: None,
            name: String::new(),
        }
    }

    /// 附着到当前输入桌面；成功或已在目标桌面上返回 `true`。
    fn bind_input_desktop(&mut self) -> bool {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::StationsAndDesktops::{
            CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop,
            DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, DESKTOP_CREATEWINDOW,
            DESKTOP_JOURNALPLAYBACK, DESKTOP_READOBJECTS, DESKTOP_SWITCHDESKTOP,
            DESKTOP_WRITEOBJECTS, UOI_NAME,
        };
        unsafe {
            let access = DESKTOP_ACCESS_FLAGS(
                DESKTOP_CREATEWINDOW.0
                    | DESKTOP_WRITEOBJECTS.0
                    | DESKTOP_READOBJECTS.0
                    | DESKTOP_SWITCHDESKTOP.0
                    | DESKTOP_JOURNALPLAYBACK.0,
            );
            let Ok(desk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, access) else {
                return false;
            };
            let mut buf = [0u16; 256];
            let mut needed = 0u32;
            let name = if GetUserObjectInformationW(
                HANDLE(desk.0),
                UOI_NAME,
                Some(buf.as_mut_ptr().cast()),
                (buf.len() * 2) as u32,
                Some(&mut needed),
            )
            .is_ok()
            {
                let len = ((needed as usize / 2).min(buf.len())).saturating_sub(1);
                String::from_utf16_lossy(&buf[..len])
                    .trim_end_matches('\0')
                    .to_string()
            } else {
                String::new()
            };
            if self.current.is_some() && !name.is_empty() && name.eq_ignore_ascii_case(&self.name) {
                let _ = CloseDesktop(desk);
                return true;
            }
            if SetThreadDesktop(desk).is_err() {
                let _ = CloseDesktop(desk);
                return false;
            }
            if let Some(prev) = self.current.replace(desk) {
                let _ = CloseDesktop(prev);
            }
            if !name.is_empty() {
                tracing::info!("安全桌面 helper 已切换到输入桌面：{name}");
                self.name = name;
            }
            true
        }
    }
}

/// helper 的主循环。
///
/// * `pipe_name` —— 命名管道名（守护进程是 server）。
/// * `challenge` —— 一次性挑战码（连上后回显，证明对面是守护进程）。
/// * `session_id` —— 自己所在的会话 ID（探测 WTS 锁状态用）。
pub fn run_helper(pipe_name: &str, challenge: &str, session_id: u32) -> Result<()> {
    enable_per_monitor_dpi_awareness();
    let mut conn = pipe::connect_and_challenge(pipe_name, challenge)?;
    tracing::info!("安全桌面 helper 已连上守护进程（会话 {session_id}）");

    // **初始置 `None` 并让首轮立刻探测上报** ——
    // 这样即便会话建立时被控机已经处在锁屏或登录界面，桌面端也能第一时间收到真实状态。
    let mut state: Option<SecureState> = None;
    let mut capture_size = (0u32, 0u32);
    let mut last_probe = std::time::Instant::now()
        .checked_sub(Duration::from_millis(PROBE_INTERVAL_MS))
        .unwrap_or_else(std::time::Instant::now);
    let mut binder = DesktopBinder::new();

    // **读线程** —— 命令从队列里取，主循环不阻塞。
    //
    // 之前主循环直接 `read_command()`（阻塞在 Win32 `ReadFile` 上）：
    // 用户不动鼠标 → 没有输入 → 管道里没命令 → **永远卡在读上，一帧都发不出去**
    // （主控端看到的是冻住的登录界面）。
    let (command_tx, command_rx) = std::sync::mpsc::channel::<Command>();
    {
        // 复制一个句柄给读线程（主线程继续用原句柄写帧）。
        let mut reader = conn.duplicate()?;
        let tx = command_tx.clone();
        std::thread::spawn(move || {
            loop {
                match read_command(&mut reader) {
                    Ok(Some(command)) => {
                        if tx.send(command).is_err() {
                            // 主循环走了 → 收工。
                            return;
                        }
                    }
                    Ok(None) => {
                        // **管道关了**（守护进程退出 / 会话结束）→ 退出。
                        let _ = tx.send(Command::Closed);
                        return;
                    }
                    Err(err) => {
                        tracing::warn!("helper 读管道失败：{err}");
                        let _ = tx.send(Command::Closed);
                        return;
                    }
                }
            }
        });
    }

    loop {
        // 1) 到点就探测一次桌面状态，并同步附着到当前输入桌面。
        if last_probe.elapsed() >= Duration::from_millis(PROBE_INTERVAL_MS) {
            last_probe = std::time::Instant::now();
            let _ = binder.bind_input_desktop();
            if let Some(now) = probe::probe(session_id).state() {
                if Some(now) != state {
                    tracing::info!("安全桌面状态变化：{state:?} → {now:?}");
                    state = Some(now);
                    write_frame(&mut conn, pipe_frame::SECURE_STATE, &[now.to_u8()])?;
                }
            }
        }

        // 2) 在安全桌面态就抓一帧（完整主屏等比缩放到编码尺寸，并合成远端鼠标光标）。
        let need_frame = matches!(
            state,
            Some(SecureState::LogonUi) | Some(SecureState::Consent)
        );
        if need_frame {
            let _ = binder.bind_input_desktop();
            let (w, h) = if capture_size == (0, 0) {
                let (_, _, pw, ph) = inject::primary_screen_rect();
                clamp_capture_size(pw.max(2) as u32, ph.max(2) as u32)
            } else {
                capture_size
            };
            if let Some((w, h, pixels)) = capture_gdi(w, h) {
                let mut payload = Vec::with_capacity(12 + pixels.len());
                payload.extend_from_slice(&w.to_be_bytes());
                payload.extend_from_slice(&h.to_be_bytes());
                payload.extend_from_slice(&(w * 4).to_be_bytes());
                payload.extend_from_slice(&pixels);
                write_frame(&mut conn, pipe_frame::RAW_FRAME, &payload)?;
            }
        }

        // 3) 处理管道命令（**不阻塞** —— 队列空就跳过）。
        while let Ok(command) = command_rx.try_recv() {
            match command {
                Command::Stop => {
                    tracing::info!("安全桌面 helper 收到停止指令");
                    return Ok(());
                }
                Command::Closed => {
                    // 管道关了 → 守护进程不要我们了。
                    tracing::info!("安全桌面 helper 的管道已关闭，退出");
                    return Ok(());
                }
                Command::SetCaptureSize(w, h) => {
                    capture_size = clamp_capture_size(w, h);
                }
                Command::Input(payload) => {
                    let _ = binder.bind_input_desktop();
                    if let Err(err) = inject::inject_payload_with_size(&payload, capture_size) {
                        tracing::warn!("helper 注入输入失败：{err}");
                    }
                }
            }
        }

        // 4) 睡一下，别把 CPU 跑满。
        std::thread::sleep(Duration::from_millis(16));
    }
}

/// 管道命令。
enum Command {
    /// 停止。
    Stop,
    /// 管道关闭了（守护进程退出 / 会话结束）—— helper 该退出了。
    Closed,
    /// 改抓屏尺寸。
    SetCaptureSize(u32, u32),
    /// 一个输入事件（负载与 QUIC 流上的 Input 逐字节相同）。
    Input(Vec<u8>),
}

/// 读一条命令（**阻塞**直到有数据）。
fn read_command(conn: &mut NamedPipeConn) -> Result<Option<Command>> {
    let mut header = [0u8; 5];
    if !read_exact_or_eof(conn, &mut header)? {
        return Ok(None);
    }
    let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let kind = header[4];
    if len > pipe_frame::MAX_FRAME {
        return Err(Error::Other(format!("管道帧太长（{len} 字节）")));
    }
    let mut payload = vec![0u8; len.saturating_sub(1)];
    if !payload.is_empty() && !read_exact_or_eof(conn, &mut payload)? {
        return Ok(None);
    }
    Ok(Some(match kind {
        pipe_frame::STOP => Command::Stop,
        pipe_frame::SET_CAPTURE_SIZE => {
            if payload.len() < 8 {
                return Err(Error::Other("抓屏尺寸指令太短".into()));
            }
            Command::SetCaptureSize(
                u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]),
                u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]),
            )
        }
        pipe_frame::INPUT => Command::Input(payload),
        other => {
            return Err(Error::Other(format!("未知的管道帧类型 0x{other:02X}")));
        }
    }))
}

/// 读满 `buf`；对端关了返回 `false`。
fn read_exact_or_eof(conn: &mut NamedPipeConn, buf: &mut [u8]) -> Result<bool> {
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = conn.read(&mut buf[filled..])?;
        if n == 0 {
            return Ok(false);
        }
        filled += n;
    }
    Ok(true)
}

/// 写一帧。
fn write_frame(conn: &mut NamedPipeConn, kind: u8, payload: &[u8]) -> Result<()> {
    let len = payload.len() + 1;
    let mut out = Vec::with_capacity(5 + payload.len());
    out.extend_from_slice(&(len as u32).to_be_bytes());
    out.push(kind);
    out.extend_from_slice(payload);
    conn.write_all(&out)
}

/// 抓屏尺寸的规整（纯函数）。
///
/// * 宽高都必须**偶数**（H.264 的要求；NV12 的行跨度就是宽）；
/// * 任一为 0 → 整体作废（`(0, 0)`）。
pub fn clamp_capture_size(w: u32, h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (0, 0);
    }
    (w & !1, h & !1)
}

/// 要归还的屏幕 DC（`GetDC(None)` 拿到的，用完必须 `ReleaseDC`）。
struct ScreenDc(windows::Win32::Graphics::Gdi::HDC);

impl Drop for ScreenDc {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ReleaseDC(None, self.0);
        }
    }
}

/// 要删除的内存 DC。
struct MemDc(windows::Win32::Graphics::Gdi::HDC);

impl Drop for MemDc {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::DeleteDC(self.0);
        }
    }
}

/// 要删除的 GDI 位图。
struct OwnedBitmap(windows::Win32::Graphics::Gdi::HBITMAP);

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(
                windows::Win32::Graphics::Gdi::HGDIOBJ(self.0 .0),
            );
        }
    }
}

/// 把当前活跃桌面的鼠标光标按缩放比例画进（已经缩放好的）内存 DC 里。
///
/// 主控端隐藏了本地光标，不画就看不见鼠标。光标画成**缩放后的大小**：
/// 位置与大小都按 `out / src` 换算，和整幅画面的比例一致。
#[allow(clippy::too_many_arguments)]
fn draw_cursor_scaled(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    origin_x: i32,
    origin_y: i32,
    src_w: i32,
    src_h: i32,
    out_w: i32,
    out_h: i32,
) {
    use windows::Win32::Graphics::Gdi::DeleteObject;
    use windows::Win32::UI::WindowsAndMessaging::{
        DrawIconEx, GetCursorInfo, GetIconInfo, GetSystemMetrics, CURSORINFO, CURSOR_SHOWING,
        DI_NORMAL, HICON, ICONINFO, SM_CXCURSOR, SM_CYCURSOR,
    };
    unsafe {
        let mut ci = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if GetCursorInfo(&mut ci).is_err()
            || (ci.flags.0 & CURSOR_SHOWING.0) == 0
            || ci.hCursor.is_invalid()
        {
            return;
        }
        let hicon = HICON(ci.hCursor.0);
        let mut hot_x = 0i32;
        let mut hot_y = 0i32;
        let mut ii = ICONINFO::default();
        if GetIconInfo(hicon, &mut ii).is_ok() {
            hot_x = ii.xHotspot as i32;
            hot_y = ii.yHotspot as i32;
            if !ii.hbmMask.is_invalid() {
                let _ = DeleteObject(ii.hbmMask.into());
            }
            if !ii.hbmColor.is_invalid() {
                let _ = DeleteObject(ii.hbmColor.into());
            }
        }
        let scale = |value: i32, src: i32, out: i32| {
            ((value as i64 * out.max(1) as i64) / src.max(1) as i64) as i32
        };
        let x = scale(ci.ptScreenPos.x - origin_x - hot_x, src_w, out_w);
        let y = scale(ci.ptScreenPos.y - origin_y - hot_y, src_h, out_h);
        let cursor_w = scale(GetSystemMetrics(SM_CXCURSOR), src_w, out_w).max(1);
        let cursor_h = scale(GetSystemMetrics(SM_CYCURSOR), src_h, out_h).max(1);
        let _ = DrawIconEx(hdc, x, y, hicon, cursor_w, cursor_h, 0, None, DI_NORMAL);
    }
}

/// GDI 抓屏：把**主屏**一次性等比缩放到 `width × height`（安全桌面上 DXGI 不可用）。
///
/// **一步到位的 `StretchBlt`**（屏幕 DC → 目标尺寸的 DIB 段）：先全尺寸 `BitBlt` 再缩放的话，
/// 4K 一帧要多拷 25 MB，实测只有 3~4 fps；一步到位约 6~7 fps。
/// 再快也快不过「从 Winlogon 桌面读 600 万像素」本身（约 130ms 一帧，实测换缩放模式几乎没差别）。
/// 光标在缩放后的图上按比例画进去。
///
/// 返回 `(宽, 高, BGRA 像素)`（top-down）。
fn capture_gdi(width: u32, height: u32) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, GdiFlush, SelectObject, SetBrushOrgEx,
        SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT,
        DIB_RGB_COLORS, HALFTONE, HGDIOBJ, SRCCOPY,
    };
    use windows::Win32::Graphics::Gdi::{GetDC, HDC};
    let out_w = (width.max(2) & !1) as i32;
    let out_h = (height.max(2) & !1) as i32;
    let (sx, sy, sw, sh) = inject::primary_screen_rect();
    let src_w = sw.max(2);
    let src_h = sh.max(2);
    unsafe {
        let screen = match GetDC(None) {
            hdc if !hdc.is_invalid() => ScreenDc(hdc),
            _ => return None,
        };
        let hdc: HDC = screen.0;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: 40,
                biWidth: out_w,
                // 负高度 = top-down（第 0 行在顶部），正是桌面端要的排列。
                biHeight: -out_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return None;
        };
        if dib.is_invalid() || bits.is_null() {
            return None;
        }
        let dib = OwnedBitmap(dib);
        let mem_dc = match CreateCompatibleDC(Some(hdc)) {
            mem if !mem.is_invalid() => MemDc(mem),
            _ => return None,
        };
        let old = SelectObject(mem_dc.0, HGDIOBJ(dib.0 .0));
        // `HALFTONE` 缩小不丢字（`STRETCH_DELETESCANS` 会把密码框的文字抽稀）；
        // 文档要求切换到 HALFTONE 后重设画刷原点。
        let _ = SetStretchBltMode(mem_dc.0, HALFTONE);
        let _ = SetBrushOrgEx(mem_dc.0, 0, 0, None);
        let copied = StretchBlt(
            mem_dc.0,
            0,
            0,
            out_w,
            out_h,
            Some(hdc),
            sx,
            sy,
            src_w,
            src_h,
            SRCCOPY | CAPTUREBLT,
        );
        let _ = GdiFlush();
        if !copied.as_bool() {
            let _ = SelectObject(mem_dc.0, old);
            return None;
        }
        draw_cursor_scaled(mem_dc.0, sx, sy, src_w, src_h, out_w, out_h);
        let _ = GdiFlush();
        let len = (out_w as usize) * (out_h as usize) * 4;
        let pixels = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
        // 位图要先从 DC 里换出来才能删除。
        let _ = SelectObject(mem_dc.0, old);
        Some((out_w as u32, out_h as u32, pixels))
    }
}

/// 让 helper 把当前桌面状态写进管道（诊断用）。
pub fn report_state(conn: &mut NamedPipeConn, state: SecureState) -> Result<()> {
    write_frame(conn, pipe_frame::SECURE_STATE, &[state.to_u8()])
}

/// 写一行文本到管道（诊断用）。
pub fn write_diagnostic(conn: &mut NamedPipeConn, text: &str) -> Result<()> {
    conn.write_line(text)
}

/// 从管道读一行（诊断用）。
pub fn read_diagnostic(conn: &mut NamedPipeConn) -> Result<String> {
    let mut out = String::new();
    conn.read_line(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::secure::pipe::NamedPipeServer;
    use crate::desktop::secure::pipe_frame;

    /// **helper 能连上管道并回显挑战码**（C1 的端到端验证）。
    ///
    /// 之前 `secure-desktop-helper` 子命令**根本没在 `main.rs` 里注册** ——
    /// 守护进程起 helper 时 clap 直接报错退出，整条安全桌面通路是死的。
    /// 这条测试直接起一个 helper 进程内的 `run_helper`（不需要 SYSTEM），
    /// 验证它能连上管道。
    #[test]
    fn helper_能连上管道并回显挑战码() {
        let session_id = crate::desktop::secure::windows_impl::active_console_session();
        let challenge = pipe::random_challenge();
        let pipe_name = crate::desktop::secure::pipe_name_for(session_id, &challenge);
        // **测试用宽松 ACL**：生产 ACL 只放行 SYSTEM 与管理员，
        // 普通用户进程连不上（`CreateFileW` 还会一直阻塞）。
        let server =
            NamedPipeServer::create_with_sddl(&pipe_name, "D:(A;;GA;;;WD)").expect("建管道");

        // 起一个线程跑 helper（它是阻塞的主循环）。
        let helper_name = pipe_name.clone();
        let helper_challenge = challenge.clone();
        let handle =
            std::thread::spawn(move || run_helper(&helper_name, &helper_challenge, session_id));

        // 等 helper 连上。
        let mut conn = server.accept(&challenge).expect("helper 应该能连上管道");

        // **发 STOP** —— helper 收到就该退出（I1）。
        conn.write_frame(pipe_frame::STOP, &[]).expect("发 STOP");

        // helper 应该在几秒内退出。
        let result = handle.join().expect("helper 线程不该 panic");
        assert!(result.is_ok(), "helper 收到 STOP 后应正常退出：{result:?}");
    }

    #[test]
    fn 抓屏尺寸被夹成偶数() {
        assert_eq!((122, 456), clamp_capture_size(123, 456));
        assert_eq!((124, 456), clamp_capture_size(124, 457));
    }

    #[test]
    fn 抓屏尺寸有一边为零就作废() {
        assert_eq!((0, 0), clamp_capture_size(0, 10));
        assert_eq!((0, 0), clamp_capture_size(10, 0));
        assert_eq!((0, 0), clamp_capture_size(0, 0));
    }
}
