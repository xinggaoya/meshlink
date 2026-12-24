# 桌面端开机自启 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use subagent-driven-development (recommended) or executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 桌面端（Tauri v2）用官方 `tauri-plugin-autostart` 提供「开机自启」开关，开关打开后桌面端 GUI 随用户登录**静默进托盘**。

**Architecture:** 插件在 **Rust 侧**注册，能力经两个 Tauri 命令（`autostart_status` / `autostart_set`）暴露；界面层 `@meshlink/ui` 只认 `Bridge` 接口（新增两个可选方法 + `capabilities.autostart` 声明），三端共用不感知 Tauri。启动参数 `--autostart` 用来区分「被自启拉起」与「用户手动启动」，前者不弹主窗口。

**Tech Stack:** Tauri v2 · `tauri-plugin-autostart 2.7` · Rust edition 2024（独立工程 `apps/desktop/src-tauri`）· Vue 3 + TypeScript + Naive UI + Pinia（`packages/ui`）· Vitest 5

**Spec:** `docs/superpowers/specs/2026-12-01-desktop-autostart-design.md` —— 实现前先读它（方案对比、平台落地位置、反目标都在里面）。

## Global Constraints

- **只管桌面端 GUI 进程的自启**。守护进程的服务化自启（Windows 服务 / systemd 单元）**不碰**。
- **不引入 npm 依赖** `@tauri-apps/plugin-autostart`；`apps/desktop/src-tauri/capabilities/default.json` **不加** `autostart:*` 权限（插件的 JS API 不暴露给 webview）。
- **界面层不感知 Tauri**：平台专有能力一律走 `Bridge` 可选方法 + `capabilities` 声明（既有例子：`remoteDesktop` / `autoUpdate`）。
- 自启条目名固定为 **`"MeshLink"`**（注册表值名 / `~/.config/autostart/MeshLink.desktop` / `~/Library/LaunchAgents/MeshLink.plist`）—— 卸载清理要按这个名字删。
- 启动参数固定为 **`--autostart`**。
- 命令名固定为 `autostart_status`（无参，返回 `bool`）与 `autostart_set`（参数 `enabled: bool`）。
- 注释、日志、文档、提交信息一律中文；提交信息用 Conventional Commits（`feat(desktop): …`）。
- 桌面端是**独立 Cargo 工程**（不进根 workspace）：Rust 质量门在 `apps/desktop/src-tauri` 目录内单独跑，**根 workspace 的门禁覆盖不到它**。
- 前端质量门：`pnpm --filter @meshlink/ui typecheck` + `pnpm test`（桌面端 + 界面层 + Web 控制台）。

## Review Focus

以下五类输入/状态，规格暗示但没有哪条任务会自动测到 —— 每条都要落到某个任务的测试里：

1. **被自启拉起时不能弹主窗口** —— 靠 `--autostart` 参数识别；参数丢了就退化成「开机弹窗」（可接受的降级，但不能崩）。
2. **开关状态必须每次读系统**（不能缓存）—— 用户在任务管理器里改了自启状态，界面重新打开要显示最新值。
3. **设置失败必须回滚并提示** —— 不能把开关显示成「已开」而系统里其实没开。
4. **平台不支持自启时不显示入口**（安卓 / Web 控制台）—— 界面不能出现一个点了没反应的开关。
5. **卸载后不留指向已删 exe 的自启条目** —— Windows 走 NSIS 钩子删注册表；Linux / macOS 残留被系统忽略（文档写明）。

---

## File Structure

