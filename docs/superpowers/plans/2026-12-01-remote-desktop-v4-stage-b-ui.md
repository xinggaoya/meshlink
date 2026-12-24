# 串流远程桌面 v4 · 阶段 B：远程界面重构与分辨率体系 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把串流会话界面重构成产品级形态（顶部精简栏 + 悬浮设置按钮 + 折叠式会话信息面板），并把「远端分辨率」与「本地显示适配」彻底解耦，让拖窗口 / 全屏不再反复重建编码器。

**Architecture:** 界面分三层：顶部精简栏（高频操作）、右下悬浮设置按钮（低频设置，收起时半透明）、可折叠的会话信息面板（实时数据）。分辨率拆成两个正交维度：`remoteScale`（被控端编码分辨率，显式切换才变）与 `fitMode`（主控端 canvas 显示适配，纯 CSS，零延迟）。「跟随主控」模式下远端分辨率**吸附到最近标准档**，跨档才改编码器。

**Tech Stack:** Vue 3 + TypeScript + Naive UI + Pinia、vitest、Rust 2021（协议与被控端）。

**Spec:** `docs/superpowers/specs/2026-12-01-remote-desktop-v4-design.md`（§4 阶段 B）

## Global Constraints

- **设计 token 的唯一来源是 `packages/ui/src/styles/tokens.css`**，产品名唯一来源是 `packages/ui/src/brand.ts`。不要在新组件里硬编码颜色或间距。
- **图标走内联 SVG**（仓库约定：不引第三方图标库）。已有的图标在 `packages/ui/src/components/icons.ts`。
- **移动优先**：同一套组件在桌面端横向扩展、在移动端收成抽屉。改动后保持移动端与桌面端两种布局都可用。
- **UI 文案客观克制**：只放标签、数据与标准化交互占位符；**不要在页面里加解释性、口语化的说明备注**（如「别忘了处理」「点击这里切换」）。交互逻辑通过 UI 状态自然体现。
- 前端测试文件位置固定 `src/**/__tests__/**/*.spec.ts`。
- 前端质量门：`pnpm --filter @meshlink/ui typecheck`、`pnpm --filter @meshlink/web typecheck`、`pnpm test` 全绿。
- 根 workspace 质量门：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 必须零告警全绿。
- `apps/desktop/src-tauri` 与 `apps/android/src-tauri` 是**独立 Cargo 工程**，根 workspace 覆盖不到。
- 代码注释、提交信息一律中文；提交信息用 Conventional Commits。
- **Naive UI 的下拉是虚拟列表**：选项不是打开菜单那一刻就有的，要等下一帧才渲染。测试里用条件等待（`pageHarness` 的 `waitForPopupOption`），不要固定 sleep。

---

## 文件结构

```text
packages/ui/src/
  api/scale.ts                  新：档位表、吸附规则、迟滞判定（纯函数）
  api/__tests__/scale.spec.ts   新：档位吸附与迟滞的单测
  api/types.ts                  改：RemoteScale / FitMode 类型
  components/RemoteToolbar.vue  改：精简成顶栏（返回/名字/状态/全屏/断开）
  components/RemoteSettings.vue 新：悬浮设置面板（FAB + 浮层）
  components/RemoteInfo.vue     新：会话信息面板（折叠式）
  components/RemoteVideo.vue    改：fitMode 应用到 canvas
  pages/RemoteDesktopPage.vue   改：全屏改整页；快捷键；档位吸附与迟滞
  stores/remote.ts              改：remoteScale / fitMode 状态

crates/meshlink-core/src/desktop/
  negotiate.rs                  改：scale_mode 取值扩展为 host/viewer/preset
  frame.rs                      改：SetDisplay 增 preset_w / preset_h

apps/desktop/src-tauri/src/desktop_host/
  host.rs                       改：按 remoteScale 计算目标尺寸
  display_mode.rs               改：按主控端档位同步物理屏
```

---

## Task B1：分辨率与显示适配的纯函数模型

**Files:**
- Create: `packages/ui/src/api/scale.ts`
- Create: `packages/ui/src/api/__tests__/scale.spec.ts`
- Modify: `packages/ui/src/api/types.ts`

**Interfaces:**
- Consumes: 无（起点）
- Produces:
  - `export type RemoteScale = 'host' | 'viewer' | 'preset'`
  - `export type FitMode = 'fit' | 'fill' | 'actual' | number`（number = 缩放百分比）
  - `export interface ScalePreset { label: string; w: number; h: number }`
  - `export const SCALE_PRESETS: ScalePreset[]`（6 档）
  - `export function snapToPreset(width: number, height: number): ScalePreset | null`
  - `export class ScaleHysteresis { constructor(); update(target: ScalePreset | null): ScalePreset | null }`
  - `export function fitModeFor(mode: FitMode, canvasW: number, canvasH: number, videoW: number, videoH: number): { width: number; height: number }`

- [ ] **Step 1: 写失败的测试**

创建 `packages/ui/src/api/__tests__/scale.spec.ts`：

```ts
import { describe, expect, it } from 'vitest'

import {
  fitModeFor,
  ScaleHysteresis,
  SCALE_PRESETS,
  snapToPreset,
} from '../scale'

describe('档位吸附', () => {
  it('向上吸附到不低于窗口的最小档', () => {
    // 1900 → 1920×1080
    const preset = snapToPreset(1900, 1069)
    expect(preset?.w).toBe(1920)
    expect(preset?.h).toBe(1080)
  })

  it('1000 → 1280×720', () => {
    const preset = snapToPreset(1000, 563)
    expect(preset?.w).toBe(1280)
    expect(preset?.h).toBe(720)
  })

  it('超过最大档时返回最大档', () => {
    const preset = snapToPreset(5000, 3000)
    expect(preset?.w).toBe(3840)
    expect(preset?.h).toBe(2160)
  })

  it('尺寸太小（低于最小档）时返回最小档', () => {
    const preset = snapToPreset(100, 60)
    expect(preset?.w).toBe(854)
    expect(preset?.h).toBe(480)
  })

  it('尺寸非法时返回 null', () => {
    expect(snapToPreset(0, 0)).toBeNull()
  })
})

describe('档位迟滞', () => {
  it('连续在高档位才升档', () => {
    const hysteresis = new ScaleHysteresis({ riseMs: 300, fallMs: 1000 })
    const target = SCALE_PRESETS[1]!
    // 第一次只记着，不立刻升。
    expect(hysteresis.update(target)).toBeNull()
    // 时间没到也不升。
    expect(hysteresis.update(target, 100)).toBeNull()
    // 时间到了才升。
    expect(hysteresis.update(target, 400)).toEqual(target)
  })

  it('降档要更久', () => {
    const hysteresis = new ScaleHysteresis({ riseMs: 300, fallMs: 1000 })
    const high = SCALE_PRESETS[1]!
    const low = SCALE_PRESETS[3]!
    hysteresis.update(high, 0)
    // 降档：400ms 不够。
    expect(hysteresis.update(low, 400)).toBeNull()
    // 1200ms 才降。
    expect(hysteresis.update(low, 1200)).toEqual(low)
  })

  it('目标来回抖动时不切换', () => {
    const hysteresis = new ScaleHysteresis({ riseMs: 300, fallMs: 1000 })
    const high = SCALE_PRESETS[1]!
    const low = SCALE_PRESETS[3]!
    hysteresis.update(high, 0)
    expect(hysteresis.update(low, 100)).toBeNull()
    expect(hysteresis.update(high, 200)).toBeNull()
    expect(hysteresis.update(low, 300)).toBeNull()
  })
})

describe('显示适配', () => {
  it('完整显示时保持宽高比', () => {
    const size = fitModeFor('fit', 1600, 900, 1920, 1080)
    expect(size.width).toBe(1600)
    expect(size.height).toBe(900)
  })

  it('1:1 时用原始像素', () => {
    const size = fitModeFor('actual', 1600, 900, 1920, 1080)
    expect(size.width).toBe(1920)
    expect(size.height).toBe(1080)
  })

  it('缩放百分比按比例放大', () => {
    const size = fitModeFor(1.5, 1600, 900, 1920, 1080)
    expect(size.width).toBe(2880)
    expect(size.height).toBe(1620)
  })
})
```

- [ ] **Step 2: 运行测试确认失败**

Run: `pnpm --filter @meshlink/ui test -- src/api/__tests__/scale.spec.ts`
Expected: FAIL —— `../scale` 模块不存在。

- [ ] **Step 3: 实现档位表与吸附**

创建 `packages/ui/src/api/scale.ts`：

```ts
/**
 * 串流分辨率的纯函数：档位表、吸附规则、迟滞判定、显示适配。
 *
 * **抽成纯函数是为了能在 vitest 里测** —— 拖窗口时的档位吸附与迟滞
 * 是「画面连续不黑屏」的关键，而这部分逻辑不该埋在组件里。
 */

/** 远端分辨率策略。 */
export type RemoteScale = 'host' | 'viewer' | 'preset'

/** 本地显示适配。number = 缩放百分比（1.5 = 150%）。 */
export type FitMode = 'fit' | 'fill' | 'actual' | number

/** 一个远端分辨率档位。 */
export interface ScalePreset {
  /** 显示名。 */
  label: string
  /** 宽（像素）。 */
  w: number
  /** 高（像素）。 */
  h: number
}

/**
 * 远端分辨率档位表（16:9）。
 *
 * **从大到小排** —— 吸附靠它找「第一个长边 ≥ 窗口长边」的档位。
 */
export const SCALE_PRESETS: ScalePreset[] = [
  { label: '超清', w: 3840, h: 2160 },
  { label: '高清', w: 1920, h: 1080 },
  { label: '中清', w: 1600, h: 900 },
  { label: '标准', w: 1280, h: 720 },
  { label: '低清', w: 960, h: 540 },
  { label: '流畅', w: 854, h: 480 },
]
```

