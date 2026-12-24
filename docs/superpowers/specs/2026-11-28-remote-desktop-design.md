# 串流远程桌面：设计

日期：2026-11-28
状态：待批准

## 1. 目标与非目标

### 目标

1. **在 meshlink 已有的 P2P 链路上加「串流远程桌面」**：一端抓屏编码推流，另一端解码显示并注入键鼠。
2. **完全复用现有直连能力**：流量走**那条已经建好的 QUIC 链路**（中继 ↔ 直连换路对串流透明，
   连接不重建，正在进行的会话不中断）；**不引入第二套连接**（不开 WebRTC / ICE / TURN）。
3. **不破坏现有功能**：端口转发、IP 隧道、升级控制流、本地 API 的行为与 JSON 形状**一字不改**；
   旧版本对端收到新流类型时**优雅丢流**（现有的 `warn + stop` 路径），连接不带崩。
4. **全平台被控**：Windows / Linux / macOS 桌面端既能当**被控端**也能当**主控端**。
5. **安卓只当主控端**：能看、能操作桌面设备；不做被控（MediaProjection + 无障碍服务的被控链路不在本期范围）。
6. **同账号即可控**：同一账号下的设备默认可信，**不做被控端授权弹窗**（与账号体系「同账号设备在一个房间」的信任模型一致）。
7. **Web 控制台能看能控**（Chromium 系浏览器，**本机浏览器**——守护进程的 Web 端口只监听回环，见 §12 Q5）：界面层只有一份，Web 端不应缺席。

### 非目标

- **不做音频**、剪贴板、文件传输（留帧类型与接口位，本期不实现）。
- **不做被控端授权 / 黑白名单 / 会话审批**（用户已明确：同账号即可）。
- **不做 UAC 安全桌面 / 锁屏界面的抓屏与注入**（需要 SYSTEM 服务配合，见 §10 风险）。
- **不改链路层**（`link/` 下的 `board.rs` / `upgrade.rs` / `manager.rs` 一行不动；`HANDOFF §4.5` 的边界全部保留）。
- **不改 ALPN**（`meshlink/3` 不变）、**不改会合协议**、**不改服务端**。
- **不做硬编码优先的编码策略**（先软编打底，硬编按平台做成 feature，见 §5.3）。
- **不做 iOS**；**安卓不做被控**；**Web 控制台不做被控**（守护进程在 Session 0 / 无图形会话，抓不到屏）。

### 反目标（做成了也算失败）

- 串流把 IP 隧道挤到不可用（ping 虚拟 IP 大量丢包）或把升级验证挤超时。
- 旧版本对端收到新流类型时连接断开、或端口转发失效。
- 桌面端 WebView 进程以提权身份运行（违反仓库铁律「桌面端永远不提权」）。
- 守护进程里出现任何抓屏 / 注入代码（Session 0 抓到黑屏、注入打到无人桌面）。
- 主控端的画面延迟随时间累积（队列无界、帧越积越多）。

## 2. 现状评估

### 2.1 crossdesk / MiniRTC 的做法与取舍

