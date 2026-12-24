# Project Overview

- **meshlink** 是 P2P 直连组网项目：每台设备分到一个固定虚拟 IP（网段 `100.66.0.0/16`），设备两两之间一条 QUIC 链路；连接**永远先经服务器中继建起来**（立即可用），后台再打洞，在**不重建连接**的前提下把同一条 QUIC 换成直连。
- 后端是 **Rust workspace**（根：edition 2021、rust-version 1.85、workspace 版本 0.1.1）：`meshlink-core`（协议/链路层/IP 隧道/TUN/路由/DNS/本地 API/自动更新的公共库）、`meshlink-server`（会合 + 中继 + 虚拟 IP 分配 + 账号 API）、`meshlink-daemon`（二进制 `meshlinkd`，特权守护进程）、`meshlink-cli`（二进制 `meshlink`，守护进程的 API 客户端）。会合协议当前是 **v5**（`/R5` `/U5` `/C` `/Y` `/P`，注册带挑战应答的证明 —— **设备凭据不上网**），QUIC 的 ALPN 是 `meshlink/3`。
- 前端是 **Tauri v2 + Vue 3 + TypeScript + Naive UI + Pinia**：桌面端 `apps/desktop`、安卓端 `apps/android`（各为**独立 Cargo 工程**，不进根 workspace），共用界面层 `packages/ui`（`@meshlink/ui`），构建用 pnpm 12 + Vite 8 + Vitest 5。另有 **Web 控制台 `apps/web`**（普通 Vite 应用，不用 Tauri）—— 守护进程内置的浏览器界面，与桌面端共用同一套界面层。
- 关键文档：`docs/architecture.md`（分层与数据流）、`docs/HANDOFF.md`（现状、缺口、踩坑清单 —— **改代码前先读**）、`docs/deploy.md`（部署/打包/真机验收）、`docs/brand.md`（品牌与视觉规范）。

# Build and Test Commands

## Rust 工作区（仓库根：`crates/meshlink-core|server|daemon|cli`）