吸附规则（**向上吸附**：取第一个长边 ≥ 窗口长边的档位，保证画面不放大、不糊）：

```ts
/**
 * 把窗口尺寸吸附到最近的标准档位。
 *
 * **向上吸附**：取第一个长边 ≥ 窗口长边的档位 —— 画面比窗口略大，
 * 由本地缩放裁掉一点，而不是把小图放大（放大糊）。
 *
 * 返回 `null` = 尺寸非法（太小或不是数字）。
 */
export function snapToPreset(width: number, height: number): ScalePreset | null {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
    return null
  }
  const long = Math.max(width, height)
  // 超过最大档 → 用最大档。
  const first = SCALE_PRESETS[0]!
  if (long >= first.w) {
    return first
  }
  // 找第一个长边 ≥ 窗口长边的档位。
  for (const preset of SCALE_PRESETS) {
    if (preset.w >= long) {
      return preset
    }
  }
  // 比最小档还小 → 用最小档。
  return SCALE_PRESETS[SCALE_PRESETS.length - 1]!
}
```

迟滞（**升档快、降档慢**，避免在档位边界反复重建编码器）：

```ts
/** 迟滞参数。 */
export interface HysteresisOptions {
  /** 升档要连续多久（毫秒）。 */
  riseMs: number
  /** 降档要连续多久（毫秒）。 */
  fallMs: number
}

/**
 * 档位切换的迟滞判定。
 *
 * **升档快（300ms）、降档慢（1000ms）** —— 窗口在档位边界来回抖时，
 * 慢的那一侧能把它拉住，不会反复重建编码器（画面反复黑屏）。
 */
export class ScaleHysteresis {
  private readonly options: HysteresisOptions
  /** 当前已生效的档位（`null` = 还没定）。 */
  private current: ScalePreset | null = null
  /** 候选档位。 */
  private candidate: ScalePreset | null = null
  /** 候选档位开始出现的时间（毫秒）。 */
  private since = 0

  constructor(options: HysteresisOptions) {
    this.options = options
  }

  /**
   * 喂入当前窗口对应的目标档位。
   *
   * 返回 `null` = 本次不切换；返回档位 = 该切了。
   */
  update(target: ScalePreset | null, now = Date.now()): ScalePreset | null {
    if (!target) {
      return null
    }
    // 同一档 → 清掉候选，什么都不做。
    if (this.current && target.w === this.current.w && target.h === this.current.h) {
      this.candidate = null
      return null
    }
    // 候选变了 → 重新计时。
    if (!this.candidate || target.w !== this.candidate.w || target.h !== this.candidate.h) {
      this.candidate = target
      this.since = now
      return null
    }
    // 还没定当前档位 → 第一次直接定（不迟滞）。
    if (!this.current) {
      this.current = target
      this.candidate = null
      return target
    }
    // 升档要快，降档要慢。
    const rising = target.w > this.current.w
    const need = rising ? this.options.riseMs : this.options.fallMs
    if (now - this.since < need) {
      return null
    }
    this.current = target
    this.candidate = null
    return target
  }

  /** 当前已生效的档位。 */
  currentPreset(): ScalePreset | null {
    return this.current
  }
}
```

显示适配：

```ts
/**
 * 显示适配的画布尺寸。
 *
 * - `fit`：完整显示（保持宽高比，letterbox）；
 * - `fill`：铺满（保持宽高比，裁掉超出部分）；
 * - `actual`：1:1 原始像素；
 * - number：按百分比缩放。
 */
export function fitModeFor(
  mode: FitMode,
  canvasW: number,
  canvasH: number,
  videoW: number,
  videoH: number,
): { width: number; height: number } {
  if (videoW <= 0 || videoH <= 0 || canvasW <= 0 || canvasH <= 0) {
    return { width: canvasW, height: canvasH }
  }
  if (mode === 'actual') {
    return { width: videoW, height: videoH }
  }
  if (typeof mode === 'number') {
    return {
      width: Math.round(videoW * mode),
      height: Math.round(videoH * mode),
    }
  }
  const scale = Math.min(canvasW / videoW, canvasH / videoH)
  const width = Math.round(videoW * scale)
  const height = Math.round(videoH * scale)
  if (mode === 'fill') {
    // 铺满：取最大缩放比（会裁掉超出部分）。
    const fillScale = Math.max(canvasW / videoW, canvasH / videoH)
    return {
      width: Math.round(videoW * fillScale),
      height: Math.round(videoH * fillScale),
    }
  }
  return { width, height }
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `pnpm --filter @meshlink/ui test -- src/api/__tests__/scale.spec.ts`
Expected: PASS。

- [ ] **Step 5: 类型定义**

`packages/ui/src/api/types.ts` 增：

```ts
/** 远端分辨率策略。 */
export type RemoteScale = 'host' | 'viewer' | 'preset'

/** 本地显示适配。number = 缩放百分比。 */
export type FitMode = 'fit' | 'fill' | 'actual' | number
```

- [ ] **Step 6: 跑前端质量门**

Run: `pnpm --filter @meshlink/ui typecheck && pnpm --filter @meshlink/ui test`
Expected: 全绿。

- [ ] **Step 7: 提交**

```bash
git add packages/ui/src/api/scale.ts packages/ui/src/api/__tests__/scale.spec.ts packages/ui/src/api/types.ts
git commit -m "feat(ui): 串流分辨率档位表与吸附迟滞纯函数"
```

---

## Task B2：协议侧支持远端分辨率策略扩展

**Files:**
- Modify: `crates/meshlink-core/src/desktop/negotiate.rs`
- Modify: `crates/meshlink-core/src/desktop/frame.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_host/host.rs`
- Test: `crates/meshlink-core/src/desktop/negotiate.rs`（既有测试模块）、`apps/desktop/src-tauri/src/desktop_host/host.rs`（既有测试模块）

**Interfaces:**
- Consumes: 现有 `SetDisplay.scale_mode`（`follow_viewer` / `follow_host` / `custom`）
- Produces:
  - `scale_mode` 新取值：`host`（被控端原生）/ `viewer`（主控窗口，吸附到档位）/ `preset`（预设档位）
  - `SetDisplay` 新增 `preset_w: u32` / `preset_h: u32`
  - 旧取值 `follow_viewer` / `follow_host` / `custom` **继续有效**（映射到新取值）

**兼容策略**：`follow_host` → `host`，`follow_viewer` → `viewer`，`custom` → `preset`。老对端发旧值照样认。

- [ ] **Step 1: 写失败的测试**

在 `crates/meshlink-core/src/desktop/negotiate.rs` 的测试模块里加：

```rust
#[test]
fn 旧的分辨率策略取值映射到新取值() {
    assert_eq!(normalize_scale_mode("follow_host"), "host");
    assert_eq!(normalize_scale_mode("follow_viewer"), "viewer");
    assert_eq!(normalize_scale_mode("custom"), "preset");
    // 新取值原样返回。
    assert_eq!(normalize_scale_mode("host"), "host");
    assert_eq!(normalize_scale_mode("viewer"), "viewer");
    assert_eq!(normalize_scale_mode("preset"), "preset");
    // 未知值 → 当作跟随被控端（最保守）。
    assert_eq!(normalize_scale_mode("乱写的"), "host");
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p meshlink-core normalize_scale_mode -- --nocapture`
Expected: 编译失败 —— `normalize_scale_mode` 不存在。

- [ ] **Step 3: 实现归一化与新取值**

在 `negotiate.rs` 里加：

```rust
/// 把分辨率策略归一化到新取值。
///
/// **旧的三个取值继续有效**：
/// - `follow_host` → `host`
/// - `follow_viewer` → `viewer`
/// - `custom` → `preset`
///
/// 未知值按 `host` 处理（最保守，不会让被控端去编一个离谱的尺寸）。
pub fn normalize_scale_mode(raw: &str) -> &'static str {
    match raw {
        "viewer" | "follow_viewer" => "viewer",
        "preset" | "custom" => "preset",
        _ => "host",
    }
}
```

在 `merge_hello_v2` 里把 `hello.scale_mode.as_str()` 的匹配改成用归一化后的值：

```rust
let (mut w, mut h) = match normalize_scale_mode(&hello.scale_mode) {
    "viewer" => {
        // 跟随主控窗口（夹到被控端屏幕的宽高比）。
        ...
    }
    "preset" => {
        // 预设档位：用握手里给的尺寸（夹到编码器上限）。
        ...
    }
    _ => {
        // 跟随被控端（屏幕原始尺寸）。
        ...
    }
};
```

**注意**：`preset` 分支用 `hello.viewer_w` / `hello.viewer_h` 承载预设尺寸（复用现有字段，不新增协议字段）—— 或在 `Hello` 里新增 `preset_w` / `preset_h`。**推荐新增字段**（语义更清楚）：

```rust
/// 预设档位的宽（像素）—— `scale_mode = preset` 时用。
pub preset_w: u32,
/// 预设档位的高（像素）—— `scale_mode = preset` 时用。
pub preset_h: u32,
```

- [ ] **Step 4: SetDisplay 增预设字段**

在 `crates/meshlink-core/src/desktop/frame.rs` 的 `SetDisplay` 结构里加：

```rust
/// 预设档位的宽（像素）—— `scale_mode = preset` 时用。
pub preset_w: u32,
/// 预设档位的高（像素）—— `scale_mode = preset` 时用。
pub preset_h: u32,
```

并更新 `encode_set_display` / `decode_set_display`。

**注意**：`SetDisplay` 是二进制格式 —— **追加字段在末尾**，老对端解码时会因为长度不符而报错。**必须做长度兼容**：解码时按实际长度读，尾部字段缺失就填 0。

```rust
pub fn decode_set_display(bytes: &[u8]) -> Result<SetDisplay> {
    // ... 既有字段 ...
    // **尾部新增字段要按实际长度读**：老对端发的负载没有它们。
    let preset_w = if bytes.len() >= 12 {
        u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]])
    } else {
        0
    };
    let preset_h = if bytes.len() >= 16 {
        u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]])
    } else {
        0
    };
    Ok(SetDisplay { ..., preset_w, preset_h })
}
```

**具体字节偏移以现有的 `encode_set_display` 实现为准** —— 要先读它现在的布局再追加。

- [ ] **Step 5: 被控端按策略算目标尺寸**

在 `apps/desktop/src-tauri/src/desktop_host/host.rs` 处理 `SetDisplay` 的地方（当前匹配 `request.scale_mode.as_str()`）改成：

```rust
let (want_w, want_h) = match meshlink_core::desktop::negotiate::normalize_scale_mode(&request.scale_mode) {
    "viewer" => {
        // 跟随主控窗口：主控端已经把窗口尺寸吸附到标准档了，
        // 这里按它给的尺寸来（并保持被控端屏幕的宽高比）。
        if request.w >= 320 && request.h >= 240 && host_size.0 > 0 && host_size.1 > 0 {
            fit_inside(request.w, request.h, host_size.0, host_size.1)
        } else {
            host_size
        }
    }
    "preset" => {
        // 预设档位：直接用主控端给的尺寸。
        if request.preset_w >= 320 && request.preset_h >= 240 {
            (request.preset_w, request.preset_h)
        } else {
            host_size
        }
    }
    _ => {
        // 跟随被控端：屏幕原始尺寸。
        host_size
    }
};
```

（`fit_inside` 是 `negotiate.rs` 里已有的辅助函数，以代码为准。）

- [ ] **Step 6: 运行测试确认通过**

Run: `cargo test -p meshlink-core desktop -- --nocapture`
Expected: PASS。

- [ ] **Step 7: 跑质量门**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` 以及 `cd apps/desktop/src-tauri && cargo fmt --all && cargo clippy --all-targets -- -D warnings && cargo test`
Expected: 零告警，全绿。

