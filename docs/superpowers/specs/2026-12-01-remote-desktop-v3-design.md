# 远程桌面三期：画质档位、质量诊断、隐私屏与断线锁屏

> 一期设计见 [`2026-11-28-remote-desktop-design.md`](2026-11-28-remote-desktop-design.md)，
> 二期见 [`2026-11-28-remote-desktop-v2-design.md](2026-11-28-remote-desktop-v2-design.md)。
> 本篇是**增量**：只写新增与改变的部分。

## 0. 一句话

把 meshlink 的串流远程桌面从「能看能控」补到「能调画质、能看懂为什么卡、能遮挡画面、断了自动锁屏」——
这四项都是同类远程桌面产品的常见能力，meshlink 目前**一项都没有**。

## 1. 差距矩阵（只看串流远程桌面这一块）

| 维度 | meshlink | 本篇处理 |
| --- | --- | --- |
| 画质档位 / 自定义码率 | 协议有字段，**界面无入口** | ✅ 补 |
| 延迟归因 | 反馈只喂给调码率 | ✅ 补 |
| 隐私屏 | 无 | ✅ 补 |
| 断线锁屏 | 无 | ✅ 补 |
| 画面缩放 | 无 | 留后续 |
| 剪贴板 / 文件传输 / 音频 | 明确不做 | 不做（§4） |
| 远程关机 / 重启 / 锁屏 | 无 | **不做**（§4） |
| H.265 / 10bit / 4:4:4 | 无 | 不做（§4） |
| 虚拟显示器驱动 | 无 | 不做（§4） |
| 多路并发被控 | 只有一个会话 | 留后续 |

## 2. 设计

### 2.1 画质档位

**不新增协议字段** —— `SetDisplay` 已经有 `bitrate_kbps`（`frame.rs:439`），只是没人用它。

- 界面加一个码率下拉：`自动`（0，让被控端按尺寸与帧率算）/ `2M` / `4M` / `8M` / `12M` / `20M`。
- 「自动」= `bitrate_kbps: 0`，沿用被控端的 `bitrate_for` 公式（`negotiate.rs:304`）。
- 显式值会被 `merge_hello_v2` 的 `encode_size_cap` 夹住（`negotiate.rs:131`）：
  ≥14M→1440p、≥7M→1080p、≥3.5M→720p，否则 540p。**这是刻意的**：
  软编在 1440p 以上会变成幻灯片（HANDOFF §4.7·二 75 条）。
- 工具栏显示**实际生效码率**（`SetDisplayAck.bitrate_kbps`），不是用户选的那个。

### 2.2 会话质量诊断

现有 `Feedback` 帧（`frame.rs:254`）已经带 `recv_frames` / `lost_frames` /
`dec_ms` / `queue_ms`，被控端用它调 QP（`control.rs:69`）。主控端**收了但没给人看**。

- 主控端在 `startFeedbackLoop` 里累计这几个值，按 1 秒窗口算出：
  - **实际帧率**（收到的帧 / 窗口）
  - **丢帧率**
  - **解码耗时**（`dec_ms`，本机解码一帧最坏耗时）
  - **队列延迟**（`queue_ms`，解码队列积压）
  - **端到端延迟**：用 `pts_us` 与本地时钟的差 —— **注意两端时钟不同步**，
    所以这个值只能作**相对趋势**，不能当绝对 RTT 显示。
- **归因**：按优先级给一句话结论。

  | 现象 | 结论 |
  | --- | --- |
  | `queue_ms > 150` 且 `lost_frames > 0` | 链路拥塞（网络） |
  | `dec_ms > 30` | 主控端解码慢（本机性能） |
  | 实际帧率明显低于目标 | 被控端编码跟不上 |
  | 其它 | 正常 |

- 归因是**纯函数**，放 `packages/ui/src/api/quality.ts`，可单测。

### 2.3 隐私屏

**语义**：被控端开启隐私模式后，**真实画面一个字节都不出网**，主控端只看到占位与提示。

- 能力位：`PRIVACY_SCREEN = 0x08`（`frame.rs:36` 一带）。
- 帧类型：`PrivacyState = 0x0E`（被控端 → 主控端，负载 1 字节：0=关 / 1=开）。
  走**和 `SecureState` 完全一样的链路**（桌面端 → 守护进程被控侧 → QUIC → 主控端守护进程 → 界面事件）。
- 被控端本地开关：`apps/desktop/src-tauri/src/desktop_host/settings.rs` 加 `privacy_screen`（默认关）。
- 生效方式：
  - 开启 → 桌面端**停止抓屏与编码**，不再发 `Video` 帧；立刻发 `PrivacyState{1}`。
  - 关闭 → 恢复抓屏，**请求一个关键帧**（否则主控端要等到画面变化才恢复），发 `PrivacyState{0}`。
- 主控端收到 `PrivacyState{1}` → 视频区盖一层占位（不显示最后一帧，避免泄露），
  显示「对方已开启隐私模式」。

**为什么不用「发占位帧」**：占位帧要经过编码器，编码器崩溃/卡住时仍可能带出真实画面；
不发帧是**在源头切断**，比在画面上打码更彻底。

### 2.4 断线自动锁屏

- 被控端本地开关：`settings.rs` 加 `disconnect_lock`（默认关）。
- 会话结束（正常结束 / 连接断开 / 被控端退出）时，桌面端调用 `LockWorkStation()`（Windows）。
  非 Windows 平台留空实现（降级而不是崩溃）。
- **只锁屏，不注销、不关机、不重启**。

## 3. 分层落地

| 层 | 文件 | 改动 |
| --- | --- | --- |
| 协议 | `crates/meshlink-core/src/desktop/frame.rs` | 能力位 `PRIVACY_SCREEN`、帧类型 `PrivacyState` + 编解码 |
| 协议 | `crates/meshlink-core/src/desktop/negotiate.rs` | 无（码率字段已有） |
| 本地 API | `crates/meshlink-core/src/api/mod.rs` | 事件里带隐私状态；桌面端上报口 |
| 守护进程 | `crates/meshlink-daemon/src/desktop/host.rs` | 转发 `PrivacyState`（照 `SecureState`） |
| 守护进程 | `crates/meshlink-daemon/src/desktop/viewer.rs` | 收 `PrivacyState` → 事件；码率下发透传 |
| 桌面宿主 | `apps/desktop/src-tauri/src/desktop_host/settings.rs` | `privacy_screen` / `disconnect_lock` |
| 桌面宿主 | `apps/desktop/src-tauri/src/desktop_host/host.rs` | 隐私开关生效；会话结束锁屏 |
| 桌面宿主 | `apps/desktop/src-tauri/src/desktop_host/windows.rs` | `LockWorkStation` |
| 界面 | `packages/ui/src/components/RemoteToolbar.vue` | 码率下拉、隐私状态指示 |
| 界面 | `packages/ui/src/pages/RemoteDesktopPage.vue` | 质量统计与归因 |
| 界面 | `packages/ui/src/api/quality.ts`（新） | 归因纯函数 |
| 界面 | `packages/ui/src/stores/remote.ts` | 隐私状态、反馈累计 |
| 三端桥接 | `apps/{desktop,android,web}/src/bridge.ts` | 新事件透传 |

## 4. 非目标与安全约束

- **不做远程关机 / 重启 / 注销 / 任务管理器**。
  meshlink 的信任模型是「同网络即可控」，**没有**被控端授权弹窗（见 §4 一期非目标）。
  在这种模型下开放远程关机 = 给同网络任何人一个关机权限，风险不可接受。
  要做必须先补被控端授权与审批机制，那是另一个话题。
- **不做剪贴板 / 文件传输 / 音频**：都是多版本迭代的大功能，
  一次做完不现实；且剪贴板同步天然会带出凭据。
- **不做 H.265 / 10bit / 4:4:4**：v2 设计已列为非目标；硬编 MFT 的 H.265 在消费级卡上
  还有兼容性问题。
- **不做虚拟显示器驱动**：内核驱动超出本仓库的定位与验收能力。
- 隐私屏**不是安全边界**：它只保证「真实画面不出网」。被控端本机仍然显示真实画面。

## 5. 验收标准

1. `cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、
   `cargo fmt --all -- --check` 全绿；
   `apps/desktop/src-tauri` 单独跑一遍（根 workspace 覆盖不到它）。
2. `pnpm test`、`pnpm --filter @meshlink/ui typecheck`、`pnpm --filter @meshlink/web typecheck` 全绿。
3. 协议层单测覆盖：`PrivacyState` 编解码往返、未知帧类型仍然 fail-closed、
   码率档位与 `encode_size_cap` 的夹取、归因函数的四种情形。
4. 端到端：主控端选「8M」→ 被控端 `SetDisplayAck.bitrate_kbps` 回 8000；
   被控端开隐私 → 主控端出现占位且**不再收到 Video 帧**；
   被控端关隐私 → 主控端 1 秒内恢复画面。
