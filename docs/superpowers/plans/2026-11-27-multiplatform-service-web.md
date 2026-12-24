# 多平台服务化 + Web 控制台 + Linux/macOS 桌面端 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use subagent-driven-development (recommended) or executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让 meshlink 在 Windows / Linux / macOS 三平台都能「装成服务运行」，CLI 能管服务，并能用浏览器（Web 控制台）操作；同时让 Linux/macOS 桌面端可用。

**Architecture:** 服务托管下沉到 `meshlink-daemon` 的 `service/`（Windows 现有实现不动，新增 systemd / launchd），CLI 通过本地 NDJSON API 转发给特权守护进程执行。Web 控制台是守护进程内置的一个 HTTP 视图（`POST /api` + `GET /api/events` SSE + 静态资源），前端新增 `apps/web` 复用 `@meshlink/ui`。Linux/macOS 桌面端只补「守护进程生命周期唤醒」与打包。

**Tech Stack:** Rust 1.85+ / edition 2021（tokio、axum 0.8、tower-http 0.6）、Vue 3 + TypeScript + Naive UI + Pinia（pnpm 12 + Vite 8 + Vitest 5）、Tauri v2。

**Spec:** `docs/superpowers/specs/2026-11-27-multiplatform-service-web-design.md`

## Global Constraints

- **语言**：代码注释、日志、文档、提交信息一律中文；提交信息用 Conventional Commits（`feat(core): …` / `fix(ui): …` / `docs: …` / `chore(ci): …`）。
- **质量门**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 必须零告警全绿；`apps/desktop/src-tauri` 单独跑同样三条；前端 `pnpm -r test` + `pnpm --filter @meshlink/ui typecheck` 全绿。
- **依赖**：新依赖统一加到根 `Cargo.toml` 的 `[workspace.dependencies]`，成员用 `xxx.workspace = true` 引用。已确认本地 cargo 缓存里有 `axum 0.8.9`、`tower-http 0.6.11`、`tokio-stream 0.1.19`。
- **分层**：`meshlink-server` 不依赖 `meshlink-core`；协议/链路/隧道代码本轮**不动**。
- **平台代码分离**：平台专属依赖只能出现在 `#[cfg(target_os = ...)]` 的模块里；跨平台文件里**一处**都不能出现平台专用依赖名（有单测守着，见 `service.rs` 现有测试 `跨平台文件里不许引用_windows_专用依赖`）。
- **纯函数可测**：systemd / launchd 的「命令拼装、单元渲染、状态解析」必须是纯函数，且**在所有平台都编译**（照 `crates/meshlink-core/src/firewall/linux.rs` 的做法：`#![allow(dead_code)]` + `#[cfg]` 只门禁执行部分），这样 Windows CI 上就能测 macOS/Linux 路径。
- **协议常量不动**：ALPN `meshlink/2`、虚拟网段 `100.66.0.0/16`、本地 API 默认端口 `47832`、令牌文件名 `api-token` 都不改。Web 控制台用**新端口** `47831`（默认值，可改）。
- **UI 文案**：客观克制，不加解释性备注（AGENTS.md 第 3 节）。
- **不写凭据**：令牌 / 口令 / 私钥不进仓库、不进日志明文。

## Review Focus

以下五类输入/状况最容易咬人，各自的测试挂在对应任务里：

1. **令牌不对 / 缺失时的 Web 请求** —— 必须 401，且**不能**回显令牌（HTTPS/回环假设不成立时也别泄漏）。
2. **守护进程被 `service restart` 自己重启掉** —— 调用方会看到连接断开，要给一句人话而不是「未知错误」（Task 5/6）。
3. **非特权用户调 `service install`** —— 必须明确说「要 root / 管理员」，不能静默失败或半装（Task 2/3/4）。
4. **服务已存在时重复 `install`** —— 必须幂等（先停 → 覆盖 → 重启），不能出现「两个实例抢同一个端口」（Task 2/3）。
5. **系统上没有 systemd / launchd（容器、WSL、开发机）** —— `status` 必须返回「未安装」而不是报错，`install` 必须说清缺什么（Task 2/3）。

---

## 文件结构

```text
crates/meshlink-core/src/api/
  mod.rs        + ServiceAction / ServiceStatus / Request::Service
  ndjson.rs     + PushedVersions 公开、snapshot_events() 提取（Web 复用，避免版本逻辑两份）
  web.rs        【新】Web 控制台的 HTTP 服务器（axum）
crates/meshlink-daemon/src/
  service.rs    门面：三平台统一语义、handle()、ServiceState::as_str
  service/linux.rs   【新】systemd
  service/macos.rs   【新】launchd
  service/windows.rs 现有实现（仅加一个被忽略的参数）
  service/other.rs   现有桩
  web.rs        【新】Web 资源目录解析 + 起 Web 服务
  run.rs        + RunOptions.web / web_addr / web_root；防火墙分支统一
  main.rs       + run 的 --web/--web-addr/--web-root
  app.rs        + Request::Service 分支
crates/meshlink-cli/src/
  main.rs       + service 子命令、web 子命令
apps/web/       【新】Web 控制台前端（Vite 应用 + bridge）
apps/desktop/src-tauri/src/
  daemon.rs     + unix 分支（systemctl / launchctl）
packaging/linux/install.sh     账号流程 + --web
packaging/macos/install.sh     账号流程 + --web
.github/workflows/ci.yml       macOS 硬门禁 + desktop-linux/desktop-macos/web job
```

---

## Part 一：服务托管（三平台统一）

### Task 1: core 的服务管理请求与响应类型

**Files:**
- Modify: `crates/meshlink-core/src/api/mod.rs`
- Test: 同文件内的 `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: 无（起点）
- Produces:
  - `meshlink_core::api::ServiceAction`（`Install | Uninstall | Start | Stop | Restart | Status`，`serde(rename_all = "snake_case")`，派生 `Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq`）
  - `meshlink_core::api::ServiceStatus { state: String, supported: bool, message: String }`（派生 `Serialize, Deserialize, Clone, Debug, PartialEq, Eq`）
  - `meshlink_core::api::Request::Service { action: ServiceAction, forward_lan_listen: bool, copy: bool }`

- [ ] **Step 1: 写失败的测试**（加到 `crates/meshlink-core/src/api/mod.rs` 的测试模块）

```rust
#[test]
fn 服务请求能反序列化() {
    let req: Request = serde_json::from_str(
        r#"{"method":"service","params":{"action":"install","forward_lan_listen":true,"copy":false}}"#,
    )
    .unwrap();
    assert_eq!(
        req,
        Request::Service {
            action: ServiceAction::Install,
            forward_lan_listen: true,
            copy: false,
        }
    );
}

#[test]
fn 服务请求缺省不改动作() {
    let req: Request =
        serde_json::from_str(r#"{"method":"service","params":{"action":"status"}}"#).unwrap();
    assert_eq!(
        req,
        Request::Service {
            action: ServiceAction::Status,
            forward_lan_listen: false,
            copy: false,
        }
    );
}

#[test]
fn 服务动作序列化成小写() {
    let value = serde_json::to_value(Request::Service {
        action: ServiceAction::Start,
        forward_lan_listen: false,
        copy: true,
    })
    .unwrap();
    assert_eq!(
        value,
        serde_json::json!({"method":"service","params":{"action":"start","forward_lan_listen":false,"copy":true}})
    );
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-core api::tests::服务请求`
Expected: 编译失败（`ServiceAction` / `Request::Service` 不存在）

- [ ] **Step 3: 实现**

在 `crates/meshlink-core/src/api/mod.rs` 里加：

```rust
/// 服务管理动作（装 / 启 / 停 / 状态）。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServiceAction {
    /// 装服务（并启动）。
    Install,
    /// 卸服务。
    Uninstall,
    /// 启动。
    Start,
    /// 停止。
    Stop,
    /// 重启。
    Restart,
    /// 查状态。
    Status,
}

/// 服务状态（回给客户端）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ServiceStatus {
    /// `running` / `stopped` / `not_installed` / `unknown`。
    pub state: String,
    /// 这个平台支不支持服务托管。
    pub supported: bool,
    /// 一句给人看的说明。
    pub message: String,
}
```

并在 `Request` 枚举里加：

```rust
    /// 服务管理（装 / 启 / 停 / 状态）。
    ///
    /// **特权在守护进程这边**：CLI 只转发，systemd / launchd / SCM 的实际操作
    /// 由守护进程以特权身份执行。
    Service {
        /// 要做的动作。
        action: ServiceAction,
        /// 装服务时：允许把转发监听开在非回环地址上。
        #[serde(default)]
        forward_lan_listen: bool,
        /// 装服务时：把守护进程二进制复制到平台约定的安装目录。
        #[serde(default)]
        copy: bool,
    },
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-core api::`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/meshlink-core/src/api/mod.rs
git commit -m "feat(core): 本地 API 加服务管理请求与状态类型"
```