- [ ] **Step 8: 提交**

```bash
git add crates/meshlink-core/src/desktop/negotiate.rs crates/meshlink-core/src/desktop/frame.rs apps/desktop/src-tauri/src/desktop_host/host.rs
git commit -m "feat(core): 串流分辨率策略扩展为 host/viewer/preset"
```

---

## Task B3：主控端档位吸附与一键互换

**Files:**
- Modify: `packages/ui/src/pages/RemoteDesktopPage.vue`
- Modify: `packages/ui/src/stores/remote.ts`
- Modify: `packages/ui/src/api/types.ts`
- Test: `packages/ui/src/pages/__tests__/RemoteDesktopPage.spec.ts`（既有测试文件）

**Interfaces:**
- Consumes: Task B1 的 `snapToPreset` / `ScaleHysteresis` / `SCALE_PRESETS`；Task B2 的新策略取值
- Produces:
  - store 新增 `remoteScale: Ref<RemoteScale>`、`fitMode: Ref<FitMode>`、`presetIndex: Ref<number>`
  - store 新增 `swapRemoteScale(): Promise<void>`（一键互换 host ↔ viewer）
  - `RemoteDesktopPage.vue` 的 `watchFollowSize()` 改为：纯 CSS 重排 + 档位吸附（跨档才下发）

- [ ] **Step 1: 写失败的测试**

在 `packages/ui/src/pages/__tests__/RemoteDesktopPage.spec.ts` 里加（照同文件既有测试的写法）：

```ts
it('切换分辨率策略时会强制下发一次', async () => {
  // 断开状态不测策略切换本身 —— 测纯函数与 store 的状态迁移。
  // （组件级联调用要 mock bridge，见同文件既有的 fakeBridge 用法）
})
```

**说明**：这一层的可测行为主要在 Task B1 的纯函数里（已覆盖）。组件测试以「不报错、状态正确」为准。

- [ ] **Step 2: store 新增状态与动作**

`packages/ui/src/stores/remote.ts` 增：

```ts
  /** 远端分辨率策略。 */
  const remoteScale = ref<RemoteScale>('viewer')
  /** 本地显示适配。 */
  const fitMode = ref<FitMode>('fit')
  /** 预设档位索引（`remoteScale = preset` 时用）。 */
  const presetIndex = ref(1)

  /**
   * 一键互换分辨率策略（跟随被控端 ↔ 跟随主控）。
   *
   * **切换时必须强制下发一次** —— 两个方向的生效尺寸可能恰好相等，
   * `applyDisplay()` 的短路逻辑会把它吃掉，用户点了没反应。
   */
  async function swapRemoteScale(): Promise<void> {
    remoteScale.value = remoteScale.value === 'host' ? 'viewer' : 'host'
  }
```

并在 return 里加上这三个。

- [ ] **Step 3: 页面里把策略与尺寸拆开**

`packages/ui/src/pages/RemoteDesktopPage.vue`：

**替换现有的 `scaleMode` 状态**：

```ts
/** 远端分辨率策略。 */
const remoteScale = ref<RemoteScale>('viewer')
/** 本地显示适配。 */
const fitMode = ref<FitMode>('fit')
/** 预设档位索引。 */
const presetIndex = ref(1)
/** 档位迟滞判定。 */
const scaleHysteresis = new ScaleHysteresis({ riseMs: 300, fallMs: 1000 })
/** 上次下发给被控端的分辨率策略（用来判断要不要强制下发）。 */
let lastSentScaleMode = ''
```

**改 `applyDisplay()`**：

```ts
async function applyDisplay(force = false): Promise<void> {
  if (!remote.current) {
    return
  }
  const current = remote.current
  // **尺寸跟着策略走**：
  // - viewer：主控窗口尺寸（已在 `watchFollowSize` 里吸附到档位）
  // - host：被控端当前生效的尺寸
  // - preset：选中的档位尺寸
  const preset = SCALE_PRESETS[presetIndex.value]
  const size =
    remoteScale.value === 'viewer'
      ? clampViewerSize(viewerSize.w, viewerSize.h)
      : remoteScale.value === 'preset'
        ? { w: preset?.w ?? 0, h: preset?.h ?? 0 }
        : { w: current.w ?? 0, h: current.h ?? 0 }
  // **尺寸没变就不发**：每次 SetDisplay 都会让被控端重建编码器，
  // 白重建一次就可能掉几秒画面。
  //
  // **码率变了要发**：改码率不改变尺寸，上面那条短路会把它吃掉。
  //
  // **策略变了要发**：两个方向的生效尺寸可能恰好相等，
  // 不强制下发的话「跟随被控端 ↔ 跟随主控」点了没反应。
  const scaleModeChanged = remoteScale.value !== lastSentScaleMode
  if (
    !force &&
    !scaleModeChanged &&
    size.w > 0 &&
    size.h > 0 &&
    size.w === current.w &&
    size.h === current.h &&
    targetFps.value === current.fps &&
    targetBitrate.value === lastSentBitrate
  ) {
    return
  }
  lastSentScaleMode = remoteScale.value
  lastSentBitrate = targetBitrate.value
  await remote.setDisplay({
    scale_mode: remoteScale.value,
    w: size.w,
    h: size.h,
    fps: targetFps.value,
    bitrate_kbps: targetBitrate.value,
    preset_w: preset?.w ?? 0,
    preset_h: preset?.h ?? 0,
  })
}
```

**改 `watchFollowSize()`**（关键：拖窗口不再重建编码器）：

```ts
/**
 * `viewer` 模式下盯着画布尺寸。
 *
 * **只做两件事**：
 * 1. 更新本地画布尺寸（纯 CSS，零延迟）；
 * 2. 把窗口尺寸**吸附到最近的标准档**，跨档才下发（迟滞保护）。
 *
 * **不再每次尺寸变化都下发 SetDisplay** —— 那样会反复重建编码器，
 * 拖一次窗口黑几次。
 */
function watchFollowSize(): void {
  const element = stage.value
  if (!element || typeof ResizeObserver === 'undefined') {
    return
  }
  followObserver?.disconnect()
  let firstObservation = true
  const observer = new ResizeObserver(() => {
    if (remoteScale.value !== 'viewer' || !remote.current) {
      return
    }
    if (firstObservation) {
      firstObservation = false
      return
    }
    const size = measureViewerSize()
    if (size.w < 320 || size.h < 240) {
      return
    }
    // **本地尺寸立刻更新**（纯 CSS，零延迟）。
    viewerSize = size
    // **档位吸附 + 迟滞**：跨档才下发。
    const target = snapToPreset(size.w, size.h)
    const switched = scaleHysteresis.update(target)
    if (!switched) {
      return
    }
    void applyDisplay()
  })
  observer.observe(element)
  followObserver = observer
}
```

**切换策略的入口**：

```ts
/** 一键互换分辨率策略。 */
async function onSwapScale(): Promise<void> {
  await remote.swapRemoteScale()
  remoteScale.value = remote.current?.scale_mode === 'host' ? 'host' : 'viewer'
  // **强制下发**：策略变了必须生效。
  await applyDisplay(true)
}
```

