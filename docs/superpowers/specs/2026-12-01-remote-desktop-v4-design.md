# 串流远程桌面 v4 设计：光标独立通道、分辨率同步、界面重构

> 状态：待评审
> 日期：2026-12-01
> 前置：`docs/superpowers/specs/2026-12-01-remote-desktop-v3-design.md`（画质档位 / 质量诊断 / 隐私屏 / 断线锁屏，已实现）

## 1. 目标与差距来源

### 1.1 用户诉求

解决三条线：

1. **流畅度**：画面与光标卡顿。
2. **分辨率快捷切换**：缺「跟随被控端 / 跟随主控端」的一键快捷方式。
3. **远程界面简陋**：工具栏与会话界面不够专业。

### 1.2 meshlink 现状核实

**光标卡顿的根因**（`apps/desktop/src-tauri/src/desktop_host/windows.rs:512` 的 `cursor_update()`）：

屏幕静止时 DXGI 不出新帧（硬件光标由 DWM 单独合成），被控端只能「取上一帧底图 → 重贴光标 → 整帧走 BGRA→YUV 转换 + 编码 → 传输 → 解码 → 绘制」。光标每动一下即一整帧 1080p 的编码往返，光标越快越卡。

**拖动窗口卡顿的根因**（`packages/ui/src/pages/RemoteDesktopPage.vue:359` 的 `watchFollowSize()`）：

窗口尺寸变化超 8% 即发 `SetDisplay` → `apps/desktop/src-tauri/src/desktop_host/host.rs:834` 判定「尺寸变了」→ `rebuild_encoder()`：销毁硬编厂商 DLL 实例并重建，耗时数百毫秒至数秒，期间无画面。拖一次窗口触发多次重建。

**全屏时工具栏消失（缺陷）**（`RemoteDesktopPage.vue:694`）：

全屏调用的是 `stage.value.requestFullscreen()`，而 `RemoteToolbar` 是 stage 的兄弟节点（`RemoteDesktopPage.vue:702`），不进全屏 → 工具栏、画质诊断条、错误条全部不可见，用户在全屏内无法断开连接。

**已有的可复用能力**：

- `apps/desktop/src-tauri/src/desktop_host/display_mode.rs`：已能用 `ChangeDisplaySettingsExW` 改被控端物理显示器分辨率与刷新率，带 `CDS_TEST` 预检、原模式记录、会话结束与守护进程兜底恢复。
- `crates/meshlink-core/src/desktop/frame.rs`：已有能力位与帧类型的门控机制（`frame_allowed()`）。
- `packages/ui/src/api/quality.ts`：已有质量归因纯函数。

## 2. 路线决策

### 2.1 分阶段

| 阶段 | 名称 | 解决 | 动协议 | 依赖 |
| --- | --- | --- | --- | --- |
| A | 光标独立通道 + 低延迟管线 | 光标卡顿、画面卡顿 | 新增能力位与帧类型 | 无 |
| B | 远程界面重构 + 分辨率快捷切换 | 界面简陋、缺快捷切换 | 否 | 无（可与 A 并行） |
| C | 自适应画质（自动降质 + 恢复） | 网络差时卡 | 扩展现有 Feedback | 依赖 A 的延迟测量 |
| D | 虚拟显示器驱动 | 桌面布局跟随主控端重排 | 否 | 独立子项目（见 §7） |

阶段 D 是独立的驱动工程（有签名与工具链门槛），本设计只定义它与 A/B/C 的接口边界，不在本轮实施。

### 2.2 虚拟屏路线的取舍（已决）

三条路的对比：

| | A. 改物理屏 | B. 虚拟屏（内核驱动） | C. 纯软件 |
| --- | --- | --- | --- |
| 被控端桌面布局重排 | 会 | 会 | 不会 |
| 影响被控端本机用户 | 会 | 不会 | 不会 |
| 需要驱动签名 | 否 | 是（WHQL / EV） | 否 |
| 仓库现状 | 已有 `display_mode.rs` | 零基础（C++ + WDK） | 已有 |

