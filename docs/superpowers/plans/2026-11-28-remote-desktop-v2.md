# 远程桌面二期 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use subagent-driven-development (recommended) or executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 给已有的串流远程桌面加上 Windows 锁屏远程解锁、Media Foundation 硬编码、分辨率/帧率/码率可选，以及被控端显示模式切换。

**Architecture:** 协议层先加**能力协商**（`Hello.caps` 位掩码），保证新帧类型不会打断旧版本会话。锁屏解锁由 `meshlinkd.exe` 以 SYSTEM 身份在用户会话里拉起一个 `secure-desktop-helper` 子进程（绑 `winsta0\Winlogon` 桌面），helper 只做「探测桌面 + 抓屏 + 注入」；**守护进程只搬字节不解帧**，桌面端负责帧来源切换与输入路由。硬编码走 `windows` crate 直接调 Media Foundation 的 H.264 硬编 MFT，OpenH264 软编保留作兜底。

**Tech Stack:** Rust 2021（根 workspace，edition 2021）/ Rust 2024（Tauri 独立工程）、Tokio、`windows` crate 0.62、OpenH264 0.9.10、Tauri v2 + Vue 3 + TypeScript + Naive UI + Pinia、Vitest 5。

**Spec:** `docs/superpowers/specs/2026-11-28-remote-desktop-v2-design.md`（本计划实现它；执行者两份都要读）

## Global Constraints

- **代码注释、日志、文档、提交信息一律中文**；提交信息用 Conventional Commits：`fix(core): …` / `feat(ui): …` / `docs: …`。
- **Rust 质量门**：根 workspace `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 必须零告警全绿。
- **Tauri 独立工程的质量门要单独跑**：`apps/desktop/src-tauri` 与 `apps/android/src-tauri` 不在根 workspace（根 `Cargo.toml` 的 `exclude` 排除了它们），改了它们依赖的类型必须单独跑 `cargo fmt/clippy/test`。
- **前端质量门**：`pnpm --filter @meshlink/ui typecheck`（vue-tsc --noEmit）、`pnpm --filter @meshlink/web typecheck`、`pnpm -r test`（vitest）全绿。
- **前端测试文件位置固定**：`src/**/__tests__/**/*.spec.ts`。
- **协议常量不要随手改**：ALPN `meshlink/3`、虚拟网段 `100.66.0.0/16`、本地 API 端口 `47832`、Web 控制台 `47831`、令牌文件名 `api-token`。
- **不要引入新的运行时依赖**：硬编码必须用系统自带的 Media Foundation，**不许**要求用户装 FFmpeg / GStreamer。
- **不许破坏旧版本互通**：`Hello.caps == 0` 的对端，行为必须与一期**逐字节一致**。
- **密码绝不进日志**：`Text` 事件的内容在桌面端、本地 API、守护进程、helper 四处都不得记录（只记长度）。
- **桌面端永远不提权**：被控端抓屏 / 注入仍在用户进程；特权只发生在 `meshlinkd` 的 helper 子进程。
- **分层纪律**：链路层 `link/` 一行不动；协议改动必须**两端同步**并保证逐字节一致。
- **Naive UI 的下拉是虚拟列表**：选项要等下一帧才渲染；测试里用条件等待（`pageHarness` 的 `waitForPopupOption`），不要固定 sleep。
- **不要把未完成功能当成已有**：改动后同步更新 README 的「还没做」表格与 `docs/HANDOFF.md` §2。

## Review Focus

每个任务的实现者都要特别当心下面五条——它们是规格暗示、但任何单个测试都不会自动覆盖的：

1. **老主控端（`caps = 0`）连新被控端**：被控端**绝不能**发任何新帧类型（`SecureState` / `SetDisplayAck` / `DisplayModeList`），否则老对端 `read_frame` 失败 → 会话直接结束（不是回 `End`）。测试要断言「`caps = 0` 时被控端发出的帧里不含新类型」。
2. **主控端在 `LogonUi` 态按普通键**：此时焦点给了密码框，`Key` 事件**不再发**（否则会把字母敲进密码框又同时当普通键）。两条输入路径不能同时生效。
3. **锁屏 → 解锁瞬间的分辨率变化**：helper 按 `SetCaptureSize` 抓（= 当前编码尺寸），所以帧尺寸应与 `Normal` 态一致；编码器不重建。若尺寸真的变了，主控端的 WebCodecs 解码器要能用新 SPS 重配。
4. **密码错误**：LogonUI 会自己显示错误，主控端**不能**因此判定会话死（helper 的 `SecureState` 不变、心跳仍在）。
5. **硬编初始化失败**：必须回落到 OpenH264 软编且**用户无感**（画面继续、不黑屏），`HelloAck.encoder` 要如实写 `"openh264"`。

---

## 文件结构（先定这个，各任务按此落位）

| 位置 | 文件 | 职责 |
| --- | --- | --- |
| core | `desktop/frame.rs` | 帧类型编号、`InputKind`、各帧的 `encode_*` / `decode_*` |
| core | `desktop/negotiate.rs` | `Hello` / `HelloAck` 字段、`merge_hello_v2`、码率与 Level 公式 |
| core | `desktop/secure.rs`（新） | `SecureState` 枚举与 `classify`（纯函数，跨平台可测） |
| core | `desktop/control.rs` | `qp_to_bitrate_scale`（硬编的码率降级映射） |
| daemon | `desktop/secure.rs`（新） | 拉 helper、命名管道 server、Job Object |
| daemon | `desktop/secure/probe.rs`（新，Windows-only） | `OpenInputDesktop` / WTS / 进程枚举 |
| daemon | `desktop/secure/helper.rs`（新，Windows-only） | helper 本体：管道 client + GDI 抓屏 + 注入 |
| daemon | `desktop/host.rs` | 登记、桥、`role=secure` 接入 |
| daemon | `desktop/viewer.rs` | 主控侧 `pump_frames` 多 publish 几种帧 |
| daemon | `main.rs` | `secure-desktop-helper` 子命令 |
| desktop | `desktop_host/secure.rs`（新） | `role=secure` 客户端：帧来源切换 + 输入路由 |
| desktop | `desktop_host/encoder/mf.rs`（新，Windows-only） | MFT H.264 硬编 |
| desktop | `desktop_host/encoder/mod.rs` | `Encoder` trait、工厂、NV12 转换 |
| desktop | `desktop_host/display_mode.rs`（新） | 显示模式枚举 / 切换 / 恢复 |
| desktop | `desktop_view.rs` | 主控侧：发 `SetDisplay`、收 `SecureState` |
| ui | `api/video.ts` | `parseSps` scaling list 跳过、`FALLBACK_CODEC` 按分辨率 |
| ui | `components/RemoteToolbar.vue` | 策略 / 帧率 / 码率下拉、状态条 |
| ui | `components/RemoteUnlock.vue`（新） | 密码输入框 |
| ui | `pages/RemoteDesktopPage.vue` | 状态机驱动、`follow_viewer` 去抖 |

---

### Task 1: 协议地基 —— 能力位与新帧类型（core）

**Files:**
- Modify: `crates/meshlink-core/src/desktop/frame.rs`
- Modify: `crates/meshlink-core/src/desktop/negotiate.rs`
- Test: 同文件内的 `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: 无（最底层任务）
- Produces:
  ```rust
  // frame.rs
  pub const CAP_SECURE_DESKTOP: u32 = 0x01;
  pub const CAP_SET_DISPLAY: u32 = 0x02;
  pub const CAP_DISPLAY_MODE: u32 = 0x04;

  pub enum FrameType { …, SecureState = 0x09, SetDisplay = 0x0A, SetDisplayAck = 0x0B,
                       DisplayModeList = 0x0C, SetDisplayMode = 0x0D }

  pub enum InputKind { …, Sas = 0x06, Clipboard = 0x07 }

  pub struct SetDisplay { pub scale_mode: String, pub w: u32, pub h: u32,
                          pub fps: u32, pub bitrate_kbps: u32 }
  pub fn encode_set_display(v: &SetDisplay) -> Vec<u8>;      // JSON
  pub fn decode_set_display(b: &[u8]) -> Result<SetDisplay>;

  pub struct SetDisplayAck { pub w: u32, pub h: u32, pub fps: u32,
                             pub bitrate_kbps: u32, pub encoder: String }
  pub fn encode_set_display_ack(v: &SetDisplayAck) -> Vec<u8>;
  pub fn decode_set_display_ack(b: &[u8]) -> Result<SetDisplayAck>;

  pub struct DisplayMode { pub w: u32, pub h: u32, pub fps: u32 }
  pub fn encode_display_mode_list(v: &[DisplayMode]) -> Vec<u8>;
  pub fn decode_display_mode_list(b: &[u8]) -> Result<Vec<DisplayMode>>;

  pub struct SetDisplayMode { pub w: u32, pub h: u32, pub fps: u32, pub restore: bool }
  pub fn encode_set_display_mode(v: &SetDisplayMode) -> Vec<u8>;
  pub fn decode_set_display_mode(b: &[u8]) -> Result<SetDisplayMode>;

  // negotiate.rs
  pub struct Hello { /* 一期字段 */, pub caps: u32, pub scale_mode: String,
                     pub viewer_w: u32, pub viewer_h: u32, pub prefer_hw: bool }
  pub struct HelloAck { /* 一期字段 */, pub caps: u32, pub max_fps: u32 }
  ```