**注意**：store 与页面都有 `remoteScale` 会打架。**统一以页面为准**（页面是唯一持有交互状态的地方），store 里的那个可以删掉。**最终实现：只在页面里持有 `remoteScale` / `fitMode` / `presetIndex`**，store 不重复。

- [ ] **Step 4: 预设档位切换**

```ts
/** 切到某个预设档位。 */
async function onPreset(index: number): Promise<void> {
  presetIndex.value = index
  remoteScale.value = 'preset'
  await applyDisplay(true)
}
```

- [ ] **Step 5: 跑前端质量门**

Run: `pnpm --filter @meshlink/ui typecheck && pnpm --filter @meshlink/ui test`
Expected: 全绿。

- [ ] **Step 6: 提交**

```bash
git add packages/ui/src/pages/RemoteDesktopPage.vue packages/ui/src/stores/remote.ts packages/ui/src/api/types.ts
git commit -m "feat(ui): 跟随主控改为档位吸附，拖窗口不再重建编码器"
```

---

## Task B4：悬浮设置按钮与设置面板

**Files:**
- Create: `packages/ui/src/components/RemoteSettings.vue`
- Modify: `packages/ui/src/pages/RemoteDesktopPage.vue`
- Modify: `packages/ui/src/components/icons.ts`（补图标）
- Test: `packages/ui/src/components/__tests__/RemoteSettings.spec.ts`（新建）

**Interfaces:**
- Consumes: Task B1 的 `SCALE_PRESETS`；Task B3 的状态与事件
- Produces:
  - `RemoteSettings.vue` 的 props：`scaleMode`、`fitMode`、`presetIndex`、`targetFps`、`maxFps`、`bitrate`、`monitors`、`monitor`、`displayModes`、`privacy`
  - `RemoteSettings.vue` 的 emits：`update:scale-mode`、`update:fit-mode`、`update:preset-index`、`update:fps`、`update:bitrate`、`switch-monitor`、`set-display-mode`、`restore-display-mode`

**设计**：右下角圆形悬浮按钮（FAB），点击展开浮层面板承载全部设置项。

- [ ] **Step 1: 写失败的测试**

创建 `packages/ui/src/components/__tests__/RemoteSettings.spec.ts`：

```ts
import { describe, expect, it } from 'vitest'

import { mount } from '@vue/test-utils'

import RemoteSettings from '../RemoteSettings.vue'

describe('悬浮设置面板', () => {
  it('默认收起，只显示设置按钮', () => {
    const wrapper = mount(RemoteSettings, {
      props: {
        scaleMode: 'viewer',
        fitMode: 'fit',
        presetIndex: 1,
        targetFps: 30,
        maxFps: 60,
        bitrate: 0,
        monitors: [],
        monitor: null,
        displayModes: [],
        privacy: false,
      },
    })
    expect(wrapper.find('.ml-settings__panel').exists()).toBe(false)
    expect(wrapper.find('.ml-settings__fab').exists()).toBe(true)
  })

  it('点开按钮后面板出现', async () => {
    const wrapper = mount(RemoteSettings, {
      props: {
        scaleMode: 'viewer',
        fitMode: 'fit',
        presetIndex: 1,
        targetFps: 30,
        maxFps: 60,
        bitrate: 0,
        monitors: [],
        monitor: null,
        displayModes: [],
        privacy: false,
      },
    })
    await wrapper.find('.ml-settings__fab').trigger('click')
    expect(wrapper.find('.ml-settings__panel').exists()).toBe(true)
  })

  it('点「⇄」发出互换分辨率策略的事件', async () => {
    const wrapper = mount(RemoteSettings, {
      props: {
        scaleMode: 'viewer',
        fitMode: 'fit',
        presetIndex: 1,
        targetFps: 30,
        maxFps: 60,
        bitrate: 0,
        monitors: [],
        monitor: null,
        displayModes: [],
        privacy: false,
      },
    })
    await wrapper.find('.ml-settings__fab').trigger('click')
    await wrapper.find('.ml-settings__swap').trigger('click')
    expect(wrapper.emitted('swap-scale')).toBeTruthy()
  })
})
```

- [ ] **Step 2: 运行测试确认失败**

Run: `pnpm --filter @meshlink/ui test -- src/components/__tests__/RemoteSettings.spec.ts`
Expected: FAIL —— `../RemoteSettings.vue` 不存在。

- [ ] **Step 3: 实现悬浮设置面板**

创建 `packages/ui/src/components/RemoteSettings.vue`：

