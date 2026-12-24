# meshlink 虚拟 IP 组网：桌面三端 + 安卓 设计

> 状态：已按你的答复定稿（Docker 部署、中继端口由执行者放行）。
> 「我的决定」= 执行者（AI）替你定的，你没明确同意过，批准前请重点看这些。

---

## 0. 一句话

做成**节点小宝**那样的异地组网：每台设备一个固定的虚拟 IP，设备列表里看谁在线，
任何程序按 IP 直连（TCP / UDP / ICMP 都行）。提权、驱动、虚拟网卡全部藏进安装包，
用户从头到尾不会见到「TUN」这个词。服务端只有一个：会合 + 中继 + 节点目录 + 虚拟 IP 分配。

---

## 1. 为什么要做

* 现在的 meshlink 是「两台机器、一条链路、一条端口映射」。远程桌面能用，
  但每多一个服务得多开一个进程、只能两台、程序连的是 `127.0.0.1:13389` 而不是对方的地址。
* 你用过的节点小宝证明了想要形态：设备列表 + 虚拟 IP / 别名 + 在线状态，Windows、安卓、NAS 都有客户端。
  它底下就是 TUN（安卓是 VPN 权限，Windows 是自带的虚拟网卡驱动），只是用户感知不到。
* 链路层已在两台真机上验证（中继先连、后台换直连、池式打洞）。这次是把「一条链路」变成「一张网」，
  再把网接到系统里，最后套上桌面端和安卓端。

---

## 2. 目标 / 非目标 / 反目标

### 目标（这一轮要达到的）

| # | 目标 | 验收 |
|---|---|---|
| G1 | 同一房间（口令）内所有设备互相看得见，**两两之间各有一条链路**，沿用「先中继、后台换直连」 | 3 个节点同房间，任意两个能建连并交换数据 |
| G2 | 虚拟 IP 由服务端按设备 ID **稳定分配**，重启不变 | 节点重启后 IP 不变；服务端重启后 IP 不变 |
| G3 | 任何程序按虚拟 IP 直连 | 两台真机 `ping 10.x` 通；`mstsc /v:<虚拟IP>` 可登 |
| G4 | 桌面端（Windows / macOS / Linux）：首次加入向导、设备列表、托盘常驻、开机自启 | Windows 真机走通；mac / Linux 代码路径写全，由你在对应机器上验 |
| G5 | 安卓端：VPN 权限一次授权，加入网络，后台常驻 | 手机与 PC 互 ping |
| G6 | 和 Clash / sing-box 这类代理共存 | 代理开着 TUN 模式时，打洞照常，虚拟 IP 可达 |
| G7 | 现有 4 个冒烟用例的**行为**不退化（中继 / 直连 / 升级 / 池式打洞） | 迁移到新的二进制后全部通过 |

### 非目标（这一轮明确不做）

* 账号体系、Web 控制台、「共享网络」：**网络 = 房间口令**，一台设备同时只加入一个网络。
  设备别名由用户在本机改，不存服务端账号。
* MagicDNS / 主机名解析：别名只用来显示。
* iOS / 桌面 Linux 的 GUI 打包（AppImage/deb 以外）：接口不排斥，不做。
* 自带远程桌面、文件传输等应用层功能：有了虚拟 IP，系统自带工具直接用。
* 子网路由 / 出口节点（借道对方访问它所在的局域网）。
* 用户自己手动装驱动、手动建网卡、手动加路由——这些全都不该让用户做。

### 反目标（做成了也算失败）

* 用户要手动装驱动、手动建网卡、改路由 → 退化成「Tailscale 手动模式」。
* 动了系统代理设置（那是 Clash 的）。
* 链路层 4 条冒烟用例变红，或者 1:1 场景的线上行为变了。
* 带界面的进程拿到了管理员权限（WebView 不提权）。
* 页面里出现解释性的废话文案（遵循 AGENTS.md：只留业务标签、数据、标准交互占位）。

---

## 3. 约束