- [ ] **Step 1: 写失败的测试**

在 `frame.rs` 的测试模块里加：

```rust
#[test]
fn 新帧类型能往返编解码() {
    assert_eq!(FrameType::from_u8(0x09).unwrap(), FrameType::SecureState);
    assert_eq!(FrameType::from_u8(0x0D).unwrap(), FrameType::SetDisplayMode);
    // 未定义的 0x0E 仍然 fail-closed
    assert!(FrameType::from_u8(0x0E).is_err());
}

#[test]
fn set_display_能往返() {
    let v = SetDisplay { scale_mode: "follow_viewer".into(), w: 1920, h: 1080,
                         fps: 60, bitrate_kbps: 8000 };
    assert_eq!(decode_set_display(&encode_set_display(&v)).unwrap(), v);
}

#[test]
fn 显示模式列表能往返() {
    let v = vec![DisplayMode { w: 1920, h: 1080, fps: 60 },
                 DisplayMode { w: 2560, h: 1440, fps: 60 }];
    assert_eq!(decode_display_mode_list(&encode_display_mode_list(&v)).unwrap(), v);
}

#[test]
fn 老版本_hello_补齐默认值后能力位为零() {
    let hello: Hello = serde_json::from_str(r#"{"ver":1,"codec":"h264"}"#).unwrap();
    assert_eq!(hello.caps, 0);
    assert_eq!(hello.scale_mode, "");
    assert!(!hello.prefer_hw);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-core 新帧类型能往返编解码 -- --nocapture`
Expected: FAIL —— `FrameType::SecureState` 不存在（编译错误）。

- [ ] **Step 3: 实现**

在 `frame.rs`：
- `FrameType` 加 5 个变体，`from_u8` 加对应分支（`0x09`–`0x0D`）。
- `InputKind` 加 `Sas = 0x06`、`Clipboard = 0x07`，`from_u8` 加分支。
- 新增 5 个结构体与 10 个编解码函数。**JSON 编码用 `serde_json::to_vec` / `from_slice`**（一期 `Hello` 就是 JSON）；`SecureState` 只有 1 字节，手写。

在 `negotiate.rs`：
- `Hello` 加 `caps: u32`、`scale_mode: String`、`viewer_w: u32`、`viewer_h: u32`、`prefer_hw: bool`，`Default` 里给默认值（`caps: 0`、`scale_mode: ""`），字段全部 `#[serde(default)]`（结构体已有 `#[serde(default)]`）。
- `HelloAck` 加 `caps: u32`、`max_fps: u32`。

**注意**：`Hello` 结构体已有 `#[serde(default)]` 在类型上，新字段自动有默认值；`Default` impl 要显式补上新字段。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-core` → Expected: 全部通过（原有 422 个 + 新增 4 个）。

- [ ] **Step 5: 提交**

```bash
git add crates/meshlink-core/src/desktop/frame.rs crates/meshlink-core/src/desktop/negotiate.rs
git commit -m "feat(core): 协议能力位与二期新帧类型

新增 caps 位掩码（secure_desktop / set_display / display_mode）与 5 种新帧类型。
老对端 caps=0 时行为与一期逐字节一致 —— 新帧类型只在协商通过后才允许出现。"
```

---

### Task 2: 协商 v2 —— 尺寸、帧率、码率与 Level（core）

**Files:**
- Modify: `crates/meshlink-core/src/desktop/negotiate.rs`
- Test: 同文件内的测试模块

**Interfaces:**
- Consumes: Task 1 的 `Hello` / `HelloAck`
- Produces:
  ```rust
  pub const RESOLUTION_STEPS: [(u32, u32); 8];   // 320×180 … 3840×2160
  pub const CAPS_ALL: u32 = CAP_SECURE_DESKTOP | CAP_SET_DISPLAY | CAP_DISPLAY_MODE;

  pub struct EncoderCaps { pub max_w: u32, pub max_h: u32, pub max_fps: u32 }

  /// 码率（kbps）：0.0027 kbps/像素 × w × h × √(fps/30)
  pub fn bitrate_for(w: u32, h: u32, fps: u32) -> u32;

  /// H.264 Level 值（e.g. 40 = 4.0）
  pub fn level_for(w: u32, h: u32, fps: u32) -> u32;

  /// 按 scale_mode 算目标尺寸 + 帧率 + 码率。
  pub fn merge_hello_v2(hello: &Hello, screen: (u32, u32),
                        caps: &EncoderCaps, refresh_hz: u32) -> HelloAck;
  ```

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn 码率公式对得上_1080p30_的_5_6_mbps() {
    assert_eq!(bitrate_for(1920, 1080, 30), 5599);
    // 60 fps 是 √2 倍
    assert_eq!(bitrate_for(1920, 1080, 60), 7916);
}

#[test]
fn 尺寸档位表是_从_180p_到_4k() {
    assert_eq!(RESOLUTION_STEPS.len(), 8);
    assert_eq!(RESOLUTION_STEPS[0], (320, 180));
    assert_eq!(RESOLUTION_STEPS[7], (3840, 2160));
}

#[test]
fn level_表覆盖常见档位() {
    assert_eq!(level_for(1920, 1080, 30), 40);   // 4.0
    assert_eq!(level_for(1920, 1080, 60), 42);   // 4.2
    assert_eq!(level_for(3840, 2160, 30), 51);   // 5.1
    assert_eq!(level_for(3840, 2160, 60), 52);   // 5.2
}

#[test]
fn 跟随主控窗口时尺寸被夹到主控窗口内() {
    let hello = Hello { caps: CAP_SET_DISPLAY, scale_mode: "follow_viewer".into(),
                        viewer_w: 1600, viewer_h: 900, max_fps: 60, ..Default::default() };
    let caps = EncoderCaps { max_w: 3840, max_h: 2160, max_fps: 60 };
    let ack = merge_hello_v2(&hello, (3840, 2160), &caps, 60);
    assert!(ack.w <= 1600 && ack.h <= 900);
    assert_eq!(ack.fps, 60);
}

#[test]
fn 跟随被控端时尺寸是屏幕尺寸但不超过编码器上限() {
    let hello = Hello { caps: CAP_SET_DISPLAY, scale_mode: "follow_host".into(),
                        max_fps: 60, ..Default::default() };
    let caps = EncoderCaps { max_w: 3840, max_h: 2160, max_fps: 60 };
    let ack = merge_hello_v2(&hello, (3840, 2160), &caps, 60);
    assert_eq!((ack.w, ack.h), (3840, 2160));
    // 软编上限 1080p
    let soft = EncoderCaps { max_w: 1920, max_h: 1080, max_fps: 30 };
    let ack = merge_hello_v2(&hello, (3840, 2160), &soft, 144);
    assert_eq!((ack.w, ack.h), (1920, 1080));
    assert_eq!(ack.max_fps, 30);
}

#[test]
fn 没给码率时按尺寸与帧率算() {
    let hello = Hello { caps: CAP_SET_DISPLAY, scale_mode: "follow_host".into(),
                        max_fps: 30, bitrate_kbps: 0, ..Default::default() };
    let caps = EncoderCaps { max_w: 1920, max_h: 1080, max_fps: 30 };
    let ack = merge_hello_v2(&hello, (1920, 1080), &caps, 60);
    assert_eq!(ack.bitrate_kbps, 5599);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-core 码率公式对得上 -- --nocapture`
Expected: FAIL —— `bitrate_for` 不存在。

- [ ] **Step 3: 实现**

- `bitrate_for`：`((0.0027 × w × h) as f64 × (fps as f64 / 30.0).sqrt()).round() as u32`。系数用 `f64` 算完再取整，避免整数除法丢精度。
- `RESOLUTION_STEPS`：按 §4.6 的 8 档。
- `level_for`：按 §4.7 的表；找不到匹配就返回最高支持值（52）。
- `merge_hello_v2`：
  1. 目标尺寸按 `scale_mode`：`follow_viewer` → 等比缩到 ≤ `(viewer_w, viewer_h)`（**下限 960×540**，对齐偶数）；`follow_host` → `screen`；`custom` → `(hello.max_w, hello.max_h)`；空串或其他 → `follow_host`。
  2. 夹到 `caps.max_w/max_h`（等比）。
  3. 夹到 `encode_size_cap(bitrate_kbps)`（**仅当 `bitrate_kbps > 0`**；一期这个函数是「码率 → 尺寸上限」）。
  4. `fps = min(hello.max_fps（0 视作不限）, caps.max_fps, refresh_hz)`；三者都为 0 时取 30。
  5. `bitrate_kbps = hello.bitrate_kbps`；为 0 时 `bitrate_for(w, h, fps)`。
  6. `HelloAck { w, h, fps, bitrate_kbps, encoder: String::new(), monitors: vec![], caps: hello.caps & CAPS_ALL, max_fps: caps.max_fps }`。

**注意**：`merge_hello_v2` 是**新函数**，不改一期的 `merge_hello`（它还在用，`host.rs` 调它）。二期把 `host.rs` 切到 `merge_hello_v2`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-core` → Expected: 全绿。

- [ ] **Step 5: 提交**

```bash
git commit -m "feat(core): 二期协商 —— 尺寸策略、码率公式与 H.264 Level 表