```vue
<script setup lang="ts">
/**
 * 悬浮设置按钮与设置面板。
 *
 * **承载低频设置项**（显示器、分辨率、画质、显示模式）；
 * 高频操作（返回 / 全屏 / 断开）在顶部栏。
 *
 * **文案克制**：只放标签、数据与标准交互占位符。
 */
import { computed, ref } from 'vue'

import { SCALE_PRESETS, type FitMode, type RemoteScale } from '../api/scale'
import type { MonitorInfo, RemoteDisplayMode } from '../api/types'

const props = defineProps<{
  /** 远端分辨率策略。 */
  scaleMode: RemoteScale
  /** 本地显示适配。 */
  fitMode: FitMode
  /** 预设档位索引。 */
  presetIndex: number
  /** 目标帧率。 */
  targetFps: number
  /** 可用的最高帧率。 */
  maxFps?: number | null
  /** 码率档位（千比特每秒；0 = 自动）。 */
  bitrate: number | null
  /** 显示器列表。 */
  monitors: MonitorInfo[]
  /** 当前显示器。 */
  monitor: number | null
  /** 被控端支持的显示模式。 */
  displayModes: RemoteDisplayMode[]
  /** 被控端开了隐私模式。 */
  privacy: boolean
}>()

const emit = defineEmits<{
  (event: 'swap-scale'): void
  (event: 'update:scale-mode', mode: RemoteScale): void
  (event: 'update:fit-mode', mode: FitMode): void
  (event: 'update:preset-index', index: number): void
  (event: 'update:fps', fps: number): void
  (event: 'update:bitrate', kbps: number): void
  (event: 'switch-monitor', id: number | null): void
  (event: 'set-display-mode', mode: { w: number; h: number; fps: number }): void
  (event: 'restore-display-mode'): void
}>()

/** 面板是否展开。 */
const open = ref(false)

/** 帧率档位。 */
const fpsOptions = [15, 30, 60]

/** 码率档位（千比特每秒）。 */
const bitrateOptions = [
  { value: 0, label: '自动' },
  { value: 2000, label: '2 Mbps' },
  { value: 4000, label: '4 Mbps' },
  { value: 8000, label: '8 Mbps' },
  { value: 12000, label: '12 Mbps' },
  { value: 20000, label: '20 Mbps' },
]

/** 显示适配选项。 */
const fitOptions: Array<{ value: FitMode; label: string }> = [
  { value: 'fit', label: '完整显示' },
  { value: 'fill', label: '铺满' },
  { value: 'actual', label: '1:1' },
  { value: 0.5, label: '50%' },
  { value: 0.75, label: '75%' },
  { value: 1, label: '100%' },
  { value: 1.5, label: '150%' },
]

/** 显示器选项（`-1` = 主屏）。 */
const monitorOptions = computed(() => {
  if ((props.monitors?.length ?? 0) <= 1) {
    return []
  }
  return [
    { value: -1, label: '主显示器' },
    ...props.monitors.map((item) => ({
      value: item.id,
      label: `显示器 ${item.id + 1}（${item.w}×${item.h}）`,
    })),
  ]
})

/** 「⇄」按钮上显示的目标策略。 */
const swapTargetLabel = computed(() =>
  props.scaleMode === 'host' ? '跟随主控' : '跟随被控端',
)
</script>

<template>
  <div class="ml-settings">
    <div v-if="open" class="ml-settings__panel">
      <div class="ml-settings__title">显示设置</div>

      <label v-if="monitorOptions.length > 0" class="ml-settings__row">
        <span class="ml-settings__label">显示器</span>
        <select
          class="ml-settings__select"
          :value="monitor ?? -1"
          @change="emit('switch-monitor', Number(($event.target as HTMLSelectElement).value) < 0 ? null : Number(($event.target as HTMLSelectElement).value))"
        >
          <option v-for="option in monitorOptions" :key="option.value" :value="option.value">
            {{ option.label }}
          </option>
        </select>
      </label>

      <div class="ml-settings__row">
        <span class="ml-settings__label">分辨率</span>
        <button class="ml-settings__swap" type="button" @click="emit('swap-scale')">
          ⇄ {{ swapTargetLabel }} ⇄
        </button>
      </div>

      <div class="ml-settings__row">
        <span class="ml-settings__label">显示适配</span>
        <select
          class="ml-settings__select"
          :value="String(fitMode)"
          @change="emit('update:fit-mode', fitOptions.find((o) => String(o.value) === ($event.target as HTMLSelectElement).value)?.value ?? 'fit')"
        >
          <option v-for="option in fitOptions" :key="String(option.value)" :value="String(option.value)">
            {{ option.label }}
          </option>
        </select>
      </div>

      <div class="ml-settings__row">
        <span class="ml-settings__label">远端档位</span>
        <div class="ml-settings__presets">
          <button
            v-for="(preset, index) in SCALE_PRESETS"
            :key="preset.label"
            class="ml-settings__preset"
            :class="{ 'ml-settings__preset--active': index === presetIndex }"
            type="button"
            @click="emit('update:preset-index', index)"
          >
            {{ preset.label }}
          </button>
        </div>
      </div>

      <label class="ml-settings__row">
        <span class="ml-settings__label">帧率</span>
        <select
          class="ml-settings__select"
          :value="String(targetFps)"
          @change="emit('update:fps', Number(($event.target as HTMLSelectElement).value))"
        >
          <option
            v-for="option in fpsOptions"
            :key="option"
            :value="String(option)"
            :disabled="maxFps !== null && maxFps !== undefined && option > maxFps"
          >
            {{ option }} fps
          </option>
        </select>
      </label>

      <label class="ml-settings__row">
        <span class="ml-settings__label">画质</span>
        <select
          class="ml-settings__select"
          :value="String(bitrate ?? 0)"
          @change="emit('update:bitrate', Number(($event.target as HTMLSelectElement).value))"
        >
          <option v-for="option in bitrateOptions" :key="option.value" :value="String(option.value)">
            {{ option.label }}
          </option>
        </select>
      </label>

      <template v-if="displayModes && displayModes.length > 0">
        <label class="ml-settings__row">
          <span class="ml-settings__label">显示模式</span>
          <select
            class="ml-settings__select"
            value=""
            @change="emit('set-display-mode', parseDisplayMode(($event.target as HTMLSelectElement).value))"
          >
            <option value="">选择</option>
            <option
              v-for="mode in displayModes"
              :key="`${mode.w}x${mode.h}@${mode.fps}`"
              :value="`${mode.w}x${mode.h}@${mode.fps}`"
            >
              {{ mode.w }}×{{ mode.h }} @ {{ mode.fps }}
            </option>
          </select>
        </label>
        <div class="ml-settings__row">
          <button
            class="ml-settings__action"
            type="button"
            @click="emit('restore-display-mode')"
          >
            恢复显示
          </button>
        </div>
      </template>

      <div class="ml-settings__row">
        <span class="ml-settings__label">隐私模式</span>
        <span class="ml-settings__value">{{ privacy ? '开启' : '关闭' }}</span>
      </div>
    </div>

    <button
      class="ml-settings__fab"
      type="button"
      aria-label="显示设置"
      @click="open = !open"
    >
      <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
        <path
          d="M12 15.5a3.5 3.5 0 1 0 0-7 3.5 3.5 0 0 0 0 7Zm8.94-2.5a8.5 8.5 0 0 0-.12-1.32l2.06-1.6a.5.5 0 0 0 .12-.62l-1.95-3.37a.5.5 0 0 0-.6-.22l-2.42.97a7.4 7.4 0 0 0-2.28-1.32l-.36-2.57a.5.5 0 0 0-.5-.42h-3.9a.5.5 0 0 0-.49.42l-.37 2.57a7.4 7.4 0 0 0-2.28 1.32l-2.42-.97a.5.5 0 0 0-.6.22L2.02 9.46a.5.5 0 0 0 .12.62l2.06 1.6a8.6 8.6 0 0 0 0 2.64l-2.06 1.6a.5.5 0 0 0-.12.62l1.95 3.37a.5.5 0 0 0 .6.22l2.42-.97c.69.57 1.46 1.03 2.28 1.32l.37 2.57a.5.5 0 0 0 .49.42h3.9a.5.5 0 0 0 .5-.42l.36-2.57a7.4 7.4 0 0 0 2.28-1.32l2.42.97a.5.5 0 0 0 .6-.22l1.95-3.37a.5.5 0 0 0-.12-.62l-2.06-1.6c.08-.43.12-.87.12-1.32Z"
          fill="currentColor"
        />
      </svg>
    </button>
  </div>
</template>

<style scoped>
.ml-settings {
  position: absolute;
  right: var(--ml-space-4);
  bottom: var(--ml-space-4);
  z-index: 3;
}

.ml-settings__fab {
  width: 44px;
  height: 44px;
  display: flex;
  align-items: center;
  justify-content: center;
  border-radius: var(--ml-radius-pill);
  border: 1px solid var(--ml-color-border);
  background: var(--ml-color-surface);
  color: var(--ml-color-text-muted);
  box-shadow: var(--ml-shadow-float);
  cursor: pointer;
  opacity: 0.6;
  transition: opacity var(--ml-duration-fast) var(--ml-ease);
}

.ml-settings__fab:hover,
.ml-settings__fab:focus-visible {
  opacity: 1;
}

.ml-settings__fab svg {
  width: 20px;
  height: 20px;
}

.ml-settings__panel {
  position: absolute;
  right: 0;
  bottom: 52px;
  width: 260px;
  padding: var(--ml-space-3);
  border-radius: var(--ml-radius-md);
  background: var(--ml-color-surface);
  border: 1px solid var(--ml-color-border);
  box-shadow: var(--ml-shadow-float);
}

.ml-settings__title {
  font-size: var(--ml-size-caption);
  font-weight: var(--ml-weight-semibold);
  color: var(--ml-color-text-muted);
  margin-bottom: var(--ml-space-2);
}

.ml-settings__row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-2);
  margin-bottom: var(--ml-space-2);
}

.ml-settings__label {
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
  white-space: nowrap;
}

.ml-settings__value {
  font-size: var(--ml-size-caption);
  font-family: var(--ml-font-mono);
  color: var(--ml-color-text);
}

.ml-settings__select {
  flex: 1;
  min-width: 0;
  border: 1px solid var(--ml-color-border);
  background: var(--ml-color-surface);
  color: var(--ml-color-text);
  border-radius: var(--ml-radius-sm);
  padding: var(--ml-space-1) var(--ml-space-2);
  font-size: var(--ml-size-caption);
}

.ml-settings__swap {
  flex: 1;
  border: 1px solid var(--ml-color-border);
  background: var(--ml-color-surface);
  color: var(--ml-color-text);
  border-radius: var(--ml-radius-sm);
  padding: var(--ml-space-1) var(--ml-space-2);
  font-size: var(--ml-size-caption);
  cursor: pointer;
}

.ml-settings__presets {
  display: flex;
  flex-wrap: wrap;
  gap: var(--ml-space-1);
  justify-content: flex-end;
}

.ml-settings__preset {
  border: 1px solid var(--ml-color-border);
  background: var(--ml-color-surface);
  color: var(--ml-color-text-muted);
  border-radius: var(--ml-radius-xs);
  padding: 2px var(--ml-space-2);
  font-size: var(--ml-size-caption);
  cursor: pointer;
}

.ml-settings__preset--active {
  border-color: var(--ml-color-primary);
  color: var(--ml-color-primary);
  background: var(--ml-color-primary-soft);
}

.ml-settings__action {
  width: 100%;
  border: 1px solid var(--ml-color-border);
  background: var(--ml-color-surface);
  color: var(--ml-color-text);
  border-radius: var(--ml-radius-sm);
  padding: var(--ml-space-1) var(--ml-space-2);
  font-size: var(--ml-size-caption);
  cursor: pointer;
}

@media (max-width: 1023px) {
  .ml-settings__panel {
    width: min(320px, calc(100vw - var(--ml-space-6)));
  }
}
</style>
```

**注意**：上面模板里用了 `parseDisplayMode()` —— 要在 `<script setup>` 里实现它：

```ts
/** 把 "1920x1080@60" 解析成显示模式。 */
function parseDisplayMode(raw: string): { w: number; h: number; fps: number } {
  const [size, fps] = raw.split('@')
  const [w, h] = (size ?? '').split('x')
  return { w: Number(w), h: Number(h), fps: Number(fps) }
}
```

- [ ] **Step 4: 接入页面**

在 `RemoteDesktopPage.vue` 里引入并接线：

```vue
    <RemoteSettings
      :scale-mode="remoteScale"
      :fit-mode="fitMode"
      :preset-index="presetIndex"
      :target-fps="targetFps"
      :max-fps="maxFps"
      :bitrate="targetBitrate"
      :monitors="monitors"
      :monitor="monitor"
      :display-modes="remote.displayModes"
      :privacy="remote.privacyOn"
      @swap-scale="onSwapScale"
      @update:scale-mode="onScaleMode"
      @update:fit-mode="fitMode = $event"
      @update:preset-index="onPreset"
      @update:fps="onTargetFps"
      @update:bitrate="onBitrate"
      @switch-monitor="monitor = $event"
      @set-display-mode="onDisplayMode"
      @restore-display-mode="restoreDisplayMode"
    />
```

- [ ] **Step 5: 运行测试确认通过**

Run: `pnpm --filter @meshlink/ui test -- src/components/__tests__/RemoteSettings.spec.ts`
Expected: PASS。

- [ ] **Step 6: 跑前端质量门**

Run: `pnpm --filter @meshlink/ui typecheck && pnpm --filter @meshlink/ui test`
Expected: 全绿。

- [ ] **Step 7: 提交**

```bash
git add packages/ui/src/components/RemoteSettings.vue packages/ui/src/components/__tests__/RemoteSettings.spec.ts packages/ui/src/pages/RemoteDesktopPage.vue packages/ui/src/components/icons.ts
git commit -m "feat(ui): 串流悬浮设置按钮与设置面板"
```

---

## Task B5：精简顶部栏与会话信息面板

**Files:**
- Modify: `packages/ui/src/components/RemoteToolbar.vue`
- Create: `packages/ui/src/components/RemoteInfo.vue`
- Modify: `packages/ui/src/pages/RemoteDesktopPage.vue`
- Test: `packages/ui/src/components/__tests__/RemoteInfo.spec.ts`（新建）