| 约束 | 说明 |
|---|---|
| 根目录只做 workspace 根 | `apps/desktop/` 是桌面端 Tauri 项目（`package.json` / `vite.config.ts` / `index.html` / `src/` / `src-tauri/`），`apps/android/` 是后续的安卓 Tauri 项目；`crates/` 三个 crate 原地保留为 Cargo workspace 成员；**两个 App 不进根 Cargo workspace**（根 `Cargo.toml` `exclude`），各自独立 lockfile，用 path 依赖引 `meshlink-core`（**我的决定**：Tauri 依赖树编译慢、发布节奏不同；服务端 Dockerfile 与 CI 因此不用改） |
| 仓库现状 | `main` 停在 `66ed3f9`：旧会话曾把 Tauri 脚手架以 `apps/desktop/` 入库（`7d4e77a`，已推送），随后又撤销了它。脚手架从 `7d4e77a` 恢复，不再另起炉灶；`apps/desktop/` 目前只有一份占位 README |
| 前端 | Vue 3 + vue-router + pinia + Naive UI（`unplugin-vue-components` + `NaiveUiResolver` 按需引入），pnpm，Vite |
| Windows TUN | tun-rs + WinTun：`wintun.dll` 随包；建网卡要管理员权限 |
| macOS TUN | 系统自带 utun，建网卡要 root。免 root 的正路是 Developer ID 签名 + NetworkExtension 权限（Tailscale 独立版的做法，需要开发者账号），本轮不走，用 root LaunchDaemon |
| Linux TUN | `/dev/net/tun` + `CAP_NET_ADMIN`；你的 FnOS 是 Debian 系，走 systemd |
| 安卓 TUN | 第三方应用只能用 `VpnService`（系统弹一次授权）；**同一时刻只能有一个 VPN**，和代理类 VPN 互斥；自己的 UDP socket 必须 `protect()`，否则会被自己的 TUN 绕回去 |
| MTU | QUIC 的 UDP 负载上限是 1200（README 坑 3）。按 quinn-proto 0.11.19 源码，数据报最大负载 = 1200 − 29 − 9 = 1162，再加 1 字节类型标记只剩 1 字节余量 → TUN 的 MTU **不写死**，按各链路 `conn.max_datagram_size()` 推导并留余量（见 6.3）；IPv4 先做，IPv6 后补 |
| 构建环境 | 本机有 Android Studio + SDK（platform 37），**没装 NDK、没装 Rust 安卓 target**；做安卓前要补 |
| 服务端 | 已部署在 `203.0.113.10`，**线上是 Docker**（`docker-compose.yml`，host 网络）。1Panel 的防火墙链默认 DROP 全部 UDP，目前只放行 7000 / 7001 / 7002；新的中继端口（7011–7017）由执行者在部署时直接放行（已授权）。systemd 那套（`deploy-server.sh`、`meshlink-*.service`）保留给不用 Docker 的机器，不再是线上路径。服务器凭据只存在于会话，不写入仓库任何文件 |
| 工具链 | Rust 1.99 / edition 2024（`src-tauri`）/ Tauri 2.x / Node 24 / pnpm 12 |

---

## 4. 方案选型

### 4.1 数据面怎么做（已由你选定）

| 方案 | 形态 | 取舍 | 结论 |
|---|---|---|---|
| A. 端口映射中心 | 只在 `127.0.0.1` 开监听口（RustDesk TCP 隧道、frp 的形状） | 无驱动无提权、零冲突；但只有 TCP、按端口、SMB 难、ping 不通 | ❌ 不是你要的形态 |
| **B. 虚拟 IP + TUN，提权与驱动藏进安装包** | 节点小宝 / Tailscale 的形态 | 所有程序无感；代价是提权 + 驱动 + 与代理 TUN 的共存 | ✅ **选定** |
| C. 借用户已有代理当入口 | meshlink 只提供 SOCKS5，用户在 Clash 里加规则 | 零提权；但依赖用户装了代理、各家配置不同 | ❌ 作为 B 的附加项以后再说 |
| D. WinDivert 进程级拦截 | Netch / Proxifier 那类 | 仍要驱动和提权，仅 Windows，和代理 TUN 抢同一批包 | ❌ |

### 4.2 特权放在哪（我的决定）