| 文件 | 职责 |
|---|---|
| `apps/desktop/src-tauri/src/autostart.rs`（**新建**） | 官方插件的封装：条目名 / 启动参数常量、插件构造、自启状态读写、纯函数 `is_autostart_launch` |
| `apps/desktop/src-tauri/src/commands.rs` | 加两个 Tauri 命令（薄封装，转调 `autostart.rs`）；契约测试表加新命令与参数 |
| `apps/desktop/src-tauri/src/lib.rs` | 注册插件、`setup()` 里按启动参数决定显不显示主窗口、注册两个新命令 |
| `apps/desktop/src-tauri/tauri.conf.json` | main 窗口加 `"visible": false` |
| `apps/desktop/src-tauri/windows/hooks.nsh` | 卸载时删注册表自启条目（值名 `MeshLink`） |
| `packages/ui/src/api/types.ts` | `BridgeCapabilities.autostart?: boolean` |
| `packages/ui/src/bridge.ts` | `Bridge.autostartStatus?()` / `Bridge.setAutostart?()` |
| `packages/ui/src/pages/ProfilePage.vue` | 「我的」页的「启动」区块与「开机自启」开关 |
| `packages/ui/src/stores/__tests__/fakeBridge.ts` | 假桥接支持自启能力与调用记录 |
| `apps/desktop/src/bridge.ts` | 桌面端实现两个方法并声明 `capabilities.autostart` |

---

### Task 1: Rust 侧封装插件并暴露两个命令

**Files:**
- Create: `apps/desktop/src-tauri/src/autostart.rs`
- Modify: `apps/desktop/src-tauri/Cargo.toml`、`apps/desktop/src-tauri/src/lib.rs`、`apps/desktop/src-tauri/src/commands.rs`

**Interfaces:**
- Consumes: `tauri_plugin_autostart`（新增依赖，`"2"`）、`crate::error::BridgeError`（既有）。
- Produces:
  - `autostart::APP_NAME: &str = "MeshLink"`、`autostart::AUTOSTART_ARG: &str = "--autostart"`
  - `autostart::plugin<R: Runtime>() -> tauri::plugin::TauriPlugin<R>`
  - `autostart::is_autostart_launch<I, S>(args: I) -> bool`（`I: IntoIterator<Item = S>`，`S: AsRef<str>`）
  - `autostart::is_enabled<R: Runtime>(app: &tauri::AppHandle<R>) -> Result<bool, BridgeError>`
  - `autostart::set_enabled<R: Runtime>(app: &tauri::AppHandle<R>, enabled: bool) -> Result<(), BridgeError>`
  - Tauri 命令 `autostart_status(app: AppHandle) -> Result<bool, BridgeError>`、`autostart_set(app: AppHandle, enabled: bool) -> Result<(), BridgeError>`

- [ ] **Step 1: 写失败测试（纯函数 + 命令注册）**

在新建的 `apps/desktop/src-tauri/src/autostart.rs` 末尾加测试模块：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    /// 自启启动时进程参数里有 `--autostart`。
    #[test]
    fn 自启启动能认出来() {
        assert!(is_autostart_launch(["meshlink.exe", "--autostart"]));
        assert!(!is_autostart_launch(["meshlink.exe"]));
        // 精确匹配：前缀相同但不是同一个参数不算。
        assert!(!is_autostart_launch(["meshlink.exe", "--autostart=1"]));
        assert!(!is_autostart_launch(["meshlink.exe", "-autostart"]));
    }

    /// 条目名固定为 MeshLink —— 卸载钩子要按这个名字删注册表。
    #[test]
    fn 自启条目名固定为_meshlink() {
        assert_eq!(APP_NAME, "MeshLink");
        assert_eq!(AUTOSTART_ARG, "--autostart");
    }
}
```

在 `apps/desktop/src-tauri/src/commands.rs` 的既有 `mod tests` 里加：

```rust
    /// 开机自启的两个命令必须在 `generate_handler!` 里注册。
    #[test]
    fn autostart_commands_are_registered() {
        let registered = registered_commands(&lib_rs());
        for command in ["autostart_status", "autostart_set"] {
            assert!(
                registered.contains(command),
                "命令 `{command}` 没注册（已注册：{registered:?}）"
            );
        }
    }
