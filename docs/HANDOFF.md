# 交接文档：现状与下一步

> 给下一个执行者。写的是**当前仓库里真实的状态**，不是计划。
> 计划与规格在 `docs/superpowers/`（历史依据）；架构细节在 [architecture.md](architecture.md)；
> 部署与验收在 [deploy.md](deploy.md)。

---

## 1. 现在到哪了

按阶段（计划里的 P0–P7）：

| 阶段 | 内容 | 状态 |
|---|---|---|
| P0 | 仓库重组（workspace、pnpm、前端脚手架、CI） | ✅ |
| P1 | 服务端升级成节点目录：虚拟 IP 稳定分配、中继端口组按边着色 | ✅ |
| P1d | 协议 v2 → v5（`/R5` `/U5` `/C` `/Y` `/P`、**注册带挑战应答的证明 —— 设备凭据不再上网**、别名 base64url、ALPN `meshlink/3`） | ✅ |
| P2 | IP 隧道零件：`PacketIo` / 内存网卡、封包与入站校验、MTU 推导、系统路由查询 | ✅ |
| P3 | 虚拟网卡（tun-rs）、主机路由、守护进程 `meshlinkd`（含组网接线）、本地 NDJSON API、CLI `meshlink` | ✅ |
| P4 | 桌面端：`@meshlink/ui` 界面层 + Tauri 后端命令 | ✅ **41 个命令**都实现了（账号 / 组网 / 诊断 / 转发 / 串流远程桌面 / 自动更新 / 开机自启）：`get_status` / `get_devices` / `login` / `register` / `logout` / `account` / `rename_device` / `remove_device` / `join` / `leave` / `set_alias` / `start_daemon` / `ensure_firewall` / `doctor` / `support_bundle` / `speed_test` / `networks` / `create_network` / `join_network` / `leave_network` / `switch_network` / **`switch_to_personal_room`** / `list_forwards` / `add_forward` / `remove_forward` / `remote_desktop_*`（10 个）/ `check_update` / `download_update` / `install_update` / `app_version` / **`autostart_status`** / **`autostart_set`**）；安装包**也会**把守护进程装成开机自启的 Windows 服务（`apps/desktop/src-tauri/windows/hooks.nsh`）。**2026-12-01 补**：桌面端 **GUI 也能开机自启**了（官方 `tauri-plugin-autostart`；「我的」页有开关，自启启动时**只进托盘、不弹主窗口**；与守护进程的服务自启是两套）。⚠️ 剩下：**真机安装没验过** |
| P5 | 安卓：Tauri 工程 + VpnService 插件（prepare / establish / protect）+ 内嵌守护逻辑 | ✅ 插件通了，**内嵌守护逻辑也做了**（`apps/android/src-tauri/src/state.rs`：`link::Manager` + `mesh::Mesh` + `TunIo::from_fd` + `protect()`）；board 的 fd hook 也做了（`crates/meshlink-core/src/link/board.rs` 的 `set_fd_hook`）。**2026-11-27 补**：**共享网络**（六个网络命令，与桌面对齐）、**局域网候选**（Kotlin 侧 `NetworkInterface` 枚举）、**建网卡后补跑 protect**、**开池不阻塞整板**（见 §4.5·四）。⚠️ 剩下：**真机 / 两台设备之间**的组网验证 |
| P6 | macOS / Linux 打包与部署 | ⚠️ **桌面端三个平台的打包都配好了**（2026-11-27）：按平台的打包目标写在 `apps/desktop/src-tauri/tauri.windows.conf.json`（nsis）/ `tauri.macos.conf.json`（dmg + app）/ `tauri.linux.conf.json`（deb + appimage）—— Tauri v2 会把平台专属配置**合并**进主配置（RFC 7396）；发版流水线的 matrix 也扩到三平台。Linux / macOS 的**守护进程**部署倒是有现成的（`packaging/linux/meshlinkd.service`、`packaging/macos/cn.meshlink.daemon.plist`）。**2026-11-29 补**：流水线搬到公开仓库 `xinggaoya/meshlink-build`（私有仓库的 Actions 额度不够），安卓 APK 也改成在 CI 里打。**2026-11-30 补**：**Linux deb 在真机装过**——`/usr/bin/meshlinkd` + `/lib/systemd/system/meshlinkd.service` + `postinst` 随包安装，装完服务自启、桌面端能连上（见 §4.5·七 第 13 条）。⚠️ 剩下：**Windows / macOS 的包没在真机上装过**、macOS 的包**未签名**、macOS 免 root |
| P7 | 文档 + 发版流水线 | ✅（流水线补上「编译 meshlinkd → 下载 WinTun → 准备 resources」与 fmt/clippy/test 检查；桌面端**三平台各打各的**（见 P6）；文档全部改成**真实状态**）。**2026-11-29**：私有仓库的 `.github/workflows` **删空了** —— 质量门与产物构建都搬到公开仓库 [`xinggaoya/meshlink-build`](https://github.com/xinggaoya/meshlink-build)（那边只有 workflow，用只读令牌检出本仓库；公开仓库的 runner 不要钱）。本仓库用 `scripts/ci.ps1`（门禁）与 `scripts/publish-release.ps1`（发版）把活发过去 |
| P8 | **前端界面层重构**（移动优先 + 桌面扩展） | ✅ 页面全部重做：设备列表 / 设备详情 / 远程协助 / 我的 / 登录；底部 Tab 栏（宽屏变左侧栏）；设计 token 与内联 SVG 图标；端口转发第一次露到界面上（见 §1.1） |
| P9 | **品牌与桌面标题栏** | ✅ 标识（中心枢纽）、各平台名称与标题、桌面端自定义标题栏（无系统装饰）、各平台应用图标重新生成（见 [brand.md](brand.md)） |
| P10 | **账号体系**（账号 API + 设备凭据 + 组号派生） | ✅ 服务端有账号 API（TLS + 挑战应答，`crates/meshlink-server/src/api.rs`）；客户端登录后拿凭据，组号由 `room_key + account_id` 派生（`derive_room_id`）。**房间口令模式已经去掉了**（服务端会拒掉没有账号的注册） |
| P11a | **深色模式** | ✅ 「我的」页一键切（浅色 / 深色 / 跟随系统，记在 `localStorage`）；浅色 / 深色两套令牌的**关键颜色组合都过了 WCAG 对比度检查**（`packages/ui/src/styles/__tests__/tokens.spec.ts` 钉住）。顺手修了浅色主题里 success / warning / danger 在浅底上不到 3:1 的老问题 |
| P11 | **可观测性与诊断** | ✅ 链路的延迟 / 收发字节（`LinkInfo` → `api::Device` → 界面）；`meshlink doctor` 与界面「诊断」页：八项逐项给结论与下一步该做什么（`crates/meshlink-daemon/src/doctor.rs`）；**支持包**：`meshlink support-bundle` 与界面「导出支持包」把体检报告 + 设备 + 状态 + 配置 + 日志打成一包 zip（`crates/meshlink-daemon/src/support.rs`，**已脱敏**） |
| P11b | **名字解析（MagicDNS）** | ✅ 守护进程里起一个本机 DNS 应答器（127.0.0.1:53，抢不到就退 5354），把**别名 / 节点 ID** 解析成虚拟 IP，并把虚拟网卡的 DNS 指过去（Windows `netsh` / Linux `resolvectl` / macOS `networksetup`）；中文别名按 **Punycode** 匹配（`crates/meshlink-core/src/dns.rs`）。`meshlink resolve <名字>` 可查 |
| P12a | **测速** | ✅ `meshlink speedtest <节点 ID>` 与设备详情页的「测速」按钮；测速流（流类型 `0x03`）走同一条 QUIC 连接，对端**只收字节、不连任何目标**（所以不经过入站隧道策略） |
| P12c | **NAT 画像进体检** | ✅ `Manager::nat_behavior()`（`crates/meshlink-core/src/link/manager.rs`）+ 体检的「NAT 画像」一项（`crates/meshlink-daemon/src/doctor.rs`）：锥形 / 对称 / 未知三态；全中继时链路那项的提示也会更具体（点名是对称 NAT 的锅）。**对称 NAT 的根治结论**：协议层面做不到（见 §2 第 5 条） |
| P12b | **共享网络**（把设备分给多个人） | ✅ 服务端有「网络 + 成员 + 加入口令」（`crates/meshlink-server/src/account.rs` 的 `Network`）；组号按**网络**派生（`derive_room_id(room_key, network_id)`，不是按账号）；会合层一个房间可以有多个成员账号（`room_exists` / `account_of_device_in_room`）；CLI `networks` / `network-create` / `network-join` / `network-leave` / `network-switch`；界面「我的 → 共享网络」。**不用密码就能换网络**（设备凭据已经存着了，换网络 = 换房间密钥 + 重建链路层）。**2026-11-27 修**：① **登录默认进个人房间**（不再自动跳进第一个共享网络）；② **安卓端也支持**共享网络（以前只桌面端有）；③ **能切回个人房间**（`own_room_key` 一直保留着）；④ **共享网络里看得到全网的设备**（查 `/api/networks/devices`，不是只查本账号）；⑤ **登录不再发空串的 `network_id`**（以前桌面端每次登录都报「参数不合法：没有这个共享网络（）」，见 §4.5·三 第 84 条） |
| P12 | **协议 v5 挑战应答 + 路径状态机收敛** | ✅ 会合报文不再带设备凭据（协议 v5，见 §4.5·一）；直连回退后**还能再切**，且不会反复试同一条坏路（`link/upgrade.rs` 的 `SwitchCoord::on_rollback`，见 §4.5 第 47–49 条） |
| P12d | **「在线 + 直连」的矛盾状态**（2026-11-27 修） | ✅ 四处真问题一次性修掉（详见 §4.5 第 74–80 条）：① **多端口注册的挑战风暴**（连上后 45 秒自动离线）；② **在线判定只看远程**（显示「离线 + 直连 + 395 ms」）；③ **房间号推导三处各写一份**（安卓端少了共享网络分支 → 两端不在一个房间）；④ **安卓端丢失局域网候选 + 开池时阻塞整板**（同 Wi-Fi 也连不上） |
| P13 | **跨平台服务化 + Web 控制台**（2026-11-27） | ✅ 服务托管三平台统一：`meshlinkd service install\|uninstall\|start\|stop\|restart\|status` 在 Windows（SCM）/ Linux（systemd）/ macOS（LaunchDaemon）上语义一致（`crates/meshlink-daemon/src/service/`）；CLI 的 `meshlink service …` 把请求**转发给守护进程**执行（特权在守护进程那边，普通用户也能用）；**Web 控制台**是守护进程内置的浏览器界面（`meshlinkd run --web`，默认 `127.0.0.1:47831`），前端在 `apps/web`，与桌面端共用 `@meshlink/ui`；桌面端在 Linux / macOS 上能叫醒守护进程（`systemctl` / `launchctl`）。⚠️ 剩下：**Linux / macOS 桌面端没在真机上装过**、Web 控制台只监听回环 |
| P15 | **串流远程桌面四期**（2026-12-01） | ✅ 光标独立通道（被控端把光标从画面剥离单独发，主控端本地预测 + 远端校正）、分辨率体系（策略归一化 + 档位吸附 + 显示适配）、界面重构（悬浮设置面板 / 会话信息面板 / 精简工具栏 / 全屏修整 / 全局快捷键）、自适应画质（先降码率后降分辨率，自动升回）。设计与计划在 `docs/superpowers/specs/2026-12-01-remote-desktop-v4-design.md` 与 `docs/superpowers/plans/2026-12-01-remote-desktop-v4-stage-*.md`；已知限制见 §2 第 7·十 条。**2026-12-01 补**：**本地离线双节点闭环已实测通过**（会合服务器不可达时，本机起会合服务器 + 两个守护进程，见 §5.2·二），实测揪出并修掉**四处真缺陷**（光标形状位图每帧重发 / Web 控制台接口端口写死 / 反馈帧被 422 拒掉 / 界面刷新后会话不回收）。**跨公网链路本身已验通**（会合走 UDP；与 `host-c` 打洞成功、切直连、RTT 41 ms，见 §5.2·三）。**2026-12-02 本轮**：按用户反馈的「卡顿 / 许多功能不可用 / 花屏 / 偏色 / 操作不流畅」做了系统性排查，
**改了 12 处根因**（丢帧不补 IDR、队列太浅、DXGI 枚举失败直接杀会话、帧延时基准错、
视频负载加序号前端没跟上、解码器重配竞态、会话不释放、归因误判触发降质、标点键、快捷键漏键、
滚轮风暴、色彩矩阵）—— 详见 **§4.7·九**。**本地闭环实测**：七项全过、丢帧 0、
分辨率回执 16 ms、往返延迟中位 2 ms、画面 100% 非黑且 1600+ 种颜色（无花屏）。
⚠️ 剩下：**真机双节点闭环还没验** —— 串流握手被**旧构建对端**拆掉（`early eof`），对端升级到新构建即可开测（新安装包要装到被控端那台机器上） |
| P14 | **公开构建仓库 + 跨平台自动更新**（2026-11-29） | ✅ 产物构建与质量门搬到公开仓库 [`xinggaoya/meshlink-build`](https://github.com/xinggaoya/meshlink-build)（**只有 workflow、无源码**，用只读令牌检出本仓库）；安卓 APK 也在 CI 里打（`scripts/ci/build-android.sh`）。**自动更新**：桌面端与安卓端启动后静默查版本 → 下载 → 「我的」页给一个「安装」入口，**用户在系统安装器里点下一步**（不做静默替换、不做代码签名，只校验 sha256）。共享逻辑在 `crates/meshlink-core/src/updater.rs`，版本清单是公开仓库 Release 里的 `manifest.json`。**2026-12-01 修了「装」这一步**（Windows 弹 UAC 提权、Linux 找得到安装器、AppImage 覆盖自己；代码在 `apps/desktop/src-tauri/src/install.rs` + `src/elevate.rs`）。⚠️ 剩下：**整个流程还没在真机上走一遍**（清单地址、下载、安装都只验到编译与单测）；~~公开仓库的令牌~~ 已完成（源码仓库公开后直接检出，`MESHLINK_SOURCE_TOKEN` 已删除） |

**已经跑通的链路**（本机实测，见 §5）：

```text
meshlink-server  ← /R5 /U5 /C /Y /P  →  两个 meshlinkd
     ↑                                        ↓
  虚拟 IP 分配（100.66.0.1 / 100.66.0.2）    中继建连 → 后台打洞 → 直连
```

两端 `meshlink devices` 能互相看到，`链路` 一栏显示「直连」。

> **设备怎么进组**：靠**账号**（注册 / 登录），不靠房间口令。
> 同一个账号下的设备在同一个组里；组号由账号派生（`room_key + account_id`），
> 不用手填。会合端口默认按账号地址推导（同一主机 + 7000），
> 自建服务器改了会合端口时用 `meshlinkd run --server <地址>` 覆盖。
>
> **共享网络**（2026-11-27）：要「把设备分给多个人各管各的」时，
> 每个人用自己的账号加入**同一个网络**（口令进），
> 组号改成按网络派生（`room_key + network_id`）—— 同一张网里的设备互相可见。
>
> **默认在「个人网络」**（2026-11-27 改）：登录后进的是**账号自己的房间**
> （同账号的设备天然在一起，不需要建任何东西）。
> 共享网络是**额外**的一层，要**显式**切进去
> （新建 / 加入后自动切进去，「回到个人网络」随时切回来）。
> 以前是「登录时自动进第一个共享网络」——
> 于是**已经登录**的其它设备（安卓端、另一台电脑）还留在旧房间里，
> 同账号的设备被拆散（互相看不见、界面全显示离线）。

### 1.1 前端界面层现状（本轮重构）

规格书：`docs/superpowers/specs/2026-11-24-frontend-redesign-design.md`
实现计划：`docs/superpowers/plans/2026-11-24-frontend-redesign.md`

**页面**（都在 `packages/ui/src/pages/`，桌面端与安卓端共用）：

| 路由 | 页面 | 说明 |
|---|---|---|
| `/devices` | `DevicesPage.vue` | 设备按「在线 / 离线」分组、可折叠；筛选（全部 / 仅在线 / 仅离线 / 直连 / 中继） |
| `/devices/:id` | `DeviceDetailPage.vue` | 虚拟 IP、节点 ID、链路状态；改名与移除在**这里**做 |
| `/assist` | `AssistPage.vue` | 远程协助：直连地址（虚拟 IP + 3389/22/5900 一键复制）+ 端口转发规则管理 |
| `/me` | `ProfilePage.vue` | 账号信息、会合服务器与防火墙状态、退出 / 切换账号 |
| `/login` | `LoginPage.vue` | 登录 / 注册（未登录时唯一可达的页面） |

**外壳**：`components/AppShell.vue`（顶栏 + 内容区 + 主导航）+ `components/AppNav.vue`。
同一个 `<nav>` 元素在移动端是**底部 Tab 栏**，≥1024px 变**左侧栏**；
设备列表在宽屏下变两列卡片。

**设计系统**：`styles/tokens.css`（唯一来源）+ `styles/theme.ts`（Naive 覆盖）。
图标走内联 SVG（`components/AppIcon.vue` + `components/icons.ts`），**不引第三方图标库**。

**端口转发第一次露到界面上**：

- 守护进程的 NDJSON API 早就支持 `forward` / `forward_list` / `forward_remove`，
  本轮补上 Tauri 命令层（`list_forwards` / `add_forward` / `remove_forward`，
  纯转发给守护进程）与前端桥接；
- **安卓端不做端口转发**（`Bridge.capabilities.portForwarding = false`）：
  安卓没有守护进程，也就没有转发表与端口监听器；复用守护进程的 `Forwarder`
  要把整个 `meshlink-daemon` 拉进 APK，或者把 658 行的 `forward.rs` 搬进
  `meshlink-core` 重构错误类型 —— 都超出「前端重构」的范围；
- 安卓端的「远程协助」= 直连地址那一段（虚拟 IP + 常用端口），
  这本来就是 meshlink 的核心用法。

**已知问题（跟前端无关，但挡着安卓端做端口转发）**：

> `meshlink-daemon` 目前**编译不过 Linux / macOS / Android** ——
> `crates/meshlink-daemon/src/service.rs` 里的 `windows_service::Error`
> 没有 `#[cfg(target_os = "windows")]` 门禁，而 `windows-service` 只在
> `[target.'cfg(windows)'.dependencies]` 里。要复用 `Forwarder` 得先修这个。

### 1.2 IPv6 直连现状（2026-11-24 实施）

**已做完**：

- 链路层多一条**常驻的 IPv6 通道**（v6-only、不可关闭、不占备用通道的名额）；
- 候选分两族：IPv4 带打洞 socket 的端口，IPv6 带 **IPv6 通道**的端口；
- 升级任务里 **IPv6 互探与 IPv4 打洞并行**，IPv6 优先（IPv6 命中覆盖 IPv4 命中）；
- 路径族一路带到本地 API 的 `Device.path_family` 与设备详情页（「直连（IPv6）」）；
- 桌面端给对端的 IPv6 地址加 `/128` 主机路由（绕开代理 TUN）；
- 守护进程与安卓端默认启用 IPv6 通道（`bind_v6 = "[::]:0"`）。

**没做 / 有限制**：

- **服务端、会合、中继协议一行没改**（服务器是纯 IPv4 的，IPv6 候选由服务器原样转发）；
- **虚拟网络仍是 IPv4**（`100.66.0.0/16`），IPv6 只用在底层传输；
- **IPv6 上线上最长约 1406 字节**（quinn 的 1340 + 开销）。路径 MTU 更小的网络
  （部分蜂窝网）用不上 IPv6 直连 —— 表现是验证超时后**自动退回 IPv4**；
- **安卓端没有 IPv6 主机路由**（安卓的 TUN 只管 IPv4）；桌面端有；
- **IPv6 直连的真机验证：做了，结果是「不通」**（2026-11-25，见下）。

**2026-11-25 真机实测（HOME-PC ↔ 小米 14 Ultra）**：

本机与安卓端都有公网 IPv6，但 **IPv6 互探双向都为零**：本机向安卓端报的 3 个
IPv6 候选发了 60 个探测包，**一个回应都没有**；安卓端的探测包也**一个都没收到**
（埋点计数：`收到对端探测 0 次、收到回应 0 次`，见 §4.5 第 42 条）。

现场排除掉的可能：

| 怀疑 | 结论 |
|---|---|
| 本机没开 IPv6 通道 / 候选没上报 | 否：通道在（`[::]:端口`），候选已上报 2 个 IPv6 |
| 防火墙拦了入站 | 否：按程序放行的规则在，路由也在 |
| 对端没上报 IPv6 | 否：安卓端报了 3 个（都带 IPv6 通道端口） |
| 判定逻辑太严 | 否：连包都没收到，判定逻辑还没轮到上场 |
| **网络不通** | **是**：本机（电信 IPv6）到中国移动 IPv6 地址空间整体不通（`nslookup 2409:8080:381e:e301::1:14` 超时，而联通 `240c::6666`、电信 `2408:8001` 都通）；安卓端 3 个候选里另外两个（`2001:db8:2:…`、`2001:db8:3:…`）traceroute 出网关即无响应，疑似旧网络的残留地址 |

⇒ **IPv6 直连能不能成，看的是「两边的 IPv6 在网络上是否互相可达」**，
不是代码。同运营商、双方 IPv6 都可达时才能验出 IPv6 直连；
否则自动退回 IPv4（两端都是对称 NAT 时 IPv4 也难，参见 §2 第 5 条）。

### 1.3 品牌与桌面标题栏

安卓端顺带做了两件事：

- **禁用双指缩放**（`user-scalable=no`）—— 这是 App 不是网页；
- **沉浸式（edge-to-edge）**：状态栏与导航栏透明、内容画到它们下面，
  安全区由网页的 `env(safe-area-inset-*)` 让开。
  状态栏图标固定成深色（界面永远是浅色的，跟系统主题走会看不清）。
  **顶部标题栏要留出 `env(safe-area-inset-top)`**，否则标题会被状态栏压住。

品牌、标识、各平台名称与标题：**[brand.md](brand.md)**。

要点：

- 标识是「中心枢纽」（一个中心节点连着三台设备）—— 选它的唯一理由是
  **16px 下还认得出来**；候选对照表在 `assets/brand/preview.html`；
- 标识只画了三份源：`assets/brand/meshlink-{icon,mark,monochrome}.svg`
  与 `packages/ui/src/components/BrandMark.vue`（界面里的内联 SVG）；
- 产品名只有一个来源：`packages/ui/src/brand.ts` 的 `BRAND_NAME`；
- **桌面端窗口没有系统装饰**（`tauri.conf.json` 的 `decorations: false`），
  标题栏是前端画的（`apps/desktop/src/components/TitleBar.vue`）；
  标题栏组件由桌面端自己提供（`createApp(bridge, { titleBar })`），
  安卓端不传 —— 界面层只负责把它渲染在内容区上面；
- 窗口按钮拖拽区**不能**加在按钮的祖先上（点按钮会变成拖窗口）；
- **窗口按钮要有权限**：`core:window:default` 只给只读查询，不含
  `minimize` / `toggle-maximize` / `close` / `hide` / `start-dragging` ——
  不在 `capabilities/default.json` 里显式加，按钮点了没反应**且不报错**；
- 窗口默认 1120×720、最小 1024×640（最小值不能低于布局断点 1024，
  否则桌面窗口会退化成移动端的底部 Tab 栏）。

**还差什么**（下一节的逐条清单）：

- **桌面端安装包还没在真机上装过**：流水线保证包里有两个二进制，但开机自启要真机验；
- 桌面端 mac / linux 打包：**配置好了**（2026-11-27），但**没在真机上装过**；macOS 免 root（NetworkExtension）还没做；
- macOS 的入站防火墙放行（Linux 已经做了：ufw / firewalld / iptables）→ macOS 上打洞可能一直走中继；
- macOS 上**发往本机协议栈**的虚拟网段流量（文件共享等）仍要手工放行（pf 规则；程序不碰 `pf.conf`）；
- ~~IP 分片 / PMTUD~~：**PMTUD 已经做了**（2026-11-26）；没做的是 mesh 层自己分片（没必要，协议栈会分）；
- 对称 NAT：让对端上报自己的真实地址（省掉「窄兜底」）；
- 通道上限按链路数收窄（现在是全板共享的 512）；
- ~~共享网络~~：**已经做了**（2026-11-27，见 §1 的 P12b）；**安卓端也做了**
  （2026-11-27 修，见 §4.5·二）；剩下的是 iOS。

**已经做完的（别再当成缺口）**：

- ~~开源前的 git 历史清理~~ ✅ **已完成**：当前文件已清理为示例值、第三方产品分析记录已删除；
  公开历史已重建为单一初始提交（旧历史只留在本地备份分支 `backup/pre-open-source`，不进入公开仓库）；
  预防工具是 `scripts/check-personal-data.mjs`（见 §5.4·一）。
- 端口转发：`forward add` / `forward_list` / `forward_remove`
  （监听与调度在 `crates/meshlink-daemon/src/forward.rs`，字节搬运在 `crates/meshlink-core/src/tunnel.rs`）；
- 共享网络：`networks` / `network-create` / `network-join` / `network-leave` / `network-switch`
  （服务端数据模型在 `crates/meshlink-server/src/account.rs`，界面在「我的 → 共享网络」）；
  **2026-11-27 补**：「回到个人网络」（`own_room_key`）+ **安卓端**也能用
  （`apps/android/src-tauri/src/commands.rs` 的六个网络命令）；
- 桌面端 6 个 Tauri 后端命令（`apps/desktop/src-tauri/src/commands.rs`）；
- 安装包把守护进程装成**开机自启的 Windows 服务**（`apps/desktop/src-tauri/windows/hooks.nsh`）；
- 安卓端内嵌守护逻辑（`apps/android/src-tauri/src/state.rs`）+ board 的 fd hook
  （`crates/meshlink-core/src/link/board.rs` 的 `set_fd_hook`）；
- 冒烟脚本的端口参数化（基址 17100，`$env:MESHLINK_SMOKE_BASE` 可改）。

---

## 2. 未完成项与入口文件

| # | 要做的事 | 入口文件 | 说明 |
|---|---|---|---|
| 1 | **桌面端安装包的真机验证** | 公开仓库的 `build-release.yml`（desktop job）、`apps/desktop/src-tauri/windows/hooks.nsh` | 流水线现在会：编译 `meshlinkd` → 下载 `wintun.dll` → 复制进 `src-tauri/resources/` → 打安装包。**但没有**验证过真机安装：装完 → 重启 → 查 `sc query meshlinkd` 与 `meshlink status` |
| 2 | ~~**桌面端 mac / linux 打包**~~ ✅ **配置好了** | `apps/desktop/src-tauri/tauri.windows.conf.json` / `tauri.macos.conf.json` / `tauri.linux.conf.json`、公开仓库的 `build-release.yml`（matrix） | 2026-11-27：Tauri v2 会按平台合并 `tauri.<平台>.conf.json`（RFC 7396），所以三个平台各打各的（nsis / dmg+app / deb+appimage）。资源准备脚本（`prepare-resources.mjs`）也改成**按平台要文件**：Windows 要 WinTun 驱动与官方许可，macOS / Linux 只要守护进程（那边的虚拟网卡是系统自带的）。⚠️ **没在真机上装过**；macOS 的包**未签名**（首次打开要右键 → 打开）；macOS 免 root 还要做（NetworkExtension，要开发者账号） |
| 3 | **macOS 的入站防火墙放行** | `crates/meshlink-core/src/firewall/macos.rs` | ✅ **打洞那部分做了**（2026-11-26）：用**应用程序防火墙**（ALF，`socketfilterfw --add <守护进程路径>`），闭环查-加-再查。**还差的是虚拟网段上的服务**（文件共享、远程桌面）：那是发往**本机协议栈**的流量，ALF 管不着，要靠 `pf` 规则 —— 本程序**不碰 `pf.conf`**（改坏系统的防火墙配置后果太大），只在界面与 `manual_hint()` 里告诉用户去「系统设置 → 网络 → 防火墙」开对应服务 |
| 4 | ~~**IP 分片 / PMTUD**~~ ✅ **PMTUD 已做** | `crates/meshlink-core/src/mesh/ip.rs`（`icmp_frag_needed`）、`crates/meshlink-core/src/mesh/mod.rs`（`send_frag_needed`） | 2026-11-26：超过路径 MTU 的包丢掉时，回一条 ICMP「目的不可达 / 需要分片」（RFC 1191，带下一跳 MTU），**写进本地虚拟网卡** → 本机协议栈把 PMTU 记小、重新分片。不再有「小包能通、大包凭空消失」的黑洞。体检里多一项「路径 MTU」。**没做**的是 mesh 层自己分片（没必要：协议栈会分）。注意：**网卡 MTU 仍是建卡时定死的**（见 §3），窄路径下网卡的 MTU 会偏大，靠 ICMP 兜住 |
| 5 | **对称 NAT 的彻底解法** → **结论：协议层面做不到**（2026-11-27 分析） | `crates/meshlink-core/src/link/punch/`、`crates/meshlink-core/src/link/nat.rs` | 严格对称 NAT 的映射**随目的地变**：A 给 B 发包用的源端口，和 A 给服务器发包用的源端口不同 ⇒ B 的回包从另一个端口来 ⇒ A 的 NAT 按「地址+端口」过滤就丢掉。**让对端上报自己的真实映射地址也救不了**：上报的地址是「到那个目的地的映射」，B 换一个新目的地回复时映射又变了。WebRTC 同样如此 —— 严格对称 NAT **只能用 TURN 中继**。已经做的：① 端口预测（§4.5 第 40 条）+ 池式打洞（128 通道 × 1024 端口）提高命中率；② **体检里的「NAT 画像」一项**（2026-11-27）：直接告诉用户「本机/对端在对称 NAT 后面，直连建不起来是 NAT 的限制，换网络通常能直连」，别让人以为程序有 bug |
| 5·一 | **「两端都对称」的直连在 NAT 层面就很难**（2026-11-25 分析） | 同上 | ① 映射端口**随目的地变** → 池发出去的包打在锚点「对服务器」的映射端口上，锚点的 NAT 认不出这个源地址，**包直接被丢**；② 要进去得打到锚点「对池」的映射端口，而那个端口事先谁都不知道；③ 路由器给不同目的地分配端口时**不保证连续**（实测：同一台手机对服务器两个端口的映射是 57675 / 59165，**不连续**）→ 端口预测也救不了。**结论：两端都是严格对称 NAT 时，没有中继就没有直连**（这也是 WebRTC 为什么要 TURN）。**实用的解法**：① 让两端中至少有一端落在**锥形 NAT** 的网络里（实测： MINI 那侧是锥形，所以 MINI↔本机、MINI↔安卓都直连；本机↔安卓两边都对称，就不通）；② 走 IPv6（前提是两边 IPv6 在网络上互相可达）。 |
| 6 | ~~**通道上限按链路数收窄**~~ ✅ **已做** | `crates/meshlink-core/src/link/board.rs`（`remaining_lanes`）、`crates/meshlink-core/src/link/upgrade.rs`（`narrow_budget`） | 2026-11-27：板还是**全设备共享**的 512 条，但**每条链路开池之前**先看板上还剩多少（`remaining_lanes()`），把本机报的池大小收窄到剩的额度。池大小是**两端取小**（`Budget::merge`）—— 本机报小一点，协商出来就是小的那（两端一致，不会对不上）。至少留 1 条（一条都开不了就回退普通打洞） |
| 7 | ~~**共享网络**~~ ✅ **已做** | `crates/meshlink-server/src/account.rs`（`Network` / `create_network` / `join_network` / `leave_network`）、`crates/meshlink-core/src/api/account.rs`（`AccountNetwork`） | 2026-11-27：一个网络多个人加入，各人的设备在同一张网里互相可见。组号按**网络**派生（`derive_room_id(room_key, network_id)`）；换网络**不用密码**（设备凭据存着，换房间密钥 + 重建链路层即可）。⚠️ **加入口令对所有成员可见**（靠口令进网络，不是靠权限）—— 想收紧权限得另做一套邀请机制 |
| 7·一 | **iOS / macOS 免 root** | 无（未开工） | iOS 要 NetworkExtension；macOS 要 `meshlinkd` 免 root 装系统扩展。**账号体系**（注册 / 登录 / 设备列表 / 凭据）与 **MagicDNS**（名字 → 虚拟 IP，见 §1 的 P11b）都已做完 |
| 7·二 | ~~**开源前的 git 历史清理**~~ ✅ **已完成** | `scripts/check-personal-data.mjs` | 当前文件里的个人服务器 IP / 住宅公网 IP / IPv6 地址 / 主机名 / 域名**已清理为示例值**，第三方产品分析记录**已删除**；**公开历史已重建为单一初始提交**（旧历史只留在本地备份分支 `backup/pre-open-source`，不进入公开仓库）。**预防**工具：`scripts/check-personal-data.mjs`（查当前文件 / `--history` 查历史；查什么由本地清单 `.personal-data.local.json` 决定，脚本里不内置任何人的 IP） |
| 7·三 | **Web 控制台的边界**（2026-11-27 留下的） | `crates/meshlink-core/src/api/web.rs`、`apps/web/src/bridge.ts` | ① **只监听回环**（`127.0.0.1:47831`）——要做远程访问得另加鉴权；② **令牌走 URL 查询参数**（浏览器的 `EventSource` 不能带自定义头，事件流只能这么带）——地址栏里会留痕（前端取完就抹掉，存 sessionStorage）；③ **一个令牌 = 整台机器的控制权**，别在共享机器上开着它 |
| 7·五 | **串流远程桌面：真机验证与已知限制**（2026-11-28） | `docs/superpowers/specs/2026-11-28-remote-desktop-design.md`、`apps/desktop/src-tauri/src/desktop_host/` | 流量跑在**现有 QUIC 链路**的新流类型（`0x04`）上，中继↔直连换路对会话透明。Windows / Linux / macOS 桌面端**可被控**，安卓与 Web 控制台**只能看**。**已知限制**：① **被控端必须开着桌面端**（守护进程在 Session 0 / 无图形会话，抓不到交互桌面的屏）；② **macOS / Linux 的抓屏与注入还没在真机验证过**（本机只有 Windows；交叉检查被 tauri 的系统依赖挡住）；③ **Linux Wayland 还没接**（要 portal 授权 + uinput udev 规则，X11 用的是 `xcap` + `XTest`）；④ macOS 未签名 → TCC「屏幕录制」与「辅助功能」要用户手动勾；⑤ **没有音频 / 剪贴板 / 文件传输**；⑥ **共享网络里同网络即可控**（设备表没账号字段，分不出「同账号」—— 服务端补 `account_id` 后可切）；⑦ ~~Windows 的硬编码没做~~ ✅ **二期已做**（见 7·六） |
| 7·六 | **远程桌面二期：真机验证与已知限制**（2026-11-29） | `docs/superpowers/specs/2026-11-28-remote-desktop-v2-design.md`、`apps/desktop/src-tauri/src/desktop_host/`、`crates/meshlink-daemon/src/desktop/secure/` | 二期做了四件事：① **锁屏后远程输密码**（Windows 专属）—— 守护进程用 **SYSTEM token** 起一个 **Session 1 的 helper**（落在 `Winlogon` 桌面），helper 抓锁屏画面、往登录界面注入密码；② **Media Foundation 硬编**（Intel QSV / NVIDIA NVENC / AMD AMF），失败自动回落软编；③ **会话中改分辨率 / 帧率**（`SetDisplay` 帧，不重建会话；码率自动，不设档位）；④ **被控端显示模式切换**（默认关，会话结束自动恢复）。**已知限制**：① 锁屏解锁**只在 Windows** 上做（helper 靠 Win32 的 `CreateProcessAsUserW` + `winsta0\Winlogon`）；② **UAC 同意框要主控端确认**（不能静默点）；③ 帧率上限 **硬编 60 fps / 软编 30 fps**，144 fps 档位**置灰** —— 消费级硬编 MFT 做不到；⑦ **登录界面由 helper 用 GDI 抓**（`Winlogon` 桌面读像素慢，约 6~7 fps），多显示器时登录界面始终取**主屏**；⑧ **硬编是厂商的 DLL，会崩**（Intel 的 `mfx_mft_h264ve_64.dll` 在 4K60 重建时访问冲突过，单测里复现不出来）—— 崩了守护进程会把桌面端拉回来、主控端会重连，但那一下画面会断 3~10 秒；④ 显示模式切换**默认关闭**（本地设置里打开才带 `CAP_DISPLAY_MODE` 能力位）；⑤ **服务端没补 `account_id`** → 共享网络里仍是「同网络即可控」；⑥ 二期的端到端**还没在两台真机上验过**；安全桌面 helper 的本地管线（连接 / 状态 / 抓登录界面 / 注入 / 退出）已用 `secure_helper_harness` 在本机验过（见 §4.7·一 55） |
| 7·四 | **Linux / macOS 桌面端的真机验证** | `apps/desktop/src-tauri/tauri.linux.conf.json` / `tauri.macos.conf.json` | 2026-11-27：CI 里三个平台都能构建与跑测试（macOS 从 `continue-on-error` 转成**硬门禁**），桌面端在这两个平台也能叫醒守护进程（`systemctl` / `launchctl`）。**2026-11-30：Linux 的「守护进程服务 + 桌面端连上」这条路在真机（Debian）跑通了** —— 装 `packaging/linux/install.sh` → systemd 起来 → 桌面端连上并登记成被控宿主（细节与踩的坑见 §4.5·七）。**2026-11-30 再补**：**Linux deb 安装包本身也验过了**（Ubuntu 26.10，`dpkg -i` 后 `/usr/bin/meshlinkd` 与 `/lib/systemd/system/meshlinkd.service` 都在，服务 `enabled` + `active`，桌面端第一次打开就连上；见 §4.5·七 第 13 条）。**还没验的**：① **AppImage**（它不装服务，要先有守护进程）；② **macOS**（包**未签名**，首次打开要右键 → 打开）；③ 真机上的**打洞与远程桌面**（还没登录账号、没建网络） |
| 7·七 | **公开构建仓库与自动更新：还没在真机上走一遍**（2026-11-29） | `crates/meshlink-core/src/updater.rs`、`apps/desktop/src-tauri/src/updater.rs`、`apps/android/src-tauri/src/updater.rs`、`scripts/publish-release.ps1` | ① **整个更新流程没在真机验过**：清单地址（`https://github.com/xinggaoya/meshlink-build/releases/latest/download/manifest.json`）能不能拉到、下载完能不能装（Windows 启动 NSIS / macOS 打开 dmg / Linux 交给 `xdg-open` / 安卓起 `ACTION_VIEW`）都没试过；② ~~公开仓库的令牌~~ 已完成：源码仓库公开后直接检出，`MESHLINK_SOURCE_TOKEN` 已删除；③ 公开仓库的 workflow **一次都没真跑过**（安卓 APK 的 CI 构建脚本 `scripts/ci/build-android.sh` 只在本机验过）；④ **调试证书签的 APK 装不上正式签名的包** —— 将来换正式证书时用户得先卸载 |
| 7·八 | **桌面端 GUI 的开机自启：真机没验过**（2026-12-01） | `apps/desktop/src-tauri/src/autostart.rs` | 官方 `tauri-plugin-autostart` 接的（Windows 写注册表 `Run` 键 / macOS 写 `~/Library/LaunchAgents/MeshLink.plist` / Linux 写 `~/.config/autostart/MeshLink.desktop`；界面入口在「我的 → 开机自启」，**默认关**）。**还没在真机上验过**：① 开关能不能真的写进系统；② 注销重登后是不是**只进托盘、不弹主窗口**（靠 `--autostart` 参数识别）；③ Windows 上注册表值**不带引号**（`auto-launch` 的实现），路径带空格时靠系统逐段回退才能跑通 —— `--autostart` 会不会被带上没验；④ 卸载后注册表条目有没有被清干净（NSIS 钩子已加 `DeleteRegValue`）；⑤ Linux / macOS 没有卸载钩子，残留的 `.desktop` / plist 指向已删路径会被系统忽略（**卸载前先在界面里关掉开关**）；⑥ 卸载钩子只清**执行卸载那个用户**的 `HKCU`（NSIS 以管理员跑，`HKCU` 指向当前用户）—— **别的用户**开着的自启项要那个用户自己关掉（`HKLM` 那份会被清掉） |
| 7·九 | **串流远程桌面三期：补齐画质档位 / 质量诊断 / 隐私屏 / 断线锁屏**（2026-12-01） | `docs/superpowers/specs/2026-12-01-remote-desktop-v3-design.md`、`crates/meshlink-core/src/desktop/frame.rs`、`apps/desktop/src-tauri/src/desktop_host/` | 按同类远程桌面产品的常见能力补了四件事：① **画质档位 / 自定义码率**（工具栏可选 自动 / 2 / 4 / 8 / 12 / 20 Mbps，走**已有**的 `SetDisplay.bitrate_kbps`，没加协议字段）；② **会话质量诊断与延迟归因**（把**已经在收**的 `Feedback` 摆到界面上，给一句话结论：链路拥塞 / 主控端解码吃力 / 被控端编码跟不上 / 正常）；③ **隐私屏**（被控端本地开关；开启后**真实画面一个字节都不出网** —— 抓屏那一级直接不抓、发帧那一级拒发视频帧；主控端盖占位，不显示最后一帧）；④ **断线自动锁屏**（会话结束按设置调 `LockWorkStation`，**只锁屏**，不注销不关机）。**已知限制**：① 隐私屏**不是安全边界**（只保证画面不出网，被控端本机照常显示）；② 质量诊断里的**端到端延迟不可靠**（两端时钟不同步，只能看趋势）；③ 断线锁屏**只有 Windows**（其它平台留空实现）；④ 隐私屏是**被控端本地设置**，主控端不能远程强制；⑤ **明确不做**：远程关机 / 重启 / 注销 / 任务管理器（信任模型是「同网络即可控」且没有授权弹窗，开放这些等于把关机权限给同网络任何人）、剪贴板 / 文件传输 / 音频、H.265 / 10bit / 4:4:4 |

| 7·十 | **串流远程桌面四期：光标独立通道 / 分辨率体系 / 界面重构 / 自适应画质**（2026-12-01） | `docs/superpowers/specs/2026-12-01-remote-desktop-v4-design.md`、`docs/superpowers/plans/2026-12-01-remote-desktop-v4-stage-{a-cursor,b-ui,adaptive}.md`、`crates/meshlink-core/src/desktop/frame.rs`、`packages/ui/src/pages/RemoteDesktopPage.vue` | 补三件事：① **光标独立通道**（协议新增 `CURSOR_CHANNEL` / `LATENCY_PROBE` 能力位与 `CursorState` / `CursorShape` / `Ping` / `Pong` 帧类型；被控端把光标从画面里剥离、单独发状态与形状位图，主控端**本地预测绘制 + 远端校正**，偏差 ≤8px 就地校正）；② **分辨率体系**（策略归一化为 `host` / `viewer` / `preset`，跟随主控改成**档位吸附** —— 拖窗口只改本地画布、跨档才下发，不再反复重建编码器；新增显示适配 fit/fill/1:1/百分比，**纯 CSS 零延迟**；悬浮设置面板 + 会话信息面板 + 精简工具栏；全屏改为**整页容器**，全屏时工具栏不再消失；新增 `Ctrl+Alt+F/D/M/S/K/H` 与 `1..6` 快捷键）；③ **自适应画质**（网络差时先降码率、到底后降分辨率，恢复后自动升回；用户手动选档位则关掉自动并恢复原状）。**已知限制**：① **光标形状走 RGBA 位图**，**形状不变就不重发**（实测 37 个状态帧只配 1 个形状帧）；② 新能力位**不并入 `caps::ALL`** —— 一期对端收到的能力位仍是 0；③ **物理屏同步默认关闭**（受本地「允许改显示模式」开关约束），开了之后被控端本机用户的屏幕会跟着变；④ 延迟是**守护进程侧算的 ping/pong 往返延迟**，不是端到端渲染延迟；⑤ **虚拟显示器驱动（IddCx）没做** —— 本轮走「改物理屏 + DPI 缩放」 |
| 7·十一 | **串流远程桌面：慢链路上的光标滞后与控制帧排队**（2026-12-02 定位并修复，公网实测七项全过） | `crates/meshlink-core/src/quic.rs`（`STREAM_RCV_WINDOW`）、`apps/desktop/src-tauri/src/desktop_host/host.rs`、`apps/desktop/src-tauri/src/desktop_host/writer.rs`、`crates/meshlink-daemon/src/desktop/viewer.rs` | 跨公网实测（链路约 1.4 Mbps、往返 435 ms）暴露的真问题，分两层：**① 队列满掐死会话** —— 被控端视频队列满时以前一律 `return`，会话秒断，主控端看着像「10 秒没有帧」；**② 写帧堵住读帧** —— 桌面端把「读控制帧」和「写视频帧」放在同一个 `select!` 循环里，慢链路上视频写一阻塞就再也读不到主控端的分辨率请求 / 反馈 / 延迟探测，守护进程又因此停止读 QUIC 流、反过来把主控端的写入也堵死。**已修**：① 队列满改成**只丢帧不掐会话**；② 桌面端**读写分离 + 控制帧插队**（新增 `writer.rs`，写交给独立任务）；③ 单流接收窗口从 1.25 MiB 收到 **64 KiB**，视频队列改按字节限流（64 KiB）、桥接 socket 缓冲收到 32 KiB；④ **帧通道满了不再踢订阅者**（`viewer.rs`：以前一满就把读者删掉 ⇒ 控制帧全灭）。**实测**：公网真实链路（强制留在中继、RTT 400 ms）**七项全过** —— 视频 / 心跳 / 光标状态 / 光标形状 / 分辨率回执 1411 ms / 拥塞反馈 / 往返延迟 2026 ms。**2026-12-02 补完最后一层**：控制帧（心跳 / 光标状态 / 分辨率回执 / Pong）**单开一条 QUIC 流**（流标记 `0x05`），彻底脱离视频队列 —— 架构、实测与踩到的三个真 bug 见 **§4.7·八**。⚠ **2026-12-02 复核后重测**（开关改为守护进程说了算 + 每轮日志自证）：往返延迟中位 **2202 → 1552 ms**、分辨率回执 **3234 → 1867 ms**；**P2P 直连**实测：链路在会话进行中从中继切到直连，**同一条 QUIC 连接不重建 ⇒ 控制流不断**（回执 25 ms、往返延迟 0.58 ms、丢 0 帧）。此前那组「705 → 479 ms」的数字**已作废**（开关从未生效），详见 §4.7·八·五·一 |
| 7·十二 | **串流远程桌面：控制通道的对照实测 —— 延迟收益已定，但「开」模式在公网上还不稳**（2026-12-02） | `crates/meshlink-daemon/src/desktop/viewer.rs`、`scripts/verify-wan-ab.ps1`、`scripts/verify-remote-desktop.mjs` | ① **「高负载下关掉控制通道会不会散架」已答（在锁屏负载下）**：重测的 B 轮（控制通道**关**、开关有日志自证）里，编码器要 **14 Mbps**（`bitrate_for(2880x1800, 30)`）、链路只有 ~1 Mbps ⇒ **链路本来就是饱和的**（早期丢 41~51 帧），会话**没有散架**、七项全过，代价是控制帧延迟 2202 ms（开：1552 ms；回执 3234→1867 ms）⇒ **散架不是「高负载 + 关掉控制通道」造成的**。**仍未验的只是「解锁后的真实桌面」**：那几轮本机**锁着屏** ⇒ 抓的是什么画面没验证（见 ③），画面内容不变、负载偏轻；解锁后要再跑一轮「关 / 开」对照，那才是真机常态；② **「会话中途散架」已经抓到一个具体形态，但根因还没定位**（见 §4.7·八·七）：主控端在**主流**上读到**非法的帧长度**（帧流失步）⇒ 把会话判死。**「开」模式五轮里两轮死**（C4：视频帧 0、10 秒没帧超时判死；C5：40 秒后失步判死），**「关」模式五轮全过**。已排除：服务端新二进制、桥接混池、链路断开、主控端超时、DXGI / 权限；未排除：桌面端写帧时有没有第二个写者、守护进程搬字节那层 500ms 冲刷窗口、桌面端控制桥读半部被意外 drop。⚠ **这一版不能当交付状态**；③ **「DXGI 拿不到 = 会话锁屏」这个判断已被证伪**（2026-12-02 重测）：**同一台机器、同样锁着屏**（`LogonUI` + `LockApp` 一直在跑），新跑的 C3 / D3 / P2P2 三轮**抓屏走的是 DXGI**（桌面端日志「DXGI 桌面复制已自动恢复」），抓屏 **22~38 ms**/帧，比 GDI 兜底的 214~281 ms/帧**快一个数量级**。⇒ 锁屏**不是** DXGI 建不出来的原因。能观测到的 GDI 兜底触发条件是**显示模式变化**（「DXGI 桌面复制失效（分辨率变化或桌面切换），转 GDI 兜底」）。而 `建 DXGI 复制对象失败：拒绝访问 (0x80070005)` **是间歇性的**（ab3-on / ab3-off / ab4-on 三轮中招，ab4-off 之后全部正常）⇒ **触发条件仍未定位**，别再往锁屏上靠。**仍然未验的**：被控端抓的**到底是不是锁屏画面**（这台机器**没解锁过**）—— 控制帧延迟的结论不受影响（测的是控制帧往返，与画面内容无关），但「负载 / 帧率」的刻画不代表解锁后的真实桌面。GDI 兜底单帧实测 **281 ms**（瓶颈是读安全桌面像素：把每帧新建 20 MB 内核位图换成常驻画布后是 280.7 ms，**没有可测收益 ⇒ 已回退**，只保留诊断改进 —— 报错带上适配器 / 输出名 + 测试里打印单帧耗时） |
| 7·十三 | **串流远程桌面：2026-12-02 那轮排查留下的缺口** | `crates/meshlink-daemon/src/desktop/viewer.rs`、`apps/desktop/src-tauri/src/desktop_host/`、`packages/ui/src/` | 本轮修掉了 12 处根因（见 §4.7·九），**还没做完的**：① **像素级颜色准确性没验** —— 需要用真实编码器导出 H.264、用 ffmpeg 量饱和度，确认 BT.601 的定点系数与 MFT / 解码器声明一致（现在只是「声明对齐了」，没有像素级证据）；② **Web 端帧流感知不到客户端断开** —— handler 卡在 `rx.recv()` 上，要往帧流里插**心跳帧**才能立刻感知（现在靠「读者 6 秒没报活」的兜底，约 12 秒释放）；③ **`STREAM_RCV_WINDOW` 还是 64 KiB** —— 本地链路无所谓（往返 0.6 ms 时上限 100 Mbps），但**跨公网慢链路**上它同时是「控制帧延迟」与「视频吞吐」的天花板，本轮没动；④ **SAS（Ctrl+Alt+Del）有意不实现**；⑤ **`RemoteCursor` 的本地光标预测**几乎不可用（要同时收到 state + shape 才有叠加层，回退路径没做）；⑥ **`maxFps` 不会随 `SetDisplayAck` 一起更新**（界面上显示的还是旧值）；⑦ **`RemoteSettings` 的 `update:scale-mode` 是死事件**（没人监听）；⑧ **真机双节点**（两台机器）仍未验 —— 本轮的实测全在**同一台机器**上做（安装版与开发版共存 ⇒ DXGI 独占 ⇒ 只能走 GDI 兜底，见 §4.7·九·三） |

---

## 3. 已知偏差（实现与 spec 的出入）

规格书在 `docs/superpowers/specs/2026-11-23-virtual-ip-mesh-design.md`（历史依据），
**以实现为准**。两条偏差写在 [architecture.md · 已知偏差](architecture.md)：

1. **中继端口的粘性只对「两端都还在线」的边成立**（spec §6.1 说「不会漂」）：
   成员掉线超过 30 秒（`ACTIVE_TTL`）后，它占的端口可能被回收，重新加入时**可能换端口**
   （老链路靠 `Link.relay_port` 记的端口兜住）。
2. **MTU 是 mesh 层每 5 秒重算、网卡 MTU 建卡时定死**（spec §6.3 说「链路变化时下调」）：
   链路变窄后 mesh 层会更早地丢包，但网卡 MTU 不会跟着降。

---

## 4. 踩过的坑

按「改哪块代码之前先看」组织。

### 4.0·一 流水线搬到公开仓库后**真跑起来**才暴露的老问题（2026-11-29）

私有仓库的 Actions 额度不够，**门禁从来没被验过** —— 搬到公开仓库
（`xinggaoya/meshlink-build`）第一次真跑，就撞上四个一直没人看见的问题。
**教训**：门禁没真跑过 = 没有门禁。下面几条都是「本机过、CI 挂」的类型。

| # | 现象 | 根因 | 修法 |
|---|---|---|---|
| 1 | macOS / Linux 上 clippy 报 `unused_mut` + `let_and_return`（`meshlink-cli`） | `let mut command = { let mut command = …; command }` —— macOS / Linux 那两条用不上内层的 `mut`（Windows 那条要传参数，用得上） | 写成直接的 `let mut command = Command::new("open")` |
| 2 | Linux 上守护进程的单测挂：「测试环境里不是服务本身」 | 那条测试**照直读环境变量** —— 而 **CI 的 runner 跑在 systemd 底下，`INVOCATION_ID` 是有的** | 判纯函数（`is_service_invocation`），环境怎么给由调用方决定 |
| 3 | Linux 上守护进程的单测挂：「期望路径按安装包布局算」 | 断言了「路径不分大小写」—— **只有 Windows 的文件系统是这样**，Linux 上大写路径根本不存在 | 那条断言改成 Windows 专属 |
| 4 | 无 GPU 的机器上桌面端硬编的三个测试挂 | 硬编测试要真的硬编；CI 的 runner 没有 GPU，MFT 枚举得到但**激活不了** | 测试改成**先探一下本机能不能硬编**（建个探针编码器，看线程还活着不），不能就跳过 |

另外两个不是代码问题、但一样会卡住流水线的：

* **`pnpm/action-setup` 不能同时给 `version` 与 `package.json` 的 `packageManager`** ——
  两个都写会被判成「Multiple versions of pnpm specified」而直接失败。
  只留 `packageManager`（pnpm@12.21.0）。
* **Linux 上编 Tauri 工程要装 WebKitGTK 的系统依赖** ——
  `libwebkit2gtk-4.1-dev` / `libayatana-appindicator3-dev` / `librsvg2-dev` /
  `libxdo-dev` / `patchelf`，缺了连编译都过不去（`glib-sys` 的 build script 会挂）。
* **macOS 的 `127.0.0.2` 默认没绑**（lo0 上只有 `127.0.0.1`）——
  要绑别的回环地址得 `ifconfig lo0 alias`。用到 127.0.0.2 的测试得能跳过。

### 4.0 线上部署（2026-11-27 修的三处）

0. **容器日志没上限 → 把磁盘撑爆**（线上真实发生过）：
   `docker inspect <容器> --format '{{json .HostConfig.LogConfig}}'` 显示
   `{"Type":"json-file","Config":{}}` —— **没有任何上限**，日志只增不减。
   线上磁盘 97G **100% 满**，其中 meshlink 自己的日志 7.4G、
   hystrix-control 14.4G、hystrix-agent 5.3G。
   * 容器日志是 **json-file 驱动**（`docker inspect` 的 `LogPath` 指向
     `/var/lib/docker/containers/<id>/<id>-json.log`），每一行是
     `{"log":"<程序自己打的日志>","stream":"stdout","time":...}` ——
     **内容是容器内程序写 stdout 的**，Docker 只负责收集与转 JSON。
   * **光改 `docker-compose.yml` 的 `logging:` 段没用**：
     `docker compose up -d --build` **不会**因为日志配置变了去重建容器
     （compose 只认镜像与部分配置的变化）。
   * **`compose down` 也不行**：线上那个容器是**手工 `docker run` 建的**
     （没有 `com.docker.compose.*` 标签），compose **认不出它** ——
     `down` 报「No resource found to remove」，`up` 又撞 `container_name` 冲突。
   * **解法**：部署脚本里改成 `docker rm -f <容器>` 再 `docker compose up -d --build`，
     重建后**校验** `LogConfig` 里有没有 `max-size`（没有就告警）。
   * 另外在服务器上写了 `/etc/docker/daemon.json`（`max-size: 50m` / `max-file: 3`），
     对**所有新容器**生效。
   * 磁盘满了的时候部署会在**备份账号数据**时炸（`cp: No space left on device`），
     看着像脚本坏了 —— 所以部署脚本现在**先查磁盘**，不够就提前退出。

1. **1Panel 续签证书可能把文件写截断**（线上真实发生过）：
   `ssl/fullchain.pem` 变成 **4096 字节**（正好一个块），
   4 个 `BEGIN CERTIFICATE` 只有 3 个 `END CERTIFICATE` —— 写入被截断。
   nginx 加载它时报 `PEM_read_bio_X509() failed (bad end line)` →
   `[emerg]` → 容器退出 → `restart: always` → **无限重启**，
   而且**所有站点一起挂**（nginx 一次加载全部站点配置）。
   * **排查要点**：`openssl x509 -in <fullchain.pem> -noout` **只读第一段**，
     所以**截断的链也会「解析成功」** —— 必须数 `BEGIN`/`END` 的个数、
     并确认文件以 `-----END CERTIFICATE-----` 结尾。
   * **修法**：同域名泛证书的站点**共用同一份链与私钥** ——
     比对 `openssl x509 -noout -fingerprint -sha256` 与
     `openssl pkey -pubout | md5sum`，找出指纹与私钥都相同、
     只有链完整的那个站点，复制它的 `fullchain.pem` 过来。

2. **多端口注册的「挑战风暴」**（连上后约 45 秒自动离线的根因）——见 §4.5·二。

3. **重新部署走仓库自带的工具链**（2026-12-02 实跑一次，线上此前一直是旧源码）：
   * `scripts/deploy-server.py` 一条命令做完「备份账号数据 → 上传源码 → Docker 重建 → 自检 → 校验账号 API」，
     远程执行 / 上传分别是 `scripts/remote.py` / `scripts/upload.py`；
     **口令只经环境变量 `MESHLINK_DEPLOY_PASSWORD` 传**（命令行里只出现临时文件路径，不出现口令字面量）。
   * Docker 分支的实际动作是 `docker rm -f meshlink-server` 再 `cd <源码根> && docker compose up -d --build`
     —— 线上那个容器是手工 `docker run` 建的，compose **认不出它**，直接 `up` 会撞 `container_name`。
   * **磁盘要先查**（线上 97G 用 66G、73%，还剩 26G）；账号数据在 bind mount 的 `src/data` 里，删容器不动数据。
   * 重建后**要自己核实两件事**（脚本已做，但值得再确认一遍）：
     ① `docker inspect <容器> --format '{{json .HostConfig.LogConfig}}'` 里有没有 `max-size`（见本节第 0 条）；
     ② **线上源码与本地一致** —— 用 `sha256sum` 比对同一个文件，别只信「上传成功」。
   * 本次部署把 `crates/meshlink-server/src/relay.rs` 的中继接收缓冲从 `vec![0u8; 2048]`
     改成 `vec![0u8; 65_535]`（UDP 数据报上界）。
     ⚠ **这条改动不影响历史实测数字**：§4.7·七·二 已实测证伪过「中继截断大包」这条因果
     —— meshlink 自己的 QUIC 包都 ≤ 1472 字节，**2048 的缓冲从来没被撑满过**，
     改大只是按 UDP 上界开缓冲的硬道理（防御性加固，不是修延迟）。
   * **部署完不需要客户端重新登录**：服务端改的是中继缓冲，不是账号协议
     （`deploy-server.py` 结尾那句「重新登录一次」是固定文案，与本次无关）。
   * 服务器上**别的容器别动**（1Panel 的 postgres / mysql / redis / openresty、coda-relay、hystrix 等）。

### 4.1 冒烟脚本

0. **冒烟脚本走的是账号流程**（2026-11-25 改）：房间口令那一套被账号体系取代之后，
   服务端会拒掉没有账号的注册（`房间里没有这个账号`）——脚本却还在按老模式写
   `config.json` 建房，五个用例一个都跑不起来，**CI 的 smoke job 一直红着**。
   现在：服务端起账号 API（TLS），每个节点先 `meshlinkd register/login`
   （第一个注册、后面登录同一个账号），再起守护进程。
   **每个节点一个数据目录 → 设备编码不同 → 服务端认得出是不同设备，
   但在同一个账号下 → 组号相同 → 同一个组。**
   会合端口也不再是固定的 7000：`meshlinkd run --server <地址>` 覆盖它。
1. **冒烟脚本要杀进程树，不是杀进程**：`python` 在本机是 mise 的 shim —— shim 自己是一个进程，
   真正的解释器是它的子进程。只 `Stop-Process` 杀 shim 的话，真正的回显服务还活着，
   并且攥着父进程重定向的输出管道：脚本退不出去（等 EOF 等成僵局），而且每次跑都漏一个 `python.exe`。
   现在用 `taskkill /PID <pid> /T /F`，再按命令行里的脚本路径兜底清一遍漏网的解释器。
2. **冒烟端口现在参数化了**（**基址 17100**，会合 / 中继 / API 端口都是基址加偏移）：
   改基址用 `-Base 17300` 或 `$env:MESHLINK_SMOKE_BASE = 17300`。
   **回显服务的端口仍是硬编码的 19999**（`scripts/smoke-test.ps1` 里那个内嵌的 python）——
   要并行跑两个冒烟还得先把它也参数化。
   （以前是会合 7000 / 7002、中继 7001、隧道 13389–13392 全写死，并发跑互相占端口
   → `os error 10048` → 只能串行跑。）
3. **读日志必须显式指定 UTF-8**：PowerShell 5.1 默认按系统 ANSI 码页读，中文变乱码，
   后面所有正则匹配（`直连路径已确认` 之类）全部落空。

### 4.2 pnpm

4. **pnpm 12 默认不跑依赖的安装脚本**，并且把「被忽略的构建脚本」当成错误
   （`ERR_PNPM_IGNORED_BUILDS`），`pnpm install` 直接非零退出。
   esbuild 的 postinstall 是必需的（不跑它 vite/vitest 拿不到平台二进制）。
   放行写在 `pnpm-workspace.yaml` 的 `allowBuilds:`（**pnpm 12 不再读 package.json 里的 pnpm 字段**）：

   ```yaml
   allowBuilds:
     esbuild: true
   ```

### 4.3 WinTun

5. **`wintun.dll` 必须和可执行文件放在一起**：`tun-rs` 按路径加载它，
   `TunIo` 先找 exe 旁边那份，再找当前工作目录那份。发行时也是这么打包的。
   `scripts/fetch-wintun.ps1` 会下载官方 zip、校验 sha256、放到 `target\debug\` 与 `target\release\`，
   并把官方 `LICENSE.txt` 另存到 `target\wintun-LICENSE.txt`。
6. **许可**：WinTun 的**预编译二进制**是单独的许可（不是 GPL），允许随别的软件一起分发，
   但必须：**原样分发**（改一个字节就废了）、**随附官方 `LICENSE.txt`**、
   **只通过 `wintun.h` 的公开 API 使用**（tun-rs 正是这么做的）、**不得用它的名字背书**。
   完整条款与摘录见 [deploy.md · WinTun](deploy.md#wintun-驱动windows)。
7. **驱动不用手工装**：`WintunCreateAdapter` 会自动装上，代价是建网卡那步要管理员权限。

### 4.4 UAC 与提权

8. **判断「是不是提权」不能只看用户是不是管理员**：
   Windows 上管理员用户**未提权**时拿到的是筛选过的令牌。两种判法：
   * `whoami /groups` 看 Administrators 组（`S-1-5-32-544`）那一行是不是 `Enabled`
     （显示 `Deny only` 就是**没**提权）；
   * 访问令牌的 `TokenElevation`（`TokenIsElevated` 为 0 就是没提权）。
   仓库里两处都实现了：`crates/meshlink-daemon/src/elevate.rs` 与
   `apps/desktop/src-tauri/src/daemon.rs` 的 `windows::is_elevated()`。
9. **守护进程用 Windows 服务跑**（2026-11-24 真机验证，Windows 11 24H2）：
   安装包（管理员）装服务 → LocalSystem 身份、开机自启 → 桌面端是**普通用户进程**，
   只跟 `127.0.0.1:47832` 说话；服务没在跑时用 `sc start meshlinkd` 叫醒
   （服务的安全描述符给「交互式用户」留了启动权限，不需要管理员、不弹 UAC）。
   **为什么不用计划任务**：`schtasks /Create /TR "C:\Program Files\..."` 会把带空格的
   路径拆开 → 任务建得出来、永远启动失败（2026-11-24 真机踩坑）。
   **自动更新也是这个道理**（2026-12-01 真机踩坑）：NSIS 安装包按 `perMachine` 打，
   清单里是 `requireAdministrator`；桌面端是普通用户进程，用 `CreateProcess`
   （`std::process::Command`）直接启动它，Windows 会返回
   `ERROR_ELEVATION_REQUIRED`（**740**，「请求的操作需要提升」）。
   正确做法是 `ShellExecuteEx` + `runas`（弹 UAC 同意框，用户点「是」才装）；
   用户点「否」不算故障，界面回「已取消安装」。
   实现见 `apps/desktop/src-tauri/src/elevate.rs` 与 `src/install.rs`。
10. **防火墙放行失败不致命**：程序照常跑，只是打不通。规则是**按程序**放行的
    （端口每次运行都变，按端口会留下一堆垃圾规则）。查规则很贵（要拉 PowerShell 枚举），
    所以结果要缓存。
11. **开机自启的注册表值不带引号**（2026-12-01，`auto-launch` 0.6 的实现）：
    写的是 `<exe 路径> <参数>`（`format!("{} {}", app_path, args.join(" "))`），
    **不给路径加引号**。默认装在 `C:\Program Files\MeshLink\MeshLink.exe`（路径带空格）
    → 靠 Windows「逐段回退」才找得到可执行文件。
    **后果**：`--autostart` 参数有没有被带上**没验过** —— 参数丢了只是「开机弹了窗」，
    功能不受影响（自启本身照样生效）。

### 4.5 链路层（改 `link/` 之前必读）

11. **quinn 的拨号端不认新地址**：收到「来源地址不是当前对端」的包直接丢弃。
    所以两端都得自己做地址翻译，不能指望 QUIC 自己迁移；
    而且**改写必须在切换之前就位**。
12. **切换路径后源地址会变**：quinn 记住的是握手时的本地地址（经中继建立时往往是 `127.0.0.1`），
    换路后继续用它发包会被路由表拒绝（Windows 报 `10051 NetworkUnreachable`）。
    解法：丢掉 quinn 指定的源地址（`board.rs` 里 `src_ip: None`），让 socket 自己挑。
13. **直连成功之后不能关备用通道**：池式打洞里锚点用的那条通道和池命中的那条可能不是同一条，
    关掉锚点正在用的那条，锚点发来的包就全丢了 —— 表现是「路径切换成功、验证也过了，之后连接静悄悄地断掉」。
14. **直连的两端可能落在不同通道上**：切换时要把两条链路的通道都武装上，
    只武装一条的表现是「切换成功但数据不通、验证超时、又退回中继」。
15. **改写兜底只能按链路**：禁止恢复「整板一律改写」——多 peer 时会把另一条连接的包改坏。
    有歧义（同一个 IP 被两条链路共用）就**放弃改写**：宁可卡住也不能改错对象。
16. **「什么时候切路径」的判定只能写一处**：两端不是同时切的，先切的那端把切换机会用掉了，
    等真收到对端通知时反而不切 —— 高延迟下必然踩到。判定集中到一个状态机里。
17. **打洞窗口从「知道对端在」开始算**，不是从进程启动开始；
    否则先启动的一方等几分钟才等到对端，窗口早就过期，连打都不打就降级中继。
18. **NAT 画像不能只依赖公共 STUN**：国内出网常常连不上那些服务器，样本为 0 → 分不出锥形还是对称。
    改用会合服务器自己的多个端口来测（服务器是自己控制的，必然可达）。
19. **回包必须从收到探测的那条通道发回去**：换通道就换了源端口，对端 NAT 上「放行这一条」的规则对不上。
20. **失败的路径要彻底不理**：小探测包收得到、大包过不去（路径 MTU 小）很常见；
    验证失败后既不回应也不上报，也不再去碰它。
21. **NAT 画像的样本要一直保鲜**（2026-11-24 真机）：`classify` 只认最近 15 秒的样本。
    demo 时期升级任务只在启动时跑一次（样本必然新鲜）；多连接化之后**每次重连都跑**，
    而样本只在「映射变了」时才重发 —— 锥形 NAT 的映射永远不变，15 秒后一律判成「未知」
    → `make_plan` 退化成普通打洞 → 对面是对称 NAT 时永远打不通。
    解法：会合服务器每次回报 `/Y`（每 500 ms）都刷新样本的观察时间。
22. **中继报到：连上之后也要报，而且各报各的角色**（2026-11-24 真机）。
    中继的会话只有 `dialer` / `listener` 两个槽，转发只认「来源地址 == 槽里的地址」。
    对称 NAT 一侧的路由器会不定期换出端口 → 包从新地址来，中继查不到就丢；
    而对端发去的包仍按旧地址送达，对端察觉不到 → **单向断**（本机一直发、收不到）
    → 20 秒空闲超时 → 重连。表现是链路存活时长毫无规律（47 / 62 / 389 秒）。
    解法：接听端由 `announce_listeners` 一直报 `l`；拨号端链路建好后另起循环继续报 `d`
    （链路没了就停，否则每重连一次漏一条循环）。
    **接听端绝不能报成 `d`** —— 会把自己覆盖进拨号端那个槽：拨号端的包全丢、
    接听端的包被原路弹回，整条中继路径当场就死
    （回环用例 `two_nodes_connect_via_relay_then_upgrade` 抓得住）。
23. **打洞方案记在 INFO 里**：`make_plan` 两端各记一条
    「打洞方案：…（拨号端 NAT：…，接听端 NAT：…；锚点是…）」。
    排查「只能中继」先看它：是「普通打洞 + 某一端未知」（画像问题），还是「池式打洞」本身没打通。
    没有这行日志时的反推法：普通打洞一轮约 160 个探测（每 50 ms 一个 × 10 秒），池式锚点一轮 1024 个。
    **两端都要升级**才有用 —— 池式打洞要求两端的画像都是新鲜的。
24. **断链日志带原因和收发统计**：`drop_link` 记 `close_reason()` 与 QUIC 累计收发包数，
    以及**当前路径已持续多久**与**打洞结论**（见 §4.5·五 第 88 条）。
    两端各每 10 秒保活，健康链路收发应当接近；「发远多于收」= 对端发来的包到不了本机。
25. **地址翻译两端都做，不分拨号端 / 接听端**（2026-11-24 真机，两个方向都踩过）。
    出站把「发往中继地址」的包改道到直连（`Switchboard::set_route`），入站把直连包改写成
    「从中继来」（`add_rewrite` / `add_rewrite_fallback`）—— 两端各自的 QUIC 全程以为在跟中继说话。
    * **只给拨号端做**：接听端指望 QUIC 自己迁移，但它的迁移要靠拨号端回应路径验证，
      而拨号端不迁移、不回应 → 直连确认后约 17 秒超时断开；
    * **入站改写两端都做、出站改道只给拨号端做**（`dcbf084` 把 `board.rs` 退回了带
      `dialer` 条件的旧版）：接听端的回包还发往中继 → 界面显示直连，延迟一点没降
      （真机 ping 215 ms ≈ 直连 10 ms + 绕美国中继 185 ms）。
    本机延迟一样，回环测试只有「中继还在转发」能暴露它：
    `TestServer::relay_forwarded()` + 用例 `after_upgrade_nothing_flows_through_the_relay`。
    **这条用例和 `set_route` 的无角色签名别再动**：同一个 IP 被两条链路共用时的歧义
    由交换板按链路兜底规则处理（见 architecture.md §3），不需要按角色区分入口。
26. **直连链路断开后，交换板上的改道必须跟着撤**（2026-11-24 真机：MINI 与小米都「在线」却一直「未连接」）。
    直连确认之后升级任务就退出了（控制流也关了），此后这条链路的改道、入站改写、兜底规则、
    备用通道都没人管；而 `clear_route` 原来只在回退时调，链路断开（对端下线 / 超时 / 离开房间）
    时一次都不调。中继端口是会合服务器按边分配、对端注销就收回的：HOME 的直连断开后，
    它用过的 7001 被分给了小米那条边，MINI 发往 `203.0.113.10:7001` 的包全被残留的改道
    转给了早已不在的旧地址 —— 握手永远完不成。
    难查的地方：`/L` 报到走 `try_send_to`（不查路由表），中继照常「凑齐两端」，日志里只剩一行
    「中继就绪」，拨号超时只记 debug。
    解法：`Switchboard::release`，在**摘链路的那一刻**调（`drop_link` / `reconcile` / `shutdown`），
    `upgrade::run` 因断线退出时再兜一次（两边幂等）。回环用例
    `relay_port_recycled_by_a_dropped_direct_link_still_works`。
    **连接还活着时不能撤**：直连确认之后控制流会关掉，升级任务照常退出，而直连还在用。

30. **0 号主通道不能绑 `[::]`**：quinn 会把 IPv4 全部映射成 `::ffff:`，
    所有地址精确比较（中继别名、改写表、可信服务器判断、探测「目标等于来源」）全部失配。
    IPv6 只能走**另一条独立通道**。
31. **IPv6 通道必须显式设 `IPV6_V6ONLY`**：Linux 上 `[::]` 默认双栈，
    双栈 socket 会把 IPv4 也收进来，地址族判断就失灵了。
32. **「先探 2 秒 IPv6，不通再打洞」这个固定窗口会整个落空**：
    先拨号的那端连上之前，后启动的那端**还没链路**，探测包发过去也没人收
    （真机与回环都实测到两端就绪相差 2 秒以上）。
    改成**并行**（IPv6 互探与 IPv4 打洞同时跑，谁先命中用谁），并加 **IPv6 优先**：
    IPv4 命中后留 1 秒窗口给 IPv6，IPv6 命中可以覆盖 IPv4 命中。
    互探的窗口因此是 **5 秒**（要盖住两端就绪的时间差）。
32·一 **IPv6 的命中必须是双向的**：既收到了对方的探测、自己的探测也拿到了回应，
    而且两者来自同一个地址。只凭「自己的探测有回应」就切，单向可达时
    **两端会选到不同的地址族**（一方切 IPv6、另一方切 IPv4）→ 方向不对称 →
    两边验证都超时 → 直连彻底坏掉（比不做 IPv6 更差）。
33. **对端切直连后会立刻发 `Cancel` 并退出**：本端如果还在 IPv6 的优先窗口里，
    收到 `Cancel` 就退出 → 永远停在**中继**（界面显示连接中，延迟全走中继）。
    收到 `Cancel("direct")` 而本端还没切时，**立刻跟上**（对端已经验证过这条路是通的）。
34. **打洞状态机建好之前收到的控制消息必须缓存回放**：对端（尤其是旧客户端）
    不知道我们要先探 IPv6，它会照常发协商；这些消息丢了，对端协商 5 秒后超时 ——
    连 IPv4 直连也建不起来。
35. **命中那一刻就要登记入站改写**：对端可能已经切过来了，改写晚一步，
    quinn 会把它的包当陌生地址丢掉（切换成功但连接卡死）。
36. **IPv6 的窄兜底按 /64 前缀认，不按完整地址**：运营商给的临时地址过一阵就换，
    白名单会失效；/64 前缀不变，就一直认。有歧义（同一个 /64 被两条链路共用）照旧不改写。
37. **IPv6 的命中也按 /64 认，不按完整地址**（2026-11-25 真机）：
    运营商的临时地址会换，对端换一个地址就要求「两边地址完全相等」
    → 直连永远建不起来。跟窄兜底一个口径：**同一个 /64 前缀就算同一条路**。
38. **探测回包的来源地址不必等于探测目标**（2026-11-25 真机）：
    对端完全可能从另一个地址回包（多网卡挑源地址、临时地址轮换、NAT 映射端口变了）。
    「随机数对得上」才是凭据（HMAC 签名的第三方伪造不出来），
    来源地址对不上就把回包丢掉 → 路明明是通的，直连却建不起来。
    **回包的来源地址就是能用的直连地址**（对端确实从那儿发过包）。
39. **IPv6 候选要按「出网时真正在用的那个地址」排序**（2026-11-25 真机）：
    `if_addrs` 会把蜂窝、Wi-Fi、热点、临时地址全列出来；
    对端是**挨个探**的，排在前面的先探。把真正在用的那个（默认路由那侧的，
    用「UDP socket connect 一下读本地地址」取，不发包）排到最前，
    对端第一轮就能探到能用的地址，也不会因为候选数超上限（4 个）把它挤掉。
40. **两端都是对称 NAT 时，端口只能「猜」—— 猜法按 MiniRTC 的 `RemotePortPredictor`**（2026-11-25）：
    对称 NAT 的映射端口**随目的地变**。锚点给池发包用的映射端口，
    和池给锚点发包用的映射端口，**不是同一个**：
    * 池发给锚点的探测包，打到锚点「对服务器」的映射端口上 —— 锚点的 NAT
      认不出这个源地址，包直接被丢（**这正是两边都对称时打不通的原因**）；
    * 要让探测包进得去，必须打到锚点「对池」的映射端口上，而那个端口事先谁也不知道。

    ⇒ **两端都要猜**，而且**不能盲猜**：
    * 盲扫 1024–65535（64512 个端口）一轮才 1024 个 → **命中率 1.6%**，
      两轮下来 3% —— 表现就是「安卓端一直只能走中继」；
    * MiniRTC 的做法（`src/ice/nat_traversal.h` 的 `RemotePortPredictor`）：
      **先测映射端口的「步长」，再按步长/邻位预测** ——
      ① 观测到的端口按顺序记下来；
      ② **步长只在 ≥3 个样本、相邻差一致、|步长| ≤ 64 时才采信**
      （路由器按目的地散列时差是乱的，这时预测没意义）；
      ③ 没有可信步长就在**最新观测端口的邻位**试（±1、±2、±3……）；
      ④ 预测数量有上限（每次观测 8 个、总共 32 个），
      猜出来的端口只当**候选**（要有签名的回应才算数），不铺满整个端口空间。

    **两个细节**：
    * 预测只用**公网 IPv4** 的样本（局域网地址的端口分配跟公网映射不是一回事，
      拿来推步长会带偏）；
    * 池的**已知目标要重复「通道数」份**：NAT 的过滤是**按通道记的**
      （这条通道没向对方发过包，对方发来的包就丢），
      每条通道都得先打一遍已知目标。

    ⚠ **样本必须按「分配先后」喂进去**（2026-11-25 重构时修的真 bug）：
    * `Hello.samples` 的顺序**就是分配顺序**——`control::pack_samples` **不能再倒序排**
      （以前按「最新在前」排，等于把顺序反了：线性分配的 NAT 推出来的步长方向也反了，
      预测落在已经用过的端口上）；
    * 分配顺序靠 `nat::Observed.seq`（第一次看到某个目的地时取的全局序号，
      同一个目的地再被看到只更新映射与时间、序号不变），
      **不能拿样本的 `at` 排**——那是「最近一次看到的时间」，会合服务器每 500 ms 刷新一次；
    * 端口预测实现在 `link/nat.rs` 的 `PortPredictor`：
      候选按**整段观测**重算（有可信步长就按步长往后推，没有就在最新观测端口的邻位试）。
41. **加主机路由撞上「对象已存在」按成功算**（幂等）：
    目标状态是「这几条路由在」，不是「这几条路由是这一轮刚加的」。
    不当成功的话，每次重启/换网关都刷一堆吓人的 WARN。
42. **排查「只能中继」先看互探的收发计数**（2026-11-25 加的埋点）：
    守护进程会打一行「IPv6 探测未通（已发 N 个，**收到对端探测 X 次、收到回应 Y 次**，
    对端探测来源 …，回应来源 …）」。
    * X=0 且 Y=0 → **包根本没到对端**（网络不通 / 对端报的是过期地址），不是判定逻辑的问题；
    * X>0 且 Y=0 → 对端探得到我们、我们的探测没人回；
    * Y>0 但仍不算命中 → 命中判定过严（见 37、38）。
    把带埋点的守护进程装进服务跑一轮，是最快拿到这三个数的办法。
43. **公共 STUN 的地址是域名，得由采样器自己解析**（2026-11-25 重构时修的真 bug）：
    公共 STUN 服务器给的是域名（`stun.qq.com` 等），而守护进程与安卓端曾经用
    `parse::<SocketAddr>()` 去转 → **全部失败** → 采样器根本没启动 →
    现场只有会合服务器的 2 个样本（端口预测永远不够样本，只能退回「邻位」）。
    现在 `ManagerConfig.stun` 是 `Vec<String>`（`host:port`，`host` 可以是域名），
    **域名由采样器自己解析**（`tokio::net::lookup_host`，单个限时 3 秒、并发解析，
    解析不出只记一条 INFO）；采样器**启动时连发一轮**（每个目的地一条，间隔 50 ms）——
    样本挨得近才看得出端口步长。
44. **共享预算只有池一侧申请**（2026-11-25 重构）：
    每台设备一个名额池（`link/punch/budget.rs`），同时进行的池式轮次最多 2 轮。
    **只有池那一侧申请**：它才是开 128 条通道、发大头流量的那一侧；锚点只有一条通道。
    两端都申请的话，两条链路会各占一个名额互相等（等对端就绪 ↔ 等名额），直到窗口尽头。
45. **协商的等待按窗口算**（2026-11-25 重构）：
    等对端的 `Hello` / 方案等**最晚开始时刻**（`deadline − 收尾 3 秒 − 余量 3 秒`），
    对端起得晚不再 5 秒就放弃；普通打洞的 `Preparing` 仍是 5 秒。
    **Hello 不重发**——会和旧版拨号端竞态（它收到第二个 `Hello` 会重新定方案、换轮次编号，
    两端轮次对不上，整轮作废）。
46. **排查「只能中继」先看结束日志的三个数**（2026-11-25 重构）：
    打洞结束时守护进程会打一行
    `打洞结束：<原因>（池式·锚点；发出探测 N，收到对端探测 X，收到回应 Y；直连 Z 条；R 轮；通道 L 条）`。
    * `收到对端探测 = 0` → **包根本没到对端**（网络不通 / 对端报的是过期地址）；
    * `收到对端探测 > 0` 但 `收到回应 = 0` → **对端没回**（对端的 NAT 过滤 / 过滤规则）；
    * 两个都有但没直连 → 命中判定或路径验证的问题。
    排查步骤见 §5.5。
47. **回退后必须清掉「已经切过去」**（2026-11-25 修的真 bug）：
    直连验证没过（对端说没过 / 本端验证超时）退回中继时，
    切换协调器（`link/upgrade.rs` 的 `SwitchCoord`）里的 `switched` **不清**的话，
    `take_switch` 一直返回 false（「已经切过了，别再切」）→
    这一轮升级**再也切不了直连**，链路会一直停在中继上，直到升级窗口（30 秒）结束。
    现在 `SwitchCoord::on_rollback()` 负责清它。
48. **命中（`hit`）不能在回退时无脑清掉**（2026-11-25 修的真 bug）：
    IPv6 回退时命中已经被换成 IPv4 备份了（`drop_hit`），
    那条 IPv4 路**没被证伪** —— 一起清掉就再也起不来直连。
    现在只清「命中就是刚退掉那条路」的情况（`on_rollback` 里比对通道号）。
49. **`mark_failed` 之前根本没接线**（2026-11-25 补上）：
    打洞的 `mark_failed(lane, peer)`（`link/punch/mod.rs`）是用来记「这条路径外层验证过走不通」的，
    但**没有任何地方调用它** → 打洞会一遍遍试同一条坏路（每 8 秒一轮空转）。
    现在回退时把那条路交给 `mark_failed`：池式打洞记失败通道、单条打洞记失败端口。

### 4.5·一 会合协议 v5（挑战应答）

50. **会合报文里不要再带设备凭据**（2026-11-25 改）：
    以前注册报文 `/R4` 每 500 ms 明文带一次设备凭据（32 字节）——
    **嗅探到就能冒名进同一张网**。现在协议 v5 走挑战应答：
    服务端先发随机数（`/C`），客户端算
    `proof = HMAC-SHA256(凭据, "meshlink-reg-v5|" + 随机数 + "|" + 房间 + "|" + id)`，
    注册 / 注销报文里只带**证明**（hex）。
51. **协议两端各有一份实现，改协议必须同步**（`core/src/proto.rs` + `server/src/proto.rs`）：
    `reg_proof` 的拼法**必须逐字节一致**（常量向量测试钉住：
    `2b135fbc…54221`）—— 注意随机数后面**还有一个 `|`**，漏掉就对不上。
52. **「证明为空」时不能换新随机数**（2026-11-25 踩过一次死循环）：
    服务端收到**空证明**（第一次注册、还没算出来）会重发同一个挑战；
    只有**证明不对**才换新随机数。空证明也换新 → 客户端手里那个随机数立刻作废 →
    双方永远对不上（表现是「收到挑战后服务端又换了随机数」）。
53. **服务端分两步拒**：房间不在 → `/RJ no-account`；设备不在 → `/RJ bad-credential`。
    这两步**不需要凭据**，客户端据此提示「重新登录」；只有证明不对才计数。
54. **注销也要带证明**：否则拿到节点 ID 就能把别人踢下线。

55. **Linux 的防火墙没有「按程序放行」这回事**（2026-11-26 实现 Linux 支持时确认的）：
    Windows Defender 能按程序放行，Linux 不能（ufw / firewalld / iptables 都没有这个概念）。
    而 meshlink 的打洞用的是**随机端口**（每次运行都变），所以只能按
    「协议 + 来源」放行：**入站 UDP（任意来源）** 是打洞必需的
    （探测包是从对端的**公网地址**打来的，不是从虚拟网段来的）。
56. **查防火墙规则必须锁语言**（`LC_ALL=C`）：ufw `status` 的**动作列是本地化的**
    （`ALLOW IN` / `REJECT IN`），不锁语言就认不出自己那条规则。
57. **firewalld 会给自己的规则补上 `family=`**：我们加规则时**不写** `family`
    （不写就同时管 v4 / v6），它列出来时却带 `family="ipv4"` → 比对时
    **必须先去掉 `family` 属性**，否则永远认不出自己那条规则（复查会说「没加上」）。
58. **iptables 的规则要插在 `INPUT` 的第 1 条**：ufw 会在 `INPUT` 里跳到自己的链，
    规则插在它后面就轮不到我们判定（探测包还是被拦）。

59. **ICMP 的校验和必须自己算对**（2026-11-26 做 PMTUD 时踩到）：
    内核会验 ICMP 与 IP 头的校验和 —— 算错的话整条报文被丢掉，
    源主机收不到「需要分片」，于是照旧发大包，**照样是黑洞**
    （而且看不出是哪里错了：包发出去了，就是没反应）。
60. **PMTUD 的 ICMP 要写进「本地」虚拟网卡**（不是发给对端）：
    被丢的包是**本机应用**发出来的，所以这条 ICMP 的目的地是本机协议栈
    —— 写进本地网卡，它才会把 PMTU 记小。
61. **非首个分片不能回「需要分片」**（RFC 1191）：只对完整的包回，
    否则源主机没法据此分片。

62. **macOS 有两套防火墙，各管各的**（2026-11-26 做 macOS 支持时确认的）：
    * **ALF**（应用程序防火墙，`socketfilterfw`）：管**发往应用**的入站连接 ——
      打洞的探测包是发往本程序的，**归 ALF 管**（按程序放行）。
    * **pf**（包过滤）：管系统级流量 —— 发往**本机协议栈**的（文件共享、ping 等）
      **ALF 管不着**，要靠 pf 规则。
    所以「自动放行」只能解决前者；后者要用户在系统设置里开对应服务
    （本程序**不碰 `pf.conf`** —— 改坏系统的防火墙配置后果太大）。
63. **macOS 也照样没有「按程序放行入站 UDP 端口」这回事**：
    ALF 是按**程序**放行（正好合用），但 pf 只能按端口/协议 ——
    而我们的打洞端口每次运行都变，所以 pf 那条路走不通。

64. **测速流不走「入站隧道」那套策略**（2026-11-26 做测速时确认的）：
    隧道流（TCP）是「对端借本机连某个目标」，要过**目标许可策略**
    （默认只允许回环）；测速流是「对端只收字节」，**不连任何目标**，
    所以不需要过策略 —— 也不该过（否则默认策略下测速会被拦）。
65. **测速量的是「单向吞吐 + 一个 RTT」**：回执只有 8 字节（对方收到的字节数），
    所以不是往返吞吐（要除以二）。协议两端各有一份实现，字节序是大端。

66. **中文域名要按 Punycode 匹配**（2026-11-26 做名字解析时踩到）：
    解析器（Windows 的 DNS 客户端、glibc 的 getaddrinfo）会把非 ASCII 的名字
    先转成 `xn--…` 再发出来 —— 我们按**原样**匹配的话，中文别名永远解析不出来。
    所以名字表里要**两种形式都放**（原样 + `xn--…`）。
67. **Punycode 的 `selective_len` 是「小于」不是「小于等于」**（RFC 3492 §3.1）：
    差一个字符，编码结果就全错（`bücher` 会编成 `bcher-76543210…` 而不是 `bcher-kva`）。
    实现按 RFC 的「分离 / 插入反排序 / 偏置适配」三步走，别自己简化。
68. **DNS 标签长度按字节数算**：中文一个字符 3 字节，标签长度写错解析器直接不认。
69. **系统的 DNS 只能指到「在 53 端口上」的应答器**：系统解析器没法指定端口
    （Windows 尤其如此），把 DNS 指到一个**不在 53 上**的应答器 =
    那个适配器的 DNS 全超时（连正常的上网域名都解析不了）——
    那比没有名字解析糟得多。所以应答器退到 5354 时**不**改系统 DNS，
    只提示用 `meshlink resolve <名字>` 查。
70. **共享网络的组号要按「网络 id」派生，不是按账号**（2026-11-27 做共享网络时踩到）：
    `derive_room_id(room_key, network_id)`（`network_id` = `net.xxxx`）——
    服务端与客户端**各写一份派生**（core 的 `derive_room_id` / server 的
    `derive_room_id_for`），两边必须逐字节一致，否则两台设备互相看不见。
    判据：端到端测试里两个**不同账号**的设备用网络房间号注册后能收到对方。
71. **换网络不用密码**：设备凭据（`credential`）本来就存在本地，
    换网络只要「换房间密钥 + 换组号 + 重建链路层」——
    别做成「重新输密码登录」（用户会以为凭据没存住）。
72. **写锁不可重入**：`App::write_state()` 拿的是 `RwLock` 写锁，
    在持锁期间调 `apply_link_config`（它自己也要写锁）→ **死锁**。
    持锁时只改状态，**放锁之后再**调会写锁的方法。
73. **共享网络的一个房间有多个账号**：会合层以前是「房间号 → 一个账号」，
    现在要「房间号 → 多个账号」（`accounts_of_room`），
    设备凭据校验、在线状态更新都得**跨成员**找设备
    （`account_of_device_in_room`）。

### 4.5·二 「连上后自动离线」与「离线 + 直连」的矛盾（2026-11-27 修）

74. **多端口注册的「挑战风暴」**（连上后约 45 秒自动离线的根因）：
    客户端**同时向多个会合端口注册**（默认 `7000` 与 `7002`）——
    那是 NAT 画像的采样需要。每一轮它把**同一份证明**发给所有端口。
    服务端以前是「换发随机数 = 旧的**立刻作废**」，于是：
    端口 A 换发新随机数 → 端口 B 手里那份证明作废 → 端口 B 也换发 →
    客户端重算 → 回到起点。**两个端口互相作废对方的随机数**，
    客户端永远注册不成功 ⇒ `last_seen` 不再刷新 ⇒ 30 秒后账号 API 判离线。
    （45 秒 = 挑战有效期 15 秒 × 3：服务端作废一次、另一端口再作废一次、
    客户端重新握手再等一轮。）
    **解法**：换发随机数时**旧的在宽限期内仍然有效**
    （`CHALLENGE_GRACE` = 10 秒），验证时**所有有效随机数都要试**。
    宽限期过了旧随机数自动作废，防重放的安全性质不变。
    回环用例：`多端口注册_换发随机数不会让另一端口的证明失效`。

75. **重复的挑战要跳过**：服务端在「证明为空」时会**把同一个挑战重发一遍**
    （客户端刚注册、证明还没算出来，或者包丢了）。
    客户端每次都重算 + 重发注册是多余的 —— 记下算证明时用的随机数，
    认得出「还是那个随机数」就跳过。

76. **在线判定不能只看远程的 `last_seen`**（现场显示「离线 + 直连 + 395 ms」）：
    以前「在线」只看账号服务器说的 `last_seen`，于是远程一过期就显示离线——
    **哪怕本地链路明明是通的**（延迟都在测）。
    用户看到这种自相矛盾的东西，只能理解为「程序坏了」。
    **现在**：远程说在线**或**本地有活链路，任一成立就算在线
    （`merge_devices` 里判 `device.path.is_some()`）。
    但**不能**反过来变成「永远在线」：本地没链路且远程说离线 → 仍是离线。

77. **房间号推导只能有**一份**实现**：以前「凭据 → 房间号」这段逻辑在
    **三个地方各写了一份**（守护进程、安卓端、登录流程），
    安卓端那份**只认个人房间**（没有共享网络的分支）。
    ⇒ 「桌面端进了共享网络、安卓端还在个人房间」——
    两台设备在**不同的房间**里：互相看不见、界面全显示离线。
    现在只有 core 的 `api::account::room_id_of` 一份，三个调用方都用它。

78. **切进共享网络后要能切回来**：`room_key` 被换成网络的密钥后，
    账号自己的那份就丢了 ⇒ **再也回不去**「同账号设备都在这里」那张网。
    解法：凭据里多存一个 `own_room_key`（**永远保留**），
    「回到个人房间」= `room_key` 换回它 + `network_id` 清空。

79. **登录不要自动跳进共享网络**：以前是「没点名就进第一个网络」——
    账号一旦建过共享网络，**重新登录**就会跳进去，
    而**已经登录**的其它设备还留在旧房间里 ⇒ 同账号设备被拆散。
    现在登录**默认进个人房间**，共享网络是**显式**切换的。

80. **共享网络里要看「全网」的设备**：「有哪些设备」在个人房间里 =
    本账号的设备（`/api/devices`）；在**共享网络**里 =
    **所有成员**的设备（`/api/networks/devices`）。
    只查前者 ⇒ 共享网络里**别人的设备一台都看不到**。

### 4.5·三 登录参数里的「空串」（2026-11-27 修）

84. **「没选共享网络」不能发空串**：桌面端桥接把可选的 `network_id`
    发成了 `''`，而守护进程只把 `None` 当「没点名」——
    于是**每次登录**都在找一个 id 为空串的网络，直接报
    `参数不合法：没有这个共享网络（）`（界面上就是「登录不了」）。
    现在：桥接发 `null`；`commands.rs` 与守护进程的 `login_and_store`
    都把空串 / 纯空白归一化成 `None`（安卓端一直是这么做的）。
    **契约**：`network_id` 的「不选」只有一种表示 —— 缺省或 `null`；
    但**读的时候仍要容忍空串**（历史客户端、手写请求都会带）。

### 4.5·四 安卓端直连（2026-11-27 修）

81. **安卓 11+ 的 SELinux 会拦掉 `if_addrs` 的 Netlink 调用**：
    `if_addrs::get_if_addrs()` 只能拿到 `127.0.0.1` ——
    **全部局域网 IPv4 地址丢失** ⇒ 同一个 Wi-Fi 下的两台设备也没法直连
    （只能绕公网打洞；两边都在对称 NAT 后面时就是「永远连不上」）。
    解法：Kotlin 侧用 `NetworkInterface` 枚举（`getifaddrs()` 系统调用，
    **普通应用能调**）拿到真实地址，经 `ManagerConfig::extra_candidates`
    **追加**到候选里（core 侧补上主通道的端口）。

82. **`protect(fd)` 是跨线程的 JNI 调用**（要调到 Kotlin 那边），一次几毫秒：
    * **不能在交换板的写锁里跑**（池式打洞开 128 条通道 → 写锁被占住几秒
      ⇒ **整块板**的收发全卡住 → 错过打洞窗口）；
    * **不能在异步任务里直接跑**（占住一个 Tokio 工作线程几秒，
      几个链路一起开池就把运行时占满了）。
    现在：钩子移到写锁**外面**，开通道整体挪进 `spawn_blocking`。

83. **主通道要在「建网卡之后」补跑一次 `protect`**：
    主通道（0 号）是在**建虚拟网卡之前**建好的 ——
    那时 TUN 还不存在，`protect(fd)` **会失败** ⇒ 主通道一直没被保护
    ⇒ meshlink 自己的包被自己的虚拟网卡绕回来（**自吃自**），
    链路根本建不起来（界面显示「已入网」但数据不通）。
    解法：`Switchboard::reprotect_all()`，建网卡后补跑一次。

### 4.5·五 直连质量收敛（2026-11-27 评估后实施）

85. **共用 IPv6 通道不能按链路撤武装**（真 bug，多设备时才暴露）：
    IPv6 通道是**全板共用**的常驻通道（不占配额、关不掉），武装状态只有一份。
    以前 `Switchboard::release` 与 `upgrade::rollback` 都**无条件** `disarm_lanes(&[v6])` ——
    多设备房间里，**一条链路消失就会把别的还在用 IPv6 直连的链路一起打哑**：
    从 v6 通道进来的包被 `dispatch` 直接丢掉，20 秒后空闲超时，
    日志里只有一句「链路断开」，没有任何线索指向那条无辜的链路。
    现在：收尾/回退**不碰** v6 武装。没人用时留着武装是**无害**的 ——
    没有对应改写的包，`rewrite_addr` 原样返回真实来源地址，quinn 按
    「来源地址对不上任何连接」直接丢掉。回环用例
    `link::board::tests::release_keeps_shared_ipv6_lane_armed`。

86. **IP 泵 `route()` 不能每包整表克隆**：`Mesh::route` 以前每来一个出站包都调
    `Manager::members()`（`members_rx.borrow().clone()`）—— 整张成员表连同
    `String` / `Vec<SocketAddr>` 每包分配一次，1000 pps 下就是每秒上千次整表分配
    （安卓上直接是 CPU 与 GC 抖动）。现在 `Manager` 维护一张 `vip → node_id` 的
    **路由缓存**（`publish_members` 里重建），热路径查一次只克隆一个 id。

87. **保活与中继报到要降频**（移动端空口 / 耗电）：
    * `quic.rs` 的 `KEEP_ALIVE` 2 秒 → **10 秒**（NAT 映射寿命最短 60 秒，10 秒足够；
      保活是**双向**的，单向来一个包就重置空闲超时，失败检测速度仍由 `IDLE_TIMEOUT` 20 秒决定）。
    * 中继报到拆两档：**链路还没建好**时 500 ms（影响建连起步延迟），
      **链路建好之后** 3 秒（`RELAY_STEADY_INTERVAL`；中继会话 60 秒才回收）。
      这条循环是常驻的，N 个对端就是 N×2 pps 的常驻小包。

88. **断链日志要带「当前路径已持续多久」与「打洞结论」**：
    `Link` 记 `path_since`（路径变化时重置）与 `punch` 摘要（打洞结束原因 + 轮次）；
    `drop_link` 的日志拼进去。「直连走了 3 秒就退回去」和「直连稳定跑了 8 小时」
    是两回事，没有这两个数就只能去翻分钟级时间戳。

> **未做（有意）**：升级窗口（30 秒）过后**不重试** —— 重跑要两端各自重新开控制流、
> 重新协商，属于协议级改动（风险超出「不破坏现有直连稳定性」），
> 且重试会再次开满池式通道（安卓 `protect()` 与 fd 压力），留待单独设计。

### 4.5·六 跨平台服务化与 Web 控制台（2026-11-27 新增）

做「Linux / macOS 也能装成服务 + 浏览器能操作」时踩到的坑：

1. **systemd 的 `StateDirectory` 只认 `/var/lib/<名字>`** —— 数据目录换到别处时
   它用不上（目录得自己建），留着会让 systemd 在错的地方建目录。
   单元模板与 Rust 的渲染逻辑共用一份
   （`packaging/linux/meshlinkd.service`，Rust 侧 `include_str!` 引它），
   改一处两边都跟着变。
2. **单元刚改过时 `systemctl start` 是 no-op**（服务已经在跑）——
   装服务要显式 `stop` → `enable` → `start`，否则新参数不生效。
3. **launchd 不会替我们建日志目录** —— `StandardOutPath` 的目录不存在时，
   服务起不来，错误还很含糊（launchd 只说「服务没起来」）。
   装服务前先 `mkdir -p /Library/Logs/meshlink`。
4. **`launchctl bootstrap` 的域是 `system`，不是 `system/<标签>`** ——
   标签由 plist 里的 `Label` 决定。写错报「service already loaded」。
   已经加载过时先 `bootout` 再 `bootstrap`。
5. **`launchctl kickstart` 不带 `-k` 的话，已经在跑的服务会被当成「成功」
   而什么都不做** —— 要重启就带 `-k`（先停后起）。
6. **`service restart` 会把守护进程自己重启掉** —— 它就是那个被重启的服务。
   调用方（CLI / Web）会看到连接断开，这是**预期**的：
   CLI 把 `ApiError::Closed` 翻译成「守护进程正在重启自己，连接断开是正常的」
   （`crates/meshlink-cli/src/main.rs` 的 `cmd_service`）。
7. **「守护进程给自己装服务」不能一路同步做完**（2026-11-27 评审发现的）：
   `systemctl stop` / `launchctl bootout` 会把**守护进程自己**停掉 ——
   systemd 的默认 `KillMode=control-group` 还会把 cgroup 里的进程一起带走，
   launchd 的 `bootout` 同样会带走同一 job 里的进程。
   于是「停 → 重载 → 启用 → 起」的后半段**执行不到**，服务被留在 stopped。
   **解法**：把这段交给**脱离本进程**的 job ——
   Linux 用 `systemd-run`（临时单元，自己的 cgroup），
   macOS 用 `launchctl submit`（另一个 job）。
   守护进程自己判断「我是不是那个服务」：systemd 给 `INVOCATION_ID`、
   launchd 给 `XPC_SERVICE_NAME`（`service::running_as_the_service`）。
   **直接跑 `meshlinkd service install`（不是经 API）时没有这个问题** ——
   那个进程不是服务本身。
8. **令牌不能在浏览器的 `EventSource` 里走自定义头** —— 事件流只能放查询参数，
   于是令牌会出现在 URL 里（地址栏历史、访问日志）。
   前端取完就把地址栏里的令牌抹掉（存 sessionStorage），
   响应体里也**不回显令牌**（回显等于把它写进日志）。
9. **静态资源不能也鉴权** —— 界面加载完要请求 `/assets/*.js`，
   那些请求的 URL 里没有令牌。鉴权只加在 `/api` 上。
10. **平台专属代码要单独成文件** —— `service/linux.rs` / `service/macos.rs` 的
   「命令拼装 / 单元渲染 / 输出解析」是**纯函数且在所有平台都编译**，
   只有「真的执行命令」的部分按平台门禁。
   这样 Windows CI 上就能测 macOS / Linux 的代码路径
   （跟 `crates/meshlink-core/src/firewall/linux.rs` 一个路子）。

11. **Windows 上升级安装后，服务可能「消失」**（2026-12-01 真机踩坑）：
    NSIS 的 POSTINSTALL 会跑 `meshlinkd.exe service install`，而它自己要做
    「停 → 删 → 按新路径重建」；**旧实例没退干净、或者重建那一步没接上**时，
    机器上就只剩一个「已删除但仍在跑」的服务实例：
    `Get-Service` 还看得到（Running），但 `sc query meshlinkd` 报 **1060（服务不存在）**。
    **判据要看 `sc query`，不能只看 `Get-Service`** —— 这时候开机自启已经没了，
    桌面端也会报「没找到守护进程服务（meshlinkd）」。
    **修法**：管理员跑一次 `C:\Program Files\meshlink\resources\meshlinkd.exe service install`
    （它会按当前路径重建并启动），装完用 `sc query meshlinkd` 确认是 `RUNNING`。
### 4.5·七 Linux 上真机装服务（2026-11-30）

在一台 Debian（systemd 262）上真跑 `packaging/linux/install.sh` 时踩到的坑：

1. **systemd 的 `StateDirectory=` 会在**每次启动**时把状态目录**递归 chown 回
   `User=`/`Group=`** —— 安装脚本摆好的「`meshlink` 组可读」会被抹掉，
   桌面端就一直报「找不到本地 API 令牌文件」，
   而 `systemctl status meshlinkd` 是 active 的（看着像服务没问题）。
   **解法**：单元里写 `Group=meshlink`（systemd 拿它 chown），
   文件权限由守护进程自己摆（`crates/meshlink-daemon/src/access.rs`）。
   本机**没有**那个组时单元里不能写 `Group=`（systemd 报
   `Failed to determine group credentials` 直接起不来）→ 安装脚本把这行**注释掉**。
2. **守护进程没有 CAP_CHOWN** —— 单元把能力集砍到只剩 `CAP_NET_ADMIN`，
   所以它**自己 chown 不了**属主（`chown` 报 `Operation not permitted`）。
   属主只能交给 systemd（上一条），它自己只管 `chmod`
   （属主改自己的文件权限不需要额外能力）。
3. **用户的附加组要**重新登录**才生效** —— `usermod -aG meshlink` 之后，
   **已经登录的桌面会话**里跑的程序仍然不在那个组里，于是还是读不到令牌。
   装完服务得让用户重登一次（或手动把令牌拷到
   `~/.local/share/meshlink/api-token` —— 那是客户端的第二个候选目录）。
4. **桌面端的服务检测命令少了一个程序名** —— `unix_service_args()` 之前返回的是
   `["show", "meshlinkd", ...]`，而执行时直接拿 `args[0]` 当可执行文件跑，
   于是去跑一个叫「show」的程序 → `ENOENT` → 界面报
   「没找到守护进程服务（meshlinkd）」，**而服务其实装好了**。
   现在参数里第 0 个是 `systemctl` / `launchctl`。
5. **打包脚本没有可执行位**（git 里是 `100644`）—— 桌面端提示用户跑
   `packaging/linux/install.sh`，用户照着敲 `sudo ./packaging/linux/install.sh`
   得到的是「sudo: ./packaging/linux/install.sh：找不到命令」。
   已把 `packaging/` 与 `scripts/` 下的 `.sh` 全部改成 `100755`。
6. **Debian 默认没装 `iptables`** —— 守护进程的防火墙步骤直接报
   「防火墙入站放行失败：No such file or directory」，
   后果是**打洞永远不通**（入站 UDP 没放行）。
   `apt-get install -y iptables` 即可（`ufw` / `firewalld` 装了也一样）。
7. **桌面端没做单例** —— 连点两次图标就是**两个进程、两个托盘图标**、
   两份「被控宿主」登记。现在用官方 `tauri-plugin-single-instance`
   （**必须注册成第一个插件**，否则第二个实例已经建好自己的托盘了）。
8. **托盘的「退出」在 Linux 上是灰的** —— muda 在 GTK 上把「不支持的预置菜单项」
   渲染成 `set_sensitive(false)`，而 `PredefinedMenuItem::Quit` 不在 GTK 的
   支持名单里（只有 Copy / Cut / Paste / SelectAll / About / Separator）。
   改成普通 `MenuItem` + 自己处理退出（`app.exit(0)` →
   `RunEvent::ExitRequested` → `announce_exit`）。
9. **守护进程在 systemd 里没有 `CAP_DAC_OVERRIDE`** ——
   单元把能力集砍到只剩 `CAP_NET_ADMIN`，于是它**写不进用户 `0700` 的家目录**
   （`chown` / 写文件都是 `Permission denied`）。
   **解法**：写令牌镜像这件事交给**有特权的助手**做 ——
   `systemd-run` 起的**临时单元**是全权 root（与 `service::linux` 的
   `spawn_reinstall_job` 同一个套路），跑的是 `meshlinkd mirror`。
10. **「令牌镜像」是客户端能不能连上守护进程的关键**（不只是组权限）：
    客户端找令牌的顺序是「提权目录 → **自己家目录**里的非提权目录」。
    守护进程跑在 systemd / launchd 里时 `$HOME` 是 root 的家目录 →
    镜像落到 `/root` → 桌面端永远找不到令牌。
    现在守护进程会找出本机**交互式会话**的用户
    （Linux：`loginctl` 里 `Class=user` 且 `State=active`；
    macOS：`/dev/console` 的属主），
    把令牌写进他们的数据目录（`0600`，属主是那个用户），
    并且**会话列表变了就刷新**（有人登录/退出）——
    这样「装完就能用」「重启后登录也能用」都成立。
    与 Windows 那边给 `BUILTIN\Interactive Users` 授权是同一个取舍。
11. **「Could not connect to localhost: Connection refused」= 桌面端没开
    `custom-protocol` feature**（2026-11-30 真机踩的坑）：
    Tauri 的 `tauri` crate 看**有没有 `custom-protocol`** 来判断「还在 `tauri dev` 里没有」——
    没有就加载 **devUrl**（`http://localhost:1420`，Vite 开发服务器）。
    **光 `cargo build --release` 是不够的**（release 也一样连 1420！），
    要 `cargo build --release --features custom-protocol`；
    `pnpm tauri build` 会自己带上。
    症状很容易误判成「界面坏了 / 装坏了」——
    判别办法：在 1420 上起个监听，看有没有请求打过来（有 = dev 模式）。
    `apps/desktop/src-tauri/Cargo.toml` 里已经补了官方的 `[features] custom-protocol`。
12. **Linux 上拿主机名不能只读环境变量**（2026-11-30 真机踩的坑）：
    `HOSTNAME` 是 **bash 的 shell 变量**，默认**不导出**；
    systemd 拉起来的服务里更是压根没有这个变量 ——
    于是 `hostname()` 返回空 → **设备名退化成节点 ID**
    （`node.f54ef22baf9bfeb2`，界面上就是一串十六进制）。
    **修法**：unix 上拿不到就用 **`gethostname(2)`**（`libc::gethostname`，
    Linux / macOS 都有；不要读 `/proc/sys/kernel/hostname`，那只在 Linux 上有）。
    **另外**：账号里**已经注册过的**设备名还是老样子（节点 ID）——
    守护进程现在会认出来（`looks_like_node_id`）并**自动改成主机名**
    （`App::heal_own_device_name`：改账号服务器上的名字 + 改本地凭据 + 换内存里的别名），
    别的设备看到的也一起变了。
    安卓端没这个问题（它有「系统设备名」那条兜底，见 `apps/android` 的 `system_device_name`）。
13. **deb 安装包只装了桌面端，没装守护进程服务**（2026-11-30 修）：
    现象是装完 `.deb` 打开桌面端，界面报
    「没找到守护进程服务（meshlinkd）；先装一次服务：跑 packaging/linux/install.sh」，
    `systemctl show meshlinkd --property=LoadState --value` 返回 `not-found`。
    **根因**：Tauri 的 Linux deb 默认只把二进制放进
    `/usr/lib/MeshLink/resources/`，既没有把 `meshlinkd` 装到 `/usr/bin`，
    也没有 systemd 单元与维护者脚本 —— 桌面端只会找**已装的系统服务**，
    不会去执行资源目录里的那份副本。
    **修法**：`apps/desktop/src-tauri/tauri.linux.conf.json` 里加
    `bundle.linux.deb.files`（`/usr/bin/meshlinkd` + `/lib/systemd/system/meshlinkd.service`）
    与 `postInstallScript` / `preRemoveScript` / `postRemoveScript`；
    脚本在 `packaging/linux/deb/`：
    * `postinst`：建 `meshlink` 组 → `daemon-reload` + `enable` + `restart` →
      等 `/var/lib/meshlink/api-token` 生成后跑 `meshlinkd mirror`（桌面端读自己家目录那份）；
    * `prerm`：`remove` / `deconfigure` 时停服务；`upgrade` 时不动，`postinst` 再 restart；
    * `postrm`：`daemon-reload` + `reset-failed`；`purge` 时删数据目录与组。
    **另一个坑**：服务状态查询原来只查 `/etc/systemd/system/meshlinkd.service`，
    而 deb 的单元在 `/lib/systemd/system/` —— 会出现「服务明明在跑，`meshlink service status`
    却显示未安装」。现在 `unit_installed()` 直接问 systemd（`LoadState=loaded`），
    `current_forward_lan_listen()` 按 `/etc` → `/lib` → `/usr/lib` 的顺序读；
    `meshlinkd service uninstall` 遇到 deb 的包文件会拒绝（提示用 apt/dpkg 卸载），
    不会删 dpkg 的文件。
    **真机验证**（Ubuntu 26.10 / systemd 261）：`dpkg -i` 后
    `systemctl is-enabled meshlinkd` = `enabled`、`is-active` = `active`、
    `LoadState` = `loaded`；`/var/lib/meshlink/api-token` 与
    `~/.local/share/meshlink/api-token` 都在；新开的桌面端日志从
    「找不到本地 API 令牌文件」变成「已登记成被控宿主」。

### 4.5·八 同网段的直连被「主机路由」掐断（2026-11-30 修）

现象（Ubuntu 26.10，家用路由器出口）：本机与对端**在同一个网段**，
却一直是「中继」；体检显示「本机在对称 NAT 后面」。

**先排除端口问题**（别一上来就查防火墙）：

```bash
ufw status verbose          # 不活动
iptables -S | grep meshlink # -A INPUT -p udp -m comment --comment meshlink-inbound-udp -j ACCEPT
ip route get <对端的公网映射> # 出口正常
```

入站 UDP 是放行的，**端口没问题**。真正的原因有三个：

1. **同网段的候选被钉到了网关**（本轮修的真 bug）：
   守护进程给「成员的候选地址」钉 `/32` 主机路由到物理网关，
   连**同网段**的 `192.168.8.100` 也钉 →
   `ip route show` 里出现 `192.168.8.100 via 192.168.8.1` →
   同网段的包被迫绕路由器一圈（**hairpin**），而很多家用路由器根本不做 →
   表现就是「同一网段的两台机器连不上，只能走中继」。
   **修法**：钉之前先看这个地址是不是落在**本机直连的网段**里
   （`router::on_link_nets()`，按各网卡地址的前缀长度算）；
   是就别钉（它本来就该直接走网卡）。IPv6 同样处理
   （同一个 `/64` 里的对端 IPv6 也不该钉）。
2. **IPv6 的 `/128` 主机路由从来没执行过**（本轮修的真 bug）：
   `crates/meshlink-core/src/router/unix.rs` 里写成了
   `run_cmd(argv[0], &argv[1..])` —— 而 `argv[0]` 是参数 **`-6`**，
   不是可执行文件名 → 等于去执行一个叫 `-6` 的程序 → 永远 ENOENT。
   于是「IPv6 主机路由」一条都没加上过，而且每轮都失败一次（日志里刷屏）。
   **修法**：程序名自己写（Linux 是 `ip`、macOS 是 `route`）。
3. **剩下的是 NAT 本身的限制，不是 bug**：
   本机路由器的 NAT 是**对称型**（换个目的地，外部映射端口就变：
   `203.0.113.10:7000→…:15804`、`203.0.113.10:7002→…:9102`）。
   两端都是对称 NAT 时，IPv4 打洞按设计就建不起来（§4.5 第 5 条）——
   本次能直连是因为**IPv6**（同一 `/64`，不走 NAT）与
   「对端是锥形 NAT 的那次 IPv4 打洞」。

**修完的真机结果**（同一条链路、同样的网络）：

```text
修前：链路 [node.7a973a5:relay、node.c5c9fea:relay]，平均延迟 720 ms
修后：链路 [node.7a973a5:direct、node.c5c9fea:direct]，平均延迟 180 ms
```

`ip route show` 里不再有 `192.168.8.100 via 192.168.8.1`，
日志里也不再刷「加 IPv6 主机路由 … 失败」。

**还没解决的**（设计上的取舍，不是 bug）：

* **池式打洞不看内网候选**：两端都是对称 NAT 时方案是「池式打洞」，
  而池式只用**对端上报的公网地址**（`link/punch/targets.rs` 里明确不收内网候选，
  因为跨网时那条路会「切换成功但之后静悄悄地断掉」）。
  ⇒ **同一网段 + 双方对称 NAT + 双方都没有 IPv6** 时仍然只能走中继。
  要修就得让链路层知道「对端候选与本机**直连网段**同网段」时把内网候选也纳入探测
  （本轮已经把「本机直连网段」查出来了：`router::on_link_nets()`，
  但还没往链路层传）—— 动 `link/` 之前先读本节与 §4.5 其它条目。
* **同一个路由器后面的两台机器**（公网 IP 相同）：池式打洞是「往对端公网 IP 喷端口」，
  等于往自己家路由器的 WAN 口喷，路由器不 hairpin 就必然失败。

### 4.6 组网层

21. **MTU 不能写死**：`min(各链路 max_datagram_size()) − 1 − 20`；
    没有链路时 `mesh.mtu()` 是 **0**，建网卡要用保底值 **1141**（1162 − 1 − 20）。
22. **超 MTU 的 IP 包直接丢**（还没做分片），所以网卡 MTU 必须配成 ≤ `mesh.mtu()`。
23. **虚拟 IP 表读不了要从空表继续**：docker 里 bind mount 的 `./data` 属主是 root 时，
    表读不了。服务端要照常启动并打日志（路径 + 原因 + errno），只是 IP 重启后会变。
24. **令牌要写两个目录**：守护进程跑在提权目录（Windows `%ProgramData%\meshlink`），
    界面与 CLI 在未提权目录（`%APPDATA%\meshlink`）—— 不写两份，界面永远连不上。
    Windows 上还要给提权目录那份加 `icacls` 只读授权。
25. **别在文档或仓库里写服务器凭据、令牌、口令**。

### 4.7·一 串流远程桌面二期（2026-11-29 实施时踩的坑）

31. **守护进程在 Session 0 看不到用户的输入桌面**：`OpenInputDesktop` 只能在 Session 1 里可靠。
    跨会话起 helper 时，**探测（哪个桌面 / 锁没锁）要在 helper 里做**，不能放守护进程。
32. **`CreateProcessAsUserW` 要带 `TOKEN_ADJUST_DEFAULT`**：只给 `TokenPrimary` + `DuplicateTokenEx`
    再 `SetTokenInformation(TokenSessionId)` 会 `0x80070005`（拒绝访问）。
    补上 `TOKEN_ADJUST_DEFAULT` 后成功（原型实测 `CreateProcessAsUser 成功 pid=15420`）。
33. **helper 的 `STARTUPINFO.lpDesktop` 要写 `winsta0\Winlogon`**：落在 `Default` 桌面
    的话，锁屏画面能抓到，但**密码框注不进去**（安全桌面上的窗口完整性级别更高，`SendInput` 返回 0）。
34. **MFT 的 `ProcessOutput` 第一次必返 `MF_E_TRANSFORM_STREAM_CHANGE`（`0xC00D6D61`）**：
    要重新 `SetOutputType` 再重试。不处理就**永远出不来帧**（表现为「会话建起来了但没画面」）。
35. **`ProcessInput` 要等 `METransformNeedInput` 事件**：提前送会 `MF_E_NOTACCEPTING`（`0xC00D36B5`）。
    而**等这个事件之前不能阻塞在 `GetEvent` 上**（命令还没来时会死等）—— 没帧待送时用 `NO_WAIT` 轮询。
36. **输入帧要留到出输出时再出队**：`ProcessInput` 成功就把帧从队列里删掉的话，
    `ProcessOutput` 时找不到对应的时间戳。
37. **`IMFActivate` 在 windows-rs 0.62 里没绑 `GetAttributes`**：MFT 的友好名（`Intel® Quick Sync…`）
    读不到。**`IMFActivate` 在 windows-rs 里 `Deref` 到 `IMFAttributes`** ——
    直接 `activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, …)` 就能拿到。
38. **`MFTEnumEx` 的 `guidMajorType` 填 NV12 / H264 是枚举不到东西的**：
    major type 必须是 `MFMediaType_Video`，NV12 / H264 只能填在 `guidSubtype`。
39. **`EnumDisplaySettingsExW` 的 `lpdevmode` 是裸指针**（不是 `Option`），
    `EnumDisplayDevicesW` 的参数顺序是 `(lpdevice, idevnum, lpdisplaydevice, dwflags)`。
40. **前端 `parseSps()` 遇到 scaling list 直接 `return null`** → 只能回退到固定的
    `avc1.42E01E`（Level 3.0），**解不了 1080p / 4K**（WebCodecs 直接拒 → 黑屏）。
    修了两处：① 按规范跳过 scaling list（`nextScale == 0` 时后面没数据）；②
    拿不到 SPS 时按分辨率选 level（`fallbackCodecFor`）。
41. **命名管道客户端 `CreateFileW` 的 `dwCreationDisposition` 必须是 `OPEN_EXISTING`（值 3）**：
    写成 `Default::default()` 就是 **0**（不是合法创建方式），`CreateFileW` 直接返回
    **`ERROR_INVALID_PARAMETER`（`0x80070057`）** —— 症状极具迷惑性：**server 端建管道一切正常，
    客户端就是永远连不上**，表现为「helper 一直没反应 / 锁屏功能整条链路是死的」。
    （`FILE_CREATION_DISPOSITION` 的 `Default` 是 derive 出来的 0，而 `OPEN_EXISTING` 常量是 3。）
    定位手段：用 .NET 的 `[System.IO.Pipes.NamedPipeClientStream]` 交叉验证同一个管道 ——
    .NET 能连上就说明是客户端参数问题，不是管道实例问题。
42. **`CreateFileW` 在「管道实例存在但当前用户无权访问」时会**一直阻塞**（不报错）**：
    管道 ACL 是 `D:(A;;GA;;;SY)(A;;GA;;;BA)`（只放行 SYSTEM 与管理员），
    普通用户进程连上去会把调用线程永久卡死。
    解法：连之前先 `WaitNamedPipeW(name, 超时)`，超时后明确报错（「多半是 ACL 不允许当前用户访问」）。
43. **server 端 `CreateNamedPipeW` 的 `dwOpenMode` 建议带 `FILE_SHARE_READ | FILE_SHARE_WRITE`**：
    MSDN 要求（客户端 `CreateFile` 的 `dwShareMode` 必须是 0，靠 server 侧开共享来放行）。
    注意 `FILE_SHARE_*` 是 `FILE_SHARE_MODE` 类型，要显式转成 `FILE_FLAGS_AND_ATTRIBUTES` 才能位或。
44. **`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的 Job 句柄必须在会话期间一直持着**：
    `AssignProcessToJobObject` 不会给子进程创建 Job 句柄；如果在 `spawn_helper` 里绑完立刻
    `CloseHandle(job)`，等于关闭了最后一个 Job 句柄，内核会在微秒级内把刚创建的 helper 杀死。
    必须用 `HelperJob` RAII 守卫挂在 `SecureSession` 上，直到会话结束再随 `drop` 关闭。
45. **Win32 命名管道双线程并发读写必须开 `FILE_FLAG_OVERLAPPED` + 读写各自独立事件句柄**：
    非重叠管道句柄（即使 `DuplicateHandle` 复制一份）在 NT 内核里共享同一个 `FILE_OBJECT.Lock`，
    读线程阻塞在 `ReadFile` 等命令时，写线程的 `WriteFile` 会被内核同步锁永久卡死。
    且 `NamedPipeServer::drop` 绝不能无条件 `DisconnectNamedPipe` + `CloseHandle`（否则 `accept`
    返回后线程退出就会踢断并关掉 `NamedPipeConn` 正在用的底层句柄）。
46. **桌面端连 `role=secure` 与 helper 进程初始化存在启动竞态**：
    桌面端收到 `Hello` 后约 80ms 就连 `role=secure`，此时新拉起的 helper 往往还在初始化未完成管道握手；
    守护进程 `accept_secure` 必须通过 `Notify` 异步等待 helper 就绪，不能看 `conn.is_none()` 就直接拒连。
47. **Windows 11 的锁屏时钟壁纸由 SYSTEM 级的 `LogonUI.exe` 承载在 `Default` 桌面上**：
    画面虽在 `Default` 桌面可抓，但普通用户进程的 `SendInput` 会被 UIPI 拦截返回 0；
    因此 `LockApp` 态的输入去向也必须走 `SYSTEM` helper，且 helper 主线程要通过
    `OpenInputDesktop` + `SetThreadDesktop` 动态跟随当前活跃输入桌面，并开启 Per-Monitor V2 DPI。
48. **同一进程对同一块显示器只能建一个 `IDXGIOutputDuplication`**：
    二次调用 `DuplicateOutput` 必返 `E_INVALIDARG (0x80070057)`；锁屏切换触发 `ACCESS_LOST` 后要定时重试
    重建 DXGI，且 GDI 兜底与 helper 的 GDI 抓屏都必须用 `GetCursorInfo` + `DrawIconEx` 画进鼠标光标。
49. **换编码器时 `wants_nv12` 必须读新编码器，不能读替换前的旧编码器**：
    先读占位软编（`false`）再赋值硬编（`true`）会导致首帧直出 I420 被硬编丢弃；
    同时 `SetDisplay` 改分辨率后必须同步更新 `InjectGeometry` 的流宽高。
50. **tokio 的 `TcpStream::into_std()` 不会把 socket 设回阻塞**（2026-11-29 修的真 bug）：
    文档原话是「返回的 `std::net::TcpStream` 的 nonblocking 仍是 `true`」。守护进程把桌面端的
    `role=secure` 连接交给阻塞线程后没调 `set_nonblocking(false)`，第一次 `read()` 立刻返回
    `WouldBlock`，被当成「桌面端断开」给 helper 发了 `STOP` —— **helper 连上 18ms 就被杀**，
    整条安全桌面通路因此从未通过（真机：锁屏不能操作、登录界面黑屏）。回归测试：
    `桌面端写到安全通道的字节能原样送到_helper`（同时覆盖 TCP → 管道方向，之前只测过反向）。
51. **同步的抓屏调用不能跑在异步任务里，`JoinHandle::abort()` 打断不了它**：
    切到安全桌面后 `AcquireNextFrame` 要 5 秒才返回，抓屏任务几乎永远在同步调用里 ——
    会话结束了它还在转：占着 DXGI 复制对象（下一个会话建不出来）、拖住整个运行时
    （安全桌面通道的读任务、心跳都排不上队），30 分钟刷了 **15.8 GB** 日志。
    现在抓屏与编码两级都是 `spawn_blocking`，停工靠 `AtomicBool`（每个阻塞调用前后都看），
    `serve_with_hello` 等管线收工（上限 8 秒）再返回。回归测试：
    `抓屏线程收到停工信号后必须收工`、`抓屏持续失败时按退避重试而不是空转`。
52. **DXGI 报 `DXGI_ERROR_INVALID_CALL (0x887A0001)` 时必须丢掉复制对象**（处置表 `dxgi_action`）：
    桌面切走后保留复制对象只会每次取帧都报同一个错 —— 旧实现「返回没帧 + 每次打一条 warn」
    就是一毫秒几百圈的空转。现在一律丢掉复制对象退到 GDI，重建按 1 秒节流，
    失效 / 恢复的日志 30 秒最多一条。这时 GDI `BitBlt` 也会报**拒绝访问**（`0x80070005`），
    画面由 helper 提供、抓屏循环按退避重试，解锁后自动恢复。
53. **桌面端日志的文档写着「5 MB 轮转」，实现却是 `rolling::never`** —— 日志文件必须有硬上限：
    现在单份 8 MiB、保留 3 份（`logging.rs::SizeRotatingFile`），打开时已超限的旧文件先转存。
54. **helper 抓登录界面：一步到位的 `StretchBlt`（屏幕 DC → 目标尺寸的 DIB 段）+ 光标按比例画**：
    先全尺寸 `BitBlt` 再缩放要多拷 25 MB（3~4 fps），一步到位约 6~7 fps；瓶颈是从 `Winlogon`
    桌面读 600 万像素本身（约 130ms），`HALFTONE` 与 `COLORONCOLOR` 实测几乎没差（取前者，文字不发糊）。
    Win11 的锁屏画面只认「有意义的按键」：`Esc` / 方向键能收起时钟切到登录界面，**单独按 Shift 不能**。
55. **一台锁着屏的 Windows 就能验 helper 的整条本地管线**（不用第二台机器）：
    `cargo build -p meshlink-daemon --bin meshlinkd --example secure_helper_harness`，
    再以管理员身份跑 `target/debug/examples/secure_helper_harness.exe --helper <meshlinkd.exe> --out C:\ProgramData\meshlink-spike`
    （文件头有完整命令）。它扮演「守护进程 + 桌面端」，靠本机的 `MeshlinkSpike` 原型服务
    （`target/spike-secure-desktop`，只建不启动的 Manual 服务，读 `launch.txt` 拉起 helper 后自退）
    把**真实的** `meshlinkd secure-desktop-helper` 以 SYSTEM 身份拉进当前会话。
    实测（HOST-A）：连接 100ms 左右、`Esc` 后 1 秒内切到 `LogonUi`、登录界面 6~7 fps、
    末帧里账号 / PIN 框 / 链接清晰、`STOP` 后正常退出。
56. **这台机器的显示配置会自己变**：物理屏休眠后只剩虚拟显示器（3048x2032），
    DXGI 的 0 号输出也可能是虚拟屏 —— 抓屏尺寸、主屏都以运行时为准，别在代码里写死。
57. **Intel 的硬编 MFT 会直接崩进程**（`mfx_mft_h264ve_64.dll` 24.4.30.0，`0xc0000005`，事件查看器
    `Application Error` 1000 / WER 1001 有记录）：真机上 `SetDisplay` 把流改到 3840x2160@60、
    新 MFT 刚建起来就崩，整个桌面端跟着没了。**单测里复现不出来**：`硬编_规格实测`
    （5 个规格各跑一遍）、`硬编_并发重建实测`、`硬编_真实抓屏重建实测` 都好好的。
    所以不能指望「修掉崩溃」，要指望「崩了能回来」：
    ① 守护进程拉起桌面端（58）；② 主控端重连（59）；③ 硬编同一时刻只留一个实例、
    旧的按规矩发 `END_OF_STREAM` / `END_STREAMING` 再释放（`mf.rs::end_stream`；
    `SetDisplay` 里先彻底释放旧的再建新的，中间用占位的空编码器顶一下）。
    以后要查「哪个规格能编」，跑
    `MESHLINK_MFT_SPIKE=3840x2160x60 cargo test --lib 硬编_规格实测 -- --ignored --nocapture`
    （**一个规格一个进程**：崩了会带走整个测试进程）。
58. **桌面端崩溃后由守护进程拉起来**（`desktop/relaunch.rs`）：桌面端登记时上报 `exe_path`；
    控制连接断了、又没收到 `desktop_host_unregister` → 等 2 秒 → 拉起。三个边界都是真机教训：
    * **只拉「安装包里的那一份」**（路径与守护进程自己的位置对得上，`expected_desktop_exe`），
      开发目录里的不拉 —— SYSTEM 服务不能按客户端上报的任意路径起进程；
    * **以登录用户的身份起**（`WTSQueryUserToken` + `CreateEnvironmentBlock` + `winsta0\Default`），
      不是 helper 那套「SYSTEM token 改会话」；崩溃前后是同一个进程身份；
    * **限频**（10 分钟 3 次、间隔 5 秒）+ **等 2 秒**：注销请求和控制连接的 EOF 走两条连接，
      谁先到没有保证，所以先等一下再看「是不是自己退出的」（`exit_announced`）。
    桌面端这边在 `RunEvent::ExitRequested` 里发注销（`register::announce_exit`，
    自带一次性小运行时 + 400ms 限时，守护进程不在也不拖慢退出）。
59. **主控端以前不知道会话已经没了**：帧端口一关 `pump_frames` 就安静地返回，界面停在最后一帧上，
    一点鼠标才报「这个串流会话已经结束了」。现在帧泵发 `meshlink://remote-closed`
    （`End` 帧或读失败都发；Web 桥在 HTTP 流里解 `End` / 流断），store 置 `ended`，
    页面显示「连接已断开，正在重连…」并每 2 秒 `reopen` 一次、最多 6 次，接上就恢复画面，
    接不上才报「连接已断开」。自己点「断开」走 `close()`，不算。
60. **`format!` 的字符串里混进真实换行是颗雷**（第二颗，第一颗在 `register.rs`）：
    `desktop_view.rs` 的帧端口握手行写着 `}}` + 真实换行 + `{}`
    —— LF 检出时凑巧能跑，**CRLF 检出（`core.autocrlf=true` 重新 clone）时 `\r` 会混进令牌行**，
    握手直接失败、一帧都收不到。看到字符串字面量横跨两行就要查。
61. **`follow_viewer` 要按物理像素算**：`getBoundingClientRect()` 给的是 CSS 像素，
    高分屏（200% 缩放）上直接拿来当编码尺寸，画面是按一半的分辨率编、再放大显示 —— 发糊。
    现在乘 `devicePixelRatio`。
62. **`tokio::spawn` 出来的子任务不受父任务 `abort()` 影响**（2026-11-30 修的真 bug）：
    `register.rs` 的 `run_host_loop` 里派生了三个任务（控制长连接、预连供给、会话服务），
    守护进程重启后调用方 `abort()` 了 `run_host_loop` **本身**，
    可这三个孩子还在跑 —— 它们拿着**已经作废的旧 `host_port`** 每两秒重试一次，
    日志里一直刷「连宿主端口失败（连接被拒绝）」「控制连接失败（稍后重试）」。
    **修法**：三个任务都要看 `shutdown` 信号（`watch::Receiver<bool>`），
    退避用 `nap_or_shutdown`（`select!` 睡到点或被叫停），发送端没了也当该停。
    回归测试：`被叫停就立刻返回` / `发送端没了就当该停`。

### 4.7 安卓

26. **`tauri.conf.json` 里必须有 `app.windows`**：漏了它一个 webview 都不创建，App 起来是白屏
    （Rust 侧、插件、前台服务全都正常，只有界面空着）。
27. **`VpnService.protect(int)` 在 API 36/37 的公开 SDK 里是实例方法**（不是 static），
    得拿一个 `MeshVpnService` 实例来调。
28. **`VpnService.acquire()` 只在 `onCreate` 放行等待方是不够的**：
    `vpn_stop` 之后服务已经建过，再 `startForegroundService` 只走 `onStartCommand`，
    于是 10 秒超时（`MeshVpnService 启动超时`）。`onCreate` / `onStartCommand` / `onDestroy` 都要放行，并加重试。
29. **类名要写全名**（`cn.meshlink.vpn.MeshVpnService`）：库里的 `.MeshVpnService` 会按 **app** 的包名解析，
    合并进 app manifest 后就找不到类。
30. **没开 Windows「开发者模式」时建不了符号链接**：`tauri android build` 最后一步要把
    `libmeshlink_android_lib.so` 符号链接进 `jniLibs/<abi>/`，`CreateSymbolicLink` 被拒。
    `scripts/build-android.ps1` 会自动走「手工模式」：直接 `cargo build` 出 .so → **复制**进 `jniLibs` →
    `gradlew assembleUniversalDebug -x rustBuild<Arch>Debug`（`-x` 掉 tauri 的 rust 任务，否则它又去建链接）。
31. **AVD 的真实名字是 `Medium_Phone_API_37.0`**（不是 `Medium_Phone`）；
    Git Bash 里 `HOME` 是 POSIX 路径，emulator 认不出，要设 `ANDROID_AVD_HOME`。
32. **安卓的 TUN fd 由 `VpnService` 给**，`tun-rs` 不能自己建网卡 → 只能用 `TunIo::from_fd`；
    而且 meshlink 自己的 UDP socket 必须 `protect(fd)`，否则包被自己的虚拟网卡绕回来。
33. **`target_os = "linux"` 在安卓上不成立**（安卓是 `target_os = "android"`）：
    `crates/meshlink-core/src/router/` 的门控一开始只认 Linux / macOS，
    于是 `meshlink-core` 在安卓上编译不过（`cmd::linux_*` / `parse_v6_gateway_linux` 不存在）。
    现在的做法：**安卓不碰系统路由** —— 虚拟网段的路由是 `MeshVpnService` 建 TUN 时用
    `addRoute("100.66.0.0", 16)` 建的，应用也没权限改系统路由表；
    所以 `router` 的安卓分支全是**空操作**（加删路由按成功算，`physical_gateway` 明确报错）。
    **代价**：安卓专属的分支 CI 覆盖不到（CI 只跑 windows-latest），
    改 `router/` 后要用 `cargo check -p meshlink-core --target aarch64-linux-android --features tun` 自查
    （`ring` 等 C 依赖要 NDK 的 clang，得先设 `CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER`）。

34. **安卓端也要有共享网络**（2026-11-27 补）：以前只有桌面端能建 / 加 / 切网络，
    安卓端的 `Bridge` 里没有那几个方法 → 界面把「共享网络」那一段收起来了。
    现在**桌面端与安卓端的能力一致**（六个网络命令）。
    房间号必须用 **core 的 `api::account::room_id_of`** ——
    安卓端自己算的话会**少了共享网络的分支**，两端就不在一个房间里（见 §4.5·二 第 77 条）。

91. **串流远程桌面的四个坑**（2026-11-28 补）：

    * **桌面端与安卓端在 git worktree 里构建不了**：cargo 向上找 `Cargo.toml` 时
      找到了**主仓库的根**（worktree 路径嵌在主仓库路径内部），报
      「current package believes it's in a workspace when it's not」。
      **修法**：给这两个独立工程显式加 `[workspace]` 段 —— 它们本来就是独立工程，
      加了之后主仓库与 worktree 都能构建。
    * **桌面端的远程桌面必须自持一条 `Client`**：界面命令走 `AppState.client`，
      那把锁是**整段持有**的，`Client` 内部还有 `call_lock` 串行化。
      60 Hz 的输入事件走那条路会与状态轮询互相排队，
      握手期间更会把**整条命令面冻住**。
    * **Tauri 的 `Channel` 与 `Option<Channel>` 不兼容**：带 Channel 参数的命令
      必须**直接**用 `Channel<T>`（它靠 `CommandArg` 特殊处理），
      包在 `Option` 里就编译不过；而没有 Channel 参数的命令**不能带 `<R: Runtime>` 泛型**
      （`generate_handler!` 展开时推不出来）。
    * **std 的 `Mutex` 守卫不能跨 `.await`**：守护进程与桌面端的会话表都用
      std 锁（读锁不是 `Send`）。写半部用「`take` 出来 → 写完 → 放回去」的写法，
      不要把守卫握在手里过 `.await`。

92. **串流帧的颜色格式选了 I420 而不是 NV12**（2026-11-28）：
    crossdesk 用 NV12，但 `openh264` crate 的 `YUVBuffer` / `YUVSlices` 是
    **I420 平面**（OpenH264 内部也是 I420），产 I420 可以直接喂进去，
    少一层转换、少一个出错的地方。两者都是 12 bpp、色度 2×2 下采样，视觉等价。

93. **Windows 抓屏用 DXGI Desktop Duplication 而不是 `windows-capture`**（2026-11-28）：
    后者走 `GraphicsCapture` API，**要用户在系统 UI 里选一个窗口**，
    对「被控」场景不合适（被控的人不该被打断）。DXGI 直接复制整个桌面，无声无息。
    `windows` crate 0.62 的 API 是 PascalCase、`DuplicateOutput` 在 `IDXGIOutput1` 上、
    `DXGI_OUTDUPL_FRAME_INFO` 里**没有宽高**（要从显示模式拿）——
    写之前先查一遍那个版本的签名。

94. **串流远程桌面真机三轮排障的全记录**（2026-11-28，两台 Windows 真机）：
    每一条都有日志实锤，按发现顺序：

    * **DXGI `AcquireNextFrame` 超时 0 永远等不到首帧**：屏幕静止时 DXGI **不出新帧**，
      超时被当错误抛掉 → 主控端永远黑屏。超时不是错误，交回上一帧。
    * **`DuplicateOutput` / `D3D11CreateDevice` 报 `E_INVALIDARG (0x80070057)`**：
      两个原因叠加 —— ① 枚举输出时**丢了它所属的适配器**，设备用「默认适配器」建；
      ② **传非空 `pAdapter` 时驱动类型必须是 `D3D_DRIVER_TYPE_UNKNOWN`**
      （传 `HARDWARE` 按规范直接报参数错误）。两个都改才过。
    * **桌面纹理不能直接 `Map`**：`AcquireNextFrame` 给的是 GPU 默认纹理，
      必须先 `CopyResource` 到 `D3D11_USAGE_STAGING` + `CPU_ACCESS_READ` 的纹理；
      `AcquireNextFrame` 成功后**无论如何都要 `ReleaseFrame`**（用 RAII 守卫），
      漏一次后面全报 `0x887A0001`。
    * **建宿主失败毫秒级重试**：抓屏器建不起来时供给任务毫秒级补连、宿主毫秒级重试，
      日志瞬间 1.4 MB。退避 + **预连阶段不建抓屏器**（真正认领会话才建）。
    * **帧端口握手不对称**：桌面端写了握手行后 `read_line` 读回两行，
      而守护进程**从不回写** → 帧泵永远卡在第一帧之前。
    * **帧端口送裸负载**：直接 `write_all(负载)`，桌面端按 TCP 分片读到什么推什么，
      一帧被拆成两半就全乱 → 帧端口与 Web 端点统一送**帧协议**，桌面端 `read_frame` 分帧。
    * **迟到的订阅者丢关键帧**：主控端是握手之后才连帧端口的，宿主发得快一点，
      前几帧（含唯一的关键帧）在订阅之前就丢了 → `FrameHub` 缓存最近一个 GOP，
      订阅时先补发；`End` 之后缓存保留到最后一个读者离开。
      **这条是端到端集成测试抓出来的**（`crates/meshlink-daemon/tests/desktop_e2e.rs`）。
    * **桌面纹理宽高 ≠ 显示器宽高**：DPI 缩放下 `DesktopCoordinates` 是逻辑像素，
      宽高要从复制对象的 `ModeDesc` 或纹理本身拿（物理像素）。
    * **宿主桥接的三个生命周期问题**：① 桌面端重启再登记被拒（「已经有桌面端在登记了」）
      → 新登记**顶替**旧登记；② 守护进程不知道宿主死了（登记走 NDJSON 命令连接、
      命令结束就断）→ 加 `role=control` **控制长连接**，断了自动清宿主；
      ③ 预连池里可能混进对端已关的死连接 → 取连接时 `try_read` 探活。
    * **前端 codec 字符串是猜的**：`avc1.6400xx` 与 OpenH264 的 SPS 对不上时
      Chromium 对每个 chunk 都报错 → 从第一帧的 SPS 解出 profile/constraints/level。
      **SPS 解析本身有两个坑**：`chroma_format_idc` / `bit_depth` / `scaling_list`
      只有 High 及以上才有（Baseline 无条件读会让后面全部错位）；
      位读取器的越界判断要看「当前字节还有没有剩余位」而不是「位置到没到末尾」。
    * **P 帧先于关键帧喂进解码器**：解码器报错后不可恢复 → `KeyframeGate`：
      见到带 SPS/PPS 的 IDR 之前丢掉一切。
    * **`[object Object]`**：bridge 抛的是 `{kind, message}` 普通对象，
      `err instanceof Error` 为 false → 统一用 `errorMessageOf`。

    **排障入口**：桌面端日志在 `%APPDATA%\meshlink\meshlink-desktop.log`
    （GUI 没控制台，`logging.rs` 把 tracing 写进文件），守护进程日志在
    `%ProgramData%\meshlink\meshlinkd.log`。两边对时间线看。

### 4.7·二 串流远程桌面「进入即黑屏」的六条根因（2026-11-29）

这一轮是**只看代码 + 真机日志**定位的（用户反馈：进到远程桌面就黑屏）。
六条根因互相叠加，缺一条都还是黑屏：

62. **自动跟随把 4K 屏协商成 4K60，硬编 MFT 直接崩**（最大的那条）。
    `follow_viewer` 用主控窗口的**物理像素**发尺寸，4K 屏上就是 3840×2160；
    协商的上限当时写的是「4K60」→ 被控端建 4K60 的 Intel 硬编 →
    `mfx_mft_h264ve_64.dll` 访问冲突 → 整个桌面端没了 → 主控端黑屏。
    **现在有安全上限**（`negotiate::SOFT_CAPS` / `HW_CAPS`）：
    软编 1080p30、硬编 1440p60，**4K 只允许「显式改显示模式」**，
    不参与自动跟随；主控端也再夹一层（`VIEWER_MAX_W/H` = 2560×1440）。
63. **屏幕静止时一帧都不出**。DXGI 只在有新画面时给帧，而「没新帧就 continue」
    → 会话开始 / 换编码器 / 要关键帧这三个时刻**恰好屏幕没动**时，
    主控端永远等不到第一帧。
    现在：会话开始 / 换编码器 / 要关键帧都会**重发缓存帧**（`force_frame`），
    静止时每 1 秒补一帧、每 2 秒强一个 IDR。
64. **帧通道容量比 GOP 缓存小，`End` 被挤掉**。缓存最多 64 帧、通道只有 8：
    迟到的订阅者补发缓存时第 9 帧就把 `End` 挤没了 → 帧端口客户端一直挂到
    TCP 超时（界面停在最后一帧 / 黑屏）。
    现在通道容量 = `GOP_CACHE_MAX + 8`，并且**补发在订阅之前完成**
    （持订阅锁补发，新帧不会插到关键帧前面）。
65. **硬编不一定输出 Annex-B**。厂商 MFT 可能给 AVCC（4 字节长度前缀），
    前端 `findSps` / WebCodecs 都解不了 → 永远黑屏。
    现在首帧一验（`looks_like_annexb`），不对就**当场换软编**（OpenH264 一定
    是 Annex-B），并把本会话的 `prefer_hw` 关掉。
66. **主控端的心跳/超时只有一个来源**。被控端 15 秒收不到任何帧就判会话死，
    而以前只有界面每 500ms 的反馈算「收到帧」—— 窗口最小化 / 浏览器后台节流后
    反馈可能一分钟才发一次，被控端会误判会话已死。
    现在：守护进程每 2 秒发一次心跳（与界面是否在前台无关），
    主控侧 10 秒读超时、桌面端帧端口 15 秒读超时。
67. **`HelloAck` 之前会卡在硬编初始化上**。MFT 初始化是同步调用，
    卡住就把 `HelloAck` 与整个运行时一起拖住（界面一直「连接中」）。
    现在建编码器**放阻塞线程 + 3 秒超时**，超时回落软编；
    硬编建不起来时按软编上限**重新协商一次**（1440p60 → 1080p30）。

另外顺手修掉的：

* **守护进程的 API 在链路断开时会卡死**：`status()` / `local_devices()` /
  `refresh_status()` / `log_heartbeat()` 曾经在**持有状态读锁**时调链路层的方法，
  而链路层的任务又要拿写锁 → 互等。现在一律「先克隆、立刻出锁，再调链路层」。
* **反馈驱动的码率/帧率调整从来没作用到编码器上**：`decide()` 的结果只存在
  会话状态里。而且 `lost_frames` 是**累计值**，直接当增量用 → 只要丢过一帧
  就永远判成拥塞。现在先做差（`control::sample`），再把 QP 映射成码率、
  把帧率写回抓屏节拍。
* **安卓端的能力位写死为 0** → 界面一切换分辨率就报「对方不支持」。
  现在安卓端声明 `caps::ALL`，并补上心跳、`SecureState` / `SetDisplayAck` /
  `DisplayModeList` 的转发。
* **Web 端把 `End` 帧当成 `0x06`**（实际是 `0x07`，`0x06` 是反馈）→
  会话结束永远收不到 → 界面不重连。现在按正确的帧类型分发。
* **「会话被结束」事件可能在界面注册监听之前就到**（帧泵在命令返回前就开跑）→
  事件丢了就永远停在最后一帧。现在三个 bridge 都缓存一条、订阅时补发。
* **主控端默认帧率改成 30**（不是 60）：一进来就按 60 协商会让窗口自适应
  立刻触发一次高码率重建。
* **主控端固定 8 Mbps 的默认码率**：会把 1440p 窗口夹回 1080p
  （`encode_size_cap` 的档位表），握手后还得再改一次分辨率。
  现在默认 0 = 被控端按尺寸算。

**第二轮**（2026-11-29 晚，用户在新构建上复测后）：

68. **「没有鼠标但点得到」**：DXGI 桌面复制**不为「只有指针动」出帧**，指针信息也只在
    有新帧时才带、形状只在变化时才报一次。屏幕静止时移动鼠标 → 没有任何帧送出去，
    而主控端把自己的指针藏了（`cursor: none`）。现在抓屏器每帧 `GetCursorInfo` 轮询，
    指针画进**底图副本**（只动指针盖住的那一小块：32 位 DIB + `DrawIconEx`）；
    静止超时返回前再轮询一次，指针变了就用底图重新合成一帧。`pointer.rs` 随之删除。
69. **Intel 核显硬编切到 4K 必崩，而且是 1 秒内**：Windows 事件日志 `Application Error 1000`
    与 WER 报告的 `EventTime` 对上日志 —— 三次崩溃全部在「已改显示参数：3840x2160」
    之后 0.7~1 秒，故障模块 `mfx_mft_h264ve_64.dll`、偏移恒为 `0xb007e`。
    **不是**「超时后拆编码器时崩」（旧代码要连续失败 5 次才换软编，日志里只有 1 次）。
    触发路径是工具栏「跟随被控端」（4K 屏 → 原样发 3840×2160）。
    * 合成帧 + 真实 MFT 的探针（含 4K、31 Mbps、周期 IDR、中途改码率、反复重建）**复现不了**；
      本机当时锁屏，真实抓屏流水线也验不了 —— **触发条件没有查清**。
    * 所以上限**按厂商收紧**：Intel 只放开生产日志里跑稳过的 1080p60（`HW_CAPS_INTEL`），
      其它厂商仍 1440p60。1440p 在 Intel 上真机验证过之后可以放开。
    * 顺带加固硬编线程：事件等待改成**有界**（以前有帧待送时阻塞在 `GetEvent`，
      MFT 不出事件就再也看不到 `Stop`）；卡死后 5 分钟内先用软编；
      卡死的 MFT 一次都不再调用、也不释放（故意泄漏，进程退出时系统收回）。
    * **没做的**：把硬编放进独立子进程（厂商 DLL 崩了只死子进程）。真要根治这类崩溃
      只有这条路；在做之前，任何没验证过的「厂商 × 分辨率」都不要放开。
70. **用户测的是旧构建**：上一轮只跑了 debug 测试、没出 release 包，
    `C:\Program Files\meshlink\meshlink-desktop.exe` 还是修复前的（日志里 `3840x2160` 就是它发的）。
    排障先核对**已安装二进制的时间戳 / 是否含新代码**，再看日志。
    排障工具：`apps/desktop/src-tauri/tests/pipeline_probe.rs`（真实编码器 → 可解码关键帧；
    硬编压力探针，一组参数起一个进程，崩没崩看退出码）。

**第三轮**（同晚，新构建上复测：「切换分辨率还是崩溃，全屏也会卡死」——**同一个 bug**）：

71. **根因找到了：换编码器后，通道里排着的旧尺寸帧被送进了新 MFT。**
    * 现象收敛得很干净：换成 1920×1080 必崩（5/5，30 / 60 fps 都崩）、换成 1680×944 从不崩、
      会话一开始就建 1920×1080 不崩、4K 必崩。全屏 = `follow_viewer` 重算尺寸 → 也是换成 1920×1080，
      所以「全屏卡死」就是它。
    * **只有「换成更大的」才崩**：原始帧通道容量 1（最多两帧在途），编码那一级以前只检查
      「是不是 NV12」不检查尺寸；旧帧（小）进了新 MFT（大），它按新行跨度读那块小缓冲 → 越界 →
      `mfx_mft_h264ve_64.dll` 访问冲突。小→大才越界，所以 1080p→944p 没事。
    * **实证**：探针给 1920×1080 的硬编喂一帧 1680×944，进程当场死掉（退出码 139）。
      之前所有探针复现不了，是因为它们都是单线程、没有排队帧 —— **复现不了的时候，
      先问「生产里有什么队列 / 并发是探针没有的」**。
    * 修了两道闸：编码那一级按 `Encoder::expected_size` 丢掉尺寸不符的帧；`MfEncoder::encode`
      自己也拒收（只丢帧、不算编码失败，免得误降软编）。回归测试
      `硬编拒收尺寸不符的帧_而不是越界读崩掉`。
72. **崩溃之后日志还会写几秒**：WER 在收 dump 的时候进程并没死透，被冻住的线程解冻后
    把「编码失败：超时」补写出来 —— 所以**不能**用「崩溃之后还有日志」推断有第二个进程在跑会话。
    看崩溃时刻以事件日志 `Application Error 1000` 的时间为准，它会和日志里出事的那一行对在同一秒。
73. 第 69 条的 Intel 1080p60 上限**现在是多余的保险**（崩溃与分辨率无关，只与「换成更大的」有关）。
    先留着，等 Intel 上 1440p 真机跑稳了再放开。

74. **「跟随主控只显示 1680×944，画面很糊」**：两层原因。① 上面第 69 条的 Intel 1080p 上限
    和主控端的 1440p 上限都是人为的 —— 根因修掉之后已经放开到 4K（硬编上限 `HW_CAPS` = 4K，
    不分厂商；4K 档帧率封顶 30，`negotiate::fps_limit`）。② **缩放路径是最近邻**：4K 缩到 1680 宽
    等于「约 2.3 个像素里挑 1 个、其余全丢」，文字笔画被随机扔掉 —— 改成面积平均（box filter），
    回归测试 `缩小用面积平均_不丢细节`。

75. **4K 下卡顿（每帧 110 ms 左右，只有 9~12 fps）与「有没有用 GPU」**：
    * 编码**是** GPU（`hw-mft:intel`，4K 一帧 ~35 ms）；抓屏走 DXGI 但要把 33 MB 读回内存；
      **缩放 + 色彩转换是纯 CPU 单线程**，而且是 BGRA→I420→NV12 转了两遍（4K 30~45 ms）。
    * 已做：转换按行分块多线程（最多 8 线程）、NV12 一次写出；release 实测 4K→4K 10 ms、
      4K→1680 5.5 ms（`四k_转换耗时参考`，只看趋势）。
    * **没做**：全程 GPU 零拷贝（DXGI 纹理 → `VideoProcessorBlt` 缩放并转 NV12 → 带 D3D11
      设备管理器的硬编 MFT）。那是把抓屏 45 ms 也去掉的唯一办法，也是和 crossdesk 体验
      拉开的地方；要先验证 Intel MFT 接受 D3D11 纹理输入。
    * 被控端现在会记录**会话为什么结束**（对端关 / 链路断 / 写不出去）—— 之前一条都没有。

**回归测试**（都在仓库里）：

| 测试 | 位置 |
| --- | --- |
| `四k屏跟随主控窗口也不会超过软编的安全上限` | `crates/meshlink-core/src/desktop/negotiate.rs` |
| `静止画面也能按需补帧而不是永远黑屏` | `apps/desktop/src-tauri/src/desktop_host/host.rs` |
| `迟到的订阅者能拿到完整的_gop_与_end` | `crates/meshlink-daemon/src/desktop/viewer.rs` |
| `参数集缓存`（SPS/PPS 提取与补齐） | `packages/ui/src/api/__tests__/video.spec.ts` |
| `intel_硬编只放开验证过的_1080p60` | `crates/meshlink-core/src/desktop/negotiate.rs` |
| `硬编拒收尺寸不符的帧_而不是越界读崩掉` | `apps/desktop/src-tauri/src/desktop_host/encoder/mf.rs` |
| `指针裁剪` / `系统箭头能画进帧里_且只动指针盖住的像素` | `apps/desktop/src-tauri/src/desktop_host/windows.rs` |
| `管线产出可被_webcodecs_解的码流` / `硬编压力探针`（`--ignored`，要真实编码器） | `apps/desktop/src-tauri/tests/pipeline_probe.rs` |

### 4.7·三 打包带了旧服务端（2026-12-01 修）

**现象**：真机开串流会话直接失败，报错是

    开串流会话失败：守护进程返回错误：api（请求格式不对：unknown variant 'desktop_session_open', expected one of 'status', 'join', 'leave', ...）

**根因**：不是串流功能没做完，是**打进安装包的是旧守护进程**。

* 桌面的打包链是 `pnpm tauri build` → `beforeBuildCommand: pnpm build` → `prebuild` 跑
  `apps/desktop/scripts/prepare-resources.mjs` → 那个脚本**只拷贝** `target/release/` 里已有的二进制，
  **不检查新鲜度**。于是「忘了先 `cargo build --release`」就会打出一个带旧守护进程的包。
* **它不报错**：前端调的是新接口（`desktop_session_open` / `desktop_status` / `desktop_host_register`），
  旧守护进程的 `Request` 枚举里根本没有这些变体 → serde 反序列化直接报「不认识这个方法」。
  报错长得像「后端没实现」，**极难往「打包时用了旧二进制」上想**。
* 三条独立证据（都查过）：
  1. 在旧 release 二进制里搜 ASCII：`desktop_session_open` / `desktop_status` / `desktop_host_register`
     **一个都没有**，而 `speed_test` / `switch_to_personal_room` 有；
  2. `git log -- crates/meshlink-core/src/api/mod.rs` 的最新提交是 2026-11-29，
     而 `target/release/meshlinkd.exe` 的 mtime 是 **2026-11-27 13:36**；
  3. `apps/desktop/src-tauri/resources/meshlinkd.exe` 的 mtime 与 release 源文件**完全一致** ——
     证明它就是那份旧文件的拷贝。

**修法**（`apps/desktop/scripts/prepare-resources.mjs`）：

* **守护进程由脚本自己编**（`cargo build --release -p meshlink-daemon`），编完再拷。
  「打包时用了旧服务端」从「可能发生」变成「不可能发生」。
  cargo 是增量的，源码没动时这一步几乎不花时间（CI 里也是这个顺序，幂等）。
* **拷贝前校验新鲜度**：二进制比 `crates/` 下的源码还旧 → **直接拒绝打包**（非零退出）。
  这道闸把「打进去的是旧服务端」变成**响亮的失败**，而不是运行时的诡异报错。
* 环境变量：`MESHLINK_TARGET_DIR`（覆盖二进制来源目录，**仍校验新鲜度**）、
  `MESHLINK_SKIP_DAEMON_BUILD=1`（**完全放行**：不构建、不校验，只拷贝）、
  `MESHLINK_TARGET_TRIPLE`（覆盖目标平台）。

**教训**：

* **凡是「拷贝已有产物」的打包步骤，都得配一道新鲜度闸** —— 忘了先编的后果是
  **静默**（包能打出来、能装上、能开机自启，只是运行时才炸）。
* **报错长得像「功能没做完」时，先怀疑二进制版本**：接口变体清单就是旧二进制的自我介绍 ——
  清单里没有新接口 = 二进制是旧的，不是代码没写。

**验证**：跑完 `node apps/desktop/scripts/prepare-resources.mjs`，
`apps/desktop/src-tauri/resources/meshlinkd.exe` 里能搜到 `desktop_session_open` 即为新服务端。

### 4.7·四 串流画面全灰（色度整块没写上，2026-12-01 修）

**现象**：真机开串流，画面**结构对但完全没有色彩** —— 桌面、图标、文字都在，颜色全没了；
画面上还偶尔剩几道彩色横纹。（把用户那张截图量化了一遍：远程区域
**93% 的像素饱和度为 0**，其余零星落在 0.1~0.86 之间 —— 确实只剩灰底加几道彩边。）

**不是显卡的问题**：被控端是 NVIDIA（工具栏显示「硬编 nvidia」），硬编正常出帧，
码率、帧率、丢帧都正常。问题在**色彩转换**这一级。

**根因**（`apps/desktop/src-tauri/src/desktop_host/mod.rs` 的 BGRA→YUV 转换）：

1. **色度写入没带块行偏移**（画面全灰的主因）
   色度平面是**整幅画面共享一个**（`半宽 × 高/2` 个采样），写入索引必须是
   `块行 × 半宽 + 列`。代码只写了**列**（`chroma.put(cx, u, v)`），
   于是**每个块行都写进同一行色度**，其余色度行一直是初始的 **128（中性）**。
   解码出来亮度是对的、色度全是中性 → **整幅画面是灰的**；
   只有每个色度段的第一行带着颜色 → 画面上偶尔剩几道**彩色横纹**。
   * 两种格式都中招：NV12（硬编）与 I420（软编）。
   * **小图看不出来**：色度只有一行时，「第一行」恰好就是全部。
2. **分段时色度段的块数对不上**（软编另有一半画面是黑的）
   分段切三个平面（Y / 色度1 / 色度2）要 zip 在一起，**块数必须一样多**。
   I420 的色度平面是 `半宽 × 块行数`，NV12 还要再乘 2（U、V 交错）。
   代码给色度1 的段长按 NV12 算（×2），于是 I420 的段数只有亮度段的一半
   → zip 截断 → **下半张画面根本没转换**（亮度还是初始的 16，等于黑）。
   * **大图才触发**：小于 `640×480` 不开线程（只有一个段），所以一直没暴露。

**为什么测试没抓到**：转换的测试全是 2×2 / 4×4 / 8×4 的**小图**，
既不触发多线程，又只看**第一行色度**（`uv[0]` / `uv[1]`）——
而那恰好是唯一写对了的那一行。

**修法**：

* `emit_block` 多收一个 `chroma_row_base`，写色度时用 `chroma_row_base + cx`；
* 色度段的段长按排布算（交错 ×2、平面 ×1）。

**端到端验证**（真实管线 → 真实解码器 → 量像素，不是「看代码觉得对」）：

* 用仓库自带的管线探针（`apps/desktop/src-tauri/tests/pipeline_probe.rs`，
  设 `MESHLINK_PROBE_DUMP`）导出**真实编码器**出的 H.264：
  `BGRA 渐变图 → bgra_to_nv12_scaled → 硬编 MFT`（软编同理走 I420）。
* 用 ffmpeg 解成裸 RGB，统计**饱和度分布**（灰画面 = 饱和度全是 0）：

| | 修复前 | 修复后 |
| --- | --- | --- |
| 硬编（NV12，就是 NVIDIA 走的那条） | **99.4% 像素全灰** | **0.7%** |
| 软编（I420） | 98.5% 全灰 | 0.8% |

* 修复前的量值与用户那张真机截图（远程区 **93% 像素饱和度为 0**）对得上 ——
  **本地复现了真机现象**，修复后颜色回来了。

**怎么自己再验一遍**：

```powershell
# 1. 导码流（要真实编码器；本机有 Intel QSV 时硬编那步也会出文件）
$env:MESHLINK_PROBE_DUMP = "$PWD\target\verify"
Push-Location apps/desktop/src-tauri
cargo test --test pipeline_probe 管线产出可被_webcodecs_解的码流 -- --ignored --nocapture
Pop-Location
# 2. 解成裸 RGB，再统计饱和度（饱和度全 0 = 还是灰的）
ffmpeg -y -f h264 -i target\verify\hw-640x360.bin -f rawvideo -pix_fmt rgb24 target\verify\hw.rgb
```

**回归测试**（都在 `apps/desktop/src-tauri/src/desktop_host/mod.rs`）：

| 测试 | 钉住什么 |
| --- | --- |
| `nv12_色度每一行都要写上_不能只写第一行` | NV12 的**每一行**色度都要带颜色 |
| `i420_色度每一行都要写上_不能只写第一行` | I420 的每一行色度都要带颜色 |
| `大画面整帧都要转换过_不能下半张是黑的` | 大画面（会开线程）整帧都转换过 |
| `nv12_拆回_i420_必须与直接转_i420_完全一致` | 两条独立路径逐字节一致（交叉验证色度行的位置） |

**教训**：

* **色彩相关的测试要看「整幅」，不能只看第一个像素** —— 第一个色度采样恰好是
  唯一写对的那一个。
* **按行/按块写平面的代码，索引一定要带行偏移**：色度平面是整幅共享的，
  「列号」不等于「采样序号」。
* **分段并行时，几个平面的段数必须一样多** —— zip 会**静默截断**到最短的那个，
  不报错，只是后面的数据没人写。

### 4.7·五 色彩矩阵（BT.601 / BT.709）还没对齐（2026-12-01 记下，未改）

* 我们的定点转换写死的是 **BT.601**（`66/129/25` 那组系数）。
* 硬编 MFT 只设了 `MF_MT_VIDEO_NOMINAL_RANGE = 16-235`（limited range ✓），
  **没设 `MF_MT_YUV_MATRIX`** → SPS 的 VUI 里 `matrix_coefficients` 是「未指定」。
* 解码端按规范在「未指定」时一般取 BT.601，所以**标清分辨率（≤720p）是对的**；
  但 **1080p / 4K 会按 BT.709 解**，而数据是 BT.601 → 颜色会**偏饱和**（不是全灰）。
* **为什么先不改**：没在真机上确认过 1080p 的实际偏差，盲改 SPS 的 VUI 会动到
  解码器选路。改的时候要一起做：显式声明 BT.601 + 主控端按 SPS 设 `colorSpace`。

### 4.7·六 守护进程不能替主控端声明能力位（2026-12-01 修）

**症状**：被控端日志里「主控端支持光标独立通道：光标不再烤进画面」**总**出现，
不管主控端声明了什么。

**根因**：`app.rs` 构造 hello 时把能力位写成了
`caps | ALL | CURSOR_CHANNEL | LATENCY_PROBE` —— **守护进程替主控端补了两个新能力位**。
它的理由是「本端会解析 `CursorState` / `CursorShape`，也会发 `Ping`」，
但**解析能力不等于渲染能力**：真正画光标的是主控端的**界面**。

**后果**（老界面直接吃亏）：主控端是 v3 界面（不认光标独立通道）时，
守护进程照样告诉被控端「它支持」→ 被控端把光标从画面里剥离 →
老界面上**光标整个消失**（只剩画面，不跟手）。

**修法**：能力位**按主控端自己声明的透传**（`desktop::viewer::hello_caps()`，
只补一期的四个，老主控端才不丢锁屏状态与实际生效的显示参数）。
各端显式声明自己支持的：桌面端（`desktop_view.rs` 的 `viewer_caps()`）、
安卓端、Web 控制台（`WEB_VIEWER_CAPS`）。

**为什么以前没发现**：本地闭环实测里主控端一直是 **Web 控制台**（它声明全的），
**桌面端当主控端那条路一次都没跑过** —— 单实例插件锁着，同一台机器跑不了两个桌面端。

**实测（2026-12-01，本地闭环，真帧）**：

| 主控端声明 | 被控端日志 | 6 秒内的帧 |
|---|---|---|
| `caps=63`（修好后的主控端） | 光标独立通道**开** | 视频 7 / 心跳 5 / **CursorState 19** / **CursorShape 1** |
| `caps=15`（修之前的主控端） | 光标独立通道**关** | 视频 7 / 心跳 5 / CursorState 0 |

（形状位图只发 1 个 —— 形状没变就不重发，正是上一轮那个修复。）

---

### 4.7·七 「串流会话 10 秒没有收到任何帧」的定位与修复（2026-12-01 跨公网实测）

**症状**：跨公网（打不通洞，链路走中继）开会话 —— 握手是好的（`Hello` / `HelloAck` 都到了，
被控端也回了 `HelloAck`），但主控端 **10 秒一帧都没收到**，最后报
「串流会话超时（10 秒没有收到任何帧）」。而心跳还在按 2 秒的节奏发，**看不出是链路断了**。

**定位方法**：先加埋点（心跳日志带每条链路的收发字节与 RTT；主控端超时信息带「本次会话共收到 N 帧 / M 字节」），
再在**公网真实链路**上重跑。埋点给出的数据把范围缩到了一处：

| 谁 | QUIC 累计发 | QUIC 累计收 |
|---|---|---|
| 被控端（node-a） | **1.3 MB** | 17.8 KB |
| 主控端（node-b） | 20.8 KB | **1.2 MB** |

**⇒ 链路层根本没丢数据**：1.2 MB 的帧字节原原本本到了主控端。
所以「中继把大包截断了」这个猜测**是错的**（下面 4.7·七·二 记着怎么证伪的）。

**真因在被控端**：`apps/desktop/src-tauri/src/desktop_host/host.rs` 的编码级用
`frame_tx.try_send(...).is_err()` 一律 `return Ok(())` ——
把「**队列满了**」和「**接收端没了**」混为一谈。
视频队列的容量只有 2（`ENCODE_QUEUE`），慢链路上编码比网络快，**帧一到就满** →
抓屏任务当场收工 → 整个会话结束 → 主控端 10 秒空窗后超时。

**为什么看着像链路断了**：

* 被控端那边只留下一句「串流会话结束：抓屏任务结束了」（不是「链路断了」）；
* 主控端那边是「10 秒没有收到任何帧」（不是「连接断开」）；
* 两边**没有任何一处**说「队列满了」—— 队列满这件事根本没被记下来。

**修法**：区分两种失败 —— `TrySendError::Full` = **丢这一帧、会话继续**（实时画面的正常降级），
`TrySendError::Closed` = 接收端没了 = 会话结束。顺带把丢帧数打进「串流统计」。
回归测试见 `apps/desktop/src-tauri/src/desktop_host/host.rs` 的「队列满了只丢帧不结束会话」。

#### 4.7·七·一 顺带修掉的另外四处真缺陷

| # | 缺陷 | 位置 | 说明 |
|---|---|---|---|
| 1 | **Linux / 安卓上收包被静默截断** | `crates/meshlink-core/src/link/board.rs` | quinn-udp 在 Unix 上会给 socket 打开 `UDP_GRO`（内核最多合并 **64 段**），合并后的数据报可能超过原来的 2048 字节缓冲；`recvmsg` 不带 `MSG_TRUNC` ⇒ **静默截断**（残包 → QUIC 校验失败 → 整包丢掉）。**Windows 上复现不出来**（quinn-udp 默认不开 URO）⇒ 典型的「只在 Linux 对端上出现」的坑。已修：收包缓冲按平台的 GRO 能力定容（`recv_buf_len`），且**只有承载 QUIC 的通道才上大缓冲**（打洞用的备用通道只走几十字节的探测包，128 条全开 64 KiB 就是 8 MiB，安卓吃不消） |
| 2 | **中继的收包缓冲只有 2048** | `crates/meshlink-server/src/relay.rs` | UDP 数据报的上界本来就是 65535，缓冲小了会静默截断。**注意：这不是「0 帧」的真凶**（meshlink 的 QUIC 包 ≤ 1472 字节，中继根本看不到更大的包）—— 但中继是「对端发什么就转什么」的通用转发，不该替对端假设报文大小，已按上界改 |
| 3 | **启动横幅打印的节点 ID 是错的** | `crates/meshlink-daemon/src/run.rs` | 登录之后链路层用的是**账号里的设备 ID**，横幅却打印本机 `node-id` 文件里的那个 —— 用户照着它填「被控端 ID」一定连不上。已改用 `App::effective_node_id()` |
| 4 | **帧通道满了就把订阅者踢掉** | `crates/meshlink-daemon/src/desktop/viewer.rs` | `FrameHub::publish` 原来用 `try_send(...).is_ok() || !tx.is_closed()` 做 retain —— **通道一满就把订阅者从表里删掉**，读者从此**再也收不到任何帧**。真机表现：分辨率回执莫名其妙消失（画面还在，控制帧全没了）。已改成「**满了只丢这一帧，关了才踢**」，回归测试见 `viewer.rs` 的「帧通道满了也不踢订阅者」 |

**第 1 条（GRO）在 Linux 上的验证**（2026-12-02）：把 `mesh_loopback` 的 bulk 用例
交叉编译成 Linux 二进制，丢进 WSL 的 Ubuntu（内核 6.18，已确认支持 `UDP_GRO`）跑 ——
**新版通过**（4 MiB 走中继，5~8 秒）。但**新旧 A/B 在回环上分不出高下**
（旧件 5.5~7.9 秒 / 新件 4.5~7.2 秒，区间完全重叠）：回环的收包不是「成批到达」，
内核不会像真公网链路那样把多个数据报合并成一个 ⇒ **截断这条路在回环里复现不出来**。
⇒ 这条修复在真 Linux 上的**直接复现**仍要等真公网对端（`host-c`）升级后重测；
定容逻辑本身抽成了纯函数（`recv_buf_len_for`）并补了三条单测，**任何平台上都能钉住**
（Windows CI 也跑得到）。

#### 4.7·七·二 「中继截断大包」这个猜测是怎么被证伪的

值得记下来，因为它是**看起来最有道理、其实完全错**的那条路：

1. quinn 默认开着**分段卸载（GSO / USO）**，看起来「多个 QUIC 包批进同一个 UDP 数据报，
   一个能到 64 KB」⇒ 中继的 2048 缓冲不够 ⇒ 截断 ⇒ 丢包；
2. **但 GSO 是发送侧分片**：Linux 用 `UDP_SEGMENT`、Windows 用 `UDP_SEND_MSG_SIZE`，
   **发送方内核**就把大缓冲切成了一个个 ≤MTU 的数据报 —— **中继看到的都是小包**；
3. 而且 meshlink 的 QUIC 包本来就 ≤ 1472 字节（quinn 默认 `max_udp_payload_size = 1500-28`），
   **远小于 2048** ⇒ 那个缓冲区从来没被撑满过。

⇒ 结论：那条注释里的因果叙述是错的，已改写（留着的只是「缓冲要按 UDP 上界开」这条硬道理）。
**教训**：先量（埋点 + 字节数），再下结论；「读起来最顺的解释」经常是错的。

#### 4.7·七·三 还没做完的（慢链路的流畅度）

会话活了之后，剩下的问题才露出来 —— **慢链路上光标仍会滞后**：

* 光标帧与视频帧**走同一条 QUIC 流**，排在已经发出去的视频字节后面；
* quinn 的默认流控窗口是 **1.25 MB**（`STREAM_RWND = 12.5 MB/s × 100 ms`），
  在 1 Mbps 的链路上就是 **十几秒**的缓冲 —— 实测公网那一趟，
  被控端 1.3 MB 发出去、主控端 1.2 MB 收到，正好把这个窗口填满；
  **窗口填满 ⇒ 后面的帧（包括每 2 秒一次的心跳）全排在后面** ⇒
  主控端整整 10 秒收不到任何字节 ⇒ **会话被误判成超时而结束**。

**已做的第一刀：把单流接收窗口从 1.25 MiB 收到 64 KiB**
（`crates/meshlink-core/src/quic.rs` 的 `STREAM_RCV_WINDOW`）。

**关键认识：缓冲就是延迟。** 慢链路上「已经排进链路、还没送出去」的字节
**直接等于**用户感受到的延迟。同一条链路（≈0.84 Mbps）上：

| 单流接收窗口 | 链路上排队的秒数 |
|---|---|
| 1.25 MiB | 12 秒多 |
| 256 KiB | 2.6 秒 |
| **64 KiB** | **0.6 秒** |

实测对得上：往返延迟 **9268 ms → 2541 ms → 2026 ms**
（256 KiB，以及再加上下面两处收紧之后）。

**代价**：窗口同时是吞吐上限（`窗口 ÷ 往返`）—— 64 KiB 在 100 ms 往返上是 5 Mbps，
在 420 ms 往返上是 **1.2 Mbps**；实测那条链路本来就只有 0.4~1.4 Mbps，够用；
近端（往返 1 ms 内）完全不受影响。**帧比窗口大也不会死锁** ——
接收侧是边读边放窗口的（`read_exact` 也在逐段消费）。

**另外两处「排队」也一起收了**（缓冲不只是 QUIC 窗口这一处）：

* **视频队列改成按字节限流**（`apps/desktop/src-tauri/src/desktop_host/writer.rs`）：
  原来按**帧数**限流（8 帧），而一帧 H.264 可能几百 KB ⇒ 队列里攒的是**旧画面**，
  攒多少就是多少延迟。改成按**字节**限流（`VIDEO_QUEUE_BYTES = 64 KiB`）；
* **桥接 socket 的收发缓冲调小**（`desktop_host/register.rs` 与
  `crates/meshlink-daemon/src/desktop/host.rs`）：`SO_SNDBUF` 默认几十到几百 KB，
  全算「已经交出去、还在排队的字节」，统一调到 **32 KiB**。

**还没做的第二刀：给光标（和控制帧）单开一条流** ——
小帧、不排队、不过视频的窗口，才能真正做到「光标先到、画面后到」。
要动协议（新增流标记）、守护进程（第二条桥接）、桌面端（第二条桥接）与界面（合并两个来源），
**本轮没做**。

> 这一刀的**第二层根因**（桌面端本地「写帧堵住读帧」）已经找到并修掉了，见 4.7·七·四。

#### 4.7·七·四 第二层根因：写帧堵住读帧（分辨率回执 / 反馈 / 延迟三项全灭）

会话活下来之后，验收表里还有三项不通过：**分辨率切换回执收不到、拥塞反馈被拒、
往返延迟测不出来**。查下去发现是同一个死结，而且**在桌面端本地**：

```text
桌面端 select! 循环： 读控制帧  ←┐
                                  ├─ 同一个循环
                        写视频帧  ─┘   ← 慢链路上这一句会阻塞
```

慢链路上视频写必然阻塞（编码 2 Mbps > 链路 1.4 Mbps，桥的发送缓冲一满就卡）。
而**读控制帧和写视频帧在同一个 `select!` 循环里** —— 一卡在写上，
主控端发来的**分辨率请求 / 拥塞反馈 / 延迟探测就再也读不到了**。
再往上一层：守护进程那头（把 QUIC 流搬进桥）因为对端不读而**停止读 QUIC 流**，
于是**反过来把主控端的写入也堵死** —— 主控端的 `desktop_session_feedback`
调用迟迟不返回，验收脚本 15 秒超时 → 判成「反馈被拒」。

⇒ 表现是「两端都像链路坏了」，但链路其实好好的（心跳还在 2 秒一发）。

**修法：读写分离 + 控制帧插队**（新增 `apps/desktop/src-tauri/src/desktop_host/writer.rs`）

* **读**留在会话循环里（永不阻塞 ⇒ 控制帧永远收得到）；
* **写**交给独立任务（阻塞也只堵它自己）；写不动就在队列里**丢视频帧**
  （实时画面宁可丢帧也不能延迟堆着 —— 丢帧数照样喂给背压降档）；
* **控制帧插队**（分辨率回执 / 延迟应答 / 光标 / 状态优先发），
  但连续发够若干个之后**必须让一个视频帧插队** —— 否则光标一动控制队列永远非空，
  画面会冻住。

回归测试见 `writer.rs` 的六条单测（插队顺序 / 丢最旧 / 光标只留最新 / 形状帧优先 / 不饿死视频 / 收工）。

自适应画质（降码率 → 降分辨率）要靠反馈通道才能生效，会话活了之后才有机会跑起来 ——
以前反馈被拒正是因为会话先被掐死了；这一层堵点修掉之后反馈才真正通得过去。

#### 4.7·七·五 最终验收：公网真实链路上七项全过（2026-12-02）

链路：会合服务器 `203.0.113.10:7000`，**强制留在中继**（对称 NAT ⇒ 打不通洞），
心跳里的往返 RTT **370~400 ms**，实测视频速率 0.4~1.4 Mbps。

**第一轮**（修复刚落地，链路 RTT 400 ms）：

| 项 | 实测 | 判定 |
|---|---|---|
| 视频帧 | 36 | ✅ |
| 心跳帧 | 47 | ✅ |
| 光标状态帧 | 32 | ✅ |
| 光标形状帧 | 1 | ✅ |
| 分辨率切换回执 | **1411 ms**（带回正确的 `1600x900@30`） | ✅ |
| 拥塞反馈 | 收下了 | ✅ |
| 往返延迟 | **2026 ms** | ✅ |

**第二轮**（按最终源码重编 release 之后复跑，链路 RTT 370~390 ms）：

| 项 | 实测 | 判定 |
|---|---|---|
| 视频帧 | 52 | ✅ |
| 心跳帧 | 49 | ✅ |
| 光标状态帧 | 53 | ✅ |
| 光标形状帧 | 1 | ✅ |
| 分辨率切换回执 | **1962 ms**（带回正确的 `1600x900@30`） | ✅ |
| 拥塞反馈 | 收下了 | ✅ |
| 往返延迟 | **4192 ms** | ✅ |

**两轮都是七项全过。** 对照本节开头的症状 ——「10 秒没有收到任何帧」已经不存在；
而**分辨率回执 / 拥塞反馈 / 往返延迟**这三项在修之前是**全灭**的。
延迟的数字随公网链路抖动（2026 ms ~ 4192 ms），**但判定始终是全过**。

桌面端日志同时证明**背压降档真的在跑**：qp 28→32→36→40→42、目标帧率 30→15→8 fps，
「已改显示参数：1600x900 @ 30fps」说明分辨率切换**真的落到了被控端**。

**还剩下的**：延迟里仍有约 **1.6 秒**的排队（纯网络 RTT 约 0.4 秒）——
光标与控制帧和视频**走同一条 QUIC 流**，排在已发字节后面。
彻底解决要**给光标与控制帧单开一条流**（见 4.7·八）。

---

---

### 4.7·八 控制通道：给控制帧单开一条 QUIC 流（2026-12-02 实施）

4.7·七·三 留的尾巴，本节做完，并给出**实测**。

#### 4.7·八·一 先把「排队到底占多少」量出来（A/B 实测）

同一份代码、同一网络，只改本地缓冲，两轮公网实测（5 次采样取中位）：

| 变体 | 延迟中位 | 最小 | 最大 |
|---|---|---|---|
| **A0 基线**（队列 64 KiB + 桥缓冲 32 KiB） | **920 ms** | 430 ms | 1547 ms |
| **A1**（队列 16 KiB + 桥缓冲 16 KiB） | **4570 ms** | 3823 ms | — |

**A1 明显更慢** —— 与直觉相反。原因：缓冲收紧 → 丢帧更多 → 背压降档更狠
（qp 42 / 8 fps）→ 视频速率更低 → 队列排空更慢 ⇒ 控制帧排队更久。

⇒ 结论（这条模型后面一直有用）：**控制帧延迟 ≈ 排队视频字节 ÷ 链路瞬时速率**。
本地缓冲**不是**杠杆，队列深度才是；而慢链路上的队列深度由**链路速率**决定，
不由本地缓冲决定 ⇒ **唯一的结构性解法是让控制帧脱离视频队列**。

（A1 已回退：那个 stash 还在仓库里，**不要 pop**。）

#### 4.7·八·二 实现

```text
主控端 daemon                     被控端 daemon                    被控端桌面端
  ├─ 主流 0x04 ──────────────────▶ 视频桥 ──────────────────────▶ 视频帧 → 主流
  └─ 控制流 0x05 ◀──────────────── 控制桥 ◀────────────────────── 控制帧 → 控制桥
```

| 位置 | 改动 |
|---|---|
| `core/src/stream.rs` | 新增 `TAG_DESKTOP_CONTROL = 0x05`（被控端 → 主控端方向的第二条流） |
| `core/src/tunnel.rs` | `DesktopStreamHandler` 改成收 tag，`accept_tunnel` 把 `0x04` / `0x05` 分别交给处理器 |
| `daemon/src/desktop/host.rs` | **双桥池**（`pending` 视频 / `pending_control` 控制）+ `serve_control_session` |
| `daemon/src/desktop/viewer.rs` | 收到 `HelloAck` 且对方声明能力位就开第二条流，并起第二个收帧任务 |
| `desktop/src-tauri/.../host.rs` | 写帧按类型分流：视频走主桥，**其余控制帧走控制桥**；没有控制桥才退回主桥 |
| `desktop/src-tauri/.../register.rs` | 主控端声明了能力位就单连一条 `role=session-control` 的控制桥 |

**为什么只给「被控端 → 主控端」单开流**：QUIC 双向流的两个方向**各自独立流控**，
而主控端 → 被控端方向本来就没有视频排队（Ping / Feedback / SetDisplay 请求不受影响）
⇒ 改动量砍到最小。

**能力位**：新增 `caps::CONTROL_CHANNEL = 0x40`。它**不引入新帧类型**
（只是「控制帧走哪条流」的约定）⇒ **守护进程可以自己声明**，界面一行都不用改。
这与 `CURSOR_CHANNEL` / `LATENCY_PROBE` 必须由主控端自己声明的规则**不同**
（那两个位补上去等于替主控端撒谎，会让老界面上的光标整个消失）。

**向后兼容**：老对端不认识这个位会**忽略**它（位掩码）⇒ 控制帧仍然走主流，
行为与今天逐字节一致。

#### 4.7·八·三 三个真 bug（**都是公网实测揪出来的**，不是推演出来的）

1. **`merge_hello_v2` 的能力位掩码漏了 `CONTROL_CHANNEL`**
   （`core/src/desktop/negotiate.rs`）。⇒ `HelloAck.caps` 里永远没有 `0x40`
   ⇒ 主控端**永远不开控制流** ⇒ 而被控端已经把控制帧写进控制桥
   ⇒ **控制帧全丢**（心跳 / 光标状态 / 分辨率回执 / 延迟应答一个都没有），
   **视频帧却正常** —— 看着像「界面没画」，其实是通道根本没开。
   已修（掩码加上 `CAP_CONTROL_CHANNEL`），并补了单测把这条钉住
   （`negotiate.rs` 的「控制通道能力位要透传给主控端」）。

2. **控制桥的健康探测会误杀控制桥**（`daemon/src/desktop/host.rs`）。
   `pop_healthy_bridge` 原来用 `try_read` 探测连接是否还活着 ——
   但**控制桥上本来就有控制帧等着**（控制帧先于控制流建立而到），
   读到数据被误判成「死连接」⇒ 直接丢掉 ⇒ 桌面端立刻收到 RST（os error 10054）
   ⇒ 控制帧全丢、整个会话被掐断。
   已修：**控制池不做健康探测**，并且取**最新连上的**那条（旧的自然退休）。

3. **控制桥写失败时的「降级」写错了**（`desktop/src-tauri/.../host.rs`）。
   第一版实现里控制桥写失败后返回 `Err` ⇒ 写任务 `break` ⇒
   **整个会话连视频一起停**（一个「优化通道」的故障弄死了整场会话）。
   已修：这一帧丢掉、这个控制桥退休、之后控制帧退回主桥，**写任务继续跑**。

#### 4.7·八·四 代码审查时先修掉的两个隐患（实测之前）

* **控制流原本没有信任校验**：`serve_session` 是 fail-closed 的（`check(peer_id)` 不通过就拒），
  `serve_control_session` 却没有 —— 不受信任的对端能开控制流并往控制桥里写字节。已补（同一条规则）。
* **控制流断了会把整场会话关掉**：控制通道只是优化通道，它一断不该弄死好端端的会话。
  改成两条流**共享一份活性记录**（`viewer.rs` 的 `Liveness`）：
  判超时看的是「**两条流里最后活动的那条**」隔了多久；
  控制流 EOF **不关会话**（降级成单流），由主流接管超时判定。

#### 4.7·八·五 实测结果

**控制通道开启后的公网验收（`scripts/verify-wan-ab.ps1`）**：

| 项 | 实测 | 判定 |
|---|---|---|
| 视频帧 | 104 | ✅ |
| 心跳帧 | 59 | ✅ |
| 光标状态帧 | 84 | ✅ |
| 光标形状帧 | 1 | ✅ |
| 分辨率切换回执 | **1018 ms**（带回正确的 `1600x900@30`） | ✅ |
| 拥塞反馈 | 收下了 | ✅ |
| 往返延迟 | **中位 475 ms**（最小 407 / 最大 509，共 4 次采样） | ✅ |

#### 4.7·八·五·一 ⚠ 此前那组「四轮 A/B」的数字已作废（2026-12-02 复核）

**开关从来没生效过** —— 四轮跑下来**控制通道全是开着的**：

| 轮次 | 当时记的 | 延迟中位 | 实际状态 | 判定 |
|---|---|---|---|---|
| A | 控制通道**开** | 478.8 ms | 控制通道**开** | 七项全过 |
| A2 | 控制通道**开** | 484.0 ms | 控制通道**开** | 七项全过 |
| B | 控制通道**关** | 没测到 | 控制通道**开** | ❌ 会话中途散架 |
| B2 | 控制通道**关** | 705.1 ms | 控制通道**开** | 七项全过 |

**作废原因**（两条叠在一起）：

1. **守护进程的开关只「不加」不「剥」**：`hello_caps_with_control` 只在「开」时加上 `0x40`，
   「关」时**不去掉客户端自己声明的那一位** ⇒ 客户端声明了 `0x40` 就能绕过开关；
   而验收脚本当时传的是 `--caps 127`（**含 `0x40`**）⇒ 「关」的那两轮照样开着。
2. **脚本里 `$caps` 在赋值之前就被用了**：`if ($caps -eq '63')` 写在 `$caps = ...` **前面**
   ⇒ 那行永远走 else 分支 ⇒ 环境变量 `MESHLINK_NO_CONTROL_CHANNEL` **从未设置过**。

**证据**：那组四轮里**最后一轮**（当时记成「B2-控制通道关」）的守护进程日志里明确写着
「控制通道已开（控制帧不再排在视频后面）」，桌面端日志里也写着「控制通道：开」
⇒ 它其实是**开**的。（每轮的日志都被下一轮覆盖，只剩最后一轮的 —— 这就是当时没发现的原因。）

⇒ 所以「705 ms → 479 ms，降约三成」这组数字**没有数据支撑**，不能拿去下结论。

**已修（两处）**：

* **守护进程**：`hello_caps_with_control` 在关掉时**剥掉**客户端声明的 `0x40`
  —— **开关必须说了算**，不能被客户端绕过；补了单测「关掉时客户端自己声明的控制通道位也要被剥掉」。
* **验收脚本**：能力位固定 **63**（与真界面一致；控制通道那一位由守护进程自己加），
  开关**只靠守护进程的环境变量**；参数改成 `on|off` + `relay|p2p`（不再拿能力位数字当开关）；
  **每轮用日志自证** —— 开 ⇒ 必须有「控制通道已开」+「控制通道：开」，
  关 ⇒ 这两行都不能有；**对不上就判本轮作废**（退出码 2）。
  宁可没有数据，也不要「两轮都开着」的数字。

#### 4.7·八·五·二 重测后的 A/B（开关确实生效）

同一环境、紧挨着跑、同一负载（都协商到 `2880x1800@30`）、同一条公网链路、**同样用 GDI 兜底抓屏**：

**⚠ 这几轮跑的时候这台机器是锁着屏的**（`LogonUI` + `LockApp` 在 session 1）⇒ 被控端抓的是**锁屏画面**，
DXGI 桌面复制拿不到（`0x80070005`，MS 文档：应用对当前桌面映像无访问权限）。
**控制帧延迟的结论不受影响**（测的是控制帧往返，与画面内容无关）；
但「负载 / 帧率 / 码率」的刻画**不代表解锁后的真实桌面**（见 §2·七·十二·③）。

| 轮次 | 控制通道 | 链路 RTT | 分辨率回执 | 往返延迟中位 | 最小 / 最大 | 判定 |
|---|---|---|---|---|---|---|
| A | **开** | 409~412 ms | **1867 ms** | **1552.1 ms** | 1366.4 / 2663.6（3 次） | 七项全过 |
| B | **关** | 359~361 ms | **3234 ms** | **2202.5 ms** | 1217.7 / 2275.4（4 次） | 七项全过 |
| A3 | **开** | （同环境） | 2860 ms | **859.5 ms** | 387.8 / 963.5（4 次） | 七项全过 |
| B3 | **关** | 366~369 ms | 2412 ms | **3726.3 ms** | 2187.9 / 4177.8（5 次） | 七项全过 |
| **C3** | **开** | 343~350 ms | **370 ms** | **342.4 ms** | 338.7 / 473.7（5 次） | 七项全过 |
| **D3** | **关** | 352~359 ms | 681 ms | **919.6 ms** | 349.2 / 1772.1（4 次） | 七项全过 |
| **C4** | **开** | 378 ms | **没收到** | **没收到** | — | ❌ **会话中途死**（见 §4.7·八·七） |
| **D4** | **关** | （同环境） | 1963 ms | **348.5 ms** | 344.3 / 969.9（5 次） | 七项全过 |
| **C5** | **开** | 366~393 ms | **没收到** | **没收到** | — | ❌ **会话中途死**（见 §4.7·八·七） |
| **D5** | **关** | （同环境） | 783 ms | **1476.8 ms** | 1109.0 / 2335.1（3 次） | 七项全过 |

**跑了三对**（A/B、A3/B3、C3/D3，各自紧挨着跑、同一负载、开关都有日志自证）：

* **方向三对全部一致**：「开着」的往返延迟都明显更低 —— 第一对 **1552 → 2202 ms**，
  第二对 **859 → 3726 ms**，**第三对 342 → 920 ms（降约六成）**。
* **绝对值随链路瞬时速率浮动很大**（同一个「开着」的配置，1552 / 859 / 342 ms 差了近五倍）
  ⇒ **单轮数字没有意义，只能看成对比较**。
* 第二对里 B3 的协商尺寸是 **3200x1440**（A3 是 2880x1800）—— 抓屏表面的分辨率在轮次之间变过
  （锁屏面与桌面的尺寸不同），所以两对的负载也不完全一样，但**不影响方向**。
  **第三对（C3/D3）两轮协商尺寸相同（都是 3200x1440@30）** ⇒ 负载完全对齐，
  这一对最干净：**开 342.4 ms / 关 919.6 ms，回执 370 ms / 681 ms**。
* **第三对是在「服务端重新部署」之后跑的**（2026-12-02，见 §4.0 第 3 条）——
  **交付状态就是实测状态**。服务端那次只改了中继接收缓冲（2048 → 65535），
  而 §4.7·七·二 已实测证伪过「中继截断大包」这条因果（meshlink 的 QUIC 包都 ≤ 1472 字节）
  ⇒ **那次改动不影响上面的历史数字**，重测是「确认最终栈」，不是「重测修 bug」。

**结论**：

* **往返延迟中位 2202 → 1552 ms（降约三成）**；**分辨率回执 3234 → 1867 ms（降约四成）**。
* **B 轮的链路 RTT 反而更低**（359~361 ms vs 409~412 ms）⇒ 这个差**不是**链路更快带来的，
  是控制帧**不再排在视频字节后面**带来的。
* 与 4.7·八·一 的模型对得上：**控制帧延迟 ≈ 排队视频字节 ÷ 链路瞬时速率**；
  开了控制通道，心跳 / 回执 / Pong 走**独立的一条流**，不再排在视频后面。

⇒ **控制通道是慢链路上「控制帧能按时回来」的前提**，不只是锦上添花的延迟优化。

**⚠「负载一高就散架」这个说法也要收回**：那一轮（B，30 fps / 1308 kbps）**开关同样没生效** ——
它开着控制通道，所以**不能**拿来证明「关掉控制通道会散架」。
重测的 B 轮在 500~1200 kbps 下七项全过，**没有复现散架**。
但本轮负载比那一轮轻 ⇒ **「高负载下关掉控制通道会不会散架」这件事本身还没单独验**
（见 §2 清单）。那一轮的散架原因也还没定位：宿主侧一直在出帧、链路也活着，
是主控端这边先把会话关了 —— 它的日志已被下一轮覆盖，**证据没了**。

#### 4.7·八·五·三 P2P 直连：换路对控制通道透明

**这是真机常态**（公网默认 P2P），前面几轮都强制留在中继，没验过。

| 轮次 | 链路 | 分辨率回执 | 往返延迟中位 | 最小 / 最大 | 判定 |
|---|---|---|---|---|---|
| P2P | **中继 → 直连**（会话进行中切过去的） | **25 ms** | **0.578 ms** | 0.43 / 0.78（5 次） | 七项全过 |
| **P2P2** | **中继 → 直连**（服务端重新部署后重跑） | **35 ms** | **0.826 ms** | 0.61 / 0.88（5 次） | 七项全过 |

**P2P2 的额外收获**：这轮**抓屏走的是 DXGI**（桌面端日志「DXGI 桌面复制已自动恢复」），
抓屏 **32~38 ms**/帧 ⇒ 码率上到 **7.6 Mbps / 30 fps**、**丢 0 帧**、视频帧 **224**（中继轮只有 48）。
链路 RTT **4~26 ms**（node.3ffaa22:direct）。换路日志与上一轮一致（见下面那段）。

**链路换路的现场**（守护进程日志）：

```
链路建立：对端 node.bfb4bee7d2be0a62（WAN-HOST），当前路径：中继
找到直连路径：通道 0 → 192.168.0.138:58764
对端也找到直连路径了
直连路径已确认：192.168.0.138:58764
打洞已停止，连接保持在直连路径上
```

**结论**：链路**在会话进行中**从「中继」切到「直连」，**同一条 QUIC 连接没有重建**
⇒ 挂在它上面的**控制流也没断**：换路之后的分辨率回执 **25 ms**、往返延迟 **0.58 ms**、
七项全过、**丢 0 帧**、码率上到 **5~6 Mbps / 30 fps**（中继上被自适应压到 8 fps / 500~900 kbps）。

⇒ **换路对控制通道透明**（控制流是同一条 QUIC 连接上的一条流，不是另开连接）。

**⚠ 早几轮（A / B / A3 / B3）是在 GDI 兜底下跑的**（抓屏 **281 ms**/帧）：
DXGI 桌面复制**建不出来**（`建 DXGI 复制对象失败：拒绝访问 (0x80070005)`）。
当时把真因归到「**这台机器锁着屏**」—— **2026-12-02 重测时这个判断被证伪了**，见下面「更正」。

**2026-12-02 更正：「DXGI 拿不到 = 锁屏」这个判断不成立**：

* **同一台机器、同样锁着屏**（`LogonUI` + `LockApp` 一直在跑），C3 / D3 / P2P2 三轮
  **抓屏走的是 DXGI** —— 桌面端日志写着「DXGI 桌面复制已自动恢复」，
  抓屏 **22~38 ms**/帧，比 GDI 兜底的 214~281 ms/帧**快一个数量级**。
  ⇒ 锁屏**不是** DXGI 建不出来的原因。
* 能观测到的 GDI 兜底触发条件是**显示模式变化**：
  「DXGI 桌面复制失效（分辨率变化或桌面切换），转 GDI 兜底」
  （C3 轮 23:21:15、D3 轮 23:23:10，都在分辨率切到 1600x900 前后）。
* `0x80070005`（建复制对象被拒）**是间歇性的**：ab3-on / ab3-off / ab4-on 三轮中招，
  **ab4-off 之后全部正常**（同一台机器、同样锁着屏）⇒ **触发条件仍未定位**，别再往锁屏上靠。
* ⇒ **负载刻画也跟着变了**：C3 / D3 两轮是 **DXGI 抓屏**（起始码率 1116 / 1073 kbps、
  早期丢 86 / 75 帧，链路本来就饱和），跟早几轮 GDI 兜底（编码慢、丢帧少）**不是同一种负载**。
  **但方向没变**（开 342 ms < 关 920 ms）⇒ **换一种负载，开着仍然明显更低**，结论反而更硬。

⇒ 被控端抓的**是不是锁屏画面**仍未验（**没解锁过**）：
控制帧延迟的结论**不受影响**（测的是控制帧往返，与画面内容无关），
但「负载 / 帧率」的刻画**不代表解锁后的真实桌面**。

#### 4.7·八·六 踩到的另外几件事

* **验收脚本的 DXGI 校验放在会话之前是假的**：DXGI 的失败只在**真正抓屏时**才报出来，
  会话开始之前查日志永远是「正常」。已把校验挪到验收**之后**
  （`scripts/verify-wan-ab.ps1`），并在杀桌面端后等 8 秒再杀一次 ——
  守护进程有「桌面端不见了就把它拉回来」的自愈策略，第一轮杀完它可能又被拉起来抢 DXGI。
* **`meshlink service stop` 停了之后，`meshlink service start` 起不回来**：
  CLI 的 `service` 子命令**完全靠转发给本机 API**，而守护进程就是那个服务本身
  ⇒ 服务停了 ⇒ 转发不通。恢复只能走 SCM（`Start-Service meshlinkd`）。
* **会话请求可能比「被控宿主登记」早到（2026-12-02 实测，差 233 ms）**：
  被控端的桌面端刚起来、还没走完登记时，主控端去连串流 ⇒ 对端回
  「**对方桌面端没有开着（无法被控）**」。那句话**不等于「对方没开桌面端」**，只是登记还没到位 ——
  直接失败就白跑一轮（实测那一轮作废）。已修：`scripts/verify-remote-desktop.mjs`
  的 `openSession()` 对这一种拒绝**重试到 45 秒**（其余拒绝不重试：busy / denied / unsupported 重试没意义）。
* **停服务会经过 StopPending，固定等几秒不够**：守护进程停自己时连接先断，
  服务状态会挂在 `StopPending` 一小会儿 ⇒ 脚本里要**轮询到真的 Stopped**，
  否则会误判成「服务没停掉」而抛异常（异常抛在收尾之前 ⇒ **服务会一直停着**）。
  脚本还加了 `trap` 兜底：中途出错也要把正式服务与安装版桌面端拉回来。
* **两轮 A/B 不能重叠跑**：它们共用 47862 / 47872 两个 API 端口与同一份数据目录，
  重叠时后一轮的收尾会把前一轮的桌面端与节点杀掉 ⇒ **前一轮的会话中途散架**，
  数据作废（实测踩过一次：两轮重叠时前一轮在 23:18:15 断掉，
  看起来像「开着控制通道也散架」，其实是**被另一轮收尾杀掉的**）。

#### 4.7·八·七 ⚠ 控制通道「开」模式在公网上不稳定：主流**帧流失步**（2026-12-02 实测，**根因未定位**）

**现象**：五轮「开」里有**两轮**（C4、C5）会话中途死，死法一致 ——
主控端在**主流**上读到了一个**不存在的帧长度**，于是把整场会话判死：

    INFO meshlink_daemon::desktop::viewer: 串流会话结束：帧长度不合法（3147987923 字节，上限 16777216）
    INFO meshlink_daemon::desktop::viewer: 控制通道断了（会话继续，控制帧退回单流）
    INFO meshlink_daemon::desktop::viewer: 控制通道结束：IO 错误：early eof

（「帧长度不合法」来自 core 的 desktop/frame.rs 第 240 行的 read_frame：
长度前缀读到的不是合法的帧长 ⇒ **读的位置不在帧边界上** ⇒ 流失步了。）

**两轮的具体表现**：

| 轮次 | 视频帧 | 心跳帧 | 光标状态帧 | 分辨率回执 | 拥塞反馈 | 往返延迟 | 死法 |
|---|---|---|---|---|---|---|---|
| C4 | **0** | 7 | 13 | 没收到 | 被拒 | 没收到 | 10 秒没帧 ⇒ 超时判死 |
| C5 | 29 | 39 | 34 | 没收到 | 被拒 | 没收到 | 40 秒后主流失步 ⇒ 判死 |

**「关」模式五轮全过**（B / B3 / D3 / D4 / D5），**「开」模式五轮里两轮死**（C4 / C5）。

**已经排除的**（都查了日志 / 读了代码）：

* **不是服务端**：服务端在 2026-12-02 07:09 已重新部署（新二进制，relay 缓冲 65535），
  C3 / P2P2 两轮「开」在新服务端上**全过** ⇒ 部署本身不是原因。
* **不是桥接混池**：被控端日志里「控制桥已排队（池里 1 条）」→「控制通道接上了」，
  **没有**「丢掉一条死桥连接」⇒ 视频桥与控制桥没有串。
* **不是链路断了**：两轮里链路心跳都在（relay 366~393 ms），被控端一直在出帧。
* **不是主控端超时**：C5 的心跳 / 光标状态都还在收（控制流是活的），
  死因是**读到了非法帧长**，不是 10 秒没帧。
* **不是权限 / DXGI**：两轮的抓屏都正常（DXGI，22~49 ms/帧）。

**还没排除的（下一步该查这里）**：

* **桌面端往视频桥写帧时会不会有第二个写者**：帧格式是「4 字节长度 + 1 字节类型 + 负载」，
  只要有**两个写者交错写同一个 socket**，长度前缀就会错位 —— 症状完全对得上。
  已看过的写点：写帧任务（apps/desktop/src-tauri/src/desktop_host/host.rs 第 963 行起的
  独立任务，**单任务串行**）、HelloAck 与显示模式列表（host.rs 第 748 / 785 行，
  在 into_split **之前**写）、控制桥写失败时的「退回主桥」（host.rs 第 1005 行）。
  **这三处看起来都不重叠，但还没排除「同一场会话起了两个写任务」**。
* **守护进程搬字节的那一层**（crates/meshlink-daemon/src/desktop/host.rs 第 804 行的
  bridge_quic_and_tcp）：它是 tokio::io::copy 双向搬运，
  一端结束会 shutdown 另一端并**只给 500ms 冲刷**——
  冲刷窗口里丢尾巴的字节，理论上也能造成尾部半帧。
* **桌面端控制桥的读半部被丢掉了**（host.rs 第 946~950 行）：
  let (read, write) = stream.into_split(); let _keep_read = read; write ——
  _keep_read 是**闭包里的局部变量**，闭包一返回就被 drop ⇒ 控制桥的读半部被 shutdown。
  注释写的是「读半部也要留着」（意图与代码不符）。**目前看它只影响「主控端 → 被控端」
  这条控制帧方向（那条方向本来就走主流），但这是个实打实的隐患，要改。**

**⇒ 结论（不要当成「已完成」）**：控制通道**降低控制帧延迟**这件事有三对自证 A/B 撑着，
方向一致；但**「开」模式本身在公网上还不稳**（五轮里两轮死）⇒ **这一版不能当交付状态**。

**2026-12-02 补：加了埋点重编译，又连跑三轮「开」（E1 / E2 / E3）—— 全过**，
但**没能复现**失步。那三轮的关键数据：

| 轮次 | 视频帧 | 分辨率回执 | 往返延迟中位 | 判定 |
|---|---|---|---|---|
| E1 | 107 | 797 ms | 1449.3 ms（2 次） | 七项全过 |
| E2 | 98 | 1097 ms | 1022.9 ms（4 次） | 七项全过 |
| E3 | 41 | 375 ms | 380.5 ms（5 次） | 七项全过 |

**⇒ 写方是自洽的**（这一条把嫌疑缩小了一大截）：三轮共 **742 条写帧记录**，
**每一条的长度前缀都等于「编码长度 - 4」**（帧 = 4 字节长度 + 1 字节类型 + 负载，
长度前缀盖住「类型 + 负载」）⇒ **桌面端没有写出过「长度对不上」的帧**
⇒ 失步**不是**桌面端编码错造成的（至少在这三轮里不是）。

**⇒ 嫌疑因此收敛到「不是写方写坏，而是中间某一层把字节弄串了 / 换了桥」**：

* **预连池里的旧桥被发给了会话**（桌面端会**预连 N 条**桥连接排队，
  见 apps/desktop/src-tauri/src/desktop_host/register.rs 的「预连池」）：
  守护进程的视频池 pending 里可能躺着**上一场会话用过、还带着残留字节**的桥。
  现有的健康探测（try_read 1 字节）能挡掉「有残留字节」的桥，
  但**挡不住「残留字节刚好被读走、但那条桥其实已经没人服务」的桥** ⇒
  主控端就会从一条**别的会话的桥**上读数据 —— **C4（视频帧 0）与 C5（读到旧数据）都能这么解释**。
  **这条还没证实**（要把守护进程「发出去的是哪一条桥」记下来才能验）。
* **桌面端控制桥的读半部被意外 drop**（host.rs 第 946~950 行）——
  注释写的是「读半部也要留着」，但代码写成了闭包里的局部变量，闭包一返回就没了。
  **2026-12-02 已修**（把读半部一起带进写帧任务持有）。目前看它只影响
  「主控端 → 被控端」那条方向（那条方向本来就走主流），但它是个实打实的隐患。

**2026-12-02 深夜：根因找到了 —— 控制桥把视频堵死了**

复现的关键是 F1 那一轮：主控端**视频帧 0、光标/心跳 9**（控制帧到了、视频帧一个没到），
而桌面端日志写着：

    串流统计：17 帧 / 0.0 MB / 27 kbps（目标 30 fps，qp 28，丢 0 帧）；抓屏→编码均值 抓 114.9ms 转 6.5ms 编 0.0ms
    WARN 编码失败（连续 1 次）：硬编码超时（5 秒没出帧）

⇒ **视频帧是被「写」出去的，不是被「编」出来的**：编码器那 5 秒没出帧，
是因为**它的输出没人取** —— 写帧任务卡住了。

**为什么卡住**：**写帧任务把视频帧与控制帧串在同一个任务里写**
（`apps/desktop/src-tauri/src/desktop_host/host.rs` 里的写帧循环）。
控制桥的写一旦阻塞（控制流慢 ⇒ 守护进程停止读控制桥 ⇒ 控制桥的 socket 缓冲满），
**视频帧也跟着停写** ⇒ 编码器输出堆满 ⇒ 硬编超时 ⇒ 主控端零视频帧 ⇒
10 秒没帧 ⇒ 会话判死。

⇒ **这个 bug 把「控制通道」的效果反转了**：本来想让控制帧不排在视频后面，
结果变成**视频帧排在控制帧后面** —— 比不开控制通道还糟。

**已修（2026-12-02）**：**给控制桥的写加 100ms 上限**。
超时就丢掉这一帧并把控制桥**作废**（之后的控制帧退回主桥 ⇒ 退回「控制帧排队」的老样子，
但**画面不会停**）。宁可丢掉控制帧，也不能让视频停。

**还没做的（更彻底的做法）**：**一个 socket 一个写任务** ——
视频桥一个写任务、控制桥一个写任务，两个互不阻塞（控制帧与视频帧本来就该分开）。
现在只是「控制桥堵了就作废它」，属于止损，不是根治。

**留下的诊断手段**（下次复现时直接用）：

* 桌面端：**设环境变量 MESHLINK_FRAME_TRACE=1** 就把每一帧的「类型 / 编码长度 / 长度前缀」
  打进日志（默认关 —— 一帧一行，45 秒几百行，不能进用户日志）。
* core 的 read_frame：帧长非法时**把原始 4 个字节一起报出来**
  （「帧长度不合法（N 字节，上限 M；原始字节 xx xx xx xx）」）——
  拿这 4 个字节去跟写方的帧头对，就能看出是「写了一半」还是「读串了」。

---

---

### 4.7·九 串流远程桌面的花屏 / 卡顿 / 功能不可用：定位与修复（2026-12-02）

这一节记的是**本轮**（2026-12-02）针对用户反馈的「卡顿、许多功能不可用、花屏、偏色、操作不流畅」
做的排查。**每一条都是先复现、再定位根因、再改代码**，最后有回归测试钉住。

#### 4.7·九·一 花屏：P 帧丢了没人补关键帧（**根因**）

**症状**：画面出现马赛克 / 错位 / 绿屏，而且**静止画面下会一直花着**。

**根因**：H.264 的 P 帧是**差分编码**，引用的是**前一帧**。中间丢了一个 P 帧，
后面那一串 P 帧**全都解不出来**。而链路上有**三处**会丢帧，**三处都不补 IDR**：

| 丢帧点 | 丢的是什么 | 主控端缺不缺这一帧 | 该不该补 IDR |
|---|---|---|---|
| 被控端**编码队列**满（`capture_stage`） | 刚编出来、**从未发出**的帧 | **不缺**（主控端压根没收到它） | **不补** |
| 被控端**写队列**满（`writer.rs`） | 编好了但**没发出去**的帧 | **缺** ⇒ 参考链断了 | **补** |
| 守护进程**分发**时订阅通道满 | 已经发出去但**没投递**给读者 | **缺** | **补**（要向被控端要 IDR） |

**修复**：

* 写队列丢帧 ⇒ 置 `force_key`（被控端下一个帧出 IDR），
  并**清空队列里剩下的 P 帧**（它们引用的是已经丢掉的帧，留着只会让主控端多解一段花屏）；
* 守护进程分发丢帧 ⇒ 立刻 `request_keyframe_now()` 向被控端要 IDR；
* **编码队列满不补 IDR** —— 那一级丢的帧从未发出，
  补了会造成 **IDR 风暴**（IDR 是最大的包 ⇒ 更堵 ⇒ 丢更多帧 ⇒ 更要补）。
  **这一条是本轮实测踩出来的**：最初三处都补，结果本地闭环每 5 秒丢 8~11 帧、
  qp 一路降到 36、帧率降到 8 fps。

**回归测试**：`crates/meshlink-daemon/src/desktop/viewer.rs` 的丢包率统计单测；
`apps/desktop/src-tauri/src/desktop_host/writer.rs` 的「丢帧后要等关键帧才放行」「丢帧后队列里剩下的帧要清掉」。

#### 4.7·九·二 卡顿：IDR 风暴 + 队列太浅 + 写桥堵住

**症状**：每隔几秒顿一下；帧率上不去。

**根因与修复**：

1. **IDR 风暴**（见上）—— 改掉。
2. **视频队列太浅**：帧数上限 8（30fps 下只有 **267ms** 缓冲）+ 字节预算 64 KiB
   （3200x1440 下一帧 IDR 就几百 KB ⇒ **一帧就撑爆预算**）⇒ 写任务抖一下就丢帧。
   改成 **16 帧 / 256 KiB**，字节预算取 `max(256 KiB, 3 × 见过的最大帧)`
   （要装得下「一个 IDR + 两个 P 帧」）。
3. **写桥堵住**：写任务阻塞在 TCP 桥上（下游读得慢）。加了**写阻塞统计**
   （写之前记时刻，阻塞 ≥20ms 就记一次与时长），日志里能直接看到
   「写桥堵 N 次共 M ms」—— **以前这一环完全看不见，只能猜**。
4. **本地闭环实测**：丢帧从 **每 5 秒 8~11 帧降到 0**，视频帧数 178 → 378，
   分辨率回执 173 ms → **16 ms**，往返延迟中位 45 ms → **2 ms**。

#### 4.7·九·三 画面全灰 / 会话直接死：DXGI 枚举瞬时失败 ⇒ 整场会话报废

**症状**：主控端握手时直接断开，提示「可能对方桌面端没开着，或者对方版本太旧」。

**根因**：被控端建抓屏器时 `enumerate_outputs()` **枚举不到任何输出**就**直接报错**，
整个串流会话当场死掉。而 DXGI 的枚举在**会话切换 / 锁屏恢复 / 虚拟机切显卡**时会**瞬时空一次**。

**修复**：

* 枚举**带重试**（5 次、每次隔 200ms，覆盖住「会话刚切换完」那个窗口）；
* 还不成 ⇒ **退到 GDI 兼容器**（用 Win32 的 `EnumDisplayMonitors` 拿显示器矩形，
  `BitBlt` 不需要 DXGI 的输出对象）⇒ **画面照样出来**（慢一个数量级，但比会话死掉强）；
* 连 Win32 显示器都枚举不到 ⇒ 明确报错「当前会话没有交互式桌面」。

**实测**：修之前「对方在握手时直接断开」，修之后**七项全过**。

**顺带查明一件事**：同一台机器上跑**两个桌面端**（比如开发版 + 安装版）时，
**DXGI 桌面复制是系统级独占的** ⇒ 后启动的那个拿不到复制对象 ⇒
只能走 GDI 兜底（实测抓屏 88~131 ms/帧，DXGI 是 28~47 ms/帧）。
**这不是代码缺陷**，但排查时很容易误判成「DXGI 坏了」。

#### 4.7·九·四 「帧延时 54 年」：PTS 的基准与墙钟不是一回事

**症状**：会话信息面板显示 **帧延时 1796186308608 ms**（≈ 54 年）。

**根因**：视频帧里的 `pts_us` 是**会话相对时间**（被控端从会话开始算起），
而 `now_us` 是 **Unix 纪元**。两者直接相减就是 54 年。

**修复**：被控端在 `Pong` 里多带一个**会话起点的纪元基准**（`pts_base_us`），
主控端按 `采集墙钟 = pts_base_us + pts_us` 换算，再减去时钟偏移。
**缺基准就不算**（宁可空着，也不给用户一个假数字）。

**回归测试**：`viewer.rs` 的「帧延时按会话基准换算」「没有会话基准就不算帧延时」。
**实测**：面板显示 **帧延时 256~405 ms**（本地闭环的真实值）。

#### 4.7·九·五 我自己引入的一个 bug：视频负载加了序号，前端没跟着改 ⇒ 码流错位

**症状**：「送解码失败：A key frame is required after configure()」，画面分辨率变成 **854x480**（乱数）。

**根因**：本轮给视频负载加了**帧序号**（主控端靠它算丢包率），
布局变成 `[pts][flags][u32 seq][码流]`。**后端改了，前端 `parseVideoPacket` 没改**
⇒ 那 4 字节序号被当成 H.264 数据 ⇒ **码流错位** ⇒ 解码失败。

**修复**：前端按 `FLAG_SEQ`（0x02，与后端一致）跳过那 4 字节；
`VideoPacket` 加 `seq` 字段，重组时原样保留（否则「重组前后的布局」不一致）。
**回归测试**：`packages/ui/src/api/__tests__/video.spec.ts` 的三个用例。

**教训**：**协议字段一改，两端都要改** —— 而且要有测试钉住，
不然「后端加了序号」这种改动会直接变成「画面全花」。

#### 4.7·九·六 界面解码器重配竞态（`A key frame is required after configure()`）

**根因**：解码器配置是**异步**的（要等 `isConfigSupported`）。这期间可能：

1. 又来一个**分辨率不同**的关键帧 ⇒ 期望的 key 变了；
2. 之前的配置**还没完成** ⇒ 不能重复发起。

旧写法只在「`configuring` 为空」时发起配置，于是：切分辨率时那一帧**没人喂**
⇒ 之后 P 帧喂给**刚 configure 的解码器** ⇒ WebCodecs 报错 ⇒ **整条画面停住**。

**修复**：改成闭环 —— **配置完成 → 核对期望的 key → 对不上就再配一次 → 对上了才喂帧**。
另外 `decoder.decode` 抛错时**把解码器整个丢掉**（只 `break` 的话，
剩下的帧会一直喂给一个坏掉的解码器 ⇒ 画面永久卡住）。

**回归测试**：`packages/ui/src/components/__tests__/RemoteVideo.spec.ts`（两个用例，
用假的 `VideoDecoder` 把「配置很慢 + 中途来了新分辨率」复现出来）。

#### 4.7·九·七 会话不释放：读者走了，被控端还占着 ⇒ 「对方正在被别人控制」

**症状**：关掉页面再重连，提示**「对方正在被别人控制」**；被控端明明没人看，会话却占着。

**根因**：主控端判断「界面还在不在看」靠的是「订阅者的接收端有没有被 drop」。
但浏览器崩了 / 断网 / 页面刷新时，服务端的 HTTP 连接可能**几十秒都收不到 FIN**（TCP 半开）
⇒ 接收端一直没被 drop ⇒ 主控端认为「还有人看」⇒ **会话一直占着**
⇒ 被控端也占着 ⇒ 下一个主控端连上去只会被拒。**实测最长占了 2 分半。**

**修复**：加**读者报活**机制 —— 订阅者每次取帧都报一次活；
「最近 6 秒没报活」就算没人看，再过 6 秒收摊（原来光这一段就要 20 秒）。
**实测**：读者走掉后 **约 12 秒**就能重连（原来 2 分半）。

**还欠着的**：Web 端的 HTTP 帧流 handler 卡在 `rx.recv()` 上，
**服务端感知不到客户端断开**（hyper 只有在写响应时才发现断）。
正解是往帧流里插**心跳帧**（前端会跳过未知类型）—— **本轮没做**。

#### 4.7·九·八 归因误判 ⇒ 白白自动降质（画质被降糊）

**症状**：面板上明明「丢帧 0、丢包率 0%、解码 1.6 ms」，却显示
**「被控端编码跟不上」+「自动降质中」**，画质被自动降下去。

**根因**：界面判断「被控端跟不上」用的是**界面自己数的绘制帧率**，
而浏览器的**后台标签页会把 `requestAnimationFrame` 降到每秒 1~3 帧**
⇒ 界面数出 2 fps ⇒ 判定「被控端跟不上」⇒ **触发不必要的降质**。

**修复**：归因改用**守护进程统计的实收帧率**（网络侧的真实值，不受浏览器节流影响），
拿不到时才退回界面自己的计数。**实测**：25.7 fps、判定「正常」。

**顺带**：把「自动降质中」改成「**自动调质中**」——
那个徽章表示「自适应已经动过手」，不一定在降质。

#### 4.7·九·九 输入链路：标点键、快捷键漏键、滚轮风暴、Web 端输入状态

| 问题 | 根因 | 修复 |
|---|---|---|
| **标点键打不出来** | `fromBrowserCode` 对标点返回 `null` | 语义码 0x112~0x11C + 三个平台的映射表（`desktop/keys.rs`），前端 `api/keys.ts` 同步 |
| **`Ctrl+Alt+X` 快捷键「漏键」到远端** | 快捷键本身被转发给被控端 | 快捷键键位**押后发**并**不外传**（`CONSUMED_SHORTCUT_KEYS`） |
| **滚轮一滚就是几百个事件** | 没有节流 | 16ms 节流 |
| **Web 控制台看不到「输入被系统拦住」** | Web bridge 没回传心跳里的输入状态 | `onRemoteInput` 回调（心跳 0x08），变化才回调 |
| **macOS 上按键全错** | 注入直接传了语义码，没换算成 mac keycode | 改用 `keys::mac_keycode(vk)` |

#### 4.7·九·十 色彩矩阵：显式声明 BT.601（2026-12-02 对齐）

定点转换用的是 **BT.601** 系数（66/129/25，limited range 黑=16 白=235），
但编码器与解码器都**没有显式声明** ⇒ 1080p 及以上按 **BT.709** 解 ⇒ **偏色**。

* 硬编 MFT 的输出媒体类型显式设 `MF_MT_YUV_MATRIX = 6`（BT.601）；
* 前端解码器显式 `colorSpace: { primaries: 'bt709', transfer: 'bt709', matrix: 'smpte170m', fullRange: false }`。

⚠️ **像素级的颜色准确性还没验**（需要用真实编码器导出 H.264 再用 ffmpeg 量饱和度）——
见 §2 的缺口表。

---

## 5. 怎么验证

### 5.1 单元测试与静态检查

```bash
cargo build --workspace
cargo test  --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check

pnpm install
pnpm build     # 前端构建
pnpm -r test  # 前端单测（vitest）：packages/ui 与 apps/desktop 都跑到
```

> `cargo test --workspace` 里 `meshlink-daemon` 的 **doctest** 会在「正在改 `app.rs`」的时候挂
> （新增模块还没在 `lib.rs` 里声明就会报 `unresolved import crate::xxx`）——
> 那是**改到一半**的状态，不是真 bug。库测试与集成测试不受影响。
>
> 这三条 cargo 命令（`fmt` / `clippy` / `test`）与 `pnpm -r test`
> **已经在发版流水线里跑**（`.github/workflows/release.yml` 的 desktop job，打 tag 前跑）。

### 5.1·一 CI 覆盖了哪些平台（2026-11-25 补）

| job | 平台 | 跑什么 | 状态 |
|---|---|---|---|
| `test` | windows-latest | fmt / clippy / test（Rust 工作区） | 硬门禁 |
| `desktop` | windows-latest | 前端构建 + 前端单测 + 类型检查 + Tauri 后端 | 硬门禁 |
| `smoke` | windows-latest | 端到端冒烟 | 硬门禁 |
| `test-linux` | ubuntu-latest | fmt / clippy / test | 硬门禁 |
| `test-macos` | macos-latest | fmt / clippy / test | **硬门禁**（2026-11-27 从 `continue-on-error` 转的） |
| `web` | ubuntu-latest | Web 控制台前端：类型检查 / 单测 / 构建 | 硬门禁（**2026-11-27 新加**） |
| `desktop-linux` | ubuntu-latest | 装 webkit2gtk → 编译 meshlinkd → 前端构建 + 单测 → Tauri 后端 fmt/clippy/test | 硬门禁（**2026-11-27 新加**） |
| `desktop-macos` | macos-latest | 编译 meshlinkd → 前端构建 + 单测 → Tauri 后端 fmt/clippy/test | 硬门禁（**2026-11-27 新加**） |

* **为什么要补 Linux**：非 Windows 的代码路径（`router/unix.rs`、`service/linux.rs`、
  `tun_io.rs` 的 Linux 分支、`firewall/linux.rs`）全靠 `#[cfg]` 切出来，
  在 Windows 上**根本编译不到**。补上第一个 Linux job 就抓到三处
  （两个死代码告警 + 一处 `needless_borrow`）—— 都是「改了 Windows 就忘了 Linux」。
* **macOS 现在是硬门禁**：它以前挂着 `continue-on-error`，理由是「macOS 的代码路径
  从来没编译过、本机也装不了 `x86_64-apple-darwin`」。**那条理由已经不成立**：
  rustup 镜像能装这个目标，C 编译器用 zig 就行（见 §5.1·一·二），
  本地就能把 macOS 分支编一遍。现在 macOS 上的错会直接拦人。
* 本机想验 Linux / macOS：`zig cc` 能当交叉编译器 —— 精确命令见 §5.1·一·二。
  注意 `--target=x86_64-unknown-linux-gnu` 这样的 **Rust 三元组 zig 不认**，
  要换写成 `--target=x86_64-linux-gnu`（macOS 用 `x86_64-macos-none`），
  `-march=x86-64` 也要换成 `-mcpu=x86_64` —— 所以得包一层小脚本。
* **安卓**没进 CI：CI 机器上没有 NDK（release.yml 里写明了 APK 本地构建），
  加一个 NDK job 会让每次 CI 多下 1 GB 以上的依赖，不划算。

> ⚠️ **CI 现在跑不起来**（2026-11-25 实测）：GitHub 账号的 Actions 被停用了 ——
> 每个 job 都直接失败，原因是
> 「The job was not started because recent account payments have failed or your
> spending limit needs to be increased」（不是代码问题）。
>
> **所以本地验证是现在唯一的门禁**：Rust 的 fmt / clippy / test、前端的
> `vue-tsc` 与 `vitest`、**以及 `scripts/smoke-test.ps1`（端到端）** 都要跑。
> （也正因为 CI 一直没跑，端到端冒烟脚本坏了很久都没人发现 ——
> 房间口令模式被账号体系取代之后，它五个用例一个都跑不起来。
> 本地跑一遍才发现。）

### 5.1·一·二 交叉编译检查（2026-11-27 补）

**本机（Windows）能交叉检查 Linux / macOS 的代码路径** ——
`rustup target list --installed` 里有 `x86_64-unknown-linux-gnu` 与
`x86_64-apple-darwin` 的 std（**macOS 的 std 其实是装得上的**，
以前文档里「本机装不了 macOS 目标」的说法过时了），C 编译器用 zig：

```bash
ZIGCC="$(pwd)/scripts/zig-cc.sh"      # 必须用绝对路径：cc-rs 会在依赖目录里调命令

# Linux
CC_x86_64_unknown_linux_gnu="sh $ZIGCC x86_64-linux-gnu" \
AR_x86_64_unknown_linux_gnu="zig ar" \
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="sh $ZIGCC x86_64-linux-gnu" \
  cargo check --target x86_64-unknown-linux-gnu --workspace

# macOS
CC_x86_64_apple_darwin="sh $ZIGCC x86_64-macos-none" \
AR_x86_64_apple_darwin="zig ar" \
CARGO_TARGET_X86_64_APPLE_DARWIN_LINKER="sh $ZIGCC x86_64-macos-none" \
  cargo check --target x86_64-apple-darwin --workspace
```

`scripts/zig-cc.sh` 做三件事（都是 cc-rs 与 zig 的口径差异）：

1. 把 `--target=<Rust 三元组>`（`x86_64-unknown-linux-gnu`）换成 zig 认的
   `x86_64-linux-gnu`（macOS 是 `x86_64-macos-none`）；
2. 把 `-march=x86-64` 换成 `-mcpu=x86_64`（zig 不认前者，而且**用下划线**）；
   其它 `-march=` 丢掉（架构已由 `--target` 决定）；
3. 没给 `--target` 时补上（`cargo check` 不链接，但 build script 要编 C）。

**两个坑**：包装脚本要用**绝对路径**（cc-rs 在依赖源码目录里调它，相对路径会 127）；
`AR` 要用 `zig ar`（不然 cc-rs 找不到 `ar`）。

**这不等于真机验证**：编译过了只说明「代码能编」，
运行时的行为（systemd / launchd 的行为差异）还得在真机上验。

### 5.1·二 跨平台与 Web 控制台怎么验（2026-11-27）

| 项 | 怎么验 |
|---|---|
| Linux / macOS 的服务管理 | `meshlinkd service install` → `systemctl status meshlinkd`（macOS：`launchctl print system/cn.meshlink.daemon`）→ `meshlink service status` |
| Linux / macOS 的代码路径 | CI 的 `test-linux` / `test-macos` job（macOS 已是**硬门禁**）+ 单元渲染 / 状态解析的纯函数单测（Windows 上也跑） |
| Web 控制台 | `meshlinkd run --web --web-root apps/web/dist` → 浏览器打开 `meshlink web url` 给的地址 → 登录页能出来、状态能刷新 |
| Web 的鉴权 | 不带令牌打 `/api` 要 401；带对令牌要 200（`crates/meshlink-core/src/api/web.rs` 的单测钉住） |

### 5.2 本机端到端（本轮实测通过）

本机（Windows，非提权）跑一个会合 + 中继服务器和两个守护进程：

```bash
# 1) 服务端（临时数据目录，端口避开默认值；账号 API 也要起）
target/debug/meshlink-server.exe \
    --listen 127.0.0.1:7100,127.0.0.1:7102 \
    --relay 127.0.0.1:7101 \
    --public-ip 127.0.0.1 \
    --api-listen 127.0.0.1:7143 \
    --data-dir %TEMP%/meshlink-e2e/server

# 2) 登录账号（**设备靠账号进组**，房间口令那套已经没了）
#    第一个设备注册，后面的登录同一个账号
target/debug/meshlinkd.exe register --data-dir %TEMP%/meshlink-e2e/a \
    --username e2e --device-name 甲 --server https://127.0.0.1:7143
target/debug/meshlinkd.exe login --data-dir %TEMP%/meshlink-e2e/b \
    --username e2e --device-name 乙 --server https://127.0.0.1:7143

# 3) 两个守护进程（--no-tun：不建网卡，不需要管理员）
#     --server 覆盖「按账号地址推导出来的会合地址」（默认是 7000）
target/debug/meshlinkd.exe run --no-tun --data-dir %TEMP%/meshlink-e2e/a \
    --server 127.0.0.1:7100 --api-port 47900
target/debug/meshlinkd.exe run --no-tun --data-dir %TEMP%/meshlink-e2e/b \
    --server 127.0.0.1:7100 --api-port 47901

# 4) 看状态与设备列表
target/debug/meshlink.exe --socket 127.0.0.1:47900 --data-dir %TEMP%/meshlink-e2e/a status
target/debug/meshlink.exe --socket 127.0.0.1:47900 --data-dir %TEMP%/meshlink-e2e/a devices
target/debug/meshlink.exe --socket 127.0.0.1:47900 --data-dir %TEMP%/meshlink-e2e/a doctor

# 5) 导出支持包（排查问题时发给别人）
target/debug/meshlink.exe --socket 127.0.0.1:47900     --token-file %TEMP%/meshlink-e2e/a/api-token support-bundle
```

实测输出（要点）：

```text
状态          已加入网络
账号          e2e（甲）
虚拟 IP       100.66.0.1
公网地址      127.0.0.1:53778
虚拟网卡      -                      ← --no-tun，故意不建

别名        虚拟 IP     在线  链路
──────────  ──────────  ────  ────
甲（本机）  100.66.0.1  是    -
乙          100.66.0.2  是    直连
```

守护进程日志里能看到完整时序：

```text
INFO  房间里有对端：node.bfb22152e0cb904e（公网 Some(127.0.0.1:53781)，候选 2 个，中继端口 Some(7101)）
INFO  按会合地址推断：稳定映射（锥形）——普通打洞就够
INFO  链路建立：对端 node.bfb22152e0cb904e（乙），当前路径：中继
INFO  找到直连路径：通道 0 → 127.0.0.1:53781
INFO  路径切换：127.0.0.1:7101 → 127.0.0.1:53781（通道 0）
INFO  直连路径已确认：127.0.0.1:53781
```

**非提权时的预期告警**（不影响组网，但会打洞打不通）：

```text
WARN  加主机路由 127.0.0.1 → 192.168.1.1 失败：`route add …` 失败（exit code: 1）：
      The requested operation requires elevation.
```

**支持包**（`meshlink support-bundle`）导出的是一个 zip，内容实测如下：

```text
doctor.json         1295 字节   八项体检结论
devices.json           2 字节   设备列表
status.json          396 字节   守护进程状态
logs/meshlinkd.log   1014 字节   日志（只留尾部）
README.txt           647 字节   这包是什么
```

包里**没有**凭据、令牌、口令（`redact()` 递归脱敏，测试钉住这一点）。
### 5.2·一 串流四期的真机验收步骤（2026-12-01）

**四期做完不等于做完** —— 下面这三组必须在**两台真机**上点一遍。
（代码侧已用端到端用例覆盖：光标通道、能力位门控、延迟探测、反馈带往返延迟，
见 `crates/meshlink-daemon/tests/desktop_e2e.rs`。）

**前置条件**（缺一不可）：

1. **会合服务器能连上**（`meshlink doctor` 的「会合服务器」一项要是 ✓）。
   服务器不通 → 建不出链路，后面全测不了。
2. **被控端装上这一版的安装包**（被控端必须开桌面端 —— 守护进程在 Session 0，
   抓不到交互桌面的屏）。旧版本没有光标通道，测了也不算数。
3. **账号密码走环境变量** `MESHLINK_PASSWORD`（**不要写进命令行与仓库**）。

**双节点起法**（本机当主控端，第二节点当被控端）：

```powershell
$env:MESHLINK_PASSWORD = '<密码>'
target\release\meshlinkd.exe login --data-dir target\verify\node-b --username <用户名> --device-name MESH-VERIFY
target\release\meshlinkd.exe run --data-dir target\verify\node-b --no-tun --api-port 47842 --firewall off --web --web-addr 127.0.0.1:47841 --web-root apps\web\dist
```

**A8 光标通道**

- 主控端移动鼠标：**远端光标要跟手**（不再是整帧重编码，延迟明显变小）；
- 远端光标的**形状**要跟着被控端的光标变（箭头 / 手型 / 文本插入）；
- 质量诊断条上的**延迟**要有数（守护进程 ping/pong 算的往返延迟）；
- 把光标移到屏幕边缘：**不能被裁掉**（形状按热点对齐）。

**B9 分辨率与界面**

- 设置面板（右下角齿轮）里的「⇄」：**点了要有反应**（跟随被控端 ↔ 跟随主控）；
- **慢慢拖主控端窗口**：画面连续跟随，**不反复黑屏**（跨档最多黑一次）；
- 进全屏：**工具栏、诊断条、错误条都要在**（修的是「全屏后没法断开连接」）；
- 鼠标静止 3 秒后工具栏淡出，移回顶部淡入；
- 快捷键 `Ctrl+Alt+F/D/M/S/K/H` 与 `1..6` 逐个试，**且不能吞掉远端的按键输入**；
- 被控端切显示模式后，**恢复显示**能还原（物理屏恢复走 `display_mode` 模块）。

**C4 自适应画质**

- 人为限速（例如压到 1 Mbps）：画面应**自动降档**（先码率、后分辨率），
  界面显示「自动降质中」，**帧率尽量保持**；
- 解除限速：应**自动升回**，且**不震荡**（观察至少 30 秒）；
- 手动选「4 Mbps」：自动降质应**关掉**，网络再差也不自动改。

**测完清理**：测试设备从账号移除、停掉第二节点与开发版桌面端、恢复安装版桌面端。


### 5.2·二 串流四期的**本地闭环实测**（2026-12-01）

**没有第二台机器也能测**：本机起一个会合服务器 + 两个守护进程，
一个当被控端（桌面端），一个当主控端（Web 控制台）——
链路是真的（QUIC over 本机中继）、帧是真的（DXGI 抓屏 + Intel 硬编）。

```powershell
# 1) 本地会合服务器（会合 7100/7102、中继 7101、账号 API 7143）
target\release\meshlink-server.exe --listen 127.0.0.1:7100,127.0.0.1:7102 `
    --relay 127.0.0.1:7101 --public-ip 127.0.0.1 --api-listen 127.0.0.1:7143 `
    --data-dir target\verify\v4\server

# 2) 两个节点（先注册再登录同一个账号）
target\release\meshlinkd.exe register --data-dir target\verify\v4\node-a --username v4e2e --device-name HOST-NODE --server https://127.0.0.1:7143
target\release\meshlinkd.exe login --data-dir target\verify\v4\node-b --username v4e2e --device-name VIEW-NODE --server https://127.0.0.1:7143

# 3) 两个守护进程（--no-tun 不建网卡，不用管理员）
target\release\meshlinkd.exe run --no-tun --data-dir target\verify\v4\node-a --server 127.0.0.1:7100 --api-port 47852 --firewall off
target\release\meshlinkd.exe run --no-tun --data-dir target\verify\v4\node-b --server 127.0.0.1:7100 --api-port 47842 --firewall off --web --web-addr 127.0.0.1:47841 --web-root apps\web\dist

# 4) 被控端（桌面端）指向宿主节点的守护进程
#    MESHLINK_API_ADDR / MESHLINK_API_TOKEN_FILE 是开发用的覆盖开关（见下）
$env:MESHLINK_API_ADDR = '127.0.0.1:47852'
$env:MESHLINK_API_TOKEN_FILE = '<node-a 数据目录>\api-token'
apps\desktop\src-tauri\target\release\meshlink-desktop.exe

# 5) 主控端：浏览器打开 Web 控制台的串流页
#    http://127.0.0.1:47841/?token=<node-b 数据目录里的 api-token>#/devices/<HOST-NODE 的节点 ID>/remote
```

**这轮实测量到的数**（2026-12-01，本机 HOST-A）：

| 项 | 实测 |
|---|---|
| 链路 | 直连（同一台机器打洞成功） |
| 编码器 | `hw-mft:intel`（硬编）；MFT 5 秒没出帧会卡死 → 回落 `openh264`，冷却期内不再用硬编 |
| 会话分辨率 | 初始 1920×1080 @ 30fps、2 Mbps；画面静止时只发变化的帧 |
| 往返延迟 | **0.60 ms**（守护进程 ping/pong 算的） |
| 光标状态帧 | 3.6 帧/秒，坐标是被控端屏幕的真实像素 |
| 光标形状帧 | **1 帧**（修复后：形状没变就不重发） |
| 分辨率切换 | 主控端点「高清」→ 被控端回报生效 **259 ms**（硬编原地改尺寸，编码器没重建） |
| 自适应降档 | 拥塞反馈 → qp 28 → 42（上限）、目标帧率 30 → 8、码率 537 → 485 kbps |
| 自适应升档 | 链路健康后 qp 42 → 24（慢慢加回来，不震荡） |
| 界面 | 悬浮设置面板 / 会话信息面板 / 精简工具栏 / 显示适配 6 档 / 快捷键 `Ctrl+Alt+H` 收起信息面板，逐个实测可用 |
| 抓屏耗时 | **158～450 ms/帧**（4K 屏缩到 720p，DXGI 是瓶颈 → 质量诊断报「被控端编码跟不上」） |

**实测揪出来的四个缺陷（都已修）**：

1. **光标形状位图每帧重发**（`apps/desktop/src-tauri/src/desktop_host/host.rs`）——
   采样侧把「主控端缓存里有没有这个形状」与「有没有待发的形状」混成了一件事，
   发完就清空 → 下一拍又当成「形状变了」重新取位图重发。
   48×48 的位图有 9 KB，30 fps 的光标通道就是 **270 KB/s 白费**（比视频还大）。
   修法：单独记 `sent_shape_handle`，形状没变就不带位图。
   （实测：修复前 31 个状态帧配 31 个形状帧，修复后 37 配 1。）
2. **Web 控制台的接口地址写死 47831**（`apps/web/src/bridge.ts`）——
   `--web-addr` 换端口启动时，界面全是「连不上控制台」。
   修法：默认用页面自己的来源（`location.origin`）。
3. **反馈帧的耗时是小数**（`packages/ui/src/stores/remote.ts`）——
   界面量到的是小数毫秒，协议要 `u32` → 守护进程把整条反馈 **422** 拒掉，
   **拥塞信号根本送不到被控端**（自适应少了一半依据；桌面端与 Web 端都中招）。
   修法：界面层上报前取整。
4. **界面刷新后被控端的会话不回收**（`crates/meshlink-daemon/src/desktop/viewer.rs`）——
   帧流断了却没人关会话 → 被控端一直占着会话 →
   下一个主控端连上去只会被拒「对方正在被别人控制」。
   修法：帧分发中心记「还有没有活着的读者」，读者走丢 20 秒就收摊（`reader_gone`）。

**顺手加的**：桌面端支持两个开发用的环境变量覆盖
（`MESHLINK_API_ADDR` / `MESHLINK_API_TOKEN_FILE`）——
单机跑「被控端 + 主控端」两个节点时用得上（正式用法不变）。

**这轮没测的**：跨公网的真实抖动与丢包（自适应在真实弱网下的表现）、
被控端的**物理屏同步**（`display_mode`，默认关）、以及**两台真机**的闭环
（§5.2·一 的清单仍未点完）。

**修复之后的回归实测**（2026-12-01，用最终产物重跑一遍本地闭环）：

| 修复 | 怎么验 | 结果 |
|---|---|---|
| 光标形状位图每帧重发 | 拉 12 秒帧流，对比「形状位图帧数」与「光标状态帧里形状**变化**的次数」 | 43 个状态帧 → **1** 个形状帧（形状没变就完全不发；修复前是 31 个状态帧配 31 个形状帧） |
| Web 控制台接口端口写死 | 浏览器打开 `http://127.0.0.1:47841`（**非默认端口**） | 设备列表正常渲染（在线 2/2、直连 1 条、延迟 4 ms） |
| 反馈帧被 422 拒掉 | 喂 12 轮拥塞反馈，看被控端动不动 | qp 28 → 42、目标帧率 30 → 8 —— **反馈确实送达并生效** |
| 会话不回收 | 开会话后**直接断开拉帧连接**（不主动关会话） | 读者走丢后被控端立刻释放会话，理由 `reader_gone`（连着两次都命中） |

功能本身没退化：分辨率切换 **269 ms** 生效（与修复前 259 ms 同量级）、硬编 `hw-mft:intel`、
视频 25 fps、光标状态帧 4.5 帧/秒。

**又抓到一个能力位的坑**（2026-12-01 晚，详见 §4.7·六）：守护进程**替主控端声明了**
光标通道与延迟探测 —— 于是老界面（不认光标独立通道）上**光标会整个消失**；
而桌面端当主控端时**又没声明**这两个能力位（光标就一直烤在画面里）。
两处都修了：能力位按主控端声明透传，桌面端显式声明自己支持的。
对照实测（本地闭环，真帧）：`caps=63` → 光标独立通道**开**，6 秒内
**CursorState 19 帧 + CursorShape 1 帧**；`caps=15` → **关**，CursorState **0 帧**
（光标留在画面里，老界面照样看得到光标）。

#### 5.2·二·一 2026-12-02 那轮排查之后的本地闭环实测

**环境**：同一台机器（HOST-A）—— 会合服务器 + 两个守护进程（`--no-tun`）
+ 开发版桌面端（被控）+ 浏览器里的 Web 控制台（主控）。
**注意**：同机跑两个桌面端时 **DXGI 桌面复制是系统级独占的** ⇒ 后启动的那个只能走 GDI 兜底
（抓屏 88~131 ms/帧）。停掉安装版桌面端后 DXGI 恢复（28~47 ms/帧）。

**自动验收**（`node scripts/verify-remote-desktop.mjs`，真帧）：

| 项 | 实测 | 判定 |
|---|---|---|
| 视频帧 | **308~378**（修复前 175） | ✅ |
| 心跳帧 | 18~19 | ✅ |
| 光标状态帧 | 39~53 | ✅ |
| 光标形状帧 | 1 | ✅ |
| 分辨率切换回执 | **16 ms**（修复前 173 ms） | ✅ |
| 拥塞反馈 | 收下了 | ✅ |
| 往返延迟 | 中位 **2.05 ms**（最小 0.65 / 最大 186） | ✅ |

**被控端串流统计**（每 5 秒一行）：

```text
串流统计：110 帧 / 2.3 MB / 3922 kbps（目标 30 fps，qp 32，丢 0 帧〔编码跟不上 0〕，写桥堵 1 次共 20 ms）；抓屏→编码均值 抓 28.4ms 转 9.4ms 编 12.9ms
```

**修复前**同一行是「丢 8~11 帧〔编码跟不上 0〕」⇒ 现在**丢帧 0**。

**浏览器实测**（Web 控制台的串流页，canvas 像素采样）：

| 项 | 实测 |
|---|---|
| 分辨率 | **1600×900** / 1920×1080（协商值与 SPS 一致，修复前显示 854×480 的乱数） |
| 画面内容 | **100% 非黑**、亮度 0~255、均值 112、**1608 种颜色** ⇒ 不是黑屏、不是纯灰、不是花屏 |
| 帧延时 | **256~405 ms**（修复前是 1796186308608 ms） |
| 网络延时 / 丢包率 | **1~5 ms** / **0.0%** |
| 解码耗时 / 队列延迟 | **1.6~10.8 ms** / **0.0~0.1 ms** |
| 实测帧率 | **25.7 fps**（守护进程统计的网络侧真值；修复前误报成 2 fps 并触发降质） |
| 质量归因 | **正常**（修复前误报「被控端编码跟不上」） |

**会话回收**：读者走掉后 **约 12 秒**释放（修复前最长占了 **2 分半**）。

**这轮没测的**：**两台真机**的闭环（仍是同一台机器）、
**像素级颜色准确性**（要导出 H.264 用 ffmpeg 量饱和度）、
**跨公网慢链路**下的表现（本轮全是本地直连/中继，往返 0.6~5 ms）。

### 5.2·三 串流四期的**跨公网链路实测**（2026-12-01）

**会合协议走 UDP，不是 TCP** —— 用 `Test-NetConnection`（TCP）探 7000 / 7001 / 7002 会**全部返回不通**，
看起来像「会合服务器挂了」，其实服务器好好的（差点误判成环境阻塞）。
判据看守护进程 `status` 里的 `server_connected`：最近 5 秒内收到过 `/Y` 注册回执就算连上了。

**实测到的**（本机 HOST-A ↔ 另一台 `host-c`，公网 198.51.100.20）：

| 项 | 实测 |
|---|---|
| 会合 | 正常（服务器还多给了 7002 当备用会合端口） |
| 本机 NAT | 稳定映射（锥形）—— 6 条 STUN 样本一致 |
| 链路 | 先「中继」→ 池式打洞成功 → **切直连**（198.51.100.20:37381） |
| 往返延迟 | **41 ms** |
| 流量 | 双向都有真实字节（rx 21 KB / tx 30 KB） |

**串流会话开不起来**：对 `host-c` 发 `desktop_session_open` →
`读 HelloAck 失败：IO 错误：early eof`（tokio 的 `read_exact` 读到流尾）。
原因是**对端跑的是旧构建**：不认 v4 新增的帧类型 / 能力位，按协议约定直接拆掉会话
（老对端收到不认识的帧类型会拆会话，见 §2 第 7·十 条）。
**这条报错已经翻译成人话**（`fix(daemon)`，2026-12-01）：
「对方在握手时直接断开连接：可能对方桌面端没开着（不能被控），也可能对方版本太旧（不认新的串流协议）——先确认对方桌面端在运行，还不行就把对方升级到最新版本」
（2026-12-01 对着在线的旧构建对端 `host-c` 实测到的原文）。

**所以跨公网的 v4 串流实测只差一件事：对端升级到新构建**
（Windows 装本轮 NSIS 包；Linux 装 deb / AppImage，或在机器上 `cargo build --release -p meshlink-daemon` + `pnpm build:web`），
装完同账号登录，再按 §5.2·一 的清单点一遍。

**这轮没测的**：真实弱网抖动下的自适应（要 v4 对端配合才能喂到拥塞反馈）。

### 5.2·四 给对端做升级包（Windows 上交叉编译 Linux 守护进程）

对端要升到新构建时，需要一个 Linux 的 `meshlinkd`。本机（Windows）用 zig 交叉编译能出，
但仓库里 `scripts/zig-cc.sh` 那套命令**在 Windows 上按原样跑是跑不通的**，有三个坑：

1. **`cc-rs` 找不到 `sh`**：`CC_x86_64_unknown_linux_gnu="sh scripts/zig-cc.sh …"` 这种「命令带参数」的写法，
   `cc-rs` / `cargo` 在 Windows 上是**按可执行文件路径直接起进程**的，不会走 shell →
   报 `failed to find tool "sh": program not found`。先把 Git 的 `bin` 加进 `PATH`。
2. **链接器参数被当成路径**：`CARGO_TARGET_…_LINKER="sh scripts/zig-cc.sh …"` 会变成
   `could not exec the linker "…\sh C:/…/zig-cc.sh x86_64-linux-gnu"`。
   得包一层 `.cmd`（放 `target/` 里，不入库），`.cmd` 里再调 `sh.exe` + 脚本。
3. **参数太长**：脚本把参数拼成一个字符串再 `exec`，595 个目标文件会撞上
   `Argument list too long`。解法是改用**响应文件**（`zig cc @args.rsp`）——
   写一个自己的 `sh` 脚本，逐个参数改写（`--target=` → zig 目标、`-march=x86-64` → `-mcpu=x86_64`）后逐行写进 rsp 文件。

**可用的做法**（`target/` 下三个包装器，不入库）：

```text
target/zig-cc2.sh    # 改写参数 + 写响应文件 + exec zig cc @rsp
target/zig-cc2.cmd   # 给 cargo/cc-rs 用：sh.exe + zig-cc2.sh x86_64-linux-gnu %*
target/zig-ar.cmd    # 给 cc-rs 用：zig ar %*
```

```powershell
$env:PATH = 'C:\Program Files\Git\bin;' + $env:PATH
$env:CC_x86_64_unknown_linux_gnu = '<repo>\target\zig-cc2.cmd'
$env:AR_x86_64_unknown_linux_gnu = '<repo>\target\zig-ar.cmd'
$env:CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER = '<repo>\target\zig-cc2.cmd'
cargo build --release --target x86_64-unknown-linux-gnu -p meshlink-daemon
```

产物：`target/x86_64-unknown-linux-gnu/release/meshlinkd`。

**怎么确认它能在对端跑**（不用上机试）：扫二进制里的版本符号，最高那个就是要的 glibc 下限 ——

```powershell
node -e "const s=require('fs').readFileSync('target/x86_64-unknown-linux-gnu/release/meshlinkd').toString('latin1');
console.log([...new Set(s.match(/GLIBC_2\.\d+/g)||[])].sort().pop())"
```

2026-12-02 这轮产物要的是 **GLIBC_2.29**（Ubuntu 18.04+ 即可，对端 Ubuntu 26.10 没问题），
动态依赖只有 `libc / libdl / libm / libpthread`。

**升级包里还要带 Web 控制台前端**（`pnpm build:web` 的 `apps/web/dist`）：
守护进程版本只决定协议，**界面层是单独一份** —— 只换二进制的话，
对端跑起来还是旧的界面（没有光标通道与新设置面板）。

### 5.2·五 对端升级包（2026-12-01 收尾又改了三处）

产物在 `target/peer-upgrade/`（不入库），打包成 `target/peer-upgrade.zip`。
**这套流程本身收在仓库里**：`scripts/peer-upgrade/`（脚本 + 怎么重新打包），别只留在 `target/` 里。

```text
peer-upgrade/meshlinkd-linux-x86_64   # 新版守护进程（zig 交叉编译，glibc 下限 2.30）
peer-upgrade/web-dist/                 # 新版 Web 控制台前端
peer-upgrade/upgrade-peer.sh           # 一键升级脚本
peer-upgrade/README-对端升级.md        # 给人的说明
```

本轮改掉的三处：

1. **zip 里的目录前缀**：原来 zip 是**平铺**的（`upgrade-peer.sh` 直接躺在根），
   但说明里写的是 `tar xzf peer-upgrade.zip && cd peer-upgrade` —— 那条命令**会直接失败**。
   现在 zip 里有 `peer-upgrade/` 这一层，命令才对得上。
2. **Web 控制台绑哪个地址**：原来写死 `0.0.0.0:47831` —— 那台机器的**局域网里也能打开**
   控制台（令牌就是钥匙）。现在脚本先找**虚拟网段的 IP**（`ip -4 -o addr show` 里 `100.66.` 开头的），
   绑 `100.66.0.x:47831`：只有组网里的设备够得着，局域网/公网上不暴露。
   找不到虚拟 IP 才退回 `0.0.0.0`，脚本会明说「那时局域网里也能访问」。
3. **起不来能退回去**：换二进制前先把旧的留一份 `.bak`；新版本起不来就自动退回旧二进制并打日志，
   不把对端弄成半残（对端只能人工上机，出错没人救得了）。

**对端掉线这件事**（2026-12-01 22:55 实测）：对端 `host-c` 不再往会合服务器露面
（守护进程停了或网络断了），本机日志是「成员表里有 1 个成员超时下线」→
「对端 node.… 离开了房间，断开链路」。成员表 TTL 只有 **30 秒**
（`link/manager.rs` 的 `MEMBER_TTL`）—— 对端露面超时后本机就把链路拆了。

顺带记一条：**端口转发接口要求对端在成员表里**（`forward.rs` 的 `add()` 查 `manager.members()`），
对端不在线时加转发会被拒（「对端不在线：房间里没有 node.…」）。
想从本机穿隧道访问对端的本地 API（`127.0.0.1:47832`），**前提是对端在线**。

**这次跨机实测的拓扑**（对端升级后）：

```text
Windows HOST-A                      Ubuntu host-c
  桌面端（被控宿主，已登记）  ←── 虚拟网段 100.66.0.13 / .18 ──→  守护进程（新版）+ Web 控制台
  守护进程（新版）                                              ↑ 主控端（浏览器）在这台机器上
```

- **本机是「被控端」**：桌面端开着、已登记成被控宿主（`desktop_status` 里 `host: true`）。
- **对端是「主控端」**：升级后的守护进程带 Web 控制台，浏览器打开它就能看本机的桌面，
  鼠标键盘经**真实公网**往返。
- 主控端的浏览器**开在本机就行**（走虚拟网段 `100.66.0.18:47831`）—— 一个人、一个鼠标就能点完整套清单。
- 帧流往返 = 公网 RTT × 2（本地闭环时只有 2 ms，看不出抖动），**弱网自适应正好有东西可测**。

**流程**：

1. 对端机器上跑一条命令：
   ```bash
   tar xzf peer-upgrade.zip && cd peer-upgrade && sudo bash upgrade-peer.sh
   ```
   脚本最后会打印一条带令牌的地址（形如 `http://100.66.0.18:47831/?token=...`）。
2. 把这条地址写进本机的 `target/peer-web-url.txt`（**令牌是凭据，别贴进对话或文档**）。
3. 本机浏览器打开它 → 设备列表里选 **HOST-A** → 远程桌面。
4. 按 §5.2·一 的 A8 / B9 / C4 逐项过。

### 5.2·六 串流远程桌面的**自动验收脚本**（2026-12-01）

§5.2·一 的清单是**手工点界面**的：跨公网验收时人在两台机器之间来回，
手点也点不出毫秒级数字。`scripts/verify-remote-desktop.mjs` 把其中能自动判的部分
固化成**一条命令**（在**主控端**这一侧跑，被控端不用装任何东西）：

```powershell
node scripts\verify-remote-desktop.mjs --api 127.0.0.1:47842 `
  --token-file <主控端守护进程的 api-token> --host node.xxxxxxxxxxxxxxxx
```

它依次做六件事，每件都给出**可判定的结论**：

| 步 | 做什么 | 判定 |
|---|---|---|
| 1 | 开会话（按 v4 主控端声明能力位 `ALL\|CURSOR_CHANNEL\|LATENCY_PROBE`） | 拿到会话 ID 与协商参数 |
| 2 | 拉帧流，按帧类型计数 | 视频 > 0、心跳 > 0、光标状态帧 > 0、**光标形状帧 ≤ 光标状态帧**（形状不该每帧重发） |
| 3 | 下发一次分辨率切换，量「下发 → `SetDisplayAck`」的耗时 | 回执数值合理（w/h/fps > 0） |
| 4 | 塞一轮拥塞反馈 | 守护进程**收下了**（不能被 422 拒掉） |
| 5 | 发一次延迟探测 | 读到守护进程 ping/pong 算出的往返延迟 |
| 6 | 关会话 | — |

**主控端在另一台机器上**时（跨公网验收就是这种），用端口转发把它的 API 与帧流搬到本机：

```powershell
# 先在本机守护进程上加一条转发：47900 → 对端 127.0.0.1:47842（对端的本地 API）
node scripts\verify-remote-desktop.mjs --api 127.0.0.1:47900 `
  --token-file <对端 api-token> --host node.xxxxxxxxxxxxxxxx `
  --frame-listen 47901 --forward-api 127.0.0.1:47832 `
  --forward-token <本机 api-token> --forward-peer node.yyyyyyyyyyyyyyyy
```

（`--frame-listen` 那条规则脚本自己加、收尾自己删。）

**本地闭环上两种模式都验过**（2026-12-01，判定全绿）：

| 模式 | 视频 | 心跳 | 光标状态 | 光标形状 | 分辨率切换 | 反馈 | 往返延迟 |
|---|---|---|---|---|---|---|---|
| 直连 | 12 | 12 | 42 | 1 | 6 ms（回执 1600x900@30） | 收下了 | 1.19 ms |
| 隧道 | 13 | 13 | 42 | 1 | 6 ms（同上） | 收下了 | 77.2 ms |

**2026-12-02 在公网真实链路上也跑过一遍**（强制留在中继，RTT 400 ms）：**七项全过** ——
视频 36 / 心跳 47 / 光标状态 32 / 光标形状 1 / 分辨率回执 **1411 ms** / 反馈收下了 / 往返延迟 **2026 ms**。

脚本这一轮也修过三处（**不然根本测不出来**）：

| 问题 | 后果 | 修法 |
|---|---|---|
| 接口调用没有超时 | 守护进程不回就永久挂住，验收跑不出结果 | `Daemon.call()` 加 **15 秒**超时 |
| 帧类型常量写错了（Ping 0x06→0x11、Pong 0x07→0x12） | 延迟探测发出去对端不认 | 按协议表的真实值改正，并补上 Feedback / End |
| 分辨率回执只等 6 秒 | 慢链路上回执迟到（实测 1.4 秒）会被误判成「没收到」 | 等 **20 秒**，能区分「迟到」与「丢失」 |

### 5.3 端到端冒烟

```powershell
powershell -ExecutionPolicy Bypass -File scripts/smoke-test.ps1
```

覆盖中继 / 直连 / 中继→直连升级 / 池式打洞 / **端口转发** / 三节点同房间六条链路，日志在 `target\smoke-logs`。
脚本自己起 `meshlink-server`（含账号 API）与几个 `meshlinkd`（每个一个 `--api-port` 与数据目录），
**先登录账号再起守护进程**（设备靠账号的凭据进组），用 `meshlink devices --json` 断言，
收尾杀整棵进程树。端口转发那条用例现在会真跑（守护进程返回 `not_implemented` 时才跳过 ——
它已经不返回那个码了）。端口基址默认 17100，`$env:MESHLINK_SMOKE_BASE` 可改（回显服务仍是 19999）。

---

### 5.4 IPv6 直连的真机验证（**做过一轮，不通**）

两台设备都有公网 IPv6 时走哪条路，要看这些：

| # | 做什么 | 期望 |
|---|---|---|
| 1 | HOME ↔ 小米（两端都有公网 IPv6） | 日志依次出现「IPv6 直连探测开始」「找到直连路径：通道 N → [v6 地址]」「路径切换：…（通道 N）」「直连路径已确认」；`ping <对端虚拟 IP>` 是直连量级；详情页显示「直连（IPv6）」 |
| 2 | MINI ↔ 任一台（MINI 没有公网 IPv6） | 日志里**没有** IPv6 探测；其余与今天一致（走 IPv4 直连） |
| 3 | 小米在蜂窝下 | 先量 IPv6 路径 MTU（`≥ 1406` 才能用上 IPv6 直连）；更小时应看到验证超时后**自动退回 IPv4**，连接照常可用 |
| 4 | 开着代理 TUN（Clash / sing-box）时 | 桌面端日志里有「已加 IPv6 主机路由 …」；关掉代理则 IPv6 直连探测包被它截走（表现是 IPv6 互探不通） |
| 5 | Windows 防火墙 | 按程序放行的规则对 IPv6 也要生效（不通就查 `firewall.rs` 的入站规则） |
| 6 | 单边可达 | 一端报一个「IP 对得上、端口是黑洞」的 IPv6 候选 → 只有一端能命中 → 两端都应走 IPv4（回环用例 `one_sided_ipv6_hit_is_discarded_and_ipv4_still_works` 守着这条） |
| 7 | **不通时先分清是网络还是判定** | 看「IPv6 探测未通（…，收到对端探测 X 次、收到回应 Y 次…）」这行：X=0 且 Y=0 → 网络不通（**2026-11-25 的实况**）；X>0 → 对端探得到我们；Y>0 仍不算命中 → 判定过严 |

**先验网络通不通，再验代码**（省下大量猜测）：

```powershell
# 1) 本机的 IPv6 出口通不通
ping -6 240c::6666                       # 联通（通 = 本机 IPv6 正常）
nslookup -type=AAAA www.qq.com 2409:8080:381e:e301::1:14   # 中国移动（超 = 到移动 IPv6 不通）
# 2) 对端的 IPv6 地址通不通
ping -6 <对端的 IPv6 候选>               # 全部超时 = 地址已失效 / 被防火墙挡
tracert -6 -h 10 <对端的 IPv6 候选>       # 出网关就没响应 = 大概率不是活地址
```

**回环里的等价验证**（自动，跑得很快）：

```bash
cargo test -p meshlink-core --test mesh_loopback two_nodes_upgrade_to_ipv6_direct
cargo test -p meshlink-core --test mesh_loopback peer_without_ipv6_candidates_falls_back_to_ipv4
cargo test -p meshlink-core --test mesh_loopback one_sided_ipv6_hit_is_discarded_and_ipv4_still_works
cargo test -p meshlink-core --test mesh_loopback hello_from_eager_peer_survives_the_ipv6_phase
```

### 5.4·一 个人数据别漏进仓库（`scripts/check-personal-data.mjs`）

真实测试时经常把自己的**住宅 / CGNAT 公网 IP** 写进文档或日志 ——
那会暴露「谁的线路、谁在用」。当前文件改掉没用的是**历史**：
`git log -p --all` 里还留着。

```sh
# 1) 本地记一份「不能出现的字面量」（**不入 git**，见 .gitignore）
#    仓库根的 .personal-data.local.json：{ "literals": ["你的公网 IP", "你的主机名"] }
#    或环境变量 MESHLINK_FORBIDDEN="ip1,ip2"

# 2) 查当前文件
node scripts/check-personal-data.mjs

# 3) 连历史一起查
node scripts/check-personal-data.mjs --history
```

**脚本本身不内置任何人的 IP**（那才叫泄漏）——查什么由本地清单决定。

> **开源前已完成**：当前文件里的个人服务器 IP、住宅公网 IP、IPv6 地址、主机名与域名已替换为
> 示例值（`203.0.113.10` / `198.51.100.20` / `2001:db8:…` / `HOST-A` 等），第三方产品分析记录已删除；
> 公开历史已重建为单一初始提交（旧历史只留在本地备份分支 `backup/pre-open-source`，不进入公开仓库）。

> **清历史是破坏性操作**：要重写提交（`git filter-repo`）并**强推**，
> 所有人得重新 clone；GitHub 上被覆盖的旧提交在一段时间内仍能按 SHA 访问。
> 做之前先备份（`git branch backup/pre-purge`），确认没问题后再删备份分支。

### 5.5 IPv4 打洞的排查口径

IPv4 打洞不通时，**先看结束日志的那三个数**（见 §4.5 第 46 条）：

```text
打洞结束：exhausted（池式·锚点；发出探测 2080，收到对端探测 0，收到回应 0；直连 0 条；2 轮；通道 1 条）
```

| 看到的 | 意思 | 下一步 |
|---|---|---|
| `收到对端探测 = 0` | 本端的探测**包根本没到对端** | 查本机出网（NAT / 防火墙）、对端登记的公网地址是不是过期 |
| `收到对端探测 > 0`、`收到回应 = 0` | 对端探得到本端，但**本端的探测没人回** | 多半是对端的 NAT 过滤：两端口都对称时，对端的包打在「对服务器」的映射端口上会被丢（§2 第 5·一条） |
| 两个数都有、`直连 = 0` | 探测到了对端，但**没算命中** | 查命中判定与地址改写（§4.5 第 37、38 条） |
| `打洞结束：budget` | 本机同时进行的池式轮次满了，**没排上名额** | 同一台设备上链路太多；等别的链路打完，或减少同时在线的设备 |
| `打洞结束：negotiation-timeout` | **对端没来**（连 `Hello` 都没收到） | 查对端是不是起得晚、或控制流被防火墙挡了 |
| `打洞结束：ineligible` | 对端报的打洞预算**越界** | 对端版本不对（旧的越界预算会被直接拒掉） |

**回环里的等价验证**（自动，跑得很快）：

```bash
# 仿真：两端都是对称 NAT，锚点撞上池的通道后两端得到同一条直连
cargo test -p meshlink-core --lib link::punch::tests::接听端是对称_nat_时_锚点撞上通道后两端得到同一条直连
# 统计里看得出包停在哪一步
cargo test -p meshlink-core --lib link::punch::tests::negotiation::统计里能看出包到了哪一步
# 重试也撞不上：用完预算就结束（发出探测 400，收到对端探测 0，收到回应 0）
cargo test -p meshlink-core --lib link::punch::tests::重试也撞不上_用完预算就结束
# 池一侧等共享预算：拿到名额才开通道
cargo test -p meshlink-core --lib link::punch::tests::negotiation::池一侧等共享预算_拿到名额才开通道
```

## 6. 一句话提醒

**改 `crates/meshlink-core/src/link/` 之前，先把 §4.5 那十条读完。**
每一条都是花真实机器、真实网络踩出来的，看起来「显然应该那样写」的地方，恰恰是坑。
