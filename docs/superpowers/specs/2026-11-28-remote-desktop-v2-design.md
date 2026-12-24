# 远程桌面二期：锁屏解锁、硬件编码、分辨率与帧率

> 一期设计见 [`2026-11-28-remote-desktop-design.md`](2026-11-28-remote-desktop-design.md)。本篇是它之上的**增量设计**，只写新增与改变的部分。一期已落地的代码（`bridge_quic_and_tcp`、`FrameHub`、`KeyframeGate`、`parseSps`、`control::decide`、`pointer.rs`、`bgra_to_i420_scaled`、`InputState` 心跳）在本文按「已实现」引用。

## 0. 一句话

把一期的「正常桌面串流」升级成成熟的远程桌面体验：**锁屏后能看到登录界面并输入密码解锁**、**GPU 硬件编码（Intel / NVIDIA）**、**分辨率与帧率可选（跟随主控窗口 / 跟随被控端 / 自定义，最高 4K 60）**、**被控端显示模式可切换并在断开后恢复**。

## 1. 目标与非目标

### 目标

1. **锁屏解锁（Windows）**：被控端锁屏后，主控端看到 LockApp 锁屏画面 → 敲一下 → LogonUI 的 PIN / 密码框 → 输密码进去；解锁后无缝切回正常桌面，**会话不重建**。
2. **UAC 同意界面**：同一条路径顺带覆盖；主控端**可以点「是」**（用户决定，2026-11-28），UI 上用与登录界面不同的状态条标明。
3. **硬件编码（Windows）**：Media Foundation 的 H.264 硬编 MFT；软编保留作兜底，用户无感。
4. **分辨率三策略**：`follow_viewer` / `follow_host` / `custom`，工具栏可切换，会话中切换不重建会话。
5. **帧率三档**：30 / 60 / 144（实际受编码器上限约束；`HelloAck.max_fps` 回真实值，超出上限的档位置灰）。
6. **被控端显示模式切换**（用户决定：本篇一并做）：主控端可把被控端显示器改成匹配的分辨率，断开后恢复。

### 非目标

- 不做音频、剪贴板、文件传输（与一期相同）。
- **不做 SAS（Ctrl+Alt+Del）模拟**（crossdesk 用 `sas.dll!SendSAS` + 改注册表策略 `SoftwareSASGeneration`，这是改系统安全策略）。主控端工具栏**不显示**该按钮（主控端本机系统会截走这个组合键，显示出来也发不出去）。留 `InputKind::Sas = 0x06` 协议位，被控端回 `End{unsupported}`。
- 不做「远程锁屏 / 注销」按钮（RDP 常见功能；留协议位，本篇不实现）。
- 不做 Linux / macOS 的锁屏解锁与硬编（特权路径与编码 API 完全不同）。
- 不做 H.265 / AV1。
- 不做被控端授权弹窗（与一期相同）。

### 反目标（做成了也算失败）

- **SYSTEM helper 加载了非受保护路径的代码**：helper 必须是 `meshlinkd.exe` 自己（装在 `Program Files`），绝不能从用户目录 / 临时目录起。
- **密码进日志**：任何一层（桌面端、守护进程、helper、本地 API）都不得记录 `Text` 事件的内容。一期本地 API 层不打印请求体——这是**必须保持**的性质。
- 桌面端 WebView 进程以提权身份运行（一期铁律，不变）。
- **守护进程开始解析被控侧 QUIC 流上的帧**（见 §4.3：守护进程只搬字节）。
- **旧版本对端收到新帧类型时会话中断**（见 §4.5：新帧类型只在能力协商通过后才允许出现）。
- 硬编码失败时崩溃或黑屏：必须无缝回落到软编。
- 锁屏 → 解锁过程中会话断开或画面冻结超过 1 秒。

### 一期反目标的**松绑**

一期写着「守护进程里出现任何抓屏 / 注入代码」是反目标。本篇**有条件松绑**：

- `meshlinkd` **本体**（tokio 运行时、链路层、IP 隧道、本地 API、被控侧桥）仍然**一行抓屏 / 注入代码都没有**，被控侧桥仍然**不解帧**。
- 抓屏 / 注入代码只存在于 **`meshlinkd.exe` 的 `secure-desktop-helper` 子命令**里：它是被 `CreateProcessAsUser` 拉起的**独立进程**，与守护进程本体只经一条本机命名管道通信。
- 理由：① 代码隔离；② 权限最小化（helper 生命周期跟着会话走）；③ 可执行文件在受保护路径。

## 2. 原型验证结论（已实测，2026-11-28）

在本机（HOME-PC，Windows，锁屏态）用一次性原型验证了整条特权链路：

| 环节 | 结果 |
| --- | --- |
| `meshlinkd` 以 LocalSystem 跑在 Session 0，`WTSGetActiveConsoleSessionId()` = 1 | ✓ |
| `OpenProcessToken` + `DuplicateTokenEx(TokenPrimary)` + `SetTokenInformation(TokenSessionId)` | ✓ **必须带 `TOKEN_ADJUST_DEFAULT`**，缺了就是 `0x80070005` |
| `CreateProcessAsUser` + `STARTUPINFO.lpDesktop = "winsta0\\Winlogon"` | ✓ helper 跑在 Session 1、输入桌面 `Winlogon` |
| helper `OpenInputDesktop` + `SetThreadDesktop` + GDI `BitBlt` | ✓ 抓到 2560×1440 的真实登录界面 |
| `SendInput(KEYEVENTF_UNICODE)` | 原型实现了但**未实测**（会真的敲进登录框）——**列为真机验收第一项** |

**三个实测事实，决定了状态机的设计**：

