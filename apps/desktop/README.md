# meshlink 桌面客户端

跨平台桌面端（Tauri v2 + Vue 3 + TypeScript）。装在设备上，把设备接进同一张网。

## 它是什么

**桌面端只是「界面 + 壳」**：不跑协议栈，不碰网卡，**永远不提权**。

真正干活的是**守护进程 `meshlinkd`**（`crates/meshlink-daemon`）：
虚拟网卡（TUN）、路由表、防火墙放行、链路层、虚拟 IP —— **全在守护进程里**。

两者的关系：

```text
┌────────────────────────────┐        ┌──────────────────────────────┐
│ meshlink 桌面端（本目录）   │  NDJSON │ meshlinkd 守护进程（提权运行） │
│  · Vue 界面（@meshlink/ui） │ ─────▶ │  · TUN 设备 / 路由表 / 防火墙  │
│  · Tauri 命令与事件转发      │  本机   │  · 打洞 / 直连 / 中继          │
│  · 托盘常驻                 │ ◀───── │  · 虚拟 IP 分配                │
└────────────────────────────┘        └──────────────────────────────┘
      不提权（WebView 不当管理员）              特权都在这边
```

通信方式：本机 TCP `127.0.0.1:47832` 上的 NDJSON API，握手要令牌
（令牌文件在守护进程的数据目录里，见下文「数据目录」）。

## 目录

```text
apps/desktop/
├── index.html               前端入口
├── vite.config.ts           前端构建配置
├── vitest.config.ts         前端单测配置
├── src/                     前端源码（Tauri 桥接 + 入口）
│   ├── bridge.ts            Bridge 的 Tauri 实现（invoke / listen）
│   └── main.ts
├── scripts/
│   └── prepare-resources.mjs  把打包要用的二进制复制进 src-tauri/resources
└── src-tauri/               Tauri 后端（独立 crate，不在根 Cargo workspace 里）
    ├── Cargo.toml
    ├── tauri.conf.json      应用配置（窗口、图标、打包）
    ├── resources/           打包资源（meshlinkd.exe / wintun.dll，gitignore）
    ├── windows/hooks.nsh    NSIS 安装/卸载钩子（建开机自启计划任务）
    ├── src/
    │   ├── lib.rs           入口：托盘、连守护进程、注册命令
    │   ├── commands.rs      Tauri 命令（前端 invoke 的唯一入口）
    │   ├── daemon.rs        守护进程生命周期（探测 / 叫醒 / 等待就绪）
    │   ├── state.rs         与守护进程的连接、事件泵、令牌读取
    │   ├── error.rs         跨进程错误载荷 { kind, message }
    │   └── tray.rs          托盘菜单
    └── tests/smoke.rs       对着真跑着的守护进程的契约冒烟
```

界面层（页面、路由、store、桥接接口）在 **`packages/ui`**（`@meshlink/ui`），
桌面端与安卓端共用；平台差异全收敛在 `Bridge` 的实现里。

## 跑起来

