# 串流远程桌面 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use subagent-driven-development (recommended) or executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在 meshlink 已有的 P2P QUIC 链路上加一个串流远程桌面模块：被控端抓屏 → H.264 编码 → 走现有 QUIC 流 → 主控端 WebCodecs 解码渲染 + 键鼠注入，全程复用既有直连（换路对会话透明）。

**Architecture:** 新增流类型 `0x04`（`TAG_DESKTOP`），一条 QUIC 双向流承载整个会话（控制 + 帧同流，用帧类型区分）。被控端的抓屏/编码在**桌面端进程**（守护进程在 Session 0 抓不到屏），经一座 `127.0.0.1` 的本地桥接到守护进程持有的 QUIC 流；主控端解码渲染在 WebView 里用 WebCodecs。帧协议只有一份实现（`meshlink-core::desktop::frame`），纯函数，三平台 CI 都能测。

**Tech Stack:** Rust 2021（workspace，rust-version 1.85）+ quinn 0.11 + tokio；Vue 3 + TypeScript + Naive UI + Pinia（`packages/ui`）；Tauri v2（桌面端 / 安卓端独立工程）；WebCodecs `VideoDecoder`（H.264 Annex-B）；OpenH264（`openh264-sys2`，`cc` 源码构建）。

**Spec:** `docs/superpowers/specs/2026-11-28-remote-desktop-design.md`（设计与本文档一起读；本文档只写「实施者不能自己决定的东西」）。

---

## Global Constraints

- **语言**：代码注释、日志、文档、提交信息一律中文；提交信息用 Conventional Commits（`feat(core): …` / `fix(ui): …` / `chore(daemon): …`）。
- **质量门**（每个任务结束前都要过）：
  - 根 workspace：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。
  - 桌面端 / 安卓端**独立工程**（根 workspace 的 `exclude` 排除了它们）：各自 `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`。
  - 前端：`pnpm --filter @meshlink/ui typecheck`、`pnpm --filter @meshlink/web typecheck`、`pnpm --filter @meshlink/desktop typecheck`（若存在）+ `pnpm -r test`。
- **协议常量不得随手改**：ALPN `meshlink/3` 不变；虚拟网段 `100.66.0.0/16` 不变；本地 API 端口 `47832` 不变；Web 控制台端口 `47831` 不变。
- **不改链路层**：`crates/meshlink-core/src/link/` 一行不动（`board.rs` 的 `set_route` / 改写语义、`HANDOFF §4.5` 的全部边界）。
- **不改现有 JSON 形状**：本地 API 只**加** `Request` 变体与 `EventSnapshot` 版本槽；现有字段一个不改、一个不删。
- **旧对端兼容**：新流类型走现有 `warn + recv.stop(0)` 路径，旧版本对端**优雅丢流**，连接不带崩。
- **不提权**：桌面端抓屏 / 注入全在**普通用户权限**的桌面端进程里；守护进程里**不出现任何抓屏 / 注入代码**；桌面端 WebView 进程永远不提权。
- **新依赖许可**：只用 BSD / Apache-2.0 / MIT 系（与仓库 MIT 兼容）；`rustls` 继续走 `ring`，**不得引入 aws-lc-rs**。
- **纯函数优先**：协议编解码、键码翻译、码率决策、信任判定**全部写成纯函数放 `meshlink-core`**，这样 Windows CI 上就能测 Linux / macOS 的代码路径。
- **平台代码门禁**：平台专属依赖只出现在 `[target.'cfg(...)'.dependencies]` 与按 `#[cfg]` 门禁的模块里；未支持的平台要有**降级桩而不是编译失败**。
- **UI 文案**：客观克制，只保留业务标签、数据展示与标准化交互占位符；不加解释性备注。
- **移动优先**：新增界面在 <1024px（移动/安卓）与 ≥1024px（桌面）两种布局下都要可用；单一 CSS 断点 1024px。

---

## Review Focus

下面五类输入/状况是「规格说了软件该做什么，但任何任务的测试都没覆盖」的地方，各自钉在对应任务的步骤里。

1. **对端是安卓或旧版守护进程**（没有 `accept_bi` 消费者）→ 主控端开流后**永远不会收到 `HelloAck`**。期望：5 s 内判为「对方设备不支持远程桌面」，会话关闭，不挂死。→ 钉在 Task 6。
2. **被控端桌面端没开** → 守护进程 accept 到 `0x04` 流但找不到宿主。期望：回 `End{reason:"no_host"}` 并关流，主控端显示「对方设备未打开 MeshLink 桌面端」。→ 钉在 Task 6。
3. **共享网络里其他账号的设备**（`account_devices` 在共享网络里是全网设备，且 `AccountDeviceView` 没有账号字段）→ 期望：`trust::peer_trusted` 的两种模式行为确定，`SameAccount` 模式在缺字段时**拒绝**（fail-closed）。→ 钉在 Task 2。
4. **帧通道堵住**（Tauri `Channel` 与 WebCodecs `decodeQueueSize` 都是无界的）→ 期望：延迟**不随时间累积**，旧帧被丢弃且立刻请求关键帧。→ 钉在 Task 8。
5. **输入事件在失焦时仍有键按下** → 期望：所有按下的键都被补发 `up`，被控端不会「卡住一个修饰键」。→ 钉在 Task 8。

---

## 文件结构

```text
crates/meshlink-core/src/desktop/          新模块：纯协议 + 纯算法，零平台代码
  mod.rs          门面：Session 状态机、错误类型、DesktopSessionView
  frame.rs        帧类型常量 + 编解码（大端、保留位校验、MAX_FRAME）
  keys.rs         跨平台语义键码表 + 三平台翻译（纯函数）
  control.rs      Feedback → 编码参数决策（纯函数）
  negotiate.rs    Hello / HelloAck 合并（纯函数，serde(default)）
  trust.rs        peer_trusted（纯函数，§12 Q1 的两种模式）

crates/meshlink-core/src/stream.rs          改：TAG_DESKTOP = 0x04 + read_tag 白名单
crates/meshlink-core/src/tunnel.rs          改：accept_tunnel 加 0x04 分派（回调钩子）
crates/meshlink-core/src/api/mod.rs         改：Request +7 变体、EventSnapshot 加槽、ApiEvent::Desktop
crates/meshlink-core/src/api/ndjson.rs      改：snapshot_events 加槽
crates/meshlink-core/src/api/web.rs         改：GET /api/desktop/{id}/frames + 拒绝 DesktopHostRegister
crates/meshlink-core/src/lib.rs             改：pub mod desktop;

crates/meshlink-daemon/src/desktop.rs       新：宿主登记、host_port、会话表、帧通道、ApiHandler 分支
crates/meshlink-daemon/src/forward.rs       改：0x04 交给 desktop::HostBridge
crates/meshlink-daemon/src/app.rs           改：ApiHandler 分支 + desktop_peer_trusted + 事件发布
crates/meshlink-daemon/src/lib.rs           改：pub mod desktop;

apps/desktop/src-tauri/src/desktop_host/    新：被控宿主（mod.rs + windows.rs + linux.rs + macos.rs）
apps/desktop/src-tauri/src/desktop_view.rs  新：主控：独立 Client + frame_port → Channel
apps/desktop/src-tauri/src/commands.rs      改：加 remote_* 命令
apps/desktop/src-tauri/src/lib.rs           改：注册命令
apps/desktop/src-tauri/src/tray.rs          改：「正在被控」提示
apps/desktop/src-tauri/Cargo.toml           改：tokio io-util + 平台依赖

apps/android/src-tauri/src/desktop_view.rs  新：主控（Link.conn 直读）
apps/android/src-tauri/src/commands.rs      改：加 remote_* 命令
apps/android/src-tauri/src/lib.rs           改：注册命令

apps/web/src/bridge.ts                      改：remoteDesktop* 方法
packages/ui/src/bridge.ts                   改：remoteDesktop* 可选方法
packages/ui/src/api/types.ts                改：Desktop* 类型 + capabilities + ApiEvent
packages/ui/src/stores/remote.ts            新：会话 store
packages/ui/src/components/RemoteVideo.vue  新：canvas + WebCodecs + 有界队列
packages/ui/src/components/RemoteToolbar.vue 新：悬浮工具栏
packages/ui/src/pages/RemoteDesktopPage.vue 新：查看器页
packages/ui/src/router/index.ts             改：加路由
packages/ui/src/__tests__/pageHarness.ts    改：createTestRouter 加路由
packages/ui/src/stores/__tests__/fakeBridge.ts 改：同步
```

---

### Task 1: 串流帧协议（core 纯协议）

**Files:**
- Create: `crates/meshlink-core/src/desktop/mod.rs`
- Create: `crates/meshlink-core/src/desktop/frame.rs`
- Modify: `crates/meshlink-core/src/lib.rs`（加 `pub mod desktop;`）
- Modify: `crates/meshlink-core/src/stream.rs`（加 `TAG_DESKTOP` + `read_tag` 白名单）
- Test: `crates/meshlink-core/src/desktop/frame.rs`（模块内 `#[cfg(test)]`）

**Interfaces:**
- Consumes: 无（起点任务）
- Produces:
  - `pub const TAG_DESKTOP: u8 = 0x04;`（在 `crate::stream`）
  - `crate::desktop::frame` 模块，公开：
    - `pub const MAX_FRAME: usize = 16 * 1024 * 1024;`
    - `pub enum FrameType { Hello = 0x01, HelloAck = 0x02, Video = 0x03, KeyframeReq = 0x04, Input = 0x05, Feedback = 0x06, End = 0x07, Heartbeat = 0x08 }`
    - `pub struct Frame { pub kind: FrameType, pub payload: Vec<u8> }`
    - `pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Frame>`
    - `pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, frame: &Frame) -> Result<()>`
    - `pub fn encode_frame(frame: &Frame) -> Result<Vec<u8>>` / `pub fn decode_frame(bytes: &[u8]) -> Result<Frame>`（纯函数，同步版，便于单测）
    - `pub const FLAG_KEYFRAME: u8 = 0x01;`
    - `pub struct VideoPayload { pub pts_us: u64, pub keyframe: bool, pub data: Vec<u8> }` + `pub fn encode_video(&VideoPayload) -> Vec<u8>` / `pub fn decode_video(&[u8]) -> Result<VideoPayload>`
    - `pub struct Feedback { pub recv_frames: u32, pub lost_frames: u32, pub dec_ms: u32, pub queue_ms: u32 }` + `pub fn encode_feedback(&Feedback) -> Vec<u8>` / `pub fn decode_feedback(&[u8]) -> Result<Feedback>`
    - `pub struct InputEvent { pub kind: InputKind, pub x: u16, pub y: u16, pub button: u8, pub down: bool, pub dx: i16, pub dy: i16, pub vk: u16, pub scancode: u16, pub text: String }` + `pub enum InputKind { MouseMove = 0x01, MouseButton = 0x02, MouseWheel = 0x03, Key = 0x04, Text = 0x05 }` + `pub fn encode_input(&InputEvent) -> Vec<u8>` / `pub fn decode_input(&[u8]) -> Result<InputEvent>`
    - `pub const REASON_DONE: &str = "done"` 等：`End` 的 reason 用 `String` 传，不做枚举（便于以后加）。

- [ ] **Step 1: 写失败的测试**