```

并把 `ACCEPTED_ARGS` 表里加一行：`("autostart_set", &["enabled"]),`

- [ ] **Step 2: 跑测试，确认失败**

Run（工作目录 `apps/desktop/src-tauri`）：`cargo test autostart 2>&1 | tail -20`
Expected: FAIL —— `autostart` 模块还不存在（编译报 `could not find module`）。

- [ ] **Step 3: 加依赖**

`apps/desktop/src-tauri/Cargo.toml` 的 `[dependencies]` 段加一行（放在 `tauri-plugin-opener` 附近）：

```toml
tauri-plugin-autostart = "2"
```

> 本地 cargo 缓存里已有 `tauri-plugin-autostart-2.7.0.crate` 及其依赖（`auto-launch 0.6`），锁文件里的 `tauri 2.12.7` 已满足插件要求的 `tauri 2.12` → **不需要升级 tauri**。若网络不通，用 `cargo build --offline`。

- [ ] **Step 4: 实现 `autostart.rs`**

新建 `apps/desktop/src-tauri/src/autostart.rs`：

```rust
//! 开机自启：官方 `tauri-plugin-autostart` 的封装。
//!
//! **管的是桌面端 GUI 自己**（`MeshLink.exe` / `MeshLink.app` / AppImage）
//! 要不要随用户登录启动 —— 守护进程的服务化自启是另一套（见 `windows/hooks.nsh`）。
//!
//! 三平台落地位置（插件内部行为）：
//! - Windows：`HKLM/HKCU\Software\Microsoft\Windows\CurrentVersion\Run`（普通用户进程落 HKCU）
//! - macOS：`~/Library/LaunchAgents/MeshLink.plist`
//! - Linux：`~/.config/autostart/MeshLink.desktop`

use tauri::plugin::TauriPlugin;
use tauri::{AppHandle, Runtime};
use tauri_plugin_autostart::{AutoLaunchManager, ManagerExt};

use crate::error::BridgeError;

/// 自启条目名（注册表值名 / `.desktop` 文件名 / LaunchAgent plist 名）。
///
/// **卸载钩子要按这个名字删注册表**（见 `windows/hooks.nsh`）—— 改这里就要同步改那边。
pub const APP_NAME: &str = "MeshLink";

/// 自启启动时带的参数：用来判断「这次是被自启拉起来的」。
pub const AUTOSTART_ARG: &str = "--autostart";

/// 插件实例（注册到 Tauri 里）。
pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    tauri_plugin_autostart::Builder::new()
        .app_name(APP_NAME)
        .arg(AUTOSTART_ARG)
        .build()
}

/// 这次启动是不是被自启拉起来的。
pub fn is_autostart_launch<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.iter().any(|arg| arg.as_ref() == AUTOSTART_ARG)
}

/// 系统里当前是不是开着自启。
pub fn is_enabled<R: Runtime>(app: &AppHandle<R>) -> Result<bool, BridgeError> {
    // 用 `try_state` 而不是插件的 `autolaunch()`：后者在插件没注册时会 panic。
    let manager = app.try_state::<AutoLaunchManager>().ok_or_else(|| {
        BridgeError::Api("开机自启插件没有初始化".to_string())
    })?;
    manager
        .is_enabled()
        .map_err(|err| BridgeError::Api(err.to_string()))
}

/// 开 / 关自启。
pub fn set_enabled<R: Runtime>(
    app: &AppHandle<R>,
    enabled: bool,
) -> Result<(), BridgeError> {
    let manager = app.try_state::<AutoLaunchManager>().ok_or_else(|| {
        BridgeError::Api("开机自启插件没有初始化".to_string())
    })?;
    let result = if enabled {
        manager.enable()
    } else {
        manager.disable()
    };
    result.map_err(|err| BridgeError::Api(err.to_string()))
}
```

- [ ] **Step 5: 加两个 Tauri 命令**

`apps/desktop/src-tauri/src/commands.rs` 里加（放在 `app_version` 附近）：

```rust
/// 开机自启：系统里当前是不是开着（每次读系统，不缓存）。
#[tauri::command]
pub fn autostart_status(app: AppHandle) -> Result<bool, BridgeError> {
    crate::autostart::is_enabled(&app)
}

/// 开机自启：开 / 关。
#[tauri::command]
pub fn autostart_set(app: AppHandle, enabled: bool) -> Result<(), BridgeError> {
    crate::autostart::set_enabled(&app, enabled)
}
```

并在 `apps/desktop/src-tauri/src/lib.rs` 里：
- 顶部 `pub mod autostart;`（与 `pub mod commands;` 等并列）；
- `generate_handler![...]` 里加 `commands::autostart_status,` 与 `commands::autostart_set,`；
- **注册插件**：在 `tauri_plugin_single_instance` 之后（单例插件必须第一个）加

```rust
        .plugin(crate::autostart::plugin())