前置条件：Rust 1.85+、Node 20+、[pnpm](https://pnpm.io/)、以及 Tauri 需要的系统依赖
（Windows 需装 [WebView2](https://learn.microsoft.com/microsoft-edge/webview2/) 与 MSVC 工具链；
Linux 需装 `webkit2gtk-4.1`、`libxdo` 等 `tauri` 依赖）。

```bash
cd apps/desktop
pnpm install
pnpm dev          # 只跑前端（Vite 在 1420 端口）
pnpm tauri dev    # 桌面端（前端 + Tauri）
pnpm tauri build  # 打包安装包（NSIS）
```

> 前端依赖由**仓库根**的 pnpm workspace 统一管理（`pnpm-workspace.yaml` + 根 `pnpm-lock.yaml`）。
> 在 `apps/desktop` 下跑 `pnpm install` 装的是整个 workspace，lockfile 落在仓库根，
> 不在 `apps/desktop` 里。根目录也有转发脚本：`pnpm dev` / `pnpm build` / `pnpm test`。

> ⚠️ **别把 debug 版的桌面端当正式版装**（2026-11-30 真机踩的坑）：
> Tauri 靠 **feature** 判断「还在 `tauri dev` 里没有」——
> 没开 `custom-protocol` 时，它加载的是 **devUrl**
> （`http://localhost:1420`，也就是 Vite 开发服务器），
> 没跑 `pnpm dev` 时窗口里就是一个
> **「Could not connect to localhost: Connection refused」** 的错误页。
> **光 `cargo build --release` 是不够的**（release 也一样会连 1420！）：
> 要 `cargo build --release --features custom-protocol`
> —— 这个 feature 由本目录 `Cargo.toml` 的 `[features]` 转给 `tauri/custom-protocol`，
> 开了才把前端产物（`apps/desktop/dist`）走 `tauri://` 协议发出去。
> `pnpm tauri build` 会自己带上这个 feature。
>
> 要在这台机器上「手工装一份」的话：
> `pnpm --filter meshlink-desktop build`（出 `apps/desktop/dist`）→
> `cd apps/desktop/src-tauri && cargo build --release --features custom-protocol` →
> 再把 `target/release/meshlink-desktop` 装到 PATH 里。

开发时后端（守护进程）要单独起（仓库根目录）：

```bash
cargo run -p meshlink-daemon -- run --no-tun
```

## 打包（安装包里要有什么）

安装包要带两份**不是源码**的二进制：

| 文件 | 从哪来 | 干什么 |
| --- | --- | --- |
| `meshlinkd.exe` | `cargo build --release -p meshlink-daemon` | 守护进程本体（特权都在它身上） |
| `wintun.dll` | `pwsh scripts/fetch-wintun.ps1` | Windows 的 TUN 网卡驱动 |

它们由 `scripts/prepare-resources.mjs` 复制进 `src-tauri/resources/`
（`tauri.conf.json` 的 `bundle.resources` 会把整个目录装到 `$INSTDIR\resources\`）。

`pnpm build` 会**自动**先跑 `prebuild`（也就是上面那个脚本），
**缺文件时直接失败**并提示先构建守护进程、先下载 WinTun —— 因为：

> 安装包里少了 `meshlinkd.exe` 的话，开机自启的计划任务照样能「创建成功」
> （`schtasks` 不检查目标文件在不在），登录后任务启动失败，
> **开机自启静默失效**，用户看不到任何提示。

完整打包流程：

```bash
cargo build --release -p meshlink-daemon   # 仓库根目录
pwsh scripts/fetch-wintun.ps1              # 仓库根目录
cd apps/desktop && pnpm tauri build        # 打包 NSIS 安装包
```

## 开机自启

* **安装器**（NSIS，`perMachine`，本来就是管理员）建一个**最高权限**的计划任务
  `meshlinkd`（`ONLOGON` 触发，指向 `$INSTDIR\resources\meshlinkd.exe run`）。
  建最高权限任务必须提权，所以这活儿只能由安装器干。
* **桌面端永远不提权**，只负责在需要时 `schtasks /Run` 把任务叫醒 ——
  非提权进程也能运行最高权限的计划任务，而且**不弹 UAC**。
* 安装时如果 `$INSTDIR\resources\meshlinkd.exe` 不在，**不建任务**，
  只把原因写进安装日志（见 `src-tauri/windows/hooks.nsh`）。

## 数据目录

守护进程一般是**提权**跑的，桌面端**不提权**，两边默认不是同一个目录：

| | 提权（守护进程） | 未提权（桌面端 / CLI） |
| --- | --- | --- |
| Windows | `%ProgramData%\meshlink` | `%APPDATA%\meshlink` |
| Linux | `/var/lib/meshlink` | `~/.local/share/meshlink` |
| macOS | `/Library/Application Support/meshlink` | `~/Library/Application Support/meshlink` |

桌面端找令牌时**两个目录都找**（先提权目录），见 `src-tauri/src/state.rs`。

## 前端契约

| 方向 | 名字 | 说明 |
| --- | --- | --- |
| 命令 | `get_status` | 守护进程状态（`Status`） |
| 命令 | `get_devices` | 设备列表（`Device[]`） |
| 命令 | `join` | 加入网络（`server` / `room` / `alias`） |
| 命令 | `leave` | 离开网络 |
| 命令 | `set_alias` | 改本机别名 |
| 命令 | `start_daemon` | 叫醒守护进程（走计划任务，不弹 UAC） |
| 事件 | `meshlink://status` | 状态变化 |
| 事件 | `meshlink://devices` | 设备列表变化 |
| 错误 | `{ kind, message }` | `kind` ∈ `daemon_down` / `needs_admin` / `not_joined` / `api` |

字段名与 `packages/ui/src/api/types.ts` **逐字一致**，改一处必须改另一处
（Rust 侧见 `crates/meshlink-core/src/api/mod.rs`）。

## 测试

```bash
cd apps/desktop
pnpm test                          # 前端单测（vitest）
cd src-tauri && cargo test        # 后端单测
cd src-tauri && cargo clippy --all-targets -- -D warnings
cd src-tauri && cargo fmt --all -- --check
```

`src-tauri/tests/smoke.rs` 是**手工冒烟**：它要对着一个真跑着的守护进程验契约，
所以默认是 `#[ignore]` 的（`cargo test -- --ignored` 才跑）。

仓库根的 `pnpm test` 会把桌面端与 `@meshlink/ui` 两套前端单测一起跑；
CI（`.github/workflows/ci.yml`）里前后端单测都会执行。