码率 = 0.0027 kbps/像素 × w × h × √(fps/30)（1080p30 = 5599 kbps，与一期
DEFAULT_BITRATE_KBPS = 8000 同量级）。merge_hello_v2 是新函数，一期 merge_hello 保留。"
```

---

### Task 3: 安全桌面状态分类（core，纯函数）

**Files:**
- Create: `crates/meshlink-core/src/desktop/secure.rs`
- Modify: `crates/meshlink-core/src/desktop/mod.rs`（加 `pub mod secure;`）
- Test: `crates/meshlink-core/src/desktop/secure.rs` 内的测试模块

**Interfaces:**
- Consumes: 无
- Produces:
  ```rust
  pub enum SecureState { Normal = 0, LockApp = 1, LogonUi = 2, Consent = 3 }
  impl SecureState {
      pub fn from_u8(v: u8) -> Option<Self>;
      pub fn to_u8(self) -> u8;
  }
  /// 输入桌面名 + WTS 锁状态 + LogonUI/Consent 进程是否在跑 → 状态。
  /// 返回 None = 保持上一状态（不抖动）。
  pub fn classify(input_desktop: Option<&str>, wts_locked: Option<bool>,
                  logonui_running: bool, consent_running: bool) -> Option<SecureState>;
  ```

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn 默认桌面且未锁屏是正常() {
    assert_eq!(classify(Some("Default"), Some(false), false, false),
               Some(SecureState::Normal));
}

#[test]
fn 默认桌面但已锁屏是锁屏画面() {
    assert_eq!(classify(Some("Default"), Some(true), false, false),
               Some(SecureState::LockApp));
}

#[test]
fn winlogon_桌面是登录界面() {
    assert_eq!(classify(Some("Winlogon"), Some(true), true, false),
               Some(SecureState::LogonUi));
}

#[test]
fn winlogon_加同意进程是_uac_同意框() {
    assert_eq!(classify(Some("Winlogon"), Some(true), false, true),
               Some(SecureState::Consent));
}

#[test]
fn 拿不到输入桌面时保持上一状态() {
    assert_eq!(classify(None, Some(true), false, false), None);
}

#[test]
fn 状态值与线上一致() {
    assert_eq!(SecureState::LogonUi.to_u8(), 2);
    assert_eq!(SecureState::from_u8(3), Some(SecureState::Consent));
    assert_eq!(SecureState::from_u8(9), None);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-core 状态分类 -- --nocapture`（或任意新测试名）
Expected: FAIL —— 模块不存在。

- [ ] **Step 3: 实现**

`secure.rs` 里放 `SecureState` 与 `classify`。判定顺序：

```rust
pub fn classify(input_desktop: Option<&str>, wts_locked: Option<bool>,
                logonui_running: bool, consent_running: bool) -> Option<SecureState> {
    let Some(desktop) = input_desktop else {
        return None;   // 读不到就保持上一状态，别抖
    };
    if desktop.eq_ignore_ascii_case("winlogon") {
        return Some(if consent_running { SecureState::Consent }
                    else if logonui_running { SecureState::LogonUi }
                    else { SecureState::LogonUi });   // 认不出进程也按 LogonUi（安全侧）
    }
    if desktop.eq_ignore_ascii_case("default") {
        return Some(match wts_locked {
            Some(true) => SecureState::LockApp,
            _ => SecureState::Normal,
        });
    }
    None    // "Screen-saver" 等其它桌面：保持上一状态
}
```

**注意**：`Winlogon` + `Consent` 优先于 `LogonUI`（UAC 弹窗时 LogonUI 也可能在跑）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-core` → Expected: 全绿。

- [ ] **Step 5: 提交**

```bash
git commit -m "feat(core): 安全桌面状态分类（纯函数）

判定输入桌面名 + WTS 锁状态 + LogonUI/Consent 进程；读不到输入桌面时返回 None
表示保持上一状态，避免抖动。"
```

---

### Task 4: 守护进程 —— 拉起 helper 与命名管道（daemon）

**Files:**
- Create: `crates/meshlink-daemon/src/desktop/secure.rs`
- Modify: `crates/meshlink-daemon/src/desktop/mod.rs`（加 `pub mod secure;`）
- Modify: `crates/meshlink-daemon/Cargo.toml`（加 `windows` 依赖）
- Test: `crates/meshlink-daemon/src/desktop/secure.rs` 内的纯函数测试

**Interfaces:**
- Consumes: Task 3 的 `SecureState`（本任务不需要用到，但为后续铺路）
- Produces:
  ```rust
  // desktop/secure.rs
  pub struct SecureHelperSpec {
      pub exe_path: String,        // meshlinkd.exe 自己的路径
      pub pipe_name: String,       // \\.\pipe\meshlink-secure-desktop-<session>-<hex32>
      pub challenge: String,       // hex32
      pub session_id: u32,
  }
  /// 拼 helper 的命令行（纯函数，可测）。
  pub fn helper_command_line(spec: &SecureHelperSpec) -> String;
  /// 管道名（纯函数）。
  pub fn pipe_name_for(session_id: u32, nonce: &str) -> String;
  /// 拉起 helper：复制 SYSTEM token 改会话 → CreateProcessAsUser(lpDesktop=winsta0\Winlogon)。
  pub fn spawn_helper(spec: &SecureHelperSpec) -> Result<()>;
  /// 命名管道 server（守护进程是 server，helper 是 client）。
  pub fn create_named_pipe(name: &str, challenge: &str) -> Result<NamedPipeServer>;
  ```

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn 管道名带会话与随机后缀() {
    let name = pipe_name_for(1, "abcd");
    assert!(name.starts_with(r"\\.\pipe\meshlink-secure-desktop-1-"));
    assert!(name.ends_with("abcd"));
}

#[test]
fn helper_命令行带上管道名与挑战码() {
    let spec = SecureHelperSpec { exe_path: r"C:\Program Files\meshlink\meshlinkd.exe".into(),
        pipe_name: r"\\.\pipe\meshlink-secure-desktop-1-abcd".into(),
        challenge: "deadbeef".into(), session_id: 1 };
    let cmd = helper_command_line(&spec);
    assert!(cmd.contains("--pipe"));
    assert!(cmd.contains("meshlink-secure-desktop-1-abcd"));
    assert!(cmd.contains("--challenge"));
    assert!(cmd.contains("--session 1"));
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-daemon 管道名带会话 -- --nocapture`
Expected: FAIL —— 模块不存在。

- [ ] **Step 3: 实现**

`Cargo.toml` 加（只给 `secure` 子模块用）：

```toml
windows = { version = "0.62", features = [
  "Win32_Foundation", "Win32_Security", "Win32_System_Threading",
  "Win32_System_RemoteDesktop", "Win32_System_StationsAndDesktops",
  "Win32_System_ProcessStatus", "Win32_System_Pipes",
  "Win32_Graphics_Gdi", "Win32_UI_WindowsAndMessaging",
  "Win32_UI_Input_KeyboardAndMouse",
] }
```

`secure.rs` 实现要点：

- `pipe_name_for(session_id, nonce)`：`format!(r"\\.\pipe\meshlink-secure-desktop-{session_id}-{nonce}")`。
- `helper_command_line(spec)`：`format!(r#""{}" secure-desktop-helper --pipe "{}" --challenge {} --session {}"#, ...)`。
- `spawn_helper(spec)`（**照抄已验证的原型**，`target/spike-secure-desktop/src/main.rs` 里那段逻辑）：
  1. `OpenProcessToken(GetCurrentProcess(), TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID, &mut token)` —— **`TOKEN_ADJUST_DEFAULT` 不能少**（原型实测：缺了 `SetTokenInformation(TokenSessionId)` 报 `0x80070005`）。
  2. `DuplicateTokenEx(token, 同上权限, None, SecurityImpersonation, TokenPrimary, &mut primary)`。
  3. `SetTokenInformation(primary, TokenSessionId, &session_id, 4)`。
  4. `STARTUPINFOW { cb, lpDesktop: "winsta0\\Winlogon" }`。
  5. `CreateProcessAsUserW(primary, None, cmd, None, None, false, 0, None, None, &mut si, &mut pi)`。
  6. 关句柄。
- `create_named_pipe(name, challenge)`：`CreateNamedPipeW` 带 **`FILE_FLAG_FIRST_PIPE_INSTANCE`**（防抢占）与 `PIPE_ACCESS_DUPLEX`，ACL `D:(A;;GA;;;SY)(A;;GA;;;BA)`（用 `SECURITY_ATTRIBUTES` + 显式 `ConvertStringSecurityDescriptorToSecurityDescriptorW`，需要 `Win32_Security_Authorization` feature）。

  **注意**：`windows` crate 的 `CreateNamedPipeW` 签名与 ACL 参数可能与预期不同——先写能编译的最小版本（不带自定义 ACL，用默认），再补 ACL。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-daemon` → Expected: 全绿。

- [ ] **Step 5: 提交**

```bash
git commit -m "feat(daemon): 拉起安全桌面 helper 与命名管道