```

- [ ] **Step 6: 跑测试，确认通过**

Run（工作目录 `apps/desktop/src-tauri`）：`cargo test 2>&1 | tail -30`
Expected: PASS（含新加的 `自启启动能认出来` / `自启条目名固定为_meshlink` / `autostart_commands_are_registered`）。

- [ ] **Step 7: 跑 Rust 质量门**

Run（工作目录 `apps/desktop/src-tauri`）：
`cargo clippy --all-targets -- -D warnings && cargo fmt --all -- --check`
Expected: 零告警、fmt 无差异。

- [ ] **Step 8: 提交**

```bash
git add apps/desktop/src-tauri
git commit -m "feat(desktop): 接入官方开机自启插件并暴露两个命令"
```

---

### Task 2: 自启启动时静默进托盘

**Files:**
- Modify: `apps/desktop/src-tauri/tauri.conf.json`、`apps/desktop/src-tauri/src/lib.rs`

**Interfaces:**
- Consumes: Task 1 的 `autostart::is_autostart_launch`、`autostart::AUTOSTART_ARG`；既有 `tray::show_window(&AppHandle)`。
- Produces: 窗口默认不显示（`tauri.conf.json` 的 `visible: false`）+ `setup()` 里非自启启动才 `tray::show_window`。

- [ ] **Step 1: 写失败测试**

在 `apps/desktop/src-tauri/src/autostart.rs` 的测试模块里加（读配置文件的契约测试，与 `commands.rs` 里既有的「读源码文本做契约断言」同一路子）：

```rust
    /// 桌面端工程目录。
    fn crate_dir() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    /// 主窗口默认必须是不显示的 —— 否则每次开机自启都会闪一下窗口。
    #[test]
    fn 主窗口默认不显示() {
        let path = crate_dir().join("tauri.conf.json");
        let conf: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("读 {} 失败：{err}", path.display())),
        )
        .expect("tauri.conf.json 是合法 JSON");
        let windows = conf["app"]["windows"]
            .as_array()
            .expect("tauri.conf.json 里有 app.windows");
        let main = windows
            .iter()
            .find(|item| item["label"] == "main")
            .expect("有 label 为 main 的窗口");
        assert_eq!(main["visible"], serde_json::json!(false));
    }
```

- [ ] **Step 2: 跑测试，确认失败**

Run（工作目录 `apps/desktop/src-tauri`）：`cargo test 主窗口默认不显示 2>&1 | tail -20`
Expected: FAIL —— `main["visible"]` 是 `null`（配置里还没写）。

- [ ] **Step 3: 改配置**

`apps/desktop/src-tauri/tauri.conf.json` 的 `app.windows[0]` 里加 `"visible": false`：

```json
      {
        "label": "main",
        "title": "MeshLink",
        "width": 1120,
        "height": 720,
        "minWidth": 1024,
        "minHeight": 640,
        "decorations": false,
        "visible": false
      }
```

- [ ] **Step 4: 改 `setup()`：非自启启动才显示主窗口**

`apps/desktop/src-tauri/src/lib.rs` 的 `setup(|app| { ... })` 里，在 `tray::create(app.handle())?;` 之后加：

```rust
            // **被自启拉起来的时候只进托盘，不弹主窗口**；
            // 用户手动启动才把窗口叫出来（窗口默认不显示，见 tauri.conf.json 的 visible: false）。
            //
            // **为什么不在窗口显示后再隐藏**：那样每次登录都会闪一下窗口。
            if !crate::autostart::is_autostart_launch(std::env::args()) {
                tray::show_window(app.handle());
            }
