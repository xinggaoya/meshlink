# meshlink

P2P 直连组网：**每台设备一个固定虚拟 IP**（网段 `100.66.0.0/16`），设备两两一条 QUIC 链路，
IP 包在各自的虚拟网卡之间流动。

链路是「先连上、再换路」：连接**永远先经服务器中继**建起来（立刻可用），
后台再打洞，**不重建连接**、只改写收发地址，把同一条 QUIC 换成直连。

```text
  设备 A ──虚拟网卡 100.66.0.1/16──▶ IP 包 ──▶ QUIC 数据报 ──▶ 设备 B
                                                     │
                                        会合 ─▶ 中继 ─▶(后台打洞)─▶ 直连
```

| 组件 | 是什么 |
|---|---|
| `meshlink-server` | 会合 + 节点目录 + 虚拟 IP 分配 + 中继端口组 + 账号 API（Docker 部署） |
| `meshlinkd` | 特权守护进程：持有虚拟网卡与链路，对外只开一个本机 API |
| `meshlink` | 命令行客户端（守护进程的 API 客户端） |
| 桌面端 | Tauri v2 + Vue 3 + Naive UI（后端命令已实现：状态 / 设备 / 登录 / 注册 / 登出 / 改名 / 移除设备 / 端口转发 / 起守护进程 / 防火墙放行 / 诊断）；界面层是移动优先的，桌面端按同一套设计横向扩展 |
| 安卓端 | Tauri v2 + VpnService 插件（已内嵌守护逻辑：链路层 + IP 泵跑在 App 进程里） |

**文档**：[架构](docs/architecture.md) · [部署](docs/deploy.md) · [交接（现状与下一步）](docs/HANDOFF.md)

---

## 快速上手

### 1. 起服务端（Linux / 有 Docker 的机器）

```bash
git clone https://github.com/xinggaoya/meshlink.git
cd meshlink
```

改 `docker-compose.yml` 里的两处，换成**你自己的公网 IP**：

```yaml
    command:
      - "--public"
      - "203.0.113.10:7001"      # 中继对外地址
      - "--public-ip"
      - "203.0.113.10"           # 本机公网 IP
```

```bash
docker compose up -d --build              # 构建并启动
docker compose logs -f meshlink-server   # 看日志
```