- **守护进程（Session 0）`OpenInputDesktop` 拿到的是 Session 0 自己的桌面**，看不到用户会话的 `Winlogon`。跨会话可靠的只有 **WTS 会话状态**（`WTSQuerySessionInformation(WTSSessionInfoEx).SessionFlags`）。输入桌面名只能在 **Session 1 内的进程**（即 helper）里查。
- 普通用户进程在锁屏期间 `OpenInputDesktop` 拿到的仍是 `Default`，而 WTS 已报 `WTS_SESSIONSTATE_LOCK`。**单一信号不可靠**。
- 锁屏有**两个阶段**：LockApp 画面在 `Default` 桌面（桌面端 DXGI 仍能抓到、普通注入仍有效），LogonUI 的密码框在 `Winlogon` 桌面（必须 helper）。

## 3. 方案选择

### 3.1 锁屏解锁：谁进 Winlogon

| 方案 | 做法 | 取舍 |
| --- | --- | --- |
| **A. `meshlinkd` 拉起独立 helper，桌面端分流**（**采纳**） | 守护进程用 SYSTEM token 改 SessionId 起一个 `meshlinkd secure-desktop-helper` 到用户会话；helper 只抓屏 + 注入；帧与输入经守护进程**字节透明**地桥给桌面端；编码仍在桌面端 | 守护进程本体零改动风险；被控侧桥不解帧；helper 生命周期跟会话走 |
| B. 桌面端自己提权 | 桌面端请求 UAC 提权后再 `CreateProcessAsUser` | 违反「桌面端不提权」铁律；UAC 弹窗会出现在被控端屏幕上 |
| C. 被控端全程在 SYSTEM 下跑 | 抓屏 + 编码 + 注入都做成 SYSTEM 服务 | 违反一期反目标；WebView 提权风险；改动面巨大 |

**为什么编码不放在 helper 里**：helper 是 SYSTEM 进程，代码越少越好；硬编要 D3D11 设备，在用户进程里初始化更稳。

**为什么 helper 不直接连桌面端、要经守护进程中转**：helper 的通道不能让普通用户进程连（否则本机任何进程都能往 Winlogon 桌面注入按键）。守护进程做管道 server（ACL 只给 SYSTEM），再经一条 `role=secure` 的回环桥把字节搬给桌面端——与一期 `role=control` / 桥连接同一套令牌握手机制。

### 3.2 硬编码：API 路线

| 方案 | 做法 | 取舍 |
| --- | --- | --- |
| **A. `windows` crate 直接调 Media Foundation MFT**（**采纳**） | `MFTEnumEx(MFT_ENUM_FLAG_HARDWARE)` 枚举厂商硬编 MFT（Intel QSV / NVIDIA NVENC / AMD AMF 走同一个 API），异步事件驱动 | 零新增运行时（MF 是系统组件）、零新增 crate（`windows` 已在用，只加 feature）；要自己处理异步 MFT 的事件循环 |
| B. FFmpeg（`ffmpeg-next`）的 `h264_mf` / `h264_qsv` / `h264_nvenc` | 封装好，但 `ffmpeg-next-sys` 要 bindgen 找系统 FFmpeg | **要用户装 FFmpeg**（违反硬约束）；+30–50 MB；许可传染 |
| C. GStreamer 的 `mediafoundation` 插件 | `mfh264enc` | **要用户装 GStreamer runtime**（+50 MB）；Rust 侧没有该插件的绑定 |
| D. `moq-video` crate | 它的 `encode/backend/mediafoundation.rs` 就是我们要的东西 | 依赖树灾难（wgpu + moq 栈 + 14 个直接依赖）。**只读源码当参考（MIT / Apache-2.0），不依赖** |

**调研确认的事实**：

- **没有现成的 MF 绑定 crate**（`media-foundation` / `mediafoundation-rs` 等在 crates.io 全部不存在）。
- 最小 feature 集：`Win32_Media_MediaFoundation` + `Win32_System_Ole` + `Win32_System_Variant`（`Win32_System_Com` 已有）。`eAVEncH264VProfile*`、`CODECAPI_AVEnc*`、`ICodecAPI`、`MFVideoFormat_NV12` **全在 `Win32_Media_MediaFoundation` 模块里**。
- MFT 输出就是 **Annex-B、SPS/PPS 内联在每个 IDR 前** → 前端 `KeyframeGate` / `findSps` 不用改。
- FFmpeg 的 `h264_mf` 与 Chromium 的 `MediaFoundationVideoEncodeAccelerator` 走的是同一条路径：**Intel 在同一 MFT 上改分辨率后第一帧报 `0x80004005`，必须先 `MFT_MESSAGE_COMMAND_FLUSH`**；**AMD 的 H.264 MFT 在 Chromium 里被默认禁用**。

### 3.3 分辨率策略：在哪一层缩放

| 策略 | 含义 | 实现 |
| --- | --- | --- |
| `follow_viewer`（跟随主控窗口） | 被控端按主控端**视频内容区**（letterbox 内）的像素尺寸 × DPR 编码，主控端 1:1 显示 | 主控端内容区 resize 时 200 ms 去抖后发 `SetDisplay`；被控端编码前缩放到该尺寸 |
| `follow_host`（跟随被控端） | 被控端按显示器原始分辨率编码（上限受码率档位与编码器能力约束） | 一期现状 |
| `custom`（自定义） | 用户选一个固定档位（1280×720 / 1920×1080 / 2560×1440 / 3840×2160） | 工具栏下拉 |

**`viewer_w/h` 必须取视频内容区而不是外框**：取外框会「改尺寸 → 改宽高比 → letterbox 重算 → 再改尺寸」自激振荡。

这是**编码尺寸**的选择，不改被控端显示器模式。改显示器模式是独立的第 6 项目标（§4.8），默认关闭。

## 4. 架构

### 4.1 进程拓扑（Windows）