---

### Task 2: systemd 服务管理（Linux）

**Files:**
- Create: `crates/meshlink-daemon/src/service/linux.rs`
- Test: 同文件内的 `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: Task 1 的 `api::ServiceAction`（本任务不用）、`crate::service::ServiceState`
- Produces（供 Task 4 的门面调用）:
  - `pub(super) const UNIT_NAME: &str = "meshlinkd.service"`
  - `pub(super) const UNIT_PATH: &str = "/etc/systemd/system/meshlinkd.service"`
  - `pub(super) const BIN_PATH: &str = "/usr/bin/meshlinkd"`
  - `pub(super) const DATA_DIR: &str = "/var/lib/meshlink"`
  - `pub(super) fn render_unit(exec_start: &str, data_dir: &str) -> String`
  - `pub(super) fn systemctl_args(subcommand: &str) -> Vec<String>`
  - `pub(super) fn parse_active(output: &str) -> ServiceState`
  - `pub(super) fn install(exe: &Path, forward_lan_listen: bool, copy: bool) -> Result<()>`
  - `pub(super) fn uninstall() -> Result<()>`
  - `pub(super) fn start() -> Result<()>`
  - `pub(super) fn stop() -> Result<()>`
  - `pub(super) fn status() -> Result<ServiceState>`

- [ ] **Step 1: 写失败的测试**（纯函数部分）

```rust
#[test]
fn 单元把_exec_start_换成实际路径() {
    let unit = render_unit("/usr/bin/meshlinkd run --data-dir /var/lib/meshlink", DATA_DIR);
    assert!(unit.contains("ExecStart=/usr/bin/meshlinkd run --data-dir /var/lib/meshlink"));
    assert!(!unit.contains("ExecStart=/usr/bin/meshlinkd run --data-dir /var/lib/meshlink\nExecStart="));
}

#[test]
fn 单元数据目录不是默认时不用_state_directory() {
    let unit = render_unit("/usr/bin/meshlinkd run --data-dir /srv/ml", "/srv/ml");
    assert!(unit.contains("/srv/ml"));
    assert!(!unit.contains("\nStateDirectory=meshlink"));
}

#[test]
fn 单元默认数据目录保留_state_directory() {
    let unit = render_unit("/usr/bin/meshlinkd run --data-dir /var/lib/meshlink", DATA_DIR);
    assert!(unit.contains("\nStateDirectory=meshlink"));
}

#[test]
fn systemctl_参数是纯函数() {
    assert_eq!(
        systemctl_args("is-active"),
        vec!["is-active".to_string(), UNIT_NAME.to_string()]
    );
}