**决策**：本轮走「改物理屏 + DPI 缩放」（方案 A），虚拟屏驱动另立项（§7）。

- 理由：`display_mode.rs` 已具备改物理屏的完整能力（含预检与恢复），加 DPI 缩放后即可获得「桌面布局跟随重排」的视觉效果，零签名门槛、可立即落地。
- 前提确认：被控端为专机 / 无本机用户在场，物理屏变化可接受。
- 已知缺陷：被控端本机用户的屏幕会随之变化（切模式时会短暂黑屏），会话结束自动恢复。

## 3. 阶段 A：光标独立通道与低延迟管线

### 3.1 协议

新增能力位与帧类型（老对端自动回落，行为与今天完全一致）：

```rust
// crates/meshlink-core/src/desktop/frame.rs
pub mod caps {
    pub const CURSOR_CHANNEL: u32 = 0x10;
    /// 延迟探测（Ping / Pong）—— 阶段 C 自适应画质的前提。
    pub const LATENCY_PROBE: u32 = 0x20;
    /// **ALL 保持一期到三期的四个能力位不变** —— 新能力位由各端显式声明（见下）。
    pub const ALL: u32 = SECURE_DESKTOP | SET_DISPLAY | DISPLAY_MODE | PRIVACY_SCREEN;
}

pub enum FrameType {
    // ... 既有 0x01..=0x0E ...
    /// 被控端 → 主控端：光标状态（位置 + 形状 ID + 可见性）。
    /// 需要能力位 caps::CURSOR_CHANNEL。
    CursorState = 0x0F,
    /// 被控端 → 主控端：光标形状位图（RGBA 原始像素 + 热点偏移）。
    /// 需要能力位 caps::CURSOR_CHANNEL。
    CursorShape = 0x10,
}
```

**门控必须逐帧类型加，不能靠「新增帧类型都属于某个能力位」的默认放行。**

`frame_allowed()`（`crates/meshlink-daemon/src/desktop/viewer.rs:546`）的兜底分支是 `_ => true` —— **默认放行**。而 `FrameType::from_u8()` 对未知类型返回 `Err`，老对端收到会**直接拆掉会话**（不是回 `End`）。所以新帧类型若不在 `frame_allowed()` 里显式列出，就会被发给没声明对应能力位的对端 → 会话当场断掉。

因此 `frame_allowed()` 必须补两条：

```rust
FrameType::CursorState | FrameType::CursorShape => peer_caps & caps::CURSOR_CHANNEL != 0,
FrameType::Ping | FrameType::Pong => peer_caps & caps::LATENCY_PROBE != 0,
```

**能力位不能直接加进 `caps::ALL`。** `crates/meshlink-daemon/src/app.rs:2255` 把主控端的能力位写成 `caps | caps::ALL`，无条件向对端宣称「支持全部能力」。若把 `CURSOR_CHANNEL` / `LATENCY_PROBE` 塞进 `ALL`：

- 主控端会向**老版本被控端**宣称支持光标通道与延迟探测 —— 语义不诚实；
- `crates/meshlink-daemon/tests/desktop_e2e.rs:423` 断言「一期对端的能力位必须是 0」会失败。

因此 **`caps::ALL` 保持不变**（仍是一期到三期那四个能力位），新能力位由**具体端按自己真正实现的范围**显式声明：

| 端 | 声明时机 | 声明内容 |
| --- | --- | --- |
| 主控端 | `Hello.caps`（`app.rs:2255`） | `caps::ALL | caps::CURSOR_CHANNEL | caps::LATENCY_PROBE`（本端确实实现了才加） |
| 被控端 | `HelloAck.caps`（`negotiate.rs:453`） | 同上，但按被控端实际实现声明 |

**握手后的降级行为**（能力位不匹配时必须自动回落，不能断会话）：

