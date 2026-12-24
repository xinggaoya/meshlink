# 串流远程桌面 v4 · 阶段 C：自适应画质（自动降质 + 恢复） 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 网络变差时自动降码率/降分辨率保流畅，网络恢复后自动升回原档位，且不震荡。

**Architecture:** 判定逻辑做成**纯函数**（`packages/ui/src/api/adapt.ts`）—— 输入一段质量指标，输出「要不要降/升档」。主控端每 500ms 用现有的 `Feedback` 循环评估一次；降档优先降码率（`set_bitrate_bps()` 不用重建编码器），码率到最低仍拥塞才降远端分辨率档位。**用户手动选档位时关闭自动**。

**Tech Stack:** Vue 3 + TypeScript、vitest、Rust 2021（`Feedback` 帧扩展）。

**Spec:** `docs/superpowers/specs/2026-12-01-remote-desktop-v4-design.md`（§5 阶段 C）

## Global Constraints

- **依赖阶段 A**：RTT 测量来自阶段 A 的 `Ping`/`Pong`；没有它就降级为「只看丢帧与队列延迟」。
- **迟滞**：降档快（1 个窗口即降），升档慢（连续 5 个窗口才升）—— 避免震荡。
- **用户手动选档位时关闭自动**：用户显式选择优先于自动策略。
- **降档优先改码率**（`set_bitrate_bps()` 已在 `Encoder` trait 里，不用重建编码器）；只有远端档位变化才动编码器尺寸。
- 代码注释、提交信息一律中文；提交信息用 Conventional Commits。
- 前端测试文件位置固定 `src/**/__tests__/**/*.spec.ts`。
- 前端质量门：`pnpm --filter @meshlink/ui typecheck`、`pnpm --filter @meshlink/web typecheck`、`pnpm test` 全绿。
- 根 workspace 质量门：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 必须零告警全绿。
- UI 文案客观克制，不加解释性备注。

---

## 文件结构

```text
packages/ui/src/
  api/adapt.ts                  新：自适应策略的纯函数（降档/升档判定）
  api/__tests__/adapt.spec.ts   新：策略纯函数单测
  stores/remote.ts              改：自适应状态（当前档位、是否自动降质中）
  pages/RemoteDesktopPage.vue   改：接上策略循环与手动覆盖

crates/meshlink-core/src/desktop/
  frame.rs                      改：Feedback 增 rtt_us / jitter_us
```

---

## Task C1：自适应策略的纯函数

**Files:**
- Create: `packages/ui/src/api/adapt.ts`
- Create: `packages/ui/src/api/__tests__/adapt.spec.ts`

**Interfaces:**
- Consumes: 无（起点）
- Produces:
  - `export interface AdaptInput { lostFrames: number; queueMs: number; decMs: number; rttMs: number; baselineRttMs: number; targetFps: number; actualFps: number }`
  - `export type AdaptAction = { kind: 'none' } | { kind: 'lower-bitrate' } | { kind: 'lower-scale' } | { kind: 'raise' }`
  - `export const BITRATE_LADDER: number[]`（降档阶梯，从高到低）
  - `export const SCALE_LADDER: number[]`（分辨率档位阶梯，从高到低）
  - `export function assessQuality(input: AdaptInput): AdaptAction`
  - `export class AdaptController { constructor(options); update(input): AdaptAction; currentBitrate(): number; currentScaleIndex(): number }`

- [ ] **Step 1: 写失败的测试**

创建 `packages/ui/src/api/__tests__/adapt.spec.ts`：