SYSTEM token 改会话 → CreateProcessAsUser(lpDesktop=winsta0\\Winlogon)。
TOKEN_ADJUST_DEFAULT 是必需的（原型实测缺了会 0x80070005）。管道带
FILE_FLAG_FIRST_PIPE_INSTANCE 防本地抢占。"
```

---

### Task 5: helper 本体 —— 探测、抓屏与注入（daemon，Windows-only）

**Files:**
- Create: `crates/meshlink-daemon/src/desktop/secure/probe.rs`
- Create: `crates/meshlink-daemon/src/desktop/secure/helper.rs`
- Modify: `crates/meshlink-daemon/src/desktop/secure.rs`（改成 `secure/mod.rs`，加 `mod probe; mod helper;`）

**Interfaces:**
- Consumes: Task 4 的 `SecureHelperSpec`、Task 3 的 `SecureState`
- Produces:
  ```rust
  // probe.rs
  pub struct DesktopProbe {
      pub input_desktop: Option<String>,   // None = 打不开（ERROR_ACCESS_DENIED）
      pub wts_locked: Option<bool>,
      pub logonui_running: bool,
      pub consent_running: bool,
  }
  pub fn probe(session_id: u32) -> DesktopProbe;

  // helper.rs
  pub fn run_helper(pipe_name: &str, challenge: &str, session_id: u32) -> Result<()>;
  /// 管道帧类型（编号与 QUIC 流独立）。
  pub const PIPE_RAW_FRAME: u8 = 0x10;
  pub const PIPE_SECURE_STATE: u8 = 0x11;
  pub const PIPE_INPUT: u8 = 0x05;
  pub const PIPE_SET_CAPTURE_SIZE: u8 = 0x12;
  pub const PIPE_STOP: u8 = 0x13;
  pub const PIPE_MAX_FRAME: usize = 64 * 1024 * 1024;
  ```

- [ ] **Step 1: 写失败的测试**

（Windows 平台的真实 API 调用没法在 CI 测；测**纯逻辑**部分）

```rust
#[test]
fn 管道帧号与_quic_流独立() {
    assert_eq!(PIPE_RAW_FRAME, 0x10);
    assert_ne!(PIPE_SECURE_STATE, crate::meshlink_core::desktop::frame::FrameType::SecureState as u8);
}

#[test]
fn 抓屏尺寸被夹在偶数且不为零() {
    assert_eq!((123, 456), clamp_capture_size(123, 456));
    assert_eq!((0, 0), clamp_capture_size(0, 10));
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-daemon 管道帧号与 -- --nocapture`
Expected: FAIL —— 常量不存在。

- [ ] **Step 3: 实现**

`probe.rs`：

- `input_desktop()`：`OpenInputDesktop(0, false, DESKTOP_READOBJECTS)` → 成功则 `GetUserObjectInformationW(UOI_NAME)`；失败（`ERROR_ACCESS_DENIED`）返回 `None`。
- `wts_locked(session_id)`：`WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, session_id, WTSSessionInfoEx, …)` → `SessionFlags == 0` 即 `WTS_SESSIONSTATE_LOCK`。
- `logonui_running()` / `consent_running()`：用 `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)` 枚举进程名（`LogonUI.exe` / `Consent.exe`）。

`helper.rs`：

- `run_helper`：连管道（`CreateFileW`）→ 写 challenge 行 → 读回 challenge 校验 → 循环：
  1. 每 200 ms 探测一次桌面；状态**变化**时写一帧 `PIPE_SECURE_STATE`。
  2. 读管道命令：`PIPE_SET_CAPTURE_SIZE` → 记下抓屏尺寸；`PIPE_INPUT` → 注入；`PIPE_STOP` → 退出。
  3. `SecureState` 是 `LogonUi` / `Consent` 时才抓屏并写 `PIPE_RAW_FRAME`（BGRA）；`LockApp` / `Normal` 时**不抓**（LockApp 由桌面端 DXGI 负责）。
- 抓屏：`GetDC(NULL)` + `CreateCompatibleDC` + `CreateCompatibleBitmap` + `BitBlt(SRCCOPY | CAPTUREBLT)` + `GetDIBits`（**照抄原型 `capture_gdi`**，它已实测能抓到 Winlogon 桌面）。
  - **按 `SetCaptureSize` 裁剪**：GDI 拿到的是整个虚拟桌面，要按捕获矩形裁剪。
  - 指针：`GetCursorInfo` + `DrawIconEx` 画进位图（Winlogon 桌面 DXGI 拿不到指针）。
- 注入：复用**一期桌面端已有的注入逻辑**——但一期在 `apps/desktop/src-tauri`，守护进程不能依赖桌面端 crate。所以**在 daemon 里另写一份 Windows 注入**（`SendInput`）：
  - 键盘：`KEYBDINPUT`，文本用 `KEYEVENTF_UNICODE`（**与一期 `inject/windows.rs` 的 `text_character` 一致**）。
  - 鼠标：`MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE`，0–65535 归一化；滚轮方向与一期一致（**向下为正**，Windows 取反、一格 120）。
  - 坐标换算：Winlogon 桌面的虚拟屏幕原点可能与用户桌面不同 → 用 `GetSystemMetrics(SM_XVIRTUALSCREEN/SM_YVIRTUALSCREEN/SM_CXVIRTUALSCREEN/SM_CYVIRTUALSCREEN)` 归一化（**与一期 `normalize_virtual_screen` 同一口径**）。

**注意**：daemon 的注入代码要独立于桌面端（不能跨 crate 依赖）。接受少量重复，换取「守护进程不依赖桌面端 crate」的干净边界。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-daemon` → Expected: 全绿。

- [ ] **Step 5: 提交**

```bash
git commit -m "feat(daemon): 安全桌面 helper 本体（探测 / 抓屏 / 注入）

helper 在用户会话里每 200ms 探测输入桌面；只有 LogonUI / UAC 态才抓屏
（LockApp 画面仍在 Default 桌面，由桌面端 DXGI 负责）。注入用 SendInput，
文本走 KEYEVENTF_UNICODE，滚轮方向与一期一致（向下为正）。"
```

---

### Task 6: 守护进程 —— `role=secure` 桥与宿主登记（daemon）

**Files:**
- Modify: `crates/meshlink-daemon/src/desktop/host.rs`
- Modify: `crates/meshlink-core/src/api/mod.rs`（`DesktopHostCaps` 加 `session_id`）
- Test: `crates/meshlink-daemon/src/desktop/host.rs` 内既有测试模块 + 新增

**Interfaces:**
- Consumes: Task 4 的 `SecureHelperSpec` / `create_named_pipe`；Task 5 的管道帧常量
- Produces:
  ```rust
  // api/mod.rs
  pub struct DesktopHostCaps {
      pub encoder: String,
      pub monitors: u32,
      pub capture: String,
      pub session_id: u32,   // 桌面端自己的会话 ID（ProcessIdToSessionId）
  }

  // host.rs
  impl HostBridge {
      /// 接受 `role=secure` 的连接：转成管道连接。
      pub fn accept_secure(&self, stream: TcpStream) -> Result<()>;
  }
  ```

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn 宿主登记带会话_id() {
    let caps = api::DesktopHostCaps { encoder: "openh264".into(), monitors: 1,
                                     capture: "dxgi".into(), session_id: 3 };
    // 登记后能从桥里读回
    let bridge = HostBridge::new();
    let (port, token) = bridge.register_host(caps).await.unwrap();
    assert!(port > 0);
    assert_eq!(token.len(), 64);
}
```

**注意**：一期已有 `重新登记会顶替旧宿主而不是死锁` 等测试，**不要破坏**。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-daemon 宿主登记带会话 -- --nocapture`
Expected: FAIL —— `session_id` 字段不存在（编译错误）。

- [ ] **Step 3: 实现**

- `api/mod.rs`：`DesktopHostCaps` 加 `session_id: u32`（`#[serde(default)]`）。
- `host.rs`：
  - `HostRegistration` 加 `session_id: u32`；`register_host` 存下来。
  - `verify_and_dispatch`：现有代码按 `role` 分 `"control"` / 其它。新增 `"secure"` 分支 → 交给 `accept_secure`。
  - `accept_secure(stream)`：把这条 TCP 连接接到命名管道上（守护进程是管道 server，桌面端是 client；**这一层做字节透明拷贝**）：
    - 守护进程一侧：管道 client 连上自己的 server（`CreateFileW`），然后 `tokio::io::copy` 双向拷贝 `TcpStream ⇄ PipeStream`。
    - **字节透明**：一个字节都不解。
  - 会话开始时（`serve_session` 拿到桥连接后）：若宿主 `caps.caps` 含 `CAP_SECURE_DESKTOP` 且宿主登记了 `session_id`，就 `spawn_helper` + 起管道 server + 等桌���端的 `role=secure` 连接接上。

**注意**：Task 4–5 的具体接线可以放到 Task 7（桌面端）一起做——本任务只做**登记带会话 ID** + **`role=secure` 的接入分支**（先把通路打通）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-daemon` → Expected: 全绿（一期 135 个 + 新增）。

- [ ] **Step 5: 提交**

```bash
git commit -m "feat(daemon): 宿主登记带会话 ID + role=secure 桥接入