| 情形 | 行为 |
| --- | --- |
| 主控端有 `CURSOR_CHANNEL`，被控端没有 | 被控端不发 `CursorState`/`CursorShape` → 主控端**收不到远端校正**，只用本地预测；光标形状退化为本地系统箭头；**画面里的光标仍在**（老被控端烤进画面）→ 主控端叠加层不画，避免重影 |
| 主控端有 `LATENCY_PROBE`，被控端没有 | 主控端不发 `Ping` → 无 RTT 数据 → 阶段 C 的自适应策略降级为「只看丢帧与队列延迟」 |
| 双方都没有 | 完全走今天的行为 |

**重影防护**：主控端在收到第一个 `CursorState` 之前，**不画叠加层光标**（因为此时远端光标仍烤在画面里）；收到之后才启用叠加层。
（`crates/meshlink-daemon/src/desktop/viewer.rs:544` 的 `frame_allowed()`）：主控端未声明 `CURSOR_CHANNEL` → 被控端不发送这两个帧类型；主控端未声明 → 不解析。

**负载格式**（二进制，不用 JSON —— 高频通道）：

```text
CursorState 负载：
  [u16 x]        光标位置（被控端屏幕坐标，像素）
  [u16 y]
  [u8  shape_id] 形状编号（0 = 无形状/隐藏，1..=255 为主控端已缓存的形状）
  [u8  flags]    bit0 = 可见

CursorShape 负载：
  [u8  width]    宽度（像素）
  [u8  height]   高度（像素）
  [i8  hot_x]    热点 X（相对左上角，可为负）
  [i8  hot_y]    热点 Y
  [u8  shape_id] 形状编号（与 CursorState 对应）
  [RGBA 像素]    width * height * 4 字节，行优先
```

形状帧**只在形状变化时发送**（被控端缓存当前 shape_id，相同则不发）。典型箭头 32×32 = 4KB。

### 3.2 数据流

```text
被控端                                       主控端
Windows 合成光标 ──┬──▶ CursorShape（低频，形状变了才发）──▶ 缓存形状位图
                   │
                   └──▶ CursorState（~60Hz）──────────▶ 校正远端位置
                                                        │
本地鼠标位置 ────▶ 即时预测位置 ─────────────────────────┘（不等网络）
```

**核心设计：本地预测 + 远端校正。**

- 主控端**不等网络回包**就画光标：本地鼠标位置经 `toRemotePoint()` 换算后立即绘制在叠加层。
- 远端 `CursorState` 到达后只做位置**微调对齐**（远端窗口管理器可能有自己的光标位置）。
- 体感延迟 ≈ 0；同时远端位置不漂移。

**叠加层实现**：`RemoteVideo.vue` 内部增加第二个 canvas（叠加在视频 canvas 之上），只画光标，不参与 WebCodecs 解码。主控端本地光标形状用系统箭头（CSS `cursor`），远端形状一旦收到就用 `CursorShape` 的位图替换。

### 3.3 被控端改动

**光标通道独立于视频**：

- `windows.rs` 的 `compose()` / `compose_from_last()` / `cursor_update()` 在协商了 `CURSOR_CHANNEL` 后**不再把光标画进帧**（底图保持干净），光标位置单独从 `poll_cursor()` 取出走 `CursorState` 帧。
- 视频帧因此**不再因光标移动而重编码** → 光标卡顿的根因消除，同时视频码率下降。
- 未协商 `CURSOR_CHANNEL` 的老对端：保持现状（光标烤进画面）。

**形状提取**：

- `GetIconInfo` 的图案位图已按句柄缓存（`windows.rs` 的 `cursor_geometry`），从 GDI 位图转 RGBA 原始像素即可。
- 形状变化 = `hCursor` 句柄变化 → 触发发送。

**采集节奏**：光标以 ~60Hz 轮询（`GetCursorInfo` 很轻，不创建 GDI 对象；只有 `GetIconInfo` 创建位图，已缓存）。

### 3.4 低延迟管线调整