```ts
import { describe, expect, it } from 'vitest'

import {
  AdaptController,
  assessQuality,
  BITRATE_LADDER,
} from '../adapt'

describe('拥塞判定', () => {
  it('队列积压且丢帧就是拥塞', () => {
    const action = assessQuality({
      lostFrames: 5,
      queueMs: 200,
      decMs: 3,
      rttMs: 40,
      baselineRttMs: 40,
      targetFps: 30,
      actualFps: 30,
    })
    expect(action.kind).toBe('lower-bitrate')
  })

  it('解码慢不是网络问题（降分辨率没用，要提示）', () => {
    const action = assessQuality({
      lostFrames: 0,
      queueMs: 10,
      decMs: 60,
      rttMs: 40,
      baselineRttMs: 40,
      targetFps: 30,
      actualFps: 30,
    })
    expect(action.kind).toBe('none')
  })

  it('RTT 暴涨也算拥塞', () => {
    const action = assessQuality({
      lostFrames: 0,
      queueMs: 10,
      decMs: 3,
      rttMs: 300,
      baselineRttMs: 40,
      targetFps: 30,
      actualFps: 30,
    })
    expect(action.kind).toBe('lower-bitrate')
  })

  it('一切正常时不动作', () => {
    const action = assessQuality({
      lostFrames: 0,
      queueMs: 5,
      decMs: 3,
      rttMs: 40,
      baselineRttMs: 40,
      targetFps: 30,
      actualFps: 30,
    })
    expect(action.kind).toBe('none')
  })
})

describe('自适应控制器', () => {
  it('码率到最低后改降分辨率', () => {
    const controller = new AdaptController({
      bitrates: BITRATE_LADDER,
      scales: [1920, 1280, 960],
      riseWindows: 5,
    })
    const congested = {
      lostFrames: 5,
      queueMs: 200,
      decMs: 3,
      rttMs: 40,
      baselineRttMs: 40,
      targetFps: 30,
      actualFps: 30,
    }
    // 连续降码率直到最低。
    let action = controller.update(congested)
    expect(action.kind).toBe('lower-bitrate')
    action = controller.update(congested)
    expect(action.kind).toBe('lower-bitrate')
    // 已经最低了 → 降分辨率。
    action = controller.update(congested)
    expect(action.kind).toBe('lower-scale')
  })

  it('恢复要连续多个窗口才升', () => {
    const controller = new AdaptController({
      bitrates: BITRATE_LADDER,
      scales: [1920, 1280, 960],
      riseWindows: 5,
    })
    const good = {
      lostFrames: 0,
      queueMs: 5,
      decMs: 3,
      rttMs: 40,
      baselineRttMs: 40,
      targetFps: 30,
      actualFps: 30,
    }
    // 连续 4 个窗口不升。
    for (let i = 0; i < 4; i += 1) {
      expect(controller.update(good).kind).toBe('none')
    }
    // 第 5 个才升。
    expect(controller.update(good).kind).toBe('raise')
  })

  it('手动设了码率就不自动调', () => {
    const controller = new AdaptController({
      bitrates: BITRATE_LADDER,
      scales: [1920, 1280, 960],
      riseWindows: 5,
    })
    controller.setManualBitrate(8000)
    const congested = {
      lostFrames: 5,
      queueMs: 200,
      decMs: 3,
      rttMs: 40,
      baselineRttMs: 40,
      targetFps: 30,
      actualFps: 30,
    }
    expect(controller.update(congested).kind).toBe('none')
  })
})
```

- [ ] **Step 2: 运行测试确认失败**

Run: `pnpm --filter @meshlink/ui test -- src/api/__tests__/adapt.spec.ts`
Expected: FAIL —— `../adapt` 模块不存在。

- [ ] **Step 3: 实现纯函数**

创建 `packages/ui/src/api/adapt.ts`：

