//! **安全桌面**的帧来源与输入路由（被控端桌面进程侧）。
//!
//! ## 两个状态
//!
//! | 安全桌面状态 | 帧来源 | 输入去向 |
//! | --- | --- | --- |
//! | `Normal`（正常桌面） | 桌面端 DXGI 抓屏（一期） | 桌面端本地注入（一期） |
//! | `LockApp`（锁屏画面） | 桌面端 DXGI 抓屏（**不变** —— LockApp 在普通桌面上） | 桌面端本地注入（**不变**） |
//! | `LogonUi`（登录界面） | **helper** 抓（Winlogon 桌面） | **helper** 注入 |
//! | `Consent`（UAC 同意框） | **helper** 抓 | **helper** 注入 |
//!
//! **输入路由是二选一，不是「同时」** —— 安全桌面态下桌面端**不**本地注入，
//! 否则鼠标在被控端本地也会动。

use meshlink_core::desktop::secure::SecureState;
use meshlink_core::error::{Error, Result};

use super::{Capturer, MonitorInfo, RawFrame};

/// 帧来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameSource {
    /// 桌面端自己抓（DXGI）。
    Desktop,
    /// helper 抓（安全桌面）。
    Secure,
}

/// 输入去向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputRoute {
    /// 桌面端本地注入。
    Local,
    /// 发给 helper 注入。
    Secure,
}

/// 安全桌面状态 → （帧来源，输入去向）。
///
/// **纯函数** —— 状态机的一切都在这里，测试直接钉住。
pub fn route_for(state: SecureState) -> (FrameSource, InputRoute) {
    match state {
        // 正常桌面：本地 DXGI 抓屏 + 本地注入（若前台是管理员提权窗口，由 host 自动兜底转交 helper）。
        SecureState::Normal => (FrameSource::Desktop, InputRoute::Local),
        // 锁屏画面（Windows 11 的锁屏时钟壁纸由 SYSTEM 级的 LogonUI 承载在 Default 桌面上）：
        // 画面仍在 Default 桌面可抓，但普通用户进程的 SendInput 会被 UIPI 拦截（返回 0），输入必须走 helper。
        SecureState::LockApp => (FrameSource::Desktop, InputRoute::Secure),
        // 登录界面与 UAC 同意框在 Winlogon 安全桌面上，抓屏与注入都必须走 helper。
        SecureState::LogonUi | SecureState::Consent => (FrameSource::Secure, InputRoute::Secure),
    }
}

/// 安全桌面状态 → 线上的 `SecureState` 帧负载（1 字节）。
pub fn state_payload(state: SecureState) -> Vec<u8> {
    vec![state.to_u8()]
}

/// 安全桌面通道：与守护进程之间那条 `role=secure` 的连接。
///
/// 桌面端通过它：
///
/// * **读**：helper 的原始帧与状态（由 [`SecureBridge::spawn_reader`] 后台读）；
/// * **写**：把主控端的输入事件转发给 helper（helper 在安全桌面上注入）。
pub struct SecureBridge {
    /// 写半部（发输入 / 改抓屏尺寸）。
    write: tokio::sync::Mutex<tokio::net::tcp::OwnedWriteHalf>,
}

impl SecureBridge {
    /// 用写半部建出来（读半部交给 [`spawn_reader`]）。
    pub fn new(write: tokio::net::tcp::OwnedWriteHalf) -> Self {
        Self {
            write: tokio::sync::Mutex::new(write),
        }
    }

    /// 把一个输入事件转发给 helper（**负载与 QUIC 流上的 Input 逐字节相同**）。
    pub async fn send_input(&self, payload: &[u8]) -> Result<()> {
        self.send_frame(meshlink_core::desktop::secure::pipe_frame::INPUT, payload)
            .await
    }

    /// 告诉 helper 改成按这个尺寸抓（helper 抓全屏再让桌面端缩放太浪费带宽）。
    pub async fn send_capture_size(&self, width: u32, height: u32) -> Result<()> {
        let mut payload = Vec::with_capacity(8);
        payload.extend_from_slice(&width.to_be_bytes());
        payload.extend_from_slice(&height.to_be_bytes());
        self.send_frame(
            meshlink_core::desktop::secure::pipe_frame::SET_CAPTURE_SIZE,
            &payload,
        )
        .await
    }

    /// 写一帧管道协议（`[u32 len][u8 type][payload]`）。
    async fn send_frame(&self, kind: u8, payload: &[u8]) -> Result<()> {
        use tokio::io::AsyncWriteExt;
        let len = payload.len() + 1;
        let mut out = Vec::with_capacity(5 + payload.len());
        out.extend_from_slice(&(len as u32).to_be_bytes());
        out.push(kind);
        out.extend_from_slice(payload);
        let mut write = self.write.lock().await;
        write
            .write_all(&out)
            .await
            .map_err(|err| Error::Other(format!("写安全桌面通道失败：{err}")))
    }
}

/// helper 的帧放在这里（后台读任务放，抓屏任务取）。
#[derive(Debug, Default)]
pub struct FrameSlot {
    frame: std::sync::Mutex<Option<RawFrame>>,
}