| 方案 | 说明 | 结论 |
|---|---|---|
| B1. 整个桌面端提权 | 交接文档原方案：Tauri 进程整体 `requireAdministrator` | ❌ 每次启动弹 UAC；WebView 跑在管理员下；Linux / 安卓根本套不进这个模型 |
| **B2. 特权守护进程 + 非特权界面** | `meshlinkd` 守护进程持有 TUN 和链路；Tauri 界面不提权，通过本地 API 指挥它；安卓在同一进程里用库 | ✅ **我的决定**。Linux（FnOS）和安卓本来就得这么分；Windows 开机自启用「最高权限的计划任务」拉起守护进程，登录后不再弹 UAC |
| B3. 系统服务 / 系统扩展 | Windows 服务；macOS 走 Developer ID + NetworkExtension（免 root） | 以后的事，B2 不妨碍升级过去。若 P4 验证「非提权进程拉起最高权限计划任务」不成立，Windows 这部分要提前 |

---

## 5. 总体结构

```text
                 ┌──────────────────────────── meshlink-server ────────────────────────────┐
                 │  会合 /R3 /Y /P   ·  节点目录（房间成员表）  ·  虚拟 IP 分配（持久化）      │
                 │  中继：固定的一组 UDP 端口，每对节点分其中一个（边着色）                │
                 └───────────────┬───────────────────────────────┬─────────────────────────┘
                                 │ UDP                            │ UDP
      ┌──────────────────────────┴──────────┐      ┌─────────────┴────────────────────┐
      │  meshlinkd（特权守护进程 / 安卓同进程库）│      │  meshlinkd（对端设备）              │
      │  ┌────────────────────────────────┐  │      │  同左                              │
      │  │ mesh（新）  设备表 · VIP 路由 · IP 隧道 │      │                                   │
      │  │ link（现有） 每 peer 一条 QUIC 连接 + 升级任务│     │                                   │
      │  │ tun（新）   虚拟网卡 · 系统路由 · 主机路由  │      │                                   │
      │  └────────────────────────────────┘  │      │                                   │
      │  本地 API（127.0.0.1 + 令牌）           │      │                                   │
      └───────────────┬───────────────────────┘      └───────────────────────────────────┘
                      │ NDJSON
      ┌───────────────┴───────────────┐
      │ Tauri 桌面端（非特权） │ meshlink CLI │ 安卓端（VpnService 内嵌守护库）
      └───────────────────────┴──────────────┘
```

### 5.1 进程与目录

```text
meshlink/                         ← 仓库根 = workspace 根，不放任何业务代码
├── Cargo.toml                    Cargo workspace：crates/*；exclude apps/*（各自独立 lockfile）
├── pnpm-workspace.yaml           pnpm workspace：apps/* + packages/*
├── package.json                  只放 workspace 级脚本（dev / build / lint），转发到 apps/*
├── apps/
│   ├── desktop/                  ★ 桌面端 Tauri 项目（从提交 7d4e77a 恢复）
│   │   ├── package.json / vite.config.ts / index.html / tsconfig*.json
│   │   ├── src/                  前端：Vue 3 + vue-router + pinia + Naive UI 按需引入
│   │   ├── src-tauri/            Tauri 后端（非特权）：连守护进程、托盘、自启、提权拉起
│   │   └── capabilities/
│   └── android/                  P6 才新建：安卓 Tauri 项目（VpnService 插件、前台服务、内嵌守护库）
├── packages/                     P6 才出现：packages/ui 放两个 App 共用的页面 / 路由 / store
├── crates/
│   ├── meshlink-core/            库
│   │   └── src/
│   │       ├── link/             现有链路层，多连接化（见 6.2）
│   │       ├── mesh/             ★ 设备表 · VIP 路由 · IP 隧道 · 流类型标记
│   │       ├── tun/              ★ 虚拟网卡抽象：PacketIo trait + tun-rs 实现 + 内存实现
│   │       ├── router/           ★ 系统路由 / 主机路由（route_manager）· 冲突检测
│   │       ├── api/              ★ 本地 API 的类型与编解码（守护进程、CLI、Tauri 后端共用）
│   │       └── …                 现有 auth / quic / proto / stun / tunnel / firewall
│   ├── meshlink-daemon/          ★ meshlinkd：持有 mesh + tun + api，特权
│   ├── meshlink-cli/             ★ meshlink：join / status / devices / ping，走本地 API
│   └── meshlink-server/          会合 + 中继 + 目录 + VIP
├── scripts/                      smoke-test.ps1 改成驱动 meshlinkd
└── docs/
```

