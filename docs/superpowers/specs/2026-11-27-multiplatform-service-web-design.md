# 多平台服务化 + Web 控制台 + Linux/macOS 桌面端：设计

日期：2026-11-27
状态：待批准

## 1. 目标与非目标

### 目标

1. **守护进程在 Linux / macOS 上能真正「装成服务」**：与 Windows 的
   `meshlinkd service install/start/stop/status` 等价，三平台同一套命令、同一套语义。
2. **CLI 端能管服务**：各平台的 `meshlink` 命令行支持
   `meshlink service install|uninstall|start|stop|restart|status`。
3. **能用 Web 操作**：守护进程内置 Web 控制台（浏览器打开就能用），
   无桌面机器（NAS / 最小化 Linux）也有完整界面。
4. **Linux / macOS 桌面端可用**：Tauri 桌面端在这两个平台能构建、能唤醒守护进程。
5. **不影响现有功能与平台兼容性**：Windows 现有路径行为不变；
   改动都有单测；CI 门禁不放松。

### 非目标

- 不做账号体系、协议、链路层的任何改动。
- 不做 macOS 免 root（需要付费开发者账号 + NetworkExtension + 苹果审核）。
- 不做 iOS；不做 Windows 服务之外的 Windows 提权方案。
- 不做公网暴露的 Web 控制台（只监听回环）。

## 2. 现状评估

| 能力 | Windows | Linux | macOS | 备注 |
| --- | --- | --- | --- | --- |
| TUN 虚拟网卡 | WinTun | `/dev/net/tun` | utun | core 已实现 |
| 路由增删 | `route.exe` | `ip route` | `route -n` | core 已实现 |
| 入站防火墙放行 | Defender（按程序） | ufw/firewalld/iptables | ALF `socketfilterfw` | **core 已实现，但守护进程没调用**（`run.rs` 的非 Windows 分支仍写「本轮没做」） |
| 服务托管 | SCM（`service/windows.rs`） | ❌ 只有 shell 脚本 | ❌ 只有 shell 脚本 | **主要缺口** |
| 守护进程生命周期唤醒 | `sc start` | ❌ | ❌ | `apps/desktop/src-tauri/src/daemon.rs` 非 Windows 直接报错 |
| 界面 | Tauri 桌面端 | ❌ | ❌ | 界面层 `packages/ui` 本身是平台无关的 |
| Web 操作 | ❌ | ❌ | ❌ | 本地 API 只有 NDJSON over TCP |
| 打包脚本 | NSIS（`apps/desktop`） | `packaging/linux/install.sh`（**过期**） | `packaging/macos/install.sh`（**过期**） | 脚本还在用已删除的 `meshlink join --room` 流程 |

**结论**：协议层、链路层、TUN、路由、防火墙这些「难而脏」的部分已经跨平台了。
真正缺的是三件事——**服务托管**、**守护进程生命周期唤醒**、**一个跨平台的界面载体**。
本设计就补这三件，外加把过期的打包脚本和文档修好。

## 3. 方案选择

| 方案 | 内容 | 取舍 |
| --- | --- | --- |
| A（**采纳**） | Web 控制台 + 原生桌面端补齐 + 服务托管三平台统一 | 覆盖面最全；工作量最大 |
| B | 只做 Web 控制台 | 最省事，但没有原生窗口/托盘，Linux 桌面包还是空缺 |
| C | 只补原生桌面端 | 桌面体验一致，但无桌面机器没有界面，Linux 打包依赖 webkit2gtk 且要逐平台签名 |

采纳 **A**：Web 控制台是「一套代码三平台通用」的底座（NAS 也能用），
原生桌面端在其之上补齐「双击图标就能用」的体验。两者共用 `packages/ui`，
不新增第二套界面。

## 4. 设计

### 4.1 服务托管（Rust，三平台统一）

**模块结构**（沿用仓库已有的「平台代码单独成文件」约定，见 `service.rs` 头注释）：

```text
crates/meshlink-daemon/src/
  service.rs          跨平台门面：命令名、状态枚举、纯函数、错误语义
  service/windows.rs  现有实现（不动语义）
  service/linux.rs    systemd（新增）
  service/macos.rs    LaunchDaemon（新增）
  service/other.rs    其它 unix 的桩（保留）
```

**门面 API**（三平台同签名）：

```rust
pub enum ServiceState { NotInstalled, Stopped, Running, Unknown }
pub fn install(exe_path: Option<&Path>, forward_lan_listen: bool, copy: bool) -> Result<()>
pub fn uninstall() -> Result<()>
pub fn start() -> Result<()> / stop() / restart()
pub fn status() -> Result<ServiceState>
```

**语义对齐 Windows**：