| 位置 | 现状 | 改成 | 理由 |
| --- | --- | --- | --- |
| `host.rs` `ENCODE_QUEUE` | 3 | 2 | 编码跟不上时丢旧帧，不累积延迟 |
| `host.rs` `IDLE_REFRESH` | 1s（静止时每秒重编一帧） | 仅在有强制请求（关键帧 / 画面恢复）时补帧 | 静止时无意义的编码 |
| 硬编 MFT | `rebuild_encoder` 全量重建 | 优先尝试 `SetOutputType`/`SetInputType` 原地改尺寸；失败才重建 | 原地改尺寸省掉销毁/重建厂商 DLL 的开销 |
| 主控端 `MAX_QUEUE` | 3 | 保持 3 | 与 `MAX_DECODE_QUEUE=4` 配合，够用 |
| 输入合并间隔 | 16ms | 保持 16ms | 与 60Hz 对齐，已够 |

**MFT 原地改尺寸**：`mf.rs` 已有 `build_media_type()` 与 `SetOutputType`/`SetInputType` 调用。改造点：编码器增加 `try_resize(w, h, fps) -> bool`，内部重新协商媒体类型并 `ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM)` → 重新 `BEGIN_STREAMING`；厂商 MFT 不支持时返回 `false`，调用方回落到 `rebuild_encoder()`。

**编码器尺寸不变时的画面连续性**：远程分辨率变化若能原地改尺寸，则画面不黑屏；不能则显示「正在调整画质」遮罩（§4.4）。

### 3.5 延迟测量（阶段 C 的前提）

主控端定期发 `Ping` 帧（新增帧类型 `0x11`），被控端立即回 `Pong`（`0x12`），主控端算 RTT。

**`Ping`/`Pong` 同样受能力位保护**（`caps::LATENCY_PROBE = 0x20`）—— 见 §3.1 的门控说明。它们是新帧类型，同样会让不认识的对端拆会话。

- 两端时钟不同步 → RTT 用往返测量，**不受时钟偏移影响**。
- `Feedback` 帧扩展携带 `rtt_us` 与 `jitter_us`（最近若干次 RTT 的标准差）。
- 端到端延迟 = RTT + 解码耗时 + 队列延迟（各段独立测量后相加）。

## 4. 阶段 B：界面重构与分辨率体系

### 4.1 概念拆分

把现在混在一起的 `scaleMode` 拆成两个正交的维度：

| 维度 | 取值 | 作用对象 | 触发时机 | 代价 |
| --- | --- | --- | --- | --- |
| 远端分辨率 `remoteScale` | `host`（被控端原生）/ `viewer`（主控窗口）/ `preset`（预设档位） | 被控端编码器 | 用户显式切换时 | 重建或原地改尺寸（§3.4） |
| 显示适配 `fitMode` | `fit`（完整显示）/ `fill`（铺满裁切）/ `actual`（1:1）/ `scale`（缩放比） | 主控端 canvas | 纯前端 | 零 |

协议侧 `SetDisplay.scale_mode` 的取值扩展为 `host` / `viewer` / `preset`，`custom` 并入 `preset`（配合新的 `w`/`h` 字段）。

### 4.2 「跟随主控」不重建编码器（关键改进）

`follow_viewer`（即 `remoteScale = viewer`）模式下，远端编码分辨率**不再随窗口连续变化**：

```text
拖动主控窗口
  → ResizeObserver
  → 只更新 canvas CSS 尺寸（本地 letterbox 重排）        ← 零延迟
  → 计算目标档位 = 把窗口尺寸吸附到最近的标准档
  → 若目标档位 ≠ 当前远端档位 → 发一次 SetDisplay（改编码器尺寸）
  → 否则 → 什么都不发
```

拖窗口时大多数情况落在同一档内 → 纯本地缩放、画面连续、零黑屏；跨档时改一次尺寸。

**档位吸附表**（16:9）：

| 档位 | 分辨率 |
| --- | --- |
| 超清 | 3840×2160 |
| 高清 | 1920×1080 |
| 中清 | 1600×900 |
| 标准 | 1280×720 |
| 低清 | 960×540 |
| 流畅 | 854×480 |