```ts
/**
 * 自适应画质的纯函数：拥塞判定与升降档决策。
 *
 * **抽成纯函数是为了能在 vitest 里测** —— 「网络差时降档、恢复时升档，
 * 且不震荡」这套逻辑最容易写出震荡 bug，必须能单独测。
 */

/** 一次评估的输入。 */
export interface AdaptInput {
  /** 本周期丢帧数。 */
  lostFrames: number
  /** 解码队列延迟（毫秒）。 */
  queueMs: number
  /** 解码耗时（毫秒）。 */
  decMs: number
  /** 往返延迟（毫秒；0 = 没测到）。 */
  rttMs: number
  /** 往返延迟基线（毫秒；0 = 没测到）。 */
  baselineRttMs: number
  /** 目标帧率。 */
  targetFps: number
  /** 实际帧率。 */
  actualFps: number
}

/** 一次评估的动作。 */
export type AdaptAction =
  | { kind: 'none' }
  /** 降一档码率。 */
  | { kind: 'lower-bitrate' }
  /** 降一档远端分辨率。 */
  | { kind: 'lower-scale' }
  /** 升一档。 */
  | { kind: 'raise' }

/** 码率阶梯（千比特每秒，从高到低）。 */
export const BITRATE_LADDER: number[] = [20000, 12000, 8000, 4000, 2000]

/** 远端分辨率阶梯（宽，从高到低）。 */
export const SCALE_LADDER: number[] = [3840, 1920, 1600, 1280, 960, 854]

/** 队列积压超过这个值（毫秒）算拥塞。 */
const QUEUE_CONGESTION_MS = 150
/** RTT 超过基线这个倍数算拥塞。 */
const RTT_CONGESTION_RATIO = 2
/** 实际帧率低于目标的这个比例算拥塞。 */
const FPS_CONGESTION_RATIO = 0.7

/**
 * 判断当前是否拥塞。
 *
 * **只认网络与被控端的问题** —— 解码慢（`decMs` 大）是主控端性能问题，
 * 降码率没用，不在这里判。
 */
export function assessQuality(input: AdaptInput): AdaptAction {
  const lost = input.lostFrames > 0
  const queued = input.queueMs > QUEUE_CONGESTION_MS
  const rttHigh =
    input.rttMs > 0 &&
    input.baselineRttMs > 0 &&
    input.rttMs > input.baselineRttMs * RTT_CONGESTION_RATIO
  const fpsLow =
    input.targetFps > 0 && input.actualFps < input.targetFps * FPS_CONGESTION_RATIO

  if ((queued && lost) || rttHigh || fpsLow) {
    return { kind: 'lower-bitrate' }
  }
  return { kind: 'none' }
}
```

**注意**：`assessQuality` 只判「要不要降」，「升不升」由 `AdaptController` 决定（它有状态，要数窗口）。

控制器：

```ts
/** 控制器的选项。 */
export interface AdaptOptions {
  /** 码率阶梯（从高到低）。 */
  bitrates: number[]
  /** 分辨率阶梯（从高到低）。 */
  scales: number[]
  /** 连续多少个窗口正常才升档。 */
  riseWindows: number
}

/**
 * 自适应控制器（有状态）。
 *
 * **降档快、升档慢** —— 降档 1 个窗口就降，升档要连续 `riseWindows` 个
 * 窗口都正常才升。否则网络抖动时会来回切档，画面反复重建。
 */
export class AdaptController {
  private readonly options: AdaptOptions
  /** 当前码率在阶梯里的下标。 */
  private bitrateIndex = 0
  /** 当前分辨率在阶梯里的下标。 */
  private scaleIndex = 0
  /** 连续正常窗口数。 */
  private goodWindows = 0
  /** 用户手动设了码率（`-1` = 没设）。 */
  private manualBitrate = -1

  constructor(options: AdaptOptions) {
    this.options = options
  }

  /** 用户手动设了码率（关掉自动码率调整）。 */
  setManualBitrate(kbps: number): void {
    this.manualBitrate = kbps
  }

  /** 用户手动选了「自动」（回到自动模式）。 */
  clearManualBitrate(): void {
    this.manualBitrate = -1
  }

  /** 当前生效的码率（千比特每秒；0 = 自动）。 */
  currentBitrate(): number {
    if (this.manualBitrate >= 0) {
      return this.manualBitrate
    }
    return this.options.bitrates[this.bitrateIndex] ?? 0
  }

  /** 当前远端分辨率档位的宽。 */
  currentScale(): number {
    return this.options.scales[this.scaleIndex] ?? 0
  }

  /**
   * 评估一次并给出动作。
   *
   * **返回的 `lower-bitrate` / `lower-scale` 需要调用方真正下发**；
   * 控制器只负责决策与状态推进。
   */
  update(input: AdaptInput): AdaptAction {
    // **用户手动设了码率 → 不自动调码率**（但分辨率仍可调）。
    const congested = assessQuality(input)
    if (congested.kind === 'lower-bitrate') {
      this.goodWindows = 0
      if (this.manualBitrate < 0 && this.bitrateIndex < this.options.bitrates.length - 1) {
        this.bitrateIndex += 1
        return { kind: 'lower-bitrate' }
      }
      // 码率到最低了（或用户手动定的）→ 降分辨率。
      if (this.scaleIndex < this.options.scales.length - 1) {
        this.scaleIndex += 1
        return { kind: 'lower-scale' }
      }
      return { kind: 'none' }
    }

    // **不拥塞**：数正常窗口。
    this.goodWindows += 1
    if (this.goodWindows < this.options.riseWindows) {
      return { kind: 'none' }
    }
    this.goodWindows = 0
    // 升档：先升分辨率，再升码率。
    if (this.scaleIndex > 0) {
      this.scaleIndex -= 1
      return { kind: 'raise' }
    }
    if (this.manualBitrate < 0 && this.bitrateIndex > 0) {
      this.bitrateIndex -= 1
      return { kind: 'raise' }
    }
    return { kind: 'none' }
  }
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `pnpm --filter @meshlink/ui test -- src/api/__tests__/adapt.spec.ts`
Expected: PASS。

- [ ] **Step 5: 跑前端质量门**

Run: `pnpm --filter @meshlink/ui typecheck && pnpm --filter @meshlink/ui test`
Expected: 全绿。

- [ ] **Step 6: 提交**

```bash
git add packages/ui/src/api/adapt.ts packages/ui/src/api/__tests__/adapt.spec.ts
git commit -m "feat(ui): 自适应画质策略纯函数（降档快升档慢）"
```

---

## Task C2：Feedback 帧扩展 RTT 与抖动

**Files:**
- Modify: `crates/meshlink-core/src/desktop/frame.rs`
- Modify: `crates/meshlink-daemon/src/desktop/viewer.rs`
- Modify: `crates/meshlink-daemon/src/desktop/host.rs`
- Modify: `crates/meshlink-core/src/api/mod.rs`
- Modify: `packages/ui/src/api/types.ts`
- Test: `crates/meshlink-core/src/desktop/frame.rs`（既有测试模块）

**Interfaces:**
- Consumes: Task A1 的 `caps::LATENCY_PROBE` 与 `Ping`/`Pong`
- Produces:
  - `Feedback` 增 `rtt_us: u32`、`jitter_us: u32`
  - `RemoteFeedback`（前端类型）增 `rtt_us?: number`、`jitter_us?: number`

**兼容**：`Feedback` 是二进制格式 —— **尾部追加字段，按实际长度读**，老对端的负载没有它们就填 0。

- [ ] **Step 1: 写失败的测试**

在 `frame.rs` 的测试模块里加：

```rust
#[test]
fn 反馈帧能带往返延迟与抖动() {
    let feedback = Feedback {
        recv_frames: 100,
        lost_frames: 2,
        dec_ms: 3,
        queue_ms: 1,
        rtt_us: 42_000,
        jitter_us: 1_500,
    };
    let bytes = encode_feedback(&feedback);
    let back = decode_feedback(&bytes).expect("解反馈");
    assert_eq!(back.rtt_us, 42_000);
    assert_eq!(back.jitter_us, 1_500);
}