桌面端和安卓端是**两个独立的 Tauri 项目**，不是一个项目加 `gen/android`：两边的特权模型完全不同
（桌面端不提权、指挥守护进程；安卓端在 VpnService 里内嵌守护库），依赖的 Tauri 插件也互不重叠，
分开后 Rust 侧不用满篇 `#[cfg(mobile)]`。共用的只有 `crates/` 里的库和（P6 起）`packages/ui`。

`meshlink-node` 退役：它的功能被 `meshlinkd` + `meshlink` CLI 取代，端口转发 `--listen/--target` 作为 CLI 的
`forward` 子命令保留（协议里给隧道流加了类型标记，功能不丢）。

---

## 6. 关键设计

### 6.1 服务端：节点目录 + 虚拟 IP（P1）

* 注册 `/R3 <房间号> <id> <别名> <候选> <标志>`；回执 `/Y <公网映射> <虚拟IP> <其它端口…>`。
* 每秒向每个成员推**全部**其他成员：沿用 `/P` 的形状，扩成 `/P <id> <vip> <公网> <候选> <标志> <中继端口> <别名>`。
  一个成员一条报文（成员多了也不怕 UDP 分片）。30 秒没注册算离线，5 分钟清出成员表。
* **别名的编码**：现有解析把字节按 Latin-1 转字符、按空白切字段，中文别名会乱码、带空格会顶掉后面的字段。
  别名统一 UTF-8 → base64url 后放在**最后一个**字段；解析改成 `from_utf8_lossy`。
* **活跃与清理是两个窗口**：最近 30 秒注册/活跃的成员算在线，出现在每秒的 `/P` 推送里；
  不活跃的成员保留在成员表里 5 分钟（虚拟 IP 映射不变，重启回来还是同一个 IP），但不再推送。
* 虚拟 IP：服务端维护 `(房间, id) → vip` 表，持久化到 `--data-dir` 下的 JSON；新节点取网段里最小的空闲地址。
  默认网段 `100.66.0.0/16`（**我的决定**：避开家里、公司常用的 `10.0.0.0/8`；节点小宝也用这段 CGNAT 保留地址）。
* **中继用固定的一组端口，不再一个端口包打天下**：`--relay` 给一组端口（默认 8 个：`7001` + `7011–7017`），
  服务端对房间内的节点做**边着色**——给每对节点分配其中一个端口，保证**任何一个节点的各条链路端口互不相同**
  （8 个端口够 8 台设备满 mesh；再多时分配不到端口的几对没有中继兜底，只能直连）。端口分配随 `/P` 下发，两端从一开始就向该端口
  发 `/L`，之后再往**同一个**端口发 QUIC——对称 NAT 的映射是按目的地算的，目的地不变映射才不变。
  这样每个 peer 的中继别名地址天然唯一，是 6.2 的前提；防火墙只需多放行 7 个固定端口，不用开动态端口段。

### 6.2 链路层多连接化（P1）—— 交接文档说「基本不动」，实际要动