**吸附规则**：取第一个长边 ≥ 窗口长边的档位（向上吸附，不放大、不糊）。窗口 1900px → 1920×1080；1000px → 1280×720。

**跨档迟滞**（防抖）：升档需连续 300ms 处于高档位才升；降档需连续 1s 处于低档位才降。升档快、降档慢，避免在档位边界反复重建。

### 4.3 「跟随被控端」模式与物理屏同步

`remoteScale = host` 时：

- 远端按被控端**物理屏**分辨率编码（现状行为）。
- **新增：同步物理显示模式**。为了让被控端桌面布局跟着主控端重排（对齐虚拟屏的视觉效果），主控端在 `viewer` 模式下把目标分辨率同步到被控端物理屏：

  ```text
  主控端窗口尺寸 → 目标档位
    → 若被控端物理屏当前模式 ≠ 目标档位
      → SetDisplayMode（复用已有的 display_mode.rs，走 ChangeDisplaySettingsExW）
      → 被控端物理屏切到目标档位 → 桌面布局重排（图标变大、窗口重排）
      → 抓屏尺寸变化 → 编码器尺寸变化
  ```

- **副作用（已知并接受）**：被控端本机用户的屏幕会随之变化，切模式时短暂黑屏。会话结束 / 守护进程 `host_gone` 时按已有逻辑恢复原模式。
- **原模式恢复已有保障**：`display_mode.rs` 的 `OriginalMode::capture()` + `restore()`，加注册表兜底（`from_registry()`）。

**策略切换要强制下发**：现在 `applyDisplay()` 有短路逻辑（尺寸与码率都没变就跳过）。切换 `remoteScale` 时必须绕过短路 —— 用 `lastSentScaleMode` 记录上次下发的策略，与当前不同就强制下发一次。否则「跟随被控端 ↔ 跟随主控」点击会没反应（两个方向的生效尺寸可能恰好相等）。

### 4.4 界面结构

桌面端：

```text
┌────────────────────────────────────────────────┐
│ 顶栏：返回 · 对方名字 · 链路状态 · 全屏 · 断开    │  ← 常驻，全屏时自动隐藏
├────────────────────────────────────────────────┤
│                                                │
│                  画面区                          │  ← 画质诊断浮层（左下）
│                                                │
│                              [⚙]               │  ← 悬浮设置按钮（右下）
└────────────────────────────────────────────────┘
```

**顶部栏**只保留最小集：返回 + 对方名字 + 链路状态 + 全屏 + 断开。全屏时鼠标静止 3 秒淡出，移到顶部区域淡入。

**悬浮设置按钮**（右下角圆形 FAB）：点击展开浮层面板，承载全部设置项。

```text
┌──────────────────────────────┐
│ 显示设置                      │
├──────────────────────────────┤
│ 显示器        显示器 2      ▾ │
│ 分辨率  ⇄ 跟随被控端 ⇄       │
│ 显示适配  完整显示        ▾ │
│ 远端档位  超清 高清 中清 …   │
│ 帧率        30 fps        ▾ │
│ 画质        8 Mbps        ▾ │
│ 显示模式    1920×1080     ▾ │
├──────────────────────────────┤
│ 隐私模式                关闭  │
└──────────────────────────────┘
```

- FAB 半透明，鼠标靠近才完全显现。
- 画质诊断数据（fps / 丢帧 / 解码耗时 / 队列延迟 / RTT / 归因结论）移入浮层面板，或在画面左下保留精简浮层。

**分辨率一键互换**：浮层面板里的主按钮在 `host` ↔ `viewer` 之间切换，标签显示**将切到哪个**。快捷键 `Ctrl+Alt+S` 同效。

**预设档位**：面板里提供 6 档按钮（§4.2 表），点击即切换远端档位。

### 4.5 缩放（fitMode）实现

- `fit` / `fill` / `actual`：canvas 的 CSS 变换（`object-fit` 语义），零延迟。
- `scale`（50% / 75% / 100% / 150% / 200%）：canvas 的 `width`/`height` 属性 + `transform: scale()`，`transform-origin: top left`，容器 `overflow: auto`。
- **坐标换算无需改动**：`toRemotePoint()` 按元素 `getBoundingClientRect()` 比例映射，rect 已包含 scale 与滚动位置。