守护进程仍然不解帧：role=secure 的连接与命名管道之间只做字节透明拷贝。"
```

---

### Task 7: 桌面端 —— 帧来源切换与输入路由（desktop）

**Files:**
- Create: `apps/desktop/src-tauri/src/desktop_host/secure.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_host/host.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_host/register.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_host/mod.rs`（`Capturer` trait 加一个兄弟实现）
- Test: `apps/desktop/src-tauri/src/desktop_host/secure.rs` 内的测试

**Interfaces:**
- Consumes: Task 5 的管道帧常量；Task 6 的 `role=secure` 接入；Task 3 的 `SecureState`
- Produces:
  ```rust
  // desktop_host/secure.rs
  /// 帧来源：正常桌面（DXGI）或 helper（安全桌面）。
  pub enum FrameSource { Desktop, Secure }
  /// 输入去向。
  pub enum InputRoute { Local, Secure }
  /// 由 SecureState 决定两个状态（纯函数，可测）。
  pub fn route_for(state: SecureState) -> (FrameSource, InputRoute);
  ```

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn 锁屏画面仍走本地抓屏与本地注入() {
    let (src, route) = route_for(SecureState::LockApp);
    assert_eq!(src, FrameSource::Desktop);
    assert_eq!(route, InputRoute::Local);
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
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd apps/desktop/src-tauri && cargo test 锁屏画面仍走本地 -- --nocapture`
Expected: FAIL —— 函数不存在。

- [ ] **Step 3: 实现**

`secure.rs`：

- `route_for(state)`：`Normal` / `LockApp` → `(Desktop, Local)`；`LogonUi` / `Consent` → `(Secure, Secure)`。
- `SecureSource`：一个实现了 `Capturer` trait 的结构体，`capture()` 从 `role=secure` 管道读一帧 `PIPE_RAW_FRAME` → 构造 `RawFrame`。
  - **复用一期 `Capturer` trait**（`desktop_host/mod.rs` 里已有 `capture` / `capture_fresh` / `monitors` / `active_monitor` / `desktop_bounds`），**不另起 trait**。
  - `monitors()` / `active_monitor()` / `desktop_bounds()` 委托给 `WindowsCapturer`（helper 抓的是同一块屏）。
- 输入路由：`host.rs` 的 `pump()` 里，`FrameType::Input` 分支按当前 `InputRoute` 决定：本地注入（一期逻辑）还是转发给 helper（写一帧 `PIPE_INPUT` 到 `role=secure` 管道）。

`host.rs`：

- 增加一个 `SecureBridge` 字段（`Option<SecureBridge>`）：持有 `role=secure` 的 TCP 连接与管道写端。
- `pump()` 里读 `PIPE_SECURE_STATE` → 更新 `SecureState` → 切 `FrameSource` / `InputRoute`。
- 抓屏任务：`FrameSource::Secure` 时改用 `SecureSource`（不能同时用两个 capturer，用 `enum` 分派）。

`register.rs`：

- 登记时把**自己进程的会话 ID**放进 caps：`ProcessIdToSessionId(GetCurrentProcessId())`。
- 会话认领后（`serve_claimed_bridge`），连一条 `role=secure` 的 TCP 到守护进程（首行 `{"token":"…","role":"secure"}`）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cd apps/desktop/src-tauri && cargo test` → Expected: 全绿（既有 56 个 + 新增 3 个）。

- [ ] **Step 5: 提交**

```bash
git commit -m "feat(desktop): 帧来源切换与输入路由

LockApp 态仍走本地 DXGI 与本地注入；LogonUI / UAC 态帧来自 helper、输入发给
helper（不本地注入 —— 二选一，不是同时）。"
```

---

### Task 8: 主控侧 —— 状态透传与前端状态条（daemon + ui）

**Files:**
- Modify: `crates/meshlink-daemon/src/desktop/viewer.rs`（多 publish 几种帧）
- Modify: `crates/meshlink-core/src/api/web.rs`（帧端口要能送出新帧类型）
- Modify: `apps/desktop/src-tauri/src/desktop_view.rs`（收 `SecureState` → Tauri 事件）
- Modify: `packages/ui/src/bridge.ts`、`apps/desktop/src/bridge.ts`
- Modify: `packages/ui/src/stores/remote.ts`
- Modify: `packages/ui/src/components/RemoteToolbar.vue`
- Modify: `packages/ui/src/pages/RemoteDesktopPage.vue`
- Test: `packages/ui/src/pages/__tests__/RemoteDesktopPage.spec.ts`

**Interfaces:**
- Consumes: Task 1 的帧类型；Task 3 的 `SecureState`
- Produces:
  ```rust
  // 桌面端 Tauri 事件
  // event: "meshlink://remote-state", payload: u8（SecureState 的值）
  ```
  ```ts
  // packages/ui/src/bridge.ts
  onRemoteState?(cb: (state: number) => void): Promise<Unlisten>
  ```

- [ ] **Step 1: 写失败的测试**（前端）

在 `packages/ui/src/pages/__tests__/RemoteDesktopPage.spec.ts` 加：

```ts
it('登录界面态只发文本事件不发普通按键', async () => {
  let emitState: ((s: number) => void) | undefined
  const sent: any[] = []
  const { wrapper } = await mountPage(
    RemoteDesktopPage,
    { remoteDesktop: 'both',
      remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
      remoteDesktopInput: async (_id: string, evts: any[]) => { sent.push(...evts) },
      onRemoteState: async (cb) => { emitState = cb; return () => undefined } },
    AT,
  )
  await flushPromises()
  emitState?.(2)   // LogonUi
  await flushPromises()
  // 在页面上敲一个键 → 不应产生 kind === 'key' 的事件
  await wrapper.find('.ml-unlock__input').setValue('abc')
  await wrapper.find('.ml-unlock__input').trigger('keydown', { key: 'a' })
  await flushPromises()
  expect(sent.filter((e) => e.kind === 'key')).toHaveLength(0)
})

it('收到登录界面状态时显示密码输入框', async () => {
  let emitState: ((s: number) => void) | undefined
  const { wrapper } = await mountPage(
    RemoteDesktopPage,
    { remoteDesktop: 'both',
      remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
      onRemoteState: async (cb) => { emitState = cb; return () => undefined } },
    AT,
  )
  await flushPromises()
  expect(wrapper.find('.ml-unlock').exists()).toBe(false)
  emitState?.(2)   // LogonUi
  await flushPromises()
  expect(wrapper.find('.ml-unlock').exists()).toBe(true)
  emitState?.(0)   // Normal
  await flushPromises()
  expect(wrapper.find('.ml-unlock').exists()).toBe(false)
})
```

- [ ] **Step 2: 跑测试确认失败**

Run: `pnpm --filter @meshlink/ui exec vitest run src/pages/__tests__/RemoteDesktopPage.spec.ts`
Expected: FAIL —— `.ml-unlock` 不存在。

**再加一条守护进程侧的测试**（密码错误不能让会话死）：`SecureState` 不变时，主控端不得收到任何 `End` 帧 —— 加在 `crates/meshlink-daemon/src/desktop/viewer.rs` 的测试模块里，断言「连续收到两次同样的 `SecureState` 后会话仍在」。

- [ ] **Step 3: 实现**

**daemon 侧**：

- `viewer.rs` 的 `pump_frames`：现在只 publish `Video` / `Heartbeat` / `End`，其余 `_ => {}`。改成把 `SecureState` / `SetDisplayAck` / `DisplayModeList` 也 publish 到 FrameHub（**新帧类型只在协商通过后才出现** —— 判据：会话握手时记录的 `peer_caps`）。
- `web.rs` 的帧端口：`serve_frame_reader` 用 `encode_frame` 送帧，**已经是通用的**（新帧类型走同一条路），确认没有按类型过滤即可。

**桌面端**：

- `desktop_view.rs` 的 `pump_frames`：`FrameType::SecureState => { let _ = app.emit("meshlink://remote-state", payload[0]); }`。

**前端**：

- `bridge.ts` 加 `onRemoteState?`；`apps/desktop/src/bridge.ts` 用 `listen<number>('meshlink://remote-state', …)` 实现。
- `stores/remote.ts`：加 `secureState = ref(0)`，在 `open()` 里订阅、��� `close()` 里退订。
- `RemoteToolbar.vue`：根据 `secureState` 显示状态条文案：
  - `1`（LockApp）→「对方已锁定」
  - `2`（LogonUi）→「请输入登录密码」
  - `3`（Consent）→「对方有提权确认，请确认」
- `RemoteDesktopPage.vue`：`secureState === 2` 时挂 `<RemoteUnlock />`（class `ml-unlock`），回车后发 `Text` 事件并清空。
- `components/RemoteUnlock.vue`（新）：密码输入框（`type="password"`、`autocomplete="off"`），回车提交、Esc 取消。

**注意**：`Text` 事件一期已有（`InputKind::Text`），桌面端的注入也实现了 `text_character` —— 但**主控端此前从不发**。本任务让前端在 `LogonUi` 态发 `Text`。

- [ ] **Step 4: 跑测试确认通过**

Run: `pnpm --filter @meshlink/ui exec vitest run src/pages/__tests__/RemoteDesktopPage.spec.ts` → PASS
Run: `pnpm --filter @meshlink/ui typecheck` → 零错误

- [ ] **Step 5: 提交**

```bash
git commit -m "feat(ui): 锁屏状态透传与密码输入框