```

- [ ] **Step 5: 跑测试与质量门**

Run（工作目录 `apps/desktop/src-tauri`）：
`cargo test 2>&1 | tail -30 && cargo clippy --all-targets -- -D warnings && cargo fmt --all -- --check`
Expected: 全部 PASS，零告警。

- [ ] **Step 6: 提交**

```bash
git add apps/desktop/src-tauri
git commit -m "feat(desktop): 开机自启启动时静默进托盘"
```

---

### Task 3: 前端桥接（桌面端实现 + 界面层契约）

**Files:**
- Modify: `apps/desktop/src/bridge.ts`、`packages/ui/src/api/types.ts`、`packages/ui/src/bridge.ts`、`packages/ui/src/stores/__tests__/fakeBridge.ts`、`apps/desktop/src/__tests__/bridge.spec.ts`

**Interfaces:**
- Consumes: Task 1 的命令 `autostart_status` / `autostart_set`（参数 `enabled`）。
- Produces:
  - `BridgeCapabilities.autostart?: boolean`（`packages/ui/src/api/types.ts`）
  - `Bridge.autostartStatus?(): Promise<boolean>`、`Bridge.setAutostart?(enabled: boolean): Promise<void>`（`packages/ui/src/bridge.ts`）
  - 桌面端实现：`bridge.autostartStatus()` → `invoke<boolean>('autostart_status')`；`bridge.setAutostart(enabled)` → `invoke<void>('autostart_set', { enabled })`；`capabilities.autostart = true`
  - 假桥接：`FakeBridgeOptions.autostart?: boolean`（默认 `false`）、`FakeBridgeOptions.autostartStatus?: () => Promise<boolean>`、`FakeBridgeOptions.setAutostart?: (enabled: boolean) => Promise<void>`；`FakeBridgeCalls.autostartStatus: number`、`FakeBridgeCalls.setAutostart: boolean[]`

- [ ] **Step 1: 写失败测试（桌面端桥接）**

在 `apps/desktop/src/__tests__/bridge.spec.ts` 的 `describe` 里加：

```ts
  it('开机自启走 autostart_status / autostart_set', async () => {
    invokeMock.mockResolvedValue(true)
    const bridge = createDesktopBridge()

    await bridge.autostartStatus?.()
    await bridge.setAutostart?.(true)

    expect(invokeMock.mock.calls).toEqual([
      ['autostart_status'],
      ['autostart_set', { enabled: true }],
    ])
  })
```

- [ ] **Step 2: 跑测试，确认失败**

Run：`pnpm --filter ./apps/desktop test -- bridge` （或 `pnpm --filter ./apps/desktop exec vitest run src/__tests__/bridge.spec.ts`）
Expected: FAIL —— `bridge.autostartStatus` 不存在（类型错误或调用未定义）。

- [ ] **Step 3: 实现桌面端桥接**

`apps/desktop/src/bridge.ts`：
- `capabilities` 里加 `autostart: true`；
- 方法体里加：

```ts
    // ── 开机自启 ────────────────────────────────────────────────
    autostartStatus: () => call<boolean>('autostart_status'),
    setAutostart: (enabled: boolean) => call<void>('autostart_set', { enabled }),
```

- [ ] **Step 4: 补界面层类型与假桥接**

`packages/ui/src/api/types.ts` 的 `BridgeCapabilities` 里加：

```ts
  /**
   * 当前平台是否支持开机自启。
   *
   * **缺省 = 不支持**（界面据此隐藏入口）—— 安卓与 Web 控制台都没有。
   */
  autostart?: boolean
```

`packages/ui/src/bridge.ts` 的 `Bridge` 接口里加（放在 `installUpdate?` 之后）：

```ts
  /**
   * 系统里当前是不是开着开机自启。
   *
   * **可选**：平台不支持时就没有这个方法（见 `capabilities.autostart`）。
   * 每次都读系统 —— 不缓存，用户在系统里改了要能看出。
   */
  autostartStatus?(): Promise<boolean>
  /**
   * 开 / 关开机自启。
   *
   * **可选**：平台不支持时就没有这个方法。
   */
  setAutostart?(enabled: boolean): Promise<void>