impl FrameSlot {
    /// 放一帧进去（**覆盖旧的** —— 旧帧已经过时了）。
    pub fn put(&self, frame: RawFrame) {
        let mut guard = self.frame.lock().expect("帧槽锁中毒了");
        *guard = Some(frame);
    }

    /// 取走当前这一帧（没有就是 `None`）。
    pub fn take(&self) -> Option<RawFrame> {
        let mut guard = self.frame.lock().expect("帧槽锁中毒了");
        guard.take()
    }
}

/// 帧来源的切换器：按当前路由决定用本地抓屏还是 helper 的帧。
pub struct SwitchingCapturer {
    /// 本地抓屏（DXGI）。
    local: Box<dyn Capturer>,
    /// helper 抓的帧。
    secure: Box<dyn Capturer>,
    /// 当前路由（被后台读任务更新）。
    route: std::sync::Arc<std::sync::Mutex<(FrameSource, InputRoute)>>,
}

impl SwitchingCapturer {
    /// 建一个切换器。
    pub fn new(
        local: Box<dyn Capturer>,
        secure: Box<dyn Capturer>,
        route: std::sync::Arc<std::sync::Mutex<(FrameSource, InputRoute)>>,
    ) -> Self {
        Self {
            local,
            secure,
            route,
        }
    }

    /// 当前路由。
    pub fn route(&self) -> (FrameSource, InputRoute) {
        *self.route.lock().expect("路由锁中毒了")
    }
}

impl Capturer for SwitchingCapturer {
    fn monitors(&self) -> Vec<MonitorInfo> {
        self.local.monitors()
    }

    fn active_monitor(&self) -> Option<MonitorInfo> {
        self.local.active_monitor()
    }

    fn desktop_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        self.local.desktop_bounds()
    }

    fn capture(&mut self) -> Result<RawFrame> {
        match self.route().0 {
            FrameSource::Desktop => self.local.capture(),
            FrameSource::Secure => self.secure.capture(),
        }
    }

    /// **光标要不要烤进帧** —— 转发给本地抓屏器。
    fn set_cursor_in_frame(&mut self, value: bool) {
        self.local.set_cursor_in_frame(value);
    }

    /// 光标状态 —— 只有本地桌面才有（helper 抓的帧里没有光标信息）。
    fn cursor_sample(&mut self) -> Option<super::CursorSample> {
        match self.route().0 {
            FrameSource::Desktop => self.local.cursor_sample(),
            FrameSource::Secure => None,
        }
    }

    /// 光标图案 —— 同上。
    fn cursor_shape_rgba(&mut self) -> Option<super::CursorShapeInfo> {
        match self.route().0 {
            FrameSource::Desktop => self.local.cursor_shape_rgba(),
            FrameSource::Secure => None,
        }
    }

    fn capture_fresh(&mut self, timeout_ms: u32) -> Result<Option<RawFrame>> {
        match self.route().0 {
            FrameSource::Desktop => match self.local.capture_fresh(timeout_ms) {
                // 本地抓不到（桌面刚切到 Winlogon、helper 的状态帧还没到）：helper 有帧就用 helper 的。
                Err(err) => match self.secure.capture_fresh(timeout_ms) {
                    Ok(Some(frame)) => Ok(Some(frame)),
                    _ => Err(err),
                },
                other => other,
            },
            // helper 的帧是「有就一帧」—— 没有就是没有（不是超时）。
            FrameSource::Secure => self.secure.capture_fresh(timeout_ms),
        }
    }
}

/// 安全桌面的**读任务**：从 `role=secure` 连接读 helper 的帧与状态。
///
/// * `PIPE_SECURE_STATE` → 更新路由（帧来源 + 输入去向）；
/// * `PIPE_RAW_FRAME` → 放进帧槽。
///
/// 跑在自己的任务里，与主循环并行。
pub fn spawn_reader(
    mut read: tokio::net::tcp::OwnedReadHalf,
    slot: std::sync::Arc<FrameSlot>,
    route: std::sync::Arc<std::sync::Mutex<(FrameSource, InputRoute)>>,
    // **状态变化通知**（`SecureState` 的字节值）——
    // 读任务收到 helper 报的状态后从这里推出去；
    // `pump` 收到就往线上发一帧 `SecureState`（主控端靠它显示锁屏状态、
    // 弹密码框）。**没有这条，主控端永远看不到锁屏。**
    state_tx: tokio::sync::mpsc::Sender<u8>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_state: Option<SecureState> = None;
        loop {
            match read_pipe_frame(&mut read).await {
                Ok(Some((kind, payload))) => match kind {
                    meshlink_core::desktop::secure::pipe_frame::SECURE_STATE => {
                        if payload.is_empty() {
                            continue;
                        }
                        let Some(state) =
                            meshlink_core::desktop::secure::SecureState::from_u8(payload[0])
                        else {
                            continue;
                        };
                        let new_route = route_for(state);
                        // **锁的作用域不能跨 await**（`MutexGuard` 不是 `Send`）——
                        // 路由变化与安全桌面状态变化分开判：例如 `LogonUi ↔ Consent` 路由相同但状态不同，
                        // 都必须如实通知主控端。
                        {
                            let mut guard = route.lock().expect("路由锁中毒了");
                            if *guard != new_route {
                                *guard = new_route;
                                tracing::info!("安全桌面路由切换：{state:?} → {new_route:?}");
                            }
                        }
                        if last_state != Some(state) {
                            last_state = Some(state);
                            let _ = state_tx.send(state.to_u8()).await;
                        }
                    }
                    meshlink_core::desktop::secure::pipe_frame::RAW_FRAME => {
                        if payload.len() < 12 {
                            continue;
                        }
                        let width =
                            u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                        let height =
                            u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
                        let stride =
                            u32::from_be_bytes([payload[8], payload[9], payload[10], payload[11]])
                                as usize;
                        let pixels = &payload[12..];
                        if stride == 0 || pixels.len() < stride * height as usize {
                            continue;
                        }
                        slot.put(RawFrame {
                            width,
                            height,
                            data: pixels[..stride * height as usize].to_vec(),
                        });
                    }
                    _ => {}
                },
                Ok(None) => break,
                Err(err) => {
                    tracing::info!("安全桌面通道结束：{err}");
                    break;
                }
            }
        }
    })
}