### 4.6 全屏与窗口拖动适配

| 场景 | 处理 |
| --- | --- |
| 全屏进出 | 对 `.ml-remote`（整页容器）调 `requestFullscreen`，修正「工具栏消失」缺陷 |
| 全屏时工具栏 | 鼠标静止 3 秒淡出，移到顶部区域淡入 |
| 桌面端拖窗口 | 纯 CSS 重排 + 档位吸附（§4.2 迟滞保护），跨档才改编码器 |
| 高分屏 DPR > 1 | 现有 `measureViewerSize()` 已乘 DPR；档位吸附基于物理像素 |
| 窗口极小（< 320×240） | 忽略，不触发降档 |
| 面板折叠/展开 | canvas 用 `ResizeObserver` 跟随，letterbox 自动重算 |
| 移动端（安卓 / Web） | FAB 变底部抽屉；顶栏精简为一行；设置项同一套组件，CSS 断点切换形态 |

### 4.7 快捷键

| 键 | 功能 |
| --- | --- |
| `Ctrl+Alt+F` | 全屏 |
| `Ctrl+Alt+D` | 断开 |
| `Ctrl+Alt+M` | 切换显示器 |
| `Ctrl+Alt+S` | 一键互换分辨率策略 |
| `Ctrl+Alt+1..6` | 预设远端档位 |
| `Ctrl+Alt+K` | 请求关键帧（刷新画面） |
| `Ctrl+Alt+H` | 显隐设置面板 |

**约束**：快捷键必须在输入捕获之前拦截。现在 `RemoteDesktopPage.vue` 的 `onKeyDown` 会 `preventDefault()` 掉所有能映射的键 —— 快捷键判定要放在它之前，并检查 `event.ctrlKey && event.altKey`。还要跳过输入控件（现有 `isEditableTarget()`）。

## 5. 阶段 C：自适应画质

依赖阶段 A 的延迟测量（RTT / 抖动 / 丢帧）。

**策略**：

```text
每 500ms 评估一次（复用现有 Feedback 循环）：
  拥塞判定（queue_ms > 150 且 lost_frames 增长，或 rtt_us 超过基线 2 倍）
    → 降一档码率（20 → 12 → 8 → 4 → 2 Mbps）
    → 若已到最低档仍拥塞 → 降远端档位（1080p → 720p → 540p）
  恢复判定（连续 5 个窗口无丢帧且 RTT 回落到基线附近）
    → 升一档
```

**约束**：

- **迟滞**：降档快（1 个窗口即降），升档慢（5 个窗口才升）—— 避免震荡。
- **用户手动选档位时关闭自动**（用户显式选择优先于自动策略）。
- 降档 / 升档都要**避免重建编码器**：优先改码率（`set_bitrate_bps()` 已在 `Encoder` trait 里），只有远端档位变化才动编码器尺寸。
- 界面显示当前生效档位与「自动降质中」状态。

## 6. 分层落地