```text
┌──────────────── 主控端 ────────────────┐        ┌──────────────── 被控端 ────────────────────────┐
│ 桌面端（Web / 安卓本期不做新功能）       │        │                                               │
│  ┌──────────────┐                      │        │  meshlinkd.exe（SYSTEM，Session 0）            │
│  │ 页面 + 解码   │                      │        │   ├─ 链路层 / 隧道 / 本地 API（不变）          │
│  │ 输入采集      │──┐                   │  QUIC  │   ├─ desktop/host.rs（桥，**仍不解帧**）       │
│  │ 解锁输入框    │  │                   │◄──────►│   └─ desktop/secure.rs（**新**）              │
│  └──────────────┘  │                   │ 0x04   │        ├─ 桌面端登记时记下它的会话 ID           │
│          ┌─────────┴──────────┐        │        │        ├─ 会话开始 → 拉 helper（Job Object）   │
│          │ 守护进程（主控侧）   │        │        │        ├─ 命名管道 server（ACL：SY + BA）      │
│          │  FrameHub / 帧端口  │        │        │        └─ 管道 ⇄ role=secure 桥：**字节透明**  │
│          └────────────────────┘        │        │                                               │
└────────────────────────────────────────┘        │  meshlink-desktop.exe（用户，Session 1）        │
                                                  │   ├─ desktop_host/host.rs：**帧来源 / 输入路由**  │
                                                  │   │   两个状态（Normal / SecureOn）             │
                                                  │   ├─ desktop_host/encoder/mf.rs（**新** MFT）   │
                                                  │   └─ desktop_host/display_mode.rs（**新**）     │
                                                  │                                               │
                                                  │  meshlinkd.exe secure-desktop-helper（SYSTEM， │
                                                  │    Session 1；lpDesktop=Winlogon）（按需起）   │
                                                  │   └─ 只做：探测输入桌面 + GDI 抓屏 + SendInput  │
                                                  └───────────────────────────────────────────────┘
```

### 4.2 桌面状态机（被控端）

**三态**（全文统一，`SecureState` 的取值就是它）：

| 状态 | 值 | 输入桌面 | 帧来源 | 输入去向 |
| --- | --- | --- | --- | --- |
| `Normal` | 0 | `Default` | 桌面端 DXGI（一期） | 桌面端本地注入（一期） |
| `LockApp` | 1 | `Default`（LockApp 画面） | 桌面端 DXGI（**不变**） | 桌面端本地注入（**不变**；敲一下进密码框） |
| `LogonUi` | 2 | `Winlogon` | **helper GDI** | **helper 注入** |
| `Consent` | 3 | `Winlogon`（UAC 同意框） | **helper GDI** | **helper 注入** |

**探测者 = helper**（它在 Session 1，`OpenInputDesktop` 可靠；守护进程在 Session 0 看不到用户会话的桌面）。helper 每 200 ms 探测一次，状态**变化时**发一帧 `SecureState` 给桌面端。

```text
classify(input_desktop: Result<String, u32>, wts_locked: Option<bool>) -> SecureState
  input_desktop == "Winlogon"                           → LogonUi（或 Consent，按 LogonUI.exe 是否在该会话；见下）
  input_desktop == "Default" && wts_locked == Some(true) → LockApp
  input_desktop == "Default"                             → Normal
  OpenInputDesktop 返回 ERROR_ACCESS_DENIED              → LogonUi（Winlogon 活跃时连读都拒）
  其它                                                    → 保持上一状态（不抖动）
```

`LogonUi` 与 `Consent` 的区分：helper 枚举自己会话的进程，`LogonUI.exe` 在跑 → `LogonUi`；否则 `Consent.exe` 在跑 → `Consent`。两者帧来源与输入去向相同，区分只为 UI 状态条。

**WTS 锁状态的来源**：helper 自己调 `WTSQuerySessionInformationW(自己的会话 ID, WTSSessionInfoEx)`——不需要守护进程代查。

**`LockApp` 为什么不切 helper**：LockApp 跑在 `Default` 桌面，桌面端 DXGI 照常抓、`SendInput` 照常生效；切 helper 只会多一跳本地拷贝。

### 4.3 helper 与守护进程的通道

- **守护进程是 server**：`CreateNamedPipeW` 带 **`FILE_FLAG_FIRST_PIPE_INSTANCE`**（防本地抢占：否则攻击者先建同名管道冒充守护进程），ACL `D:(A;;GA;;;SY)(A;;GA;;;BA)`。helper 是唯一 client。
- **管道名** `\\.\pipe\meshlink-secure-desktop-<session>-<hex32>`，随机后缀由守护进程生成。
- **握手**：守护进程生成一次性 challenge（32 字节随机），随命令行传给 helper；helper 连上后首行回显 challenge，对不上守护进程立刻关管道。
- **管道协议**：帧 = `[u32 len][u8 type][payload]`，**与 QUIC 帧协议同构但编号独立**（见 §4.5 两张表）。**没有 `MAX_FRAME` 的 16 MiB 上限**（helper 按编码尺寸抓，正常不会超；上限放到 64 MiB）。

| 管道帧 | 方向 | 负载 |
| --- | --- | --- |
| `RawFrame = 0x10` | helper → 守护进程 → 桌面端 | `[u32 w][u32 h][u32 stride][BGRA…]` |
| `SecureState = 0x11` | helper → 守护进程 → 桌面端 | `[u8 state]` |
| `Input = 0x05` | 桌面端 → 守护进程 → helper | **与 QUIC Input 的负载逐字节相同** |
| `SetCaptureSize = 0x12` | 桌面端 → 守护进程 → helper | `[u32 w][u32 h][u32 monitor_id]`（helper 按这个尺寸抓 / 裁剪） |
| `Stop = 0x13` | 守护进程 → helper | 空 |

