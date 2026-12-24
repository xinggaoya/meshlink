# 串流远程桌面 v4 · 阶段 A：光标独立通道与低延迟管线 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让光标不再被烤进视频帧 —— 光标走独立轻量通道，主控端本地预测绘制、远端校正；同时压低管线延迟，并具备测量 RTT 的能力。

**Architecture:** 协议层新增能力位 `CURSOR_CHANNEL` 与帧类型 `CursorState`/`CursorShape`；被控端把光标从视频帧里剥离，单独以 ~60Hz 发送；主控端叠加一层 canvas，本地鼠标位置立即绘制，远端 `CursorState` 只做校正。延迟测量复用新增的 `Ping`/`Pong` 帧（能力位 `LATENCY_PROBE`），为阶段 C 的自适应画质提供依据。

**Tech Stack:** Rust 2021（根 workspace，edition 1.85）、Tauri 2、Vue 3 + TypeScript + Naive UI、vitest。

**Spec:** `docs/superpowers/specs/2026-12-01-remote-desktop-v4-design.md`（§3 阶段 A）

## Global Constraints

- **新增帧类型必须先经能力位协商**：`FrameType::from_u8()` 对未知类型返回 `Err`，老对端收到会**直接拆掉会话**。每个新帧类型都要在 `crates/meshlink-daemon/src/desktop/viewer.rs:546` 的 `frame_allowed()` 里显式列出。
- **`caps::ALL` 保持不变**（仍只含 `SECURE_DESKTOP | SET_DISPLAY | DISPLAY_MODE | PRIVACY_SCREEN`）。新能力位由各端在握手时**显式声明**：主控端在 `Hello.caps`（`crates/meshlink-daemon/src/app.rs:2255`），被控端在 `HelloAck.caps`（`crates/meshlink-core/src/desktop/negotiate.rs:453`）。
- **老对端行为必须完全不变**：未声明 `CURSOR_CHANNEL` 时，被控端继续把光标烤进画面。
- 代码注释、日志、提交信息一律中文；提交信息用 Conventional Commits。
- 根 workspace 质量门：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 必须零告警全绿。
- `apps/desktop/src-tauri` 与 `apps/android/src-tauri` 是**独立 Cargo 工程**，根 workspace 覆盖不到，改到它们依赖的类型时要单独跑各自的质量门。
- 前端质量门：`pnpm --filter @meshlink/ui typecheck`、`pnpm --filter @meshlink/web typecheck`、`pnpm test` 全绿。
- 前端测试文件位置固定 `src/**/__tests__/**/*.spec.ts`。
- UI 文案客观克制，不加解释性备注。
- 协议常量不要随手改：ALPN `meshlink/3`、虚拟网段 `100.66.0.0/16`、本地 API 端口 `47832` 等保持不变。

---

## 文件结构

```text
crates/meshlink-core/src/desktop/
  frame.rs       改：caps::CURSOR_CHANNEL / caps::LATENCY_PROBE
                    新增 FrameType::CursorState / CursorShape / Ping / Pong
                    新增 mod cursor_state / cursor_shape / ping / pong
  negotiate.rs   改：Hello/HelloAck 的能力位声明

crates/meshlink-daemon/src/desktop/
  viewer.rs      改：frame_allowed() 逐帧类型门控；转发 CursorState/CursorShape/Pong
  host.rs        改：被控端侧发 CursorState/CursorShape/Pong

apps/desktop/src-tauri/src/desktop_host/
  windows.rs     改：光标不再烤进帧；光标图案转 RGBA
  host.rs        改：光标轮询；发 CursorState/CursorShape；Ping 应答
  encoder.rs     改：Encoder trait 增 try_resize；OpenH264 实现
  encoder/mf.rs  改：MfEncoder::try_resize（原地重协商）
  mod.rs         改：Encoder trait 定义处

packages/ui/src/
  api/cursor.ts                新：光标纯函数（校正、形状缓存、PNG 编码）
  api/__tests__/cursor.spec.ts 新：光标纯函数单测
  components/RemoteCursor.vue  新：光标叠加层组件
  components/RemoteVideo.vue   改：接入叠加层
  stores/remote.ts             改：光标状态、形状缓存、延迟
  bridge.ts                    改：新增光标与延迟的桥接接口
  api/types.ts                 改：新增类型

apps/desktop/src/bridge.ts   改：Tauri 事件 → 桥接回调
apps/web/src/bridge.ts      改：Web 端透传 + 能力位
apps/android/src/bridge.ts  改：安卓端透传
```

---

## Task A1：协议层新增能力位与光标帧编解码

**Files:**
- Modify: `crates/meshlink-core/src/desktop/frame.rs`
- Test: 同文件内的 `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: 无（起点）
- Produces:
  - `pub const caps::CURSOR_CHANNEL: u32 = 0x10`
  - `pub const caps::LATENCY_PROBE: u32 = 0x20`
  - `FrameType::CursorState = 0x0F`、`FrameType::CursorShape = 0x10`、`FrameType::Ping = 0x11`、`FrameType::Pong = 0x12`
  - `pub mod cursor_state { pub struct CursorState { pub x: u16, pub y: u16, pub shape_id: u8, pub visible: bool } pub fn encode(&CursorState) -> Vec<u8>; pub fn decode(&[u8]) -> Result<CursorState> }`
  - `pub mod cursor_shape { pub struct CursorShape { pub shape_id: u8, pub width: u8, pub height: u8, pub hot_x: i8, pub hot_y: i8, pub rgba: Vec<u8> } pub fn encode(&CursorShape) -> Vec<u8>; pub fn decode(&[u8]) -> Result<CursorShape> }`
  - `pub mod ping { pub fn encode(seq: u64) -> Vec<u8>; pub fn decode(&[u8]) -> Result<u64> }`
  - `pub mod pong { pub fn encode(seq: u64, rtt_us: u32) -> Vec<u8>; pub fn decode(&[u8]) -> Result<(u64, u32)> }`

- [ ] **Step 1: 写失败的测试**

在 `crates/meshlink-core/src/desktop/frame.rs` 的测试模块里加：

```rust
#[test]
fn 光标状态能编解码往返() {
    let value = cursor_state::CursorState {
        x: 1920,
        y: 1080,
        shape_id: 3,
        visible: true,
    };
    let bytes = cursor_state::encode(&value);
    assert_eq!(bytes.len(), 6, "光标状态负载固定 6 字节");
    let back = cursor_state::decode(&bytes).expect("解光标状态");
    assert_eq!(back, value);
}

#[test]
fn 光标状态负载长度不对就是错() {
    assert!(cursor_state::decode(&[0, 1, 2]).is_err());
    assert!(cursor_state::decode(&[0, 1, 2, 3, 4, 5, 6]).is_err());
}

#[test]
fn 光标形状能编解码往返() {
    let value = cursor_shape::CursorShape {
        shape_id: 7,
        width: 2,
        height: 2,
        hot_x: -1,
        hot_y: 0,
        rgba: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
    };
    let bytes = cursor_shape::encode(&value);
    assert_eq!(bytes.len(), 6 + 16, "头 6 字节 + 像素");
    let back = cursor_shape::decode(&bytes).expect("解光标形状");
    assert_eq!(back, value);
}

#[test]
fn 光标形状像素长度对不上就是错() {
    let bytes = cursor_shape::encode(&cursor_shape::CursorShape {
        shape_id: 1,
        width: 2,
        height: 2,
        hot_x: 0,
        hot_y: 0,
        rgba: vec![0; 16],
    });
    let mut bad = bytes.clone();
    bad.pop();
    assert!(cursor_shape::decode(&bad).is_err());
}

#[test]
fn 新帧类型的编号不能与既有帧撞车() {
    assert_eq!(FrameType::from_u8(0x0F).expect("帧类型"), FrameType::CursorState);
    assert_eq!(FrameType::from_u8(0x10).expect("帧类型"), FrameType::CursorShape);
    assert_eq!(FrameType::from_u8(0x11).expect("帧类型"), FrameType::Ping);
    assert_eq!(FrameType::from_u8(0x12).expect("帧类型"), FrameType::Pong);
}

#[test]
fn 能力位不与既有位撞车() {
    assert_eq!(caps::CURSOR_CHANNEL, 0x10);
    assert_eq!(caps::LATENCY_PROBE, 0x20);
    // ALL 保持一期到三期那四个位不变。
    assert_eq!(
        caps::ALL,
        caps::SECURE_DESKTOP | caps::SET_DISPLAY | caps::DISPLAY_MODE | caps::PRIVACY_SCREEN
    );
}