#[test]
fn 老对端的反馈负载没有延迟字段也能解() {
    // 老负载只有 4 个 u32。
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&100u32.to_be_bytes());
    bytes.extend_from_slice(&2u32.to_be_bytes());
    bytes.extend_from_slice(&3u32.to_be_bytes());
    bytes.extend_from_slice(&1u32.to_be_bytes());
    let back = decode_feedback(&bytes).expect("解老反馈");
    assert_eq!(back.recv_frames, 100);
    assert_eq!(back.rtt_us, 0);
    assert_eq!(back.jitter_us, 0);
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p meshlink-core 反馈帧 -- --nocapture`
Expected: 编译失败 —— `Feedback` 没有 `rtt_us` / `jitter_us`。

- [ ] **Step 3: 实现**

在 `frame.rs` 的 `Feedback` 结构里加两个字段，并在 `encode_feedback` / `decode_feedback` 里处理（**尾部追加，按长度读**）：

```rust
/// 往返延迟（微秒；0 = 没测到）。
pub rtt_us: u32,
/// 往返延迟抖动（微秒；0 = 没测到）。
pub jitter_us: u32,
```

`decode_feedback` 里：

```rust
// **尾部新增字段按实际长度读**：老对端发的负载没有它们。
let rtt_us = if bytes.len() >= 20 {
    u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]])
} else {
    0
};
let jitter_us = if bytes.len() >= 24 {
    u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]])
} else {
    0
};
```

**具体偏移以现有 `encode_feedback` 的布局为准** —— 先读它再追加。

- [ ] **Step 4: 打通链路**

- `crates/meshlink-daemon/src/desktop/viewer.rs`：主控端守护进程把 RTT 填进 `Feedback`。
- `crates/meshlink-daemon/src/desktop/host.rs`：被控端守护进程解 `Feedback` 时读出 `rtt_us`（供自适应策略用）。
- `crates/meshlink-core/src/api/mod.rs`：`DesktopSessionFeedback` 增 `rtt_us` / `jitter_us`（JSON 通道）。
- `packages/ui/src/api/types.ts`：`RemoteFeedback` 增可选字段。

- [ ] **Step 5: 运行测试确认通过**

Run: `cargo test -p meshlink-core desktop -- --nocapture`
Expected: PASS。

- [ ] **Step 6: 跑质量门**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 零告警，全绿。

- [ ] **Step 7: 提交**

```bash
git add crates/meshlink-core/src/desktop/frame.rs crates/meshlink-core/src/api/mod.rs crates/meshlink-daemon/src/desktop/viewer.rs crates/meshlink-daemon/src/desktop/host.rs packages/ui/src/api/types.ts
git commit -m "feat(core): 反馈帧带上往返延迟与抖动"
```

---

## Task C3：主控端接入自适应策略

**Files:**
- Modify: `packages/ui/src/pages/RemoteDesktopPage.vue`
- Modify: `packages/ui/src/stores/remote.ts`
- Modify: `packages/ui/src/components/RemoteSettings.vue`
- Test: `packages/ui/src/api/__tests__/adapt.spec.ts`（既有文件）

**Interfaces:**
- Consumes: Task C1 的 `AdaptController`；Task C2 的 `rtt_us` / `jitter_us`
- Produces:
  - store 新增 `adaptEnabled`（自动降质是否开着）、`adaptActive`（当前正在降质）
  - 质量诊断浮层显示「自动降质中」

- [ ] **Step 1: store 新增状态**

`packages/ui/src/stores/remote.ts` 增：

```ts
  /** 自动降质是否开启（用户手动选档位时关掉）。 */
  const adaptEnabled = ref(true)
  /** 当前是否正在降质（比用户选的档位低）。 */
  const adaptActive = ref(false)