#[test]
fn 解析_is_active_的输出() {
    assert_eq!(parse_active("active\n"), ServiceState::Running);
    assert_eq!(parse_active("inactive\n"), ServiceState::Stopped);
    assert_eq!(parse_active("failed\n"), ServiceState::Stopped);
    assert_eq!(parse_active(""), ServiceState::Unknown);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-daemon service::linux::`
Expected: 编译失败（模块还不存在）

- [ ] **Step 3: 实现纯函数部分**

文件头注释要写明：模板来自 `packaging/linux/meshlinkd.service`（`include_str!`），Rust 与安装脚本共用同一份。

```rust
//! Linux 的服务托管：systemd。
//!
//! **纯函数在所有平台都编译**（命令拼装 / 单元渲染 / 输出解析），
//! 只有「真的执行命令」的部分用 `#[cfg(target_os = "linux")]` 门禁 ——
//! 这样 Windows CI 上也能测 Linux 的代码路径。

#![allow(dead_code)]

use std::path::Path;

use crate::error::{Error, Result};
use crate::service::ServiceState;

/// 单元名。
pub(super) const UNIT_NAME: &str = "meshlinkd.service";
/// 单元文件路径。
pub(super) const UNIT_PATH: &str = "/etc/systemd/system/meshlinkd.service";
/// 二进制的约定安装位置。
pub(super) const BIN_PATH: &str = "/usr/bin/meshlinkd";
/// 数据目录的约定位置。
pub(super) const DATA_DIR: &str = "/var/lib/meshlink";
/// 单元模板（与 packaging/linux/install.sh 用的是同一份）。
const UNIT_TEMPLATE: &str = include_str!("../../../../packaging/linux/meshlinkd.service");

/// 渲染单元文件：替换 `ExecStart=` 与 `StateDirectory=` 两行。
pub(super) fn render_unit(exec_start: &str, data_dir: &str) -> String {
    let mut out = String::new();
    for line in UNIT_TEMPLATE.lines() {
        if line.starts_with("ExecStart=") {
            out.push_str(&format!("ExecStart={exec_start}"));
        } else if line.starts_with("StateDirectory=") {
            // StateDirectory 只认 /var/lib/<名字>；改了数据目录就由脚本自己建目录。
            if data_dir == DATA_DIR {
                out.push_str("StateDirectory=meshlink");
            } else {
                out.push_str(&format!(
                    "# StateDirectory=meshlink（数据目录改成了 {data_dir}，不用 systemd 建）"
                ));
            }
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// `systemctl` 的参数（纯函数）。
pub(super) fn systemctl_args(subcommand: &str) -> Vec<String> {
    vec![subcommand.to_string(), UNIT_NAME.to_string()]
}

/// 解析 `systemctl is-active` 的输出。
pub(super) fn parse_active(output: &str) -> ServiceState {
    match output.trim() {
        "active" | "activating" | "reloading" => ServiceState::Running,
        "inactive" | "failed" | "deactivating" => ServiceState::Stopped,
        _ => ServiceState::Unknown,
    }
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-daemon service::linux::`
Expected: PASS

- [ ] **Step 5: 实现执行部分**（`#[cfg(target_os = "linux")]`）

要点（实现者照此写）：
- `install(exe, forward_lan_listen, copy)`：
  1. 校验 root：`geteuid() == 0`，否则 `Err(Error::Other("装服务要 root 权限：用 sudo 跑一次"))`。
  2. `copy` 为真时把 `exe` 复制到 `/usr/bin/meshlinkd`（`std::fs::copy` + `set_permissions` 0o755）。
  3. 渲染单元（`ExecStart` = `<bin> run --data-dir <data_dir>`，需要转发监听时追加 `--forward-lan-listen`）。
  4. 写 `/etc/systemd/system/meshlinkd.service`（先备份旧的到 `.bak`）。
  5. `systemctl daemon-reload` → `systemctl stop <unit>`（忽略失败）→ `systemctl enable <unit>` → `systemctl start <unit>`。
  6. 每条命令失败都要把 stdout+stderr 拼成一句人话（`Error::Other`）。
- `uninstall()`：`systemctl disable --now <unit>`（忽略失败）→ 删单元 → `daemon-reload`。
- `start()` / `stop()`：`systemctl start|stop <unit>`。
- `status()`：`systemctl is-active <unit>` → `parse_active`；单元文件不存在 → `ServiceState::NotInstalled`；`systemctl` 不存在（容器里）→ `ServiceState::Unknown`。
- 单元文件不存在时 `status()` 必须返回 `NotInstalled`（Review Focus 第 5 条）。

- [ ] **Step 6: 跑质量门**

Run: `cargo fmt --all && cargo clippy -p meshlink-daemon --all-targets -- -D warnings && cargo test -p meshlink-daemon`
Expected: 零告警、测试全绿

- [ ] **Step 7: 提交**

```bash
git add crates/meshlink-daemon/src/service/linux.rs
git commit -m "feat(daemon): Linux 的 systemd 服务管理"
```

---

### Task 3: launchd 服务管理（macOS）

**Files:**
- Create: `crates/meshlink-daemon/src/service/macos.rs`
- Test: 同文件内的 `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: `crate::service::ServiceState`
- Produces:
  - `pub(super) const LABEL: &str = "cn.meshlink.daemon"`
  - `pub(super) const PLIST_PATH: &str = "/Library/LaunchDaemons/cn.meshlink.daemon.plist"`
  - `pub(super) const BIN_PATH: &str = "/usr/local/bin/meshlinkd"`
  - `pub(super) const DATA_DIR: &str = "/Library/Application Support/meshlink"`
  - `pub(super) const LOG_DIR: &str = "/Library/Logs/meshlink"`
  - `pub(super) fn render_plist(exec_path: &str, data_dir: &str, log_dir: &str) -> String`
  - `pub(super) fn launchctl_args(subcommand: &str) -> Vec<String>`
  - `pub(super) fn parse_print_state(output: &str) -> ServiceState`
  - `pub(super) fn install(exe: &Path, forward_lan_listen: bool, copy: bool) -> Result<()>`
  - `pub(super) fn uninstall() -> Result<()>`
  - `pub(super) fn start() -> Result<()>`
  - `pub(super) fn stop() -> Result<()>`
  - `pub(super) fn status() -> Result<ServiceState>`

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn plist_把可执行文件与数据目录换掉() {
    let plist = render_plist(BIN_PATH, DATA_DIR, LOG_DIR);
    assert!(plist.contains("<string>/usr/local/bin/meshlinkd</string>"));
    assert!(plist.contains("<string>/Library/Application Support/meshlink</string>"));
    assert!(plist.contains("<string>/Library/Logs/meshlink/meshlinkd.out.log</string>"));
}

#[test]
fn launchctl_参数带上标签() {
    assert_eq!(
        launchctl_args("print"),
        vec!["print".to_string(), format!("system/{LABEL}")]
    );
}

#[test]
fn 解析_launchctl_print_的状态() {
    assert_eq!(
        parse_print_state("state = running\n\tpid = 123\n"),
        ServiceState::Running
    );
    assert_eq!(parse_print_state("state = not running\n"), ServiceState::Stopped);
    assert_eq!(parse_print_state("Could not find service\n"), ServiceState::NotInstalled);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-daemon service::macos::`
Expected: 编译失败

- [ ] **Step 3: 实现纯函数部分**

```rust
//! macOS 的服务托管：LaunchDaemon。
//!
//! 与 Linux 一样：纯函数全平台可测，执行部分门禁在 `target_os = "macos"`。

#![allow(dead_code)]

use std::path::Path;

use crate::error::{Error, Result};
use crate::service::ServiceState;

/// launchd 的标签。
pub(super) const LABEL: &str = "cn.meshlink.daemon";
/// plist 的安装路径。
pub(super) const PLIST_PATH: &str = "/Library/LaunchDaemons/cn.meshlink.daemon.plist";
/// 二进制的约定安装位置。
pub(super) const BIN_PATH: &str = "/usr/local/bin/meshlinkd";
/// 数据目录的约定位置。
pub(super) const DATA_DIR: &str = "/Library/Application Support/meshlink";
/// 日志目录的约定位置。
pub(super) const LOG_DIR: &str = "/Library/Logs/meshlink";
/// plist 模板（与 packaging/macos/install.sh 用的是同一份）。
const PLIST_TEMPLATE: &str = include_str!("../../../../packaging/macos/cn.meshlink.daemon.plist");
```

`render_plist` 的实现：逐行替换模板里的
`<string>/usr/local/bin/meshlinkd</string>` → 新的可执行文件路径、
`<string>/Library/Application Support/meshlink</string>` → 新的数据目录、
`<string>/Library/Logs/meshlink/meshlinkd.out.log</string>` 与
`.../meshlinkd.err.log</string>` → 新的日志目录。
**带空格的值不加分隔引号**（plist 的 `<string>` 元素里不需要引号，加了就是路径的一部分）。

`launchctl_args(subcommand)`：
- `print` / `bootstrap` / `bootout` / `enable` / `disable` / `kickstart` 一律带 `system/cn.meshlink.daemon`；
- `bootstrap` 额外带 plist 路径（第二个参数）→ 实现成
  `launchctl_args("bootstrap")` 返回 `["bootstrap", "system/cn.meshlink.daemon"]`，
  plist 路径由调用方 push 进去（保持纯函数简单）。

`parse_print_state`：`"state = running"` → Running；`"state = not running"` → Stopped；
输出含 `"Could not find service"` → NotInstalled；其它 → Unknown。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-daemon service::macos::`
Expected: PASS

- [ ] **Step 5: 实现执行部分**（`#[cfg(target_os = "macos")]`）

要点：
- `install(exe, forward_lan_listen, copy)`：
  1. 校验 root（`geteuid() == 0`），否则报错「装服务要管理员权限：用 sudo 跑一次」。
  2. `copy` 为真 → 复制到 `/usr/local/bin/meshlinkd` + `chmod 0755` +
     `xattr -d com.apple.quarantine`（去 Gatekeeper 标记）。
  3. 渲染 plist → 写 `/Library/LaunchDaemons/cn.meshlink.daemon.plist`（先备份 `.bak`）。
  4. `mkdir -p /Library/Logs/meshlink`（launchd 不会替我们建）。
  5. `launchctl bootout system/cn.meshlink.daemon`（忽略失败）→
     `launchctl bootstrap system <plist>` → `launchctl enable system/cn.meshlink.daemon` →
     `launchctl kickstart -k system/cn.meshlink.daemon`。
- `uninstall()`：`bootout` → `disable` → 删 plist。
- `start()`：`kickstart -k`；`stop()`：`bootout`。
- `status()`：`launchctl print system/cn.meshlink.daemon` → `parse_print_state`；
  `launchctl` 不存在 → Unknown（不是报错）。

- [ ] **Step 6: 跑质量门**

Run: `cargo fmt --all && cargo clippy -p meshlink-daemon --all-targets -- -D warnings && cargo test -p meshlink-daemon`
Expected: 零告警、测试全绿

- [ ] **Step 7: 提交**

```bash
git add crates/meshlink-daemon/src/service/macos.rs
git commit -m "feat(daemon): macOS 的 LaunchDaemon 服务管理"
```

---

### Task 4: 服务门面三平台统一

**Files:**
- Modify: `crates/meshlink-daemon/src/service.rs`
- Modify: `crates/meshlink-daemon/src/service/windows.rs`（只加一个被忽略的参数）
- Modify: `crates/meshlink-daemon/src/service/other.rs`（桩改成「本平台不支持」，措辞与新语义一致）
- Test: `crates/meshlink-daemon/src/service.rs` 的测试模块

**Interfaces:**
- Consumes: Task 2 的 `service::linux::*`、Task 3 的 `service::macos::*`、现有 `service::windows::*`
- Produces:
  - `meshlink_daemon::service::ServiceState::as_str(self) -> &'static str`（`"running"` / `"stopped"` / `"not_installed"` / `"unknown"`）
  - `meshlink_daemon::service::SUPPORTED: bool`（Windows / Linux / macOS 为真）
  - `meshlink_daemon::service::install(exe_path: Option<&Path>, forward_lan_listen: bool, copy: bool) -> Result<()>`
  - `meshlink_daemon::service::{uninstall, start, stop, restart, status}`（签名不变，除 `install` 多一个 `copy`）
  - `meshlink_daemon::service::handle(action: api::ServiceAction, forward_lan_listen: bool, copy: bool) -> meshlink_core::api::Result<api::ServiceStatus>`

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn 状态转字符串() {
    assert_eq!(ServiceState::Running.as_str(), "running");
    assert_eq!(ServiceState::Stopped.as_str(), "stopped");
    assert_eq!(ServiceState::NotInstalled.as_str(), "not_installed");
    assert_eq!(ServiceState::Unknown.as_str(), "unknown");
}

#[test]
fn 三大平台都支持服务托管() {
    assert!(SUPPORTED, "Windows / Linux / macOS 都要能装成服务");
}

#[test]
fn handle_查状态返回状态字符串() {
    let status = handle(api::ServiceAction::Status, false, false).unwrap();
    assert!(status.supported);
    assert!(matches!(
        status.state.as_str(),
        "running" | "stopped" | "not_installed" | "unknown"
    ));
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-daemon service::tests::`
Expected: 编译失败（`as_str` / `handle` 不存在）

- [ ] **Step 3: 实现**

`service.rs` 的改动：

```rust
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
mod other;

#[cfg(target_os = "windows")]
use windows as imp;
#[cfg(target_os = "linux")]
use linux as imp;
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
use other as imp;
```

```rust
/// 这个平台支不支持服务托管。
pub const SUPPORTED: bool = cfg!(any(target_os = "windows", target_os = "linux", target_os = "macos"));
```

`ServiceState` 加 `as_str()`；`install` 加 `copy: bool` 参数并透传给 `imp::install`。
`ensure_supported()` 的错误文案改成「这个平台不支持服务托管（只实现了 Windows / Linux / macOS）」。

新增 `handle`：

```rust
/// 执行一次服务操作，把结果整理成回给客户端的形状。
///
/// **错误也回给客户端**（`Err((code, message))`）：CLI 要把原因显示出来，
/// 不能只给一个「失败了」。
pub fn handle(
    action: api::ServiceAction,
    forward_lan_listen: bool,
    copy: bool,
) -> api::Result<api::ServiceStatus> {
    let outcome: Result<String> = match action {
        api::ServiceAction::Install => install(None, forward_lan_listen, copy).map(|()| "服务已装好并启动".to_string()),
        api::ServiceAction::Uninstall => uninstall().map(|()| "服务已卸掉".to_string()),
        api::ServiceAction::Start => start().map(|()| "服务已启动".to_string()),
        api::ServiceAction::Stop => stop().map(|()| "服务已停止".to_string()),
        api::ServiceAction::Restart => restart().map(|()| "服务已重启".to_string()),
        api::ServiceAction::Status => {
            let state = status()?;
            Ok(format!("服务状态：{}", state.label()))
        }
    };
    match outcome {
        Ok(message) => {
            let state = status().unwrap_or(ServiceState::Unknown);
            Ok(api::ServiceStatus { state: state.as_str().to_string(), supported: SUPPORTED, message })
        }
        Err(err) => Err(("api", err.to_string())),
    }
}
```

注意：`Restart` / `Stop` 在 daemon 自己身上执行时会把本进程带走 —— `handle` 里
`Restart` 分支要**先回结果再执行**做不到（进程会死）。因此 `handle` 对 `Restart`
的处理是：返回 `Ok` 前先执行，若进程因此退出，客户端看到连接断开，
`message` 里必须写明「重启会让守护进程自己退出，连接断开是正常的」。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-daemon service::`
Expected: PASS（Windows 上 `handle(Status)` 返回 `not_installed` 或 `unknown`，都合法）

- [ ] **Step 5: 改 windows.rs / other.rs**

- `windows.rs`：`pub(super) fn install(_exe: &Path, _forward_lan_listen: bool, _copy: bool) -> Result<()>`，
  函数体不变（Windows 的二进制由安装包放置，服务直接指向它 —— `_copy` 被忽略，
  注释写明原因）。
- `other.rs`：六个函数的错误文案统一改成
  `Err(Error::Other("这个平台不支持服务托管（只实现了 Windows / Linux / macOS）".to_string()))`，
  `status()` 仍返回 `NotInstalled`。

- [ ] **Step 6: 跑质量门**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 零告警、全绿

- [ ] **Step 7: 提交**

```bash
git add crates/meshlink-daemon/src/service.rs crates/meshlink-daemon/src/service/windows.rs crates/meshlink-daemon/src/service/other.rs
git commit -m "feat(daemon): 服务托管三平台统一（Windows / systemd / launchd）"
```

---

### Task 5: 守护进程通过本地 API 处理服务请求

**Files:**
- Modify: `crates/meshlink-daemon/src/app.rs`（`impl ApiHandler for App` 的 `match req`）
- Test: `crates/meshlink-daemon/src/app.rs` 的测试模块

**Interfaces:**
- Consumes: Task 1 的 `api::Request::Service`、Task 4 的 `service::handle`
- Produces: 本地 API 支持 `{"method":"service","params":{"action":"…"}}`

- [ ] **Step 1: 写失败的测试**

在 `app.rs` 的测试模块里加（用现成的测试用 `App` 构造方式）：

```rust
#[tokio::test]
async fn 服务请求能查状态() {
    let app = App::new(tempfile::tempdir().unwrap().path().to_path_buf(), true).unwrap();
    let value = app.call(api::Request::Service {
        action: api::ServiceAction::Status,
        forward_lan_listen: false,
        copy: false,
    })
    .await
    .unwrap();
    assert!(value.get("state").is_some());
    assert!(value.get("supported").is_some());
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-daemon 服务请求能查状态`
Expected: 编译失败（`match req` 没有 `Service` 分支 → non-exhaustive）

- [ ] **Step 3: 实现**

在 `impl ApiHandler for App` 的 `match req` 里加：

```rust
            // 服务管理：装 / 启 / 停 / 状态。
            //
            // **特权在守护进程这边**：CLI 只转发，systemd / launchd / SCM
            // 的实际操作由守护进程以特权身份执行。
            Request::Service { action, forward_lan_listen, copy } => {
                let status = crate::service::handle(action, forward_lan_listen, copy)?;
                to_value(status)
            }
```

（`handle` 的错误类型是 `api::Error`，`?` 需要 `From<api::Error> for (String, String)`；
若没有，就在 `handle` 里直接返回 `Err(("api", msg))` 形状 —— 二选一，
实现者按 `app.rs` 里既有的错误转换习惯来。）

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-daemon 服务请求`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/meshlink-daemon/src/app.rs
git commit -m "feat(daemon): 本地 API 支持服务管理"
```

---

### Task 6: CLI 的 service 与 web 子命令

**Files:**
- Modify: `crates/meshlink-cli/src/main.rs`
- Test: 同文件内的 `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: Task 1 的 `api::Request::Service`、Task 5 的守护进程端点
- Produces:
  - `meshlink service install [--forward-lan-listen] [--no-copy]`
  - `meshlink service uninstall|start|stop|restart`
  - `meshlink service status [--json]`
  - `meshlink web url [--open]`（打印带令牌的 Web 控制台地址；`--open` 用系统默认浏览器打开）

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn 有_service_与_web_子命令() {
    let names: Vec<String> = Cli::command()
        .get_subcommands()
        .map(|sub| sub.get_name().to_string())
        .collect();
    assert!(names.iter().any(|n| n == "service"), "要有 service 子命令：{names:?}");
    assert!(names.iter().any(|n| n == "web"), "要有 web 子命令：{names:?}");
}

#[test]
fn service_有六个动作() {
    let service = Cli::command()
        .get_subcommands()
        .find(|sub| sub.get_name() == "service")
        .unwrap();
    let names: Vec<String> = service
        .get_subcommands()
        .map(|sub| sub.get_name().to_string())
        .collect();
    for expected in ["install", "uninstall", "start", "stop", "restart", "status"] {
        assert!(names.iter().any(|n| n == expected), "service 要有 {expected}：{names:?}");
    }
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-cli service_有六个动作`
Expected: FAIL（没有 service 子命令）

- [ ] **Step 3: 实现**

在 `Command` 枚举里加：

```rust
    /// 管理守护进程服务（装 / 启 / 停 / 状态）。
    ///
    /// **由守护进程代执行**：CLI 只把请求转发给本机 API，
    /// systemd / launchd / SCM 的实际操作在守护进程（特权身份）里做。
    Service {
        /// 动作。
        #[command(subcommand)]
        command: ServiceCommand,
    },

    /// Web 控制台。
    Web {
        /// 动作。
        #[command(subcommand)]
        command: WebCommand,
    },
```

```rust
/// service 的动作。
#[derive(Subcommand, Debug)]
enum ServiceCommand {
    /// 装服务（并启动）。需要 root / 管理员。
    Install {
        /// 允许把端口转发的监听开在非回环地址上。
        #[arg(long)]
        forward_lan_listen: bool,
        /// 不复制二进制：服务直接指向当前这个可执行文件。
        #[arg(long)]
        no_copy: bool,
    },
    /// 卸服务。
    Uninstall,
    /// 启动服务。
    Start,
    /// 停止服务。
    Stop,
    /// 重启服务（升级后换二进制用）。
    Restart,
    /// 查服务状态。
    Status {
        /// 以 JSON 输出（给脚本用）。
        #[arg(long)]
        json: bool,
    },
}

/// web 的动作。
#[derive(Subcommand, Debug)]
enum WebCommand {
    /// 打印 Web 控制台的地址（带令牌）。
    Url {
        /// 用系统默认浏览器打开。
        #[arg(long)]
        open: bool,
    },
}
```

实现 `cmd_service(cli, command)`：
- 把动作映射成 `api::ServiceAction`（`Install` → `action: Install, forward_lan_listen, copy: !no_copy`）。
- `let client = daemon(cli)?.connect().await?;`
- `let value = client.call(api::Request::Service { .. }).await?;`
- `Status` 且 `--json` → 打印原始 JSON；否则打印 `message` 与 `state`。

实现 `cmd_web(cli, command)`：
- 读令牌：`api::paths::api_token_path(&api::paths::data_dir(false, cli.data_dir.as_deref()))`，
  读不到就报错「守护进程没起，或令牌还没生成」。
- 打印 `http://127.0.0.1:47831/?token=<token>`（端口与 `api::DEFAULT_PORT` 同源常量：
  在 core 的 `api` 里加 `pub const WEB_DEFAULT_PORT: u16 = 47831;`）。
- `--open` 时用系统默认浏览器打开：Windows `cmd /C start "" <url>`、
  macOS `open <url>`、Linux `xdg-open <url>`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p meshlink-cli`
Expected: PASS

- [ ] **Step 5: 跑质量门**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 零告警、全绿

- [ ] **Step 6: 提交**

```bash
git add crates/meshlink-cli/src/main.rs crates/meshlink-core/src/api/mod.rs
git commit -m "feat(cli): 加 service 与 web 子命令"
```

---

## Part 二：Web 控制台

### Task 7: core 的 Web HTTP 层

**Files:**
- Modify: `crates/meshlink-core/Cargo.toml`（加 `axum`、`tower-http`、`tokio-stream`）
- Modify: `Cargo.toml`（`[workspace.dependencies]`）
- Modify: `crates/meshlink-core/src/api/mod.rs`（`pub mod web;`、加 `WEB_DEFAULT_PORT`）
- Modify: `crates/meshlink-core/src/api/ndjson.rs`（把 `PushedVersions` 与拆事件逻辑公开出来给 Web 复用）
- Create: `crates/meshlink-core/src/api/web.rs`
- Test: `crates/meshlink-core/src/api/web.rs` 的测试模块 + `crates/meshlink-core/tests/`（可选集成测试）

**Interfaces:**
- Consumes: Task 1 的 `api::Request`、既有 `api::ApiHandler`（`call` + `events`）、`api::Response`、`api::ApiEvent`、`api::EventSnapshot`
- Produces:
  - `meshlink_core::api::WEB_DEFAULT_PORT: u16 = 47831`
  - `meshlink_core::api::ndjson::PushedVersions`（公开，`Default`）
  - `meshlink_core::api::ndjson::snapshot_events(snapshot: &EventSnapshot, pushed: &mut PushedVersions) -> Vec<ApiEvent>`
  - `meshlink_core::api::web::WebOptions { addr: SocketAddr, token: String, root: PathBuf }`
  - `meshlink_core::api::web::serve_web(opts: WebOptions, handler: Arc<dyn ApiHandler>) -> Result<()>`

- [ ] **Step 1: 加依赖**

根 `Cargo.toml` 的 `[workspace.dependencies]`：

```toml
axum = { version = "0.8", default-features = false, features = ["http1", "json", "tokio"] }
tower-http = { version = "0.6", features = ["fs"] }
tokio-stream = { version = "0.1", features = ["sync"] }
```

`crates/meshlink-core/Cargo.toml`：

```toml
axum.workspace = true
tower-http.workspace = true
tokio-stream.workspace = true
```

- [ ] **Step 2: 写失败的测试**（`crates/meshlink-core/src/api/web.rs`）

```rust
#[tokio::test]
async fn 令牌不对时接口回_401() {
    let handler = Arc::new(TestHandler::default());
    let server = start_test_server(handler).await;   // 监听 127.0.0.1:0
    let resp = reqwest_get(&server, "wrong-token").await;
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn 令牌对时能查状态() {
    let handler = Arc::new(TestHandler::default());
    let server = start_test_server(handler).await;
    let resp = reqwest_post(&server, "right-token", r#"{"method":"status"}"#).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "ok");
}
```

（测试里不发真实 HTTP 请求也可以：直接调路由的 handler 函数并构造
`axum::http::Request`。实现者选一种，但**必须**断言 401 与 200 两条路径，
以及「令牌不对时响应体里不含令牌原文」。）

- [ ] **Step 3: 跑测试确认失败**

Run: `cargo test -p meshlink-core api::web::`
Expected: 编译失败（模块还不存在）

- [ ] **Step 4: 提取快照拆事件逻辑**（`ndjson.rs`）

把现有的 `PushedVersions` 与 `push_snapshot` 改成公开的纯函数：

```rust
/// 订阅方已经推送过的版本。
#[derive(Debug, Clone, Copy, Default)]
pub struct PushedVersions { devices: u64, status: u64 }

/// 把一份快照拆成「这次该推的事件」（版本变了才推）。
pub fn snapshot_events(snapshot: &EventSnapshot, pushed: &mut PushedVersions) -> Vec<ApiEvent> {
    let mut out = Vec::new();
    if snapshot.devices_version != pushed.devices {
        pushed.devices = snapshot.devices_version;
        out.push(ApiEvent::Devices(snapshot.devices.clone()));
    }
    if snapshot.status_version != pushed.status {
        pushed.status = snapshot.status_version;
        out.push(ApiEvent::Status(snapshot.status.clone()));
    }
    out
}
```

`push_snapshot` 改成调用它（行为不变）。

- [ ] **Step 5: 实现 `api/web.rs`**

要点：
- 路由：
  - `GET /api/health` → `Json(json!({"ok": true}))`
  - `POST /api` → body 是 `api::Request` → `handler.call(req)` →
    `Json(api::Response::Ok{result} | api::Response::Err{code,message})`
  - `GET /api/events` → SSE：订阅 `handler.events()`，把 `snapshot_events` 的结果
    逐条写成 `data: {"type":"event","result":{…}}\n\n`。
  - 其余路径 → `ServeDir::new(root).append_index_html_on_directories(true)`。
- **鉴权中间件**：`from_fn_with_state`，检查
  `x-meshlink-token` 头 **或** 查询参数 `token`；不匹配 → 401，
  **响应体不回显令牌**。
- SSE 的事件体是 `api::Response::Event(ApiEvent)` 的 JSON（与 NDJSON 完全一致），
  前端一套解析代码通吃。
- 静态资源：`root` 不存在 → 起服务前先报错（`Error::Other("Web 资源目录不存在：…")`）。

- [ ] **Step 6: 跑测试确认通过**

Run: `cargo test -p meshlink-core api::web::`
Expected: PASS

- [ ] **Step 7: 跑质量门**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 零告警、全绿

- [ ] **Step 8: 提交**

```bash
git add Cargo.toml crates/meshlink-core/Cargo.toml crates/meshlink-core/src/api/mod.rs crates/meshlink-core/src/api/ndjson.rs crates/meshlink-core/src/api/web.rs
git commit -m "feat(core): Web 控制台的 HTTP 层（静态资源 + /api + SSE）"
```

---

### Task 8: 守护进程内置 Web 控制台

**Files:**
- Create: `crates/meshlink-daemon/src/web.rs`
- Modify: `crates/meshlink-daemon/src/run.rs`（`RunOptions` + 起 Web 服务）
- Modify: `crates/meshlink-daemon/src/main.rs`（`run` 的 `--web` / `--web-addr` / `--web-root`）
- Test: `crates/meshlink-daemon/src/web.rs` 的测试模块

**Interfaces:**
- Consumes: Task 7 的 `api::web::{WebOptions, serve_web}`、Task 1 的 `api::WEB_DEFAULT_PORT`
- Produces:
  - `meshlink_daemon::web::resolve_root(explicit: Option<&Path>, exe_dir: &Path, data_dir: &Path) -> Result<PathBuf>`
  - `meshlink_daemon::web::serve(app: Arc<App>, token: String, opts: WebOptions) -> Result<()>`
  - `meshlink_daemon::run::RunOptions` 新增 `web: bool`、`web_addr: SocketAddr`、`web_root: Option<PathBuf>`

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn 资源目录按顺序找() {
    let tmp = tempfile::tempdir().unwrap();
    let candidate = tmp.path().join("web");
    std::fs::create_dir_all(&candidate).unwrap();
    let found = resolve_root(None, tmp.path(), tmp.path()).unwrap();
    assert_eq!(found, candidate);
}

#[test]
fn 显式指定优先() {
    let tmp = tempfile::tempdir().unwrap();
    let explicit = tmp.path().join("mine");
    std::fs::create_dir_all(&explicit).unwrap();
    assert_eq!(resolve_root(Some(&explicit), tmp.path(), tmp.path()).unwrap(), explicit);
}

#[test]
fn 找不到要说清楚() {
    let tmp = tempfile::tempdir().unwrap();
    let err = resolve_root(None, tmp.path(), tmp.path()).unwrap_err();
    assert!(err.to_string().contains("Web"));
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p meshlink-daemon web::tests::`
Expected: 编译失败

- [ ] **Step 3: 实现 `web.rs`**

```rust
//! Web 控制台：守护进程内置的浏览器界面。
//!
//! **为什么内置**：Linux / macOS 上的界面只有这一份就够用了 ——
//! 无桌面的机器（NAS）装个浏览器标签页就能操作，
//! 不用为了「有个界面」去打包原生应用。

/// Web 资源目录的查找顺序（第一个存在且是目录的胜出）。
pub const SEARCH_PATHS: &[&str] = &["web", "../share/meshlink/web"];
```

`resolve_root(explicit, exe_dir, data_dir)`：
1. `explicit` 给了 → 用它（不存在 → 报错）。
2. `<exe_dir>/web` → `<exe_dir>/../share/meshlink/web` → `<data_dir>/web`。
3. 都没有 → `Err(Error::Other("找不到 Web 资源目录：用 --web-root 指一个（里面要有 index.html）"))`。

`serve(app, token, opts)`：`api::web::serve_web(WebOptions { addr, token, root }, app.clone())`。

- [ ] **Step 4: 实现 `run.rs` 与 `main.rs` 的接线**

`RunOptions` 加三个字段；`run_daemon` 里在本地 API 起来之后：

```rust
    // Web 控制台（可选）。
    if web {
        let root = crate::web::resolve_root(web_root.as_deref(), &exe_dir, &dir)?;
        let opts = api::web::WebOptions { addr: web_addr, token: installed.token.clone(), root };
        let handler: Arc<dyn api::ApiHandler> = app.clone();
        tokio::spawn(async move {
            if let Err(err) = api::web::serve_web(opts, handler).await {
                tracing::error!("Web 控制台起不来：{err}");
            }
        });
        println!("  Web 控制台  http://{web_addr}（令牌用 `meshlink web url` 取）");
    }
```

`main.rs` 的 `Run` 子命令加：

```rust
        /// 顺带起 Web 控制台（浏览器打开就能用）。
        #[arg(long)]
        web: bool,
        /// Web 控制台的监听地址（默认 127.0.0.1:47831）。
        #[arg(long, value_name = "地址", default_value = "127.0.0.1:47831")]
        web_addr: SocketAddr,
        /// Web 资源目录（默认按约定位置找）。
        #[arg(long, value_name = "目录")]
        web_root: Option<PathBuf>,
```

- [ ] **Step 5: 跑测试确认通过**

Run: `cargo test -p meshlink-daemon web::` 与 `cargo test --workspace`
Expected: PASS

- [ ] **Step 6: 跑质量门**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 零告警、全绿

- [ ] **Step 7: 提交**

```bash
git add crates/meshlink-daemon/src/web.rs crates/meshlink-daemon/src/run.rs crates/meshlink-daemon/src/main.rs
git commit -m "feat(daemon): 守护进程内置 Web 控制台"
```

---

### Task 9: Web 控制台前端（apps/web）

**Files:**
- Create: `apps/web/package.json`、`apps/web/vite.config.ts`、`apps/web/vitest.config.ts`、`apps/web/tsconfig.json`、`apps/web/index.html`
- Create: `apps/web/src/main.ts`、`apps/web/src/bridge.ts`、`apps/web/src/styles/global.css`
- Create: `apps/web/src/__tests__/bridge.spec.ts`
- Modify: `pnpm-workspace.yaml`（若需要列 `apps/web`）
- Modify: 根 `package.json`（若需要加脚本）

**Interfaces:**
- Consumes: `@meshlink/ui` 的 `Bridge` 接口与类型（`Status`、`Device`、`Account`…）、`packages/ui/src/api/types.ts` 的 `ApiRequest` / `ApiResponse` / `ApiEvent`
- Produces: `createWebBridge(options?: { baseUrl?: string; token?: string }) => Bridge`

- [ ] **Step 1: 写失败的测试**（`apps/web/src/__tests__/bridge.spec.ts`）

```ts
import { describe, expect, it, vi } from 'vitest'
import { createWebBridge } from '../bridge'

describe('Web 桥接', () => {
  it('查询状态走 POST /api', async () => {
    const fetchMock = vi.fn(async () => new Response(
      JSON.stringify({ type: 'ok', result: { joined: true } }),
      { status: 200, headers: { 'content-type': 'application/json' } },
    ))
    vi.stubGlobal('fetch', fetchMock)
    const bridge = createWebBridge({ baseUrl: 'http://127.0.0.1:47831', token: 't' })
    await bridge.getStatus()
    expect(fetchMock).toHaveBeenCalled()
    const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit]
    expect(url).toBe('http://127.0.0.1:47831/api')
    expect(init.method).toBe('POST')
    expect((init.headers as Record<string, string>)['X-Meshlink-Token']).toBe('t')
    expect(JSON.parse(init.body as string)).toEqual({ method: 'status' })
  })

  it('令牌错时抛错', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response('{}', { status: 401 })))
    const bridge = createWebBridge({ baseUrl: 'http://127.0.0.1:47831', token: 'bad' })
    await expect(bridge.getStatus()).rejects.toBeTruthy()
  })
})
```

- [ ] **Step 2: 跑测试确认失败**

Run: `pnpm --filter @meshlink/web test`
Expected: FAIL（包还不存在）

- [ ] **Step 3: 建包**

`apps/web/package.json`（照 `apps/desktop/package.json` 改）：

```json
{
  "name": "@meshlink/web",
  "private": true,
  "type": "module",
  "version": "0.1.0",
  "scripts": {
    "typecheck": "vue-tsc --noEmit",
    "build": "vue-tsc --noEmit && vite build",
    "test": "vitest run",
    "test:watch": "vitest"
  },
  "dependencies": {
    "@meshlink/ui": "workspace:*",
    "naive-ui": "^2.41.0",
    "pinia": "^3.0.0",
    "vue": "^3.5.0",
    "vue-router": "^4.5.0"
  },
  "devDependencies": { "…与 apps/desktop 相同…" }
}
```

`vite.config.ts` / `vitest.config.ts`：照 `apps/desktop` 抄，alias 指向
`../../packages/ui/src/index.ts`，`build.outDir: 'dist'`，
`server.port: 47832`（dev 用，避免和守护进程的 47832 撞；实际 dev 端口选 1421 也行，
但**不能**是 1420 —— 那是 Tauri 的 devUrl）。

`index.html`：照 `apps/desktop/index.html`，去掉 favicon 引用（web 端没有）。

- [ ] **Step 4: 实现 `bridge.ts`**

```ts
export function createWebBridge(options: { baseUrl?: string; token?: string } = {}): Bridge {
  const baseUrl = options.baseUrl ?? 'http://127.0.0.1:47831'
  let token = options.token ?? readTokenFromUrl()
  // 调用：POST /api
  // 事件：EventSource(`${baseUrl}/api/events?token=…`)
}
```

要点：
- 令牌来源优先级：显式参数 → `sessionStorage['meshlink.web.token']` → URL 的 `?token=`（取完写进 sessionStorage 并把地址栏里的令牌用 `history.replaceState` 去掉）。
- 所有请求带 `X-Meshlink-Token` 头；401 → 抛 `BridgeError`（`kind: 'daemon_down'`，
  消息「令牌不对或已过期，重新用 `meshlink web url` 取一次」）。
- `onDevices` / `onStatus` 用 `EventSource`；`EventSource` 不能设自定义头 →
  令牌放查询参数。断线自动重连（`EventSource` 自带），组件卸载时 `close()`。
- `capabilities`：`{ portForwarding: true, diagnostics: true, supportBundle: true }`
  （Web 端连的是真守护进程，这些能力都有）。

- [ ] **Step 5: 实现 `main.ts` 与样式**

```ts
import { createApp } from '@meshlink/ui'
import { createWebBridge } from './bridge'
import './styles/global.css'

createApp(createWebBridge()).mount('#app')
```

`styles/global.css`：照 `apps/desktop/src/styles/global.css`（Web 端没有窗口，
去掉 `min-width: 900px` 那段也行）。

- [ ] **Step 6: 跑测试与类型检查**

Run: `pnpm --filter @meshlink/web test` 与 `pnpm --filter @meshlink/web typecheck`
Expected: PASS / 无错误

- [ ] **Step 7: 跑全量前端门禁**

Run: `pnpm -r test` 与 `pnpm --filter @meshlink/ui typecheck`
Expected: 全绿

- [ ] **Step 8: 提交**

```bash
git add apps/web pnpm-workspace.yaml package.json
git commit -m "feat(ui): Web 控制台前端（apps/web）"
```

---

### Task 10: 打包脚本改造（账号流程 + Web 资源）

**Files:**
- Modify: `packaging/linux/install.sh`
- Modify: `packaging/macos/install.sh`
- Modify: `packaging/README.md`

**Interfaces:**
- Consumes: Task 6 的 `meshlink login/register`、Task 9 的 `apps/web/dist`
- Produces: 两个安装脚本支持 `--username/--password/--register`、`--web`、`--web-dir`

- [ ] **Step 1: 改 Linux 脚本**

- 删掉 `--room` 相关（`ROOM` 变量、`--room` 参数、`join_via_dropin`、`join_via_cli` 里的 `--room`）。
- 加 `--username` / `--password` / `--register`（不给就交互问用户名与口令；
  `--no-prompt` 且没给 → 跳过入网并提示 `sudo meshlink --data-dir … login --username …`）。
- 入网改成 `meshlink --data-dir <data> login --username <u> --password <p> [--register]`。
- 加 `--web`（默认开）与 `--web-dir <目录>`（默认找 `apps/web/dist`）：
  装到 `/usr/share/meshlink/web`。
- 单元的 `ExecStart` 追加 `--web`（装了 Web 资源才加）。

- [ ] **Step 2: 改 macOS 脚本**

同构改动（plist 的 `ProgramArguments` 追加 `--web`；Web 资源装到
`/usr/local/share/meshlink/web`）。

- [ ] **Step 3: shell 语法检查**

Run: `bash -n packaging/linux/install.sh && bash -n packaging/macos/install.sh`
Expected: 无输出（语法正确）

- [ ] **Step 4: 更新 `packaging/README.md`**

把「装（管理员一条命令）」里的 `--room` 例子换成账号流程，
并加一节「Web 控制台」说明怎么装、怎么打开。

- [ ] **Step 5: 提交**

```bash
git add packaging/linux/install.sh packaging/macos/install.sh packaging/README.md
git commit -m "fix(packaging): 安装脚本改账号流程并支持安装 Web 控制台"
```

---

## Part 三：桌面端、CI 与文档

### Task 11: 桌面端在 Linux/macOS 唤醒守护进程

**Files:**
- Modify: `apps/desktop/src-tauri/src/daemon.rs`
- Test: 同文件内的 `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: Task 2/3 的服务名与标签（Windows `meshlinkd`、Linux `meshlinkd.service`、macOS `cn.meshlink.daemon`）
- Produces:
  - `daemon::service_exists() -> bool`（unix 分支实现）
  - `daemon::start_service() -> Result<(), BridgeError>`（unix 分支实现）
  - 纯函数 `daemon::unix_service_args(kind: &str) -> Vec<String>`（便于单测）

- [ ] **Step 1: 写失败的测试**

```rust
#[test]
fn linux_服务参数是_systemctl() {
    assert_eq!(
        unix_service_args("linux", "start"),
        vec!["start".to_string(), "meshlinkd".to_string()]
    );
}

#[test]
fn macos_服务参数是_launchctl() {
    assert_eq!(
        unix_service_args("macos", "start"),
        vec!["kickstart".to_string(), "-k".to_string(), "system/cn.meshlink.daemon".to_string()]
    );
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml unix_service_args`
Expected: 编译失败

- [ ] **Step 3: 实现**

`daemon.rs` 里：

```rust
/// unix 上的服务名 / 标签。
#[cfg(target_os = "linux")]
pub const SERVICE_NAME: &str = "meshlinkd";
#[cfg(target_os = "macos")]
pub const SERVICE_NAME: &str = "cn.meshlink.daemon";
```

现有 `SERVICE_NAME` 是无条件的 `"meshlinkd"` —— 改成按平台 `cfg`（Windows 保持不变）。

```rust
/// unix 上跑服务管理命令的参数（纯函数，便于单测）。
pub fn unix_service_args(platform: &str, action: &str) -> Vec<String> {
    match platform {
        "linux" => vec![action.to_string(), "meshlinkd".to_string()],
        _ => vec!["kickstart".to_string(), "-k".to_string(), "system/cn.meshlink.daemon".to_string()],
    }
}
```

`service_exists()`：
- Linux：`systemctl is-enabled meshlinkd` → 退出码 0 = 存在。
- macOS：`launchctl print system/cn.meshlink.daemon` → 退出码 0 = 存在。

`start_service()`：
- Linux：`systemctl start meshlinkd`。
- macOS：`launchctl kickstart -k system/cn.meshlink.daemon`。

`decide()` 的文案改通用：「没找到守护进程服务（Linux: systemctl status meshlinkd；macOS: launchctl print system/cn.meshlink.daemon）；请先装一次服务」。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml`
Expected: PASS

- [ ] **Step 5: 跑该工程的质量门**

Run: `cargo fmt --manifest-path apps/desktop/src-tauri/Cargo.toml --all -- --check`、
`cargo clippy --manifest-path apps/desktop/src-tauri/Cargo.toml --all-targets -- -D warnings`
Expected: 零告警

- [ ] **Step 6: 提交**

```bash
git add apps/desktop/src-tauri/src/daemon.rs
git commit -m "feat(desktop): 桌面端在 Linux/macOS 上能唤醒守护进程"
```

---

### Task 12: 守护进程接上 Linux/macOS 的防火墙放行

**Files:**
- Modify: `crates/meshlink-daemon/src/run.rs`（`setup_firewall`）

**Interfaces:**
- Consumes: `meshlink_core::firewall::{ensure_inbound_udp, inbound_allowed, supported, platform_note, manual_hint}`（core 里**已经**有 Linux/macOS 实现）
- Produces: 三平台一致：`FirewallInfo` 反映真实放行状态

- [ ] **Step 1: 改 `setup_firewall`**

把 `#[cfg(target_os = "windows")]` 与 `#[cfg(not(target_os = "windows"))]` 两个分支
**合并成一个**（core 的 `firewall` 模块已经按平台分好了）：

```rust
async fn setup_firewall(app: Arc<App>, mode: FirewallMode, elevated: bool) {
    let error = meshlink_core::firewall::ensure_inbound_udp(mode, elevated).err();
    let allowed = meshlink_core::firewall::inbound_allowed();
    let supported = meshlink_core::firewall::supported();
    let configured = supported && mode != FirewallMode::Off && error.is_none();
    let note = if supported {
        meshlink_core::firewall::platform_note()
    } else {
        Some(meshlink_core::firewall::manual_hint())
    };
    app.set_firewall_status(FirewallInfo {
        mode: mode.as_str().to_string(),
        configured,
        allowed,
        error,
        note,
    });
    // …日志与原来一致…
}
```

- [ ] **Step 2: 跑质量门**

Run: `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
Expected: 零告警、全绿

- [ ] **Step 3: 提交**

```bash
git add crates/meshlink-daemon/src/run.rs
git commit -m "fix(daemon): 守护进程接上 Linux/macOS 的入站放行"
```

---

### Task 13: CI 门禁与新 job

**Files:**
- Modify: `.github/workflows/ci.yml`

**Interfaces:**
- Consumes: Task 9 的 `apps/web`、Task 11 的桌面端
- Produces: macOS 硬门禁；`desktop-linux` / `desktop-macos` / `web` 三个 job

- [ ] **Step 1: macOS 转硬门禁**

删掉 `test-macos` job 的 `continue-on-error: true`，并把注释里「先不拦人」的说法改成
「现在是硬门禁：macOS 的代码路径必须能编译」。

- [ ] **Step 2: 加 `web` job**

```yaml
  web:
    runs-on: ubuntu-latest
    defaults:
      run:
        working-directory: apps/web
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-node@v4
        with:
          node-version: 24
      - uses: pnpm/action-setup@v4
        with:
          version: 12
      - run: pnpm install
      - run: pnpm --filter @meshlink/web typecheck
      - run: pnpm --filter @meshlink/web test
      - run: pnpm --filter @meshlink/web build
```

- [ ] **Step 3: 加 `desktop-linux` / `desktop-macos` job**

Linux 需要 webkit2gtk 等系统依赖：

```yaml
      - name: 装系统依赖
        run: |
          sudo apt-get update
          sudo apt-get install -y libwebkit2gtk-4.1-dev libssl-dev librsvg2-dev patchelf libayatana-appindicator3-dev
```

macOS 需要 `cargo build` 的 target 与前端产物；两条 job 都要：
`pnpm install` → 仓库根 `cargo build --release -p meshlink-daemon` →
`pnpm build`（触发 prebuild，校验资源准备）→ `apps/desktop/src-tauri` 的
`cargo test` / `cargo clippy` / `cargo fmt --check`。

- [ ] **Step 4: 本地校验 YAML**

Run: `node -e "const fs=require('fs');const s=fs.readFileSync('.github/workflows/ci.yml','utf8');console.log(s.split('\n').length)"`（或用 python 的 yaml 解析）
Expected: 能解析（`python -c "import yaml,sys;yaml.safe_load(open('.github/workflows/ci.yml'))"` 不报错）

- [ ] **Step 5: 提交**

```bash
git add .github/workflows/ci.yml
git commit -m "chore(ci): macOS 转硬门禁并加桌面端与 Web 的构建 job"
```

---

### Task 14: 文档

**Files:**
- Modify: `README.md`（平台支持矩阵、新命令、Web 控制台）
- Modify: `docs/deploy.md`（Linux/macOS/Web 的安装与运行说明）
- Modify: `docs/HANDOFF.md`（现状、已知限制、下一步）

**Interfaces:**
- Consumes: 本计划全部任务的最终行为
- Produces: 文档与实现一致

- [ ] **Step 1: README**

- 「仓库状态」表里补：Linux 桌面端（deb/appimage）、macOS 桌面端（dmg/app）、
  Web 控制台、三平台服务托管。
- 「命令行速查」里加 `meshlink service …`、`meshlink web url`。
- 「还没做」表格里把「Linux/macOS 入站防火墙」那条删掉（Task 12 已接上），
  补上「macOS 免 root」「Web 控制台的公网暴露」。

- [ ] **Step 2: `docs/deploy.md`**

补三节：
- Linux 桌面端：系统依赖（webkit2gtk）、`pnpm tauri build` 的产物、安装。
- macOS 桌面端：`pnpm tauri build --target universal-apple-darwin`、Gatekeeper 提示。
- Web 控制台：`meshlinkd run --web`、`meshlink web url`、令牌与安全说明。

- [ ] **Step 3: `docs/HANDOFF.md`**

- §1 更新现状（服务托管三平台、Web 控制台、桌面端三平台）。
- §2 未完成项：macOS 免 root、Web 控制台的多用户鉴权、Linux 桌面包的签名。
- §4 加一节「跨平台服务化（2026-11-27）」，记下踩到的坑：
  systemd 的 `StateDirectory` 只认 `/var/lib/<名字>`；launchd 不建日志目录；
  `service restart` 会把守护进程自己带走。

- [ ] **Step 4: 提交**

```bash
git add README.md docs/deploy.md docs/HANDOFF.md
git commit -m "docs: 补 Linux/macOS 桌面端、Web 控制台与服务化的说明"
```

---

## 收尾验证（全部任务完成后）

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] `cargo fmt --manifest-path apps/desktop/src-tauri/Cargo.toml --all -- --check`
- [ ] `cargo clippy --manifest-path apps/desktop/src-tauri/Cargo.toml --all-targets -- -D warnings`
- [ ] `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml`
- [ ] `pnpm -r test`
- [ ] `pnpm --filter @meshlink/ui typecheck` 与 `pnpm --filter @meshlink/web typecheck`
- [ ] Linux 交叉类型检查（本机是 Windows）：
  `CC_x86_64_unknown_linux_gnu="zig cc -target x86_64-linux-gnu" cargo check --target x86_64-unknown-linux-gnu --workspace`
- [ ] 本机冒烟：`powershell -ExecutionPolicy Bypass -File scripts/smoke-test.ps1`