| 现状 | 问题 | 改法 |
|---|---|---|
| `Switchboard` 路由表按「对端地址」索引，`direct_arm` 全局唯一 | 所有 peer 经同一个中继地址进来，一条链路切直连会把别人的包一起改写 | 中继每对节点一个端口（6.1）保证每个 peer 的别名唯一；去掉全局宽松的 `direct_arm`，**每条链路只认自己 `Punched` 事件拿到的命中地址**，命中时装上「命中地址 → 别名」的改写。不能按对端上报的候选集合匹配：直连后的来源是对称 NAT 给备用通道分配的端口，从不在候选里 |
| 通道操作是整板全局的：`arm_all_lanes` / `disarm_lanes_except` / `close_lanes_except` 分别在切换、回退、`Step::CloseLanes` 里调用 | 链路 A 打洞超时收尾会关掉 B 正在用的通道；A 回退会解除 B 直连通道的武装，B 的 QUIC 包被丢，约 20 秒后静默断开 | **通道归属到 Link**：打开、武装、关闭都只作用于本链路自己的通道；池式打洞成功后保留的 128 条通道（坑 14）乘上链路数，要设全板上限（安卓 fd 有限） |
| `node::connect` 一个 `peer`、一个升级任务、一个 `probe_rx` | 只能连一个对端 | 引入 `LinkManager`：一个 board + 一个 endpoint，**每个 peer 一个 `Link`**（连接 + 升级任务 + 自己的 Punch 密钥）。探测包**先按通道归属和来源 IP 过滤**再交给对应的 `Punch`——`Punch::on_probe` 验签之前就可能消耗重试次数、开新一轮，不能拿别的链路的包去逐个试 |
| `quic::transport_config` 没开数据报 | `datagram_receive_buffer_size` 为 None，`send_datagram` 直接返回 Disabled | 打开数据报接收；MTU 见 6.3 |
| `tunnel::serve` 把认证流、控制流之后的所有流都当 TCP 隧道 | 加不了新流类型 | 协议升到 `meshlink/2`：流 0 认证、流 1 升级控制（不变），之后的流首字节为类型：`0x01` TCP 隧道、`0x02` 保留 |
| 节点 ID 每次随机 | 虚拟 IP 按 ID 分配，重启就换 | 首次运行生成 `node.<16hex>` 持久化到数据目录 |

**P1 的主要工作量和风险在 board 的通道生命周期与改写**，不在协议字段。冒烟用例 3、4 是这块唯一的回归网，
必须最先在新结构上跑绿，再加第 5 个用例（3 节点同房间两两建连、各自独立升级到直连）。

**不动的**：punch 状态机、control 协议、probe 格式、NAT 采样；「地址改写 + 连接不重建」的思路不变，只是安装点从整板改成按链路。

### 6.3 IP 隧道（P2）

* 每个 peer 的 QUIC 连接上用 **QUIC 数据报**承载 IP 包：`[0x02][原始 IP 包]`，不可靠、不排序，和 IP 包语义一致。
* **MTU 动态推导**：`TUN MTU = min(各链路 conn.max_datagram_size()) − 1（类型标记）− 20（余量）`，链路变化时下调。
  不写死数字：quinn 版本或 CID 长度一变，写死的值就会让 TCP 满尺寸段被拒——表现为握手正常、小包通、大段丢。
* 发：TUN 读到包 → 查目的虚拟 IP → 找到 peer 的 `Link` → `send_datagram`；没有链路或离线 → 丢弃（让上层自己重传）。
* 收：数据报 → 校验**源地址等于该 peer 的虚拟 IP**（防欺骗）→ 写 TUN。
* 路由表就是设备表：`vip → peer id`。离线设备不建链路，包丢弃。
* 先用**内存 `PacketIo`**（假网卡）在应用层把闭环跑通，再接真 TUN。

### 6.4 TUN 与系统路由（P3）

* `PacketIo` trait：`recv → Vec<u8>` / `send(Vec<u8>)`。三个实现：`MemoryIo`（测试）、`TunIo`（tun-rs，桌面）、
  安卓通过 `VpnService` 拿 fd 交给 tun-rs 的「直接 fd」模式。
* 建好网卡后：配本机虚拟 IP，MTU 按 6.3 推导，加路由 `100.66.0.0/16 → 本网卡`（只加这一条，不碰默认路由）。
* **主机路由绕过代理**：对每个会合/中继地址、每个 peer 的公网地址，加 `/32` 路由指向**物理网关**，
  让我们的 QUIC 不被代理的 TUN 截走。**切换到直连时要把命中地址也加进去**——对端上报的公网映射是面向会合服务器的，
  命中地址端口可能不同、甚至 IP 不同（多出口 NAT），不加就会被代理截走，表现为验证失败、回退。每 10 秒重算一次（默认网关会变）。