```bash
cargo build --workspace
cargo test  --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

- 单 crate：`cargo build -p meshlink-daemon`、`cargo run -p meshlink-cli -- status`
- 发布产物：`cargo build --release -p meshlink-daemon`（产出 `target/release/meshlinkd.exe`）
- 真虚拟网卡是 `meshlink-core` 的可选 feature `tun`（才会拉入 `tun-rs`）：`cargo build -p meshlink-core --features tun`；`meshlink-daemon` 依赖 core 时已默认开启它，Windows 上还需要 `wintun.dll`

## 前端（pnpm workspace，根 `package.json`）

```bash
pnpm install                 # pnpm 12；esbuild 的 postinstall 放行在 pnpm-workspace.yaml 的 allowBuilds
pnpm build                   # 构建桌面端前端（= pnpm --filter ./apps/desktop build）
pnpm build:web               # 构建 Web 控制台前端（apps/web/dist，守护进程的 --web-root 用它）
pnpm test                    # 桌面端 + @meshlink/ui + @meshlink/web 的 vitest（等价于 pnpm -r test）
pnpm --filter @meshlink/ui typecheck   # vue-tsc --noEmit
pnpm --filter @meshlink/web typecheck  # 同上（Web 控制台）
pnpm dev                     # 桌面端 vite dev（1420，端口不可漂移：Tauri 的 devUrl 写死了）
pnpm dev:web                 # Web 控制台 vite dev（1421，代理 /api 到 47831）
pnpm tauri dev / pnpm tauri build       # Tauri 开发/打包
```

- 单包：`pnpm --filter @meshlink/ui test`、`pnpm --filter @meshlink/web test`；`@meshlink/ui` 与 `@meshlink/web` 有 `typecheck` 脚本，`apps/desktop` 没有（它的 `build` 里已经带 `vue-tsc --noEmit`）。
- 前端测试文件位置固定为 `src/**/__tests__/**/*.spec.ts`（`packages/ui`、`apps/desktop`、`apps/web` 的 vitest 配置里的 `include`）

## Tauri 后端（独立 crate：`apps/desktop/src-tauri`、`apps/android/src-tauri`）

两个目录都自带 `[workspace]` 与 `Cargo.lock`（edition 2024，不受根 workspace 的 rust-version 约束），要在**各自目录里**跑：

```bash
cd apps/desktop/src-tauri && cargo test && cargo clippy --all-targets -- -D warnings && cargo fmt --all -- --check
cd apps/android/src-tauri && cargo test && cargo clippy --all-targets -- -D warnings && cargo fmt --all -- --check
```

## 打包前置（缺了会直接失败，这是故意的）

```bash
pwsh scripts/fetch-wintun.ps1                  # wintun.dll（放 target/debug 与 target/release）
node apps/desktop/scripts/prepare-resources.mjs # 编译守护进程并复制进 apps/desktop/src-tauri/resources/
```

- 桌面端的 `pnpm build` 会先跑 `prebuild`（= 上面那个脚本），资源缺失时直接失败。
- **守护进程由脚本自己编**（`cargo build --release -p meshlink-daemon`），不用手动先编；
  脚本还会校验二进制不比源码旧，旧了直接拒绝打包。
  （真机踩过：打包带了旧服务端，串流会话报 `unknown variant 'desktop_session_open'`。）

## 质量门与发版（本仓库没有 .github/workflows）

本仓库没有 `.github/workflows`，门禁与产物构建都跑在构建仓库 [`xinggaoya/meshlink-build`](https://github.com/xinggaoya/meshlink-build)（那边只有 workflow，检出本仓库源码后构建）：

```bash
pwsh scripts/ci.ps1                 # 触发构建仓库的 ci.yml 并等结果（需 gh + gh auth login）
pwsh scripts/ci.ps1 -Ref main       # 验某个 ref
pwsh scripts/publish-release.ps1    # 发版：核对版本号 → 打 tag → 让构建仓库出包
```

- `scripts/ci.ps1` 要求**工作区干净**（门禁验的是推上去的代码），本地没提交就先提交。
- 覆盖的平台与 job 清单见 `docs/HANDOFF.md` §5.1·一；安卓 APK 在 CI 里出（`scripts/ci/build-android.sh`），CI 机器没有 NDK，所以本地调试 APK 要自己编。

## 服务托管与 Web 控制台（三平台）

```bash
# 装 / 卸 / 启 / 停 / 重启 / 查（Windows SCM、Linux systemd、macOS LaunchDaemon 语义一致）
meshlinkd service install [--forward-lan-listen] [--no-copy]   # 需要 root / 管理员
meshlinkd service status

# 普通用户也能用：CLI 把请求转发给特权守护进程执行
meshlink service install|uninstall|start|stop|restart
meshlink service status [--json]

