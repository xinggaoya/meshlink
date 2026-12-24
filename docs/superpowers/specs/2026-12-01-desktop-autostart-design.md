# 桌面端开机自启：接入官方 `tauri-plugin-autostart`

> 2026-12-01。桌面端（Tauri v2）新增「开机自启」开关，用官方插件实现。
> 与既有文档的关系：守护进程的**服务化自启**（Windows 服务 / systemd 单元）不在本篇范围内，见 [`2026-11-27-multiplatform-service-web-design.md`](2026-11-27-multiplatform-service-web-design.md)。

## 0. 一句话

用户在「我的」页打开「开机自启」后，**桌面端 GUI 进程**随用户登录静默启动（只进托盘、不弹主窗口）；关闭开关即撤销系统里的自启条目。

## 1. 现状与边界

- **桌面端是独立 Cargo 工程**（`apps/desktop/src-tauri`，不进根 workspace），已有官方插件先例：
  `tauri-plugin-opener`、`tauri-plugin-single-instance` —— 都是 **Rust 侧注册 + Tauri 命令转发**，前端不直接碰插件 API。
- **守护进程的开机自启已经有了**（本篇不碰）：
  Windows 由 NSIS 钩子装成 `meshlinkd` 服务（`apps/desktop/src-tauri/windows/hooks.nsh`），
  Linux 由 deb 的 `postinst` 装 systemd 单元。
  本篇管的是**桌面端 GUI 自己**要不要随登录启动 —— 与守护进程是两件事，不重复。
- **界面层 `@meshlink/ui` 是三端共用**（桌面 / 安卓 / Web 控制台），只认 `Bridge` 接口，不感知 Tauri。
  平台专有能力一律用「Bridge 可选方法 + `capabilities` 声明」表达（既有例子：`remoteDesktop`、`autoUpdate`）。
- **插件选型**：`tauri-plugin-autostart 2.7.0`。
  本地 cargo 缓存里已有该 crate；它依赖 `tauri 2.12`，而桌面端锁文件里已经是 `tauri 2.12.7` → **不需要升级 tauri**。
  插件不支持安卓 / iOS（`#![cfg(not(any(target_os = "android", target_os = "ios")))]`），
  但桌面端是独立工程，**不影响安卓端**。

### 三平台落地位置（插件内部行为）

| 平台 | 写在哪 | 需要管理员？ |
| --- | --- | --- |
| Windows | `HKLM/HKCU\Software\Microsoft\Windows\CurrentVersion\Run`（先试 HKLM，权限不足自动落 HKCU）；条目名 = 应用名 | 否（普通用户进程落 HKCU） |
| macOS | `~/Library/LaunchAgents/MeshLink.plist`（默认 `LaunchAgent`） | 否 |
| Linux | `~/.config/autostart/MeshLink.desktop`（XDG 自启） | 否 |

Windows 上 `is_enabled()` 还会看「任务管理器 → 启动应用」的 `StartupApproved\Run` 状态 ——
即**用户在任务管理器里禁掉之后，本篇的开关也会显示为关**（开关如实反映系统真实状态）。

## 2. 目标 / 非目标 / 反目标

### 目标

1. 「我的」页一个「开机自启」开关，**如实反映系统里的真实状态**（每次读系统，不缓存）。
2. 自启启动时**静默进托盘**，不弹主窗口（托盘常驻型应用在登录时弹窗很打扰）。
3. 卸载时清掉自启条目，不留指向已删 exe 的残留。
4. 界面层保持不感知 Tauri：走 `Bridge` 可选方法 + `capabilities` 声明。

### 非目标

- 不改守护进程的服务托管（`meshlinkd service install`）与三平台服务语义。
- 不做「自启但隐藏窗口」之外的启动行为配置项（比如「登录时要不要显示窗口」的可选开关）。
- 不引入 npm 依赖 `@tauri-apps/plugin-autostart`（见 §3 的方案对比）。
- 不做安卓端 / Web 控制台的自启（安卓由系统的 VPN 服务拉起，Web 控制台是浏览器页面）。
- 不做「计划任务 / 登录项」之外的第三套自启机制。