* **虚拟网卡上的入站防火墙**：`firewall.rs` 只放行本程序的入站 UDP。Windows 可能把没有网关的新网卡归为「公用网络」，
  这个配置文件默认拦入站 ICMP 回显——守护进程有管理员权限，建网卡后加一条**只放行虚拟网段 ICMPv4 回显**的规则（真机验证）。
* 冲突检测：查路由表，发往虚拟网段的选中路由不是我们的网卡 → 界面提示「虚拟网段被其他 VPN 占用」。

### 6.5 守护进程与本地 API（P3）

* `meshlinkd` 启动即读数据目录配置（服务器地址、房间口令、节点 ID、别名），没配置就空转等 API。
* 本地 API：TCP `127.0.0.1:<固定端口>`，每行一个 JSON（NDJSON），首行握手带令牌（令牌文件只对安装用户可读）。
  方法：`status` / `join` / `leave` / `devices` / `set_alias` / `forward` / `subscribe`（推送设备上下线、链路直连/中继变化）。
* `meshlink` CLI 与 Tauri 界面都是这个 API 的客户端。安卓进程内直接调库，不走 socket。
* 日志写数据目录，界面可打开。

### 6.6 桌面端如何拿到特权（P4 / P5）

| 平台 | 安装时 | 日常 |
|---|---|---|
| Windows | 安装包（NSIS，perMachine）自带 `wintun.dll` 与 `meshlinkd.exe`；创建「最高权限」计划任务，登录时启动 `meshlinkd`。前提：安装用户是管理员账户 | 界面启动不带 UAC，连 API；守护进程不在就通过计划任务拉起（不弹窗）。**P4 第一天先用真机验证**「非提权进程能 `schtasks /run` 一个最高权限任务」，不成立就把 Windows 服务（B3）提前 |
| macOS | 捆绑 `meshlinkd`，首次启动 `osascript … with administrator privileges` 拉起并注册 LaunchDaemon | LaunchDaemon 开机自启 |
| Linux | 包内 `meshlinkd`，首次 `pkexec` 拉起并写 systemd 单元；NAS 直接 `systemctl enable meshlinkd` | systemd 自启 |

### 6.7 安卓（P6）

* 新建 `apps/android/` Tauri 项目，`tauri android init` 生成 `apps/android/src-tauri/gen/android`；写一个本地 Tauri 移动插件（Kotlin）：
  `VpnService` 子类 + 前台服务通知，`establish()` 拿到 fd 后交给 Rust（tun-rs 直接 fd 模式），并对 meshlink 自己的 UDP socket 调 `protect()`。
* 界面复用：P6 开始时把桌面端 `src/` 里与平台无关的页面、路由、store 抽到 `packages/ui`，两个 App 的 `src/main.ts`
  只是挂载点，桌面专属入口（托盘、自启）留在 `apps/desktop`。现在不提前拆，但 P4 写桌面端时就按「页面不假设平台」组织。
* 与代理类 VPN 互斥：Android 只允许一个 VPN。界面在接入前明示。

### 6.8 界面（P4）

* 首次启动：加入向导（服务器地址、房间口令、别名）→ 生成节点 ID → 连上。
* 主界面：设备列表，IP / 别名切换，在线 / 离线，每台的链路状态（直连 / 中继 / 连接中），本机虚拟 IP 与网络名。
* 托盘：状态、复制虚拟 IP、打开主界面、退出。
* 样式：Naive UI 默认主题，简约、克制，不放解释文案。

---

## 7. 分阶段与验收