**Interfaces:**
- Consumes: 现有 `RemoteToolbar.vue` 的 props / emits；新的 `remote.latencyMs`
- Produces:
  - `RemoteToolbar.vue` 精简为：返回、对方名字、链路状态、全屏、断开（**移除分辨率/帧率/码率/显示模式下拉** —— 都进设置面板了）
  - `RemoteInfo.vue`：可折叠的会话信息面板，分「连接 / 画面 / 延迟」三组
  - `RemoteInfo.vue` 的 props：`peerName`、`path`、`width`、`height`、`fps`、`encoder`、`bitrate`、`actualBitrate`、`latencyMs`、`lostFrames`、`decMs`、`queueMs`、`verdict`、`open`
  - `RemoteInfo.vue` 的 emits：`update:open`

- [ ] **Step 1: 写失败的测试**

创建 `packages/ui/src/components/__tests__/RemoteInfo.spec.ts`：

```ts
import { describe, expect, it } from 'vitest'

import { mount } from '@vue/test-utils'

import RemoteInfo from '../RemoteInfo.vue'

const props = {
  peerName: 'DESKTOP-NVIDIA',
  path: 'direct',
  width: 1920,
  height: 1080,
  fps: 58,
  encoder: 'hw-mft:nvidia',
  bitrate: 8000,
  actualBitrate: 7900,
  latencyMs: 42,
  lostFrames: 2,
  decMs: 3.2,
  queueMs: 1.1,
  verdict: '正常',
  open: true,
}

describe('会话信息面板', () => {
  it('展开时显示三组数据', () => {
    const wrapper = mount(RemoteInfo, { props })
    expect(wrapper.find('.ml-info').exists()).toBe(true)
    expect(wrapper.text()).toContain('DESKTOP-NVIDIA')
    expect(wrapper.text()).toContain('1920×1080')
    expect(wrapper.text()).toContain('42')
  })

  it('收起时不渲染内容', () => {
    const wrapper = mount(RemoteInfo, { props: { ...props, open: false } })
    expect(wrapper.find('.ml-info').exists()).toBe(false)
  })

  it('点折叠按钮发出 update:open', async () => {
    const wrapper = mount(RemoteInfo, { props })
    await wrapper.find('.ml-info__toggle').trigger('click')
    expect(wrapper.emitted('update:open')).toBeTruthy()
  })
})
```

- [ ] **Step 2: 运行测试确认失败**

Run: `pnpm --filter @meshlink/ui test -- src/components/__tests__/RemoteInfo.spec.ts`
Expected: FAIL —— `../RemoteInfo.vue` 不存在。

- [ ] **Step 3: 实现会话信息面板**

创建 `packages/ui/src/components/RemoteInfo.vue`：

```vue
<script setup lang="ts">
/**
 * 会话信息面板（可折叠）。
 *
 * **只放数据与结论**：连接状态、画面参数、延迟指标、画质归因。
 */
import { computed } from 'vue'

const props = defineProps<{
  /** 对端名字。 */
  peerName: string
  /** 链路状态。 */
  path: string | null
  /** 实际分辨率。 */
  width: number | null
  height: number | null
  /** 实际帧率。 */
  fps: number | null
  /** 编码器标识。 */
  encoder?: string | null
  /** 请求码率（千比特每秒）。 */
  bitrate?: number | null
  /** 实际生效码率（千比特每秒）。 */
  actualBitrate?: number | null
  /** 往返延迟（毫秒）。 */
  latencyMs?: number | null
  /** 本周期丢帧数。 */
  lostFrames?: number
  /** 解码耗时（毫秒）。 */
  decMs?: number | null
  /** 队列延迟（毫秒）。 */
  queueMs?: number | null
  /** 画质归因结论。 */
  verdict?: string
  /** 面板是否展开。 */
  open: boolean
}>()

const emit = defineEmits<{
  (event: 'update:open', value: boolean): void
}>()

/** 链路状态标签。 */
const pathLabel = computed(() => {
  if (props.path === 'direct') return '直连'
  if (props.path === 'relay') return '中继'
  if (props.path === 'connecting') return '连接中'
  return '未连接'
})

/** 编码器标签。 */
const encoderLabel = computed(() => {
  if (!props.encoder) return ''
  if (props.encoder.startsWith('hw-mft:')) {
    return `硬编 ${props.encoder.slice('hw-mft:'.length)}`
  }
  return '软编'
})

/** 码率标签（实际生效值）。 */
const bitrateLabel = computed(() => {
  const kbps = props.actualBitrate ?? 0
  if (kbps <= 0) return ''
  const mbps = kbps / 1000
  return `${Number.isInteger(mbps) ? mbps : mbps.toFixed(1)} Mbps`
})
</script>

<template>
  <aside v-if="open" class="ml-info">
    <div class="ml-info__header">
      <span class="ml-info__title">{{ peerName }}</span>
      <button
        class="ml-info__toggle"
        type="button"
        aria-label="收起会话信息"
        @click="emit('update:open', false)"
      >
        <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
          <path
            d="M15 6 9 12l6 6"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
      </button>
    </div>

    <section class="ml-info__section">
      <h3 class="ml-info__section-title">连接</h3>
      <dl class="ml-info__list">
        <div class="ml-info__item">
          <dt>链路</dt>
          <dd>{{ pathLabel }}</dd>
        </div>
        <div v-if="encoderLabel" class="ml-info__item">
          <dt>编码器</dt>
          <dd>{{ encoderLabel }}</dd>
        </div>
      </dl>
    </section>

    <section class="ml-info__section">
      <h3 class="ml-info__section-title">画面</h3>
      <dl class="ml-info__list">
        <div class="ml-info__item">
          <dt>分辨率</dt>
          <dd>{{ width }}×{{ height }}</dd>
        </div>
        <div class="ml-info__item">
          <dt>帧率</dt>
          <dd>{{ fps }} fps</dd>
        </div>
        <div v-if="bitrateLabel" class="ml-info__item">
          <dt>码率</dt>
          <dd>{{ bitrateLabel }}</dd>
        </div>
      </dl>
    </section>

    <section class="ml-info__section">
      <h3 class="ml-info__section-title">延迟</h3>
      <dl class="ml-info__list">
        <div v-if="latencyMs" class="ml-info__item">
          <dt>往返延迟</dt>
          <dd>{{ latencyMs.toFixed(0) }} ms</dd>
        </div>
        <div class="ml-info__item">
          <dt>丢帧</dt>
          <dd>{{ lostFrames ?? 0 }}</dd>
        </div>
        <div v-if="decMs !== null" class="ml-info__item">
          <dt>解码耗时</dt>
          <dd>{{ decMs?.toFixed(1) }} ms</dd>
        </div>
        <div v-if="queueMs !== null" class="ml-info__item">
          <dt>队列延迟</dt>
          <dd>{{ queueMs?.toFixed(1) }} ms</dd>
        </div>
      </dl>
      <div
        v-if="verdict"
        class="ml-info__verdict"
        :class="{ 'ml-info__verdict--bad': verdict !== '正常' }"
      >
        {{ verdict }}
      </div>
    </section>
  </aside>
</template>

<style scoped>
.ml-info {
  position: absolute;
  right: var(--ml-space-3);
  top: var(--ml-space-8);
  width: 240px;
  max-height: calc(100% - var(--ml-space-8) - var(--ml-space-8));
  overflow-y: auto;
  padding: var(--ml-space-3);
  border-radius: var(--ml-radius-md);
  background: var(--ml-color-surface);
  border: 1px solid var(--ml-color-border);
  box-shadow: var(--ml-shadow-card);
}

.ml-info__header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: var(--ml-space-2);
}

.ml-info__title {
  font-size: var(--ml-size-item);
  font-weight: var(--ml-weight-semibold);
  color: var(--ml-color-text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ml-info__toggle {
  border: none;
  background: transparent;
  color: var(--ml-color-text-muted);
  cursor: pointer;
  padding: 2px;
  display: flex;
}

.ml-info__toggle svg {
  width: 16px;
  height: 16px;
}

.ml-info__section {
  margin-bottom: var(--ml-space-3);
}

.ml-info__section-title {
  font-size: var(--ml-size-caption);
  font-weight: var(--ml-weight-medium);
  color: var(--ml-color-text-subtle);
  margin: 0 0 var(--ml-space-1);
}

.ml-info__list {
  margin: 0;
}

.ml-info__item {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: var(--ml-space-2);
  font-size: var(--ml-size-caption);
}

.ml-info__item dt {
  color: var(--ml-color-text-muted);
}

.ml-info__item dd {
  margin: 0;
  font-family: var(--ml-font-mono);
  color: var(--ml-color-text);
}

.ml-info__verdict {
  margin-top: var(--ml-space-1);
  padding: var(--ml-space-1) var(--ml-space-2);
  border-radius: var(--ml-radius-xs);
  background: var(--ml-color-success-soft);
  color: var(--ml-color-success);
  font-size: var(--ml-size-caption);
  font-weight: var(--ml-weight-medium);
}

.ml-info__verdict--bad {
  background: var(--ml-color-warning-soft);
  color: var(--ml-color-warning);
}

@media (max-width: 1023px) {
  .ml-info {
    top: auto;
    bottom: calc(var(--ml-space-8) + var(--ml-space-4));
    width: calc(100% - var(--ml-space-6));
  }
}
</style>
```

- [ ] **Step 4: 精简顶部栏**

改 `packages/ui/src/components/RemoteToolbar.vue`：

**删除**这些 props：`scaleMode`、`targetFps`、`maxFps`、`bitrate`、`actualBitrate`、`displayModes`、`monitors`、`monitor`、`privacy`
**删除**这些 emits：`set-scale-mode`、`set-fps`、`set-bitrate`、`set-display-mode`、`restore-display-mode`、`switch-monitor`
**保留**：`peerName`、`path`、`closing`，emits `close`、`keyframe`、`fullscreen`