### 反目标（做成了也算失败）

- 插件的 JS API 暴露给 webview（不引 npm 包就没有这条路；`capabilities/default.json` **不加** `autostart:*` 权限）。
- 桌面端 WebView 进程以提权身份运行（既有铁律，不变）。
- 开关显示的状态与系统真实状态不一致（必须每次读系统）。
- 自启失败时静默吞掉错误（要让用户看到「设置失败」）。

## 3. 方案对比与选定

| 方案 | 做法 | 取舍 |
| --- | --- | --- |
| **A（选定）Rust 侧命令封装** | 插件在 Rust 侧注册；`commands.rs` 加 `autostart_status` / `autostart_set` 两个 Tauri 命令；界面层用 `Bridge` 可选方法 + `capabilities` 声明接入 | 不引 npm 包、不动 `capabilities` 权限；与 `check_update`（同样是 Rust 侧实现官方能力）的既有做法一致；界面层零平台分支 |
| B 插件 JS API 直连 | 装 `@tauri-apps/plugin-autostart`，`capabilities` 加 `autostart:default`，前端直接调 | 少写一层 Rust，但 `@meshlink/ui` 是三端共用、安卓/Web 没有这个包 → 界面层要么塞平台判断、要么让桌面端自己在 `bridge.ts` 里包一层，与「界面层不感知平台专有 API」的约定相悖 |
| C 只注册插件、不给界面入口 | 插件装上但没有开关 | 用户没法开关，等于没做 —— 排除 |

**选定 A**（用户 2026-12-01 确认）。

## 4. 实现要点

### 4.1 Rust 侧（`apps/desktop/src-tauri`）

1. `Cargo.toml`：加 `tauri-plugin-autostart = "2"`（版本 2.7.0；插件对 tauri 的最低要求 2.12，当前锁文件已满足）。
2. `src/lib.rs`：
   - 注册插件：`tauri_plugin_autostart::Builder::new().app_name("MeshLink").arg("--autostart").build()`。
     - `app_name` 显式给 **"MeshLink"**（默认会用 Cargo 包名 `meshlink-desktop`）——
       这也是注册表值名 / `.desktop` 文件名 / LaunchAgent plist 名，**卸载清理要按这个名字来**。
     - 用 `Builder` 而不是 `init()`：要传 `app_name` 与启动参数。
     - macOS 的 `MacosLauncher::LaunchAgent` 是默认值，不用额外指定（`Builder::macos_launcher` 是 `#[cfg(target_os = "macos")]`）。
   - **注册顺序**：单例插件必须第一个（既有约束），自启插件放在它之后。
3. `src/commands.rs`：加两个命令（都不碰守护进程，是纯本地系统操作）：
   - `autostart_status() -> bool`：`app.autolaunch().is_enabled()`。
   - `autostart_set(enabled: bool) -> ()`：`enable()` / `disable()`。
   - 失败统一转 `BridgeError::Api(原因)`（不新增错误码：`daemon_down` / `needs_admin` / `not_joined` 都不适用于系统设置类失败）。
4. **静默启动**：
   - `tauri.conf.json` 的 main 窗口加 `"visible": false`（**不靠「先显示再隐藏」** —— 那样每次登录都会闪一下窗口）。
   - `setup()` 里：不是自启启动 → `tray::show_window(app.handle())` 把主窗口叫出来（保持现有「启动就有窗口」的行为）；
     是自启启动（进程参数里有 `--autostart`）→ 留在托盘，不弹窗。
   - 兜底：万一参数没传到（见 §6 的 Windows 引号坑），表现只是「开机弹了窗」，不影响功能。

### 4.2 前端

- `packages/ui/src/api/types.ts`：`BridgeCapabilities` 加 `autostart?: boolean`（缺省 = 不支持，界面据此隐藏入口）。
- `packages/ui/src/bridge.ts`：`Bridge` 加两个可选方法
  ```ts
  autostartStatus?(): Promise<boolean>
  setAutostart?(enabled: boolean): Promise<void>
  ```