| 动作 | Windows | Linux（systemd） | macOS（launchd） |
| --- | --- | --- | --- |
| install | 注册 SCM 服务并启动（幂等：停→删→建→启） | 写单元→`daemon-reload`→`enable --now`→`restart`（幂等：先停用） | 写 plist→`bootout`→`bootstrap system`→`enable`→`kickstart -k` |
| uninstall | 停 + 删 | `disable --now` + 删单元 + `daemon-reload` | `bootout` + `disable` + 删 plist |
| start / stop | SCM | `systemctl start/stop` | `launchctl kickstart -k` / `bootout` |
| status | SCM 状态 | `systemctl is-active` + 单元是否存在 | `launchctl print` 解析 `state =` |

**二进制落位**：`install` 默认把当前可执行文件复制到平台约定目录
（Linux `/usr/bin/meshlinkd`、macOS `/usr/local/bin/meshlinkd`），
单元/plist 指向那个路径；`--no-copy` 则直接指向当前 exe（开发模式用）。
复制需要 root —— 没有特权就明确报错「要 root，请用 sudo」。

**单元/plist 模板单一来源**：`include_str!` 引用 `packaging/linux/meshlinkd.service`
与 `packaging/macos/cn.meshlink.daemon.plist`，Rust 与打包脚本改同一份，不会漂移。

**可测性（关键）**：按 `firewall/linux.rs` 的既有做法，**命令拼装、单元/plist 渲染、
状态解析都是纯函数，在所有平台都编译**，只有「真的执行命令」的部分用
`#[cfg(target_os = ...)]` 门禁。这样 Windows CI 上就能跑这些单测，
macOS/Linux 的代码路径**在本地就有测试覆盖**（不用等 macOS runner）。

### 4.2 CLI 管服务（转发给守护进程）

特权全在守护进程里（仓库既有原则），所以 CLI 不直接调 systemd/launchd，
而是**经本地 API 转发**：

- `meshlink-core`：`api::Request` 新增 `Service { action: ServiceAction }`
  （`Install{forward_lan_listen, copy}` / `Uninstall` / `Start` / `Stop` / `Restart` / `Status`），
  返回 `{"state":"running","supported":true,"message":"…"}`。
- `meshlink-daemon`：`App::call` 处理该请求 → 调 `service::*`。
  守护进程自己被 restart 时会当场退出（与 Windows 同理），文档写明。
- `meshlink-cli`：新增 `service` 子命令，六个动作 + `--json`。

### 4.3 Web 控制台

**服务端**（`crates/meshlink-core/src/api/web.rs` + `crates/meshlink-daemon/src/web.rs`）：

- `meshlinkd web --addr 127.0.0.1:47831 --web-root <目录>`：单独起一个只做 Web 的进程；
  `meshlinkd run --web` 则与守护进程同进程同起（**推荐**：省一个进程）。
- HTTP 端点（axum）：

  | 端点 | 作用 |
  | --- | --- |
  | `GET /` `GET /assets/*` | 静态资源（`tower-http` 的 ServeDir + index.html） |
  | `POST /api` | body = `api::Request` → 返回 `api::Response`（与 NDJSON 同结构） |
  | `GET /api/events` | SSE，推 `{"type":"event","result":{…}}`（devices / status） |
  | `GET /api/health` | 存活探针 |

- **鉴权**：复用本地 API 的同一枚令牌。中间件接受 `X-Meshlink-Token` 头
  **或** `?token=` 查询参数（浏览器的 `EventSource` 不能设自定义头，只能走查询参数）。
  令牌 = 本机控制权，文档明确「别在共享机器上开着 Web」。
- **静态资源来源**：`--web-root`；不给则按
  `<exe_dir>/web` → `<exe_dir>/../share/meshlink/web` → `/usr/share/meshlink/web`
  → `<数据目录>/web` 依次找；都找不到就报错说清楚怎么装。
- **只监听回环**：默认 `127.0.0.1`；要改必须显式 `--addr`，且日志里明写「这等于把控制权开到网络上」。

**前端**（新增 `apps/web`，与 desktop 同级）：

- Vite + Vue 3 + naive-ui + Pinia + vue-router，界面全部来自 `@meshlink/ui`；
  `apps/web/src/bridge.ts` 实现 `Bridge` 接口（HTTP + SSE），`main.ts` 注入。
- 令牌获取：首次访问 `/?token=…` → 存 `sessionStorage` → 后续请求带
  `X-Meshlink-Token` 头；令牌过期/错误 → 回登录页。
- `packages/ui` **不需要任何改动**（它不认识平台，只认 `Bridge`）。

### 4.4 Linux / macOS 桌面端

- `apps/desktop/src-tauri/src/daemon.rs`：
  - `service_exists()` / `start_service()` 增加 unix 分支：
    Linux `systemctl is-enabled/is-active`、`systemctl start`；
    macOS `launchctl print system/cn.meshlink.daemon`、`launchctl kickstart -k`。
  - `daemon_exe()` 在 unix 上取资源目录里的 `meshlinkd`（无 `.exe`）。
  - 报错文案跨平台化（现在写死「请重新安装一次 meshlink」）。
- 打包配置已有 `tauri.linux.conf.json`（deb/appimage）、`tauri.macos.conf.json`（dmg/app）；
  补 `bundle.linux.deb` 依赖声明与 macOS 通用二进制说明。