- **守护进程在管道上的角色**：把管道字节**原样**接到一条 `role=secure` 的回环桥连接上（与一期 `bridge_quic_and_tcp` 同样的双向 `copy`），自己一个字节都不解。
- **桌面端是唯一的分流点**：
  - 读 `SecureState` → 切换帧来源与输入路由。
  - `LogonUi` / `Consent` 期间：**所有**输入（键鼠 + `Text`）经 `role=secure` 连接发给 helper，桌面端**不本地注入**（二选一，不是「同时」）。
  - `Normal` / `LockApp` 期间：输入本地注入（一期），不进管道。

### 4.4 helper 的生命周期

| 时机 | 动作 |
| --- | --- |
| **会话开始**（`HelloAck` 发出） | 守护进程拉 helper（不是「探测到锁屏才拉」：冷启动 300–800 ms，会违反「冻结 ≤ 1 s」的反目标） |
| helper 起在哪个会话 | **桌面端登记时上报的会话 ID**（桌面端自己 `ProcessIdToSessionId(GetCurrentProcessId())`，经 `register_host` 的 caps 传给守护进程）。**不用** `WTSGetActiveConsoleSessionId()`：快速用户切换时两者不是同一个 |
| 会话结束（`End` / 超时 / 桌面端下线 / 守护进程退出） | 守护进程发 `Stop` 并关管道；helper 是 **Job Object**（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）成员，守护进程挂了它一起死 |
| helper 自己崩了 | 守护进程 2 秒内重拉（最多 3 次，间隔 1 s）；仍失败则 `SecureState` 不再变化，主控端停在最后一帧并显示「无法进入登录界面」 |
| 没有被控宿主 | 不拉 helper |

**多显示器**：`SetCaptureSize` 带 `monitor_id`，helper 抓 Winlogon 桌面上对应显示器的矩形（GDI 拿到的是整个虚拟桌面，要按 `MonitorInfo{x,y,w,h}` 裁剪）。

### 4.5 帧协议增量与能力协商

**能力协商（必须先做，否则新帧类型会拆掉所有旧版本会话）**：一期 `FrameType::from_u8` 对未知类型是 `Err` → 老对端 `read_frame` 失败 → **会话直接结束**（不是回 `End{unsupported}`）。

`Hello` 新增：

```rust
/// 能力位（bitmask）。0 = 一期（没有任何新能力）。
pub caps: u32,
```

| 位 | 能力 | 有了它才允许出现的帧 |
| --- | --- | --- |
| `0x01` | `secure_desktop`（锁屏 / UAC） | `SecureState` |
| `0x02` | `set_display`（会话中改尺寸 / 帧率 / 码率） | `SetDisplay`、`SetDisplayAck` |
| `0x04` | `display_mode`（改被控端显示模式） | `DisplayModeList`、`SetDisplayMode` |

**规则**：被控端只发**主控端 `caps` 里声明了的**帧类型；主控端只发**被控端 `HelloAck.caps` 里声明了的**帧类型。`caps = 0` 的老主控端 ← 新被控端：行为与一期完全一致（不发 `SecureState`，锁屏时就是一期的「停在最后一帧 + 状态条」）。

`Hello` 其余新字段（全部 `#[serde(default)]`）：`scale_mode: String`（`follow_viewer` / `follow_host` / `custom`，空 = `follow_host`）、`viewer_w: u32`、`viewer_h: u32`、`prefer_hw: bool`。

`HelloAck` 新增：`caps: u32`、`max_fps: u32`（编码器与显示器刷新率共同约束的**上限**；已有的 `fps` 是本次会话**实际生效值**）。`encoder` 字段的值扩为 `"hw-mft:<厂商名>"` / `"openh264"`。

**QUIC 流上的新帧类型**（`FrameType`，一期 0x01–0x08 不变）：

| 类型 | 值 | 方向 | 需要的能力 | 负载 |
| --- | --- | --- | --- | --- |
| `SecureState` | 0x09 | 被控 → 主控 | `secure_desktop` | `[u8 state]`（§4.2 的 0–3） |
| `SetDisplay` | 0x0A | 主控 → 被控 | `set_display` | JSON `{ scale_mode, w, h, fps, bitrate_kbps }` |
| `SetDisplayAck` | 0x0B | 被控 → 主控 | `set_display` | JSON `{ w, h, fps, bitrate_kbps, encoder }`（实际生效值） |
| `DisplayModeList` | 0x0C | 被控 → 主控 | `display_mode` | JSON `[{ w, h, fps }]`（`fps` = 刷新率） |
| `SetDisplayMode` | 0x0D | 主控 → 被控 | `display_mode` | JSON `{ w, h, fps }` 或 `{ restore: true }` |

**管道私有帧**（§4.3 的表，编号独立，**不进 QUIC**）：`RawFrame 0x10`、`SecureState 0x11`、`Input 0x05`（负载同线上）、`SetCaptureSize 0x12`、`Stop 0x13`。桌面端把管道的 `SecureState(0x11)` 翻译成线上的 `SecureState(0x09)`。

**`InputKind` 新增**：`Sas = 0x06`（空负载；本篇被控端回 `End{unsupported}`）、`Clipboard = 0x07`（预留不实现）。

### 4.6 分辨率与帧率的协商

```text
主控端 Hello{caps, scale_mode, viewer_w/h, max_fps, bitrate_kbps, prefer_hw}
      │
      ▼
被控端 merge_hello_v2(hello, screen = monitors[hello.monitor], caps = EncoderCaps):
      目标尺寸 = 按 scale_mode：
         follow_viewer → 等比缩到 ≤ viewer_w × viewer_h（对齐偶数，下限 960×540）
         follow_host   → screen 的原始尺寸
         custom        → hello.max_w × hello.max_h
      再夹：≤ encoder_caps.max_pixels（硬编 3840×2160；软编 1920×1080）
      再夹：≤ encode_size_cap(bitrate_kbps)               ← 一期的「码率 → 尺寸上限」，保留
      若 hello.bitrate_kbps == 0：bitrate = bitrate_for(尺寸, fps)  ← 下面的公式
      fps = min(hello.max_fps, encoder_caps.max_fps, 显示器刷新率)
```