在 `crates/meshlink-core/src/desktop/frame.rs` 末尾加测试模块：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 帧往返() {
        let frame = Frame { kind: FrameType::Video, payload: vec![1, 2, 3] };
        let bytes = encode_frame(&frame);
        assert_eq!(bytes[0..4], [0, 0, 0, 4], "长度是大端 u32 且含类型字节");
        assert_eq!(decode_frame(&bytes).unwrap(), frame);
    }

    #[test]
    fn 帧长上限被拒() {
        let bytes = vec![0xFFu8; 8];
        assert!(decode_frame(&bytes).is_err());
    }

    #[test]
    fn 帧被截断被拒() {
        let frame = Frame { kind: FrameType::Video, payload: vec![9; 10] };
        let mut bytes = encode_frame(&frame);
        bytes.truncate(bytes.len() - 3);
        assert!(decode_frame(&bytes).is_err());
    }

    #[test]
    fn 视频负载往返保留关键帧标记() {
        let payload = VideoPayload { pts_us: 0x0102_0304_0506_0708, keyframe: true, data: vec![0xAA; 32] };
        let bytes = encode_video(&payload);
        let back = decode_video(&bytes).unwrap();
        assert_eq!(back.pts_us, payload.pts_us);
        assert!(back.keyframe);
        assert_eq!(back.data, payload.data);
    }

    #[test]
    fn 视频负载的保留位非零被拒() {
        let mut bytes = encode_video(&VideoPayload { pts_us: 1, keyframe: true, data: vec![] });
        bytes[8] |= 0x80; // flags 的保留位
        assert!(decode_video(&bytes).is_err());
    }

    #[test]
    fn 反馈计数是累计值() {
        let fb = Feedback { recv_frames: 100, lost_frames: 3, dec_ms: 12, queue_ms: 40 };
        assert_eq!(decode_feedback(&encode_feedback(&fb)).unwrap(), fb);
    }

    #[test]
    fn 输入事件往返() {
        let ev = InputEvent { kind: InputKind::Key, x: 0, y: 0, button: 0, down: true, dx: 0, dy: 0, vk: 0x41, scancode: 0x1E, text: String::new() };
        assert_eq!(decode_input(&encode_input(&ev)).unwrap(), ev);
    }

    #[test]
    fn 文本事件带_utf8() {
        let ev = InputEvent { kind: InputKind::Text, x: 0, y: 0, button: 0, down: false, dx: 0, dy: 0, vk: 0, scancode: 0, text: "你好".into() };
        assert_eq!(decode_input(&encode_input(&ev)).unwrap().text, "你好");
    }

    #[test]
    fn 未知帧类型被拒() {
        let mut bytes = vec![0u8; 5];
        bytes[0..4].copy_from_slice(&1u32.to_be_bytes());
        bytes[4] = 0x7F;
        assert!(decode_frame(&bytes).is_err());
    }
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-core desktop::frame`
Expected: 编译失败（`super::*` 找不到 `Frame` 等符号）。

- [ ] **Step 3: 实现 `frame.rs`**

在 `crates/meshlink-core/src/desktop/frame.rs` 写：

```rust
//! 串流远程桌面的**帧协议**（两端各一份，必须逐字节一致）。
//!
//! 一条 QUIC 双向流（流类型 [`crate::stream::TAG_DESKTOP`] = 0x04）承载整个会话：
//! 控制与帧走同一条流，用帧类型区分。
//!
//! ```text
//! 帧：[u32 len（大端，含类型字节）][u8 frame_type][payload]
//! ```
//!
//! **约定**：所有多字节整数**大端**；`pts_us` 是被控端单调时钟的微秒数；
//! `flags` 的保留位**必须为 0**（非零即协议错误）。

use std::io;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{Error, Result};

/// 帧长度上限（16 MiB）：超过即视为协议错误。
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

/// 视频帧的「关键帧」标志位（其余位保留，必须为 0）。
pub const FLAG_KEYFRAME: u8 = 0x01;
```

然后依次实现（签名照抄上面的 Interfaces 块）：

- `pub enum FrameType` —— `#[derive(Debug, Clone, Copy, PartialEq, Eq)]`，`#[repr(u8)]`，变体值照 Interfaces。
  - `impl FrameType { pub fn from_u8(v: u8) -> Result<Self> }`（不认识 → `Err(Error::Other("未知的帧类型 0x…"))`）。
- `pub struct Frame { pub kind: FrameType, pub payload: Vec<u8> }` —— `#[derive(Debug, Clone, PartialEq, Eq)]`。
- `pub fn encode_frame(frame: &Frame) -> Vec<u8>` —— `len = 1 + payload.len()`（u32 大端）+ 类型字节 + payload；`payload.len() + 1 > MAX_FRAME` 时**只返回空 Vec**（调用方用 `write_frame` 报错；纯函数不能返回 Result 吗——**改用 `Result<Vec<u8>>`**）。
  - **修正**：签名改为 `pub fn encode_frame(frame: &Frame) -> Result<Vec<u8>>`，超限返回 `Err`。
- `pub fn decode_frame(bytes: &[u8]) -> Result<Frame>` —— 长度不足 5 字节 → 错；`len` > `MAX_FRAME` → 错；`bytes.len() != 4 + len` → 错（截断 / 多余都拒）；类型不认识 → 错。
- `pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, frame: &Frame) -> Result<()>` —— `w.write_all(&encode_frame(frame)?).await`。
- `pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Frame>` —— 先读 4 字节大端 len，校验 `len >= 1 && len <= MAX_FRAME`，再读 `len` 字节，`decode_frame`。
- `pub struct VideoPayload { pub pts_us: u64, pub keyframe: bool, pub data: Vec<u8> }` —— `#[derive(Debug, Clone, PartialEq, Eq)]`。
  - `pub fn encode_video(&VideoPayload) -> Vec<u8>` —— `[u64 大端 pts][u8 flags][data]`。
  - `pub fn decode_video(bytes: &[u8]) -> Result<VideoPayload>` —— 长度 < 9 → 错；`flags & !FLAG_KEYFRAME != 0` → 错（保留位非零）。
- `pub struct Feedback { pub recv_frames: u32, pub lost_frames: u32, pub dec_ms: u32, pub queue_ms: u32 }` —— `#[derive(Debug, Clone, Copy, PartialEq, Eq)]`。
  - `pub fn encode_feedback(&Feedback) -> Vec<u8>` —— 4 个 u32 大端。
  - `pub fn decode_feedback(bytes: &[u8]) -> Result<Feedback>` —— 长度必须正好 16。
- `pub enum InputKind { MouseMove = 0x01, MouseButton = 0x02, MouseWheel = 0x03, Key = 0x04, Text = 0x05 }` —— `#[derive(Debug, Clone, Copy, PartialEq, Eq)]`。
- `pub struct InputEvent { pub kind: InputKind, pub x: u16, pub y: u16, pub button: u8, pub down: bool, pub dx: i16, pub dy: i16, pub vk: u16, pub scancode: u16, pub text: String }` —— `#[derive(Debug, Clone, PartialEq, Eq)]`。
  - `pub fn encode_input(&InputEvent) -> Vec<u8>` —— `[u8 kind]` + 按 kind 追加：`MouseMove` → `[u16 x][u16 y]`；`MouseButton` → `[u8 button][u8 down]`；`MouseWheel` → `[i16 dx][i16 dy]`；`Key` → `[u16 vk][u8 down][u16 scancode]`；`Text` → UTF-8 字节。
  - `pub fn decode_input(bytes: &[u8]) -> Result<InputEvent>` —— 按 kind 读对应字段；其余字段填默认值；`Text` 用 `String::from_utf8`（非法 → 错）。

`crates/meshlink-core/src/desktop/mod.rs`：

```rust
//! 串流远程桌面的**协议与算法**（纯逻辑，无平台代码）。
//!
//! 分工：
//!
//! * [`frame`] —— 帧的编解码（两端各一份，必须逐字节一致）。
//! * [`keys`] —— 跨平台语义键码表与各平台翻译。
//! * [`control`] —— 接收端反馈 → 编码参数决策。
//! * [`negotiate`] —— Hello / HelloAck 的参数合并。
//! * [`trust`] —— 「谁可以控我」的判定。

pub mod control;
pub mod frame;
pub mod keys;
pub mod negotiate;
pub mod trust;
```

（`keys` / `control` / `negotiate` / `trust` 四个模块在后续任务里填；本任务先只建 `frame`，`mod.rs` 里**只写 `pub mod frame;`**，避免空模块编译不过。后续任务再逐个加。）

`crates/meshlink-core/src/lib.rs` —— 在 `pub mod dnsconf;` 之后加 `pub mod desktop;`。

`crates/meshlink-core/src/stream.rs` —— 在 `TAG_PROBE` 之后加：

```rust
/// **串流远程桌面会话流**：一条双向流承载整个会话（控制 + 帧同流）。
pub const TAG_DESKTOP: u8 = 0x04;
```

并把 `read_tag` 的白名单改成：

```rust
    if tag != TAG_TCP && tag != TAG_IP && tag != TAG_PROBE && tag != TAG_DESKTOP {
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-core desktop::`
Expected: 全部 PASS。

- [ ] **Step 5: 跑质量门**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 零告警、全绿。

- [ ] **Step 6: 提交**

```bash
git add crates/meshlink-core/src/desktop crates/meshlink-core/src/lib.rs crates/meshlink-core/src/stream.rs
git commit -m "feat(core): 加串流远程桌面的帧协议"
```

---

### Task 2: 键码表、码率决策、协商、信任判定（core 纯算法）

**Files:**
- Create: `crates/meshlink-core/src/desktop/keys.rs`
- Create: `crates/meshlink-core/src/desktop/control.rs`
- Create: `crates/meshlink-core/src/desktop/negotiate.rs`
- Create: `crates/meshlink-core/src/desktop/trust.rs`
- Modify: `crates/meshlink-core/src/desktop/mod.rs`（加 4 个 `pub mod`）
- Test: 各文件内 `#[cfg(test)]`

**Interfaces:**
- Consumes: Task 1 的 `crate::desktop::frame`
- Produces:
  - `keys`：
    - `pub const VK_A: u16 = 0x41;` … 一张**跨平台语义键码表**（见下方常量清单）。
    - `pub enum Platform { Windows, Linux, MacOs }`
    - `pub struct KeyEvent { pub vk: u16, pub down: bool }`
    - `pub fn windows_vk(vk: u16) -> Option<u32>` —— 语义键码 → Windows 虚拟键码。
    - `pub fn linux_keysym(vk: u16) -> Option<u32>` —— 语义键码 → X11 keysym。
    - `pub fn mac_keycode(vk: u16) -> Option<u16>` —— 语义键码 → macOS 虚拟键码。
    - `pub fn from_browser_code(code: &str) -> Option<u16>` —— 浏览器 `KeyboardEvent.code`（`KeyA` / `Digit1` / `ShiftLeft`）→ 语义键码。
  - `control`：
    - `pub struct EncoderParams { pub qp: u32, pub fps: u32, pub keyframe_interval_ms: u64 }`
    - `pub struct FeedbackSample { pub recv_frames: u32, pub lost_frames: u32, pub dec_ms: u32, pub queue_ms: u32, pub keyframe_reqs: u32 }`
    - `pub const QP_MIN: u32 = 24; pub const QP_MAX: u32 = 42; pub const QP_START: u32 = 28;`
    - `pub const FPS_MIN: u32 = 8; pub const FPS_DEFAULT: u32 = 30;`
    - `pub fn decide(prev: &EncoderParams, feedback: &FeedbackSample) -> EncoderParams` —— 纯函数。
    - `pub fn should_request_keyframe(requests_in_10s: u32) -> bool` —— ≥ 3 次 → 主控端该放弃（返回 true 表示「解码器起不来」）。
  - `negotiate`：
    - `pub struct Hello { pub ver: u32, pub codec: String, pub max_w: u32, pub max_h: u32, pub max_fps: u32, pub bitrate_kbps: u32, pub monitor: Option<u32>, pub controls: bool }`（`#[serde(default)]` 全部字段，忽略未知字段）
    - `pub struct HelloAck { pub codec: String, pub w: u32, pub h: u32, pub fps: u32, pub encoder: String, pub monitors: Vec<MonitorInfo> }`
    - `pub struct MonitorInfo { pub id: u32, pub x: i32, pub y: i32, pub w: u32, pub h: u32 }`
    - `pub fn merge_hello(hello: &Hello, screen: (u32, u32), max_fps_cap: u32) -> HelloAck` —— 取 `min`。
  - `trust`：
    - `pub enum TrustMode { SameAccount, SameNetwork }`
    - `pub struct TrustedDevice { pub id: String, pub account_id: Option<String> }`
    - `pub fn peer_trusted(peer_id: &str, devices: &[TrustedDevice], my_account_id: Option<&str>, mode: TrustMode) -> bool` —— **fail-closed**。