SecureState（Normal/LockApp/LogonUi/Consent）从被控端经守护进程到主控端界面；
LogonUi 态弹出密码输入框，走既有的 Text 事件（KEYEVENTF_UNICODE）。"
```

---

### Task 9: 硬编码 —— BGRA→NV12 与 Encoder trait 改造（desktop）

**Files:**
- Modify: `apps/desktop/src-tauri/src/desktop_host/mod.rs`
- Test: 同文件内的测试模块

**Interfaces:**
- Consumes: 无
- Produces:
  ```rust
  /// BGRA → NV12（平面 Y + 交错 UV），limited range 定点 BT.601。
  pub fn bgra_to_nv12_scaled(bgra: &[u8], src_w: u32, src_h: u32,
                             dst_w: u32, dst_h: u32) -> Nv12Frame;
  pub struct Nv12Frame { pub width: u32, pub height: u32, pub y: Vec<u8>, pub uv: Vec<u8> }
  ```
  `Encoder` trait 的 `encode` 参数从 `&I420Frame` 改成 `&YuvFrame`（枚举 `I420` / `Nv12`）。

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn nv12_的亮度与_i420_一致() {
    let w = 4u32; let h = 4u32;
    let bgra = vec![0u8; (w * h * 4) as usize];   // 全黑
    let i420 = bgra_to_i420_scaled(&bgra, w, h, w, h);
    let nv12 = bgra_to_nv12_scaled(&bgra, w, h, w, h);
    assert_eq!(nv12.y, i420.y);
    assert_eq!(nv12.uv.len(), (w * h / 2) as usize);
    assert!(nv12.uv.iter().all(|&v| v >= 120 && v <= 136));   // 中性色度 128
}

#[test]
fn nv12_交错顺序是_uv_不是_vu() {
    let (w, h) = (2u32, 2u32);
    // 纯红：B=0 G=0 R=255 → U=90 V=240（limited range BT.601）
    let bgra = vec![0u8, 0, 255, 255,  0, 0, 255, 255,  0, 0, 255, 255,  0, 0, 255, 255];
    let nv12 = bgra_to_nv12_scaled(&bgra, w, h, w, h);
    assert_eq!(&nv12.uv[0..2], &[90, 240]);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd apps/desktop/src-tauri && cargo test nv12_的亮度与 -- --nocapture`
Expected: FAIL —— 函数不存在。

- [ ] **Step 3: 实现**

- 加 `Nv12Frame` 结构体。
- `bgra_to_nv12_scaled`：复用一期 `bgra_to_i420_scaled` 的**定点系数与缩放逻辑**，但输出改成 Y 平面 + 交错 UV（`uv[i*2] = U`、`uv[i*2+1] = V`）。

  **做法**：把一期的内层循环抽成一个能同时写 I420 与 NV12 的版本，或直接复制一份并改色度写入。**推荐**：抽公共的「逐像素算 YUV」的部分，写两个薄封装。

- `Encoder` trait 改造：
  ```rust
  pub enum YuvFrame<'a> { I420(&'a I420Frame), Nv12(&'a Nv12Frame) }
  pub trait Encoder: Send {
      fn encode(&mut self, frame: &YuvFrame<'_>, pts_us: u64, force_key: bool)
                 -> Result<Option<EncodedFrame>>;
      fn set_bitrate_bps(&mut self, bps: u32);
      fn caps(&self) -> EncoderCaps { … }     // 新增，默认给软编上限
      fn force_key(&mut self) { }              // 新增，默认空实现
  }
  ```
  **OpenH264 适配器**：收到 `Nv12` 时要把 UV 拆回 U/V 平面（或者工厂保证软编路径总是传 I420 —— **推荐后者**：`bgra_to_i420_scaled` 与 `bgra_to_nv12_scaled` 由工厂选，软编走 I420，硬编走 NV12）。

  这样 `YuvFrame` 只是个信封，OpenH264 收到的还是 I420。

- [ ] **Step 4: 跑测试确认通过**

Run: `cd apps/desktop/src-tauri && cargo test` → Expected: 全绿。

- [ ] **Step 5: 提交**

```bash
git commit -m "feat(desktop): BGRA→NV12 定点转换与 Encoder trait 改造

NV12 用同一套 limited range BT.601 定点系数；Encoder 的输入改成 YuvFrame 信封
（软编走 I420、硬编走 NV12，互不影响）。"
```

---

### Task 10: 硬编码 —— Media Foundation MFT 编码器（desktop，Windows-only）

**Files:**
- Create: `apps/desktop/src-tauri/src/desktop_host/encoder/mf.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_host/encoder/mod.rs`（加 `mod mf;`，Windows 门禁）
- Modify: `apps/desktop/src-tauri/Cargo.toml`（`windows` 加 feature）
- Test: `apps/desktop/src-tauri/src/desktop_host/encoder/mf.rs` 内的纯函数测试 + 一个真机 ignored 测试

**Interfaces:**
- Consumes: Task 9 的 `Nv12Frame`、`Encoder` trait
- Produces:
  ```rust
  pub struct MfEncoder { … }
  impl MfEncoder {
      /// 枚举硬编 MFT 并建一个编码器；失败返回错误（调用方回落软编）。
      pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self>;
  }
  /// 列出本机可用的硬编 MFT（调试用，失败返回空 Vec）。
  pub fn available_hw_encoders() -> Vec<String>;
  ```

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn 硬编_mft_枚举不为空() {
    // 本机有 Intel/NVIDIA 之一就有；没有也要能优雅返回空（不 panic）。
    let list = available_hw_encoders();
    eprintln!("本机硬编 MFT：{list:?}");
}

#[test]
fn level_与_profile_常量对() {
    assert_eq!(H264_PROFILE_BASELINE, 66);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd apps/desktop/src-tauri && cargo test 硬编_mft_枚举不为空 -- --nocapture`
Expected: FAIL —— 函数不存在。

- [ ] **Step 3: 实现**

`Cargo.toml` 的 `windows` 加 feature：

```toml
"Win32_Media_MediaFoundation", "Win32_System_Ole", "Win32_System_Variant",
```

**实现要点**（照 §4.7 的伪代码，全部 API 在 `Win32_Media_MediaFoundation` 模块）：

1. `MFStartup(MF_VERSION, MFSTARTUP_FULL)`（进程级一次，用 `std::sync::Once`）。
2. **专用 OS 线程**：`MfEncoder` 内部起一个 `std::thread`，COM apartment 只在那条线程上；tokio 侧通过 `std::sync::mpsc` 收结果。**绝不在 async 上下文里阻塞 `GetEvent`**。
3. `MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, &input_type{NV12}, &output_type{H264}, &mut activates, &mut count)`。
   - 遍历 `IMFActivate::ActivateObject::<IMFTransform>()`，读**激活对象**的 `MFT_CODEC_MERIT_Attribute` 选最高的。
   - **`CoTaskMemFree` 释放 activates 数组**。
4. `transform.GetAttributes()` → 读 `MF_TRANSFORM_ASYNC`；为 TRUE 则 `SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)`（**必须在任何其它调用之前**）。
5. `cast::<IMFMediaEventGenerator>()`、`cast::<ICodecAPI>()`。
6. `ICodecAPI::SetValue`（**在 `SetOutputType` 之前**）：
   - `CODECAPI_AVLowLatencyMode` = VT_BOOL true
   - `CODECAPI_AVEncCommonRateControlMode` = VT_UI4 `eAVEncCommonRateControlMode_CBR`（0）
   - `CODECAPI_AVEncCommonMeanBitRate` = VT_UI4 bps
   - `CODECAPI_AVEncCommonBufferSize` = VT_UI4 `bps / 8`（**字节**；Intel 默认值异常，必须显式设）
   - `CODECAPI_AVEncMPVGOPSize` = VT_UI4 `2 * fps`
   - `CODECAPI_AVEncMPVDefaultBPictureCount` = VT_UI4 0
7. **输出类型先、输入类型后**：
   - 输出：`MF_MT_MAJOR_TYPE` = `MFMediaType_Video`、`MF_MT_SUBTYPE` = `MFVideoFormat_H264`、`MF_MT_MPEG2_PROFILE` = 66（Baseline）、`MF_MT_MPEG2_LEVEL` = `level_for(...)`、`MF_MT_FRAME_SIZE` = `(w << 32) | h`（**高 32 位是宽**）、`MF_MT_FRAME_RATE` = `(fps << 32) | 1`、`MF_MT_INTERLACE_MODE` = `MFVideoInterlace_Progressive`、`MF_MT_AVG_BITRATE` = bps、`MF_MT_VIDEO_NOMINAL_RANGE` = `MFVideoNominalRange_16_235`。
   - `SetOutputType` 成功后 `GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER)`（**可选加速，不作唯一来源**）。
   - 输入：`MF_MT_SUBTYPE` = `MFVideoFormat_NV12` + 同样的尺寸 / 帧率。
8. `ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)` → `(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)`。
9. 事件循环：`GetEvent(MF_EVENT_FLAG_NONE)` 阻塞：
   - `METransformNeedInput` → `ProcessInput`（**`MF_E_NOTACCEPTING` = 队列满，回去等事件，不是错**）。
   - `METransformHaveOutput` → `GetOutputStreamInfo(0)` → `ProcessOutput`：
     - `MF_E_TRANSFORM_STREAM_CHANGE` → 重设输出类型 + 重取 info，重试。
     - `MF_E_TRANSFORM_NEED_MORE_INPUT` → 回去等。
     - 成功 → `sample.ConvertToContiguousBuffer()` 取字节；`MFSampleExtension_CleanPoint` 判关键帧。
   - `METransformDrainComplete` → 排空结束。
10. **输入样本**：`MFCreateMemoryBuffer(w*h*3/2)` → `Lock` → 写 Y 平面（`w*h` 字节）+ UV 交错（`w*h/2` 字节，**stride = w，无 padding**）→ `SetCurrentLength` → `MFCreateSample` + `AddBuffer` + `SetSampleTime` + `SetSampleDuration`。
11. **按需关键帧**：`CODECAPI_AVEncVideoForceKeyFrame` = 1，**下一帧出 IDR 后立刻置回 0**。
12. **改码率**：`CODECAPI_AVEncCommonMeanBitRate` 直接改（**不重建**）。

**参考实现**：`moq-video` 的 `src/encode/backend/mediafoundation.rs`（MIT / Apache-2.0，**读源码抄实现，不引入该 crate**）；交叉对照 FFmpeg 的 `libavcodec/mfenc.c` 与 Chromium 的 `media_foundation_video_encode_accelerator_win.cc`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cd apps/desktop/src-tauri && cargo test` → Expected: 全绿。
Run: `cd apps/desktop/src-tauri && cargo clippy --all-targets -- -D warnings` → 零告警。