| 层 | 文件 | 改动 |
| --- | --- | --- |
| 协议 | `crates/meshlink-core/src/desktop/frame.rs` | 能力位 `CURSOR_CHANNEL`、帧类型 `CursorState`/`CursorShape`/`Ping`/`Pong` + 编解码 |
| 协议 | `crates/meshlink-core/src/desktop/negotiate.rs` | `scale_mode` 取值扩展为 `host`/`viewer`/`preset`；`SetDisplay` 增 `preset_w`/`preset_h` |
| 本地 API | `crates/meshlink-core/src/api/mod.rs` | 新增光标事件、延迟数据字段 |
| 守护进程 | `crates/meshlink-daemon/src/desktop/host.rs` | 转发 `CursorState`/`CursorShape`/`Ping`/`Pong` |
| 守护进程 | `crates/meshlink-daemon/src/desktop/viewer.rs` | `frame_allowed()` 加 `CURSOR_CHANNEL` 门控；光标事件分发 |
| 桌面宿主 | `apps/desktop/src-tauri/src/desktop_host/windows.rs` | 光标不再烤进帧；形状提取为 RGBA；光标轮询 |
| 桌面宿主 | `apps/desktop/src-tauri/src/desktop_host/host.rs` | 光标帧发送；`IDLE_REFRESH` 调整；`ENCODE_QUEUE` 调整 |
| 桌面宿主 | `apps/desktop/src-tauri/src/desktop_host/encoder.rs` | `Encoder` trait 增 `try_resize()`；OpenH264 实现 |
| 桌面宿主 | `apps/desktop/src-tauri/src/desktop_host/encoder/mf.rs` | `MfEncoder::try_resize()`：原地重协商媒体类型，失败返回 `false` |
| 桌面宿主 | `apps/desktop/src-tauri/src/desktop_host/display_mode.rs` | 支持按主控端档位同步物理屏；DPI 缩放 |
| 界面 | `packages/ui/src/components/RemoteVideo.vue` | 光标叠加 canvas；fitMode |
| 界面 | `packages/ui/src/components/RemoteToolbar.vue` | 精简为顶栏（返回/名字/状态/全屏/断开） |
| 界面 | `packages/ui/src/components/RemoteSettings.vue`（新） | 悬浮设置面板 + FAB |
| 界面 | `packages/ui/src/pages/RemoteDesktopPage.vue` | 全屏改为整页；快捷键；档位吸附与迟滞；DPI 缩放 |
| 界面 | `packages/ui/src/api/scale.ts`（新） | 档位表、吸附规则、迟滞判定（纯函数，可单测） |
| 界面 | `packages/ui/src/api/quality.ts` | 扩展 RTT / 抖动归因 |
| 界面 | `packages/ui/src/stores/remote.ts` | 光标状态、延迟数据、自适应策略状态 |
| 三端桥接 | `apps/{desktop,android,web}/src/bridge.ts` | 光标事件、延迟数据透传 |

## 7. 阶段 D：虚拟显示器驱动（独立子项目，不在本轮）

**目标**：被控端桌面布局随主控端窗口重排，且**不影响被控端本机用户**。

**前提与门槛**（必须在动工前解决，否则方案不可行）：

1. **签名**：Windows 10 1607+ 强制驱动签名。IddCx 驱动要装到用户机器，需 WHQL 认证（微软认证，成本与周期以月计）或 EV 代码签名证书（每年续费）。开发期可用测试模式（`bcdedit /set testsigning on` + 自签），但目标机器需开测试模式并重启。
2. **工具链**：需要 WDK + Visual Studio（C++ 驱动工程）。CI（`xinggaoya/meshlink-build`）需增加 Windows 驱动构建 job 与签名步骤。
3. **仓库结构**：当前是纯 Rust workspace + TypeScript，无 C/C++ 与驱动工程。新增 `drivers/meshlink-idd/` 目录（C++ + INF + `vcxproj`），不并入根 Cargo workspace。
4. **安装生命周期**：被控端首次需装驱动。meshlink 守护进程是特权进程，适合承担「安装 / 升级 / 卸载驱动」；但需处理驱动文件签名校验、失败回滚、被控端重启提示。

**驱动要实现的能力**：

- IddCx 1.0+ 虚拟显示器：创建 / 销毁 / 枚举。
- 支持 `SetDisplayConfig` 改虚拟屏分辨率与刷新率。
- 支持 DPI scale。
- 被控端抓屏时优先抓虚拟屏（DXGI 输出枚举里识别虚拟适配器）。
- 会话结束 / 驱动异常时恢复原状。

**与阶段 B 的接口**：阶段 B 的 `remoteScale = viewer` 在阶段 D 落地后，改为「设置虚拟屏分辨率 = 主控窗口尺寸」而非「改物理屏」。物理屏同步（§4.3）在阶段 D 落地后停用。阶段 B 的其余部分（档位吸附、fitMode、界面、快捷键）与阶段 D 无关，保持不变。