```

- [ ] **Step 2: 页面里驱动策略**

`RemoteDesktopPage.vue`：

```ts
import { AdaptController } from '../api/adapt'

/** 自适应控制器。 */
const adaptController = new AdaptController({
  bitrates: BITRATE_LADDER,
  scales: SCALE_LADDER,
  riseWindows: 5,
})
/** 往返延迟基线（毫秒）。 */
const baselineRttMs = ref(0)
/** 最近的往返延迟（毫秒）。 */
const currentRttMs = ref(0)
```

在 `startFeedbackLoop()` 的定时器里（**已有的每 500ms 循环**），拿到指标后调策略：

```ts
    // **自适应画质**（网络差时自动降质，恢复后升回）。
    if (remote.adaptEnabled) {
      const action = adaptController.update({
        lostFrames: lost - lastLost,
        queueMs: timing.queueMs,
        decMs: timing.decMs,
        rttMs: currentRttMs.value,
        baselineRttMs: baselineRttMs.value,
        targetFps: targetFps.value,
        actualFps: quality.value?.fps ?? 0,
      })
      await applyAdaptAction(action)
    }
```

**基线的取法**：会话开始后前几次的 RTT 最小值就是基线（网络延迟的下限）。

```ts
/**
 * 记一次 RTT，并维护基线。
 *
 * **基线 = 见过的最小 RTT** —— 网络延迟的下限。
 * RTT 涨到基线的两倍才算拥塞。
 */