```

`packages/ui/src/stores/__tests__/fakeBridge.ts`：
- `FakeBridgeOptions` 加 `autostart?: boolean`、`autostartStatus?: () => Promise<boolean>`、`setAutostart?: (enabled: boolean) => Promise<void>`；
- `FakeBridgeCalls` 加 `autostartStatus: number`、`setAutostart: boolean[]`；
- `createFakeBridge` 的 `calls` 初值加 `autostartStatus: 0`、`setAutostart: []`；
- `capabilities` 里加 `autostart: options.autostart ?? false`；
- 假实现：

```ts
    autostartStatus: async () => {
      calls.autostartStatus += 1
      return await (options.autostartStatus?.() ?? false)
    },
    setAutostart: async (enabled: boolean) => {
      calls.setAutostart.push(enabled)
      if (options.setAutostart) {
        await options.setAutostart(enabled)
      }
    },
```

- [ ] **Step 5: 跑前端测试与类型检查**

Run：`pnpm --filter ./apps/desktop test && pnpm --filter @meshlink/ui typecheck`
Expected: PASS；`vue-tsc` 无报错。

- [ ] **Step 6: 跑 Rust 侧契约测试（前端调用的命令后端必须注册）**

Run（工作目录 `apps/desktop/src-tauri`）：`cargo test every_frontend_command_is_registered 2>&1 | tail -20`
Expected: PASS —— 前端新调的两个命令已注册。

- [ ] **Step 7: 提交**

```bash
git add apps/desktop/src packages/ui
git commit -m "feat(ui): 桥接层加上开机自启能力"
```

---

### Task 4: 「我的」页的「开机自启」开关

**Files:**
- Modify: `packages/ui/src/pages/ProfilePage.vue`、`packages/ui/src/pages/__tests__/ProfilePage.spec.ts`

**Interfaces:**
- Consumes: Task 3 的 `Bridge.autostartStatus?()`、`Bridge.setAutostart?()`、`BridgeCapabilities.autostart`；既有 `resolveBridge()`、`useMessage()`。
- Produces: 模板里的开关带 `class="ml-autostart__switch"`（测试据此定位，不要改这个类名）。

- [ ] **Step 1: 写失败测试**

在 `packages/ui/src/pages/__tests__/ProfilePage.spec.ts` 的 `describe` 里加：

```ts
  it('平台不支持自启时不显示开关', async () => {
    const { wrapper } = await mountPage(
      ProfilePage,
      { getStatus: async () => loggedInStatus },
      '/me',
    )

    expect(wrapper.text()).not.toContain('开机自启')
  })

  it('平台支持时显示开关，并显示当前状态', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        autostart: true,
        autostartStatus: async () => true,
      },
      '/me',
    )

    expect(wrapper.text()).toContain('开机自启')
    const toggle = wrapper.find('.ml-autostart__switch')
    expect(toggle.exists()).toBe(true)
    // Naive UI 的开关：选中时根元素带 `n-switch--active`（没有 `n-switch--checked`）。
    expect(toggle.classes()).toContain('n-switch--active')
    // 状态是**进页面时从系统读的**（每次进页面都重读，不缓存）。
    expect(bridge.calls.autostartStatus).toBe(1)
  })

  it('拨动开关就改系统的自启状态', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        autostart: true,
        autostartStatus: async () => false,
      },
      '/me',
    )

    await wrapper.find('.ml-autostart__switch').trigger('click')
    await flushPromises()

    expect(bridge.calls.setAutostart).toEqual([true])
  })

  it('设置失败时开关回滚', async () => {
    const { wrapper, bridge } = await mountPage(
      ProfilePage,
      {
        getStatus: async () => loggedInStatus,
        autostart: true,
        autostartStatus: async () => false,
        setAutostart: async () => {
          throw new Error('写系统自启项失败')
        },
      },
      '/me',
    )

    await wrapper.find('.ml-autostart__switch').trigger('click')
    await flushPromises()

    // 开关要回到「关」—— 不能显示成已开而系统里其实没开。
    const toggle = wrapper.find('.ml-autostart__switch')
    expect(toggle.classes()).not.toContain('n-switch--active')
    expect(bridge.calls.setAutostart).toEqual([true])
  })