/// 从管道连接里读一帧（`[u32 len][u8 type][payload]`）。
///
/// 返回 `None` = 对端关了。
async fn read_pipe_frame(
    read: &mut tokio::net::tcp::OwnedReadHalf,
) -> Result<Option<(u8, Vec<u8>)>> {
    use tokio::io::AsyncReadExt;
    let mut header = [0u8; 5];
    match read.read_exact(&mut header).await {
        Ok(_) => {}
        Err(_) => return Ok(None),
    }
    let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if len == 0 || len > meshlink_core::desktop::secure::pipe_frame::MAX_FRAME {
        return Err(Error::Other(format!("管道帧长度不对（{len}）")));
    }
    let mut payload = vec![0u8; len - 1];
    if !payload.is_empty() {
        read.read_exact(&mut payload)
            .await
            .map_err(|err| Error::Other(format!("读管道帧失败：{err}")))?;
    }
    Ok(Some((header[4], payload)))
}

/// helper 帧的抓屏器（从 [`FrameSlot`] 取）。
///
/// **不重复创建本地 `WindowsCapturer`**：显示器列表与几何统一由外层 `SwitchingCapturer::local` 提供，
/// 避免同一进程对同一显示器二次调用 `IDXGIOutput1::DuplicateOutput` 触发 `0x80070057`。
pub struct SecureSource {
    /// 帧槽。
    slot: std::sync::Arc<FrameSlot>,
}

impl SecureSource {
    /// 建一个。
    pub fn new(slot: std::sync::Arc<FrameSlot>) -> Self {
        Self { slot }
    }
}

impl Capturer for SecureSource {
    fn monitors(&self) -> Vec<MonitorInfo> {
        Vec::new()
    }

    fn active_monitor(&self) -> Option<MonitorInfo> {
        None
    }

    fn desktop_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        None
    }

    fn capture(&mut self) -> Result<RawFrame> {
        self.slot
            .take()
            .ok_or_else(|| Error::Other("安全桌面还没有帧".to_string()))
    }

    fn capture_fresh(&mut self, _timeout_ms: u32) -> Result<Option<RawFrame>> {
        Ok(self.slot.take())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 锁屏画面本地抓屏但输入走_helper_防_uipi_拦截() {
        let (src, route) = route_for(SecureState::LockApp);
        assert_eq!(src, FrameSource::Desktop);
        assert_eq!(route, InputRoute::Secure);
    }

    #[test]
    fn 登录界面与_uac_走_helper() {
        for state in [SecureState::LogonUi, SecureState::Consent] {
            let (src, route) = route_for(state);
            assert_eq!(src, FrameSource::Secure);
            assert_eq!(route, InputRoute::Secure);
        }
    }

    #[test]
    fn 正常桌面走本地() {
        let (src, route) = route_for(SecureState::Normal);
        assert_eq!(src, FrameSource::Desktop);
        assert_eq!(route, InputRoute::Local);
    }

    #[test]
    fn 帧槽放进去能取出来() {
        let slot = FrameSlot::default();
        assert!(slot.take().is_none());
        let frame = RawFrame {
            width: 1920,
            height: 1080,
            data: vec![1, 2, 3],
        };
        slot.put(frame.clone());
        let got = slot.take().expect("应该取得到帧");
        assert_eq!(got.width, 1920);
        assert_eq!(got.data, vec![1, 2, 3]);
        // 取走了就没了（不重复送同一帧）。
        assert!(slot.take().is_none());
    }

    #[test]
    fn 状态负载是一个字节() {
        assert_eq!(state_payload(SecureState::Normal), vec![0]);
        assert_eq!(state_payload(SecureState::LockApp), vec![1]);
        assert_eq!(state_payload(SecureState::LogonUi), vec![2]);
        assert_eq!(state_payload(SecureState::Consent), vec![3]);
    }
}