**非目标**：阶段 D 不做音频虚拟设备、不做手柄虚拟设备。

## 8. 非目标与安全约束

- **不做远程关机 / 重启 / 注销 / 任务管理器**（延续 v3 §4）：meshlink 信任模型是「同网络即可控」，无被控端授权弹窗，开放即等于把关机权限给同网络任何人。
- **不做剪贴板 / 文件传输 / 音频**：延续 v3 §4。
- **不做 H.265 / 10bit / 4:4:4**：延续 v3 §4。
- **物理屏同步的边界**：改被控端物理显示模式会影响本机用户（已确认可接受，前提是被控端为专机）。原模式的记录与恢复是**硬要求**：会话结束、桌面端退出、守护进程 `host_gone` 三条路径都要恢复，且注册表兜底。
- **光标通道不泄露被控端隐私**：光标形状与位置是低敏感数据，但仍走与画面同一条 QUIC 链路与同一套加密。
- **协议兼容**：新增帧类型必须先经能力位协商；老对端不声明能力位 → 被控端不发送、主控端不解析，行为与今天完全一致。

## 9. 验收标准

### 阶段 A

1. 主控端声明 `CURSOR_CHANNEL` 时：被控端发出的视频帧**不含光标**（可用单测断言合成结果）。
2. 光标移动时，视频帧率不上升（光标帧与视频帧分离）。
3. 主控端光标位置在远端校正后与被控端实际位置误差 ≤ 2 像素。
4. 光标形状（箭头 / 手型 / 文本选择）一比一还原。
5. 未声明能力位的对端：行为与改动前完全一致（光标烤进画面）。
6. `frame_allowed()` 对 `CursorState`/`CursorShape`/`Ping`/`Pong` 逐个门控：能力位未声明时**不发送**（老对端收到未知帧类型会直接拆会话）。
7. `caps::ALL` 仍只含四个既有能力位；新能力位由各端显式声明（`desktop_e2e.rs` 的「一期对端能力位必须是 0」断言仍通过）。
8. MFT 原地改尺寸（若厂商支持）：改尺寸期间无黑屏；不支持时回落到重建且不崩溃。
9. RTT 测量值与外部工具（ping）量级一致（误差 < 20ms）。

### 阶段 B

10. 「跟随被控端 ↔ 跟随主控端」一键切换生效（无「点了没反应」的情况）。
11. 拖动主控窗口：画面连续，无反复黑屏；跨档时最多重建一次。
12. 全屏：工具栏、诊断条、错误条**均可见**；静止 3 秒后工具栏淡出，鼠标移回淡入。
13. 全屏内可断开连接。
14. 快捷键全部生效，且不与远程按键输入冲突。
15. 移动端布局可用：FAB 变底部抽屉，所有设置项可达。

### 阶段 C

16. 人为限速后：自动降档发生，且界面显示当前档位与「自动降质中」。
17. 网络恢复后：自动升档回原档位，且不震荡（升档前有足够观察窗口）。

### 全局

18. 根 workspace 三条质量门全绿；`apps/desktop/src-tauri` 与 `apps/android/src-tauri` 各自质量门全绿。
19. `pnpm --filter @meshlink/ui typecheck`、`pnpm --filter @meshlink/web typecheck`、`pnpm test` 全绿。
20. `docs/HANDOFF.md` §2 与 README「还没做」表格同步更新。
21. 真机验收：被控端（NVIDIA 那台）安装新版本后，串流画面颜色正常（§上一阶段的色度修复）、光标跟手、拖窗口不黑屏。

## 10. 遗留与后续

- 阶段 D 的驱动签名方案未定（WHQL vs EV vs 测试签名）。
- 阶段 C 的基线定义（RTT 基线如何测、跨会话如何继承）需在实施时确定。
- 色彩矩阵 BT.601/709 未对齐（`docs/HANDOFF.md` §4.7·五 已记），本轮不动。