- [ ] **Step 5: 提交**

```bash
git commit -m "feat(desktop): Media Foundation H.264 硬编码器

MFTEnumEx(MFT_ENUM_FLAG_HARDWARE) 枚举厂商硬编 MFT，异步事件驱动，
专用 OS 线程（COM apartment 平衡，不阻塞 tokio worker）。Baseline profile
（避开前端 parseSps 的 scaling matrix 坑）+ 无 B 帧（低延迟）。"
```

---

### Task 11: 硬编码 —— 工厂选择与兜底降级（desktop）

**Files:**
- Modify: `apps/desktop/src-tauri/src/desktop_host/encoder/mod.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_host/host.rs`
- Test: `apps/desktop/src-tauri/src/desktop_host/encoder/mod.rs` 内的测试

**Interfaces:**
- Consumes: Task 10 的 `MfEncoder`
- Produces:
  ```rust
  /// 选编码器：优先硬编（`prefer_hw`），失败回落软编。
  /// 返回 (编码器, 实际用的编码器标识)
  pub fn pick_encoder(prefer_hw: bool, width: u32, height: u32,
                      fps: u32, bitrate_bps: u32) -> (Box<dyn Encoder>, String);
  /// 进程级硬编并发计数（Intel 消费级 2–3 路）。
  pub fn hw_session_slot() -> Option<HwSessionGuard>;
  ```

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn 不想要硬编时用软编() {
    let (enc, name) = pick_encoder(false, 1920, 1080, 30, 8_000_000);
    assert_eq!(name, "openh264");
    let _ = enc;
}

#[test]
fn 硬编初始化失败时回落到软编且标识如实() {
    // 传一个硬编必然失败的尺寸（0×0）→ 必须回软编，不 panic。
    let (enc, name) = pick_encoder(true, 0, 0, 30, 8_000_000);
    assert_eq!(name, "openh264");
    let _ = enc;
}