#[test]
fn ping_pong 能往返() {
    let bytes = ping::encode(42);
    assert_eq!(ping::decode(&bytes).expect("解 ping"), 42);
    let bytes = pong::encode(42, 1234);
    let (seq, rtt) = pong::decode(&bytes).expect("解 pong");
    assert_eq!(seq, 42);
    assert_eq!(rtt, 1234);
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p meshlink-core desktop::frame -- --nocapture`
Expected: 编译失败 —— `cursor_state` / `cursor_shape` / `ping` / `pong` 模块不存在，`caps::CURSOR_CHANNEL` 不存在。

- [ ] **Step 3: 实现协议层**

在 `frame.rs` 里做四件事：

```rust
// 1) caps 模块新增两个位（**不要改 ALL**）：
/// **光标独立通道**（被控端把光标从画面里剥离，单独发）。
pub const CURSOR_CHANNEL: u32 = 0x10;
/// **延迟探测**（Ping / Pong）—— 阶段 C 自适应画质的前提。
pub const LATENCY_PROBE: u32 = 0x20;

// 2) FrameType 枚举追加四个变体（在 PrivacyState = 0x0E 之后）：
/// 被控端 → 主控端：光标状态（位置 + 形状 ID + 可见性）。
/// 需要能力位 caps::CURSOR_CHANNEL。
CursorState = 0x0F,
/// 被控端 → 主控端：光标形状位图（RGBA 原始像素 + 热点偏移）。
/// 需要能力位 caps::CURSOR_CHANNEL。
CursorShape = 0x10,
/// 主控端 → 被控端：延迟探测（带序号）。
/// 需要能力位 caps::LATENCY_PROBE。
Ping = 0x11,
/// 被控端 → 主控端：延迟探测应答（带序号）。
/// 需要能力位 caps::LATENCY_PROBE。
Pong = 0x12,

// 3) FrameType::from_u8 补四个分支（未知值仍返回 Err）：
0x0F => FrameType::CursorState,
0x10 => FrameType::CursorShape,
0x11 => FrameType::Ping,
0x12 => FrameType::Pong,
```

- [ ] **Step 4: 实现光标状态与光标形状的编解码**

追加到 `frame.rs`：

```rust
/// 光标状态（被控端 → 主控端）。
pub mod cursor_state {
    use crate::error::{Error, Result};

    /// 光标位置与形状。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct CursorState {
        /// 被控端屏幕上的 X（像素）。
        pub x: u16,
        /// 被控端屏幕上的 Y（像素）。
        pub y: u16,
        /// 形状编号（0 = 隐藏；1..=255 对应主控端已缓存的形状）。
        pub shape_id: u8,
        /// 光标是否可见。
        pub visible: bool,
    }

    /// 编码成 6 字节：[u16 x][u16 y][u8 shape_id][u8 flags]。
    ///
    /// **坐标用 u16** —— 被控端屏幕宽度不超过 65535。
    pub fn encode(value: &CursorState) -> Vec<u8> {
        let mut out = Vec::with_capacity(6);
        out.extend_from_slice(&value.x.to_be_bytes());
        out.extend_from_slice(&value.y.to_be_bytes());
        out.push(value.shape_id);
        out.push(if value.visible { 0x01 } else { 0x00 });
        out
    }

    /// 解码（负载必须恰好 6 字节）。
    pub fn decode(bytes: &[u8]) -> Result<CursorState> {
        if bytes.len() != 6 {
            return Err(Error::Other(format!(
                "光标状态负载必须是 6 字节（收到 {} 字节）",
                bytes.len()
            )));
        }
        Ok(CursorState {
            x: u16::from_be_bytes([bytes[0], bytes[1]]),
            y: u16::from_be_bytes([bytes[2], bytes[3]]),
            shape_id: bytes[4],
            visible: bytes[5] & 0x01 != 0,
        })
    }
}

/// 光标形状（被控端 → 主控端）。
pub mod cursor_shape {
    use crate::error::{Error, Result};

    /// 一个光标图案（原始 RGBA 像素）。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CursorShape {
        /// 形状编号（与光标状态里的对应）。
        pub shape_id: u8,
        /// 图案宽（像素）。
        pub width: u8,
        /// 图案高（像素）。
        pub height: u8,
        /// 热点 X（相对左上角，可为负）。
        pub hot_x: i8,
        /// 热点 Y（相对左上角，可为负）。
        pub hot_y: i8,
        /// RGBA 像素，行优先，长度 = width * height * 4。
        pub rgba: Vec<u8>,
    }

    /// 编码：[u8 shape_id][u8 width][u8 height][i8 hot_x][i8 hot_y][RGBA]。
    pub fn encode(value: &CursorShape) -> Vec<u8> {
        let mut out = Vec::with_capacity(6 + value.rgba.len());
        out.push(value.shape_id);
        out.push(value.width);
        out.push(value.height);
        out.push(value.hot_x as u8);
        out.push(value.hot_y as u8);
        out.extend_from_slice(&value.rgba);
        out
    }

    /// 解码（像素长度必须与宽高吻合）。
    pub fn decode(bytes: &[u8]) -> Result<CursorShape> {
        if bytes.len() < 6 {
            return Err(Error::Other(format!(
                "光标形状负载太短（{} 字节，至少 6 字节）",
                bytes.len()
            )));
        }
        let width = bytes[1];
        let height = bytes[2];
        let expected = width as usize * height as usize * 4;
        let rgba = bytes[6..].to_vec();
        if rgba.len() != expected {
            return Err(Error::Other(format!(
                "光标形状像素长度对不上（宽高要 {expected} 字节，实际 {} 字节）",
                rgba.len()
            )));
        }
        Ok(CursorShape {
            shape_id: bytes[0],
            width,
            height,
            hot_x: bytes[3] as i8,
            hot_y: bytes[4] as i8,
            rgba,
        })
    }
}

/// 延迟探测请求（主控端 → 被控端）。
pub mod ping {
    use crate::error::{Error, Result};

    /// 编码成 8 字节序号。
    pub fn encode(seq: u64) -> Vec<u8> {
        seq.to_be_bytes().to_vec()
    }

    /// 解码序号。
    pub fn decode(bytes: &[u8]) -> Result<u64> {
        if bytes.len() != 8 {
            return Err(Error::Other(format!(
                "ping 负载必须是 8 字节（收到 {} 字节）",
                bytes.len()
            )));
        }
        Ok(u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }
}

/// 延迟探测应答（被控端 → 主控端）。
pub mod pong {
    use crate::error::{Error, Result};

    /// 编码成 [u64 seq][u32 rtt_us]。
    pub fn encode(seq: u64, rtt_us: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(12);
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&rtt_us.to_be_bytes());
        out
    }

    /// 解码。
    pub fn decode(bytes: &[u8]) -> Result<(u64, u32)> {
        if bytes.len() != 12 {
            return Err(Error::Other(format!(
                "pong 负载必须是 12 字节（收到 {} 字节）",
                bytes.len()
            )));
        }
        let seq = u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        let rtt = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        Ok((seq, rtt))
    }
}
```

- [ ] **Step 5: 运行测试确认通过**

Run: `cargo test -p meshlink-core desktop::frame -- --nocapture`
Expected: PASS，新增 7 个测试。

- [ ] **Step 6: 跑质量门**

Run: `cargo fmt --all && cargo clippy -p meshlink-core --all-targets -- -D warnings && cargo test -p meshlink-core`
Expected: 零告警，全绿。

- [ ] **Step 7: 提交**

```bash
git add crates/meshlink-core/src/desktop/frame.rs
git commit -m "feat(core): 串流协议新增光标通道与延迟探测帧"
```

---

## Task A2：能力位声明与逐帧类型门控

**Files:**
- Modify: `crates/meshlink-core/src/desktop/negotiate.rs`
- Modify: `crates/meshlink-daemon/src/desktop/viewer.rs`
- Modify: `crates/meshlink-daemon/src/app.rs`
- Test: `crates/meshlink-daemon/src/desktop/viewer.rs`（既有测试模块）、`crates/meshlink-daemon/tests/desktop_e2e.rs`

**Interfaces:**
- Consumes: Task A1 的 `caps::CURSOR_CHANNEL`、`caps::LATENCY_PROBE`、`FrameType::{CursorState, CursorShape, Ping, Pong}`
- Produces:
  - `frame_allowed(kind: FrameType, peer_caps: u32) -> bool`（签名不变，行为扩展）
  - 主控端握手时声明的能力位包含 `CURSOR_CHANNEL` 与 `LATENCY_PROBE`

**为什么这一步最关键**：`frame_allowed()` 的兜底分支是 `_ => true`（**默认放行**），而 `FrameType::from_u8()` 对未知类型返回 `Err` —— 老对端收到会**当场拆掉会话**。新帧类型若不在这里显式列出，就会被发给没声明能力位的对端。

- [ ] **Step 1: 写失败的测试**

在 `crates/meshlink-daemon/src/desktop/viewer.rs` 的测试模块里加：

```rust
#[test]
fn 光标帧要对方声明了能力位才能发() {
    assert!(frame_allowed(FrameType::CursorState, caps::CURSOR_CHANNEL));
    assert!(frame_allowed(FrameType::CursorShape, caps::CURSOR_CHANNEL));
    // 没声明 → 不能发（老对端收到未知帧类型会直接拆会话）。
    assert!(!frame_allowed(FrameType::CursorState, 0));
    assert!(!frame_allowed(FrameType::CursorShape, caps::SET_DISPLAY));
}