- [ ] **Step 1: 写失败的测试（keys）**

`crates/meshlink-core/src/desktop/keys.rs`：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 浏览器键名能翻译成语义键码() {
        assert_eq!(from_browser_code("KeyA"), Some(VK_A));
        assert_eq!(from_browser_code("Digit1"), Some(VK_1));
        assert_eq!(from_browser_code("ShiftLeft"), Some(VK_SHIFT));
        assert_eq!(from_browser_code("F5"), Some(VK_F5));
        assert_eq!(from_browser_code("ArrowLeft"), Some(VK_LEFT));
    }

    #[test]
    fn 未知键名返回空() {
        assert_eq!(from_browser_code("Foo"), None);
        assert_eq!(from_browser_code(""), None);
    }

    #[test]
    fn 三平台翻译都有值() {
        for vk in [VK_A, VK_1, VK_F5, VK_SHIFT, VK_LEFT, VK_ENTER, VK_ESC] {
            assert!(windows_vk(vk).is_some(), "windows 缺 {vk:#x}");
            assert!(linux_keysym(vk).is_some(), "linux 缺 {vk:#x}");
            assert!(mac_keycode(vk).is_some(), "mac 缺 {vk:#x}");
        }
    }

    #[test]
    fn 三平台对同一个语义键给出不同原生码() {
        // 语义键码是跨平台的，原生码各自不同 —— 这正是要翻译的原因。
        assert_ne!(windows_vk(VK_A), linux_keysym(VK_A));
    }
}
```

- [ ] **Step 2: 写失败的测试（control / negotiate / trust）**

`control.rs`：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    fn sample(queue_ms: u32, lost: u32) -> FeedbackSample {
        FeedbackSample { recv_frames: 100, lost_frames: lost, dec_ms: 5, queue_ms, keyframe_reqs: 0 }
    }

    #[test]
    fn 队列积压时调高_qp() {
        let prev = EncoderParams { qp: QP_START, fps: FPS_DEFAULT, keyframe_interval_ms: 2000 };
        let next = decide(&prev, &sample(300, 0));
        assert!(next.qp > prev.qp);
        assert_eq!(next.fps, prev.fps, "第一次只调 QP，不立刻降帧率");
    }

    #[test]
    fn 队列健康时回调_qp() {
        let prev = EncoderParams { qp: 32, fps: FPS_DEFAULT, keyframe_interval_ms: 2000 };
        let next = decide(&prev, &sample(10, 0));
        assert!(next.qp < prev.qp);
    }

    #[test]
    fn qp_有上下限() {
        let mut prev = EncoderParams { qp: QP_MAX, fps: FPS_DEFAULT, keyframe_interval_ms: 2000 };
        for _ in 0..10 { prev = decide(&prev, &sample(300, 0)); }
        assert_eq!(prev.qp, QP_MAX);
        let mut prev = EncoderParams { qp: QP_MIN, fps: FPS_DEFAULT, keyframe_interval_ms: 2000 };
        for _ in 0..10 { prev = decide(&prev, &sample(10, 0)); }
        assert_eq!(prev.qp, QP_MIN);
    }

    #[test]
    fn 连续拥塞才降帧率() {
        let mut prev = EncoderParams { qp: QP_START, fps: FPS_DEFAULT, keyframe_interval_ms: 2000 };
        prev = decide(&prev, &sample(300, 0));
        prev = decide(&prev, &sample(300, 0));
        prev = decide(&prev, &sample(300, 0));
        assert!(prev.fps < FPS_DEFAULT);
        assert!(prev.fps >= FPS_MIN);
    }

    #[test]
    fn 关键帧请求过多判定为解码器起不来() {
        assert!(!should_request_keyframe(2));
        assert!(should_request_keyframe(3));
    }
}
```