**方向是单向的**：用户给了码率 → 码率夹尺寸（一期）；没给 → 尺寸定码率。不会成环。

**码率公式**（借 crossdesk 的 `coefficient × pixels × √(fps/30)`，系数 **0.0027 kbps / 像素**；与一期 `DEFAULT_BITRATE_KBPS = 8000`（1080p ≈ 7.96 Mbps）一致）：

`bitrate_kbps = 0.0027 × w × h × sqrt(fps / 30)`

验算：1920 × 1080 × 0.0027 = 5599 → × √1 = 5.6 Mbps @30；× √2 = 7.9 Mbps @60。4K @60 = 3840 × 2160 × 0.0027 × √2 ≈ 31 Mbps。

**分辨率档位**（`RESOLUTION_STEPS`，与 crossdesk 相同；`follow_viewer` 缩放后取最接近的档位再夹到内容区）：
`320×180 · 480×270 · 640×360 · 960×540 · 1280×720 · 1920×1080 · 2560×1440 · 3840×2160`

**会话中切换**：`SetDisplay` → 被控端 `merge` → 编码器重建（尺寸或 fps 变）或只改码率 → 回 `SetDisplayAck` → 下一帧是关键帧。主控端收到 `Ack` 后用新尺寸等下一个带 SPS 的关键帧重配解码器（走 `KeyframeGate`）。

**锁屏 ↔ 解锁的隐式尺寸变化**：helper 按 `SetCaptureSize` 抓（= 当前编码尺寸），所以 LogonUi 态的帧尺寸与 Normal 态**一致**，编码器不重建。若用户在 LogonUi 态改了策略，走上面的 `SetDisplay` 路径，桌面端同步发新的 `SetCaptureSize` 给 helper。

### 4.7 硬编码（Windows）

**输入路径：CPU BGRA → NV12**（不是零拷贝）。理由：CPU 转换 1080p ≈ 0.3 ms，相比软编 57 ms 是两个数量级；GPU 零拷贝要 Video Processor + 双显卡对齐 + 逐厂商实测，收益只有 0.3 ms。**零拷贝留作后续优化。**

一期 `bgra_to_i420_scaled` 产的是平面 I420，**不能直接复用**：新增 `bgra_to_nv12_scaled`（同一套 BT.601 limited range 定点系数，第二个平面写交错的 UV）。`Encoder` trait 的输入改成 `enum PixelFormat { I420, Nv12 }` 或在 `YuvFrame` 上带格式标记——**trait 要改**，OpenH264 适配器收 NV12 时自己交错还原（或仍喂 I420：工厂按编码器选转换函数）。

#### 生命周期（`desktop_host/encoder/mf.rs`，Windows-only）

```text
专用 OS 线程（COM apartment 平衡；GetEvent 阻塞不碰 tokio worker）
  │
  ├─ MFStartup(MF_VERSION, MFSTARTUP_FULL)        进程级一次
  ├─ MFTEnumEx(HARDWARE | SORTANDFILTER, NV12 → H264)
  │    遍历 IMFActivate::ActivateObject::<IMFTransform>()，CoTaskMemFree 数组
  │    按 **激活对象**的 MFT_CODEC_MERIT_Attribute 选最高的；记录 MFT_ENUM_ADAPTER_LUID
  ├─ 读 MF_TRANSFORM_ASYNC，为 TRUE → transform.GetAttributes().SetUINT32(MF_TRANSFORM_ASYNC_UNLOCK, 1)   ← 必须最先
  ├─ cast::<IMFMediaEventGenerator>() / cast::<ICodecAPI>()
  ├─ ICodecAPI::SetValue（SetOutputType 之前；之后改会被忽略）：
  │     AVLowLatencyMode = true
  │     AVEncCommonRateControlMode = CBR
  │     AVEncCommonMeanBitRate = bps（bit/s）
  │     AVEncCommonBufferSize = bps / 8 × 1（**字节**；Intel 的默认值异常大，必须显式设；厂商语义以真机为准）
  │     AVEncMPVGOPSize = 2 × fps（与一期 KEYFRAME_INTERVAL_MS = 2000 对齐）
  │     AVEncMPVDefaultBPictureCount = 0          ← 低延迟必须
  ├─ 输出类型（先 output 再 input）：
  │     MF_MT_SUBTYPE = H264、MF_MT_MPEG2_PROFILE = eAVEncH264VProfile_Base(66)
  │     MF_MT_MPEG2_LEVEL = level_for(w, h, fps)   ← 下表
  │     MF_MT_FRAME_SIZE = (w << 32) | h           ← 高 32 位是宽
  │     MF_MT_FRAME_RATE = (fps << 32) | 1、MF_MT_INTERLACE_MODE = Progressive
  │     MF_MT_VIDEO_NOMINAL_RANGE = MFVideoNominalRange_16_235   ← 与一期 limited range 一致
  ├─ SetOutputType 成功后 GetBlob(MF_MT_MPEG_SEQUENCE_HEADER)   ← 可选加速，不作唯一来源
  ├─ 输入类型：NV12 + 同样的尺寸 / 帧率
  ├─ ProcessMessage(NOTIFY_BEGIN_STREAMING) → (NOTIFY_START_OF_STREAM)
  └─ 事件循环：GetEvent(0) 阻塞
        METransformNeedInput    → ProcessInput（MF_E_NOTACCEPTING = 队列满，回去等，不是错）
        METransformHaveOutput   → ProcessOutput（MF_E_TRANSFORM_STREAM_CHANGE → 重设输出类型）
                                  MF_E_TRANSFORM_NEED_MORE_INPUT → 回去等
        METransformDrainComplete → 排空结束
```