# Web 控制台（浏览器界面，默认只监听回环 127.0.0.1:47831）
cargo build --release -p meshlink-daemon
pnpm build:web
./target/release/meshlinkd run --web --web-root apps/web/dist
meshlink web url [--open]        # 打印带令牌的地址
```

- 单元 / plist 模板**只有一份**：`packaging/linux/meshlinkd.service`、`packaging/macos/cn.meshlink.daemon.plist`（Rust 侧 `include_str!` 引它们），改一处两边都跟着变。
- 平台实现的「命令拼装 / 单元渲染 / 输出解析」是**纯函数且在所有平台都编译**，只有「真的执行命令」的部分按平台门禁 —— 这样 Windows CI 上就能测 macOS / Linux 的代码路径（照 `firewall/linux.rs` 的路子）。
- **守护进程给自己装服务时**，「停 + 起」必须交给脱离本进程的 job（Linux `systemd-run`、macOS `launchctl submit`）：`KillMode=control-group` / `bootout` 会把同组进程一起带走。
- **`--forward-lan-listen` 不在本地 API 里**（运维级决定）；经 API 重装服务时保留现有设置，要改只能在机器上直接跑 `meshlinkd service install --forward-lan-listen`（要 root）。

## 冒烟 / 端到端

```powershell
powershell -ExecutionPolicy Bypass -File scripts/smoke-test.ps1   # 日志在 target/smoke-logs
```

- 端口基址默认 `17100`，`$env:MESHLINK_SMOKE_BASE` 可改。
- 真机端到端的完整起法见 `docs/HANDOFF.md` §5.2；远程真机验证脚本在 `scripts/verify-e2e-android.ps1` / `scripts/verify-e2e-cloud.ps1`。

## 服务端（Docker）

```bash
cp scripts/docker.env.example .env     # 填 MESHLINK_PUBLIC_IP
docker compose up -d --build
```

## 安卓端

```powershell
pwsh scripts/build-android.ps1                   # release APK（调试证书签名，arm64 + armv7）
pwsh scripts/build-android.ps1 -Target all        # 四个 ABI（模拟器也能装）
pwsh scripts/build-android.ps1 -Target x86_64     # 只给模拟器
pwsh scripts/build-android.ps1 -Profile debug      # 排障用（大、带符号）
```

## 个人数据检查（防住宅公网 IP 漏进仓库）

```bash
node scripts/check-personal-data.mjs            # 查当前文件
node scripts/check-personal-data.mjs --history  # 连历史一起查
```

- 查什么由**本地**清单 `.personal-data.local.json` 决定（**绝不入库**），也可用环境变量 `MESHLINK_FORBIDDEN="ip1,ip2"`。

## 交叉编译检查（Windows 本机就能编 Linux / macOS 的代码路径）

```bash
rustup target add x86_64-unknown-linux-gnu x86_64-apple-darwin
ZIGCC="$(pwd)/scripts/zig-cc.sh"        # 绝对路径：cc-rs 在依赖目录里调它
CC_x86_64_unknown_linux_gnu="sh $ZIGCC x86_64-linux-gnu" \
AR_x86_64_unknown_linux_gnu="zig ar" \
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="sh $ZIGCC x86_64-linux-gnu" \
  cargo check --target x86_64-unknown-linux-gnu --workspace
# macOS：把上面的三元组换成 x86_64-apple-darwin，zig 目标换成 x86_64-macos-none
```

- `scripts/zig-cc.sh` 只做 cc-rs 与 zig 的口径转换（Rust 三元组 → zig 目标、`-march=x86-64` → `-mcpu=x86_64`）；细节见 `docs/HANDOFF.md` §5.1·一·二。
- **只证明「能编」**，不等于真机验证；systemd / launchd 的运行时行为还得上真机。

# Directory Conventions

```text
crates/                 根 Cargo workspace（resolver 2）
  meshlink-core/        公共库
    link/               链路层：manager / board / punch(/) / probe / sampler / upgrade / control / nat / v6
    mesh/               组网层：IP 隧道（封包/解封/防欺骗/MTU/PMTUD）与 Mesh 泵
    tun/                虚拟网卡抽象（内存网卡 / 真 TUN：WinTun·utun·/dev/net/tun）
    router/             系统路由（虚拟网段路由 + /32 主机路由；cmd / unix / windows）
    firewall/           入站防火墙放行（linux.rs / macos.rs + 顶层 firewall.rs）
    api/                本地 API：类型、编解码、数据目录、配置、账号；web.rs 是 Web 控制台的 HTTP 层
    desktop/            串流远程桌面的公共件（协商 / 帧 / 密钥 / 安全桌面）
    proto.rs quic.rs stun.rs auth.rs tunnel.rs updater.rs dns.rs dnsconf.rs candidate.rs stream.rs
  meshlink-server/      会合 + 节点目录 + 虚拟 IP 分配 + 中继端口组 + 账号 API（不依赖 meshlink-core）
  meshlink-daemon/      meshlinkd：数据目录 / 令牌 / 本地 API / 组网接线 / 端口转发 / 诊断 / DNS 应答器
    service/            服务托管平台实现：windows（SCM）/ linux（systemd）/ macos（launchd）/ other
    desktop/            被控宿主（host / viewer / secure 锁屏解锁 / relaunch 自愈）
  meshlink-cli/         meshlink：命令行客户端