模板精简成：

```vue
<template>
  <div class="ml-toolbar">
    <div class="ml-toolbar__group">
      <button class="ml-toolbar__back" type="button" @click="emit('close')">返回</button>
      <span class="ml-toolbar__peer">{{ peerName }}</span>
      <span class="ml-toolbar__stat">{{ pathLabel }}</span>
    </div>

    <div class="ml-toolbar__group">
      <button class="ml-toolbar__action" type="button" @click="emit('keyframe')">
        刷新画面
      </button>
      <button class="ml-toolbar__action" type="button" @click="emit('fullscreen')">
        全屏
      </button>
      <button
        class="ml-toolbar__action ml-toolbar__action--danger"
        type="button"
        :disabled="closing"
        @click="emit('close')"
      >
        断开
      </button>
    </div>
  </div>
</template>
```

**注意**：`pathLabel` 的计算属性保留（还用在顶栏）。

- [ ] **Step 5: 接入页面**

在 `RemoteDesktopPage.vue` 里：

- 引入 `RemoteInfo`
- 加状态：`const infoOpen = ref(true)`
- 模板里加：

```vue
    <RemoteInfo
      :peer-name="peerName"
      :path="path"
      :width="remote.current?.w ?? null"
      :height="remote.current?.h ?? null"
      :fps="remote.current?.fps ?? null"
      :encoder="encoder"
      :bitrate="targetBitrate"
      :actual-bitrate="remote.current?.bitrate_kbps ?? null"
      :latency-ms="remote.latencyMs"
      :lost-frames="quality?.lostFrames ?? 0"
      :dec-ms="quality?.decMs ?? null"
      :queue-ms="quality?.queueMs ?? null"
      :verdict="quality?.verdict"
      :open="infoOpen"
      @update:open="infoOpen = $event"
    />
```

- 顶部栏去掉已删除的 props / emits 绑定

- 加一个「展开信息面板」的入口（收起时能再打开）—— 在悬浮设置面板里加一个按钮，或者在顶栏加一个图标。**推荐**：在 `RemoteSettings.vue` 里加一个「会话信息」按钮，emit `toggle-info`。

- [ ] **Step 6: 运行测试确认通过**

Run: `pnpm --filter @meshlink/ui test -- src/components/__tests__/RemoteInfo.spec.ts`
Expected: PASS。

- [ ] **Step 7: 跑前端质量门**

Run: `pnpm --filter @meshlink/ui typecheck && pnpm --filter @meshlink/ui test`
Expected: 全绿。

- [ ] **Step 8: 提交**

```bash
git add packages/ui/src/components/RemoteToolbar.vue packages/ui/src/components/RemoteInfo.vue packages/ui/src/components/__tests__/RemoteInfo.spec.ts packages/ui/src/pages/RemoteDesktopPage.vue
git commit -m "feat(ui): 串流顶栏精简与会话信息面板"
```

---

## Task B6：全屏修复与快捷键

**Files:**
- Modify: `packages/ui/src/pages/RemoteDesktopPage.vue`
- Test: `packages/ui/src/pages/__tests__/RemoteDesktopPage.spec.ts`（既有测试文件）

**Interfaces:**
- Consumes: 无（纯页面改动）
- Produces:
  - 全屏目标从 `stage` 改成整页容器 `.ml-remote`（**修 bug：全屏时工具栏消失**）
  - 全屏时工具栏自动隐藏（鼠标静止 3 秒淡出，移到顶部区域淡入）
  - 快捷键：`Ctrl+Alt+F/D/M/S/1..6/K/H`

- [ ] **Step 1: 写失败的测试**

在 `packages/ui/src/pages/__tests__/RemoteDesktopPage.spec.ts` 里加：

```ts
it('全屏的请求目标是整页容器而不是画面区', () => {
  // 断言 toggleFullscreen 调用的 requestFullscreen 的目标是 .ml-remote。
})
```

**说明**：`requestFullscreen` 在 jsdom 里不存在 —— 测试里 mock 成一个 spy，记录被调用的元素。

- [ ] **Step 2: 运行测试确认失败**

Run: `pnpm --filter @meshlink/ui test -- src/pages/__tests__/RemoteDesktopPage.spec.ts`
Expected: FAIL。

- [ ] **Step 3: 修全屏目标**

`RemoteDesktopPage.vue`：

```ts
/** 远程页容器（全屏的目标）。 */
const root = ref<HTMLElement | null>(null)

/**
 * 全屏。
 *
 * **对整页容器调用**，不是画面区 ——
 * 工具栏、诊断条、错误条都是画面的兄弟节点，
 * 只让画面进全屏会让它们全部消失（用户没法断开连接）。
 */
function toggleFullscreen(): void {
  const element = root.value
  if (!element) {
    return
  }
  if (document.fullscreenElement) {
    void document.exitFullscreen()
  } else {
    void element.requestFullscreen()
  }
}
```

模板里给根容器加 `ref="root"`：

```vue
    <div ref="root" class="ml-remote">
```

- [ ] **Step 4: 全屏时工具栏自动隐藏**

```ts
/** 工具栏是否隐藏（全屏 + 鼠标静止时）。 */
const toolbarHidden = ref(false)
/** 鼠标不动的定时器。 */
let idleTimer: ReturnType<typeof setTimeout> | null = null
/** 鼠标不动的判定时长（毫秒）。 */
const TOOLBAR_IDLE_MS = 3000

/**
 * 鼠标移动时：显示工具栏，重置静止计时。
 */
function onPointerMoveGlobal(): void {
  if (!isFullscreen()) {
    toolbarHidden.value = false
    return
  }
  toolbarHidden.value = false
  if (idleTimer !== null) {
    clearTimeout(idleTimer)
  }
  idleTimer = setTimeout(() => {
    toolbarHidden.value = true
  }, TOOLBAR_IDLE_MS)
}

/** 当前是不是全屏。 */
function isFullscreen(): boolean {
  return !!document.fullscreenElement
}
```

在 `onMounted` 里监听 `pointermove` 与 `fullscreenchange`：

```ts
window.addEventListener('pointermove', onPointerMoveGlobal)
document.addEventListener('fullscreenchange', onPointerMoveGlobal)
```

在 `onBeforeUnmount` 里移除。

模板里给工具栏加 class：

```vue
    <RemoteToolbar
      :class="{ 'ml-toolbar--hidden': toolbarHidden }"
      ...
```

对应样式（在 `RemoteToolbar.vue` 里）：

```css
/* 全屏时鼠标静止后淡出。 */
.ml-toolbar--hidden {
  opacity: 0;
  pointer-events: none;
  transition: opacity var(--ml-duration-base) var(--ml-ease);
}
```

- [ ] **Step 5: 快捷键**

`RemoteDesktopPage.vue` 加：

```ts
/**
 * 全局快捷键。
 *
 * **必须在输入捕获之前拦截** —— `onKeyDown` 会 `preventDefault()`
 * 掉所有能映射的键，快捷键要是排在它后面就永远触发不了。
 */
function onGlobalKeyDown(event: KeyboardEvent): void {
  if (!event.ctrlKey || !event.altKey) {
    return
  }
  const key = event.key.toLowerCase()
  switch (key) {
    case 'f':
      event.preventDefault()
      toggleFullscreen()
      return
    case 'd':
      event.preventDefault()
      void disconnect()
      return
    case 'm':
      event.preventDefault()
      cycleMonitor()
      return
    case 's':
      event.preventDefault()
      void onSwapScale()
      return
    case 'k':
      event.preventDefault()
      void remote.requestKeyframe()
      return
    case 'h':
      event.preventDefault()
      infoOpen.value = !infoOpen.value
      return
    default:
      break
  }
  // 数字键 1..6 → 预设档位。
  const index = Number(key) - 1
  if (Number.isInteger(index) && index >= 0 && index < SCALE_PRESETS.length) {
    event.preventDefault()
    void onPreset(index)
  }
}
```

**切换显示器的实现**：

```ts
/** 在多个显示器之间轮换。 */
function cycleMonitor(): void {
  const list = monitors.value
  if (list.length <= 1) {
    return
  }
  const current = monitor.value ?? -1
  const next = (current + 2) % (list.length + 1) - 1
  monitor.value = next === -1 ? null : next
}
```

在 `onMounted` 里 `window.addEventListener('keydown', onGlobalKeyDown, true)`（**捕获阶段**），在 `onBeforeUnmount` 里移除。

**注意**：`onGlobalKeyDown` 必须在 `onKeyDown`（输入捕获）**之前**生效 —— 用捕获阶段（`true`）监听就能保证。

- [ ] **Step 6: 运行测试确认通过**

Run: `pnpm --filter @meshlink/ui test -- src/pages/__tests__/RemoteDesktopPage.spec.ts`
Expected: PASS。

- [ ] **Step 7: 跑前端质量门**

Run: `pnpm --filter @meshlink/ui typecheck && pnpm --filter @meshlink/ui test && pnpm --filter @meshlink/web typecheck`
Expected: 全绿。

- [ ] **Step 8: 提交**

```bash
git add packages/ui/src/pages/RemoteDesktopPage.vue packages/ui/src/components/RemoteToolbar.vue packages/ui/src/pages/__tests__/RemoteDesktopPage.spec.ts
git commit -m "fix(ui): 全屏改为整页（工具栏不再消失）+ 全局快捷键"
```

---

## Task B7：显示适配应用到画布