**H.264 Level 表**（`level_for`；Baseline + Level > 3.1 不是规范里常见的组合，**列为真机验证项**，失败则退回 High profile + 修 `parseSps` 的 scaling list 跳过）：

| 尺寸 @ fps | Level |
| --- | --- |
| 1080p @ 30 | 4.0 |
| 1080p @ 60 | 4.2 |
| 1440p @ 30 | 5.0 |
| 1440p @ 60 | 5.1 |
| 4K @ 30 | 5.1 |
| 4K @ 60 | 5.2 |
| 任何 @ 144 | **不支持**（需 Level 6.x，消费级 MFT 不做）——`encoder_caps.max_fps = 60`，144 档位置灰 |

#### 帧进帧出

- **输入样本**：`MFCreateMemoryBuffer(w*h*3/2)` → `Lock` → Y 平面 `w*h` 字节 + UV 交错 `w*h/2` 字节（**无 padding，stride = w**，宽必须偶数）→ `SetCurrentLength` → `MFCreateSample` + `AddBuffer` + `SetSampleTime/Duration`。
- **输出**：`sample.ConvertToContiguousBuffer()` → 字节；`MFSampleExtension_CleanPoint` 判关键帧，**同时扫 NAL 确认 SPS/PPS 内联**。一个 sample = 一个 AU = 前端一个 chunk。
- **包成一期 `Video` 帧的负载**（`[u64 pts_us][u8 flags][Annex-B]`），帧端口与前端**完全不改**。

#### Profile：**Baseline（66）**

前端 `parseSps()` 遇到 `seq_scaling_matrix_present_flag = 1` 会返回 `null` → 回退 `FALLBACK_CODEC` → 与码流对不上 → 黑屏。Baseline 永远不带 scaling matrix。**顺手修前端两处作为兜底**：① `parseSps()` 补 scaling list 跳过；② `FALLBACK_CODEC` 按分辨率查 Level。

#### 动态参数

| 操作 | 做法 |
| --- | --- |
| 改码率 | `CODECAPI_AVEncCommonMeanBitRate` 直接改（Win8+ 编码中可改，**不重建**）；同步改 `AVEncCommonBufferSize` |
| 强制关键帧 | `CODECAPI_AVEncVideoForceKeyFrame = 1`，**下一帧出 IDR 后立刻置回 0** |
| 改帧率 / 改分辨率 | **都要重设类型**：先 `MFT_MESSAGE_COMMAND_FLUSH` → 重设输入 / 输出类型 → Intel 上首帧可能仍报 `0x80004005` → 退化为销毁重建 MFT。改帧率没有「只改送帧节拍」的捷径（`MF_MT_FRAME_RATE` 是类型的一部分）|

#### 硬编下的码率降级（与一期 `control::decide` 的关系）

`decide` 返回的 `qp` 对 MFT **没有直接语义**（MFT 是 CBR 均码率）。映射：**`qp` → 目标码率缩放**，`bitrate_scale = 2^(-(qp - QP_START) / 6)`（QP 每涨 6，码率减半——与软编的 QP 语义对齐）。`decide` 的帧率降级（连续 3 次拥塞 → fps 减半）对硬编照常生效（走上面的「重设类型」）。`degrade_preference`（保帧率 / 保分辨率 / 平衡）本篇**不做 UI**，内部固定为「保分辨率、先降 fps 再降码率」（= 一期策略）。

#### 兜底（用户无感）

| 情形 | 处理 |
| --- | --- |
| `MFTEnumEx` 枚举不到硬编 | `platform_encoder()` 回 OpenH264，`HelloAck.encoder = "openh264"` |
| 初始化任一步失败 | 同上，日志 info 记原因 |
| 运行中 `MEError` / `ProcessInput` 连续失败 ≥ 5 次 | 销毁 MFT → 换 OpenH264 重建 → 强制关键帧（会话级降级，日志 warn）。**主控端不用重配解码器**：都是 Baseline，Level 只会更低 |
| 首 3 帧在 **2 秒**内没产出 | 同上（冷启动 MFT 可能慢，1 秒会误判）|
| 硬编并发数已满（Intel 消费级 2–3 路） | 进程级计数器，超出走软编 |

#### 编码器能力（`EncoderCaps`）

| 编码器 | `max_pixels` | `max_fps` |
| --- | --- | --- |
| MFT 硬编（Intel / NVIDIA） | 3840×2160 | 60（∩ 显示器刷新率）|
| OpenH264 软编 | 1920×1080（一期实测 1440p 只有 14 fps，够不上 30）| 30 |

**AMD**：MFT 这条路上是弱势方（Chromium 默认禁用）。枚举到的 AMD MFT 会尝试，首帧失败就降级软编。

### 4.8 被控端显示模式切换

- **枚举**：桌面端 `EnumDisplaySettingsExW` → `DisplayModeList`（会话开始且主控端有 `display_mode` 能力时发一次）。
- **切换**：主控端 `SetDisplayMode{w,h,fps}` → 桌面端先 `ChangeDisplaySettingsExW(CDS_TEST)` 试，再 `CDS_SET`；成功后 DXGI 复制对象会 `DXGI_ERROR_ACCESS_LOST`，走现有的 `recreate_duplication`。
- **谁记原模式**：**守护进程**在会话开始时记下（`EnumDisplaySettings` 的当前值）；**桌面端**执行切换。
- **恢复的两层保险**：桌面端会话结束（`End` / Drop）时恢复；桌面端崩了 → 守护进程在 `host_gone` 时自己调 `ChangeDisplaySettingsExW` 恢复（这是守护进程本体唯一的一处「改显示设置」，不涉及抓屏 / 注入）。
- **默认关闭**：工具栏显式开关；被控端屏幕会闪一下。

## 5. 模块与文件清单