apps/
  desktop/              Tauri 桌面端（独立 Cargo 工程 + pnpm 前端 + src-tauri 后端命令）
  android/              Tauri 安卓端（独立 Cargo 工程 + VpnService / installer 本地插件 + 内嵌守护逻辑）
  web/                  Web 控制台前端（Vite 应用；守护进程内置的浏览器界面）
packages/ui/            @meshlink/ui：桌面端 / 安卓端 / Web 端共用的界面层
                        （pages / components / router / stores / styles / api / bridge.ts / brand.ts / titleBar.ts）
scripts/                部署、构建、冒烟、CI 与个人数据检查脚本（PowerShell / Python / shell / mjs）
  ci/                   CI 用的构建脚本（build-android.sh / collect-artifacts / make-manifest / release-notes）
docs/                   architecture.md · deploy.md · HANDOFF.md · brand.md · superpowers/{specs,plans}
packaging/              Linux systemd 单元 + macOS LaunchDaemon 的模板与安装/卸载脚本
  linux/deb/            Debian 包的维护者脚本（postinst / prerm / postrm）
assets/                 品牌资源
```

新代码放哪里：

- 协议、链路、IP 隧道、TUN、路由、DNS、本地 API 类型的公共实现 → `crates/meshlink-core`（被 core、daemon、desktop、android 依赖）。
- 服务端侧逻辑（会合、虚拟 IP 分配、账号 API、中继着色）→ `crates/meshlink-server`，**不依赖 `meshlink-core`**。
- 特权操作（建网卡、系统路由、防火墙、**服务托管**、提权）→ `crates/meshlink-daemon`（服务托管在 `service/`，平台实现各一个文件）。
- 本地 API 的**新视图**（比如 Web 控制台）→ `crates/meshlink-core/src/api/`（HTTP 层）+ `crates/meshlink-daemon`（装配）；界面仍然复用 `packages/ui`。
- 界面与交互 → `packages/ui`（桌面端 / 安卓端 / Web 端共用，勿在几个 app 里各写一份）；平台特有壳与 Tauri 命令 → `apps/desktop/src-tauri`、`apps/android/src-tauri`；Web 端的桥接实现 → `apps/web/src/bridge.ts`。
- 端到端脚本 → `scripts/`；结论与设计文档 → `docs/`（设计走 `docs/superpowers/specs`，实施计划走 `docs/superpowers/plans`）。
- 根 `Cargo.toml` 的 `exclude` 刻意排除 `apps/desktop`、`apps/android`：**不要把 Tauri 工程并进根 workspace**；新依赖统一加到 `[workspace.dependencies]` 再由成员 `xxx.workspace = true` 引用（`apps/*/src-tauri` 除外，它们自带 workspace）。

# Key Principles

- **Rust 质量门**：`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 必须零告警，`cargo test --workspace` 必须全绿。发版流水线与 `scripts/ci.ps1` 都会跑这三条，改 Rust 代码后要自己先跑一遍。
  **注意盲区**：根 workspace 的这三条**覆盖不到** `apps/desktop/src-tauri` 与 `apps/android/src-tauri`（根 `Cargo.toml` 的 `exclude` 把它们排除了）。改到它们依赖的类型（比如 `api::Device` 加字段）时，这两个独立工程要**单独**跑一遍质量门，否则根测试全绿也编译不过。
- **前端质量门**：`vue-tsc --noEmit`（`pnpm --filter @meshlink/ui typecheck` 与 `pnpm --filter @meshlink/web typecheck`）+ `vitest run`（`pnpm test`，含 `packages/ui`、`apps/desktop`、`apps/web`）。仓库**没有** ESLint/Prettier 配置，别引入新的 lint 工具而不改流水线。
  - **Naive UI 的下拉是虚拟列表**：选项不是打开菜单那一刻就有的，要等下一帧（`requestAnimationFrame`）才渲染出来；`flushPromises()` 只冲微任务队列，**冲不到那一帧**。测试里要用条件等待（`pageHarness` 里的 `waitForPopupOption`），不要固定 sleep —— 固定等多少都不稳。
- **语言风格**：代码注释、日志、文档、提交信息一律中文；提交信息用 Conventional Commits：`fix(core): …` / `feat(ui): …` / `docs: …` / `chore(installer): …`（描述也写中文）。
- **分层纪律**：链路层 `link/` 只管「两节点间有一条尽量直的连接」，**不感知业务**；IP 隧道跑在链路之上。服务端与 core 的**会合协议 v5 各有一份实现**（`crates/meshlink-server/src/proto.rs` 与 `crates/meshlink-core/src/proto.rs`），改协议必须两端同步并保证逐字节一致；ALPN 与虚拟网段等常量不要随手改。
- **设备靠账号进组，不靠房间口令**（房间口令模式已下线）：组号由 `derive_room_id(room_key, account_id | network_id)` 推导 —— 个人网络按账号派生，共享网络按网络派生；登录默认进个人网络，共享网络要显式切进去。
- **改 `crates/meshlink-core/src/link/` 之前，先读完 `docs/HANDOFF.md` §4.5**（NAT 画像保鲜、中继端口回收、地址翻译两端都做、备用通道不能关、改写只能按链路等，都是真机踩出来的坑）。
- **不要把未完成功能当成已有**：README 的「还没做」表格与 `docs/HANDOFF.md` §2 是权威清单（iOS、macOS 免 root、Web 控制台的公网访问、Windows / macOS 安装包的真机验收等）。改动后同步更新这两处。
- **安全**：不要把服务器凭据、令牌、口令、私钥写进仓库或文档；WinTun 是**单独授权**的预编译二进制，分发必须原样附带官方 `LICENSE.txt`（见 `docs/deploy.md`）。提权判定不能只看「用户是不是管理员」。Web 控制台的令牌走 URL 查询参数、只监听回环，**别在共享机器上开着它**；构建仓库直接检出公开源码，不需要额外令牌。
- **协议常量不要随手改**：ALPN `meshlink/3`、虚拟网段 `100.66.0.0/16`、本地 API 默认端口 `47832`、Web 控制台默认端口 `47831`、令牌文件名 `api-token`、会话端口组（7001 + 7011–7017）都有既定语义。
- **跨平台要留实现位**：三平台的 TUN / 路由 / 防火墙 / 服务托管都已有实现（`tun/`、`router/`、`firewall/`、`service/`），BSD 之类的平台才走降级分支。新增平台能力时保持**可编译 + 行为降级而不是崩溃**；平台专属依赖只能出现在按平台门禁的模块里，并且尽量把「命令拼装 / 模板渲染 / 输出解析」做成**纯函数**（这样 Windows CI 上也能测）。
- **CI 门禁在构建仓库**：本仓库没有 `.github/workflows`；`xinggaoya/meshlink-build` 那边跑 Rust 工作区（Windows / Linux / macOS，macOS 是**硬门禁**）+ `web`、`desktop-linux`、`desktop-macos` job。真机验收仍然优先 Windows（发版产物是 NSIS；Linux 的 deb 已真机验过，macOS 的包未签名、没在真机上装过）。
- **pnpm 12 特性**：依赖的构建脚本放行只能写在 `pnpm-workspace.yaml` 的 `allowBuilds:`（pnpm 12 不再读 `package.json` 的 `pnpm` 字段）。
- **前端 UI 约定**：移动优先设计，桌面端横向扩展同一套设计；沿用 Naive UI + `unplugin-vue-components` 自动导入 + Pinia store + vue-router；改动后保持移动端与桌面端两种布局都可用。设计 token 的唯一来源是 `packages/ui/src/styles/tokens.css`，产品名唯一来源是 `packages/ui/src/brand.ts`，图标走内联 SVG（**不引第三方图标库**），深色主题的关键颜色组合有单测钉住对比度。
- **平台特有依赖与独立工程**：`apps/desktop/src-tauri` 与 `apps/android/src-tauri` 各自是独立的 Cargo 工程（自带 `[workspace]` 与 `Cargo.lock`，edition 2024），改公共 crate 的 API 后**两个都要单独编译验证**。