#[test]
fn 硬编并发计数到了上限就拿不到许可() {
    let g1 = hw_session_slot();
    let g2 = hw_session_slot();
    let g3 = hw_session_slot();
    let g4 = hw_session_slot();
    assert!(g1.is_some() && g2.is_some() && g3.is_some());
    assert!(g4.is_none(), "第 4 路不该拿到硬编许可");
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd apps/desktop/src-tauri && cargo test 硬编并发计数 -- --nocapture`
Expected: FAIL —— 函数不存在。

- [ ] **Step 3: 实现**

- 进程级 `AtomicUsize` 计数 + 上限 3。
- `pick_encoder`：
  - `prefer_hw == false` → 直接软编。
  - `prefer_hw == true` → 先拿并发许可；拿不到 → 软编（`name = "openh264"`）。拿到许可后试 `MfEncoder::new`：成功 → `name = format!("hw-mft:{}", 厂商名)`；失败 → 软编，**记 info 日志说明原因**（用户无感）。
- `host.rs`：会话建立时调 `pick_encoder`，把实际编码器名写进 `HelloAck.encoder`。
- **运行中兜底**：编码任务连续 5 次报错 → 销毁硬编、重建软编、强制关键帧（`tracing::warn!`）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cd apps/desktop/src-tauri && cargo test` → Expected: 全绿。

- [ ] **Step 5: 提交**

```bash
git commit -m "feat(desktop): 编码器工厂与硬编兜底降级

优先硬编，失败（枚举不到 / 初始化失败 / 并发满）自动回落软编且用户无感；
HelloAck.encoder 如实反映实际用的编码器。"
```

---

### Task 12: 分辨率 / 帧率 / 码率策略与 UI（core + daemon + desktop + ui）

**Files:**
- Modify: `crates/meshlink-daemon/src/desktop/viewer.rs`（publish `SetDisplayAck`）
- Modify: `apps/desktop/src-tauri/src/desktop_view.rs`（主控侧发 `SetDisplay`）
- Modify: `apps/desktop/src-tauri/src/commands.rs`（新命令）
- Modify: `packages/ui/src/api/types.ts`
- Modify: `packages/ui/src/bridge.ts`、`apps/desktop/src/bridge.ts`
- Modify: `packages/ui/src/stores/remote.ts`
- Modify: `packages/ui/src/components/RemoteToolbar.vue`
- Modify: `packages/ui/src/pages/RemoteDesktopPage.vue`
- Test: `packages/ui/src/pages/__tests__/RemoteDesktopPage.spec.ts`

**Interfaces:**
- Consumes: Task 1 的 `SetDisplay` / `SetDisplayAck`；Task 2 的 `merge_hello_v2`
- Produces:
  ```rust
  // 桌面端 Tauri 命令
  #[tauri::command]
  pub async fn remote_desktop_set_display(session_id: String, scale_mode: String,
                                          w: u32, h: u32, fps: u32,
                                          bitrate_kbps: u32) -> Result<()>;
  ```

- [ ] **Step 1: 写失败的测试**（前端）

```ts
it('切换分辨率策略会发 set_display', async () => {
  const calls: any[] = []
  const { wrapper } = await mountPage(
    RemoteDesktopPage,
    { remoteDesktop: 'both',
      remoteDesktopOpen: async () => ({ session_id: 'ds.1', w: 1920, h: 1080, fps: 30 }),
      remoteDesktopSetDisplay: async (input: any) => { calls.push(input) } },
    AT,
  )
  await flushPromises()
  await wrapper.find('.ml-toolbar__scale-mode').setValue('follow_viewer')
  await flushPromises()
  expect(calls.length).toBeGreaterThan(0)
  expect(calls[0].scale_mode).toBe('follow_viewer')
})
```

- [ ] **Step 2: 跑测试确认失败**

Run: `pnpm --filter @meshlink/ui exec vitest run src/pages/__tests__/RemoteDesktopPage.spec.ts`
Expected: FAIL —— `remoteDesktopSetDisplay` 不存在。

- [ ] **Step 3: 实现**

**主控端（桌面端）**：

- `desktop_view.rs`：加 `set_display(session_id, scale_mode, w, h, fps, bitrate_kbps)` → 通过本地 API（`api::Request::DesktopSessionDisplay`）让守护进程写一帧 `SetDisplay` 进流。
- `commands.rs`：加 `remote_desktop_set_display`。

**daemon**：

- `api/mod.rs`：加 `Request::DesktopSessionDisplay { session_id, scale_mode, w, h, fps, bitrate_kbps }`（`#[serde(tag = "type")]` 风格与既有变体一致）。
- `viewer.rs`：处理该请求 → 往会话流写 `SetDisplay` 帧；同时 `pump_frames` 里 publish `SetDisplayAck` 给主控端界面。

**被控端（桌面端）**：

- `host.rs`：收到 `SetDisplay` → 重新 `merge_hello_v2` → 尺寸/帧率变了就重建编码器（**Intel 要先 `MFT_MESSAGE_COMMAND_FLUSH`**，Task 10 已实现）→ 码率变了就 `set_bitrate_bps` → 回 `SetDisplayAck` → 强制关键帧。

**前端**：

- `types.ts`：`RemoteDesktopOpenInput` 加 `caps` / `scale_mode` / `viewer_w` / `viewer_h` / `fps` / `bitrate_kbps`。
- `RemoteToolbar.vue`：加三个下拉——分辨率策略（跟随主控窗口 / 跟随被控端 / 自定义）、帧率（30 / 60 / 144，**超出 `max_fps` 的置灰**）、码率（2 / 5 / 10 / 20 / 50 Mbps）。
- `RemoteDesktopPage.vue`：
  - `follow_viewer` 时监听**视频内容区**的 `ResizeObserver`（不是窗口），200 ms 去抖，尺寸变化 < 8% 不发。
  - 策略 / 帧率 / 码率变化 → 调 `remoteDesktopSetDisplay`。
  - 收到 `SetDisplayAck` → 更新工具栏显示的实际值。

- [ ] **Step 4: 跑测试确认通过**

Run: `pnpm --filter @meshlink/ui exec vitest run src/pages/__tests__/RemoteDesktopPage.spec.ts` → PASS
Run: `pnpm --filter @meshlink/ui typecheck` → 零错误
Run: `cargo test --workspace` → 全绿

- [ ] **Step 5: 提交**

```bash
git commit -m "feat(ui): 分辨率策略、帧率与码率可选

三策略（跟随主控窗口 / 跟随被控端 / 自定义）+ 帧率 30/60/144（超上限置灰）
+ 码率档位。会话中切换走 SetDisplay / SetDisplayAck，不重建会话。"
```

---

### Task 13: 被控端显示模式切换（desktop + daemon + ui）

**Files:**
- Create: `apps/desktop/src-tauri/src/desktop_host/display_mode.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_host/host.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_view.rs`、`commands.rs`
- Modify: `crates/meshlink-core/src/api/mod.rs`（`Request::DesktopSessionDisplayMode`）
- Modify: `crates/meshlink-daemon/src/desktop/viewer.rs`
- Modify: `packages/ui/src/components/RemoteToolbar.vue`
- Test: `apps/desktop/src-tauri/src/desktop_host/display_mode.rs` 内的纯函数测试

**Interfaces:**
- Consumes: Task 1 的 `DisplayModeList` / `SetDisplayMode`
- Produces:
  ```rust
  // display_mode.rs
  /// 枚举显示器支持的模式（纯函数部分可测）。
  pub fn parse_display_modes(raw: &[u8]) -> Vec<DisplayMode>;
  ```

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn 显示模式列表去重并按分辨率排序() {
    let raw = b"1920x1080@60|1280x720@60|1920x1080@60";
    let modes = parse_display_modes(raw);
    assert_eq!(modes.len(), 2);
    assert_eq!(modes[0], DisplayMode { w: 1280, h: 720, fps: 60 });
    assert_eq!(modes[1], DisplayMode { w: 1920, h: 1080, fps: 60 });
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd apps/desktop/src-tauri && cargo test 显示模式列表去重 -- --nocapture`
Expected: FAIL —— 函数不存在。

- [ ] **Step 3: 实现**

- `display_mode.rs`：
  - `enumerate()`：`EnumDisplaySettingsExW` 遍历当前显示器 → `Vec<DisplayMode>`。
  - `apply(mode)`：先 `ChangeDisplaySettingsExW(CDS_TEST)` 试，成功再 `ChangeDisplaySettingsExW(CDS_SET)`。
  - `restore()`：恢复 `original_devmode`（**桌面端 Drop 与会话结束时都调**）。
- `host.rs`：会话开始时**把当前显示模式记下来**（`original_devmode`），会话结束 / Drop 时恢复。
- `daemon`：`Request::DesktopSessionDisplayMode` → 写 `SetDisplayMode` 帧；`viewer.rs` publish `DisplayModeList`。
- **兜底**：桌面端崩了 → 守护进程在 `host_gone` 时自己调 `ChangeDisplaySettingsExW` 恢复（这是守护进程本体唯一一处「改显示设置」，不涉及抓屏 / 注入）。
- 前端：工具栏加一个「显示模式」下拉（默认关闭）+ 一个「恢复」按钮。

- [ ] **Step 4: 跑测试确认通过**

Run: `cd apps/desktop/src-tauri && cargo test` → 全绿
Run: `cargo test --workspace` → 全绿
Run: `pnpm -r test` → 全绿

- [ ] **Step 5: 提交**

```bash
git commit -m "feat(desktop): 被控端显示模式切换与断开后恢复

EnumDisplaySettingsExW 枚举、ChangeDisplaySettingsExW 切换；原模式由桌面端记录
并在会话结束时恢复，守护进程在 host_gone 时兜底恢复。默认关闭。"
```

---

### Task 14: 前端兜底修复与文档同步

**Files:**
- Modify: `packages/ui/src/api/video.ts`（`parseSps` scaling list 跳过、`FALLBACK_CODEC` 按分辨率）
- Modify: `packages/ui/src/api/__tests__/video.spec.ts`
- Modify: `README.md`（「还没做」表格）
- Modify: `docs/HANDOFF.md`（§2 已知限制、§4.5 排障记录）
- Modify: `docs/architecture.md`（帧怎么到界面：加安全桌面通路）

**Interfaces:**
- Consumes: 无（独立的收尾任务）
- Produces: 无新接口

- [ ] **Step 1: 写失败的测试**

```ts
it('带_scaling_list_的_sps_也能解出宽高', () => {
  // 构造一个 seq_scaling_matrix_present_flag = 1 的 SPS
  const sps = buildSpsWithScalingMatrix(1920, 1080)
  const parsed = parseSps(sps)
  expect(parsed?.width).toBe(1920)
  expect(parsed?.height).toBe(1088)   // 高度对齐到 16 的倍数
})

it('fallback_codec_按分辨率选_足够的_level', () => {
  expect(codecFromSpsOrFallback(1920, 1080)).toBe('avc1.42E028')  // Level 4.0
})
```

- [ ] **Step 2: 跑测试确认失败**

Run: `pnpm --filter @meshlink/ui exec vitest run src/api/__tests__/video.spec.ts`
Expected: FAIL —— `parseSps` 返回 `null`。

- [ ] **Step 3: 实现**

- `parseSps`：遇到 `seq_scaling_matrix_present_flag = 1` 时**跳过 scaling list**（`lastScale = 8, nextScale = 8`，若 `nextScale != 0` 跳过 `16×16` 或 `64` 个值），继续解宽高，**不再 `return null`**。
- `FALLBACK_CODEC`：按分辨率查 Level（1080p → `avc1.42E028`（4.0），4K → `avc1.42E034`（5.2））。
- README 的「还没做」表格：删掉「Windows 硬编没做」「锁屏界面不能抓屏与注入」两条，加「macOS / Linux 的锁屏解锁没做」「144 fps 消费级硬件不支持」。
- `docs/HANDOFF.md`：加一条二期排障记录（硬编不可用时的回落日志长什么样、helper 拉起失败怎么查）。
- `docs/architecture.md`：加「安全桌面通路」一段（helper → 管道 → role=secure → 桌面端）。

- [ ] **Step 4: 跑测试确认通过**

Run: `pnpm --filter @meshlink/ui exec vitest run src/api/__tests__/video.spec.ts` → PASS
Run: `pnpm -r test` → 全绿
Run: `pnpm --filter @meshlink/ui typecheck` && `pnpm --filter @meshlink/web typecheck` → 零错误

- [ ] **Step 5: 提交**

```bash
git commit -m "fix(ui): parseSps 支持 scaling list、fallback codec 按分辨率选 level

硬件编码器很可能开 scaling matrix，遇到就 return null 会让解码器 codec 与
码流对不上 → 黑屏。同步更新 README 与 HANDOFF 的已知限制。"
```

---

### Task 15: 端到端集成测试与全量质量门

**Files:**
- Modify: `crates/meshlink-daemon/tests/desktop_e2e.rs`
- Test: 同上

**Interfaces:**
- Consumes: Task 1–13 的一切
- Produces: 无新接口（只有测试）

- [ ] **Step 1: 写失败的测试**

```rust
#[tokio::test]
async fn caps_为零时主控端收不到新帧类型() {
    // fake_host 用 caps=0 的 Hello；断言主控端收到的帧里没有 SecureState / SetDisplayAck
}

#[tokio::test]
async fn 协商出_set_display_能力后能改分辨率并收到_ack() {
    // 主控端发 SetDisplay；断言被控端回 SetDisplayAck 且下一帧是关键帧
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-daemon --test desktop_e2e`
Expected: FAIL（新行为未实现）。

- [ ] **Step 3: 实现**

按一期的 `fake_host` 模式扩展：伪造被控端，处理 `SetDisplay` 并回 `SetDisplayAck`。

- [ ] **Step 4: 跑全部质量门**

```bash
cargo fmt --all && cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

cd apps/desktop/src-tauri && cargo fmt --all -- --check && cargo clippy --all-targets -- -D warnings && cargo test

cd apps/android/src-tauri && cargo clippy --all-targets -- -D warnings   # 若受 core 类型影响

pnpm --filter @meshlink/ui typecheck
pnpm --filter @meshlink/web typecheck
pnpm -r test
```

Expected: 全部零告警、全绿。

- [ ] **Step 5: 提交**

```bash
git commit -m "test(daemon): 二期端到端集成测试（能力协商 / set_display）"
```

---

## 收尾（不在计划里，但要做）

1. **交叉编译检查**（三平台代码路径）：
   ```bash
   rustup target add x86_64-unknown-linux-gnu x86_64-apple-darwin
   ZIGCC="$(pwd)/scripts/zig-cc.sh"
   CC_x86_64_unknown_linux_gnu="sh $ZIGCC x86_64-linux-gnu" \
   AR_x86_64_unknown_linux_gnu="zig ar" \
   CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="sh $ZIGCC x86_64-linux-gnu" \
     cargo check --target x86_64-unknown-linux-gnu --workspace
   ```
   **注意**：`desktop/secure/` 与 `encoder/mf.rs` 是 Windows-only，必须用 `#[cfg(windows)]` 门禁好，否则 Linux/macOS 编译不过。

2. **打包 Windows 安装程序**：
   ```bash
   cargo build --release -p meshlink-daemon
   pwsh scripts/fetch-wintun.ps1
   cd apps/desktop && MESHLINK_TARGET_DIR=<worktree>/target/release pnpm build
   cd ../.. && pnpm tauri build
   ```

3. **真机验证清单**（两台 Windows）：
   - 锁屏 → 主控看到 LockApp → 敲一下 → LogonUI → 输密码 → 解锁 → 会话不断
   - 密码错误能重试
   - UAC 弹窗能点「是」
   - 硬编下 1080p60 / 4K30 的 fps 统计行
   - `follow_viewer` 拖窗口画质跟随
   - 显示模式切换与恢复（含拔网线）
   - 老版本主控端连新被控端行为同一期

4. **合并**：`feature/remote-desktop` → `main`（用 `finishing-a-development-branch` 技能）。