- Linux 构建依赖：`libwebkit2gtk-4.1-dev` 等（文档 + CI）。
- 顺带修守护进程的非 Windows 防火墙分支：`run.rs` 里接上 core 已有的
  `firewall::ensure_inbound_udp`（Linux/macOS），别再报「本轮没做」。

### 4.5 打包脚本（修过期流程）

`packaging/linux/install.sh`、`packaging/macos/install.sh`：

- 去掉 `--room`，改成账号流程：`--username/--password`（不给就交互问），
  调 `meshlink login --username …`（CLI 的 login 是账号登录）。
- 增加 `--web`：把 Web 控制台资源装到 `/usr/share/meshlink/web`（默认开）。
- 单元/plist 仍由脚本写（与 Rust 的 `service install` 是两条等价的路：
  脚本 = 完整安装；`service install` = 服务管理）。

### 4.6 CI 与验证

- macOS 的 Rust job **去掉 `continue-on-error`** → 硬门禁。
- 新增 `desktop-linux` / `desktop-macos` job：装系统依赖 → `pnpm build` →
  `apps/desktop/src-tauri` 的 `cargo test/clippy/fmt`（+ 可选 `tauri build`）。
- 新增 `web` job：`apps/web` 的 typecheck + vitest + build。
- 本地（本机是 Windows）：`cargo fmt/clippy/test --workspace`、
  `pnpm -r test`、`pnpm --filter @meshlink/ui typecheck`、
  `zig cc` 交叉 `cargo check --target x86_64-unknown-linux-gnu`（验证 Linux 分支能编译）。

## 4.7 评审后的调整（2026-11-27 最终评审）

评审（独立子代理）发现两个必须修的问题，本规格据此调整：

1. **`forward_lan_listen` 不走本地 API**（原 §4.2 的 `meshlink service install
   [--forward-lan-listen]` 收回）。
   **理由**：`run.rs` 里明写着「这是**运维级别的决定**（启动参数），
   故意**不在本地 API 里** —— 否则拿到本地 API 令牌的程序也能自己开」。
   而 `packaging/` 的安装脚本会把令牌设成 `meshlink` **组可读** ——
   组内成员就能让守护进程（root）把服务重装成「允许对外监听」。
   **改成**：API 的 `Install` **保留现有服务里的这个设置**；
   要改只能在机器上直接跑 `meshlinkd service install --forward-lan-listen`（要 root）。
2. **「守护进程给自己装服务」不能一路同步做完**：停服务会把守护进程自己带走
   （systemd 的 `KillMode=control-group` / launchd 的 `bootout` 都会带走同组进程），
   后半段执行不到，服务被留在 stopped。
   **改成**：这段交给**脱离本进程**的 job（Linux `systemd-run`、macOS `launchctl submit`），
   守护进程自己判断「我是不是那个服务」（`INVOCATION_ID` / `XPC_SERVICE_NAME`）。

另外补了几条规格没写、但评审认为必须有的：
`--web-addr` 指到非回环要**明写告警**（§4.3 本来就有这条，实现漏了）；
没有 systemd / launchd 的机器上 `install` 要**在写入之前**说清缺什么；
Web 前端的令牌**URL 优先于 sessionStorage**（否则「重新取一次地址」的自救提示失效）。

## 5. 已知限制（写进文档，不假装没有）

1. **Web 控制台只在回环可用**；令牌走 URL 查询参数（`EventSource` 限制），本机浏览器历史里会留痕。
2. **macOS 装服务仍要管理员密码**（`osascript` 弹窗）；免 root 需要付费开发者账号，本轮不做。
3. **Linux/macOS 的防火墙放行要 root**：由特权守护进程执行；桌面端自己不提权。
4. **macOS 的 utun 名字由系统分配**，路由命令与 Linux 不同（`route -n` vs `ip route`）。
5. **Linux 桌面包未签名**，AppImage 需要给 `AppImage` 执行位；deb 需要 webkit2gtk。
6. **macOS 未做签名与公证** → 首次打开会被 Gatekeeper 拦（打包脚本已去 quarantine）。
7. **`service restart` 会把守护进程自己重启掉**，调用方会看到连接断开（与 Windows 同理）。
8. **CI 的 macOS 硬门禁**一旦开启，macOS 专属编译错误会拦人（这正是目的）。

## 6. 验证口径

| 项 | 口径 |
| --- | --- |
| Rust 质量门 | `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿 |
| Tauri 后端 | `apps/desktop/src-tauri` 的 fmt/clippy/test 全绿 |
| 前端 | `pnpm -r test`（vitest）、`pnpm --filter @meshlink/ui typecheck`、`apps/web` 的 typecheck |
| Linux 分支 | `cargo check --target x86_64-unknown-linux-gnu`（zig cc 提供 C 编译器）通过 |
| 单元级覆盖 | systemd 单元渲染、launchd plist 渲染、状态解析、命令拼装 —— 在 Windows 上就有单测 |
| 端到端 | 本机 `--no-tun` 双守护进程冒烟（`scripts/smoke-test.ps1`）不受影响 |