`negotiate.rs`：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 分辨率取请求与屏幕的较小值() {
        let hello = Hello { ver: 1, codec: "h264".into(), max_w: 1920, max_h: 1080, max_fps: 30, bitrate_kbps: 8000, monitor: None, controls: true };
        let ack = merge_hello(&hello, (1280, 720), 60);
        assert_eq!((ack.w, ack.h), (1280, 720));
    }

    #[test]
    fn 帧率不超过上限() {
        let hello = Hello { ver: 1, codec: "h264".into(), max_w: 1920, max_h: 1080, max_fps: 60, bitrate_kbps: 8000, monitor: None, controls: true };
        let ack = merge_hello(&hello, (1920, 1080), 30);
        assert_eq!(ack.fps, 30);
    }

    #[test]
    fn 未知字段被忽略() {
        let hello: Hello = serde_json::from_str(r#"{"ver":1,"codec":"h264","max_w":800,"max_h":600,"max_fps":15,"bitrate_kbps":2000,"controls":true,"未来字段":42}"#).unwrap();
        assert_eq!(hello.max_w, 800);
    }

    #[test]
    fn 缺失字段用默认值() {
        let hello: Hello = serde_json::from_str(r#"{"ver":1}"#).unwrap();
        assert_eq!(hello.max_w, 0);
        assert!(!hello.controls);
    }
}
```

`trust.rs`：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 同账号模式接受自己账号的设备() {
        let devices = vec![
            TrustedDevice { id: "node.aaaa".into(), account_id: Some("acct.1".into()) },
            TrustedDevice { id: "node.bbbb".into(), account_id: Some("acct.2".into()) },
        ];
        assert!(peer_trusted("node.aaaa", &devices, Some("acct.1"), TrustMode::SameAccount));
        assert!(!peer_trusted("node.bbbb", &devices, Some("acct.1"), TrustMode::SameAccount));
    }

    #[test]
    fn 同账号模式在设备缺账号字段时拒绝() {
        let devices = vec![TrustedDevice { id: "node.aaaa".into(), account_id: None }];
        assert!(!peer_trusted("node.aaaa", &devices, Some("acct.1"), TrustMode::SameAccount));
    }

    #[test]
    fn 同网络模式接受设备表里的任何设备() {
        let devices = vec![TrustedDevice { id: "node.bbbb".into(), account_id: Some("acct.2".into()) }];
        assert!(peer_trusted("node.bbbb", &devices, Some("acct.1"), TrustMode::SameNetwork));
    }

    #[test]
    fn 设备表为空一律拒绝() {
        assert!(!peer_trusted("node.aaaa", &[], Some("acct.1"), TrustMode::SameNetwork));
    }
}
```

- [ ] **Step 3: 跑测试确认失败**

Run: `cargo test -p meshlink-core desktop::`
Expected: 编译失败（模块不存在）。

- [ ] **Step 4: 实现 `keys.rs`**

语义键码表（`u16`，用 ASCII 大写字母 / 数字的天然值，修饰键用高位段）：

```rust
// 字母与数字直接用 ASCII 值（A-Z: 0x41-0x5A，0-9: 0x30-0x39）。
pub const VK_A: u16 = 0x41;
pub const VK_Z: u16 = 0x5A;
pub const VK_0: u16 = 0x30;
pub const VK_9: u16 = 0x39;
pub const VK_1: u16 = 0x31;
// 功能键 0x70 起。
pub const VK_F1: u16 = 0x70;
pub const VK_F12: u16 = 0x7B;
// 修饰键与编辑键 0x100 起。
pub const VK_SHIFT: u16 = 0x100;
pub const VK_CTRL: u16 = 0x101;
pub const VK_ALT: u16 = 0x102;
pub const VK_META: u16 = 0x103;
pub const VK_ENTER: u16 = 0x104;
pub const VK_ESC: u16 = 0x105;
pub const VK_BACKSPACE: u16 = 0x106;
pub const VK_TAB: u16 = 0x107;
pub const VK_SPACE: u16 = 0x108;
pub const VK_LEFT: u16 = 0x109;
pub const VK_RIGHT: u16 = 0x10A;
pub const VK_UP: u16 = 0x10B;
pub const VK_DOWN: u16 = 0x10C;
pub const VK_DELETE: u16 = 0x10D;
pub const VK_HOME: u16 = 0x10E;
pub const VK_END: u16 = 0x10F;
pub const VK_PAGE_UP: u16 = 0x110;
pub const VK_PAGE_DOWN: u16 = 0x111;
```

`from_browser_code(code: &str) -> Option<u16>`：按 `KeyboardEvent.code` 的命名解析——
- `Key` + 单个大写字母 → `VK_A + (字母 - 'A')`
- `Digit` + 一个数字 → `VK_0 + (数字 - '0')`
- `F1`..`F12` → `VK_F1 + (n - 1)`
- 精确匹配表：`ShiftLeft` / `ShiftRight` → `VK_SHIFT`；`ControlLeft` / `ControlRight` → `VK_CTRL`；`AltLeft` / `AltRight` → `VK_ALT`；`MetaLeft` / `MetaRight` / `OSLeft` / `OSRight` → `VK_META`；`Enter` → `VK_ENTER`；`Escape` → `VK_ESC`；`Backspace` → `VK_BACKSPACE`；`Tab` → `VK_TAB`；`Space` → `VK_SPACE`；`ArrowLeft` / `ArrowRight` / `ArrowUp` / `ArrowDown` → 对应；`Delete` → `VK_DELETE`；`Home` / `End` / `PageUp` / `PageDown` → 对应。
- 其它（标点、媒体键等）本期**不支持**，返回 `None`（前端据此不发送该键）。

`windows_vk(vk: u16) -> Option<u32>`：返回 Windows 虚拟键码（VK_* 常量值）。
`linux_keysym(vk: u16) -> Option<u32>`：返回 X11 keysym（小写字母用 ASCII，大写用 Unicode 码点即 Latin-1 0x20-0xFF；F1-F12 = 0xFFBE + (n-1)；方向键 = 0xFF51-0xFF54；Return=0xFF0D；Escape=0xFF1B；BackSpace=0xFF08；Tab=0xFF09；space=0x20；Shift_L=0xFFE1；Control_L=0xFFE3；Alt_L=0xFFE9；Meta_L=0xFFEB；Delete=0xFFFF；Home=0xFF50；End=0xFF57；Page_Up=0xFF55；Page_Down=0xFF56）。
`mac_keycode(vk: u16) -> Option<u16>`：返回 macOS 虚拟键码（ANSI 布局：A=0、Z=11、0=29、9=38、F1=122、F2=120、F3=99、F4=118、F5=96、F6=97、F7=98、F8=100、F9=101、F10=109、F11=103、F12=111、Return=36、Escape=53、Delete=51、Tab=48、Space=49、Left=123、Right=124、Down=125、Up=126、Shift=56、Control=59、Option=58、Command=55、Home=115、End=119、PageUp=116、PageDown=121）。

> **这一步是纯数据表**：三平台的映射值来自各平台公开的键码表；写完由单测钉住「每个语义键三平台都有值」。

- [ ] **Step 5: 实现 `control.rs`**

```rust
/// 接收端反馈 → 编码参数的决策（**纯函数**：同样的输入永远同样的输出）。
///
/// 策略借 crossdesk 的 `MaintainResolution`：**降帧率 / 升 QP，不降分辨率**
/// （桌面文字缩小就看不清了）。
```

`decide(prev, feedback)` 的规则（按顺序）：
1. `queue_ms > 150 || lost_frames > 0`（相对上一轮增长）→ `qp = min(qp + 4, QP_MAX)`。
2. 否则 `queue_ms < 40 && qp > QP_MIN` → `qp = max(qp - 2, QP_MIN)`。
3. `qp == QP_MAX` 且仍然拥塞 → `fps = max(fps / 2, FPS_MIN)`（降帧率）。
4. `keyframe_interval_ms` 固定 2000（本期不改）。
5. `fps` 不超过 `FPS_DEFAULT`（协商阶段已经定过上限）。

> `lost_frames` 是**累计值**，比较要用「相对上一轮的增长」——因此 `decide` 的入参里 `FeedbackSample.lost_frames` 是**本轮增量**（调用方负责做差）。

- [ ] **Step 6: 实现 `negotiate.rs`**

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hello {
    /// 协议版本；不是 1 就回 `End{unsupported}`。
    pub ver: u32,
    /// 视频编码（本期只有 `h264`）。
    pub codec: String,
    pub max_w: u32,
    pub max_h: u32,
    pub max_fps: u32,
    pub bitrate_kbps: u32,
    /// 选中的显示器序号（`None` = 主显示器）。
    pub monitor: Option<u32>,
    /// 是否要发送输入事件。
    pub controls: bool,
}
```

`impl Default for Hello` —— `ver: 1`、`codec: "h264"`、其余 0 / false。

`merge_hello(hello, screen, max_fps_cap) -> HelloAck`：
- `w = min(hello.max_w, screen.0)`，`h = min(hello.max_h, screen.1)`；若 `hello.max_w == 0` 则取 `screen.0`（0 视为「不限制」）。
- `fps = min(hello.max_fps, max_fps_cap)`；`hello.max_fps == 0` 则取 `max_fps_cap`。
- `codec: "h264"`，`encoder: "openh264"`。
- `monitors: vec![]`（被控端填自己的显示器列表；`merge_hello` 只管参数，显示器列表由调用方补）。

- [ ] **Step 7: 实现 `trust.rs`**

```rust
/// 「谁可以控我」的判定（**纯函数**，fail-closed）。
///
/// ## 为什么有两种模式
///
/// 仓库已经去掉房间口令、改成**共享网络**：在共享网络里账号设备表
/// 查的是**全网设备**（含别人账号的），而且设备项**没有「属于哪个账号」的字段**
/// —— 按现有数据，「同账号」与「同共享网络」分不开。
///
/// * [`TrustMode::SameAccount`] —— 只有**同账号**的设备可以控（严格；缺账号字段时**拒绝**）。
/// * [`TrustMode::SameNetwork`] —— 设备表里的都算（宽松；同共享网络即可）。
```

`peer_trusted(peer_id, devices, my_account_id, mode)`：
- 先找 `devices` 里 `id == peer_id` 的项；**找不到 → false**。
- `SameNetwork` → `true`。
- `SameAccount` → 该项的 `account_id` 存在**且**等于 `my_account_id`（`my_account_id` 为 `None` → false）。

- [ ] **Step 8: 跑测试确认通过**

Run: `cargo test -p meshlink-core desktop::`
Expected: 全部 PASS。

- [ ] **Step 9: 跑质量门 + 提交**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
git add crates/meshlink-core/src/desktop
git commit -m "feat(core): 加串流桌面的键码表与参数决策算法"
```

---

### Task 3: 本地 API 新增（请求 / 事件 / 快照）

**Files:**
- Modify: `crates/meshlink-core/src/api/mod.rs`
- Modify: `crates/meshlink-core/src/api/ndjson.rs`
- Test: `crates/meshlink-core/src/api/ndjson.rs`、`crates/meshlink-core/src/api/mod.rs`（现有测试模块内）

**Interfaces:**
- Consumes: Task 2 的 `negotiate::Hello` / `HelloAck`、`trust::TrustMode`
- Produces:
  - `api::Request` 新变体（serde tag 名 = 变体名的 snake_case）：
    - `DesktopHostRegister { caps: DesktopHostCaps }` → wire `"desktop_host_register"`
    - `DesktopSessionOpen { peer: String, max_w: u32, max_h: u32, max_fps: u32, bitrate_kbps: u32, controls: bool, monitor: Option<u32> }` → `"desktop_session_open"`
    - `DesktopSessionInput { session_id: String, events: Vec<DesktopInputEvent> }` → `"desktop_session_input"`
    - `DesktopSessionKeyframe { session_id: String }` → `"desktop_session_keyframe"`
    - `DesktopSessionFeedback { session_id: String, recv_frames: u32, lost_frames: u32, dec_ms: u32, queue_ms: u32 }` → `"desktop_session_feedback"`
    - `DesktopSessionClose { session_id: String }` → `"desktop_session_close"`
    - `DesktopStatus` → `"desktop_status"`
  - `api::DesktopHostCaps { pub encoder: String, pub monitors: u32, pub capture: String }`
  - `api::DesktopInputEvent { pub kind: String, pub x: u16, pub y: u16, pub button: u8, pub down: bool, pub dx: i16, pub dy: i16, pub vk: u16, pub scancode: u16, pub text: String }`（`kind` 取 `"move"` / `"button"` / `"wheel"` / `"key"` / `"text"`）
  - `api::DesktopSessionView { pub session_id: String, pub peer: String, pub role: String, pub state: String, pub reason: Option<String>, pub w: Option<u32>, pub h: Option<u32>, pub fps: Option<u32> }`
  - `api::DesktopStatusView { pub host: bool, pub host_caps: Option<DesktopHostCaps>, pub sessions: Vec<DesktopSessionView> }`
  - `api::ApiEvent::Desktop(Vec<DesktopSessionView>)` —— wire `{"type":"desktop","sessions":[…]}`
  - `EventSnapshot` 加字段：`pub sessions: Vec<DesktopSessionView>`、`pub desktop_version: u64`
  - `api::ndjson::snapshot_events` 加第三个槽（`pushed.desktop`）

- [ ] **Step 1: 写失败的测试**

`crates/meshlink-core/src/api/ndjson.rs` 的测试模块内加：

```rust
    /// 桌面会话列表变了 → 推一条 desktop 事件；没变 → 不推。
    #[test]
    fn 桌面会话变化才推事件() {
        let mut snapshot = EventSnapshot::default();
        let mut pushed = PushedVersions::default();
        assert!(snapshot_events(&snapshot, &mut pushed).is_empty());

        snapshot.sessions = vec![DesktopSessionView {
            session_id: "s1".into(), peer: "node.aaaa".into(), role: "viewer".into(),
            state: "open".into(), reason: None, w: Some(1920), h: Some(1080), fps: Some(30),
        }];
        snapshot.desktop_version = 1;
        let events = snapshot_events(&snapshot, &mut pushed);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], ApiEvent::Desktop(_)));

        // 版本没变 → 不再推。
        assert!(snapshot_events(&snapshot, &mut pushed).is_empty());
    }

    /// 设备列表与状态的推送语义不受影响。
    #[test]
    fn 加了桌面槽不影响设备与状态事件() {
        let mut snapshot = EventSnapshot::default();
        snapshot.devices_version = 1;
        snapshot.status_version = 1;
        snapshot.desktop_version = 1;
        let mut pushed = PushedVersions::default();
        let events = snapshot_events(&snapshot, &mut pushed);
        assert_eq!(events.len(), 3);
    }
```

`crates/meshlink-core/src/api/mod.rs` 的测试模块内加：

```rust
    /// 新请求变体的 wire 名要与前端的调用一致。
    #[test]
    fn 桌面请求的线格式() {
        let req = Request::DesktopSessionKeyframe { session_id: "s1".into() };
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(json["method"], "desktop_session_keyframe");
        assert_eq!(json["params"]["session_id"], "s1");
    }

    /// 桌面事件要能被前端解析。
    #[test]
    fn 桌面事件的线格式() {
        let event = ApiEvent::Desktop(vec![DesktopSessionView {
            session_id: "s1".into(), peer: "node.aaaa".into(), role: "host".into(),
            state: "closed".into(), reason: Some("peer_left".into()), w: None, h: None, fps: None,
        }]);
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "desktop");
        assert_eq!(json["sessions"][0]["reason"], "peer_left");
        let back: ApiEvent = serde_json::from_value(json).unwrap();
        assert_eq!(back, event);
    }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-core api::`
Expected: 编译失败（类型不存在）。

- [ ] **Step 3: 实现 `api/mod.rs` 的类型**

在 `api/mod.rs` 里加（放在 `SpeedTestResult` 附近）：

```rust
/// 被控宿主的编码能力（桌面端登记时报给守护进程）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct DesktopHostCaps {
    /// 编码器标识（本期 `openh264`）。
    pub encoder: String,
    /// 显示器数量。
    pub monitors: u32,
    /// 采集方式（`dxgi` / `xshm` / `pipewire` / `screencapturekit`）。
    pub capture: String,
}

/// 主控端送来的一个输入事件（wire 格式；`kind` 是字符串）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct DesktopInputEvent {
    /// `move` / `button` / `wheel` / `key` / `text`。
    pub kind: String,
    pub x: u16,
    pub y: u16,
    pub button: u8,
    pub down: bool,
    pub dx: i16,
    pub dy: i16,
    pub vk: u16,
    pub scancode: u16,
    pub text: String,
}

/// 一个串流会话的对外视图（推给前端）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct DesktopSessionView {
    /// 会话 ID（本机生成）。
    pub session_id: String,
    /// 对端节点 ID。
    pub peer: String,
    /// `host`（被控）/ `viewer`（主控）。
    pub role: String,
    /// `connecting` / `open` / `closed`。
    pub state: String,
    /// 结束原因（`closed` 时有）。
    pub reason: Option<String>,
    pub w: Option<u32>,
    pub h: Option<u32>,
    pub fps: Option<u32>,
}

/// 本机的串流状态（`DesktopStatus` 的返回）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct DesktopStatusView {
    /// 本机有没有被控宿主（桌面端开着）。
    pub host: bool,
    pub host_caps: Option<DesktopHostCaps>,
    pub sessions: Vec<DesktopSessionView>,
}
```

给 `Request` 加 7 个变体（照 `SpeedTest` 的写法，字段都带文档注释）。给 `ApiEvent` 加 `Desktop(Vec<DesktopSessionView>)` 变体，并在 `Serialize` / `Deserialize` 两个手写 impl 里各加一个分支：
- Serialize：`map.serialize_entry("type", "desktop")?; map.serialize_entry("sessions", sessions)?;`
- Deserialize：`Repr` 加 `#[serde(rename = "desktop")] Desktop { sessions: Vec<DesktopSessionView> }`。

给 `EventSnapshot` 加：

```rust
    /// 串流会话列表（最新的一份）。
    pub sessions: Vec<DesktopSessionView>,
    /// 会话列表的版本号（变了才推桌面事件；`0` = 还没发布过）。
    pub desktop_version: u64,
```

- [ ] **Step 4: 实现 `ndjson.rs` 的事件槽**

`PushedVersions` 加 `desktop: u64`；`snapshot_events` 加：

```rust
    if snapshot.desktop_version != pushed.desktop {
        pushed.desktop = snapshot.desktop_version;
        out.push(ApiEvent::Desktop(snapshot.sessions.clone()));
    }
```

- [ ] **Step 5: 跑测试确认通过**

Run: `cargo test -p meshlink-core api::`
Expected: 全部 PASS。

- [ ] **Step 6: 修 `EventSnapshot` 的结构体字面量**

`EventSnapshot` 加了字段，所有字面量都要改。**用 `..Default::default()`**（`EventSnapshot` 已 `#[derive(Default)]`）：

```rust
let snapshot = EventSnapshot {
    devices: …,
    devices_version: …,
    status: …,
    status_version: …,
    ..Default::default()
};
```

Run: `cargo build --workspace`
Expected: 编译通过（若有遗漏的字段错误，按报错逐个补 `..Default::default()`）。

- [ ] **Step 7: 跑质量门 + 提交**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
git add crates/meshlink-core/src/api
git commit -m "feat(core): 本地 API 加串流会话的请求与事件"
```

---

### Task 4: 守护进程的串流会话管理（被控侧）

**Files:**
- Create: `crates/meshlink-daemon/src/desktop.rs`
- Modify: `crates/meshlink-core/src/tunnel.rs`（`accept_tunnel` 加桌面流处理器钩子 + `0x04` 分派）
- Modify: `crates/meshlink-daemon/src/lib.rs`（加 `pub mod desktop;`）
- Modify: `crates/meshlink-daemon/src/forward.rs`（`accept_peer_streams` 把 `0x04` 交给 `desktop::HostBridge`）
- Modify: `crates/meshlink-daemon/src/app.rs`（`ApiHandler::call` 加分支 + `desktop_peer_trusted` + 事件发布）
- Test: `crates/meshlink-daemon/src/desktop.rs`（模块内测试）

**Interfaces:**
- Consumes: Task 1 `desktop::frame`、Task 2 `negotiate` / `trust`、Task 3 的 `api::Request` / `DesktopSessionView` 等
- Produces:
  - `meshlink_daemon::desktop::HostBridge`
    - `pub struct HostBridge { … }`（内部状态）
    - `pub fn new() -> Self`
    - `pub async fn register_host(&self, caps: api::DesktopHostCaps) -> Result<(u16, String)>` —— 返回 `(host_port, host_token)`
    - `pub async fn host_gone(&self)`
    - `pub async fn serve_session(&self, link: Arc<Link>, peer_id: String, send: quinn::SendStream, recv: quinn::RecvStream, trusted: bool) -> Result<()>` —— 处理一条 `0x04` 流（被控侧）
    - `pub fn sessions(&self) -> Vec<api::DesktopSessionView>`
  - `meshlink_daemon::desktop::SessionStore` —— 主控侧的会话表
    - `pub fn new() -> Self`
    - `pub fn open(&self, peer: &str) -> String` —— 生成 `session_id`
    - `pub fn view(&self, id: &str) -> Option<api::DesktopSessionView>`
    - `pub fn close(&self, id: &str, reason: &str)`
    - `pub fn list(&self) -> Vec<api::DesktopSessionView>`
  - `meshlink_daemon::app::App::desktop_peer_trusted(&self, peer_id: &str) -> bool`

- [ ] **Step 1: 写失败的测试**

`crates/meshlink-daemon/src/desktop.rs`：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn 宿主登记后能拿到端口与令牌() {
        let bridge = HostBridge::new();
        let (port, token) = bridge.register_host(api::DesktopHostCaps::default()).await.unwrap();
        assert_ne!(port, 0);
        assert_eq!(token.len(), 64, "令牌是 32 字节的 hex");
    }

    #[tokio::test]
    async fn 第二个宿主登记被拒() {
        let bridge = HostBridge::new();
        bridge.register_host(api::DesktopHostCaps::default()).await.unwrap();
        let err = bridge.register_host(api::DesktopHostCaps::default()).await.unwrap_err();
        assert!(err.to_string().contains("忙") || err.to_string().contains("busy"), "unexpected: {err}");
    }

    #[tokio::test]
    async fn 宿主下线后可以重新登记() {
        let bridge = HostBridge::new();
        bridge.register_host(api::DesktopHostCaps::default()).await.unwrap();
        bridge.host_gone().await;
        assert!(bridge.register_host(api::DesktopHostCaps::default()).await.is_ok());
    }

    #[test]
    fn 会话表能开关会话() {
        let store = SessionStore::new();
        let id = store.open("node.aaaa");
        assert_eq!(store.view(&id).unwrap().state, "connecting");
        store.close(&id, "peer_left");
        assert_eq!(store.view(&id).unwrap().reason.as_deref(), Some("peer_left"));
    }
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-daemon desktop::`
Expected: 编译失败（模块不存在）。

- [ ] **Step 3: 实现 `desktop.rs` 的 `HostBridge`**

```rust
//! 守护进程侧的串流远程桌面：**被控侧的会话管理**。
//!
//! 守护进程**不抓屏、不编码**（那要在用户会话里的桌面端进程做——
//! Windows 的守护进程跑在 Session 0，抓到的是黑屏）。
//! 它做三件事：
//!
//! 1. **宿主登记**：桌面端来登记「我能被控」，给它一个回环端口 + 一次性令牌。
//! 2. **分派 `0x04` 流**：对端主控开流 → 校验信任 → 找到宿主 → 把流桥到宿主。
//! 3. **拒绝路径**：没有宿主 / 忙 / 不信任 → 直接回 `End{reason}` 并关流。
```

关键结构：

```rust
/// 宿主登记信息。
struct HostRegistration {
    caps: api::DesktopHostCaps,
    port: u16,
    token: String,
    /// 预连的桥连接（每条对应一个将来要接的会话）。
    pending: Vec<TcpStream>,
}
```

`register_host`：
- 若已有宿主 → `Err(Error::Other("已经有桌面端在登记了（busy）"))`。
- 生成 `token` = 32 字节随机（`rand` crate，`hex` 编码 64 字符）。
- 开 `TcpListener::bind("127.0.0.1:0")`，拿到 `port`。
- 起一个任务 accept 桥连接：每条连接先读一行 JSON `{"token":"…"}`，校验 `secret_eq`；通过则把连接推进 `pending`；不通过立即断。
- 存 `HostRegistration`，返回 `(port, token)`。

`serve_session(link, peer_id, send, recv, trusted)`：
- `!trusted` → 写 `End{reason:"denied"}`，关流，返回。
- 无宿主 → 写 `End{reason:"no_host"}`，关流，返回。
- 有会话在进行 → 写 `End{reason:"busy"}`，关流，返回。
- 从 `pending` 取一条桥连接；没有 → `End{reason:"no_host"}`。
- 起任务：`copy_bidirectional(quic_stream, bridge_stream)`。
- **桥接之前**要先做握手：主控端的 `Hello` 帧会经桥**原样**到达桌面端，桌面端回 `HelloAck` 也经桥原样回来 —— **守护进程不解析**（只有拒绝路径它自己编码）。
- 会话登记进 `SessionStore`（role = `host`），状态 `open`；桥断 → `closed(host_gone)`。

> **注意**：`copy_bidirectional` 需要 `AsyncRead + AsyncWrite`。`quinn::SendStream` / `RecvStream` 组合成一个双工体（参考 `tunnel::BiStream` 的做法，或直接用 `tokio::io::join`）。

`SessionStore`：内部 `Mutex<HashMap<String, DesktopSessionView>>` + 一个 `AtomicU64` 计数器生成 `session_id`（格式 `ds.<16 hex>`）。

- [ ] **Step 4: 实现 `forward.rs` 的分派**

`tunnel::accept_tunnel` 现在自己读流类型标记并分派。要把 `0x04` 交给 `desktop::HostBridge`，最省事且不动 `link/` 的做法：**给 `accept_tunnel` 加一个「桌面流处理器」钩子**。

改 `crates/meshlink-core/src/tunnel.rs`：

```rust
/// 「桌面串流流」的处理器：守护进程拿到 `0x04` 的流时调用它。
///
/// 返回 `true` 表示这条流被接管了（不再走隧道逻辑）。
pub type DesktopStreamHandler =
    Arc<dyn Fn(quinn::SendStream, quinn::RecvStream) -> bool + Send + Sync>;
```

`accept_tunnel` 的签名改成：

```rust
pub async fn accept_tunnel(
    conn: quinn::Connection,
    policy: SharedPolicy,
    desktop: Option<DesktopStreamHandler>,
) -> Result<()> {
```

在分派里加一支（放在 `TAG_PROBE` 分支之后、`TAG_TCP` 之前）：

```rust
        if tag == crate::stream::TAG_DESKTOP {
            let handler = desktop.clone();
            tokio::spawn(async move {
                match handler {
                    Some(handler) => { handler(send, recv); }
                    None => { let _ = recv.stop(0u32.into()); }
                }
            });
            continue;
        }
```

> **为什么用钩子而不是直接依赖 daemon**：`core` 不能依赖 `daemon`（依赖方向反了）。钩子保持 `core` 零业务依赖，daemon 在 `forward.rs` 里把闭包传进去。

`crates/meshlink-daemon/src/forward.rs`：
- `accept_peer_streams(link, policy)` 改成 `accept_peer_streams(link, policy, desktop_handler)`。
- `supervise` 多拿一个 `Arc<desktop::HostBridge>` 参数。
- `forwarder.set_manager(...)` 那条链路上要把 `HostBridge` 一起带过去（`App::bring_up_inner` 里 `self.forwarder.set_manager(Some(session.manager.clone()))` 附近加 `self.forwarder.set_desktop_bridge(Some(self.desktop_bridge.clone()))`）。

`crates/meshlink-daemon/src/desktop.rs` 里提供构造钩子的方法：

```rust
impl HostBridge {
    /// 给 `accept_tunnel` 用的处理器：把 `0x04` 流交给本桥。
    pub fn stream_handler(self: &Arc<Self>, peer_id: String) -> DesktopStreamHandler {
        let bridge = self.clone();
        Arc::new(move |send, recv| {
            let bridge = bridge.clone();
            let peer_id = peer_id.clone();
            tokio::spawn(async move {
                if let Err(err) = bridge.serve_session(peer_id, send, recv).await {
                    tracing::debug!("串流会话结束：{err}");
                }
            });
            true
        })
    }
}
```

> **信任校验在哪做**：钩子里拿不到 `App`（循环依赖）。做法：`HostBridge` 持有一个 `Arc<dyn Fn(&str) -> bool>` 的信任判定器，由 `App` 注入（`App::desktop_peer_trusted`）。`HostBridge::new()` 默认判定器恒为 `false`（fail-closed），`App` 在构造时覆盖。

- [ ] **Step 5: 实现 `app.rs` 的接线**

`App` 加字段 `desktop_bridge: Arc<desktop::HostBridge>` 与 `desktop_sessions: desktop::SessionStore`（在 `App::new` 里建）。

`App::desktop_peer_trusted`：

```rust
    /// 「这个对端能不能控我」。
    ///
    /// **fail-closed**：设备表空 / 读不到 → 拒绝。
    /// **注意不能把读锁带过 await**（`read_state()` 返回的是 std 读守卫）。
    pub fn desktop_peer_trusted(&self, peer_id: &str) -> bool {
        let devices = self.read_state().account_devices.clone();
        let my_account = self.read_state().account.as_ref().map(|a| a.account_id.clone());
        let list: Vec<trust::TrustedDevice> = devices
            .into_iter()
            .map(|d| trust::TrustedDevice { id: d.id, account_id: None })
            .collect();
        trust::peer_trusted(peer_id, &list, my_account.as_deref(), trust::TrustMode::SameNetwork)
    }
```

> **账号字段的现状**：`AccountDeviceView` **没有**账号字段，所以 `SameNetwork` 模式下 `account_id` 全是 `None`；`SameAccount` 模式会一律拒绝。**本期默认 `SameNetwork`**（共享网络里同网络即可控，见设计 §12 Q1 的暂定值）。等服务端给设备表补上 `account_id` 后，把这里切成 `SameAccount` 即可（`trust::peer_trusted` 的接口不变，协议不变）。

`ApiHandler::call` 加分支：

```rust
            Request::DesktopHostRegister { caps } => {
                let (port, token) = self.desktop_bridge.register_host(caps).await?;
                Ok(serde_json::json!({ "host_port": port, "host_token": token }))
            }
            Request::DesktopStatus => {
                Ok(serde_json::to_value(api::DesktopStatusView {
                    host: self.desktop_bridge.has_host().await,
                    host_caps: self.desktop_bridge.host_caps().await,
                    sessions: self.desktop_sessions.list(),
                })?)
            }
            Request::DesktopSessionOpen { .. }
            | Request::DesktopSessionInput { .. }
            | Request::DesktopSessionKeyframe { .. }
            | Request::DesktopSessionFeedback { .. }
            | Request::DesktopSessionClose { .. } => {
                Err(("api".to_string(), "主控端会话在客户端侧建立（本期由客户端直连链路实现）".to_string()))
            }
```

> **主控端的会话由客户端自己开流**（桌面端 / 安卓端在进程内或经守护进程），守护进程这一侧先返回明确错误；主控端的实现在 Task 6 / 7。

- [ ] **Step 6: 跑测试确认通过**

Run: `cargo test -p meshlink-daemon desktop::`
Expected: 全部 PASS。

- [ ] **Step 7: 跑质量门 + 提交**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
git add crates/meshlink-daemon/src
git commit -m "feat(daemon): 加串流远程桌面的宿主登记与会话管理"
```

---

### Task 5: Web 控制台的帧端点

**Files:**
- Modify: `crates/meshlink-core/src/api/web.rs`
- Test: `crates/meshlink-core/src/api/web.rs`（现有测试模块内）

**Interfaces:**
- Consumes: Task 3 的 `api::Request::DesktopHostRegister` / `DesktopSessionView`
- Produces:
  - `api::web` 新路由 `GET /api/desktop/{id}/frames`
  - `WebState` 加 `desktop_frames: Option<Arc<dyn DesktopFrameSource>>`（可选；守护进程装配时注入）
  - `pub trait DesktopFrameSource: Send + Sync { fn frames(&self, session_id: &str) -> Option<tokio::sync::mpsc::Receiver<Bytes>>; }`
  - `pub fn call_api` 显式拒绝 `Request::DesktopHostRegister`

- [ ] **Step 1: 写失败的测试**

`crates/meshlink-core/src/api/web.rs` 的测试模块内加：

```rust
    /// Web 控制台不能登记桌面宿主（它没有桌面端）。
    #[tokio::test]
    async fn web_拒绝登记桌面宿主() {
        let app = test_app().await;
        let request = Request::DesktopHostRegister { caps: Default::default() };
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(serde_json::to_vec(&request).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body: Response = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["type"], "err");
    }

    /// 没有帧源时，帧端点返回 404。
    #[tokio::test]
    async fn 帧端点没有数据源时是_404() {
        let app = test_app().await;
        let request = axum::http::Request::builder()
            .uri("/api/desktop/s1/frames")
            .header("x-meshlink-token", "test-token")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
    }
```

（`test_app()` 若现有测试里没有，就写一个只返回 `Status` 的 handler；现有测试里有 `TestHandler`，用它。）

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-core api::web::`
Expected: 编译失败或断言失败（路由不存在 / 没拒绝）。

- [ ] **Step 3: 实现帧端点**

`web.rs` 加：

```rust
/// 帧数据源（守护进程注入）。
///
/// **Web 控制台不自己解析帧**：它把会话的帧通道原样转发给浏览器。
pub trait DesktopFrameSource: Send + Sync {
    /// 取某个会话的帧通道（`None` = 没这个会话）。
    fn frames(&self, session_id: &str) -> Option<tokio::sync::mpsc::Receiver<Bytes>>;
}
```

`WebState` 加 `desktop_frames: Option<Arc<dyn DesktopFrameSource>>`；`build_router` 加路由：

```rust
        .route("/api/desktop/{id}/frames", get(frames))
```

（**axum 0.8 的路径参数是 `{id}`**，写 `:id` 会在建路由时 panic。）

处理器：

```rust
/// 帧流：把会话的帧字节原样转发给浏览器。
async fn frames(
    State(state): State<WebState>,
    Path(session_id): Path<String>,
) -> Response<axum::body::Body> {
    let Some(source) = state.desktop_frames.as_ref() else {
        return (StatusCode::NOT_FOUND, "没有帧数据源").into_response();
    };
    let Some(mut rx) = source.frames(&session_id) else {
        return (StatusCode::NOT_FOUND, "没有这个会话").into_response();
    };
    let stream = tokio_stream::wrappers::ReceiverStream::new(rx)
        .map(|item| item.map_err(|_| std::io::Error::other("帧流断了")));
    (StatusCode::OK, axum::body::Body::from_stream(stream)).into_response()
}
```

（`axum::body::Body::from_stream` 在 axum-core 0.5 里**不受 feature 门禁**；`tokio-stream` 已在 workspace 依赖里，**不需要新依赖**。`Bytes` 用 `axum::body::Bytes`。）

`call_api` 加拒绝：

```rust
async fn call_api(State(state): State<WebState>, Json(request): Json<Request>) -> Json<Response> {
    // Web 控制台**不能**登记桌面宿主（它没有桌面端）。
    if matches!(request, Request::DesktopHostRegister { .. }) {
        return Json(Response::Err {
            code: "api".to_string(),
            message: "Web 控制台不能登记桌面宿主".to_string(),
        });
    }
    match state.handler.call(request).await { … }
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-core api::web::`
Expected: 全部 PASS。

- [ ] **Step 5: 跑质量门 + 提交**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
git add crates/meshlink-core/src/api/web.rs
git commit -m "feat(core): Web 控制台加串流帧端点"
```

---

### Task 6: 桌面端主控 + 被控宿主（Windows 打通）

**Files:**
- Create: `apps/desktop/src-tauri/src/desktop_host/mod.rs`
- Create: `apps/desktop/src-tauri/src/desktop_host/windows.rs`
- Create: `apps/desktop/src-tauri/src/desktop_host/linux.rs`
- Create: `apps/desktop/src-tauri/src/desktop_host/macos.rs`
- Create: `apps/desktop/src-tauri/src/desktop_view.rs`
- Modify: `apps/desktop/src-tauri/src/lib.rs`
- Modify: `apps/desktop/src-tauri/src/commands.rs`
- Modify: `apps/desktop/src-tauri/src/tray.rs`
- Modify: `apps/desktop/src-tauri/Cargo.toml`
- Test: `apps/desktop/src-tauri/src/desktop_host/mod.rs`（纯逻辑部分）+ `apps/desktop/src-tauri/src/desktop_view.rs`

**Interfaces:**
- Consumes: Task 1–3 的 `meshlink_core::desktop::*`、`meshlink_core::api::*`
- Produces:
  - `desktop_host::Capturer` trait：
    ```rust
    pub struct MonitorInfo { pub id: u32, pub x: i32, pub y: i32, pub w: u32, pub h: u32 }
    pub struct RawFrame { pub width: u32, pub height: u32, pub data: Vec<u8> }  // BGRA
    pub trait Capturer: Send {
        fn monitors(&self) -> Vec<MonitorInfo>;
        fn capture(&mut self) -> Result<RawFrame>;
    }
    ```
  - `desktop_host::Encoder` trait：
    ```rust
    pub struct EncodedFrame { pub pts_us: u64, pub keyframe: bool, pub data: Vec<u8> }
    pub trait Encoder: Send {
        fn encode(&mut self, nv12: &[u8], width: u32, height: u32, pts_us: u64, force_key: bool) -> Result<EncodedFrame>;
    }
    ```
  - `desktop_host::bgra_to_nv12(bgra: &[u8], width: u32, height: u32) -> Vec<u8>` —— **纯函数**（BT.601 转换）
  - `desktop_host::platform::capturer() -> Result<Box<dyn Capturer>>` —— 按平台门禁
  - `desktop_host::platform::encoder() -> Result<Box<dyn Encoder>>`
  - `desktop_view::Viewer` —— 主控侧：开流 + 帧通道 + 输入上行
  - Tauri 命令：`remote_desktop_status`、`remote_desktop_open`、`remote_desktop_input`、`remote_desktop_keyframe`、`remote_desktop_feedback`、`remote_desktop_close`

- [ ] **Step 1: 写失败的测试（纯逻辑部分）**

`apps/desktop/src-tauri/src/desktop_host/mod.rs`：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra 转 nv12 的尺寸对() {
        let bgra = vec![0u8; 4 * 2 * 2]; // 2x2
        let nv12 = bgra_to_nv12(&bgra, 2, 2);
        assert_eq!(nv12.len(), 2 * 2 * 3 / 2);
    }

    #[test]
    fn 纯黑转成亮度_128() {
        let bgra = vec![0u8; 4 * 2 * 2]; // BGRA 全 0
        let nv12 = bgra_to_nv12(&bgra, 2, 2);
        let y = &nv12[0..4];
        assert!(y.iter().all(|v| (126..=130).contains(v)), "unexpected: {y:?}");
    }

    #[test]
    fn 纯白转成亮度_255() {
        let bgra = vec![255u8; 4 * 2 * 2];
        let nv12 = bgra_to_nv12(&bgra, 2, 2);
        let y = &nv12[0..4];
        assert!(y.iter().all(|v| *v >= 254), "unexpected: {y:?}");
    }
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd apps/desktop/src-tauri && cargo test desktop_host`
Expected: 编译失败。

- [ ] **Step 3: 实现 `bgra_to_nv12` 与 `mod.rs` 的 trait**

BT.601 全范围（studio swing → full range，BT.601 的 Y' = 0.299R + 0.587G + 0.114B）：

```rust
/// BGRA → NV12（**纯函数**）。
///
/// 用 BT.601 的 full-range 公式：`Y = 0.299R + 0.587G + 0.114B`，
/// `U = -0.169R - 0.331G + 0.5B + 128`，`V = 0.5R - 0.419G - 0.081B + 128`。
/// 输出是 I420 的前两平面（Y 平面 + 交织的 UV 平面）。
pub fn bgra_to_nv12(bgra: &[u8], width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let mut out = vec![0u8; w * h * 3 / 2];
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let (b, g, r) = (bgra[i] as f32, bgra[i + 1] as f32, bgra[i + 2] as f32);
            let yy = 0.299 * r + 0.587 * g + 0.114 * b;
            out[y * w + x] = yy.clamp(0.0, 255.0) as u8;
        }
    }
    // 色度：2x2 平均后写进交织的 UV 平面。
    let uv_base = w * h;
    for cy in 0..h / 2 {
        for cx in 0..w / 2 {
            let mut r = 0.0f32; let mut g = 0.0f32; let mut b = 0.0f32;
            for dy in 0..2 { for dx in 0..2 {
                let i = ((cy * 2 + dy) * w + (cx * 2 + dx)) * 4;
                b += bgra[i] as f32; g += bgra[i + 1] as f32; r += bgra[i + 2] as f32;
            }}
            r /= 4.0; g /= 4.0; b /= 4.0;
            let u = (-0.169 * r - 0.331 * g + 0.5 * b + 128.0).clamp(0.0, 255.0) as u8;
            let v = (0.5 * r - 0.419 * g - 0.081 * b + 128.0).clamp(0.0, 255.0) as u8;
            let idx = uv_base + (cy * w / 2 + cx) * 2;
            out[idx] = u; out[idx + 1] = v;
        }
    }
    out
}
```

- [ ] **Step 4: 写 Windows 抓屏与 OpenH264 编码**

`apps/desktop/src-tauri/src/desktop_host/windows.rs`（`#[cfg(target_os = "windows")]`）：

- 依赖 `windows-capture`（MIT）—— 抓屏用 DXGI Desktop Duplication。
- 依赖 `openh264-sys2`（BSD-2）—— 软编 H.264。
- `impl Capturer for WindowsCapturer`：`capture()` 返回 BGRA（`windows-capture` 的 `Frame` 可以拷成 BGRA）。
- `impl Encoder for OpenH264Encoder`：用 `openh264_sys2::encoder::*`（`WelsCreateSVCEncoder` / `Initialize` / `EncodeFrame` / `EncodeParameterSets`），**零 B 帧**（`iNumRefFrame = 1`、`bEnableFrameSkip = true`），输出 Annex-B（`openh264` 的 `BSNALU` 拼接）。
- 帧格式：把 BGRA 转 NV12 后送编码器。

`openh264-sys2` 的具体 API 以 crate 文档为准；**若 crate 不可用，改用 `openh264` crate 的封装**（本步的验收标准是「能编出一帧 Annex-B」）。

- [ ] **Step 5: 写 Linux / macOS 的降级桩**

`linux.rs`（`#[cfg(target_os = "linux")]`）：
- 抓屏：`xcap`（Apache-2.0，X11；Wayland 返回明确错误「Wayland 需要 xdg-desktop-portal ScreenCast，本期未接」）。
- 注入：`x11rb` 的 `XTestFakeKeyEvent` / `XTestFakeButtonEvent`；Wayland 返回明确错误。
- 编码：OpenH264（同 Windows 的实现，放到 `mod.rs` 里的公共部分）。

`macos.rs`（`#[cfg(target_os = "macos")]`）：
- 抓屏：`screencapturekit`（MIT）；注入：`core-graphics` 的 `CGEventPost`。
- 编码：OpenH264（公共部分）。

> **平台代码的降级原则**（AGENTS.md）：三平台都要能 `cargo clippy -D warnings` 通过；未支持的平台要有**明确的错误信息**，不是 panic、也不是编译失败。

> **Wayland 的 udev 规则**：Linux 下的输入注入需要 `/dev/uinput` 可读写。加 `packaging/linux/70-meshlink-uinput.rules`：
> ```
> KERNEL=="uinput", MODE="0660", GROUP="input", TAG+="uaccess"
> ```
> 并在 `packaging/linux/install.sh` 里安装它（用 `udevadm control --reload-rules` 生效）。**这是打包时的规则，不是运行时提权。**

- [ ] **Step 6: 实现主控侧 `desktop_view.rs` 与 Tauri 命令**

`desktop_view.rs`：
- `pub struct Viewer { … }` —— 持有：独立 `meshlink_core::api::ndjson::Client`（**不复用 `AppState.client`**）、到对端的 `quinn::Connection`、帧接收任务、输入上行。
- 开流：`manager.wait_link(peer)` → `conn.open_bi()` → 写 `0x04` 标记 + `Hello` 帧 → 等 `HelloAck`（**5 s 超时**，超时 → 「对方设备不支持远程桌面」）。
- 帧接收：读 `Frame` 帧 → `Video` 类型的 payload → 经 `tauri::ipc::Channel<InvokeResponseBody::Raw>` 推给 WebView。
- 输入：WebView 调 `remote_desktop_input(session_id, events)` → 转成 `frame::InputEvent` → 写 `Input` 帧。

`commands.rs` 加 6 个命令（签名与前端 `bridge.ts` 对齐，见 Task 8）。

`lib.rs` 注册这 6 个命令。

`Cargo.toml` 加：

```toml
tokio = { version = "1", features = ["rt", "rt-multi-thread", "macros", "sync", "time", "process", "net", "io-util"] }
meshlink-core = { path = "../../../crates/meshlink-core" }   # 已有

[target.'cfg(windows)'.dependencies]
windows-capture = "1"

[target.'cfg(target_os = "linux")'.dependencies]
xcap = "3"

[target.'cfg(target_os = "macos")'.dependencies]
screencapturekit = "0.3"
core-graphics = "0.24"

[target.'cfg(not(any(target_os = "android", target_os = "ios")))'.dependencies]
openh264-sys2 = "0.9"
```

> **依赖版本以实际可用的最新版为准**（用 `cargo add` 确认）；`openh264-sys2` 需要 `cc` 构建（与 `ring` 的 NDK 门槛同级）。

- [ ] **Step 7: 跑测试确认通过**

Run: `cd apps/desktop/src-tauri && cargo test`
Expected: 全部 PASS。

- [ ] **Step 8: 跑桌面端质量门**

Run: `cd apps/desktop/src-tauri && cargo fmt --all -- --check && cargo clippy --all-targets -- -D warnings && cargo test`
Expected: 零告警、全绿。

- [ ] **Step 9: 提交**

```bash
git add apps/desktop/src-tauri
git commit -m "feat(desktop): 加串流远程桌面的抓屏编码与主控侧"
```

---

### Task 7: 安卓主控端

**Files:**
- Create: `apps/android/src-tauri/src/desktop_view.rs`
- Modify: `apps/android/src-tauri/src/lib.rs`
- Modify: `apps/android/src-tauri/src/commands.rs`
- Test: `apps/android/src-tauri/src/desktop_view.rs`

**Interfaces:**
- Consumes: Task 1–3
- Produces: Tauri 命令 `remote_desktop_open` / `remote_desktop_input` / `remote_desktop_keyframe` / `remote_desktop_feedback` / `remote_desktop_close` / `remote_desktop_status`（与桌面端**同名同参**，前端 bridge 不用分平台）

- [ ] **Step 1: 写失败的测试**

`apps/android/src-tauri/src/desktop_view.rs`：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 会话状态机从连接中变打开() {
        let mut session = SessionState::new("s1".into(), "node.aaaa".into());
        assert_eq!(session.view().state, "connecting");
        session.set_open(1920, 1080, 30);
        assert_eq!(session.view().state, "open");
        assert_eq!(session.view().w, Some(1920));
    }

    #[test]
    fn 关闭后记下原因() {
        let mut session = SessionState::new("s1".into(), "node.aaaa".into());
        session.close("peer_left");
        assert_eq!(session.view().state, "closed");
        assert_eq!(session.view().reason.as_deref(), Some("peer_left"));
    }
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd apps/android/src-tauri && cargo test desktop_view`
Expected: 编译失败。

- [ ] **Step 3: 实现 `desktop_view.rs`**

- `SessionState`（纯逻辑，可测）：`new`、`set_open`、`close`、`view`。
- `Viewer`：`manager.wait_link(peer)` → `conn.open_bi()` → 写 `0x04` + `Hello` → 等 `HelloAck`（5 s 超时）→ 帧接收任务 → `Channel` 推帧。
- **安卓用 quinn 原生 API**（`RecvStream::read` / `SendStream::write`），**不改 tokio feature 面**（F18）。
- 帧数据经 `tauri::ipc::Channel<InvokeResponseBody::Raw>` 推给 WebView。

- [ ] **Step 4: 注册命令**

`lib.rs` 的 `generate_handler!` 加 6 个命令；`commands.rs` 实现它们。

- [ ] **Step 5: 跑测试 + 质量门**

Run: `cd apps/android/src-tauri && cargo fmt --all -- --check && cargo clippy --all-targets -- -D warnings && cargo test`
Expected: 零告警、全绿。

- [ ] **Step 6: 提交**

```bash
git add apps/android/src-tauri
git commit -m "feat(android): 加串流远程桌面的主控端"
```

---

### Task 8: 共用界面层（查看器页面 + Bridge 契约）

**Files:**
- Create: `packages/ui/src/components/RemoteVideo.vue`
- Create: `packages/ui/src/components/RemoteToolbar.vue`
- Create: `packages/ui/src/pages/RemoteDesktopPage.vue`
- Create: `packages/ui/src/stores/remote.ts`
- Create: `packages/ui/src/api/keys.ts`（浏览器 `KeyboardEvent.code` → 语义键码的映射表，与 core 的 `keys.rs` 对齐）
- Modify: `packages/ui/src/bridge.ts`
- Modify: `packages/ui/src/api/types.ts`
- Modify: `packages/ui/src/router/index.ts`
- Modify: `packages/ui/src/pages/DeviceDetailPage.vue`
- Modify: `packages/ui/src/__tests__/pageHarness.ts`
- Modify: `packages/ui/src/stores/__tests__/fakeBridge.ts`
- Test: `packages/ui/src/pages/__tests__/RemoteDesktopPage.spec.ts`（新）

**Interfaces:**
- Consumes: Task 6 / 7 的命令名与参数
- Produces:
  - `api/types.ts`：
    - `BridgeCapabilities.remoteDesktop?: 'view' | 'host' | 'both'`
    - `DesktopSession`（`session_id` / `peer` / `role` / `state` / `reason?` / `w?` / `h?` / `fps?`）
    - `DesktopHostCaps`（`encoder` / `monitors` / `capture`）
    - `ApiEvent` 加 `| { type: 'desktop'; sessions: DesktopSession[] }`
  - `bridge.ts`：加**可选**方法（不实现即「不支持」，与 `speedTest?` 同款）：
    - `remoteDesktopStatus?(): Promise<DesktopStatus>`
    - `remoteDesktopOpen?(input: RemoteDesktopOpenInput): Promise<RemoteDesktopSession>`
    - `remoteDesktopInput?(sessionId: string, events: RemoteInputEvent[]): Promise<void>`
    - `remoteDesktopKeyframe?(sessionId: string): Promise<void>`
    - `remoteDesktopFeedback?(sessionId: string, feedback: RemoteFeedback): Promise<void>`
    - `remoteDesktopClose?(sessionId: string): Promise<void>`
    - `remoteDesktopFrames?(sessionId: string, onFrame: (bytes: Uint8Array) => void): Promise<Unlisten>`
  - `stores/remote.ts`：`useRemoteStore()` —— `sessions` / `current` / `supported` / `open` / `close` / `sendInput` / `requestKeyframe` / `sendFeedback`

- [ ] **Step 1: 写失败的测试**

`packages/ui/src/pages/__tests__/RemoteDesktopPage.spec.ts`：

```ts
import { describe, it, expect } from 'vitest'
import { mountPage, pageButton } from '../../__tests__/pageHarness'
import RemoteDesktopPage from '../RemoteDesktopPage.vue'

describe('远程桌面页', () => {
  it('平台不支持时显示不支持的提示', async () => {
    const { wrapper } = await mountPage(RemoteDesktopPage, { remoteDesktop: false })
    expect(wrapper.text()).toContain('不支持')
  })

  it('平台支持时进入页面就请求开会话', async () => {
    const { bridge } = await mountPage(RemoteDesktopPage, { remoteDesktop: true })
    expect(bridge.calls.remoteDesktopOpen).toBeGreaterThan(0)
  })

  it('能断开会话', async () => {
    const { wrapper, bridge } = await mountPage(RemoteDesktopPage, { remoteDesktop: true })
    await pageButton(wrapper, '断开').trigger('click')
    expect(bridge.calls.remoteDesktopClose).toBeGreaterThan(0)
  })
})
```

- [ ] **Step 2: 跑测试确认失败**

Run: `pnpm --filter @meshlink/ui test`
Expected: FAIL（页面不存在）。

- [ ] **Step 3: 实现 `api/types.ts` 与 `bridge.ts`**

`api/types.ts` 加（与 Rust 侧逐字对应）：

```ts
/** 串流远程桌面会话（与 Rust 侧 `api::DesktopSessionView` 逐字对应）。 */
export interface DesktopSession {
  session_id: string
  peer: string
  role: 'host' | 'viewer'
  state: 'connecting' | 'open' | 'closed'
  reason?: string | null
  w?: number | null
  h?: number | null
  fps?: number | null
}

/** 被控宿主的能力（与 Rust 侧 `api::DesktopHostCaps` 逐字对应）。 */
export interface DesktopHostCaps {
  encoder: string
  monitors: number
  capture: string
}

/** 本机的串流状态（与 Rust 侧 `api::DesktopStatusView` 逐字对应）。 */
export interface DesktopStatus {
  host: boolean
  host_caps?: DesktopHostCaps | null
  sessions: DesktopSession[]
}

/** 开会话��入参。 */
export interface RemoteDesktopOpenInput {
  peer: string
  max_w?: number
  max_h?: number
  max_fps?: number
  bitrate_kbps?: number
  controls?: boolean
  monitor?: number | null
}

/** 主控端送出的一个输入事件。 */
export interface RemoteInputEvent {
  kind: 'move' | 'button' | 'wheel' | 'key' | 'text'
  x?: number
  y?: number
  button?: number
  down?: boolean
  dx?: number
  dy?: number
  vk?: number
  scancode?: number
  text?: string
}

/** 接收端的反馈（驱动发送端调码率）。 */
export interface RemoteFeedback {
  recv_frames: number
  lost_frames: number
  dec_ms: number
  queue_ms: number
}
```

`BridgeCapabilities` 加：

```ts
  /** 当前平台是否支持串流远程桌面。 */
  remoteDesktop?: 'view' | 'host' | 'both'
```

`ApiEvent` 加：

```ts
  | { type: 'desktop'; sessions: DesktopSession[] }
```

`bridge.ts` 的 `Bridge` 接口加 7 个**可选**方法（签名照上表）。

- [ ] **Step 4: 实现 `stores/remote.ts`**

仿 `stores/forward.ts` 的形状：`supported`（`bridge.capabilities?.remoteDesktop` 是 `'view'` 或 `'both'`）、`sessions`、`current`、`open(peer)`、`close(id)`、`sendInput(id, events)`、`requestKeyframe(id)`、`sendFeedback(id, feedback)`、`onFrames(id, cb)`。

- [ ] **Step 5: 实现 `RemoteVideo.vue`**

- `<canvas>` + WebCodecs `VideoDecoder`。
- 配置：`{ codec: 'avc1.640028', avc: { format: 'annexb' }, optimizeForLatency: true }`（`avc1.640028` = High profile level 4.0；**先用 `VideoDecoder.isConfigSupported` 探测**，不支持就换 `avc1.42E01E`（Baseline）再探测）。
- 帧格式：Rust 推来的字节 = **`Frame` 帧的 payload**（已含 `pts` + `flags` + bitstream）—— **前端要自己剥掉这 9 字节头**再喂 `EncodedVideoChunk`。约定：`RemoteVideo.vue` 收到的是 `[u64 pts][u8 flags][bitstream]`，`type: 'key'`。
- **有界队列**（Review Focus #4）：队列上限 3 帧；溢出时丢**非关键帧**并立刻 `requestKeyframe()`；每帧渲染后 `frame.close()`；`decoder.decodeQueueSize > 4` 时丢到下一个关键帧。
- **R10（Tauri Channel 抖动）**：每帧一次 eval + 一次 IPC fetch（> 1 KiB 走 fetch 路径）。1080p30 ≈ 30 次/秒。真机验收时看「延迟徽章」是否跳动；不达标则 Rust 侧合帧（多帧一包）或把目标 fps 降到 24。
- WebCodecs 不可用 → 渲染「当前环境不支持」。

- [ ] **Step 6: 实现 `RemoteToolbar.vue` 与 `RemoteDesktopPage.vue`**

- 工具栏：返回、设备名、链路状态、分辨率 / fps / 码率、全屏、发送 CTRL+ALT+DEL（占位）、断开。
- 页面：`AppShell` 的 `headless` 模式（无导航、无标题栏）+ 全屏画布 + 悬浮工具栏。
- 输入采集：`pointermove` / `pointerdown` / `pointerup` / `wheel` / `keydown` / `keyup`；坐标按 canvas 显示区**换算到被控分辨率**；键用 `from_browser_code`（**在前端实现一份同表的映射**，或把表从 Rust 通过命令导出——**本期前端自带映射表**，`packages/ui/src/api/keys.ts`）。
- **失焦补发**（Review Focus #5）：`window` 的 `blur` 事件里把所有按下的键补发 `up`。
- 路由：`/devices/:id/remote`。

- [ ] **Step 7: 入口按钮与测试基建**

- `DeviceDetailPage.vue` 的操作按钮行加「远程桌面」按钮：`v-if="!device.is_self && device.online && bridge.capabilities?.remoteDesktop"`。
- `router/index.ts` 加路由 `/devices/:id/remote`。
- `pageHarness.ts` 的 `createTestRouter()` 加同一条路由。
- `fakeBridge.ts` 加 7 个方法的默认实现（记录调用次数）+ `remoteDesktop` 能力位。

- [ ] **Step 8: 跑测试确认通过**

Run: `pnpm --filter @meshlink/ui test`
Expected: 全部 PASS。

- [ ] **Step 9: 跑前端质量门**

Run: `pnpm --filter @meshlink/ui typecheck && pnpm -r test`
Expected: 零错误、全绿。

- [ ] **Step 10: 提交**

```bash
git add packages/ui
git commit -m "feat(ui): 加串流远程桌面的查看器页面"
```

---

### Task 9: 三端桥接接线 + 文档

**Files:**
- Modify: `apps/desktop/src/bridge.ts`
- Modify: `apps/android/src/bridge.ts`
- Modify: `apps/web/src/bridge.ts`
- Modify: `apps/desktop/src/__tests__/bridge.spec.ts`
- Modify: `apps/web/src/__tests__/bridge.spec.ts`
- Modify: `docs/architecture.md`
- Modify: `docs/HANDOFF.md`
- Modify: `README.md`
- Test: 各端 `__tests__/bridge.spec.ts`

**Interfaces:**
- Consumes: Task 8 的 `Bridge` 可选方法与类型
- Produces: 三端 bridge 实现 + 文档更新

- [ ] **Step 1: 写失败的测试（桌面端）**

`apps/desktop/src/__tests__/bridge.spec.ts` 加：

```ts
  it('串流远程桌面的命令名与后端契约一致', async () => {
    await bridge.remoteDesktopStatus?.()
    expect(invokeMock).toHaveBeenCalledWith('remote_desktop_status', expect.anything())
  })
```

（`invokeMock` 的现有用法照该文件里其它断言的写法。）

- [ ] **Step 2: 跑测试确认失败**

Run: `pnpm --filter @meshlink/desktop test`
Expected: FAIL。

- [ ] **Step 3: 实现三端 bridge**

**桌面端**（`apps/desktop/src/bridge.ts`）：
- `capabilities` 加 `remoteDesktop: 'both'`。
- 7 个方法都实现，调用对应的 Tauri 命令；`remoteDesktopFrames` 用 Tauri `Channel` 接收二进制帧。

**安卓端**（`apps/android/src/bridge.ts`）：
- `capabilities` 加 `remoteDesktop: 'view'`。
- 同样 7 个方法（安卓没有宿主角色，所以没有 `host`）。

**Web 端**（`apps/web/src/bridge.ts`）：
- `capabilities` 加 `remoteDesktop: 'view'`。
- `remoteDesktopFrames` 用 `fetch(url, { headers: { 'X-Meshlink-Token': token } })` + `response.body.getReader()` 读分块流，解析 `Frame` 帧（剥 4 字节长度 + 1 字节类型），把 `Video` 帧的 payload 交给 UI。
- 其余方法走 `POST /api`。

- [ ] **Step 4: 跑测试确认通过**

Run: `pnpm -r test`
Expected: 全部 PASS。

- [ ] **Step 5: 跑前端质量门**

Run: `pnpm --filter @meshlink/ui typecheck && pnpm --filter @meshlink/web typecheck && pnpm -r test`
Expected: 零错误、全绿。

- [ ] **Step 6: 更新文档**

- `docs/architecture.md`：加一节「串流远程桌面」，说明分层（协议在 core、会话在 daemon、抓屏在桌面端进程、渲染在 WebView）与「为什么守护进程不抓屏」。
- `docs/HANDOFF.md` §2：把「串流远程桌面」从「还没做」移到「已做」，并写清**已知限制**：
  - 被控端**必须打开桌面端**（守护进程在 Session 0 / 无图形会话，抓不到屏）；
  - macOS 未签名 → TCC 授权要用户手动勾；
  - Linux Wayland 需要 portal 授权 + uinput udev 规则；
  - Web 控制台仅本机浏览器 + Chromium 系；
  - 安卓仅主控；
  - 无音频 / 剪贴板 / 文件传输；
  - 同共享网络即可控（**未做按账号过滤**——服务端设备表没有账号字段）。
- `README.md` 的「还没做」表格同步。

- [ ] **Step 7: 提交**

```bash
git add apps/desktop/src apps/android/src apps/web/src docs README.md
git commit -m "feat: 三端桥接串流远程桌面并更新文档"
```

---

### Task 10: 端到端联调与收尾

**Files:**
- Modify: `crates/meshlink-core/tests/mesh_loopback.rs`（加一条串流会话的集成测试）
- Modify: `docs/HANDOFF.md`（补踩坑记录）

**Interfaces:**
- Consumes: Task 1–9 全部
- Produces: 一条覆盖「两个 Manager 回环上跑完整会话」的集成测试 + 踩坑记录

- [ ] **Step 1: 写失败的集成测试**

在 `crates/meshlink-core/tests/mesh_loopback.rs` 里加一个测试：起两个 `Manager`（现有测试已有基建），互相连上后，主控端 `open_bi` 写 `0x04` + `Hello`，被控端模拟「有宿主」回 `HelloAck`，主控端读到；然后被控端发 3 帧 `Video`，主控端逐帧读到并校验 payload 一致；最后发 `End{done}`，主控端读到 `End`。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-core --test mesh_loopback 串流`
Expected: FAIL。

- [ ] **Step 3: 实现到通过**

Run: `cargo test -p meshlink-core --test mesh_loopback 串流`
Expected: PASS。

- [ ] **Step 4: 跑全部质量门**

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd apps/desktop/src-tauri && cargo fmt --all -- --check && cargo clippy --all-targets -- -D warnings && cargo test
cd ../../android/src-tauri && cargo fmt --all -- --check && cargo clippy --all-targets -- -D warnings && cargo test
cd ../../.. && pnpm --filter @meshlink/ui typecheck && pnpm --filter @meshlink/web typecheck && pnpm -r test
```

Expected: 全部零告警、全绿。

- [ ] **Step 5: 记录踩坑**

在 `docs/HANDOFF.md` 的踩坑清单里补：
- 桌面端远程桌面**必须自持独立 `Client`**（复用 `AppState.client` 会让 60 Hz 输入与状态轮询互相排队、握手期间整条命令面冻结）；
- Tauri `Channel` 与 WebCodecs `decodeQueueSize` **都是无界的**，背压必须自己管，否则延迟累积；
- `read_state()` 返回 std 读守卫，**不能跨 await**；
- axum 0.8 的路径参数是 `{id}` 不是 `:id`。

- [ ] **Step 6: 提交**

```bash
git add crates/meshlink-core/tests docs/HANDOFF.md
git commit -m "test: 补串流远程桌面的回环集成测试与踩坑记录"
```

---

## 自查（写完后核对）

- **规格覆盖**：§2 现状（→ 全文背景）、§3 方案选择（→ 全文）、§4.1 分层（→ Task 1–8 的文件结构）、§4.2 桥（→ Task 4）、§4.3 帧协议（→ Task 1）、§4.4 API 与生命周期（→ Task 3 / 4 / 6 / 7）、§4.5 Web 帧端点（→ Task 5 / 9）、§4.6 输入（→ Task 2 / 6 / 8）、§4.7 被控宿主（→ Task 6）、§4.8 查看器（→ Task 8）、§5 算法（→ Task 2）、§6 文件清单（→ 本计划的文件结构）、§7 影响（→ Global Constraints + Task 3 的「只加不改」）、§8 安全（→ Task 4 的令牌 + Task 6 的独立 Client）、§9 打包（→ Task 6 的平台依赖）、§10 风险（→ Review Focus）、§11 验证（→ 各任务的测试步骤 + Task 10）。
- **规格里有、计划里漏的**：§9 的 **Wayland udev 规则**（`packaging/linux/` 下要加规则文件）——补进 Task 6 Step 5 的说明；§5.2 的**零 B 帧**——补进 Task 6 Step 4；§10 的 **R10（Channel 抖动）**——补进 Task 8 的验证说明。
- **步骤粒度**：每个步骤都能写出唯一合理的一步实现；签名都在 Interfaces 里，没有「自行设计」的留白。
- **类型一致**：`Frame` / `FrameType` / `InputEvent` / `InputKind`（Task 1）与 `api::DesktopInputEvent`（Task 3）是**两个不同的类型**（一个二进制、一个 JSON）——Task 4 / 6 / 7 的转换点写明。