| 位置 | 文件 | 内容 |
| --- | --- | --- |
| core | `desktop/frame.rs` | `FrameType` 新增 0x09–0x0D；`InputKind` 新增 0x06 / 0x07；6 个新帧类型的 `encode_*` / `decode_*`；`CAP_SECURE_DESKTOP` / `CAP_SET_DISPLAY` / `CAP_DISPLAY_MODE` 常量 |
| core | `desktop/negotiate.rs` | `Hello.caps/scale_mode/viewer_w/viewer_h/prefer_hw`、`HelloAck.caps/max_fps`、`merge_hello_v2`、`EncoderCaps`、`bitrate_for`、`level_for`、`RESOLUTION_STEPS` |
| core | `desktop/secure.rs`（新，纯函数） | `SecureState` 枚举、`classify(input_desktop, wts_locked, logonui_running, consent_running) -> Option<SecureState>`（`None` = 保持上一状态）|
| core | `desktop/control.rs` | `qp_to_bitrate_scale(qp)` |
| daemon | `desktop/secure.rs`（新） | 拉_helper（`CreateSessionSystemToken` + `CreateProcessAsUser` + Job Object）、命名管道 server、管道 ⇄ `role=secure` 桥的字节拷贝 |
| daemon | `desktop/secure/{probe,helper}.rs`（新，Windows-only） | `probe`：`OpenInputDesktop` / WTS / 进程枚举；`helper`：管道 client + GDI 抓屏（含指针 `GetCursorInfo` + `DrawIconEx`）+ 注入 |
| daemon | `desktop/host.rs` | `HostRegistration` 加 `session_id`；`accept_bridges` 认 `role=secure`；会话结束时 `Stop` helper |
| daemon | `main.rs` | 子命令 `secure-desktop-helper --pipe <name> --challenge <hex> --session <id>` |
| daemon | `desktop/host.rs`（主控侧无关）/ `desktop/viewer.rs` | 主控侧 `pump_frames` 把 `SecureState` / `SetDisplayAck` / `DisplayModeList` 也 publish 到 FrameHub（现在只 publish `Video` / `Heartbeat` / `End`） |
| daemon | `Cargo.toml` | 新增 `windows` crate（feature：`Win32_Foundation` `Win32_Security` `Win32_System_Threading` `Win32_System_RemoteDesktop` `Win32_System_StationsAndDesktops` `Win32_System_ProcessStatus` `Win32_Graphics_Gdi` `Win32_UI_WindowsAndMessaging` `Win32_UI_Input_KeyboardAndMouse` `Win32_System_Pipes`）—— 守护进程第一次有平台代码，只在 `secure/` 子模块里 |
| desktop | `desktop_host/encoder/mf.rs`（新，Windows-only） | MFT H.264 硬编：专用线程 + 事件循环 |
| desktop | `desktop_host/encoder/mod.rs` | `Encoder` trait 改输入格式、扩 `caps()` / `force_key()` / `set_fps()`；工厂 `pick_encoder(prefer_hw)`；进程级硬编并发计数；`bgra_to_nv12_scaled` |
| desktop | `desktop_host/secure.rs`（新） | `role=secure` 连接的客户端：读 `RawFrame` / `SecureState`，写 `Input` / `SetCaptureSize`；**复用一期 `Capturer` trait**（给 `WindowsCapturer` 加一个 `SecureSource` 兄弟实现，不另起 trait） |
| desktop | `desktop_host/host.rs` | 两个状态（帧来源 / 输入路由）；处理 `SetDisplay`；管道 `SecureState(0x11)` → 线上 `SecureState(0x09)` |
| desktop | `desktop_host/register.rs` | 登记时上报会话 ID；会话认领后连 `role=secure` |
| desktop | `desktop_host/display_mode.rs`（新） | `EnumDisplaySettings` / `ChangeDisplaySettings` 封装 + 恢复 |
| desktop | `desktop_view.rs` | 主控侧：发 `SetDisplay` / `SetDisplayMode`，收 `SecureState` / `SetDisplayAck` / `DisplayModeList` → Tauri 事件 |
| desktop | `commands.rs` | 新命令：`remote_desktop_set_display` / `remote_desktop_set_display_mode` |
| ui | `api/types.ts` | `ScaleMode`、`RemoteDesktopOpenInput.caps/scale_mode/viewer_w/h/fps/bitrate_kbps`、`SecureState` |
| ui | `api/video.ts` | `parseSps` 补 scaling list 跳过；`FALLBACK_CODEC` 按分辨率查 Level |
| ui | `components/RemoteToolbar.vue` | 分辨率策略 / 帧率 / 码率下拉（由 `HelloAck.max_fps` 驱动置灰）、硬编标识、锁屏状态条（`LockApp` / `LogonUi` / `Consent` 三种文案）、显示模式开关 |
| ui | `components/RemoteUnlock.vue`（新） | 登录界面的密码输入框（`Text` 事件 + 回车；`type=password`、发送后清空）|
| ui | `pages/RemoteDesktopPage.vue` | `follow_viewer` 的内容区 resize 去抖；`SecureState` = `LogonUi` 时弹 `RemoteUnlock` **并把键盘焦点给它**（普通 `Key` 事件不再发）；`Consent` 时显示 UAC 状态条 |
| ui | `stores/remote.ts` | `scaleMode` / `fps` / `bitrate` / `allowUnlock` 持久化（localStorage）；`setDisplay()` |
| ui | `bridge.ts` + `apps/desktop/src/bridge.ts` | `remoteDesktopSetDisplay` / `remoteDesktopSetDisplayMode` / `onRemoteState` |
| Web / 安卓 | — | **本期不做新功能**：`caps = 0` 发 Hello，行为同一期 |

## 6. 安全