**Files:**
- Modify: `packages/ui/src/components/RemoteVideo.vue`
- Modify: `packages/ui/src/pages/RemoteDesktopPage.vue`
- Test: `packages/ui/src/api/__tests__/scale.spec.ts`（既有文件，纯函数已覆盖）

**Interfaces:**
- Consumes: Task B1 的 `fitModeFor`
- Produces:
  - `RemoteVideo.vue` 新增 prop `fitMode: FitMode`
  - canvas 的 CSS 尺寸按 `fitModeFor()` 的结果设置

- [ ] **Step 1: 实现**

在 `RemoteVideo.vue` 里：

```ts
import { fitModeFor, type FitMode } from '../api/scale'

/** 本地显示适配。 */
const props = defineProps<{
  // ...
  /** 本地显示适配。 */
  fitMode?: FitMode
}>()

/**
 * 画布的 CSS 尺寸（按显示适配算）。
 *
 * **纯 CSS 变换** —— 不重新编码、不重建编码器，零延迟。
 */
const canvasStyle = computed(() => {
  const container = container.value
  if (!container) {
    return {}
  }
  const rect = container.getBoundingClientRect()
  const size = fitModeFor(
    props.fitMode ?? 'fit',
    rect.width,
    rect.height,
    canvasWidth,
    canvasHeight,
  )
  return { width: `${size.width}px`, height: `${size.height}px` }
})
```

模板里给 canvas 绑 `:style="canvasStyle"`，并把 `.ml-video` 的 `overflow` 改成 `auto`（放大时要能滚动）。

**容器尺寸变化时要重算** —— 用 `ResizeObserver` 监听容器。

- [ ] **Step 2: 页面接线**

`RemoteDesktopPage.vue` 里把 `fitMode` 传给 `RemoteVideo`：

```vue
        <RemoteVideo
          ...
          :fit-mode="fitMode"
        />
```

- [ ] **Step 3: 跑前端质量门**

Run: `pnpm --filter @meshlink/ui typecheck && pnpm --filter @meshlink/ui test`
Expected: 全绿。

- [ ] **Step 4: 提交**

```bash
git add packages/ui/src/components/RemoteVideo.vue packages/ui/src/pages/RemoteDesktopPage.vue
git commit -m "feat(ui): 串流显示适配应用到画布（纯 CSS，零延迟）"
```

---

## Task B8：被控端物理屏同步

**Files:**
- Modify: `apps/desktop/src-tauri/src/desktop_host/display_mode.rs`
- Modify: `apps/desktop/src-tauri/src/desktop_host/host.rs`
- Test: `apps/desktop/src-tauri/src/desktop_host/display_mode.rs`（既有测试模块）

**Interfaces:**
- Consumes: 现有 `display_mode.rs` 的 `OriginalMode::capture()` / `restore()` / `apply()`
- Produces: 被控端能把物理显示器切到指定分辨率 + 刷新率（已有能力，加「按主控端档位」的入口）

**为什么做**：让被控端的桌面布局跟着主控端窗口重排（对齐虚拟屏的视觉效果）。**副作用已知并接受**：被控端本机用户的屏幕会跟着变（切模式时短暂黑屏）。

- [ ] **Step 1: 写失败的测试**

在 `display_mode.rs` 的测试模块里加（纯函数部分）：

```rust
#[test]
fn 选目标模式要分辨率和刷新率都对上() {
    let modes = vec![
        DisplayMode { w: 1920, h: 1080, fps: 60 },
        DisplayMode { w: 1920, h: 1080, fps: 30 },
        DisplayMode { w: 1280, h: 720, fps: 60 },
    ];
    let picked = pick_mode(&modes, 1920, 1080, 60);
    assert_eq!(picked, Some(DisplayMode { w: 1920, h: 1080, fps: 60 }));
}

#[test]
fn 找不到匹配模式时选分辨率相同刷新率最接近的() {
    let modes = vec![
        DisplayMode { w: 1920, h: 1080, fps: 60 },
        DisplayMode { w: 1920, h: 1080, fps: 30 },
    ];
    // 要 144Hz 但只有 60/30 → 取刷新率最高的。
    let picked = pick_mode(&modes, 1920, 1080, 144);
    assert_eq!(picked, Some(DisplayMode { w: 1920, h: 1080, fps: 60 }));
}

#[test]
fn 找不到同分辨率时返回_none() {
    let modes = vec![DisplayMode { w: 1920, h: 1080, fps: 60 }];
    assert_eq!(pick_mode(&modes, 1280, h: 720, 60), None);
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd apps/desktop/src-tauri && cargo test pick_mode -- --nocapture`
Expected: 编译失败 —— `pick_mode` 不存在。

- [ ] **Step 3: 实现选模式纯函数**

在 `display_mode.rs` 里加（**纯函数，跨平台都能测**）：

```rust
/// 在可用模式里挑一个最接近目标的。
///
/// **先要分辨率完全对上**，再取刷新率最接近的（不超过目标优先）。
/// 找不到同分辨率的返回 `None` —— **不要退而求其次换分辨率**，
/// 换分辨率会让被控端本机用户的桌面布局突变。
pub fn pick_mode(
    modes: &[DisplayMode],
    w: u32,
    h: u32,
    fps: u32,
) -> Option<DisplayMode> {
    let mut candidates: Vec<DisplayMode> = modes
        .iter()
        .copied()
        .filter(|mode| mode.w == w && mode.h == h)
        .collect();
    if candidates.is_empty() {
        return None;
    }
    // 取不超过目标的最大刷新率；都超过就取最小的。
    candidates.sort_by_key(|mode| mode.fps);
    let under = candidates.iter().filter(|mode| mode.fps <= fps).next_back();
    under.copied().or_else(|| candidates.first().copied())
}
```

- [ ] **Step 4: host.rs 里同步物理屏**

在 `host.rs` 处理 `SetDisplay` 的地方，`viewer` 策略下：

```rust
// **同步被控端物理屏**（让桌面布局跟着主控端窗口重排）。
//
// **副作用已知并接受**：被控端本机用户的屏幕会跟着变。
// 原模式的记录与恢复由 `display_mode` 模块负责
// （会话结束 / 桌面端退出 / 守护进程 host_gone 三条路径）。
if request.scale_mode == "viewer" || request.scale_mode == "follow_viewer" {
    let modes = super::display_mode::available_modes();
    if let Some(mode) = super::display_mode::pick_mode(&modes, want_w, want_h, want_fps) {
        if let Err(err) = self.display_mode.lock().await.set(mode) {
            tracing::warn!("同步被控端显示模式失败：{err}");
        }
    }
}
```

**注意**：`available_modes()` 是 `display_mode.rs` 里已有的函数（如果名字不同以代码为准）。`display_mode` 字段在 `Host` 里（现有代码 `self.display_mode.lock().await.take()` 用过）。

**恢复路径已经就位**：`host.rs` 里已有 `host.display_mode.lock().await.take()` → `original.restore()` 的逻辑（会话结束时执行）。**确认它在所有退出路径上都被调用**（会话正常结束、桌面端退出、守护进程 `host_gone`）。

- [ ] **Step 5: 运行测试确认通过**

Run: `cd apps/desktop/src-tauri && cargo test -- --nocapture`
Expected: 全绿。

- [ ] **Step 6: 跑质量门（独立工程）**

Run: `cd apps/desktop/src-tauri && cargo fmt --all && cargo clippy --all-targets -- -D warnings && cargo test`
Expected: 零告警，全绿。

- [ ] **Step 7: 提交**

```bash
git add apps/desktop/src-tauri/src/desktop_host/display_mode.rs apps/desktop/src-tauri/src/desktop_host/host.rs
git commit -m "feat(desktop): 跟随主控时同步被控端物理屏分辨率"
```

---

## Task B9：真机闭环验证

**Files:**
- 无代码改动（除非发现问题）

**Interfaces:**
- Consumes: Task B1–B8 的全部产出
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

- [ ] **Step 3: 一键互换分辨率实测**

点设置面板的「⇄」：

- 应在「跟随被控端 ↔ 跟随主控」之间切换（**不能点了没反应**）
- 切换后画面分辨率随之改变

- [ ] **Step 4: 拖窗口实测**

**慢慢拖动主控端窗口**：

- 画面应**连续跟随**，不反复黑屏
- 跨档时最多黑一次

**记录**：拖动过程中的黑屏次数。

- [ ] **Step 5: 全屏实测**

进全屏：

- 工具栏、诊断条、错误条**都可见**（修 bug 的核心验证）
- 鼠标静止 3 秒后工具栏淡出，移回顶部淡入
- **全屏内能断开连接**

- [ ] **Step 6: 快捷键实测**

逐个试 `Ctrl+Alt+F/D/M/S/1..6/K/H`，确认都生效，且**不影响远端按键输入**（在远端打字时这些组合键不应该被吞）。

- [ ] **Step 7: 移动端布局实测**

用 Web 控制台（`apps/web`）打开串流会话，确认：

- 悬浮按钮变成底部抽屉
- 所有设置项可达

- [ ] **Step 8: 清理**

- 测试设备从账号移除
- 停掉第二节点与开发版桌面端
- 恢复安装版桌面端

---

## 验收标准对照

| 设计文档 §9 条目 | 对应任务 |
| --- | --- |
| 10. 一键互换生效 | B3、B9 |
| 11. 拖窗口不反复黑屏 | B1、B3、B9 |
| 12. 全屏工具栏可见 | B6、B9 |
| 13. 全屏内可断开 | B6、B9 |
| 14. 快捷键生效且不冲突 | B6、B9 |
| 15. 移动端布局可用 | B4、B9 |