必须放行的 UDP 端口：**会合 7000、7002；中继 7001、7011–7017**；
另外放行**一个 TCP 端口**：**账号 API 8443**（HTTPS，设备注册 / 登录用它）。
云服务商的安全组也要放行同样的端口。详见 [部署](docs/deploy.md#服务端)。

### 2. 起客户端

**命令行**（守护进程 + CLI）：

```bash
# 1) 登录（第一次用就先注册）：不填 --server 时默认连本机的 127.0.0.1:8443，
#    走自建服务器要显式填地址（例如 --server https://203.0.113.10:8443）
cargo run -p meshlink-daemon -- register --username alice --device-name 客厅PC \
    --server https://203.0.113.10:8443
# 口令不给就在终端里交互式输入（不给 MESHLINK_PASSWORD 环境变量的话）

# 2) 起守护进程（Windows 上要管理员）
cargo run -p meshlink-daemon -- run
```

> **设备怎么进组**：靠**账号**，不靠房间口令 —— 会合协议 **v5** 要求设备带账号下发的
> 设备凭据才能注册。同一个账号下的设备在同一个组里；组号由账号派生，不用手填。
> 注册走**挑战应答**：服务端发随机数，客户端拿它算证明 ——
> **设备凭据本身不上网**（以前每 500 ms 明文传一次，嗅探到就能冒名进网）。

另开一个终端：

```bash
cargo run -p meshlink-cli -- status
cargo run -p meshlink-cli -- devices
cargo run -p meshlink-cli -- doctor      # 逐项体检：账号 / 网卡 / 路由 / 防火墙 / 链路
```

### 3. 共享网络：把设备分给多个人

**一个网络可以有多个人加入**，各人的设备在同一张网里互相可见
（组号按网络派生，不再按账号派生）。

> **默认在「个人网络」**（2026-11-27 改）：登录后同账号的设备天然在同一张网里，
> 不需要建任何东西。共享网络是**额外**的一层，要**显式**切进去
> （新建 / 加入之后会自动切进去，「回到个人网络」随时能切回来）。

```bash
# 创建者：建一个网络，把「加入口令」给同伴
cargo run -p meshlink-cli -- network-create 家里

# 同伴：拿口令加入
cargo run -p meshlink-cli -- network-join <加入口令>

# 两边都能列 networks；进入某个网络（不用密码，设备凭据已经存着了）
cargo run -p meshlink-cli -- networks
cargo run -p meshlink-cli -- network-switch <网络 ID>

# 退出（创建者则是解散）
cargo run -p meshlink-cli -- network-leave <网络 ID>
```

桌面上在**「我的 → 共享网络」**里做同样的事（新建 / 加入 / 进入 / 退出）。
登录时也可以点名进哪个网络：`meshlinkd login --network <网络 ID>`。

守护进程在 Windows 上要**管理员**权限（建虚拟网卡需要）；Linux 上要 root 或 `CAP_NET_ADMIN`。
想让它**开机自启**就别手工起 —— 装成服务（三平台同一套命令）：

```bash
# 装 / 卸 / 启 / 停 / 重启 / 查（Windows SCM、Linux systemd、macOS LaunchDaemon）
sudo meshlinkd service install        # Windows：管理员终端里跑
meshlink service status               # 普通用户也能用（转发给守护进程执行）

# 想用浏览器操作：让服务带上 --web（`packaging/*/install.sh` 装 Web 资源时会自动加；
# 手工装的话在单元/plist 的启动参数里自己加 --web），或直接 meshlinkd run --web
meshlink web url --open               # 打印带令牌的地址并用浏览器打开（默认 127.0.0.1:47831）
```

`packaging/linux/install.sh` / `packaging/macos/install.sh` 会把二进制、单元（plist）、
Web 控制台的静态资源一起装好，见 [打包与自启](packaging/README.md)。

> **两套「开机自启」别搞混**：
> - **守护进程**（`meshlinkd`）的服务自启 —— 装成服务就行（上面那条命令），三平台同一套。
> - **桌面端 GUI**（界面本身）的自启 —— 在界面的**「我的 → 开机自启」**里自己开（默认关）。
>   开了以后登录系统会自动启动桌面端，**只进托盘、不弹窗口**；Windows 写注册表 `Run` 键、
>   macOS 写 `~/Library/LaunchAgents/MeshLink.plist`、Linux 写 `~/.config/autostart/MeshLink.desktop`。

**桌面端**：

```bash
pnpm install
pnpm tauri dev        # 开发模式
pnpm tauri build      # 打安装包（产物在 apps/desktop/src-tauri/target/release/bundle/）
```

> 打**安装包**前要先把两个二进制放进 `apps/desktop/src-tauri/resources/`
> （安装包只收 `resources/*`，而 NSIS 钩子装的服务指向 `resources\meshlinkd.exe`）：
>
> ```bash
> cargo build --release -p meshlink-daemon      # target/release/meshlinkd.exe
> pwsh scripts/fetch-wintun.ps1                # target/release/wintun.dll
> node apps/desktop/scripts/prepare-resources.mjs   # 两个都复制进 resources/
> ```
>
> 桌面端的 `pnpm build` 会先跑 `prebuild`（就是上面那个准备脚本），
> 所以**缺这两个二进制时 `pnpm build` 会直接失败** —— 这是故意的：
> 打出来的包缺了它们，装完开机自启必然失效。

> **当前这一版的实际状态**：守护进程已经把链路层、虚拟网卡、IP 泵、主机路由接起来
> （`crates/meshlink-daemon/src/online.rs`），所以 `status` 里能看到虚拟 IP 与公网映射、
> `devices` 能看到对端。**账号体系**（注册 / 登录 / 设备列表 / 凭据）**已经通了**：
> 服务端有账号 API（TLS），客户端按挑战应答登录，凭据落在数据目录里。
> **端口转发**（`crates/meshlink-daemon/src/forward.rs`）、
> **逐项诊断**（`crates/meshlink-daemon/src/doctor.rs`，CLI `meshlink doctor` + 界面「诊断」页）、
> **桌面端的 24 个 Tauri 后端命令**（`apps/desktop/src-tauri/src/commands.rs`）、
> **安装包把守护进程装成开机自启的服务**（Windows NSIS 用 `apps/desktop/src-tauri/windows/hooks.nsh`；
> Linux deb 用 `packaging/linux/deb/`）、
> **安卓端内嵌守护逻辑**（`apps/android/src-tauri/src/state.rs`）都已实现。
> **共享网络**（一个网络多个人，各管各的设备）**已经通了**：
> 服务端有「网络 + 成员 + 加入口令」，组号按网络派生（不是按账号），
> 桌面端「我的 → 共享网络」与 CLI（`networks` / `network-create` / `network-join` /
> `network-leave` / `network-switch`）都能管。
> 桌面端**三个平台的安装包都配好了**（Windows NSIS / macOS dmg / Linux deb+AppImage，
> 按平台的打包配置在 `apps/desktop/src-tauri/tauri.*.conf.json`）。
> **Linux 的 deb 还会把守护进程装成 systemd 服务**：装完服务自启，
> 桌面端第一次打开就能连上（2026-11-30 已在 Ubuntu 26.10 真机验过）。
> 还没做完的是：macOS 免 root、
> 以及 **Windows / macOS 的安装包还没在真机上装过**（发版流水线只保证包里有对的文件；
> macOS 的包还没签名，首次打开要右键 → 打开）。
> 逐条清单和入口文件在[交接文档](docs/HANDOFF.md)。

---

## 命令行速查

```text
meshlinkd run [--data-dir <路径>] [--no-tun] [--server <会合地址>] [--relay <地址>]
               [--api-port <端口>] [--firewall <策略>] [--nat-behavior <行为>]
               [--forward-lan-listen]                                  # 默认 47832
               [--web] [--web-addr <地址>] [--web-root <目录>]         # Web 控制台，默认 47831

meshlinkd login|register [--data-dir <路径>] --username <用户名> [--password <口令>]
                         [--device-name <设备名>] [--server <账号服务器地址>]
                         [--network <网络 ID>]
meshlinkd service install|uninstall|start|stop|restart|status
meshlinkd mirror [--data-dir <路径>]     # 给交互式用户写令牌镜像（要 root）
meshlinkd logout [--data-dir <路径>]

meshlink-server [--listen <地址>] [--relay <地址>] [--public <地址>]
                [--public-ip <IP>] [--api-listen <地址>]
                [--data-dir <路径>] [--cidr <网段>]

meshlink [--socket <地址>] [--token-file <路径>] [--data-dir <路径>] <子命令>
         子命令：login、register、logout、account [--json]、leave、status [--json]、
                 devices [--json]、forward add|list|remove、forward-policy show|set、
                 doctor [--json]、resolve <名字>、
                 speedtest <节点 ID> [--size <兆字节>]、
                 networks、network-create <名字>、network-join <加入口令>、
                 network-leave <网络 ID>、network-switch <网络 ID>、
                 support-bundle [--out <路径>]、logs、
                 service install|uninstall|start|stop|restart、service status [--json]、
                 web url [--open]
```

* `--server`（`run`）= **会合服务器**地址；不给就按账号服务器地址推导
  （同一个主机 + 固定端口 7000）—— 自建服务器改了会合端口时用它覆盖。
* `--relay` 不用给：默认用会合服务器的 **IP**（中继与会合同机部署是常规做法），
  端口由会合服务器按「每对节点一个」下发。
* `--listen` / `--relay` 都是**逗号分隔**的地址列表。
* `--cidr` 默认 `100.66.0.0/16`（虚拟 IP 网段）。
* `meshlink` 的 `--socket` 默认 `127.0.0.1:47832`，令牌默认从数据目录下的 `api-token` 读。
* `meshlink service …` 把请求**转发给守护进程**执行（特权在守护进程那边）——
  systemd / launchd / SCM 的实际操作由守护进程以特权身份做，所以普通用户也能用。
  * 重装服务时**保留现有的「允许对外监听」设置**（那是运维级别的决定，不走 API）——
    要改得在机器上直接跑 `meshlinkd service install --forward-lan-listen`（要 root）。
  * `install` / `restart` 会把守护进程自己重启掉 —— **连接断开是正常的**，
    几秒后用 `meshlink service status` 确认。
* `meshlink web url` 打印 Web 控制台的地址（带令牌）；`--open` 直接用浏览器打开。
  Web 控制台是守护进程内置的浏览器界面（`meshlinkd run --web`），默认只监听
  `127.0.0.1:47831`。
* `meshlink doctor` 跑一遍诊断：账号 / 会合服务器 / 权限 / 虚拟网卡 / 路由 /
  防火墙 / 链路 / 入站隧道策略，逐项给结论（**只读不改**）。
* `meshlink support-bundle` 导出一个支持包（zip）：体检报告 + 设备 + 状态 +
  配置 + 日志（**已脱敏**，没有凭据、令牌、口令）。

---

## 目录结构

```text
crates/
  meshlink-core/      公共库
    link/             链路层：会合 → 建连 → 后台打洞换直连
      manager.rs      多链路管理（一个交换板 + 一个 QUIC 端点，每对端一条链路）
      board.rs        多通道交换板：路径切换 + 精确地址改写
      punch.rs        打洞状态机（普通打洞 + 池式打洞）
      probe.rs        探测报文（HMAC 签名 + 防重放）
      sampler.rs      NAT 画像采样（锥形 / 对称）
      upgrade.rs      单条链路的后台升级（打洞 → 切换 → 验证）
      control.rs      升级控制流的消息
    mesh/             组网层
      mod.rs          Mesh 泵：虚拟网卡 ⇄ QUIC 数据报，按虚拟 IP 路由
      ip.rs           IP 隧道：封包 / 解封 / 入站防欺骗校验 / MTU 推导
    tun/              虚拟网卡抽象（PacketIo / 内存网卡 / 真 TUN：WinTun·utun·/dev/net/tun）
    router/           系统路由：虚拟网段路由 + /32 主机路由（绕开代理 TUN）
    api/              本地 API：类型、编解码、数据目录、配置；web.rs 是 Web 控制台的 HTTP 层
    proto.rs          会合 / 打洞 / 中继报文（纯文本 UDP）
    quic.rs           QUIC 端点与房间密钥认证（ALPN `meshlink/3`）
    stun.rs           STUN Binding 与 NAT 映射分类
    auth.rs           房间号派生与握手认证
    firewall.rs       入站防火墙放行（Windows / Linux / macOS 三套实现，见下）
    tunnel.rs         TCP ↔ QUIC 流 的端口转发（**当前实现**的核心）
  meshlink-server/    会合 + 节点目录 + 虚拟 IP 分配 + 中继端口组
  meshlink-daemon/    meshlinkd：特权守护进程（数据目录 / 令牌 / 本地 API / 组网接线 / 端口转发）
    service/          服务托管平台实现：windows（SCM）/ linux（systemd）/ macos（launchd）
  meshlink-cli/       meshlink：命令行客户端
apps/
  desktop/            Tauri 桌面端（独立 Cargo 工程 + pnpm 前端 + 25 个后端命令）
  android/            Tauri 安卓端（独立 Cargo 工程 + VpnService 插件 + 内嵌守护逻辑）
  web/                Web 控制台前端（浏览器界面，守护进程内置）
packages/
  ui/                 @meshlink/ui：桌面端、安卓端与 Web 端共用的界面层
scripts/              部署、构建、冒烟脚本
packaging/            Linux systemd 单元 + macOS LaunchDaemon 的模板与安装脚本
docs/                 架构 / 部署 / 交接
```

---

## 仓库状态

**已实现**（代码在仓库里，带单元测试）：

* 会合协议 v5（`/R5` `/U5` `/C` `/Y` `/P`，**注册带挑战应答的证明 —— 设备凭据不再上网**）、组号由账号派生、握手认证（通道绑定，防中间人）；
* **账号体系**：账号 API（TLS + 挑战应答）、注册 / 登录、设备列表、设备凭据与组号派生；
* 服务端节点目录：**按 (房间, 节点 ID) 稳定分配虚拟 IP**，落盘在 `vip.json`，重启不变；
* **中继端口组按边着色**（圆桌法）：同一节点的不同链路拿到不同端口，分配是粘性的；
* 多链路管理：角色由**节点 ID 大小**决定（小的主动连），不用协商；
* 交换板：多通道 UDP、按 `(通道, 来源地址)` **精确改写**，配一条按链路的窄兜底；
* 打洞：普通打洞 + 池式打洞（128 条通道 × 1024 个端口），探测包带 HMAC；
* IP 隧道：QUIC **数据报**承载原始 IP 包，入站校验（源地址必须是该链路对端的虚拟 IP），MTU 按链路动态推导；
* Mesh 泵：虚拟网卡 ⇄ 数据报，按虚拟 IP 路由，链路重连后自动接上；
* 真虚拟网卡（tun-rs）、系统路由（虚拟网段路由 + 绕开代理 TUN 的 `/32` 主机路由）、**三平台的入站防火墙放行**；
* 守护进程：节点 ID、API 令牌、数据目录、本地 NDJSON API，以及**组网接线**
  （链路层 → 虚拟网卡 → IP 泵 → 主机路由 → 防火墙放行）；
* **端口转发**：`forward add` / `forward_list` / `forward_remove`，
  监听与调度在守护进程（`crates/meshlink-daemon/src/forward.rs`），
  TCP ↔ QUIC 流的搬运在 core（`crates/meshlink-core/src/tunnel.rs`）；
* CLI 全部子命令；桌面端界面层（`@meshlink/ui`，有单测）；安卓端 VpnService 插件；
* **入站防火墙放行**：Windows（按程序）、Linux（ufw / firewall-cmd / iptables，按「协议 + 来源」）、
  macOS（应用程序防火墙，按程序）都能自动放行，**闭环查-加-再查**；
  macOS 上发往本机协议栈的流量（文件共享等）仍要用户在系统设置里开；
* **逐项诊断**：`meshlink doctor` 与界面「诊断」页 —— 账号 / 会合服务器 / 权限 /
  虚拟网卡 / 路由 / 防火墙 / 链路 / 入站隧道策略，八项逐项给结论与下一步该做什么；
* **支持包**：`meshlink support-bundle` 与界面「诊断」页的「导出支持包」——
  把体检报告、设备、状态、配置与日志打成一包 zip（**已脱敏**），发给别人就能查；
* **可观测数据**：每条链路的延迟与收发字节（列表与详情页都能看到）；
* **名字解析（MagicDNS）**：守护进程里起一个本机 DNS 应答器，把 mesh 里的
  **别名 / 节点 ID** 解析成虚拟 IP（`书房机.meshlink` → `100.66.0.7`），
  并把虚拟网卡的 DNS 指过去 —— 中文别名走 **Punycode**（解析器发的是 `xn--…`）；
* **测速**：`meshlink speedtest <节点 ID>` 或设备详情页的「测速」按钮 ——
  量这条链路**本身**有多快（直连与中继差别很大），测速流走同一条 QUIC 连接、
  对端只收字节不回连任何目标；
* **路径 MTU 发现（PMTUD）**：超过路径 MTU 的包丢掉时回 ICMP「需要分片」，
  源主机据此重新分片 —— 不再有「小包能通、大包凭空消失」的黑洞；
  体检里能看到「路径 MTU」这一项；
* **深色模式**：「我的」页一键切换（浅色 / 深色 / 跟随系统），两套主题的
  关键颜色组合都过了 WCAG 对比度检查（有单测钉住）；
* 桌面端 24 个 Tauri 后端命令（`get_status` / `get_devices` / `login` / `register` /
  `logout` / `account` / `rename_device` / `remove_device` / `join` / `leave` /
  `set_alias` / `start_daemon` / `ensure_firewall` / `doctor` / `support_bundle` /
  `speed_test` / `networks` / `create_network` / `join_network` / `leave_network` /
  `switch_network` / `list_forwards` / `add_forward` / `remove_forward`，
  `apps/desktop/src-tauri/src/commands.rs`），
  以及**安装包把守护进程装成开机自启的服务**（Windows NSIS 用
  `apps/desktop/src-tauri/windows/hooks.nsh`；Linux deb 用 `packaging/linux/deb/`）；
* 安卓端**内嵌守护逻辑**：`link::Manager` + `mesh::Mesh` + `TunIo::from_fd` +
  `protect()` 自己的 UDP socket（`apps/android/src-tauri/src/state.rs`）；
* **服务托管三平台**：`meshlinkd service install|uninstall|start|stop|restart|status`
  在 Windows（SCM）、Linux（systemd）、macOS（LaunchDaemon）上语义一致；
  CLI 的 `meshlink service …` 把请求转发给守护进程执行（特权在守护进程那边）；
* **Web 控制台**：守护进程内置的浏览器界面（`meshlinkd run --web`）——
  静态资源 + `POST /api` + `GET /api/events`（SSE），前端在 `apps/web`，
  与桌面端共用 `@meshlink/ui`；无桌面的机器（NAS）装个浏览器标签页就能操作；
* **Linux / macOS 桌面端**：桌面端在这两个平台能构建、能唤醒守护进程
  （`systemctl` / `launchctl`），打包配置在 `tauri.linux.conf.json` /
  `tauri.macos.conf.json`；
* **自动更新**：桌面端与安卓端启动后**静默**查一次版本，有新版就下载，
  下载完在「我的」页给一个「安装」入口 —— **用户在系统安装器里点下一步**
  （不做静默替换、不做代码签名，校验只做 sha256）。
  版本清单在公开构建仓库的 Release 里（`manifest.json`），
  逻辑在 `crates/meshlink-core/src/updater.rs`；
* **构建仓库**：产物与质量门都在独立仓库
  [`xinggaoya/meshlink-build`](https://github.com/xinggaoya/meshlink-build) 跑 ——
  那边**只有 workflow、没有源码**，Release 里放安装包与版本清单。

**还没做**（不要当成已有功能）：

| 缺口 | 位置 |
|---|---|
| ~~IP 分片与 PMTUD~~ **已做 PMTUD**（2026-11-26）：超过路径 MTU 的包丢掉时回 ICMP「需要分片」，源主机据此重新分片；**没做**的是在 mesh 层自己分片（没必要——协议栈会分） | `crates/meshlink-core/src/mesh/ip.rs` |
| **桌面端 GUI 的开机自启**：**已做**（2026-12-01，官方 `tauri-plugin-autostart`，入口在「我的 → 开机自启」，默认关），但**真机没验过**（Windows 的注册表项 / macOS 的 LaunchAgent / Linux 的 `.desktop` 都要在真机上确认；注销重登后「只进托盘不弹窗」也没验） | `apps/desktop/src-tauri/src/autostart.rs` |
| **Windows / macOS 桌面端安装包还没有在真机上装过**：发版流水线只保证 `meshlinkd.exe` 与 `wintun.dll` 进了包，开机自启要真机验。**Linux deb 已在真机验过**（2026-11-30：`/usr/bin/meshlinkd` + systemd 单元 + `postinst`，装完服务自启、桌面端能连上） | `apps/desktop/src-tauri/windows/hooks.nsh` · `packaging/linux/deb/` |
| ~~桌面端 mac / linux 打包~~ **能出包了**（2026-11-29）：流水线在构建仓库 `xinggaoya/meshlink-build`，**Windows / macOS / Linux 三个平台的安装包 + 安卓 APK 都在 CI 里出**（构建仓库的 Release 里）。**2026-11-29 补**：三个平台的桌面端代码**从来没被编过**（门禁没跑过），搬过去第一次真编就炸了一堆 —— 已修（core-graphics / x11rb 的 API 版本、平台专属依赖、死代码）。**2026-11-30 补**：Linux 上「守护进程装成 systemd 服务 + 桌面端连上」已在真机（Debian）跑通（见 `docs/HANDOFF.md` §4.5·七）。**Linux deb 安装包本身也已在 Ubuntu 26.10 真机装过**：`/usr/bin/meshlinkd` + `/lib/systemd/system/meshlinkd.service` + 维护者脚本随包安装，装完服务自启、桌面端能连上。⚠️ **AppImage 还没验**（它不装服务，要先有守护进程），macOS 的包**未签名** | `apps/desktop/src-tauri/tauri.conf.json` |
| macOS 上**发往本机协议栈**的虚拟网段流量（文件共享等）仍要手工放行（pf 规则；打洞那部分已用应用程序防火墙自动放行） | `crates/meshlink-core/src/firewall/macos.rs` |
| **两端都是对称 NAT 时，直连建不起来**（**NAT 的限制，不是程序的 bug**）：换目的地就换映射端口 ⇒ 回包从别的端口来 ⇒ 被 NAT 丢掉。已做端口预测 + 池式打洞（提高概率），体检里也有「NAT 画像」一项说清楚。**协议层面改不了**（WebRTC 也一样：严格对称 NAT 只能用 TURN 中继） | `crates/meshlink-core/src/link/punch/` |
| **IPv6 直连只验过「同一网段」**：2026-11-30 在真机上验通了同一 `/64` 里的 IPv6 直连（**2026-11-30 修完两个路由 bug 之后**，见 `docs/HANDOFF.md` §4.5·八）。**还没验**：不同运营商之间的 IPv6 互通（例：电信 IPv6 → 移动 IPv6 不通）—— 这类不通是网络侧的事，不是程序能绕的 | `docs/HANDOFF.md` §4.5·八 |
| **同一网段 + 双方都是对称 NAT + 双方都没有 IPv6 时，仍然只能走中继**：池式打洞只看对端的公网地址，不看内网候选（跨网时那条路会「切换成功、之后连接却静悄悄地断掉」）。要修得让链路层知道「对端候选与本机直连网段同网段」——「本机直连网段」已经查出来了（`router::on_link_nets()`），还没往链路层传 | `crates/meshlink-core/src/link/punch/targets.rs` |
| ~~通道上限按链路数收窄~~ **已做**：池大小按板上剩余额度收窄（两端取小，协商一致） | `crates/meshlink-core/src/link/upgrade.rs` |
| ~~开源前的 git 历史清理~~ **已完成**：当前文件已清理为示例值；公开历史已重建为单一初始提交（旧历史只留在本地备份分支，不进入公开仓库） | `docs/HANDOFF.md` §5.4·一 |
| ~~共享网络（把设备分给多个人）~~ **已做**（2026-11-27）：服务端有「网络 + 成员 + 加入口令」，组号按网络派生（`derive_room_id(room_key, network_id)`）；CLI 与界面都能新建 / 加入 / 进入 / 退出。**2026-11-27 补**：登录**默认进个人房间**、**能切回个人网络**、**安卓端也能用**、共享网络里看得到**全网**的设备 | `crates/meshlink-server/src/account.rs` |
| ~~「连上后 45 秒自动离线」~~ **已修**（2026-11-27）：多端口注册的**挑战风暴**（服务端换发随机数时旧的立刻作废 → 两个会合端口互相作废）+ **在线判定只看远程**（显示「离线 + 直连」）。现在挑战有宽限期、在线判定**也看本地活链路** | `crates/meshlink-server/src/rendezvous.rs` · `crates/meshlink-core/src/api/account.rs` |
| iOS、macOS 免 root（NetworkExtension） | 尚未开工 |
| **Web 控制台只监听回环**（`127.0.0.1:47831`）：令牌走 URL 查询参数（浏览器的 `EventSource` 不能带自定义头），**别在共享机器上开着它** | `crates/meshlink-core/src/api/web.rs` |
| **Linux / macOS 桌面端还没在真机上装过**：CI 里能构建、能跑测试（2026-11-29 起这两个平台**也是硬门禁**），但没真机验收（macOS 的包还是**未签名**的；macOS / Linux 的抓屏与注入**只在纸面上对**，没在真机跑过） | `apps/desktop/src-tauri/tauri.macos.conf.json` |
| **macOS 装服务仍要管理员密码**（v1 的取舍）：免 root 要付费的开发者账号 + NetworkExtension + 苹果审核 | `packaging/macos/install.sh` |
| ~~串流远程桌面~~ **已做**（2026-11-28）：流量跑在**现有 QUIC 链路**的一条新流类型（`0x04`）上，中继↔直连换路对会话透明。Windows / Linux / macOS 桌面端**可被控**，安卓与 Web 控制台**只能看**。**已知限制**：① 被控端**必须开着桌面端**（守护进程在 Session 0，抓不到交互桌面的屏）；② macOS / Linux 的抓屏与注入**还没在真机验证过**；③ Linux Wayland 还没接（要 portal 授权）；④ macOS 未签名 → TCC「辅助功能」要用户手动勾；⑤ **没有音频 / 剪贴板 / 文件传输**；⑥ 共享网络里**同网络即可控**（设备表没账号字段，分不出「同账号」）；⑦ **编码尺寸封顶 1080p30（软编）/ 4K30（硬编）**，4K 档帧率封顶 30（抓屏 + 转换跑不到 60，见 `docs/HANDOFF.md` §4.7·二） | `docs/superpowers/specs/2026-11-28-remote-desktop-design.md` |
| ~~锁屏后远程输入密码~~ **已做**（2026-11-29）：Windows 上起一个 **Session 1 的特权 helper**（守护进程用 SYSTEM token 起，落在 `Winlogon` 桌面），能抓锁屏画面、往登录界面注入密码。**已知限制**：① 只在 **Windows** 上做；② 被控端需**允许远程解锁**（默认允许，可关）；③ UAC 同意框要主控端确认；④ 登录界面由 helper 用 GDI 抓（`Winlogon` 桌面读像素慢，约 6~7 fps），多显示器时登录界面始终取**主屏** | `docs/superpowers/specs/2026-11-28-remote-desktop-v2-design.md`、`crates/meshlink-daemon/examples/secure_helper_harness.rs` |
| ~~硬件编码~~ **已做**（2026-11-29）：Media Foundation 硬编（Intel QSV / NVIDIA NVENC / AMD AMF），失败自动回落软编。**已知限制**：① 4K60 要 **Baseline profile 不支持**（实为 5.2 档）；② 消费级 Intel 一般只有 2–3 路并发 | `apps/desktop/src-tauri/src/desktop_host/encoder/mf.rs` |
| ~~会话中改分辨率 / 帧率~~ **已做**（2026-11-29；2026-12-01 扩展）：三策略（跟随主控窗口 / 跟随被控端 / 自定义）+ 帧率档位，走 `SetDisplay` 帧不重建会话；**2026-12-01 起策略归一化为 `host` / `viewer` / `preset`**（旧值继续有效），跟随主控改成**档位吸附**（跨档才下发），设置项从工具栏挪进**悬浮设置面板**。**已知限制**：帧率上限 **硬编 60 fps / 软编 30 fps**，144 fps 档位**置灰** | `apps/desktop/src-tauri/src/desktop_host/host.rs`、`packages/ui/src/components/RemoteSettings.vue` |
| ~~画质档位 / 自定义码率~~ **已做**（2026-12-01）：悬浮设置面板里可选 **自动 / 2 / 4 / 8 / 12 / 20 Mbps**（2026-12-01 之前在工具栏上），走**已有**的 `SetDisplay.bitrate_kbps`（没加协议字段）；「自动」= 被控端按分辨率与帧率算。**已知限制**：① 显式码率会被**尺寸上限**夹住（≥14M→1440p、≥7M→1080p、≥3.5M→720p，否则 540p）—— 软编在 1440p 以上会变成幻灯片；② 界面显示的是**实际生效码率**，不是用户选的那个 | `packages/ui/src/components/RemoteSettings.vue`、`crates/meshlink-core/src/desktop/negotiate.rs` |
| ~~会话质量诊断（为什么卡）~~ **已做**（2026-12-01）：把**已经在收**的 `Feedback`（丢帧 / 解码耗时 / 队列延迟）摆到界面上，并给一句话结论 —— **链路拥塞** / **主控端解码吃力** / **被控端编码跟不上** / **正常**。**已知限制**：**端到端延迟不可靠**（两端时钟不同步，只能看趋势） | `packages/ui/src/api/quality.ts`、`packages/ui/src/pages/RemoteDesktopPage.vue` |
| ~~隐私屏~~ **已做**（2026-12-01）：被控端本地开关；开启后**真实画面一个字节都不出网**（抓屏那一级不抓、发帧那一级拒发视频帧），主控端盖占位。**已知限制**：① **不是安全边界**（只保证画面不出网，被控端本机照常显示）；② 是**被控端本地设置**，主控端不能远程强制；③ 关掉后要一个关键帧才能恢复画面 | `crates/meshlink-core/src/desktop/frame.rs`（能力位 `PRIVACY_SCREEN`）、`apps/desktop/src-tauri/src/desktop_host/host.rs` |
| ~~断线自动锁屏~~ **已做**（2026-12-01）：会话结束按本地设置调 `LockWorkStation`。**已知限制**：① **只锁屏**（不注销、不关机、不重启）；② **只有 Windows**（其它平台留空实现） | `apps/desktop/src-tauri/src/desktop_host/mod.rs` |
| ~~光标独立通道 / 分辨率体系 / 界面重构 / 自适应画质~~ **已做**（2026-12-01，v4）：① **光标独立通道** —— 协议新增 `CURSOR_CHANNEL` / `LATENCY_PROBE` 能力位与光标状态 / 形状 / ping-pong 帧类型，被控端把光标从画面里剥离单独发，主控端**本地预测绘制 + 远端校正**（不再整帧重编码）；② **分辨率体系** —— 策略归一化为 `host` / `viewer` / `preset`，跟随主控改成**档位吸附**（拖窗口只改本地画布、跨档才下发，不再反复黑屏），新增显示适配 fit/fill/1:1/百分比（**纯 CSS 零延迟**）；③ **界面重构** —— 悬浮设置面板、会话信息面板、精简工具栏，全屏改为**整页容器**（全屏时工具栏不再消失），新增 `Ctrl+Alt+F/D/M/S/K/H` 与 `1..6` 快捷键；④ **自适应画质** —— 网络差时先降码率、到底后降分辨率，恢复后自动升回。**已知限制**：① 光标形状走 RGBA 位图，**形状不变就不重发**（实测 37 个状态帧只配 1 个形状帧）；② 新能力位**不并入 `caps::ALL`**，由各端显式声明；守护进程**按声明透传**，不替主控端加料（替它加会让老界面上的光标整个消失）；③ **物理屏同步默认关闭**（受「允许改显示模式」开关约束），开了之后被控端本机用户的屏幕会跟着变；④ 延迟是 ping/pong **往返延迟**，不是端到端渲染延迟；⑤ **虚拟显示器驱动没做**（本轮走「改物理屏 + DPI 缩放」）。**2026-12-01 本地闭环实测**：光标通道、分辨率切换（259 ms 生效）、自适应升降档、界面交互逐项可用，实测揪出并修掉四处缺陷（见 `docs/HANDOFF.md` §5.2·二）；**当晚又补掉两处能力位的坑**（守护进程替主控端声明了光标通道、桌面端当主控端时又没声明，见 `docs/HANDOFF.md` §4.7·六） | `crates/meshlink-core/src/desktop/frame.rs`、`packages/ui/src/pages/RemoteDesktopPage.vue` |
| ~~串流的花屏 / 卡顿 / 输入 / 会话回收~~ **已修**（2026-12-02，v0.2.0）：针对「卡顿、许多功能不可用、花屏、偏色、操作不流畅」系统性排查，**定位并修掉 12 处根因** —— ① **花屏**：P 帧丢了没人补关键帧（H.264 的 P 帧引用前一帧，断链后一直花到下一个自然 IDR）；② **卡顿**：视频队列太浅（8 帧 / 64 KiB，3200x1440 下一帧 IDR 就撑爆）+ 每 2 秒强制 IDR 造成 **IDR 风暴**；③ **会话直接死**：DXGI 枚举瞬时失败（会话切换 / 锁屏恢复）以前直接报错杀掉整场会话，主控端看到的是「握手时断开」，现在**重试 + GDI 兜底**；④ **帧延时显示「54 年」**：视频帧的 PTS 是会话相对时间，以前直接和墙钟相减，现在按纪元基准换算；⑤ **视频负载带帧序号后前端没跟上** ⇒ 码流错位 ⇒ 解码失败；⑥ **解码器重配竞态**（`A key frame is required after configure()`）；⑦ **会话不释放** ⇒ 重连提示「对方正在被别人控制」（现在约 12 秒释放，原来最长 2 分半）；⑧ **归因误判触发降质**（后台标签页的 `requestAnimationFrame` 被降到 1~3 fps，被当成「被控端跟不上」）；⑨ 标点键打不出来；⑩ `Ctrl+Alt` 快捷键漏键到远端；⑪ 滚轮事件风暴；⑫ 色彩矩阵未声明（BT.601 / BT.709 不一致 ⇒ 1080p 以上偏色）。**本地闭环实测**：七项全过、丢帧 0、分辨率回执 16 ms、往返延迟中位 2 ms、画面 100% 非黑且 1600+ 种颜色（无花屏）。**仍未验**：**两台真机**的闭环、**像素级颜色准确性**（要导出 H.264 用 ffmpeg 量饱和度）、**跨公网慢链路**。逐条根因与实测数据见 `docs/HANDOFF.md` §4.7·九 与 §5.2·二·一 | `crates/meshlink-daemon/src/desktop/viewer.rs`、`apps/desktop/src-tauri/src/desktop_host/{host,writer,windows}.rs`、`packages/ui/src/components/RemoteVideo.vue` |
| ~~被控端显示模式切换~~ **已做**（2026-11-29）：`EnumDisplaySettingsExW` 枚举 + `ChangeDisplaySettingsExW` 切换，会话结束自动恢复。**默认关闭**（「我的 → 串流被控」里打开才生效）。**崩溃兜底**：原模式持久化到设置文件，桌面端下次启动补恢复；切换**不写注册表**，所以注销 / 重启也会回默认值 | `apps/desktop/src-tauri/src/desktop_host/display_mode.rs` |
| **远程解锁的开关**：被控端「我的 → 串流被控」里可以关掉（默认开）。关掉后被控端不声明 `SECURE_DESKTOP` 能力位，主控端也就看不到锁屏状态 | `apps/desktop/src-tauri/src/desktop_host/settings.rs` |
| **宿主崩溃自愈**（2026-11-29，Windows）：被控端的桌面端崩了（硬编是厂商的 DLL，真机上 Intel 的编 4K60 时访问冲突过），守护进程约 2~5 秒内**以登录用户身份**把它拉回来，主控端自动重连（6 次 × 2 秒）。托盘里的「退出」不会被拉回来。**只对安装包里的那一份桌面端生效**（开发目录里的不拉） | `crates/meshlink-daemon/src/desktop/relaunch.rs`、`packages/ui/src/stores/remote.ts` |
| **慢链路上的光标滞后与控制帧排队**（2026-12-01 跨公网实测定位，2026-12-02 修复并**实测七项全过**）：分两层 —— **① 会话被掐死**：被控端视频队列满时以前直接结束会话，主控端看着像「10 秒没有帧」；**② 控制帧被视频堵死**：桌面端把「读控制帧」和「写视频帧」放在同一个循环里，视频写一阻塞就再也读不到主控端的分辨率请求 / 反馈 / 延迟探测。**已修**：① 队列满改成只丢帧不掐会话；② 桌面端读写分离 + 控制帧插队（新增 `writer.rs`）；③ 单流接收窗口收到 **64 KiB**、视频队列按字节限流、桥接 socket 缓冲 32 KiB；④ 帧通道满了不再踢订阅者（`viewer.rs`，以前一满就把读者删掉 ⇒ 控制帧全灭）。**实测**：公网真实链路（强制留在中继、RTT 400 ms）**七项全过**（分辨率回执 1411 ms、往返延迟 2026 ms）。**2026-12-02 补掉最后一层**：控制帧（心跳 / 光标状态 / 分辨率回执 / Pong）现在**单开一条 QUIC 流**（流标记 `0x05`），不再排在视频字节后面 —— **同环境 A/B 实测**（开关有日志自证，**跑了三对，方向全部一致**）：往返延迟中位 **2202 ms → 1552 ms（降约三成）**、分辨率回执 **3234 → 1867 ms**；服务端重新部署后又跑了一对**负载完全对齐**的（两轮都协商 3200x1440@30）：**开 342 ms vs 关 920 ms（降约六成）**、回执 **681 → 370 ms**；**P2P 直连实测**：链路在会话中从中继切到直连，**同一条 QUIC 连接不重建 ⇒ 控制流不断**（回执 25 ms、往返延迟 0.58 ms、丢 0 帧）。**这一层不做完，「光标卡顿」就只是被缓解、不是被解决** | `crates/meshlink-core/src/{quic.rs,stream.rs,desktop/negotiate.rs}`、`crates/meshlink-daemon/src/desktop/{host,viewer}.rs`、`apps/desktop/src-tauri/src/desktop_host/{host,register,writer}.rs`、`docs/HANDOFF.md` §4.7·八 |

---

## 开发

```bash
# Rust 工作区（core / server / daemon / cli）
cargo build --workspace
cargo test  --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check

# 个人数据检查（当前文件 / 历史；查什么由本地清单定）
node scripts/check-personal-data.mjs
node scripts/check-personal-data.mjs --history

# 前端（桌面端 + Web 端 + @meshlink/ui）
pnpm install
pnpm build          # 只构建前端（桌面端）
pnpm build:web      # 构建 Web 控制台的前端（apps/web/dist）
pnpm -r test        # 前端单测（vitest）：packages/ui、apps/desktop 与 apps/web 都跑到
```

Windows 本机也能把 Linux / macOS 的代码路径编一遍（zig 当 C 编译器，
精确命令见 [`docs/HANDOFF.md` §5.1·一·二](docs/HANDOFF.md)）：

```bash
# 先按 §5.1·一·二 设好 CC / AR / LINKER（zig 当 C 编译器），再用目标跑：
cargo check --target x86_64-unknown-linux-gnu --workspace
cargo check --target x86_64-apple-darwin     --workspace
```

冒烟测试（自己起会合 + 中继服务器与守护进程，跑中继 / 直连 / 升级 / 池式 / 端口转发 / 三节点六条链路）：

```powershell
powershell -ExecutionPolicy Bypass -File scripts/smoke-test.ps1
```

日志在 `target\smoke-logs`。脚本自己起 `meshlink-server` 与几个 `meshlinkd`，用 `meshlink devices --json` 断言，
收尾杀整棵进程树。

安卓端构建见 [部署 · 安卓](docs/deploy.md#安卓)。

### 质量门与发版

本仓库没有 `.github/workflows`；门禁与产物构建都在构建仓库
[`xinggaoya/meshlink-build`](https://github.com/xinggaoya/meshlink-build)
（那边只有 workflow、没有源码）：

```powershell
# 跑一遍质量门（fmt / clippy / test 三平台 + 前端）
pwsh scripts/ci.ps1

# 发版：核对版本号 → 打 tag → 让公开仓库出包 → 等结果
pwsh scripts/publish-release.ps1
```

产物（Windows NSIS / macOS dmg / Linux deb + AppImage / 安卓 APK）与版本清单
`manifest.json` 都发在公开仓库的 Release 里 —— 客户端的自动更新从那儿取。

---

## 许可

MIT（见 [LICENSE](LICENSE)）。Windows 上用的 WinTun 驱动是**单独授权**的预编译二进制，
随包分发要满足的条件见 [部署 · WinTun](docs/deploy.md#wintun-驱动windows)。