crossdesk 的串流引擎是 [MiniRTC](https://github.com/kunkundi/minirtc)（LGPL-3.0，C++17）：一个裁剪版 WebRTC 栈——
WSS 信令 + ICE/STUN + TURN（coturn）+ libnice 打洞 + SRTP 媒体 + RTP/RTCP + NACK + 带宽估计 + 帧率/分辨率降级策略；
编解码 H.264（NVENC / WMF / VideoToolbox / OpenH264 兜底）、H.265、AV1；键鼠等控制消息走独立 DataChannel；
**抓屏与注入不在引擎里**，由应用层各平台自己做。

| 它的做法 | meshlink 的对应 | 结论 |
| --- | --- | --- |
| 自带 ICE / TURN / 信令 | 已有「先中继、后台换直连、连接不重建」的 QUIC 链路 | **不复用它的连接层**：那等于在 QUIC 旁边再开一条并行 WebRTC 连接，要自建 TURN、丢掉直连能力 |
| RTP + NACK + FEC + 拥塞控制 | QUIC 可靠流（自带拥塞控制与重传） | **不复用它的媒体传输**：桌面串流对丢包容忍度高于对延迟的需求，可靠流 + 关键帧请求足够 |
| 分层：抓屏 → NV12 → 编码 → 带宽自适应 → 解码 → 渲染；控制面独立 | — | **借鉴这个分层**，每层做成 trait，平台实现各一个文件 |
| 帧级码率控制、`MaintainResolution` 降级策略、IDR 周期 | — | **借鉴策略**：QP 模式 + 接收端反馈调 QP / 帧率 |

许可：crossdesk 本体 GPL-3.0，MiniRTC LGPL-3.0。**两者都不引入**；只借思路。新引入的编解码依赖见 §5.3（全部 BSD / Apache / MIT 系）。

### 2.2 meshlink 里决定方案的硬事实

| # | 事实 | 位置 | 对设计的影响 |
| --- | --- | --- | --- |
| F1 | 流类型注册表已存在：`0x01` TCP 隧道 / `0x02` IP（保留）/ `0x03` 测速 | `crates/meshlink-core/src/stream.rs:44-51` | 新流类型**只加不改**：`0x04` 串流会话 |
| F2 | 入站流只有一个消费者 `tunnel::accept_tunnel`，未知类型 `warn + recv.stop` 丢流 | `tunnel.rs:357-390` | 新类型接进它的分派；**旧对端遇到新类型优雅丢流 → 向后兼容天然成立** |
| F3 | 「API 驱动开一条流」有范例：`App::speed_test` 拿 `Arc<Link>.conn` 开流 | `app.rs:843-863` | 串流照抄：**不碰 `link/`** |
| F4 | 开流必须在「链路进表之后」，否则会被对端吃成升级控制流 | `manager.rs:1704-1742`、`forward.rs:568-576` | 只用 `manager.wait_link(peer)` 拿到链路之后再 `open_bi` |
| F5 | 同一条 QUIC 连接共享一个拥塞控制器；无流优先级；数据报缓冲连接级共享 1 MiB；**`conn.stats().path` 有 `rtt / cwnd / lost_packets / congestion_events`，没有 `send_window`** | `quic.rs:102-118`、quinn-proto `connection/stats.rs` | 串流**必须走流不走数据报**，且发送端必须**限速 + 让路**（§5.5）；让路算法只用 `stats().path` + `write_all` 实测耗时 |
| F6 | `MAX_UDP_PAYLOAD = 1340` → 数据报稳定态 ≈ 1302；窄路径退到 1200 | `quic.rs:76-141` | 串流走可靠流，只受「变慢」影响，不受「发不出」影响 |
| F7 | `KEEP_ALIVE = 10s`、`IDLE_TIMEOUT = 20s` | `quic.rs:53,56` | 链路断开最慢 20 s 才被发现 → 会话层要有自己的心跳与超时（§5.6） |
| F8 | **桌面端只是守护进程 API 的客户端，手里没有 `Manager` / `Link.conn`** | `apps/desktop/src-tauri/src/state.rs`（`Client::connect`） | 被控端抓屏在桌面端、QUIC 流在守护进程 → **两者之间要一座本地桥**（§4.2） |
| F9 | **安卓 App 进程内持有 `Manager`，但没有 `accept_bi` 消费者** | `apps/android/src-tauri/src/state.rs:1218-1320` | 安卓只做主控（只需 `open_bi`）恰好绕开这个缺口；**本期不给安卓加 accept 循环** |
| F10 | 本地 API 是 NDJSON（一行 ≤ 1 MiB，一行一请求、连接内串行）；事件只有 `Devices` / `Status` 两种；`Client::call` 有 `call_lock` 串行化；桌面端 `AppState.client` 是**整段持锁**的 `Mutex<Option<Client>>`，`CALL_TIMEOUT = 10 s` | `api/ndjson.rs:37,213-286`、`apps/desktop/src-tauri/src/state.rs:35,224-243` | 串流帧**不走 NDJSON**；会话控制走「句柄式」请求 + 新事件类型（§4.4）；**远程桌面不复用 `AppState.client`**（否则 60 Hz 输入与状态轮询互相排队、握手期间整条命令面冻结） |
| F11 | 守护进程：Windows SCM `LocalSystem`（Session 0）、Linux 仅 `CAP_NET_ADMIN` 不在图形会话、macOS root LaunchDaemon | `service/windows.rs:55`、`meshlinkd.service:47-55`、plist | **抓屏 / 注入只能在用户会话的进程里做 = 桌面端**（F8 的桥就是为此） |
| F12 | 桌面端 `tokio` 只开了 `rt,rt-multi-thread,macros,sync,time,process,net`；`rustls` 走 `ring` 刻意避免 C 工具链 | `apps/desktop/src-tauri/Cargo.toml` | 新依赖尽量纯 Rust；C 依赖只允许 OpenH264（有源码包，`cc` 构建） |
| F13 | Tauri v2 `Channel<InvokeResponseBody::Raw>` 推二进制块到前端是 `ArrayBuffer`（> 1 KiB 走 fetch 而非 eval），50 MiB ≈ 115 ms；但 `Channel::send` 是 **fire-and-forget、队列无界** | Tauri 2.12 `ipc/channel.rs:36-39,188,300-325` + 实测博客 | 串流帧走 `Channel`（Rust → WebView），不走 `invoke` 返回值、不走 event；**无界队列意味着背压必须由我们自己管**（§4.8） |
| F14 | WebCodecs `VideoDecoder` 原生支持 H.264 Annex-B；WebView2 / Chromium / Android WebView 都带；Firefox 不支持 H.264 | W3C AVC 注册、Chromium 文档 | 解码用 WebCodecs（三端同一份代码）；**Web 控制台限 Chromium 系**；Firefox 明确报「不支持」 |
| F15 | `Device` 没有「对端支持哪些能力」字段；`BridgeCapabilities` 是本机静态声明 | `api/mod.rs:671-703`、`packages/ui/src/api/types.ts:193-200` | 「对端能不能被控」要靠**运行时协商**（§4.3 握手），UI 只按本机能力显示入口 |
| F16 | 账号设备表 `State.account_devices: Vec<AccountDeviceView>` **没有「属于哪个账号」的字段**；在**共享网络**里它查的是**全网设备**（含别人账号的） | `app.rs:140,1289-1323`、`account.rs:322-352` | 「同账号即可控」在现有数据上**无法与「同共享网络即可控」区分** → 见 §4.4 信任校验与 §12 待决 Q1 |
| F17 | `EventSnapshot` 是 `watch` 里的**状态快照**（只留最新一份），`snapshot_events` + `PushedVersions` 被 NDJSON 与 SSE **共用**；`read_state()` 返回 std `RwLockReadGuard`（不能跨 `.await`） | `api/mod.rs:559-573`、`ndjson.rs:291-340`、`web.rs:179-200`、`app.rs:1613-1615` | 新事件必须是**快照里的一个版本槽**（不能是边缘事件，否则两次变化挤在一次发布之间就丢）；取设备表要进锁、克隆、立刻出锁 |
| F18 | 桌面端 `tokio` **没有 `io-util`**（`AsyncReadExt` / `AsyncWriteExt` 用不了）；安卓端只有 `time,sync,rt,macros`（连 `net` 都没有） | `apps/desktop/src-tauri/Cargo.toml`、`apps/android/src-tauri/Cargo.toml` | 桌面端加 `io-util`；安卓端只用 quinn 原生的 `RecvStream::read` / `SendStream::write`，不改 feature 面 |
| F19 | 对端是**安卓 / 旧版守护进程**时，收到 `0x04` **不会回任何东西**（安卓没有消费者；旧版 `recv.stop(0)`） | `tunnel.rs:391-397`、安卓工程无 `accept_bi` | 主控端等 `HelloAck` 必须有超时，超时映射为「对端不支持」 |

## 3. 方案选择

| 方案 | 内容 | 取舍 |
| --- | --- | --- |
| **A（采纳）** | 自研轻量串流协议跑在现有 QUIC 双向流上；抓屏 / 编码 / 注入做成 trait，各平台一个实现文件；解码渲染用 WebCodecs；被控端的抓屏在桌面端进程，经**本地回环桥**接到守护进程的 QUIC 流 | 零新网络协议、完全复用直连换路、许可干净、三端可落地；代价：带宽自适应要自己写（可靠流 + 反馈调 QP 已够用） |
| B | 嵌入 MiniRTC，用它的 Direct-IP 模式把信令跑在 meshlink 流上、媒体走虚拟 IP | 要走 IP 隧道（吃 MTU 坑）、ICE 默认排除 TUN 接口、C++ 工具链 + xmake、LGPL / GPL 边界、三端各自接入；**丢掉 meshlink 的核心价值**（连接透明换路） |
| C | 只做入口整合：一键拉起 `mstsc` / 系统 RDP 客户端 | 不是「串流模块」；用户明确要的是模块本体 |

采纳 **A**。B 的根本问题是 MiniRTC 把「连接」和「媒体」绑死，而 meshlink 的价值恰恰是「连接已经打通且透明换路」；
C 不满足需求。

## 4. 架构

### 4.1 分层

```text
┌──────────────────────── 主控端（看 + 操作） ────────────────────────┐
│  界面层 packages/ui：RemoteDesktopPage（canvas + 工具栏 + 输入采集）  │
│    │ Bridge.remoteDesktop*()：三端各一份 bridge 实现                  │
│  ┌─────────────── 主控端宿主（桌面端 Rust / 安卓 Rust / 守护进程）──┐  │
│  │ DecoderSink（WebCodecs，在 WebView 里）◀── 帧通道 ──┐            │  │
│  │ Controller（会话状态机 + 输入事件编码 + 反馈发送）    │            │  │
│  └────────────────────────────────────────────────────┼───────────┘  │
│                        QUIC 流（TAG_DESKTOP 0x04）     │              │
└────────────────────────────────────────────────────────┼──────────────┘
                                                         │ 帧数据（H.264）
┌──────────────────────── 被控端（被看 + 被操作） ───────┼──────────────┐
│  守护进程：accept 分派 → 本地回环桥（§4.2）             │              │
│      ▲ TCP 回环                            ▼ TCP 回环  │              │
│  桌面端进程（用户会话）：DesktopHost                      │              │
│    Capturer（DXGI / PipeWire / SCKit）→ NV12 → Encoder（OpenH264）──┘              │
│    Injector（SendInput / uinput+X11 / CGEvent）◀── 输入事件（同一条 0x04 流）       │
└──────────────────────────────────────────────────────────────────────┘
```

**职责边界**：

| 层 | 住在哪 | 干什么 | 不干什么 |
| --- | --- | --- | --- |
| `core::desktop` | `meshlink-core`（新模块） | 协议帧编解码、会话状态机、流类型分派、反馈/码率控制算法（纯函数） | 抓屏、编码、注入、UI |
| `daemon::desktop` | `meshlink-daemon`（新模块） | accept 分派接入、本地回环桥、会话表、API 请求处理 | 抓屏、编码、注入 |
| 桌面端 `desktop_host` / `desktop_view` | `apps/desktop/src-tauri`（新模块） | **被控**：抓屏 → 编码 → 桥；注入。**主控**：桥 → 帧 → `Channel`；输入采集 | 不碰 QUIC |
| 安卓 `desktop_view` | `apps/android/src-tauri`（新模块） | **主控**：`Link.conn` → 帧通道；输入 | 不做被控 |
| Web | `apps/web/src/bridge.ts` + 守护进程 `api/web.rs` | 主控：新 HTTP 分块端点拉帧（§4.5） | 不做被控（守护进程抓不到屏） |
| `packages/ui` | 共用界面层 | 查看器页面、输入采集、能力探测 | 不碰平台 API |

### 4.2 被控端的本地回环桥（解 F8 + F11）

被控端有**两个进程**要协同：守护进程（持有 QUIC 连接）和桌面端（能抓屏）。

```text
对端主控 ──QUIC 0x04 流──▶ 守护进程 accept 分派 ──▶ 找到本机宿主的桥连接 ──copy_bidirectional──▶ 桌面端宿主
```

**桥的建立**（桌面端启动时，三条各自独立的回环 TCP 连接：现有的 NDJSON 控制连接、**宿主登记连接**、每会话一条**桥连接**）：

```text
① 宿主登记连接（长连接，只做登记、不跑帧）
   桌面端 → 守护进程：连 127.0.0.1:47832（同一个 API 端口），首行 {"token":"<api-token>"} 握手（与 NDJSON 相同）
   桌面端 → 守护进程：{"method":"desktop_host_register","params":{"caps":{"encoder":"openh264","monitors":2,"capture":"dxgi"}}}
   守护进程 → 桌面端：{"type":"ok","result":{}}
   → 这条连接**保持打开、不再发任何请求**；它断开 = 宿主下线（守护进程据此清登记）

② 宿主监听端口（守护进程在 127.0.0.1:0 上开一个 TcpListener，端口随①的 ok 返回给桌面端，叫 host_port）
   桌面端连上后第一行必须是 {"token":"<host_token>"}（host_token 是①返回的一次性随机令牌，32 字节）
   → 校验通过后这条 TCP 变成「每会话接一条桥连接」的入口（见 ③）

③ 桥连接（每个会话一条，会话结束即关）
   对端开 0x04 流 → 守护进程在②的监听上 accept 一条新 TCP（桌面端已预连、排队等着）
   → 守护进程把「QUIC 流 ⇄ 这条 TCP」做 copy_bidirectional；TCP 上跑的是 **0x04 标记之后**的字节，**字节透明**
```

* **登记连接 vs 桥连接分开**（解 reviewer 指出的矛盾：`copy_bidirectional` 只能承载一条 QUIC 流 = 一个会话，"长连接"与"透明"不能同时成立）。登记连接的生命周期 = 宿主的生命周期；桥连接的生命周期 = 会话的生命周期。
* **桥连接的供给**：桌面端在②的监听上**预先连好 N 条**（N = 允许的并发会话数 + 1，本期 N = 2）排在守护进程的 accept 队列里；守护进程每接一个 0x04 流就从队头取一条；桌面端发现某条桥连接被用掉（收到首字节）就补连一条。
* **同一时刻只允许一个宿主**：后到的 `desktop_host_register` 被拒绝 `desktop_host_busy`；先到的不受影响。
* **宿主下线**：登记连接断（桌面端退出 / 崩溃）→ 守护进程清掉宿主登记、关掉②的监听、把进行中的会话标为 `closed(host_gone)`。
* **为什么走现有的 API 端口做登记**：不新增**对外**监听端口（②的 `host_port` 是回环临时端口、随机会、一次性令牌），令牌校验复用 `handle_conn` 的握手。
  * `desktop_host_register` 是一个**普通 `Request` 变体**；令牌只有本机用户能读到，与 NDJSON API 同一信任边界。
  * **不允许经 Web 控制台调**：`web.rs` 的 `call_api` 显式拒绝这个方法（Web 端没有桌面宿主，调了也没意义，还可能是攻击面）。

**桥上为什么透明（host 侧）**：守护进程不理解 0x04 帧的内容（它不抓屏、不编码），对「已通过校验、已找到宿主」的流只做 `copy_bidirectional`。**唯一的例外**是 `End{no_host | busy | denied | unsupported}` 这四种拒绝 —— 它们由守护进程用 `core::desktop::frame` 直接编码写回流里（流刚开、还没桥出去）。好处是**帧协议只有一份实现**（`core::desktop::frame`），守护进程只在拒绝路径上编码，不解码。

### 4.3 0x04 流上的帧协议

**一条 QUIC 双向流**承载整个会话（控制 + 帧走同一条流，用帧类型区分），**流首字节是 `0x04`**（流类型标记）。

```text
流首（被控端 accept 分派读的就是这一字节）：[0x04]
之后是若干帧，长度前缀 + 类型：
帧：[u32 len（大端，不含自身 4 字节）][u8 frame_type][payload(len-1 字节)]
```

| `frame_type` | 方向 | payload | 说明 |
| --- | --- | --- | --- |
| `0x01` Hello | 主→被 | JSON：`{ver:1, codec:"h264", max_w, max_h, max_fps, bitrate_kbps, monitor:null, controls:true}` | 主控端能力与期望 |
| `0x02` HelloAck | 被→主 | JSON：`{codec:"h264", w, h, fps, encoder:"openh264", monitors:[{id,x,y,w,h}]}` | 实际参数；`monitors` 给主控端选显示器 |
| `0x03` Frame | 被→主 | `[u64 pts_us][u8 flags][bitstream…]`，flags bit0 = keyframe，**其余位保留、必须为 0** | H.264 Annex-B（SPS/PPS 随关键帧带） |
| `0x04` KeyframeReq | 主→被 | 空 | 丢帧 / 花屏 / 解码错误后请求 IDR |
| `0x05` Input | 主→被 | `[u8 kind][…]`（见下表） | 键鼠事件 |
| `0x06` Feedback | 主→被 | `[u32 recv_frames][u32 lost_frames][u32 dec_ms][u32 queue_ms]` | 500 ms 一次；`recv_frames` / `lost_frames` 是**累计值**（接收端按 `wrapping_sub` 算增量），`dec_ms` / `queue_ms` 是**本周期**的最大值 |
| `0x07` End | 双向 | JSON：`{reason:"done"|"no_host"|"busy"|"denied"|"unsupported"|"host_gone"|"peer_left"|"error"}` | 任一侧结束会话 |
| `0x08` Heartbeat | 双向 | `[u64 ts_us]` | 每 2 s；对端 10 s 没收到任何帧（含媒体帧）→ 判会话死（解 F7） |

**Input 帧 payload**：

| kind | 事件 | 后续字节 |
| --- | --- | --- |
| `0x01` MouseMove | 绝对坐标（以被控屏幕分辨率为准） | `[u16 x][u16 y]` |
| `0x02` MouseButton | `[u8 button(0=左 1=中 2=右 3=滚轮上 4=滚轮下)][u8 down(0/1)]` | |
| `0x03` MouseWheel | `[i16 dx][i16 dy]` | |
| `0x04` Key | `[u16 vk][u8 down(0/1)][u16 scancode]` | `vk` 是**权威**的跨平台「语义键码」（§4.6）；`scancode` 是给 Windows 原生注入用的物理扫描码，**其他平台忽略** |
| `0x05` Text | UTF-8 字节 | 文本输入（IME 合成后的字符串） |

* Hello / HelloAck / End 用 JSON（低频、可读、好排查）；Frame / Input / Feedback 用二进制（高频、定长）。
* **字节布局约定**：所有多字节整数**大端**（与 `u32 len` 一致）；`pts_us` / `ts_us` 是被控端**单调时钟**的微秒数（不做两端时钟同步）；坐标 `u16` 按 `HelloAck` 给的分辨率 clamp；`MAX_FRAME = 16 MiB` 只管 `len`（含 `frame_type`）。超过即视为协议错误，关流。单帧 H.264 1080p 关键帧通常 < 300 KiB，留足余量。
* **版本兼容**：Hello / HelloAck / End 的 JSON 结构体全部 `#[serde(default)]` + 忽略未知字段（只加不改）；`ver != 1` → 回 `End{reason:"unsupported"}` 并关流（fail-closed）。
* 帧类型常量与编解码在 `core::desktop::frame`；**全部是纯函数**，Windows CI 上就能测（含 fuzz 式的随机字节不 panic）。

### 4.4 会话生命周期与 API

**会话建立**：

```text
主控端                                      被控端
  │ wait_link(peer) → open_bi → 写 0x04        │
  │── Hello ──────────────────────────────────▶│ accept 分派 → 有宿主？→ 桥接到桌面端
  │                                            │ 无宿主：回 End{no_host}，关流
  │                                            │ 已有会话：回 End{busy}，关流
  │◀─ HelloAck ────────────────────────────────│ 宿主抓屏、起编码器
  │◀─ Frame(key) Frame(p) Frame(p) … ──────────│
  │─ Input / KeyframeReq / Feedback / Heartbeat ▶│
  │─ End{done} ───────────────────────────────▶│ 或任一侧 stop / 流断 / 心跳超时
```

**信任校验（同账号即可控）**：被控端守护进程在分派到桥之前，校验**对端节点在本机的账号设备表里**。
不在设备表里 / 设备表为空或拉不到 → `End{reason:"denied"}`（fail-closed）。**不做授权弹窗**。

* 数据来源：`State.account_devices: Vec<AccountDeviceView>`（**不是** `read_state().account`，那里面没有设备表）；取法是 `App` 上的一个**同步小函数** `fn desktop_peer_trusted(&self, peer_id: &str) -> bool`：进读锁 → 扫表 → 立刻出锁（`read_state()` 返回的是 std `RwLockReadGuard`，不能跨 `.await`）。
* `AccountDevice.id` 与链路的 `Link.peer_id` 是**同一 ID 空间**（`node.<16 hex>`），直接比对。
* **⚠ 共享网络**：在共享网络里 `account_devices` 查的是**全网设备**（含其他账号的），而 `AccountDeviceView` **没有「属于哪个账号」的字段** —— 按现有数据，「同账号」与「同共享网络」**分不开**。本设计按 **§12 Q1 的待决**处理：在用户定下之前，默认实现为「在设备表里即可」，并把「按账号过滤」做成一个可开关的纯函数（`core::desktop::trust::peer_trusted(peer, devices, mode)`），服务端补字段后不改协议。

**本地 API 新增**（句柄式；`Open` **立即返回**，握手结果走事件，避开 `Client::call` 的 10 s 超时与 `skip_next` 丢响应）：

| `Request` 变体 | 参数 | 返回 | 说明 |
| --- | --- | --- | --- |
| `DesktopHostRegister` | `caps` | `{host_port, host_token}` | 桌面端被控宿主登记（只许本机桌面端调；Web 路由拒绝）；`host_token` 一次性随机 |
| `DesktopSessionOpen` | `peer, max_w, max_h, max_fps, bitrate_kbps, controls, monitor` | `{session_id, frame_port, frame_token}` **立即返回**，此时状态是 `connecting` | 主控端开会话；握手完成 / 失败经 `Desktop` 事件推 `open` / `closed(reason)` |
| `DesktopSessionInput` | `session_id, events: [...]` | `{}` | 批量送输入事件（≤ 64 条 / 次） |
| `DesktopSessionKeyframe` | `session_id` | `{}` | 请求关键帧 |
| `DesktopSessionFeedback` | `session_id, recv_frames, lost_frames, dec_ms, queue_ms` | `{}` | 主控端周期上报 |
| `DesktopSessionClose` | `session_id` | `{}` | 关会话 |
| `DesktopStatus` | — | `{host: bool, host_caps, sessions: [...]}` | 本机能不能被控、会话列表（见 §12 Q3） |

**帧数据怎么到界面**（**不走 NDJSON**，解 F10）：

* 守护进程内部：每个会话一个**有界帧通道** `mpsc::channel::<Frame>(8)`（满了丢到下一个关键帧）；QUIC 读半部由转发任务独占、往通道里送；QUIC 写半部由会话表里的 `Mutex<SendStream>` 独占（Input / KeyframeReq / Feedback / Heartbeat 都经它写）。守护进程 **viewer 侧**用 `core::desktop::frame` 解析 / 编码（这是「唯一一份帧实现」的第二个使用方）。

| 端 | 帧通道 |
| --- | --- |
| 桌面端主控 | 桌面端 Rust **自持一条独立的 `Client`**（独立连接、独立超时，**不复用 `AppState.client`**，否则 60 Hz 输入与状态轮询互相排队）；连守护进程的 **`frame_port`**（`127.0.0.1:0`，只认 `frame_token`，**只读**：字节 = `Frame` 帧原样，上行控制全走 `POST /api` 那条 NDJSON）；读出帧后经 Tauri `Channel<InvokeResponseBody::Raw>` 推给 WebView（F13） |
| 安卓主控 | `Link.conn` 就在进程内，直接读 0x04 流（quinn 原生 `RecvStream::read`，F18）→ `Channel` |
| Web 主控 | 守护进程 `api/web.rs` 新增 `GET /api/desktop/{id}/frames`：**直接订阅该会话的帧通道**（`Body::from_stream`，不绕回环 TCP），浏览器 `fetch` + `ReadableStream` 读帧 |

**事件**：`EventSnapshot` 加第三个版本槽（F17）：`sessions: Vec<DesktopSessionView>` + `desktop_version`；`DesktopSessionView = {session_id, peer, role: "host"|"viewer", state: "connecting"|"open"|"closed", reason?, w?, h?, fps?}`。
`snapshot_events` 按 `desktop_version` 变了就推一条 `ApiEvent::Desktop(Vec<DesktopSessionView>)`（**推的是整份会话列表**，与 `Devices` / `Status` 的语义一致）；**`closed` 的会话保留一次发布**再从快照里移除，这样 `reason` 不会因为两次变化挤在一次发布之间而丢失。NDJSON 与 SSE 共用同一个 `snapshot_events`，加槽后两处自动生效。
前端 `types.ts` 加对应的 `ApiEvent` 变体；现有 `subscribe` 已按 `type` 分发，旧客户端忽略不认识的事件。

**主控端对着不支持的对端**（F19）：`HelloAck` 的等待加 **5 s** 超时 → 会话标 `closed(unsupported)`、`recv.stop(0)`；前端文案「对方设备不支持远程桌面」。
`End{no_host}` 只在「对端是带 0x04 分派的守护进程、但桌面端没开」时才会来。

### 4.5 Web 控制台的帧通道

* `web.rs` 现在只有 `/api`、`/api/events`、`/api/health` + 静态目录；新增 **`GET /api/desktop/{id}/frames`**（**axum 0.8 的路径参数语法是 `{id}`，写 `:id` 会在建路由时 panic**）：订阅该会话的帧通道，`Body::from_stream(ReceiverStream<Result<Bytes, _>>)` 转发（axum-core 0.5 的 `Body::from_stream` 不受 feature 门禁，`tokio-stream` 已在依赖里，**不需要新依赖**）。帧通道里已是编好的 `Frame` 字节，**不解析**。
* 鉴权：中间件已同时接受 `X-Meshlink-Token` 头与 `?token=`（`web.rs:126-130`）；帧拉流**优先走头**（`fetch` 能设头），查询参数只留给 SSE。
* `call_api`（`web.rs:170-177`）现在无条件转发任何 `Request` → 要**显式拒绝 `DesktopHostRegister`**（Web 端没有桌面宿主）。
* 浏览器端：`fetch(url).body.getReader()` 读长度前缀帧，喂给 WebCodecs；背压由 §4.8 的有界队列负责。
* **限 Chromium 系**（F14）；Firefox 上 `DesktopSessionOpen` 前先 `VideoDecoder.isConfigSupported` 探测，不支持就报「当前环境不支持」。
* **只监听回环**：Web 主控只在「本机浏览器」成立（与 `meshlink web url` 的现状一致，见 §12 Q5）。

### 4.6 输入采集与注入

**主控端采集**（`packages/ui`，纯 DOM 事件）：

* 鼠标：`pointermove` / `pointerdown` / `pointerup` / `wheel`，坐标按 canvas 显示区**换算到被控分辨率**（letterbox 反算）。
* 键盘：`keydown` / `keyup`，用 `event.code`（`KeyA` / `Digit1` / `ShiftLeft`，跨平台物理键位）→ 映射到协议的语义键码表（`core::desktop::keys`，纯函数表）。
* 文本：`compositionend` / `input`（IME 合成后的字符串走 Text 帧）。
* 捕获范围：canvas 聚焦时 `keydown` 拦截（`preventDefault`），失焦时全部释放（发所有按下的键 `up`）。
* **输入节流**：按 `requestAnimationFrame` 合并，≤ 64 条 / 次；指针移动去抖到每帧一条。

**被控端注入**（桌面端宿主，各平台一个文件）：

| 平台 | 实现 | 权限 |
| --- | --- | --- |
| Windows | `SendInput`（`windows` crate，已有 NDK 类似的平台门禁模式） | 普通用户即可；**UAC 安全桌面打不到** |
| Linux | X11：`XTestFakeKeyEvent`（`x11rb`）；Wayland：**uinput 虚拟设备**（`/dev/uinput`，需 udev 规则或用户在 `input` 组） | X11 无需特权；Wayland 需 udev 规则（打包时装，见 §9） |
| macOS | `CGEventPost`（`core-graphics` crate） | 需 TCC「辅助功能」授权（按 bundle 授予；未签名的包要用户手动在系统设置里勾） |

**语义键码表**：协议用一张**跨平台键码表**（约 120 项：字母、数字、F1–F12、修饰键、方向键、编辑键、标点、媒体键），
各平台实现把语义键码翻译成本平台的 vk / keysym / keycode。表在 core 里，**三平台的翻译都是纯函数 + 单测**（Windows CI 上跑 Linux / macOS 的翻译）。

### 4.7 桌面端被控宿主（desktop_host）

**管线**：

```text
Capturer（平台实现，固定 fps 节拍）→ FrameBuffer(BGRA) → ColorConvert(BGRA→NV12, 纯 Rust，可 SIMD)
    → Encoder(OpenH264, QP 模式) → [u32 len][0x03][pts][flags][bitstream] → 桥连接
```

* **Capturer** trait：`fn monitors() -> Vec<Monitor>`、`fn frame(&mut self) -> Result<Frame>`；平台实现：
  * Windows：`windows-capture` crate（DXGI Desktop Duplication，GPU 零拷贝到 CPU 一次）；
  * Linux：X11 `xcap` / `XShm`；Wayland：PipeWire + xdg-desktop-portal ScreenCast（`ashpd` crate，用户首次会弹 portal 授权——这是**系统级**授权，不是 meshlink 的授权弹窗，两者不冲突）；
  * macOS：`screencapturekit` crate（macOS 12.3+；11.x 降级到 `CGDisplayStream`）。
* **Encoder** trait：`fn encode(&mut self, nv12: &[u8], pts_us: u64, force_key: bool) -> Result<Vec<EncodedFrame>>`；本期实现 `OpenH264`；接口留 `NativeH264`（Media Foundation / VideoToolbox）位。
* **限速 / 让路**（解 F5，§5.5 有算法）：发送前看 `conn.stats().path.{rtt, cwnd, lost_packets, congestion_events}`（quinn 0.11 **没有 `send_window()`**，F5）与桥 TCP 的 `writable()`；写流用 `write_all` 但**每帧前 `yield_now`**，且帧间最小间隔 = 1 / 目标 fps（不会无脑灌）。

### 4.8 查看器页面（packages/ui）

* 路由 `/devices/:id/remote`，`AppShell` 的 `headless` 模式（无导航、无标题栏，全屏画布）+ 顶部悬浮工具栏（返回、设备名、链路状态、分辨率/fps/码率、全屏、发送 Ctrl+Alt+Del 占位、断开）。
* 入口：`DeviceDetailPage.vue` 操作按钮行加「远程桌面」按钮，`v-if="!device.is_self && device.online && bridge.capabilities?.remoteDesktop"`。
* 能力探测：`BridgeCapabilities` 加 `remoteDesktop?: 'view' | 'host' | 'both'`（桌面 = `both`、安卓 / Web = `view`）。
* 渲染：`<canvas>` + WebCodecs `VideoDecoder`（`avc: { format: "annexb" }`，`optimizeForLatency: true`）；WebCodecs 不可用 → 显示「当前环境不支持」。
* 延迟显示：`pts_us` 与本地时钟差做粗糙的「延迟」徽章（不要求精确）。
* **背压（解 F13 的无界队列，否则违反反目标「延迟累积」）**：`RemoteVideo.vue` 持有**有界队列**（上限 3 帧）：溢出时**丢非关键帧**并立即发 `KeyframeReq`；每帧渲染后 `VideoFrame.close()`；`VideoDecoder.decodeQueueSize > 4` 时同样降级。
* 文案：按 AGENTS.md「客观克制」——工具栏只有标签 / 数据 / 标准占位符，不加解释性备注。
* 新路由同步 `pageHarness.createTestRouter()`、`fakeBridge.ts`、桌面 `bridge.spec.ts` 的命令名断言。

## 5. 关键算法与常数

### 5.1 Hello 协商

主控端给 `max_w/max_h/max_fps/bitrate_kbps`（默认按窗口大小与链路路径定：直连 1920×1080@30 / 8000 kbps；中继 1280×720@30 / 3000 kbps——中继带宽是服务端资源，F5 + 中继端口稀缺）。
被控端取 `min(请求, 显示器实际)`，并把结果写进 `HelloAck`。

### 5.2 编码参数（OpenH264）

* Profile Baseline / Level 按分辨率自动选（`openh264` 的 `SetOption` 封装）；**零 B 帧**（B 帧引入重排序延迟）；
* QP 模式（不是码率模式）：初始 QP 28；`Feedback` 到了按 §5.4 调；
* 关键帧：会话开始、`KeyframeReq`、每 **2 s** 强制一次（给迟到 / 花屏恢复兜底）；
* 帧率：目标 fps 由 `Hello` 定，**实际发送 fps 可降**（§5.4）。

### 5.3 编码器依赖

| 候选 | 许可 | 决定 |
| --- | --- | --- |
| **OpenH264**（`openh264-sys2` + `openh264` crate，源码由 `cc` 编译） | BSD-2-Clause（Cisco 二进制另有专利授权；**源码自行编译**走 BSD） | **本期采纳**：跨平台统一、无 GPU 要求、1080p30 可用 |
| Media Foundation（Windows）/ VideoToolbox（macOS）/ NVENC | 平台 API | 留 `Encoder` trait 位，feature `desktop-hwenc`，**本期不做** |
`openh264` crate 维护状态一般，备选是直接绑 `openh264-sys2` 的 C API（`openh264-sys2` 由 `cc` 从源码构建，与 `ring` 的 NDK 门槛同级）。

### 5.4 带宽自适应（借 crossdesk 的 `MaintainResolution` 策略）

发送端每 500 ms 看一次 `Feedback`（没有反馈就按「链路 `rtt_ms` + `conn.stats().path` 的 `cwnd` / `lost_packets` / `congestion_events`」猜）：

| 信号 | 动作 |
| --- | --- |
| `queue_ms`（主控端解码队列延迟）> 150 ms 或 `lost_frames` 增长 | QP += 4（上限 42）；连续 3 次 → 目标 fps 减半（下限 8） |
| `queue_ms` < 40 ms 且 QP > 24 | QP −= 2（下限 24） |
| `KeyframeReq` 连续 ≥ 3 次 / 10 s | 认为主控端解码器起不来 → 回 `End{error}`（不让它无限请求） |
| `write_all` 一帧耗时 > 200 ms（拥塞） | 跳过下一帧（**不排队**，保延迟）；连续 5 次 → 目标 fps 减半 |

**分辨率不降**（`MaintainResolution`）：桌面文本缩小就看不清；宁可降 fps / 升 QP。

### 5.5 让路：不挤占 IP 隧道与升级（解 F5）

* 串流走**流**不走数据报 → 不碰 1 MiB 的数据报缓冲（IP 包的通道）。
* 发送端有**令牌桶限速**（上限 = `bitrate_kbps`，`Hello` 里约定）；QUIC 的拥塞控制是公平的，但串流限速后 IP 隧道的突发（ping、SSH）能插队。
* 帧间最小间隔 = 1 / 目标 fps；**永远只有一帧在写**（写完再取下一帧），所以串流在 QUIC 层最多占「一帧 + 一个 RTT」的窗口。
* 升级窗口（打洞期）与串流并发时：打洞探测走的是**另外的 UDP 通道 / 裸 UDP**（不在这条 QUIC 连接上），升级验证 12 KiB 走控制流——串流限速后不会把它挤超时。**实测项**（§10）。

### 5.6 心跳与超时（解 F7）

* 双向 `Heartbeat` 每 2 s；任一侧 **10 s** 没收到任何帧（媒体帧也算）→ 判会话死，关流，推 `Desktop(closed, peer_left)`。
* 链路层自己的 `IDLE_TIMEOUT = 20 s` 仍然生效；会话层 10 s 更早触发，用户体感「10 秒内看到断开」而不是「画面冻住 20 秒」。

## 6. 模块与文件清单

```text
crates/meshlink-core/src/desktop/          新模块（纯协议 + 纯算法，无平台代码）
  mod.rs          对外门面：Session 状态机、错误类型、DesktopSessionView
  frame.rs        帧类型常量、编解码、MAX_FRAME（大端、保留位校验）
  keys.rs         跨平台语义键码表 + 三平台翻译（纯函数）
  control.rs      反馈 → QP/fps 的决策（纯函数：输入 Feedback 序列，输出参数）
  negotiate.rs    Hello / HelloAck 的合并逻辑（纯函数，serde(default)）
  trust.rs        peer_trusted(peer, devices, mode)（纯函数，§12 Q1 的开关）
crates/meshlink-core/src/stream.rs          加 TAG_DESKTOP = 0x04、read_tag 白名单
crates/meshlink-core/src/tunnel.rs          accept_tunnel 加 0x04 分派（回调钩子，默认仍 warn+stop）
crates/meshlink-core/src/api/mod.rs         Request 新变体 ×7、EventSnapshot 加 sessions + desktop_version、ApiEvent::Desktop
crates/meshlink-core/src/api/web.rs         GET /api/desktop/{id}/frames（订阅帧通道）、call_api 拒绝 DesktopHostRegister
crates/meshlink-daemon/src/desktop.rs       新：宿主登记连接、host_port 监听 + host_token 校验、会话表、帧通道、ApiHandler 分支、desktop_peer_trusted
crates/meshlink-daemon/src/forward.rs       accept_peer_streams 把 0x04 交给 desktop::HostBridge
apps/desktop/src-tauri/src/desktop_host/    新：被控宿主（mod.rs + windows.rs + linux.rs + macos.rs；登记连接 + 预连桥连接）
apps/desktop/src-tauri/src/desktop_view.rs  新：主控：独立 Client + frame_port → Channel；输入 → 守护进程
apps/desktop/src-tauri/src/tray.rs           「正在被控」提示（§12 Q2）
apps/desktop/src-tauri/src/commands.rs      加 remote_* 命令
apps/desktop/src-tauri/Cargo.toml           加 tokio io-util；openh264-sys2、windows-capture / xcap / screencapturekit / ashpd（按平台门禁）
apps/android/src-tauri/src/desktop_view.rs  新：主控（Link.conn 直读，quinn 原生 read/write）
apps/android/src-tauri/src/commands.rs      加 remote_* 命令
apps/web/src/bridge.ts                      remoteDesktop*：fetch 分块流（X-Meshlink-Token 头）
packages/ui/src/pages/RemoteDesktopPage.vue  新
packages/ui/src/stores/remote.ts            新 store
packages/ui/src/bridge.ts                   加 remoteDesktop* 可选方法
packages/ui/src/api/types.ts                加 Desktop* 类型、BridgeCapabilities.remoteDesktop、ApiEvent 的 desktop 变体
packages/ui/src/components/RemoteVideo.vue  新：canvas + WebCodecs 封装 + 有界队列（§4.8 背压）
packages/ui/src/components/RemoteToolbar.vue 新：悬浮工具栏
packages/ui/src/__tests__/pageHarness.ts    createTestRouter 加路由
packages/ui/src/stores/__tests__/fakeBridge.ts  同步
docs/architecture.md / HANDOFF.md / README  更新
```

## 7. 对现有功能的影响（逐项）

| 现有功能 | 影响 | 保障 |
| --- | --- | --- |
| 端口转发 | **无** | `accept_tunnel` 的 `0x01` 分支原样；`0x04` 走新分支 |
| IP 隧道 / Mesh | **无** | 串流不走数据报；限速 + 单帧在写 |
| 升级控制流 | **无** | 开流在 `wait_link` 之后（F4）；不碰 `link/` |
| 测速 | **无** | `0x03` 分支原样 |
| 本地 API JSON 形状 | **只加不改** | 新 `Request` 变体、`EventSnapshot` 新版本槽 + `ApiEvent::Desktop`；旧客户端忽略不认识的事件（前端 `subscribe` 已按 `type` 分发） |
| Web 控制台 | 加一个端点 | 旧路由原样；新端点走同一鉴权中间件；`call_api` 显式拒绝 `DesktopHostRegister` |
| 桌面端权限模型 | **无** | 抓屏 / 注入在桌面端进程（普通用户），守护进程零抓屏代码 |
| 桌面端命令面 | **无** | 远程桌面自持独立 `Client`，不复用 `AppState.client`（F10） |
| 旧版本互通 | 旧被控端收到 0x04 优雅丢流；旧主控端不会发 0x04；新主控端对旧被控端 5 s 超时报「不支持」 | F2 / F19 |
| `cargo clippy -D warnings` / `fmt` / 三平台 CI | 新代码零告警 | 新模块全平台编译（平台代码门禁 + 纯函数） |

## 8. 安全

* **信任模型**：同账号设备即可控（用户决定）；被控端校验对端在账号设备表里，不在 → 拒绝（fail-closed）。
* **桥鉴权**：桌面端 ↔ 守护进程的桥分两段——**登记连接**走现有 api-token（与 NDJSON 同边界）；**宿主监听端口**（`host_port`，回环随机端口）只认 `DesktopHostRegister` 返回的一次性 `host_token`（32 字节随机，连上后首行 `{"token":…}`，常量时间比较，对不上立即断）—— 因为宿主收到的是**主控端的键盘输入**，不能"谁先连上谁就是宿主"。
* **帧通道鉴权**：`frame_token` 一次性随机（32 字节），随 `DesktopSessionOpen` 返回，帧桥端口只认它、**只读**。
* **监听面**：不新增任何**对外**端口；新增的只有回环随机端口（`host_port` / `frame_port`），均一次性令牌。
* **Web 帧端点**：与 SSE 同口径（`?token=`），只监听回环；不新增公网面。
* **注入的范围**：被控端只注入来自**已建立会话**的输入帧；会话关闭即停止；没有「监听端口等输入」这种面。
* **不提权**：桌面端抓屏 / 注入全在普通用户权限；需要特权的平台（Wayland uinput）由**打包时的 udev 规则**解决，不是运行时提权。
* **依赖许可**：OpenH264 BSD-2；`windows-capture` MIT；`xcap` Apache-2.0；`screencapturekit` MIT；全部与仓库 MIT 兼容。

## 9. 打包与平台注意事项

| 平台 | 抓屏 | 注入 | 打包要做的 |
| --- | --- | --- | --- |
| Windows | DXGI Duplication（`windows-capture`） | `SendInput` | 无；NSIS 包带 `openh264` 静态链接进桌面端 |
| Linux X11 | `XShm`（`xcap`） | `XTest` | 无 |
| Linux Wayland | PipeWire + portal（`ashpd`） | uinput | **装 udev 规则** `/lib/udev/rules.d/70-meshlink-uinput.rules`（`uaccess`，让登录用户可读写 `/dev/uinput`）；portal 首次弹系统授权 |
| macOS | ScreenCaptureKit | `CGEventPost` | Info.plist 加 `NSScreenCaptureUsageDescription`；未签名包需用户手動在「系统设置 → 隐私」里勾 MeshLink（**已知缺口，写进 HANDOFF**） |
| Android | — | — | 不做被控；主控端无新权限 |

## 10. 风险与未决项

| # | 风险 | 影响 | 对策 |
| --- | --- | --- | --- |
| R1 | Chromium 硬解会攒帧到下一个关键帧（`VideoDecoder` 延迟输出） | 首帧 / 关键帧后延迟 1–2 帧 | `optimizeForLatency: true` + 零 B 帧 + 2 s 关键帧周期；实测不达标再降到「仅软解」 |
| R2 | OpenH264 软编 1080p30 在低端机 CPU 高 | 被控端卡 | 中继默认 720p；`Feedback` 降 fps；硬编 feature 留位 |
| R3 | macOS 未签名 → TCC 授权体验差 | 首次被控要手动勾 | 文档写清；签名是仓库既知缺口 |
| R4 | Wayland portal 首次弹系统授权 | 用户以为是要「授权给对端」 | 文案区分：这是系统级屏幕共享授权，一次勾选长期有效 |
| R5 | 升级窗口内串流 + 打洞并发 | 切换瞬间可能卡 1–2 帧 | 串流心跳 10 s 容忍；实测项 |
| R6 | 中继路径带宽有限 | 720p 也可能卡 | 限速 + 降 fps；中继 QoS 是服务端另一期的事 |
| R7 | 多主控同时连 | — | 本期会话数上限见 §12 Q3；超出回 `busy` |
| R8 | 桌面端没开 → 不能被控 | 用户困惑 | UI 明示；README / HANDOFF 写进「还没做」 |
| R9 | 对端是安卓 / 旧版守护进程时不回任何东西 | 主控端挂住 | `HelloAck` 等 5 s 超时 → `unsupported`（F19） |
| R10 | Tauri `Channel` 每帧一次 eval + IPC fetch（> 1 KiB） | 高帧率抖动 | 实测 1080p30；不达标则 Rust 侧合帧（多帧一包）或降 fps |
| R11 | 被控端用户不知情（同账号静默可控） | 隐私 | 见 §12 Q2 |

**实施时自定的默认值**（不阻塞设计，用户可推翻）：OpenH264 直接绑 `openh264-sys2`（`cc` 源码包，与 `ring` 门槛同级，少一层维护不活跃的壳）；输入批处理按 `requestAnimationFrame` 合并、≤ 64 条 / 次；安卓手势：单击 = 左键、长按后拖动 = 左键拖、双指 = 滚轮、双击 = 双击；Web 分块流背压由 §4.8 的有界队列负责。

## 11. 验证

* **单测**：帧编解码往返 / 截断 / 超长 / 保留位非零 / `ver != 1`；键码表三平台翻译；反馈 → 参数决策（纯函数，三平台 CI 都跑）；Hello 合并；`accept_tunnel` 对 `0x04` 的分派（mock 回调，含无宿主 / 忙 / 不信任三条拒绝路径）；`snapshot_events` 新版本槽（含 `closed` 保留一次发布）；`trust::peer_trusted` 两种模式；桥 `host_token` 校验（错令牌立即断）；`HelloAck` 5 s 超时。
* **集成**：两个 `Manager` 回环（`mesh_loopback.rs` 已有基建）上跑一次完整会话：Hello → HelloAck → N 帧 → End；对端无 accept 循环时主控端 5 s 内报 `unsupported`。
* **前端**：`RemoteDesktopPage` 装卸、能力探测（`remoteDesktop` 缺省不渲染入口）、输入事件 → bridge 调用、WebCodecs 不可用的降级文案。
* **真机**（发版前）：Windows ↔ Windows 直连 / 中继各一场；Android → Windows；Web（Chrome）→ Windows；Linux X11 被控；macOS 被控（TCC）。
* **质量门**：`cargo fmt` / `clippy -D warnings` / `test`（根 workspace + 桌面端 / 安卓端独立工程）；`vue-tsc` / `vitest`（`packages/ui`、`apps/desktop`、`apps/web`）。

## 12. 待决问题（只有用户能定）

| # | 问题 | 为什么会改变要构建的东西 | 设计暂定 |
| --- | --- | --- | --- |
| Q1 | **共享网络里其他账号的设备算不算可信？** `account_devices` 在共享网络里是**全网设备**，`AccountDeviceView` 没有「属于哪个账号」的字段 | 决定安全模型：(a) 仅本账号（服务端要给设备表补 `account_id`、客户端按它过滤）／(b) 同网络即可控（产品决定）／(c) 同网络可但首次连接要确认（与「不做授权弹窗」相冲） | 「在设备表里即可」+ 可开关的纯函数 `trust::peer_trusted`，服务端补字段后不改协议 |
| Q2 | **被控端要不要「正在被控」的可见提示 / 一键断开 / 托盘总开关？** | 不改协议，但要加：托盘变色 + 悬浮条、`Desktop` 事件的宿主侧消费、总开关 / 临时暂停 | 只做提示（托盘 + 悬浮条），不做总开关 |
| Q3 | **单会话还是多会话？** `DesktopStatus.sessions` 是复数 | 决定桥连接供给、编码器实例数、`busy` 的语义 | 单会话（`sessions` 最多 1 条）；`busy` 只在同一对端重复开时返回 |
| Q4 | **多显示器要不要会话中切换？** 帧类型表里没有 `SelectMonitor` | 要加 `0x09 SelectMonitor` + 被控端重建编码器 + 工具栏下拉 | 本期开会话前选一次（`Hello.monitor` 定死），工具栏下拉置灰 |
| Q5 | **Web 控制台只在本机浏览器可用，可接受吗？** 守护进程的 Web 端口只监听回环、一枚 api-token | 远程 / 手机浏览器要看串流得先定 TLS + 令牌轮换 + 监听地址，是另一块工作 | 仅本机浏览器（与 `meshlink web url` 现状一致） |