- `apps/desktop/src/bridge.ts`：实现这两个方法（`invoke('autostart_status')` / `invoke('autostart_set', { enabled })`），
  并在 `capabilities` 里声明 `autostart: true`。
- `packages/ui/src/pages/ProfilePage.vue`：新增「启动」区块（与「外观」同级），一个「开机自启」开关：
  - 只在平台声明了 `autostart` 能力时显示；
  - 初值由 `autostartStatus()` 读；切换时调 `setAutostart(value)`，失败**回滚开关**并提示；
  - 文案：`开机自启` + 副标题 `登录系统后自动启动（驻留托盘）`—— 一行，不写解释性长文。

### 4.3 卸载清理

- Windows（`windows/hooks.nsh` 的 `NSIS_HOOK_PREUNINSTALL`）：删注册表自启条目
  `DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "MeshLink"`（HKLM 同理，卸载是管理员）。
  值名 = §4.1 里给的 `app_name`。
- Linux / macOS：**没有卸载钩子**（deb 的 `postrm` 以 root 跑，不该删用户目录里的文件；macOS 是手动删 `.app`）。
  残留的 `.desktop` / `LaunchAgent` 指向已删路径时系统会忽略（Linux 找不到可执行文件直接跳过；
  macOS 会报一次失败）。**接受这个残留**，在文档里写明「卸载前先在界面里关掉开关」。

## 5. 测试与验收

- Rust（`apps/desktop/src-tauri` 目录内）：
  `cargo test` / `cargo clippy --all-targets -- -D warnings` / `cargo fmt --all -- --check`。
- 前端：`pnpm --filter @meshlink/ui typecheck`、`pnpm test`（给「我的」页的开关补一条 vitest：
  平台声明能力时显示开关、切换会调 `setAutostart`、失败回滚）。
- 真机（Windows）：开开关 → 注销重登 → 进程在、**主窗口没弹**、托盘图标在 → 关开关 → 重登 → 进程不在。

## 6. 已知风险

- **Windows 注册表值不带引号**（`auto-launch` 的实现：`"<exe 路径> <参数>"`）。默认装在 `C:\Program Files\MeshLink\MeshLink.exe`（带空格），
  Windows 靠「逐段回退」能正确找到可执行文件，但 `--autostart` 参数是否被带上**没有真机验过**。
  兜底：参数丢失只是「开机弹了窗」，功能不受影响。
- **Windows 上 `enable()` 先试 HKLM**：桌面端是普通用户进程 → 写 HKLM 会被拒 → 插件自动落 HKCU（不弹 UAC）。
- macOS 未签名包首次打开要右键 → 打开；自启项指向 `.app` 路径，正常。
- 插件在 Linux 上用 `~/.config/autostart`（XDG），**不是** systemd 用户单元 —— 与守护进程的 systemd 单元互不干扰。

## 7. 要改的文件

| 文件 | 改什么 |
| --- | --- |
| `apps/desktop/src-tauri/Cargo.toml` | 加 `tauri-plugin-autostart` 依赖 |
| `apps/desktop/src-tauri/src/lib.rs` | 注册插件 + `setup()` 里按 `--autostart` 决定显不显示主窗口 |
| `apps/desktop/src-tauri/src/commands.rs` | 加 `autostart_status` / `autostart_set` 两个命令 |
| `apps/desktop/src-tauri/tauri.conf.json` | main 窗口加 `"visible": false` |
| `apps/desktop/src-tauri/windows/hooks.nsh` | 卸载时删注册表自启条目 |
| `packages/ui/src/api/types.ts` | `BridgeCapabilities.autostart` |
| `packages/ui/src/bridge.ts` | `Bridge.autostartStatus?` / `Bridge.setAutostart?` |
| `packages/ui/src/pages/ProfilePage.vue` | 「我的」页加「开机自启」开关 |
| `apps/desktop/src/bridge.ts` | 实现两个方法 + 声明 `capabilities.autostart` |
| `docs/HANDOFF.md` | 现状表与缺口清单同步 |
| `README.md` | 「还没做」表格同步（若有相关条目） |