```

- [ ] **Step 2: 跑测试，确认失败**

Run：`pnpm --filter @meshlink/ui exec vitest run src/pages/__tests__/ProfilePage.spec.ts`
Expected: FAIL —— 页面上还没有「开机自启」。

- [ ] **Step 3: 实现页面**

`packages/ui/src/pages/ProfilePage.vue`：

在 `<script setup>` 里加状态与处理函数（放在「被控端设置」那段附近）：

```ts
// **开机自启**（只有桌面端支持 —— 安卓与 Web 控制台没有这个能力）。
const autostartEnabled = ref(false)

/** 这个平台支不支持开机自启。 */
const canAutostart = computed(() => bridge.capabilities?.autostart === true)

/** 读系统里的自启状态。 */
async function loadAutostart(): Promise<void> {
  if (!canAutostart.value || typeof bridge.autostartStatus !== 'function') {
    return
  }
  try {
    autostartEnabled.value = await bridge.autostartStatus()
  } catch {
    // 读不到就不显示这一块（保持关闭）。
  }
}

/** 改自启状态；失败要回滚，不能显示成已经改好了。 */
async function toggleAutostart(next: boolean): Promise<void> {
  if (typeof bridge.setAutostart !== 'function') {
    return
  }
  const previous = autostartEnabled.value
  autostartEnabled.value = next
  try {
    await bridge.setAutostart(next)
  } catch (err) {
    autostartEnabled.value = previous
    message.error(err instanceof Error ? err.message : '设置开机自启失败')
  }
}
```

在 `onMounted` 里加：`void loadAutostart()`

在模板里，「串流被控」区块之后、「外观」区块之前插入：

```html
          <section v-if="canAutostart" class="ml-card ml-panel">
            <h2 class="ml-section__title ml-panel__title">启动</h2>
            <div class="ml-rows">
              <div class="ml-row">
                <span class="ml-row__label">开机自启</span>
                <n-switch
                  class="ml-autostart__switch"
                  :value="autostartEnabled"
                  @update:value="(value: boolean) => toggleAutostart(value)"
                />
              </div>
            </div>
            <p class="ml-label ml-autostart__hint">登录后自动启动，仅驻留托盘</p>
          </section>
```

并在 `<style scoped>` 里加：

```css
.ml-autostart__hint {
  margin-top: var(--ml-space-2);
}
```

- [ ] **Step 4: 跑测试，确认通过**

Run：`pnpm --filter @meshlink/ui exec vitest run src/pages/__tests__/ProfilePage.spec.ts`
Expected: PASS（4 条新用例全绿）。

- [ ] **Step 5: 跑前端质量门**

Run：`pnpm --filter @meshlink/ui typecheck && pnpm test`
Expected: 全绿（桌面端 + 界面层 + Web 控制台）。

- [ ] **Step 6: 提交**

```bash
git add packages/ui
git commit -m "feat(ui): 我的页加开机自启开关"
```

---

### Task 5: 卸载清理与文档同步

**Files:**
- Modify: `apps/desktop/src-tauri/windows/hooks.nsh`、`docs/HANDOFF.md`、`README.md`
- Test: `apps/desktop/src-tauri/src/autostart.rs`（测试模块）

**Interfaces:**
- Consumes: Task 1 的 `autostart::APP_NAME`（值名 `"MeshLink"`）。
- Produces: 卸载时删掉注册表自启条目（`HKCU` 与 `HKLM` 的 `Run` 与 `StartupApproved\Run`）。

- [ ] **Step 1: 写失败测试**

在 `apps/desktop/src-tauri/src/autostart.rs` 的测试模块里加：

```rust
    /// 卸载钩子必须删掉自启条目 —— 否则卸载后还留着指向已删 exe 的自启项。
    #[test]
    fn 卸载钩子要删自启条目() {
        let path = crate_dir().join("windows").join("hooks.nsh");
        let nsh = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("读 {} 失败：{err}", path.display()));
        let start = nsh
            .find("!macro NSIS_HOOK_PREUNINSTALL")
            .expect("hooks.nsh 里有 NSIS_HOOK_PREUNINSTALL 宏");
        let block = &nsh[start..];
        let end = block.find("!macroend").expect("宏有闭合");
        let block = &block[..end];
        for root in ["HKCU", "HKLM"] {
            assert!(
                block.contains(&format!(
                    r#"DeleteRegValue {root} "Software\Microsoft\Windows\CurrentVersion\Run" "MeshLink""#
                )),
                "卸载钩子没删 {root} 的自启条目"
            );
        }
    }