| 阶段 | 内容 | 验收（每阶段都要能跑） |
|---|---|---|
| **P0 仓库重组** | 撤销 `66ed3f9`（恢复 `7d4e77a` 的 `apps/desktop/` 脚手架与文档改动，含根 workspace `exclude`）；根加 `pnpm-workspace.yaml` 与 workspace 级 `package.json`；全家桶 + Naive UI 按需引入；CI 加一个桌面端 job；文档路径更新；冒烟脚本收尾改成杀**进程树**（本机 `python` 是 mise shim，现在每跑一次就泄漏一个回显服务进程） | `pnpm build`、`cargo test`、`cargo clippy --workspace`、4 个冒烟用例全绿 |
| **P1 协议 v2** | 6.1 + 6.2；部署侧一起改：服务端加 `--data-dir` 与中继端口组；`docker-compose.yml` 加数据卷（`/var/lib/meshlink`）与新端口；systemd 那套文件同步端口组；线上重新部署：放行 7011–7017/udp → `docker compose up -d --build` | 冒烟新增：3 节点同房间两两建连、各自独立升级到直连；原 4 条用例迁移后通过；**真机上先验「经中继建连」**（冒烟全在 127.0.0.1，测不出 NAT 问题） |
| **P2 IP 隧道** | 6.3，内存网卡 | 单测：路由、防欺骗；集成：两个内存节点经 IP 隧道交换 ICMP echo |
| **P3 守护进程 + Windows TUN** | 6.4 + 6.5，WinTun 随包，主机路由 | 本机两个 `meshlinkd`（两个虚拟 IP）互 ping；两台真机互 ping、`mstsc` 可登 |
| **P4 桌面端** | 6.8，Windows 提权链路（6.6） | Windows 真机：装完登录即在线，无 UAC 弹窗 |
| **P5 macOS / Linux** | 6.6 的两行、tun-rs 两套实现、systemd/LaunchDaemon | 你在 Mac / FnOS 上按文档走一遍 |
| **P6 安卓** | 6.7：新建 `apps/android/`、抽 `packages/ui`、补 NDK + Rust target | 手机与 PC 互 ping；杀掉后台再打开仍在网 |
| **P7 收尾** | 代理共存检测提示、README/HANDOFF/architecture 重写、发版打包 | 文档与实际一致 |

服务端重新部署在 P1 结束后做一次（协议变了，且要先放行新的中继端口），由执行者通过 SSH 完成（沿用 `scripts/remote.py` 的 paramiko 方式，密码走环境变量）。

---

## 8. 风险

| 风险 | 应对 |
|---|---|
| 多 peer 同时打洞分散 NAT 映射，成功率下降 | 每对链路的打洞预算独立；链路建立错峰（随机延迟 0–3 秒）；失败就停在中继，如实显示 |
| board 多链路化：通道生命周期、按链路改写 | 冒烟用例 3、4 先在新结构上跑绿，再加 3 节点用例；全板通道数设上限 |
| 线上防火墙只放行了 3 个 UDP 端口 | 新的中继端口组（默认再加 7 个）必须先放行，否则经中继建连全断（已授权执行者放行） |
| 代理的 TUN 用严格路由（WFP）劫持全部流量，主机路由失效 | 检测到就提示用户在代理里把网段与服务器 IP 加排除；不自动改代理配置 |
| 安卓系统杀后台 | 前台服务 + 通知；文档说明电池优化白名单 |
| macOS 提权体验（每次输密码） | v1 接受；B3 阶段走 Developer ID + NetworkExtension 免 root |
| 数据报负载余量只有 1 字节 | MTU 从 `max_datagram_size()` 推导并留 20 字节余量；实测吞吐不够再做隧道层分片 |
| 新网卡被 Windows 归为「公用网络」，拦入站 ping | 守护进程加限定虚拟网段的 ICMPv4 回显放行规则；P3 真机验证 |
| `wintun.dll` 再分发许可 | 执行者核实 WinTun 许可条款，不能随包再分发改用 wireguard-nt |
| 旧 CLI 节点与新协议不互通 | 可接受：自己的设备一起升级；ALPN 升为 `meshlink/2` |

---

## 9. 留给执行者的

* 具体报文字段、API 的 JSON 结构、数据目录里文件的格式。
* `LinkManager` 内部探测队列的具体分发实现（约束见 6.2：先按通道归属和来源 IP 过滤）。
* 内存网卡的测试写法、冒烟脚本的改造方式。
* 路由操作在各平台的命令与权限细节，主机路由重算的触发条件。
* 界面视觉细节（遵循 AGENTS.md 前端原则）。
* WinTun 的版本与许可核实；NDK 的安装步骤；Tauri 移动插件的 Kotlin 代码组织。
* macOS / Linux 上的提权细节；边着色的具体算法。