#[test]
fn 延迟探测帧要对方声明了能力位才能发() {
    assert!(frame_allowed(FrameType::Ping, caps::LATENCY_PROBE));
    assert!(frame_allowed(FrameType::Pong, caps::LATENCY_PROBE));
    assert!(!frame_allowed(FrameType::Ping, 0));
    assert!(!frame_allowed(FrameType::Pong, caps::CURSOR_CHANNEL));
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p meshlink-daemon frame_allowed -- --nocapture`
Expected: FAIL —— 新增的断言不成立（兜底分支 `_ => true` 放行）。

- [ ] **Step 3: 实现门控**

在 `crates/meshlink-daemon/src/desktop/viewer.rs` 的 `frame_allowed()` 里，**在兜底分支之前**加：

```rust
FrameType::CursorState | FrameType::CursorShape => {
    peer_caps & caps::CURSOR_CHANNEL != 0
}
FrameType::Ping | FrameType::Pong => peer_caps & caps::LATENCY_PROBE != 0,
```

**关键**：兜底分支 `_ => true` 必须保持兜底语义，但**新帧类型一定要显式列出** —— 否则会被发给没声明能力位的对端，对方当场拆会话。

- [ ] **Step 4: 主控端声明能力位**

`crates/meshlink-daemon/src/app.rs:2255` 改为：

```rust
// **主控端的能力位**：被控端据此决定能不能给它发新帧类型。
// 主控端能收 `SecureState` / `SetDisplayAck` / `DisplayModeList`，
// 也能发 `SetDisplay` / `SetDisplayMode` —— 全都支持。
//
// **光标通道与延迟探测也是主控端支持的**（本端会解析
// `CursorState` / `CursorShape`，也会发 `Ping`）—— 显式声明，
// **不要塞进 `caps::ALL`**：那会让一期对端的能力位断言失败
// （`crates/meshlink-daemon/tests/desktop_e2e.rs:423`）。
caps: caps
    | meshlink_core::desktop::frame::caps::ALL
    | meshlink_core::desktop::frame::caps::CURSOR_CHANNEL
    | meshlink_core::desktop::frame::caps::LATENCY_PROBE,
```

- [ ] **Step 5: 被控端声明能力位**

`crates/meshlink-core/src/desktop/negotiate.rs:453` 附近改为：

```rust
// `HelloAck.caps` 是「被控端的能力位」（不是回显主控端的）。
// 主控端据此决定能不能给被控端发新帧类型；
// 反过来，主控端的能力位在 `Hello.caps` 里。
//
// **显式加上光标通道与延迟探测**：被控端确实实现了
// （光标从画面剥离 + 应答 Ping）。
caps: (host_caps & CAPS_ALL)
    | meshlink_core::desktop::frame::caps::CURSOR_CHANNEL
    | meshlink_core::desktop::frame::caps::LATENCY_PROBE,
```

**注意**：原来写的是 `host_caps & CAPS_ALL`（无括号）。Rust 里 `&` 优先级高于 `|`，所以原意是 `(host_caps & CAPS_ALL)` —— 加括号让意图明确。

- [ ] **Step 6: 运行测试确认通过**

Run: `cargo test -p meshlink-daemon -- --nocapture`
Expected: PASS。特别确认 `crates/meshlink-daemon/tests/desktop_e2e.rs:423` 的「一期对端的能力位必须是 0」**仍然通过**（`caps::ALL` 没变，一期对端 `caps=0`）。

- [ ] **Step 7: 跑质量门**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 零告警，全绿。

- [ ] **Step 8: 提交**

```bash
git add crates/meshlink-core/src/desktop/negotiate.rs crates/meshlink-daemon/src/desktop/viewer.rs crates/meshlink-daemon/src/app.rs
git commit -m "feat(core): 串流协议能力位声明与新帧类型门控"
```

---

## Task A3：被控端把光标从画面剥离

**Files:**
- Modify: `apps/desktop/src-tauri/src/desktop_host/windows.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_host/mod.rs`
- Test: `apps/desktop/src-tauri/src/desktop_host/windows.rs`（既有测试模块）

**Interfaces:**
- Consumes: 无（纯被控端内部）
- Produces:
  - `WindowsCapturer` 新增字段 `cursor_in_frame: bool`
  - `Capturer` trait 新增 `fn set_cursor_in_frame(&mut self, value: bool) {}`（默认空实现）
  - `Capturer` trait 新增 `fn cursor_sample(&self) -> Option<CursorSample>`（默认 `None`）
  - `Capturer` trait 新增 `fn cursor_shape_rgba(&mut self) -> Option<(u8, u8, u8, i8, i8, Vec<u8>)>`（默认 `None`）
  - `CursorSample` 改为带 `x` / `y`（**热点位置**）/ `shape_handle` 的形式

**背景**（当前实现）：`windows.rs:491` 的 `compose()`、`:503` 的 `compose_from_last()`、`:513` 的 `cursor_update()` 三个函数都会把光标**画进帧**。协商了 `CURSOR_CHANNEL` 后，这三个函数都不能再画。

**坐标换算**：现有 `CursorSample` 的 `left` / `top` 是**图案左上角**的位置，热点在 `cursor_geometry.hot_x` / `hot_y`。**光标位置应该是热点**（鼠标指针尖），即 `left + hot_x` / `top + hot_y`。本任务把 `CursorSample` 改成直接带 `x` / `y`（热点位置）与 `shape_handle`，Task A4 直接用它。

- [ ] **Step 1: 写失败的测试**

在 `apps/desktop/src-tauri/src/desktop_host/windows.rs` 的测试模块里加：

```rust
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
```

在同文件的测试模块里加辅助函数（Rust 允许在同文件的测试模块里为同一类型加 `impl`）：

```rust
/// 造一个测试用抓屏器。
fn test_capturer(cursor_in_frame: bool) -> WindowsCapturer {
    let mut capturer = WindowsCapturer::for_test(vec![(0, 0, 4, 4)], 0);
    capturer.set_cursor_in_frame(cursor_in_frame);
    capturer
}
```

并在 `windows.rs` 里加只在测试用的辅助：

```rust
#[cfg(test)]
impl WindowsCapturer {
    /// 造一个测试用抓屏器（不做真实的 DXGI 初始化）。
    pub fn for_test(rects: Vec<(i32, i32, u32, u32)>, selected: usize) -> Self {
        // 字段名与实际的定义保持一致（以代码为准）。
        Self {
            monitors: Vec::new(),
            desktop_rects: rects,
            selected_index: selected,
            last: None,
            drawn: None,
            cursor_geometry: None,
            last_recreate_attempt: None,
            dxgi_degraded: true,
            cursor_in_frame: true,
        }
    }

    /// 设置「光标是否烤进帧」。
    pub fn set_cursor_in_frame(&mut self, value: bool) {
        self.cursor_in_frame = value;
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
```

**注意**：`WindowsCapturer` 的字段清单要与 `windows.rs` 里实际的定义一致（以代码为准，字段名可能有出入）。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd apps/desktop/src-tauri && cargo test 光标 -- --nocapture`
Expected: 编译失败 —— `for_test` / `set_cursor_in_frame` / `compose_for_test` / `last_for_test` 不存在。

- [ ] **Step 3: 实现「光标不烤进帧」**

3.1 `WindowsCapturer` 加字段：

```rust
/// **光标要不要烤进帧**。
///
/// `true` = 老行为（光标画进画面，光标一动就是一次整帧重编码）。
/// `false` = 光标独立通道（光标不进画面，单独走 `CursorState` 帧）。
cursor_in_frame: bool,
```

3.2 `compose()` 改成：

```rust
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
```

3.3 `compose_from_last()` 改成：

```rust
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
```

3.4 `cursor_update()` 改成：

```rust
fn cursor_update(&mut self) -> Option<RawFrame> {
    if !self.cursor_in_frame {
        // 光标独立通道：光标移动**不出新帧**（视频帧不因光标而重编码）。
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
```

3.5 `CursorSample` 改成热点位置 + 形状句柄：

```rust
/// 画进帧里的指针：热点位置（鼠标指针尖）+ 形状句柄。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorSample {
    /// 热点 X（相对本显示器左上角）。
    pub x: i32,
    /// 热点 Y（相对本显示器左上角）。
    pub y: i32,
    /// 形状句柄（变了就是形状变了）。
    pub shape_handle: usize,
}
```

**注意**：`paint_cursor()` 现在用的是「图案左上角」位置，要改成「热点位置 - 热点偏移 = 图案左上角」。改 `poll_cursor()`：

```rust
fn poll_cursor(&mut self) -> Option<CursorSample> {
    let origin = self
        .desktop_rects
        .get(self.selected_index)
        .map(|r| (r.0, r.1))?;
    let info = cursor_info()?;
    let handle = info.hCursor.0 as usize;
    let geometry = match self.cursor_geometry {
        Some(geometry) if geometry.handle == handle => geometry,
        _ => {
            let geometry = cursor_geometry(handle)?;
            self.cursor_geometry = Some(geometry);
            geometry
        }
    };
    Some(CursorSample {
        // **热点位置**（鼠标指针尖）：屏幕坐标 - 显示器原点 - 图案热点。
        x: info.ptScreenPos.x - origin.0 - geometry.hot_x,
        y: info.ptScreenPos.y - origin.1 - geometry.hot_y,
        shape_handle: handle,
    })
}
```

同时 `paint_cursor()` 里要把「热点位置」换回「图案左上角」：

```rust
// 热点位置 → 图案左上角。
let left = sample.x - geometry.hot_x;
let top = sample.y - geometry.hot_y;
```

3.6 `Capturer` trait 加三个方法（默认实现）：

```rust
/// **光标要不要烤进帧**。
///
/// 默认 `true` = 老行为（光标画进画面）。
/// 光标独立通道下设为 `false`（光标不进画面，单独走 `CursorState` 帧）。
fn set_cursor_in_frame(&mut self, _value: bool) {}

/// 取当前光标状态（位置 + 形状句柄）。
///
/// 默认 `None` = 这个平台拿不到光标。
fn cursor_sample(&self) -> Option<CursorSample> {
    None
}

/// 取当前光标图案的 RGBA 像素。
///
/// 返回 `(形状编号, 宽, 高, 热点 x, 热点 y, RGBA)`。
fn cursor_shape_rgba(&mut self) -> Option<(u8, u8, u8, i8, i8, Vec<u8>)> {
    None
}
```

3.7 `WindowsCapturer` 实现这两个方法：

```rust
impl WindowsCapturer {
    /// 设置「光标是否烤进帧」。
    fn set_cursor_in_frame(&mut self, value: bool) {
        self.cursor_in_frame = value;
    }

    /// 取当前光标状态（位置 + 形状）。
    ///
    /// **与有没有新帧无关** —— `GetCursorInfo` 每次都能问到。
    fn cursor_sample(&self) -> Option<CursorSample> {
        self.poll_cursor()
    }

    /// 取当前光标图案的 RGBA 像素。
    fn cursor_shape_rgba(&mut self) -> Option<(u8, u8, u8, i8, i8, Vec<u8>)> {
        let sample = self.poll_cursor()?;
        let geometry = self.cursor_geometry?;
        let rgba = cursor_rgba(&geometry, &sample)?;
        Some((
            geometry.handle as u8,
            geometry.width as u8,
            geometry.height as u8,
            geometry.hot_x as i8,
            geometry.hot_y as i8,
            rgba,
        ))
    }
}
```

**注意**：`WindowsCapturer` 里已经有 `set_cursor_in_frame` 的字段同名问题 —— 字段叫 `cursor_in_frame`，方法叫 `set_cursor_in_frame`，不冲突。

3.8 新增 `cursor_rgba()`：把 GDI 位图转 RGBA 原始像素。

**实现要求**：照抄 `windows.rs` 里已有的 `draw_cursor()`（它已经在用 `DrawIconEx` + 兼容 DC 画光标）的做法，把「画到帧上」改成「画到一块与图案同尺寸的离屏位图」，再用 `GetDIBits` 取回。

**关键**：`GetDIBits` 默认给 **BGRA**，要**交换 R 与 B 两个通道**才得到 RGBA。这一步要有单测覆盖（构造一个已知颜色的位图，验证通道顺序）。

```rust
/// 把 GDI 位图转成 RGBA 原始像素（行优先）。
///
/// **GDI 给的是 BGRA** —— 要交换 R 与 B 才是 RGBA。
fn cursor_rgba(geometry: &CursorGeometry, sample: &CursorSample) -> Option<Vec<u8>> {
    // 画到一块 geometry.width × geometry.height 的离屏位图，
    // 再 GetDIBits 取回 BGRA，最后交换通道。
    // （GDI 调用照 draw_cursor() 的写法改）
    cursor_bitmap_rgba(geometry, sample)
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd apps/desktop/src-tauri && cargo test 光标 -- --nocapture`
Expected: PASS。

- [ ] **Step 5: 跑质量门（独立工程）**

Run: `cd apps/desktop/src-tauri && cargo fmt --all && cargo clippy --all-targets -- -D warnings && cargo test`
Expected: 零告警，全绿（既有 115 passed / 5 ignored 基础上新增测试）。

- [ ] **Step 6: 提交**

```bash
git add apps/desktop/src-tauri/src/desktop_host/windows.rs apps/desktop/src-tauri/src/desktop_host/mod.rs
git commit -m "feat(desktop): 光标可从画面剥离，不再触发整帧重编码"
```

---

## Task A4：被控端光标轮询与帧发送

**Files:**
- Modify: `apps/desktop/src-tauri/src/desktop_host/host.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_host/mod.rs`
- Test: `apps/desktop/src-tauri/src/desktop_host/host.rs`（既有测试模块）

**Interfaces:**
- Consumes: Task A1 的 `frame::cursor_state::{encode, CursorState}`、`frame::cursor_shape::{encode, CursorShape}`、`frame::ping::decode`、`frame::pong::encode`；Task A3 的 `cursor_sample()` / `cursor_shape_rgba()`
- Produces:
  - `SessionState` 新增 `cursor_channel: bool`、`latency_probe: bool`
  - 被控端能发 `CursorState` / `CursorShape` / `Pong` 帧

- [ ] **Step 1: 写失败的测试**

在 `apps/desktop/src-tauri/src/desktop_host/host.rs` 的测试模块里加：

```rust
#[test]
fn 光标通道默认不开() {
    let session = SessionState::default();
    assert!(!session.cursor_channel, "默认不开光标通道");
    assert!(!session.latency_probe, "默认不开延迟探测");
}

#[test]
fn 握手记录了主控端的能力位() {
    let hello = Hello {
        caps: meshlink_core::desktop::frame::caps::CURSOR_CHANNEL
            | meshlink_core::desktop::frame::caps::LATENCY_PROBE,
        ..Default::default()
    };
    let session = SessionState::from_hello(&hello);
    assert!(session.cursor_channel);
    assert!(session.latency_probe);
}

#[test]
fn 老对端没声明能力位时光标通道是关的() {
    let hello = Hello {
        caps: 0,
        ..Default::default()
    };
    let session = SessionState::from_hello(&hello);
    assert!(!session.cursor_channel);
    assert!(!session.latency_probe);
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd apps/desktop/src-tauri && cargo test 光标 -- --nocapture`
Expected: 编译失败 —— `SessionState` 没有 `cursor_channel` / `latency_probe` / `from_hello` / `Default`。

- [ ] **Step 3: 实现会话状态**

在 `host.rs` 的 `SessionState` 里加两个字段，并补 `Default` 与 `from_hello`：

```rust
/// 主控端是否声明了**光标独立通道**。
///
/// 开了：光标从画面剥离，单独发 `CursorState` / `CursorShape`。
/// 没开：光标烤进画面（老行为）。
cursor_channel: bool,
/// 主控端是否声明了**延迟探测**。
///
/// 开了：要应答 `Ping`（回 `Pong`）。
latency_probe: bool,
```

```rust
impl Default for SessionState {
    fn default() -> Self {
        Self {
            privacy: false,
            params: control::EncoderParams::default(),
            force_key: false,
            force_frame: false,
            input_blocked: false,
            prefer_hw: false,
            host_size: (0, 0),
            peer_caps: 0,
            last_feedback: None,
            base_bitrate_bps: 0,
            cursor_channel: false,
            latency_probe: false,
        }
    }
}

impl SessionState {
    /// 从握手里读出主控端的能力位。
    fn from_hello(hello: &Hello) -> Self {
        let mut state = Self::default();
        state.peer_caps = hello.caps;
        state.cursor_channel =
            hello.caps & meshlink_core::desktop::frame::caps::CURSOR_CHANNEL != 0;
        state.latency_probe =
            hello.caps & meshlink_core::desktop::frame::caps::LATENCY_PROBE != 0;
        state
    }
}
```

**注意**：`control::EncoderParams` 是否实现 `Default` 以代码为准；若没有，按它的实际字段构造。

- [ ] **Step 4: 抓屏器按能力位决定光标是否烤进帧**

给 `Capturer` trait 加一个默认空实现的方法（非 Windows 平台不需要真做什么）：

```rust
/// **光标要不要烤进帧**。
///
/// 默认 `true` = 老行为（光标画进画面）。
/// 光标独立通道下设为 `false`（光标不进画面，单独走 `CursorState` 帧）。
fn set_cursor_in_frame(&mut self, _value: bool) {}
```

在 `Host::for_hello` 里，被控端声明了光标通道就关掉：

```rust
// **光标独立通道**：主控端声明了就别把光标画进画面
// （光标一动就是一次整帧重编码 —— 这正是「光标卡顿」的根因）。
if state.cursor_channel {
    capturer.set_cursor_in_frame(false);
}
```

（`capturer` 的可变引用怎么拿以代码为准 —— 它在 `Host` 的字段里。）

- [ ] **Step 5: 实现光标轮询发送**

光标轮询**不能阻塞视频抓屏**。在 `host.rs` 里新增：

```rust
/// 光标通道的轮询间隔（微秒）。
///
/// ~60Hz —— 与常见鼠标回报率一致。
const CURSOR_POLL_US: u64 = 16_000;

/// 一次光标采样（位置 + 可选的形状）。
struct CursorReport {
    /// 被控端屏幕上的 X（像素，热点位置）。
    x: u16,
    /// 被控端屏幕上的 Y（像素，热点位置）。
    y: u16,
    /// 形状编号（0 = 隐藏）。
    shape_id: u8,
    /// 是否可见。
    visible: bool,
    /// 形状变了才有（形状编号、宽、高、热点 x/y、RGBA）。
    shape: Option<(u8, u8, u8, i8, i8, Vec<u8>)>,
}
```

轮询循环（**独立线程**，不阻塞视频抓屏）：

```rust
/// 光标轮询循环。
///
/// **独立于视频流水线**：光标一动就让视频重编码会拖死画面。
/// 这里只发坐标，不碰画面。
fn cursor_loop(
    capturer: &mut dyn Capturer,
    tx: &mpsc::Sender<CursorReport>,
    stop: &AtomicBool,
) {
    let mut last_shape: u32 = 0;
    while !stop.load(Ordering::Acquire) {
        let Some(sample) = capturer.cursor_sample() else {
            sleep_unless_stopped(stop, Duration::from_millis(10));
            continue;
        };
        // 形状变了才取位图（GetIconInfo 会创建 GDI 位图，不能每帧做）。
        let shape = if sample.shape_handle != last_shape {
            last_shape = sample.shape_handle;
            capturer.cursor_shape_rgba()
        } else {
            None
        };
        let _ = tx.try_send(CursorReport {
            x: sample.x,
            y: sample.y,
            shape_id: (last_shape & 0xFF) as u8,
            visible: true,
            shape,
        });
        sleep_unless_stopped(stop, Duration::from_micros(CURSOR_POLL_US));
    }
}
```

**注意**：`CursorSample` 现有字段是 `left` / `top`（图案左上角位置），**不是** `x` / `y`。光标位置应该是**热点位置**（鼠标指针尖），即 `left + hot_x` / `top + hot_y`。Task A3 要把 `CursorSample` 改成带 `x` / `y` / `shape_handle` 的形式，**以 Task A3 的定义为准**。

在 `pump()` 的 `tokio::select!` 里加一路：

```rust
// **光标状态**（光标独立通道）。
Some(report) = cursor_rx.recv() => {
    let allowed = state.lock().await.cursor_channel;
    if !allowed {
        continue;
    }
    // 形状变了才发形状帧（典型箭头 32×32 = 4KB，不能每帧发）。
    if let Some((shape_id, width, height, hot_x, hot_y, rgba)) = report.shape {
        let frame = Frame {
            kind: FrameType::CursorShape,
            payload: meshlink_core::desktop::frame::cursor_shape::encode(
                &meshlink_core::desktop::frame::cursor_shape::CursorShape {
                    shape_id,
                    width,
                    height,
                    hot_x,
                    hot_y,
                    rgba,
                },
            ),
        };
        let _ = write_frame(&mut write_half, &frame).await;
    }
    let frame = Frame {
        kind: FrameType::CursorState,
        payload: meshlink_core::desktop::frame::cursor_state::encode(
            &meshlink_core::desktop::frame::cursor_state::CursorState {
                x: report.x,
                y: report.y,
                shape_id: report.shape_id,
                visible: report.visible,
            },
        ),
    };
    let _ = write_frame(&mut write_half, &frame).await;
}
```

- [ ] **Step 6: 实现 Ping 应答**

在 `host.rs` 的 `pump()` 的 `match frame.kind` 里加：

```rust
FrameType::Ping => {
    // **能力位门控**：主控端没声明延迟探测就别理。
    if state.lock().await.latency_probe {
        let seq = meshlink_core::desktop::frame::ping::decode(&frame.payload)?;
        // 被控端不测量往返，只回序号（RTT 由主控端自己算）。
        let out = Frame {
            kind: FrameType::Pong,
            payload: meshlink_core::desktop::frame::pong::encode(seq, 0),
        };
        let _ = write_frame(&mut write_half, &out).await;
    }
}
```

- [ ] **Step 7: 运行测试确认通过**

Run: `cd apps/desktop/src-tauri && cargo test -- --nocapture`
Expected: 全绿。

- [ ] **Step 8: 跑质量门（独立工程）**

Run: `cd apps/desktop/src-tauri && cargo fmt --all && cargo clippy --all-targets -- -D warnings && cargo test`
Expected: 零告警，全绿。

- [ ] **Step 9: 提交**

```bash
git add apps/desktop/src-tauri/src/desktop_host/host.rs apps/desktop/src-tauri/src/desktop_host/mod.rs
git commit -m "feat(desktop): 被控端独立发送光标状态与形状，应答延迟探测"
```

---

## Task A5：主控端光标叠加层（纯函数 + 组件）

**Files:**
- Create: `packages/ui/src/api/cursor.ts`
- Create: `packages/ui/src/api/__tests__/cursor.spec.ts`
- Create: `packages/ui/src/components/RemoteCursor.vue`
- Modify: `packages/ui/src/components/RemoteVideo.vue`
- Modify: `packages/ui/src/stores/remote.ts`
- Modify: `packages/ui/src/bridge.ts`
- Modify: `packages/ui/src/api/types.ts`

**Interfaces:**
- Consumes: Task A1 的帧负载（经桥接层传入）
- Produces:
  - `packages/ui/src/api/cursor.ts`：
    - `export interface RemoteCursorState { x: number; y: number; shapeId: number; visible: boolean }`
    - `export interface RemoteCursorShape { shapeId: number; width: number; height: number; hotX: number; hotY: number; rgba: Uint8Array }`
    - `export function clampCursorPosition(state, width, height): RemoteCursorState`
    - `export function reconcileCursor(local, remote, maxDrift): { x, y, snapped }`
    - `export function shapeDataUrl(shape): string`
    - `export class CursorShapeCache { get(shapeId); put(shape); clear() }`
  - `packages/ui/src/bridge.ts` 新增：`onRemoteCursor?`、`onRemoteCursorShape?`、`onRemoteLatency?`
  - `packages/ui/src/stores/remote.ts` 新增：`cursorState`、`cursorShapes`、`latencyMs`

- [ ] **Step 1: 写失败的测试**

创建 `packages/ui/src/api/__tests__/cursor.spec.ts`：

```ts
import { describe, expect, it } from 'vitest'

import {
  clampCursorPosition,
  CursorShapeCache,
  reconcileCursor,
  shapeDataUrl,
} from '../cursor'

describe('光标位置', () => {
  it('超出画面范围时要夹住', () => {
    const clamped = clampCursorPosition(
      { x: 9999, y: -5, shapeId: 1, visible: true },
      1920,
      1080,
    )
    expect(clamped.x).toBe(1919)
    expect(clamped.y).toBe(0)
  })

  it('画面尺寸未知时原样返回', () => {
    const state = { x: 100, y: 200, shapeId: 1, visible: true }
    expect(clampCursorPosition(state, 0, 0)).toEqual(state)
  })
})

describe('本地预测与远端校正', () => {
  it('偏差很小时就地校正', () => {
    const result = reconcileCursor({ x: 100, y: 200 }, { x: 103, y: 202 }, 8)
    expect(result.snapped).toBe(true)
    expect(result.x).toBe(103)
    expect(result.y).toBe(202)
  })

  it('偏差很大时保持本地预测不硬跳', () => {
    const result = reconcileCursor({ x: 100, y: 200 }, { x: 900, y: 900 }, 8)
    expect(result.snapped).toBe(false)
    expect(result.x).toBe(100)
    expect(result.y).toBe(200)
  })
})

describe('光标形状缓存', () => {
  it('按编号存取', () => {
    const cache = new CursorShapeCache()
    const shape = {
      shapeId: 3,
      width: 1,
      height: 1,
      hotX: 0,
      hotY: 0,
      rgba: new Uint8Array([1, 2, 3, 4]),
    }
    cache.put(shape)
    expect(cache.get(3)).toEqual(shape)
    expect(cache.get(4)).toBeNull()
  })
})

describe('形状转 data URL', () => {
  it('能生成 png 的 data URL', () => {
    const url = shapeDataUrl({
      shapeId: 1,
      width: 1,
      height: 1,
      hotX: 0,
      hotY: 0,
      rgba: new Uint8Array([255, 0, 0, 255]),
    })
    expect(url.startsWith('data:image/png;base64,')).toBe(true)
  })
})
```

- [ ] **Step 2: 运行测试确认失败**

Run: `pnpm --filter @meshlink/ui test -- src/api/__tests__/cursor.spec.ts`
Expected: FAIL —— `../cursor` 模块不存在。

- [ ] **Step 3: 实现纯函数模块**

创建 `packages/ui/src/api/cursor.ts`。**核心是 `reconcileCursor`** —— 远端校正不能硬跳（否则光标会抽搐）：

```ts
/**
 * 串流光标的纯函数：位置校正、形状缓存、形状转图片。
 *
 * **抽成纯函数是为了能在 vitest 里测** —— WebCodecs 与画布在 jsdom 里
 * 都不存在，但「本地预测与远端校正怎么合并」恰恰是光标跟不跟手的关键。
 */

/** 远端光标状态。 */
export interface RemoteCursorState {
  /** 被控端屏幕上的 X（像素）。 */
  x: number
  /** 被控端屏幕上的 Y（像素）。 */
  y: number
  /** 形状编号（0 = 隐藏）。 */
  shapeId: number
  /** 是否可见。 */
  visible: boolean
}

/** 远端光标形状（原始 RGBA 像素）。 */
export interface RemoteCursorShape {
  /** 形状编号。 */
  shapeId: number
  /** 图案宽（像素）。 */
  width: number
  /** 图案高（像素）。 */
  height: number
  /** 热点 X（相对左上角）。 */
  hotX: number
  /** 热点 Y（相对左上角）。 */
  hotY: number
  /** RGBA 像素，行优先。 */
  rgba: Uint8Array
}

/** 把光标位置夹进画面范围。 */
export function clampCursorPosition(
  state: RemoteCursorState,
  width: number,
  height: number,
): RemoteCursorState {
  if (width <= 0 || height <= 0) {
    return state
  }
  return {
    ...state,
    x: Math.max(0, Math.min(width - 1, Math.floor(state.x))),
    y: Math.max(0, Math.min(height - 1, Math.floor(state.y))),
  }
}

/**
 * 本地预测位置与远端校正的合并。
 *
 * **偏差小**：就地校正（远端位置更准）。
 * **偏差大**：保持本地预测 —— 远端位置可能是刚被别的程序挪过的，
 *   或者本地收到一个远端还没追上的旧位置；硬跳会让光标抽搐。
 */
export function reconcileCursor(
  local: { x: number; y: number },
  remote: { x: number; y: number },
  maxDrift: number,
): { x: number; y: number; snapped: boolean } {
  const drift = Math.max(Math.abs(remote.x - local.x), Math.abs(remote.y - local.y))
  if (drift <= maxDrift) {
    return { x: remote.x, y: remote.y, snapped: true }
  }
  return { x: local.x, y: local.y, snapped: false }
}

/** 光标形状缓存（按编号）。 */
export class CursorShapeCache {
  private readonly shapes = new Map<number, RemoteCursorShape>()

  /** 取形状（没有返回 `null`）。 */
  get(shapeId: number): RemoteCursorShape | null {
    return this.shapes.get(shapeId) ?? null
  }

  /** 存形状。 */
  put(shape: RemoteCursorShape): void {
    this.shapes.set(shape.shapeId, shape)
  }

  /** 清空（换会话时调）。 */
  clear(): void {
    this.shapes.clear()
  }
}

/**
 * 把 RGBA 像素画成 PNG 的 data URL（给 CSS `cursor` 用）。
 *
 * **手写 PNG 编码**：不引第三方依赖（仓库约定），而且只需要
 * 8 位 RGBA 非隔行 —— 几十行就够。
 */
export function shapeDataUrl(shape: RemoteCursorShape): string {
  return `data:image/png;base64,${encodePng(shape.width, shape.height, shape.rgba)}`
}
```

再加 PNG 编码（签名 + IHDR + IDAT（zlib stored 块）+ IEND，CRC32 与 Adler-32 自算）：

```ts
/** CRC32 表（PNG 用）。 */
const crcTable = (() => {
  const table = new Uint32Array(256)
  for (let n = 0; n < 256; n += 1) {
    let c = n
    for (let k = 0; k < 8; k += 1) {
      c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1
    }
    table[n] = c >>> 0
  }
  return table
})()

/** CRC32。 */
function crc32(bytes: Uint8Array): number {
  let c = 0xffffffff
  for (const byte of bytes) {
    c = crcTable[(c ^ byte) & 0xff]! ^ (c >>> 8)
  }
  return (c ^ 0xffffffff) >>> 0
}

/** 大端写入 u32。 */
function pushU32(out: number[], value: number): void {
  out.push((value >>> 24) & 0xff, (value >>> 16) & 0xff, (value >>> 8) & 0xff, value & 0xff)
}

/** Adler-32（zlib 用）。 */
function adler32(bytes: Uint8Array): number {
  let a = 1
  let b = 0
  for (const byte of bytes) {
    a = (a + byte) % 65521
    b = (b + a) % 65521
  }
  return ((b << 16) | a) >>> 0
}

/** 拼一个 PNG 块（长度 + 类型 + 数据 + CRC）。 */
function pngChunk(type: string, data: Uint8Array): number[] {
  const out: number[] = []
  pushU32(out, data.length)
  const typeBytes = [...type].map((c) => c.charCodeAt(0))
  out.push(...typeBytes)
  out.push(...data)
  const crcInput = new Uint8Array(typeBytes.length + data.length)
  crcInput.set(typeBytes, 0)
  crcInput.set(data, typeBytes.length)
  pushU32(out, crc32(crcInput))
  return out
}

/** 编码 8 位 RGBA 的 PNG（无隔行）。 */
function encodePng(width: number, height: number, rgba: Uint8Array): string {
  // 每行前面加一个过滤器字节（0 = None）。
  const raw = new Uint8Array(height * (width * 4 + 1))
  for (let y = 0; y < height; y += 1) {
    const rowStart = y * (width * 4 + 1)
    raw[rowStart] = 0
    raw.set(rgba.subarray(y * width * 4, (y + 1) * width * 4), rowStart + 1)
  }
  // zlib：用 stored（不压缩）块，够用且不用引 zlib 库。
  const zlib: number[] = [0x78, 0x01]
  const maxBlock = 65535
  for (let offset = 0; offset < raw.length; offset += maxBlock) {
    const block = raw.subarray(offset, Math.min(offset + maxBlock, raw.length))
    const last = offset + maxBlock >= raw.length ? 1 : 0
    zlib.push(last, block.length & 0xff, (block.length >>> 8) & 0xff)
    zlib.push(~block.length & 0xff, (~block.length >>> 8) & 0xff)
    zlib.push(...block)
  }
  pushU32(zlib, adler32(raw))

  const ihdr = new Uint8Array(13)
  ihdr[0] = (width >>> 24) & 0xff
  ihdr[1] = (width >>> 16) & 0xff
  ihdr[2] = (width >>> 8) & 0xff
  ihdr[3] = width & 0xff
  ihdr[4] = (height >>> 24) & 0xff
  ihdr[5] = (height >>> 16) & 0xff
  ihdr[6] = (height >>> 8) & 0xff
  ihdr[7] = height & 0xff
  ihdr[8] = 8 // 位深
  ihdr[9] = 6 // 颜色类型 6 = RGBA
  ihdr[10] = 0
  ihdr[11] = 0
  ihdr[12] = 0

  const bytes: number[] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
  bytes.push(...pngChunk('IHDR', ihdr))
  bytes.push(...pngChunk('IDAT', new Uint8Array(zlib)))
  bytes.push(...pngChunk('IEND', new Uint8Array(0)))

  return bytesToBase64(new Uint8Array(bytes))
}

/** 字节数组转 base64（手写，避免环境差异）。 */
function bytesToBase64(bytes: Uint8Array): string {
  const chars = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/'
  let out = ''
  for (let i = 0; i < bytes.length; i += 3) {
    const b0 = bytes[i]!
    const b1 = bytes[i + 1] ?? 0
    const b2 = bytes[i + 2] ?? 0
    const triple = (b0 << 16) | (b1 << 8) | b2
    out += chars[(triple >>> 18) & 0x63]
    out += chars[(triple >>> 12) & 0x63]
    out += i + 1 < bytes.length ? chars[(triple >>> 6) & 0x63] : '='
    out += i + 2 < bytes.length ? chars[triple & 0x63] : '='
  }
  return out
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `pnpm --filter @meshlink/ui test -- src/api/__tests__/cursor.spec.ts`
Expected: PASS。

- [ ] **Step 5: 实现类型、桥接与 store**

`packages/ui/src/api/types.ts` 增：

```ts
/** 远端光标状态。 */
export interface RemoteCursorState {
  x: number
  y: number
  shapeId: number
  visible: boolean
}

/** 远端光标形状。 */
export interface RemoteCursorShape {
  shapeId: number
  width: number
  height: number
  hotX: number
  hotY: number
  rgba: Uint8Array
}
```

`packages/ui/src/bridge.ts` 增三个**可选**回调（老 App 不实现也能跑）：

```ts
  /**
   * 远端光标状态（被控端 → 主控端）。
   *
   * **没有实现 = 对端不支持光标独立通道**，界面继续用画面里的光标。
   */
  onRemoteCursor?(cb: (state: RemoteCursorState) => void): Promise<Unlisten>
  /** 远端光标形状（形状变了才发）。 */
  onRemoteCursorShape?(cb: (shape: RemoteCursorShape) => void): Promise<Unlisten>
  /** 往返延迟（毫秒）。 */
  onRemoteLatency?(cb: (rttMs: number) => void): Promise<Unlisten>
```

`packages/ui/src/stores/remote.ts` 增：

```ts
  /** 远端光标状态（`null` = 没收到，对端用的是「光标烤进画面」）。 */
  const cursorState = ref<RemoteCursorState | null>(null)
  /** 远端光标形状缓存。 */
  const cursorShapes = new CursorShapeCache()
  /** 往返延迟（毫秒；0 = 没测到）。 */
  const latencyMs = ref(0)
  /** 取消光标状态订阅。 */
  let unlistenCursor: (() => void) | null = null
  /** 取消光标形状订阅。 */
  let unlistenCursorShape: (() => void) | null = null
  /** 取消延迟订阅。 */
  let unlistenLatency: (() => void) | null = null
```

在 `open()` 里订阅（放在既有的 `onRemotePrivacy` 之后）：

```ts
    // 光标独立通道：没收到就说明对端把光标烤在画面里。
    unlistenCursor = (await bridge.onRemoteCursor?.((state) => {
      cursorState.value = state
    })) ?? null
    unlistenCursorShape = (await bridge.onRemoteCursorShape?.((shape) => {
      cursorShapes.put(shape)
    })) ?? null
    unlistenLatency = (await bridge.onRemoteLatency?.((rttMs) => {
      latencyMs.value = rttMs
    })) ?? null
```

在 `close()` 里退订并清空：

```ts
    unlistenCursor?.()
    unlistenCursor = null
    unlistenCursorShape?.()
    unlistenCursorShape = null
    unlistenLatency?.()
    unlistenLatency = null
    cursorState.value = null
    cursorShapes.clear()
    latencyMs.value = 0
```

**注意**：`cursorShapes` 是普通对象（缓存，不是渲染数据）。模板要用形状 → 另存一份响应式的「当前形状」。见 Step 6。

- [ ] **Step 6: 实现光标叠加层组件**

创建 `packages/ui/src/components/RemoteCursor.vue`：

```vue
<script setup lang="ts">
/**
 * 远端光标的叠加层。
 *
 * **不参与解码** —— 只在画面上画一个光标。
 * 位置优先用主控端的本地鼠标位置（不等网络），远端状态只做微调校正。
 */
import { computed } from 'vue'

import type { RemoteCursorState } from '../api/types'

const props = defineProps<{
  /** 远端光标状态（`null` = 对端用的是「光标烤进画面」，不画叠加层）。 */
  state: RemoteCursorState | null
  /** 画面内的本地预测位置（被控端屏幕坐标）。 */
  local: { x: number; y: number } | null
  /** 画面宽（被控端屏幕像素）。 */
  videoWidth: number
  /** 画面高（被控端屏幕像素）。 */
  videoHeight: number
}>()

/**
 * 画在哪（被控端屏幕坐标 → 画面内的百分比）。
 *
 * **优先用远端状态**：它已经被校正过；没有远端状态才用本地预测。
 */
const position = computed(() => {
  if (props.videoWidth <= 0 || props.videoHeight <= 0) {
    return null
  }
  const source = props.state?.visible ? props.state : props.local
  if (!source) {
    return null
  }
  return {
    left: `${(source.x / props.videoWidth) * 100}%`,
    top: `${(source.y / props.videoHeight) * 100}%`,
  }
})
</script>

<template>
  <div v-if="position" class="ml-cursor" :style="position" aria-hidden="true" />
</template>

<style scoped>
.ml-cursor {
  position: absolute;
  width: 0;
  height: 0;
  pointer-events: none;
}
</style>
```

**注意**：形状不在这里画 —— 叠加层只负责**位置**（一个点）。远端形状一比一还原走 CSS `cursor: url(...) hotx hoty`（Step 7）。

- [ ] **Step 7: 把叠加层接进 RemoteVideo.vue**

在 `RemoteVideo.vue` 里：

1. 新增 prop：

```ts
  /** 远端光标状态（`null` = 对端用「光标烤进画面」）。 */
  cursorState?: RemoteCursorState | null
  /** 本地预测位置（被控端屏幕坐标）。 */
  cursorLocal?: { x: number; y: number } | null
  /** 画面宽（被控端屏幕像素）。 */
  videoWidth?: number
  /** 画面高（被控端屏幕像素）。 */
  videoHeight?: number
```

2. 模板里在 `<canvas>` 之后加叠加层：

```vue
    <canvas ref="canvas" class="ml-video__canvas" />
    <div ref="overlay" class="ml-video__overlay">
      <RemoteCursor
        :state="cursorState"
        :local="cursorLocal"
        :video-width="videoWidth"
        :video-height="videoHeight"
      />
    </div>
```

3. 样式：

```css
/* 光标叠加层：盖在画面上，不吃指针事件。 */
.ml-video__overlay {
  position: absolute;
  pointer-events: none;
}
```

**关键**：叠加层的尺寸必须与 canvas 的**实际绘制矩形**一致（canvas 是 `max-width: 100%; max-height: 100%` 的 letterbox 显示，用 `inset: 0` 覆盖容器会偏）。用 JS 对齐：

```ts
/** 叠加层元素。 */
const overlay = ref<HTMLElement | null>(null)

/** 把叠加层对齐到 canvas 的绘制矩形。 */
function syncOverlay(): void {
  const element = overlay.value
  const canvasElement = canvas.value
  const parent = element?.parentElement
  if (!element || !canvasElement || !parent) {
    return
  }
  const canvasRect = canvasElement.getBoundingClientRect()
  const parentRect = parent.getBoundingClientRect()
  element.style.left = `${canvasRect.left - parentRect.left}px`
  element.style.top = `${canvasRect.top - parentRect.top}px`
  element.style.width = `${canvasRect.width}px`
  element.style.height = `${canvasRect.height}px`
}
```

在 `drawFrame()` 里（画布尺寸变化后）、`reset()` 里、以及**窗口尺寸变化时**调 `syncOverlay()`。每帧调 `getBoundingClientRect` 有性能开销 → **用 `ResizeObserver` 监听 `.ml-video` 容器**，在回调里同步。

4. 远端形状一比一还原（CSS cursor）：

在 `RemoteVideo.vue` 里加一个计算属性，把远端形状转成 CSS cursor：

```ts
/**
 * 远端光标形状的 CSS cursor。
 *
 * **本地预测时用远端的形状** —— 一比一还原（手型 / 文本选择 / 转圈）。
 * 没有远端形状时用系统箭头。
 */
const remoteCursorStyle = computed(() => {
  const shape = props.cursorShape
  if (!shape || shape.width <= 0 || shape.height <= 0) {
    return {}
  }
  return {
    cursor: `url(${shapeDataUrl(shape)}) ${shape.hotX} ${shape.hotY}, default`,
  }
})
```

把它绑到承载画布的容器上（`style` 属性）。

**注意**：`shapeDataUrl` 从 `../api/cursor` import。**每次计算都会重新编码 PNG** —— 要缓存（用 `computed` + `props.cursorShape` 的引用，Vue 的 computed 只在依赖变化时重算，够了）。

- [ ] **Step 8: 跑前端质量门**

Run: `pnpm --filter @meshlink/ui typecheck && pnpm --filter @meshlink/ui test`
Expected: 类型检查通过，测试全绿（既有 295 + 新增 4）。

- [ ] **Step 9: 提交**

```bash
git add packages/ui/src/api/cursor.ts packages/ui/src/api/__tests__/cursor.spec.ts packages/ui/src/components/RemoteCursor.vue packages/ui/src/components/RemoteVideo.vue packages/ui/src/stores/remote.ts packages/ui/src/bridge.ts packages/ui/src/api/types.ts
git commit -m "feat(ui): 串流光标叠加层 —— 本地预测绘制 + 远端校正"
```

---

## Task A6：三端桥接实现与延迟测量接线

**Files:**
- Modify: `apps/desktop/src/bridge.ts`
- Modify: `apps/web/src/bridge.ts`
- Modify: `apps/android/src/bridge.ts`
- Modify: `packages/ui/src/pages/RemoteDesktopPage.vue`
- Modify: `packages/ui/src/stores/remote.ts`
- Modify: `packages/ui/src/bridge.ts`
- Modify: `crates/meshlink-daemon/src/desktop/viewer.rs`

**Interfaces:**
- Consumes: Task A5 的桥接接口（`onRemoteCursor` / `onRemoteCursorShape` / `onRemoteLatency`）
- Produces:
  - `bridge.ts` 新增 `remoteDesktopPing?(sessionId: string): Promise<void>`
  - 主控端每 2 秒发一次 Ping；守护进程算 RTT 后通过事件推给界面

**RTT 在守护进程侧算**：前端只能测到「事件到达」的时刻，中间还隔着 Tauri IPC 与本地 API 的调度，误差大。守护进程记下收到 Ping 的时刻，收到 Pong 时算差值，**这才是真正的 RTT**。

- [ ] **Step 1: 守护进程记录 Ping 时刻并算 RTT**

在 `crates/meshlink-daemon/src/desktop/viewer.rs` 的 `ViewerSession` 里加：

```rust
/// 收到 Ping 的时刻（按序号记）—— 收到 Pong 时算 RTT。
///
/// **RTT 必须在守护进程这边算**：主控端测到的是「事件到达界面」的时刻，
/// 中间隔着 Tauri IPC 与本地 API 的调度，误差大得多。
ping_sent_at: std::sync::Mutex<std::collections::HashMap<u64, std::time::Instant>>,
```

在 `insert()` 里初始化为空表。

主控端守护进程收帧时（`FrameType::Ping`）记下时刻：

```rust
FrameType::Ping => {
    // **能力位门控**：对端没声明延迟探测就别理。
    let peer_caps = sessions.peer_caps(session_id);
    if peer_caps & caps::LATENCY_PROBE != 0 {
        if let Ok(seq) = meshlink_core::desktop::frame::ping::decode(&frame.payload) {
            if let Ok(mut table) = sessions.ping_sent_at(session_id) {
                table.insert(seq, std::time::Instant::now());
                // 只留最近 16 个（防内存增长）。
                if table.len() > 16 {
                    let oldest = table.keys().min().copied();
                    if let Some(key) = oldest {
                        table.remove(&key);
                    }
                }
            }
        }
    }
}
```

被控端守护进程侧：被控端**不主动发 Ping**，主控端发过去时守护进程要**转发给被控端**。

在主控端守护进程把 `Ping` 发给被控端的地方（与 `KeyframeReq` / `SetDisplay` 同一条路）加：

```rust
FrameType::Ping => {
    // **能力位门控**：对端没声明延迟探测就别发。
    if self.peer_caps(id) & meshlink_core::desktop::frame::caps::LATENCY_PROBE == 0 {
        return Err(Error::Other("对方不支持延迟探测".to_string()));
    }
    let payload = meshlink_core::desktop::frame::ping::encode(seq);
    // 记下发出时刻（收到 Pong 时算 RTT）。
    ...
}
```

被控端守护进程收到 `Pong` 时，算 RTT 并通过事件推给主控端界面：

```rust
FrameType::Pong => {
    let peer_caps = sessions.peer_caps(session_id);
    if peer_caps & caps::LATENCY_PROBE != 0 {
        if let Ok((seq, _)) = meshlink_core::desktop::frame::pong::decode(&frame.payload) {
            // 查出发出的时刻，算 RTT。
            if let Some(sent_at) = table.get(&seq) {
                let rtt_ms = sent_at.elapsed().as_secs_f32() * 1000.0;
                // 推事件给界面。
                sessions.publish_latency(session_id, rtt_ms);
            }
        }
    }
}
```

**具体怎么推事件以代码为准** —— 照同文件里既有的隐私状态 / 显示参数回报的事件发布写法。

- [ ] **Step 2: 桌面端桥接实现**

在 `apps/desktop/src/bridge.ts` 里实现 `onRemoteCursor` / `onRemoteCursorShape` / `onRemoteLatency`。

**实现方式照同文件里既有的 `onRemotePrivacy` / `onRemoteState`**（Tauri `listen` 事件）—— 不要另起炉灶。事件名建议 `remote-cursor`、`remote-cursor-shape`、`remote-latency`。

同时实现 `remoteDesktopPing`（调既有的桌面端命令通道）。

- [ ] **Step 3: Web 端桥接实现**

在 `apps/web/src/bridge.ts` 里实现同样三个回调（从 `GET /api/events` 的事件流里取，照既有的隐私状态实现）。

**Web 端的能力位要加上新位**：

```ts
// Web 端支持的能力位。
const WEB_VIEWER_CAPS = 0x01 | 0x02 | 0x04 | 0x08 | 0x10 | 0x20
```

（0x10 = `CURSOR_CHANNEL`，0x20 = `LATENCY_PROBE`。）

- [ ] **Step 4: 安卓端桥接实现**

在 `apps/android/src/bridge.ts` 里实现同样三个回调（照既有的事件转发写法）。

- [ ] **Step 5: 主控端发 Ping**

在 `packages/ui/src/stores/remote.ts` 加：

```ts
  /** 发起一次延迟探测。 */
  async function ping(): Promise<void> {
    const session = current.value
    if (!session || !bridge.remoteDesktopPing) {
      return
    }
    try {
      await bridge.remoteDesktopPing(session.session_id)
    } catch {
      // 忽略（对端不支持延迟探测）。
    }
  }
```

并把它加进 return 的对象里。

在 `packages/ui/src/pages/RemoteDesktopPage.vue` 里加 Ping 循环：

```ts
/** 延迟探测的定时器。 */
let pingTimer: ReturnType<typeof setInterval> | null = null
/** 延迟探测的间隔（毫秒）。 */
const PING_INTERVAL_MS = 2000

/** 每隔一会儿探一次延迟。 */
function startPingLoop(): void {
  stopPingLoop()
  pingTimer = setInterval(() => {
    void remote.ping()
  }, PING_INTERVAL_MS)
}

/** 停掉延迟探测。 */
function stopPingLoop(): void {
  if (pingTimer !== null) {
    clearInterval(pingTimer)
    pingTimer = null
  }
}
```

在 `openSession()` 里 `startPingLoop()`，在 `onBeforeUnmount` 与 `detachInputs()` 里 `stopPingLoop()`。

- [ ] **Step 6: 界面显示延迟**

在 `RemoteDesktopPage.vue` 的质量诊断浮层里加一项：

```vue
        <span v-if="remote.latencyMs > 0" class="ml-remote__quality-item">
          延迟 {{ remote.latencyMs.toFixed(0) }} ms
        </span>
```

- [ ] **Step 7: 跑全部前端质量门**

Run: `pnpm --filter @meshlink/ui typecheck && pnpm --filter @meshlink/web typecheck && pnpm test`
Expected: 全绿。

- [ ] **Step 8: 跑根 workspace 质量门**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 零告警，全绿。

- [ ] **Step 9: 提交**

```bash
git add apps/desktop/src/bridge.ts apps/web/src/bridge.ts apps/android/src/bridge.ts packages/ui/src/pages/RemoteDesktopPage.vue packages/ui/src/stores/remote.ts packages/ui/src/bridge.ts crates/meshlink-daemon/src/desktop/viewer.rs
git commit -m "feat(ui): 三端桥接光标与延迟事件，守护进程测往返延迟"
```

---

## Task A7：管线低延迟调整与编码器原地改尺寸

**Files:**
- Modify: `apps/desktop/src-tauri/src/desktop_host/host.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_host/encoder.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_host/encoder/mf.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_host/mod.rs`
- Test: 同文件内的测试模块

**Interfaces:**
- Consumes: 现有 `Encoder` trait
- Produces:
  - `Encoder` trait 新增 `fn try_resize(&mut self, width: u32, height: u32, fps: u32) -> bool`（默认返回 `false`）
  - `MfEncoder::try_resize` 实现（原地重协商媒体类型）
  - `OpenH264Encoder::try_resize` 实现（原地重配）
  - `OpenH264Encoder::size() -> (u32, u32)`

- [ ] **Step 1: 写失败的测试**

在 `apps/desktop/src-tauri/src/desktop_host/encoder.rs` 的测试模块里加：

```rust
#[test]
fn 编码器默认不支持原地改尺寸() {
    let mut encoder = FakeResizableEncoder::default();
    assert!(!encoder.try_resize(1280, 720, 30));
}

#[test]
fn 软编能原地改尺寸() {
    let mut encoder = OpenH264Encoder::new().expect("建软编");
    assert!(encoder.try_resize(1280, 720, 30), "软编应该能原地改尺寸");
    assert_eq!(encoder.size(), (1280, 720));
}
```

需要加一个 `FakeResizableEncoder`（用 trait 的默认实现）：

```rust
/// 只会用默认实现的假编码器。
#[derive(Default)]
struct FakeResizableEncoder;

impl Encoder for FakeResizableEncoder {
    fn encode(
        &mut self,
        _frame: &YuvFrame<'_>,
        _pts_us: u64,
        _force_key: bool,
    ) -> Result<Option<EncodedFrame>> {
        Ok(None)
    }

    fn set_bitrate_bps(&mut self, _bps: u32) {}

    fn name(&self) -> &str {
        "fake"
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd apps/desktop/src-tauri && cargo test 编码器 -- --nocapture`
Expected: 编译失败 —— `try_resize` / `size` 不存在。

- [ ] **Step 3: trait 与软编实现**

在 `apps/desktop/src-tauri/src/desktop_host/mod.rs` 的 `Encoder` trait 里加：

```rust
    /// **原地改尺寸**（不重建编码器）。
    ///
    /// 返回 `true` = 改成功（**画面不黑屏**）；
    /// 返回 `false` = 改不了，调用方要重建整个编码器。
    ///
    /// **默认实现返回 `false`** —— 不支持的编码器走重建路径。
    fn try_resize(&mut self, _width: u32, _height: u32, _fps: u32) -> bool {
        false
    }
```

在 `encoder.rs` 的 `OpenH264Encoder` 里：

```rust
    /// 当前配置的宽高。
    pub fn size(&self) -> (u32, u32) {
        self.configured_size.unwrap_or((0, 0))
    }

    /// 原地改尺寸：重建内部编码器但**不换掉外层对象**。
    ///
    /// 对调用方来说编码器对象没变，**会话不用重建、画面不中断那么久**。
    fn try_resize(&mut self, width: u32, height: u32, _fps: u32) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        let bps = self.bitrate_bps;
        let usage = self.usage;
        match build_inner_with(bps, usage) {
            Ok(inner) => {
                self.inner = inner;
                self.configured_size = Some((width, height));
                self.last_key_ms = None;
                true
            }
            Err(_) => false,
        }
    }
```

**注意**：OpenH264 的 `EncoderConfig` 里 `max_frame_rate` 是固定的 30 —— 帧率变化仍走重建路径（帧率变更是低频操作）。

- [ ] **Step 4: MFT 原地改尺寸**

在 `mf.rs` 里实现：

```rust
    /// 原地改尺寸：重新协商输入 / 输出类型，**不销毁 MFT 实例**。
    ///
    /// 厂商 MFT 对「运行中改尺寸」的支持不一致 —— 失败就返回 `false`，
    /// 调用方回落到重建路径。
    pub fn try_resize(&mut self, width: u32, height: u32, fps: u32) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        // **先重协商输出类型再输入类型**（与建编码器时的顺序一致）。
        let Ok(out_media) = build_media_type(width, height, fps, true) else {
            return false;
        };
        if self.transform.SetOutputType(0, &out_media, 0).is_err() {
            return false;
        }
        let Ok(in_media) = build_media_type(width, height, fps, false) else {
            return false;
        };
        if self.transform.SetInputType(0, &in_media, 0).is_err() {
            return false;
        }
        // 尺寸变了 → 下一帧要关键帧（参数集变了）。
        self.width = width;
        self.height = height;
        self.fps = fps;
        true
    }
```

**注意**：`MfEncoder` 的字段名（`transform` / `width` / `height` / `fps`）**以代码为准**。

- [ ] **Step 5: host.rs 用上 try_resize**

在 `host.rs` 处理 `SetDisplay` 的地方（当前是 `if old_size != (want_w, want_h) || old_fps != want_fps { ... rebuild_encoder ... }`）改成：

```rust
// **优先原地改尺寸**：不用重建编码器 → 画面不黑屏。
let mut resized_in_place = false;
if old_size != (want_w, want_h) || old_fps != want_fps {
    let mut guard = encoder.lock().await;
    if guard.try_resize(want_w, want_h, want_fps) {
        tracing::info!("编码器原地改了尺寸到 {want_w}x{want_h}");
        resized_in_place = true;
    }
}

// 原地改不了 → 重建（老路径）。
if !resized_in_place {
    // ... 原来的 rebuild_encoder 逻辑原样保留 ...
}
```

**注意**：原地改尺寸后，`wants_nv12` 不变（NV12 / I420 与尺寸无关），但 `nv12` 分支里的 `effective_fps` 逻辑要跟着新尺寸重算。

- [ ] **Step 6: 队列与空闲刷新调整**

在 `host.rs`：

```rust
/// 编码队列深度。
///
/// **小一点更好**：编码跟不上时丢旧帧，不累积延迟。
const ENCODE_QUEUE: usize = 2;
```

`IDLE_REFRESH` 改成：

```rust
/// 静止画面多久重编一帧。
///
/// **静止时编码一帧一模一样的画面没有意义**，还占 CPU。
/// 关键帧请求走 `force_key` / `force_frame` 那条路，不受它限制。
const IDLE_REFRESH: Duration = Duration::from_secs(2);
```

- [ ] **Step 7: 跑质量门**

Run: `cd apps/desktop/src-tauri && cargo fmt --all && cargo clippy --all-targets -- -D warnings && cargo test`
Expected: 零告警，全绿。

- [ ] **Step 8: 提交**

```bash
git add apps/desktop/src-tauri/src/desktop_host/host.rs apps/desktop/src-tauri/src/desktop_host/encoder.rs apps/desktop/src-tauri/src/desktop_host/encoder/mf.rs apps/desktop/src-tauri/src/desktop_host/mod.rs
git commit -m "perf(desktop): 编码器原地改尺寸 + 压低管线延迟"
```

---

## Task A8：真机闭环验证

**Files:**
- 无代码改动（除非发现问题）

**Interfaces:**
- Consumes: Task A1–A7 的全部产出
- Produces: 真机验收证据

- [ ] **Step 1: 构建**

Run: `cargo build --release -p meshlink-daemon` 与 `cd apps/desktop/src-tauri && cargo build --release`
Expected: 成功。

- [ ] **Step 2: 双节点闭环**

按既有流程起第二个节点（账号密码走环境变量 `MESHLINK_PASSWORD`，**不得写入仓库或文档**）：

```powershell
$env:MESHLINK_PASSWORD = '<密码>'
target\release\meshlinkd.exe login --data-dir target\verify\node-b --username alice --device-name MESH-VERIFY
target\release\meshlinkd.exe run --data-dir target\verify\node-b --no-tun --api-port 47842 --firewall off --web --web-addr 127.0.0.1:47841 --web-root apps\web\dist
```

- [ ] **Step 3: 光标跟手实测**

在主控端连上被控端，**快速移动鼠标**，观察：

- 光标是否**立刻跟着走**（不等画面刷新）
- 画面本身是否还流畅（视频帧率不因光标移动而下降）

**记录**：移动鼠标时主控端显示的 fps 数值。

- [ ] **Step 4: 光标形状实测**

在远端把鼠标**变成手型**（悬停在超链接上）或**变成文本选择**（在文本框上），看主控端是否一比一还原。

- [ ] **Step 5: 老对端兼容实测（关键）**

用**旧版被控端**（安装版 `C:\Program Files\meshlink\meshlink-desktop.exe`）当被控端，新主控端连上去：

- 光标应仍然**烤在画面里**（老行为）
- **不能断会话**（这是能力位门控的核心验证）

- [ ] **Step 6: 延迟测量实测**

在主控端看延迟读数，与 `ping` 命令量的 RTT 对比，误差应 < 20ms。

- [ ] **Step 7: 清理**

- 测试设备从账号移除
- 停掉第二节点与开发版桌面端
- 恢复安装版桌面端

---

## 验收标准对照

| 设计文档 §9 条目 | 对应任务 |
| --- | --- |
| 1. 视频帧不含光标 | A1、A3 |
| 2. 光标移动不升帧率 | A3、A4、A8 |
| 3. 光标位置误差 ≤ 2px | A5、A8 |
| 4. 光标形状一比一还原 | A3、A5、A8 |
| 5. 老对端行为不变 | A2、A8 |
| 6. 逐帧类型门控 | A2 |
| 7. `caps::ALL` 不变 | A1、A2 |
| 8. MFT 原地改尺寸 | A7 |
| 9. RTT 误差 < 20ms | A6、A8 |