```

- [ ] **Step 2: 跑测试，确认失败**

Run（工作目录 `apps/desktop/src-tauri`）：`cargo test 卸载钩子要删自启条目 2>&1 | tail -20`
Expected: FAIL —— 卸载钩子还没删自启条目。

- [ ] **Step 3: 改 NSIS 钩子**

`apps/desktop/src-tauri/windows/hooks.nsh` 的 `!macro NSIS_HOOK_PREUNINSTALL` 里，在删防火墙规则那段之后加：

```nsis
  ; 删掉「开机自启」的注册表条目（**桌面端 GUI 自启**，官方插件写的）。
  ; 值名 = 自启条目名（Rust 侧 autostart::APP_NAME = "MeshLink"）。
  ;
  ; 不删的话：卸载后系统里还留着一条指向已删 exe 的自启项。
  ; HKCU 是普通用户写的那份（桌面端不是管理员）；HKLM 是管理员写的那份。
  ; 删不存在的值是空操作，重复卸载不会出错。
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "MeshLink"
  DeleteRegValue HKLM "Software\Microsoft\Windows\CurrentVersion\Run" "MeshLink"
  ; 任务管理器「启动应用」里的那条记录（插件 enable 时会写）。
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "MeshLink"
  DeleteRegValue HKLM "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "MeshLink"
```

- [ ] **Step 4: 跑测试与质量门**

Run（工作目录 `apps/desktop/src-tauri`）：`cargo test 2>&1 | tail -30 && cargo clippy --all-targets -- -D warnings && cargo fmt --all -- --check`
Expected: 全部 PASS。

- [ ] **Step 5: 同步文档**

`docs/HANDOFF.md`：
- P4 行末尾补一句：「**2026-12-01 补**：桌面端 GUI 也能开机自启了（官方 `tauri-plugin-autostart`，「我的」页有开关，自启启动时只进托盘不弹窗；守护进程的服务自启是另一套）」。
- §2 的缺口表里补一行：桌面端 GUI 自启「**真机没验过**（Windows 的注册表项、macOS 的 LaunchAgent、Linux 的 `.desktop` 都要在真机上确认）」，入口文件 `apps/desktop/src-tauri/src/autostart.rs`。
- §4.5 之后（或 §4.4 UAC 那一节）补一条踩坑：Windows 上 `auto-launch` 写的注册表值**不带引号**，路径带空格时靠系统逐段回退才能跑通。

`README.md`：
- 「还没做」表格里补一行：桌面端 GUI 的开机自启「**已做，但真机没验**」（入口 `apps/desktop/src-tauri/src/autostart.rs`）。
- 在讲守护进程服务自启的那段（README 第 109 行附近）加一句区分：**守护进程**的服务自启由安装包负责；**桌面端 GUI** 的自启是界面里「我的 → 开机自启」自己开的（默认关）。

- [ ] **Step 6: 提交**

```bash
git add apps/desktop/src-tauri/windows/hooks.nsh docs/HANDOFF.md README.md
git commit -m "chore(desktop): 卸载时清理自启条目并同步文档"
```

---

## 自查（对照规格）

| 规格条目 | 落在哪个任务 |
|---|---|
| 用官方插件、Rust 侧注册 | Task 1 |
| 两个 Tauri 命令、状态每次读系统 | Task 1（`autostart_status` 每次调 `is_enabled()`，不缓存） |
| 静默进托盘（不弹窗） | Task 2 |
| 界面层走 `Bridge` 可选方法 + `capabilities` | Task 3 |
| 「我的」页开关、失败回滚 | Task 4 |
| 平台不支持时隐藏入口 | Task 4（`canAutostart`） |
| 卸载清理自启条目 | Task 5 |
| 不引 npm 包、不加 `autostart:*` 权限 | Task 3（不碰 `capabilities/default.json`、不碰 `package.json`） |
| 文档同步 | Task 5 |