function recordRtt(rttMs: number): void {
  if (rttMs <= 0) {
    return
  }
  currentRttMs.value = rttMs
  if (baselineRttMs.value <= 0 || rttMs < baselineRttMs.value) {
    baselineRttMs.value = rttMs
  }
}
```

**执行动作**：

```ts
/** 执行自适应动作。 */
async function applyAdaptAction(action: AdaptAction): Promise<void> {
  if (action.kind === 'none') {
    remote.adaptActive = adaptController.currentBitrate() !== targetBitrate.value
    return
  }
  if (action.kind === 'lower-bitrate') {
    targetBitrate.value = adaptController.currentBitrate()
    await applyDisplay()
    remote.adaptActive = true
    return
  }
  if (action.kind === 'lower-scale') {
    // **降远端分辨率**：找到不超过当前档位的下一个预设。
    const width = adaptController.currentScale()
    const index = SCALE_PRESETS.findIndex((preset) => preset.w <= width)
    if (index >= 0) {
      presetIndex.value = index
      await applyDisplay(true)
    }
    remote.adaptActive = true
    return
  }
  if (action.kind === 'raise') {
    // **升档**：优先升分辨率，再升码率。
    const width = adaptController.currentScale()
    const index = SCALE_PRESETS.findIndex((preset) => preset.w >= width)
    if (index >= 0 && index !== presetIndex.value) {
      presetIndex.value = index
      await applyDisplay(true)
    } else {
      targetBitrate.value = adaptController.currentBitrate()
      await applyDisplay()
    }
    remote.adaptActive = adaptController.currentBitrate() !== targetBitrate.value
  }
}
```

**注意**：上面的逻辑与 `AdaptController` 的内部状态有重复（`currentBitrate()` 在 `lower-bitrate` 后已经推进了）。**最终实现**：控制器只返回动作 kind，实际的档位值由页面从控制器读。

- [ ] **Step 3: 用户手动选档位时关掉自动**

在 `onBitrate()` 里：

```ts
/** 切换码率档位。 */
async function onBitrate(kbps: number): Promise<void> {
  targetBitrate.value = kbps
  // **用户手动选了 → 关掉自动降质**（用户的选择优先）。
  if (kbps > 0) {
    remote.adaptEnabled = false
    adaptController.setManualBitrate(kbps)
  } else {
    // 选「自动」→ 回到自动模式。
    remote.adaptEnabled = true
    adaptController.clearManualBitrate()
  }
  await applyDisplay()
}
```

在设置面板里加一个「自动降质」开关：

```vue
      <label class="ml-settings__row">
        <span class="ml-settings__label">自动降质</span>
        <input
          type="checkbox"
          class="ml-settings__checkbox"
          :checked="adaptEnabled"
          @change="emit('update:adapt-enabled', ($event.target as HTMLInputElement).checked)"
        />
      </label>
```

- [ ] **Step 4: 质量诊断浮层显示降质状态**

`RemoteDesktopPage.vue` 的质量诊断浮层里加：

```vue
        <span
          v-if="remote.adaptActive"
          class="ml-remote__quality-item ml-remote__quality-adapt"
        >
          自动降质中
        </span>
```

对应样式：

```css
.ml-remote__quality-adapt {
  color: var(--ml-color-warning);
}
```

- [ ] **Step 5: 跑前端质量门**

Run: `pnpm --filter @meshlink/ui typecheck && pnpm --filter @meshlink/ui test`
Expected: 全绿。

- [ ] **Step 6: 提交**

```bash
git add packages/ui/src/pages/RemoteDesktopPage.vue packages/ui/src/stores/remote.ts packages/ui/src/components/RemoteSettings.vue
git commit -m "feat(ui): 网络差时自动降质，恢复后自动升回"
```

---

## Task C4：真机闭环验证

**Files:**
- 无代码改动（除非发现问题）

**Interfaces:**
- Consumes: Task C1–C3 的全部产出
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

- [ ] **Step 3: 限速降质实测**

用 `tc`（Linux）或 Windows 上的限速工具 / 路由器 QoS **人为限速**（例如限到 1 Mbps），然后：

- 画面应**自动降档**（码率先降，到最低后降分辨率）
- 界面显示「自动降质中」
- **画面帧率应保持**（这是目标：降质保流畅）

**记录**：降质前后的码率与实际 fps。

- [ ] **Step 4: 恢复升档实测**

解除限速：

- 应**自动升回**原档位
- **不能震荡**（反复升降）—— 观察至少 30 秒

- [ ] **Step 5: 手动选档位实测**

手动选「4 Mbps」：

- 自动降质应**关掉**
- 网络再差也不自动改（用户的选择优先）

- [ ] **Step 6: 清理**

- 测试设备从账号移除
- 停掉第二节点与开发版桌面端
- 恢复安装版桌面端

---

## 验收标准对照

| 设计文档 §9 条目 | 对应任务 |
| --- | --- |
| 16. 限速后自动降档且显示状态 | C1、C3、C4 |
| 17. 恢复后升回且不震荡 | C1、C3、C4 |