- **远程解锁的权限模型**（用户决定：默认允许，可关）：被控端桌面端设置里有「允许远程解锁」开关，**默认开**；关掉时 `HelloAck.caps` 不带 `secure_desktop`，锁屏后主控端只能看一期的「最后一帧 + 状态条」。**被控端解锁成功后在托盘 / 悬浮条常驻提示「已由 <主控端> 远程解锁」**。
- **UAC 确认**（用户决定：允许）：`Consent` 态与 `LogonUi` 态在主控端 UI 上用不同的状态条文案，被控端悬浮条同步显示。
- **管道安全**：安全性来自 **ACL**（`SY` + `BA`）而非管道名；随机后缀只防「猜名字」。`FILE_FLAG_FIRST_PIPE_INSTANCE` 防「抢占同名管道」。challenge 回显证明对面确实是拉起自己的守护进程。**命令行对同会话的普通用户进程是可读的**（`NtQueryInformationProcess` → PEB），所以 challenge 只能证明身份、不能当密钥；真正的边界是 ACL。
- **`Text` 不落日志**：`inject` 路径、本地 API、管道三处都只记长度；前端 input 框 `autocomplete=off`，发送后清空。
- **探测误判的方向是安全的**：把 `Normal` 误判成 `LogonUi` 只是把输入多发了一份给 helper（它注入到 `Default` 桌面与本地注入等价）；反过来（锁屏了却没切）是一期现状。
- **显示模式切换**由桌面端（用户进程）执行，不需要特权；恢复有两层保险。

## 7. 对现有功能的影响

| 现有功能 | 影响 |
| --- | --- |
| 一期串流（正常桌面） | **不变**。`LockApp` 态帧来源与输入路由都不变 |
| 被控侧桥 | **仍不解帧**（只是多一条 `role=secure` 的字节透明连接） |
| 主控侧 `pump_frames` | 多 publish 三种帧（`SecureState` / `SetDisplayAck` / `DisplayModeList`），其余仍丢弃 |
| IP 隧道 / 链路层 | 不变 |
| 服务托管 | 不变（helper 不是服务，是 Job Object 里的子进程） |
| **旧版本对端** | `caps = 0` 协商 → 新版本**不发任何新帧类型** → 行为与一期逐字节一致 |
| 守护进程体积 | +约 300 KB（`windows` crate 的 GDI / WTS / Threading 绑定 + helper） |
| 桌面端体积 | +几十 KB（MF feature 只链接用到的符号）|
| 安装包 | **无新增运行时依赖** |

## 8. 风险与未决项

| 风险 | 缓解 |
| --- | --- |
| **`SendInput(KEYEVENTF_UNICODE)` 能否打进 LogonUI 的密码框**（原型未实测） | 真机验收第一项；不行则改扫描码（要处理键盘布局） |
| Baseline + Level > 3.1 的组合 Chromium `isConfigSupported` 是否接受（未验证） | 真机验证；失败则 High profile + 前端 scaling list 跳过 |
| Intel MFT 首帧延迟 / 偶发 `MF_E_NOTACCEPTING` | 首 3 帧 2 秒没产出就回落软编 |
| 144 fps 实际做不到 | `max_fps = 60`，144 档置灰 |
| GDI 在 4K 上 15–25 ms/帧 | 只在 LogonUi / Consent 态用；登录画面静止时走「静止不编码」 |
| `follow_viewer` 拖窗口频繁重建 | 200 ms 去抖 + 尺寸变化 < 8% 不触发 + 取内容区而非外框 |
| 显示模式切换后本地屏幕闪 | 默认关闭 |
| 快速用户切换多会话 | 会话绑定桌面端登记时的会话，不跟随控制台 |
| **未决**：SAS | 不做（改系统安全策略）|

## 9. 验证

- **单元**：`classify` 真值表（输入桌面 × WTS × LogonUI × Consent × access_denied）；`merge_hello_v2` 三策略 × 码率档位 × 编码器上限；`bitrate_for` 的 sqrt 缩放与 1080p30 = 5.6 Mbps 验算；`level_for` 全表；`qp_to_bitrate_scale`；6 个新帧类型的编解码往返；`caps = 0` 时不发新帧。
- **集成**（`desktop_e2e.rs` 扩展）：`caps` 协商 → `SetDisplay` → `Ack` 且下一帧关键帧；`caps = 0` 的主控端收到 `SecureState` **不会发生**。
- **真机**（两台 Windows）：① **锁屏 → 主控看到 LockApp → 敲一下 → LogonUi → 输密码 → 解锁 → 会话不断、画面回到桌面尺寸**；② 密码错误后能重试；③ UAC 弹窗能点「是」；④ 硬编下 1080p60 / 4K30 的 fps 统计行；⑤ `follow_viewer` 拖窗口画质跟随；⑥ 显示模式切换与恢复（含拔网线断开）；⑦ 老版本主控端连新被控端行为同一期。
- **安全审计**：grep 全仓库确认没有地方把 `Text` 负载写进日志；普通用户进程连不上 helper 管道；抢占同名管道失败（`FIRST_PIPE_INSTANCE`）。

## 10. 已决问题

| # | 问题 | 决定 |
| --- | --- | --- |
| Q1 | 远程解锁的权限 | **默认允许，被控端可关**；解锁后被控端常驻提示 |
| Q2 | UAC 确认 | **允许**；UI 上与登录界面区分 |
| Q3 | 改被控端显示模式 | **本篇一并做**；默认关闭 |
| Q4 | 密码记住 / 自动解锁 | 不做；每次手输 |
| Q5 | 144 fps | 由 `HelloAck.max_fps` 驱动，超出置灰（硬编上限 60，软编 30）|
| Q6 | 解锁后会话 | 保留 |
| Q7 | 锁屏态键盘 | 解锁只用 `Text`（Unicode，与布局无关）+ 回车；`LogonUi` 态主控端焦点给输入框，不发 `Key` |
