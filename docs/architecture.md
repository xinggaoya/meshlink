# meshlink 架构

> 描述**已落地**的实现。命令与参数都能在代码里对上；文件路径是入口。

## 一句话

**每台设备一个虚拟 IP，设备两两一条 QUIC 链路；连接永远先经中继建起来（立刻可用），
后台打洞打通后在**不重建连接**的前提下把路径换成直连。**

## 分层

```text
┌──────────────────────────────────────────────────────────────┐
│ 应用层   桌面端 / CLI / 安卓端   ← 只是守护进程的本地 API 客户端  │
│           IP 隧道（mesh/）      ← 原始 IP 包 over QUIC 数据报   │
├──────────────────────────────────────────────────────────────┤
│ 链路层   link/                                                │
│           manager   多链路：一个交换板 + 一个 QUIC 端点          │
│             ├─ board    多通道交换板：换路 + 精确地址改写        │
│             ├─ upgrade  单条链路的后台升级（打洞→切换→验证）    │
│             ├─ punch/   打洞：negotiate / schedule / targets /  │
│             │           ports / budget（协商 / 调度 / 目标 / 端口 / 共享预算）│
│             ├─ probe    探测报文（HMAC + 防重放）              │
│             ├─ control  升级控制流（协商 / 切换 / 验证）        │
│             ├─ nat      NAT 分析（锥形 / 对称、端口模式、端口预测）│
│             └─ sampler  NAT 画像采样（锥形 / 对称，域名 + 连发） │
├──────────────────────────────────────────────────────────────┤
│ 传输层   quinn（QUIC，ALPN `meshlink/3`）+ 房间密钥认证         │
├──────────────────────────────────────────────────────────────┤
│ 网络层   UDP：主通道（0 号）+ 池式打洞开的备用通道              │
└──────────────────────────────────────────────────────────────┘
```

链路层**不知道业务**：它只负责「让两个节点之间有一条尽可能直的连接」。
IP 隧道跑在这条连接上，不感知路径是怎么打通的。

## 组件

| 组件 | 位置 | 职责 |
|---|---|---|
| `meshlink-core` | `crates/meshlink-core/` | 库：协议、链路层、IP 隧道、TUN、路由、本地 API |
| `meshlink-server` | `crates/meshlink-server/` | 会合 + 节点目录 + 虚拟 IP 分配 + 中继端口组 |
| `meshlinkd` | `crates/meshlink-daemon/` | 特权守护进程：虚拟网卡 + 链路 + 本地 API |
| `meshlink` | `crates/meshlink-cli/` | 命令行客户端（守护进程的 API 客户端） |
| 桌面端 | `apps/desktop/` | Tauri v2 + Vue 3（独立 Cargo 工程） |
| 安卓端 | `apps/android/` | Tauri v2 + VpnService 插件（独立 Cargo 工程） |
| 界面层 | `packages/ui/` | `@meshlink/ui`：桌面端与安卓端共用 |
| 构建仓库 | `xinggaoya/meshlink-build` | **只有 workflow、没有源码**：质量门与多平台产物构建 |

---

## 一、数据流

### 1. 会合 → 中继 → 后台打洞换直连

```text
t0  两端各自向会合服务器注册（/R3），带上节点 ID、别名、候选地址
    └─ 服务端回 /Y：本方公网映射、**本方虚拟 IP**、服务器的其它会合端口
    └─ 服务端每秒推 /P：房间里其它活跃成员的 id / 虚拟 IP / 公网映射 / 候选 / **中继端口**

t1  按节点 ID 大小定角色：ID 小的主动连，大的等着被连（两边各算各的，不用协商）

t2  拨号端连**中继端口**（每对节点一个，服务端在 /P 里下发）
    └─ QUIC 握手 → 房间密钥认证（通道绑定）→ 链路建立
    └─ 此刻**已经能用了**，路径是「中继」

t3  后台升级（每条链路一个任务）：
    ├─ NAT 画像：向会合服务器的多个端口各注册一次，比对回来的映射端口
    │    一样 → 稳定映射（锥形）→ 普通打洞
    │    不一样 → 依赖映射（对称）→ 池式打洞
    │    样本**按分配先后**记（nat::Observed.seq）：端口预测要靠它推步长方向
    │    端口模式分「线性 / 乱跳」（写进日志）；端口预测自己按更严的规则采信步长
    │    （≥3 个样本、相邻差一致、|步长| ≤ 64），采信不了就在最新观测端口的邻位试
    ├─ 控制流协商（Hello → Prepare → Ready → Start）
    │    等对端一直等到「最晚开始时刻」（对端起得晚也能成）
    │    池一侧先在本机**共享预算**里排队，拿到名额才开通道（每台设备最多 2 轮同时进行）
    ├─ 探测：普通打洞（互探公网地址）/ 池式打洞（对称端开 128 条通道，
    │        另一端一轮喷 1024 个端口去撞）
    ├─ 命中 → 登记地址改写 → 通知对端 → 两端都就绪后**切换**
    └─ 验证：发一块 12 KiB 的数据，等对端回执；确认了就停在直连上

t4  打洞失败 / 超时 → 保持中继，链路照样通
```

对应代码：`crates/meshlink-core/src/link/manager.rs`（编排）、
`link/upgrade.rs`（升级任务）、`link/punch/`（打洞：协商 / 调度 / 目标 / 端口 / 共享预算）、
`link/nat.rs`（NAT 分析与端口预测）、`link/sampler.rs`（NAT 画像采样）、
`crates/meshlink-server/src/rendezvous.rs`（服务端目录）。

### 2. 为什么换路不用重建连接

QUIC 只允许**服务端**跟随对端换地址；quinn 的**拨号端**收到「来源地址不是当前对端」的包会直接丢弃。
所以两端都得自己做地址翻译：**QUIC 眼里始终在跟中继地址说话，实际收发的是直连地址的包**。

```text
              QUIC 视角                  实际
  发 ───────▶  alias(中继地址)  ──改写──▶  直连地址（从备用通道发）
  收 ◀───────  alias(中继地址)  ◀─改写──   直连地址（改写成从中继来的）
```

- **两端都做，不分拨号端 / 接听端**：出站把「发往中继地址」的包改道到直连
  （`Switchboard::set_route`），入站把直连包改写成「从中继来」（**切换之前**就登记好）。
- 不能指望接听端的 QUIC 自己迁移：它的迁移要靠拨号端回应路径验证，而拨号端不迁移、不回应。
- 只给一端改道的后果很隐蔽：界面显示直连，但对端回程还绕中继，延迟一点没降
  （回环用例 `after_upgrade_nothing_flows_through_the_relay` 专门盯这个）。

所以整个切换过程里，TCP/QUIC 的会话状态、拥塞控制、密钥全都保留，用户无感。

**坑**（换路刚完成时）：quinn 记住的本地源地址是握手时的那个（经中继建立时往往是 `127.0.0.1`），
换路后继续用它发包会被路由表拒绝（Windows 报 `10051 NetworkUnreachable`）。
解法是丢掉 quinn 指定的源地址，让 socket 按目的地址自己挑源地址（`link/board.rs` 里 `src_ip: None`）。

### 3. 交换板：通道必须归属到链路

交换板（`link/board.rs`）把「一个 UDP socket」变成「多条 UDP 通道」：
0 号是主通道（会合、打洞、QUIC 都从它开始），其余是池式打洞时开的备用通道。

**一个交换板收所有链路的包**，所以「这个包属于哪条链路」必须判准。规则是**按链路归属**：
一条链路的通道集合只有它自己知道（打洞命中时登记），探测包还要用**这条链路的密钥**验签过。

多 peer 时如果按「整板一律改写」「整板一律武装」这种粗粒度规则来写，会出两类具体故障：

1. **改写错对象**：链路 A 切直连时把链路 B 的包也一起改掉 ——
   B 的包被冒充成 A 的中继地址发出去，另一条连接直接被打坏（表现是「A 通了，B 莫名其妙断」）。
2. **通道被误关**：链路 A 回退到中继时把整板的备用通道都关了 ——
   链路 B 正在用的那条通道被关掉，B 的包全丢（表现是「B 的路径明明是直连却不通」）。

现在用的规则：

* **精确改写**：键是 `(通道号, 实际来源地址)`，两个维度都对上才改写。
  来源地址必须是「打洞探测命中的那个地址」——直连之后来源是对称 NAT 给备用通道分配的端口，
  从来不在候选集合里，拿候选集合去匹配一定对不上。
* **窄兜底**：精确改写对不上时（对端实际发包的地址 ≠ 命中地址），按
  `(本链路的别名, 对端 IP 白名单, 本链路的通道集合)` 找。
  **有歧义就放弃**（同一个 IP 被两条链路共用时谁也不改）——
  宁可让这条链路卡住，也不能把包改给错的对象。
* **武装 / 解除武装 / 关闭通道**都只作用于本链路的通道集合；0 号主通道永远不解除武装、不关闭
  （中继路径就靠它）。
* **链路没了就收尾**：摘掉一条链路时，把它的改道、入站改写、兜底规则、备用通道一并撤掉
  （`Switchboard::release`）。中继端口会被会合服务器收回、再分给别的边，残留的改道会把
  新链路发往同一个中继地址的包劫走（回环用例 `relay_port_recycled_by_a_dropped_direct_link_still_works`）。

直连的两端还可能落在**不同**的通道上（池式打洞里锚点从「它撞上的那条通道」切、
池从「它自己撞上的那条通道」切），所以切换时要把**两条链路的通道都武装上**。

### 4. 虚拟 IP 与中继端口：服务端分配

**虚拟 IP**（`crates/meshlink-server/src/vip.rs`）：

* 按 `(房间, 节点 ID)` 分配 —— 同一个节点 ID 永远拿同一个 IP，重启不变。
* 默认网段 `100.66.0.0/16`（`--cidr` 可改）；新节点取房间里**最小的空闲地址**，
  网络地址与广播地址不发。
* 落盘在 `--data-dir/vip.json`：先写临时文件再改名，中途崩了不会留半个 JSON。
  文件坏了就改名成 `vip.json.corrupt` **留证据**并从空表继续（服务端起不来，整张网就废了）。
* 分配是**按房间**的：不同房间是两张独立的虚拟网，地址可以重叠。

**中继端口组**（`crates/meshlink-server/src/coloring.rs` + `rendezvous.rs`）：

* 中继是「一组端口」。房间里的节点两两成一条链路，**每条链路一个端口**。
* 用**圆桌法（factorization coloring）给边着色**：n 个点时，每个点 incident 的边颜色两两不同 ——
  这正好对应「同一个节点的不同链路必须用不同端口」。
* 为什么必须不同：中继转发的包源地址就是中继自己的地址，两个 peer 共用一个端口，
  QUIC 眼里的「对端地址」就撞了，交换板分不清哪个包是谁的。
* 端口是稀缺资源（默认 8 个：7001 + 7011–7017，够 8 台设备满 mesh），
  端口不够时退让（同一节点的其它链路用过的端口不能重复）。
* 分配是**粘性**的：对**还在线的边**，成员加入 / 离开不会改动已经分配好的端口
  （那条链路已经用这个端口在发 `/L` 了，换端口等于断链重来）。
  成员掉线超过 30 秒（活跃窗口）后，它占的端口**可能被回收**给别的边，
  重新加入时可能拿到别的端口 —— 详见 HANDOFF §3「已知偏差」第 1 条。

客户端**只用中继的 IP**，端口一律用 `/P` 下发的那个（`ManagerConfig.relay` 的注释也这么写）。

### 5. IP 隧道

`crates/meshlink-core/src/mesh/ip.rs` + `mesh/mod.rs`：

```text
  虚拟网卡 ──recv()──▶ 查路由（目的虚拟 IP → 对端）──▶ send_datagram()
  虚拟网卡 ◀──send()──  入站校验（防欺骗）          ◀──read_datagram()
```

* **用数据报，不用流**：IP 包是「要么完整到达、要么丢掉」的东西（TCP 会重传，IP 不会），
  数据报正好是这个语义；而且数据报不会在连接上排队，延迟低得多。
* **封装**：首字节是类型标记 `0x02`（`stream::TAG_IP`），后面就是原始 IP 包。
* **入站校验**（`check_inbound`）三条都要过：
  1. 必须是 IPv4（首字节高 4 位是 4）；
  2. 总长度字段必须等于实际包长（截断 / 多余的包丢掉）；
  3. **源地址必须等于这条链路对端的虚拟 IP** —— 这一条是防欺骗的关键，
     不然任何人都能伪造源地址，让别人的包看起来像是从这个虚拟 IP 发出来的。
  校验和**不查**（内核的 TUN 已经把包原样交出来了，真要查得按「可能开着硬件校验和」处理，
  很容易误杀）；源地址那一条比校验和更能防 spoof。
* **MTU 推导**（`ip::mtu_for`）：

  ```text
  MTU = min(各条链路 conn.max_datagram_size()) − 1（类型标记）− 20（余量）
  ```

  * 为什么不能写死：quinn 的数据报负载上限是 **1162** 字节，但那是**最坏情况**；
    实际链路的 `max_datagram_size()` 会随路径 MTU 变化（中继 → 直连切换后也会变），
    写死一个数要么发不出去（`TooLarge`），要么白白浪费带宽。
  * 取各条链路的**最小值**：包要能被**所有**对端收下。
  * 没有链路时是 0 —— 这时候还没有能用的路径，别拿它配网卡；建网卡要用保底值
    `1162 − 1 − 20 = 1141`。
  * 超过 MTU 的 IP 包**直接丢**（`dropped_oversize` 计数），**还没做分片**。

### 6. 路由（`crates/meshlink-core/src/router/`）

* **只加一条**虚拟网段路由（`100.66.0.0/16` → 本机虚拟网卡），**绝不碰默认路由** ——
  改默认路由等于接管用户整机的出口，那是事故，不是功能。
* 给会合服务器、中继、每个对端的公网地址加 **`/32` 主机路由**，指向**物理网关**
  （`physical_gateway()` 会忽略名字含 `tun` / `tap` / `wintun` / `utun` / `meshlink` 的网卡）。
  原因：代理型 TUN（Clash / sing-box 之类）会抢默认路由，打洞探测包全从它出去，
  对端一个都收不到，打洞永远不成功。
* 主机路由每 10 秒重算一次；网关变了就全部重来。
* `route_owner(addr)` 用来查「某个地址的选中路由落在哪块网卡上」——
  网段被别的 VPN 占了的话，虚拟 IP 就不通。

---

## 二、特权模型

```text
客户端（不提权）                          meshlinkd（特权）
  桌面端 ──┐
  CLI ─────┼── NDJSON（127.0.0.1:47832）+ 令牌 ──▶  虚拟网卡 / 链路 / 路由
  Web 控制台 ┘── HTTP（127.0.0.1:47831）+ 同一枚令牌 ─▶  防火墙放行 / IP 泵
                                                    服务管理（SCM / systemd / launchd）
```

* **WebView 跑在管理员下是反目标**：界面层（含 Web 控制台）永远不提权。
* **特权全在守护进程里**：建虚拟网卡（Windows 上要管理员）、加路由、放防火墙、
  打洞开 socket、**装服务**，全在 `meshlinkd` 里。
* **界面永远不提权**：桌面端只做三件事——用令牌连 `127.0.0.1:47832`、
  把命令转发给守护进程、把守护进程推的事件转成 Tauri 事件。
  **Web 控制台**同理：它就是守护进程里的一个 HTTP 视图（`127.0.0.1:47831`），
  浏览器只是个客户端（见[四、本地 API 协议](#四本地-api-协议)）。
* **开机自启：三平台各一套等价的服务机制**（2026-11-27 统一）：

  | 平台 | 机制 | 谁造 | 怎么叫醒 |
  |---|---|---|---|
  | Windows | SCM 服务（LocalSystem） | 安装包（管理员） | `sc start meshlinkd`（不需要管理员） |
  | Linux | systemd 单元（`CAP_NET_ADMIN`） | `packaging/linux/install.sh` 或 `meshlinkd service install`（root） | `systemctl start meshlinkd`（要 root / polkit） |
  | macOS | LaunchDaemon（root） | `packaging/macos/install.sh` 或 `meshlinkd service install`（root） | `launchctl kickstart -k`（要 root） |

  **旧的 Windows「最高权限计划任务」已经不用了**（`schtasks` 的 `/TR` 会把带空格的路径拆开 →
  任务建得出来、永远启动失败）；服务由 SCM 托管，状态可查、错误可见。
  三平台的装 / 启 / 停 / 查都统一到 `meshlinkd service install|uninstall|start|stop|restart|status`，
  CLI 用 `meshlink service …` 转给守护进程执行（特权在守护进程那边）。
* **桌面端叫醒服务需要特权（Linux / macOS）**：systemd 的 system 单元与 launchd 的 system 域
  都只对 root 开放（Windows 那边服务 DACL 里给交互式用户开了 `SERVICE_START`）。
  所以 Linux / macOS 上「桌面端自动拉起守护进程」这条路径给的是**一句人话**
  （提示用 `sudo systemctl start …`），而不是静默失败。
* **令牌**：守护进程把令牌写到**两个**目录（提权目录 + 当前用户的非提权目录），
  Windows 上再给提权目录那份加 `icacls` 只读授权。
  客户端按 `find_api_token` 的顺序找（先提权目录，再未提权目录）。

## 三、IPv6 直连

两台设备都有公网 IPv6 时，链路的「直连那一段」可以走 IPv6。

**独立通道**：0 号主通道保持**纯 IPv4**，IPv6 走另一条**常驻**的通道
（`Switchboard::enable_ipv6`，只收 IPv6、不可关闭、不占备用通道的名额）。
主通道不能绑 `[::]` —— quinn 会把 IPv4 全部映射成 `::ffff:`，所有地址精确比较都会失配。

**地址翻译两端都做**（和 IPv4 直连同一套机制）：出站改道把「发往中继地址」的包改到
对端的 IPv6 地址，入站把 IPv6 直连来的包改写成「从中继来」。IPv6 的窄兜底按 **/64 前缀**
认（运营商的临时地址会换，前缀不变）。

**IPv6 探测与 IPv4 打洞并行**，谁先命中用谁，但**IPv6 优先**：

```text
   采样(≤4s) → 协商(Hello/Prepare/Ready/Start) → 同时：
                                                    ├─ IPv6 互探（IPv6 通道，每 250ms 一轮）
                                                    └─ IPv4 打洞
   命中 → 登记入站改写 → 通知对端 → 两端就绪 → 切换 → 验证 → 确认
```

* **只有收到回应才算命中**（只收到对方的探测不算）：IPv6 的单边可达很常见，
  带着这种「命中」走下去会切到一条死路径。
* **IPv6 命中覆盖 IPv4 命中**：IPv4 打洞更快，不让路的话 IPv6 永远赢不了。
  IPv4 命中后先留 1 秒优先窗口；IPv6 作废时，之前记下的 IPv4 命中会恢复。

**桌面端要给对端的 IPv6 地址加 `/128` 主机路由**：代理型 TUN 会抢 IPv6 的默认路由，
不钉的话探测包全从它出去。没有 IPv6 默认路由就不钉（走系统默认路由）。

**虚拟网络不变**：overlay 仍是 `100.66.0.0/16`（IPv4），IPv6 只用在底层传输。

## 四、串流远程桌面

串流远程桌面**复用现有的 P2P 链路**——不引入第二套连接（不开 WebRTC / ICE / TURN）。
流量走那条 QUIC 连接上的一条新流类型（`0x04`，`stream::TAG_DESKTOP`），
中继↔直连换路对会话**透明**（连接不重建，正在进行的会话不中断）。

### 分层

```text
  被控端（桌面端进程，用户会话里）                主控端（桌面端 / 安卓 / Web）
  ┌────────────────────────────┐               ┌──────────────────────────┐
  │ Capturer（DXGI / XShm /    │               │ WebCodecs VideoDecoder    │
  │   ScreenCaptureKit）       │               │   → canvas                │
  │   → BGRA → I420            │               │                          │
  │   → OpenH264 → H.264       │               │                          │
  │   → 注入（SendInput /      │               │                          │
  │     XTest / CGEventPost）   │               │                          │
  └────────────┬───────────────┘               └────────────┬─────────────┘
               │ 回环 TCP 桥                                    │
               ▼                                               ▲
        守护进程（持有 QUIC 连接）─── 0x04 流 ────────────────┘
```

### 三个关键设计

**1. 守护进程不抓屏。** 抓屏与注入**必须在用户会话里的进程**做：
Windows 的守护进程跑成 Session 0 的 `LocalSystem` 服务（那儿抓屏是黑屏、
`SendInput` 注入不到交互桌面），Linux 的 systemd 单元进不了图形会话，
macOS 的 LaunchDaemon 是 root 且 TCC 权限按用户会话授予。
所以抓屏/编码/注入都在**桌面端进程**（普通用户权限），守护进程只持有 QUIC 连接。

**2. 一座本地回环桥。** 桌面端向守护进程登记（`desktop_host_register`），
拿到一个回环端口与一次性令牌，然后**预连**几条桥连接排队等着；
守护进程收到 `0x04` 流时，从队列里取一条与 QUIC 流做字节搬运。
**桥是透明的**——守护进程不解析帧，只有「没有宿主 / 忙 / 不信任」这三种拒绝
由它直接编码 `End{reason}`。

**3. 帧协议只有一份实现。** `core::desktop::frame` 是纯函数（两端各一份、逐字节一致）：
长度前缀 + 帧类型 + 负载。`Hello`/`HelloAck`/`End` 用 JSON（低频、好排查），
`Video`/`Input`/`Feedback` 用二进制（高频、定长）。**所有多字节整数大端**。

### 帧类型

| 标记 | 方向 | 含义 |
|---|---|---|
| `0x01` Hello | 主→被 | 能力与期望（JSON） |
| `0x02` HelloAck | 被→主 | 实际参数与显示器列表（JSON） |
| `0x03` Video | 被→主 | 一帧视频（`[u64 pts][u8 flags][H.264 Annex-B]`） |
| `0x04` KeyframeReq | 主→被 | 要一个关键帧 |
| `0x05` Input | 主→被 | 一个键鼠事件 |
| `0x06` Feedback | 主→被 | 接收情况（驱动发送端调码率） |
| `0x07` End | 双向 | 结束会话（JSON，带原因） |
| `0x08` Heartbeat | 双向 | 心跳（含输入状态：被系统拦住了没） |

**二期新增的帧类型**（**只在双方都声明了对应能力位之后才出现在流上**——
一期对端收到未知类型会直接拆流，不是回 `End`）：

| 标记 | 方向 | 含义 | 能力位 |
|---|---|---|---|
| `0x09` SecureState | 被→主 | 安全桌面状态：正常 / 锁屏画面 / 登录界面 / UAC | `SECURE_DESKTOP` |
| `0x0E` PrivacyState | 被→主 | 隐私屏开关（0=关 / 1=开） | `PRIVACY_SCREEN` |
| `0x0A` SetDisplay | 主→被 | 改分辨率 / 帧率 / 码率 | `SET_DISPLAY` |
| `0x0B` SetDisplayAck | 被→主 | 改完之后的**实际生效值** | `SET_DISPLAY` |
| `0x0C` DisplayModeList | 被→主 | 被控端显示器支持的显示模式 | `DISPLAY_MODE` |
| `0x0D` SetDisplayMode | 主→被 | 切显示模式 / 恢复原状 | `DISPLAY_MODE` |

### 安全桌面通路（锁屏后远程输密码）

Windows 的锁屏画面在 `Default` 桌面，**登录界面的密码框和 UAC 同意框在 `Winlogon` 安全桌面**。
普通用户权限的进程看不到那个桌面，`SendInput` 也注不进去。

所以二期加了一条**特权通路**：

```text
  守护进程（Session 0，LocalSystem）
      │  ① 用 SYSTEM token 起一个 helper（改 SessionId → 落在 Session 1）
      │     STARTUPINFO.lpDesktop = "winsta0\Winlogon"
      ▼
  helper（Session 1，Winlogon 桌面）
      │  ② 命名管道 \.\pipe\meshlink-secure-desktop-<session>-<hex32>
      │     （ACL 只给 SYSTEM 与管理员；challenge 回显验身份）
      ▼
  桌面端（用户会话，普通权限）
      │  ③ 帧来源切换 + 输入路由分流
      ▼
  锁屏画面 / 密码注入（helper 做）
```

**三个不变量**：

1. **守护进程在 Session 0 看不到用户的输入桌面** —— 探测（哪个桌面、锁没锁）
   必须在 Session 1 内的 helper 里做。
2. **守护进程不解帧** —— 二期保持字节透明不变式；**桌面端是唯一的分流点**：
   `LogonUi` / `Consent` 状态下输入**全发给 helper**，不再本地重复注入。
3. **helper 放在 Job Object 里**（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）——
   **守护进程**退出（崩溃 / 被杀 / 服务被停）时 helper 跟着走，不留孤儿进程。
   （不是桌面端 —— helper 是守护进程的子进程，桌面端管不到它。）

4. **能力位必须两端都声明** —— 一期的 `FrameType::from_u8` 对未知类型是
   `Err`（fail-closed），老对端收到新帧类型会**直接拆掉会话**（不是回 `End`）。
   所以 `Hello.caps`（主控端的能力）与 `HelloAck.caps`（被控端的能力）
   **各填各的**，缺一个位就少一类帧 —— 谁都不能凭空发。

### 编码器的安全上限（不让「进入即黑屏」复发）

被控端协商时**按实际编码器的能力上限夹尺寸与帧率**，不是按「理论上能编多大」：

| 编码器 | 安全上限 | 理由 |
|---|---|---|
| 软编 OpenH264 | 1080p30 | 4K 软编约 150 ms/帧，实际只有十几帧 |
| 硬编 Media Foundation | 4K（4K 档帧率封顶 30） | 4K 一帧「抓屏 + 转换」要 75~100 ms，60fps 跑不到 |

上限**不分厂商**：以前 Intel 核显收到 1080p，是因为真机上「切到 4K 就崩」——
后来查明是**换编码器后旧尺寸的帧被送进了新 MFT**（见下面「换编码器时旧帧不能进新编码器」），与 4K 无关。
帧率按画面大小再限一次（`negotiate::fps_limit`：超过 1440p 封顶 30）。
`SetDisplayAck` 把**实际生效值**回给主控端，工具栏显示的就是它。

色彩转换 / 缩放在 CPU 上**按行分块多线程**做（最多 8 线程），一份代码按色度排布直接写出 I420（软编）或
NV12（硬编），不经过中间格式。**目前只有编码在 GPU 上**；抓屏读回（4K 约 45 ms）与转换仍占 CPU，
全程零拷贝（DXGI 纹理 → VideoProcessor → 带 D3D11 设备的硬编）还没做。

**缩小画面用面积平均**（box filter），不是最近邻：4K 缩到 1680 宽时最近邻是「约 2.3 个像素里挑 1 个、
其余全丢」，文字笔画被随机扔掉，看着又糊又有锯齿。

建编码器**放阻塞线程 + 3 秒超时**：MFT 初始化卡住时不能把 `HelloAck` 拖住；
超时或失败就回落软编，并按软编上限**重新协商一次**。

**静止画面也要出帧**：DXGI 只在有新画面时给帧，而「会话开始 / 换编码器 / 要关键帧」
这三个时刻屏幕往往恰好没动。现在这三种情况都会**重发缓存帧**，
静止时每 1 秒补一帧、每 2 秒强一个 IDR —— 迟到的订阅者与重建的解码器都能立刻拿到画面。

### 让路（不挤占 IP 隧道）

串流走**流**不走数据报（不碰连接级共享的 1 MiB 数据报缓冲）。
发送端有令牌桶限速、**永远只有一帧在写**；接收端的解码队列**有界**，
满了就丢非关键帧并立刻要关键帧——**延迟不累积**比「一帧不丢」重要。

### 帧怎么到界面

守护进程的 `FrameHub` 是帧的**唯一分发点**（桌面端经回环 TCP 的帧端口、Web 控制台经 HTTP 分块流）。
两条出口**都送帧协议**（`[u32 len][u8 type][payload]`），客户端自己解 ——
不再有「这一端送裸负载、那一端送帧」的分叉（真机踩过：裸负载按 TCP 分片读，一帧拆两半就全乱）。

* **帧端口是进程级单例**（`127.0.0.1:0`，只认 `frame_token`）：握手两行（令牌、会话 ID）之后
  只读不写，**不回写握手行**。
* **GOP 缓存**：`FrameHub` 留着最近一个关键帧及其后的 P 帧。主控端是**握手之后**才连帧端口的，
  宿主发得快一点，前几帧（含唯一的关键帧）就会在订阅之前丢掉 —— 订阅时先补发缓存；
  `End` 之后缓存保留到最后一个读者离开。
  **通道容量必须装得下整个缓存**（`GOP_CACHE_MAX + 8`）—— 否则补发时 `End` 会被挤掉，
  帧端口客户端一直挂到 TCP 超时（界面黑屏）。补发在**登记订阅之前**完成，
  新帧不会插到关键帧前面。
* **握手结果随 `desktop_session_open` 返回**（`w` / `h` / `fps` / `monitors`）：
  界面建解码器与换算鼠标坐标都靠它。
* **指针由抓屏器自己轮询**（Windows）：桌面复制**不为「只有指针动」出帧**（硬件光标由
  DWM 单独合成），它的指针信息也只在「有新帧」时才带 —— 屏幕静止时移动鼠标，一个像素都送不出去，
  而主控端又把自己的指针藏了，看起来就是「没有鼠标但点得到」。
  现在每帧抓完都 `GetCursorInfo` 一次，把指针画进**底图的副本**（底图不含指针）；
  DXGI 因静止超时返回时，只要指针的位置或形状变了，就用底图重新合成一帧送出去。
* **主控端的心跳由守护进程发**（每 2 秒）：界面在后台时反馈会被系统节流，
  被控端的空闲超时只看「有没有收到帧」—— 心跳不能挂在界面上。
  主控侧另有读超时（守护进程 10 秒 / 桌面端帧端口 15 秒）。

### 宿主崩溃恢复（被控端不能因为一次崩溃就失联）

桌面端是「被控」的唯一入口，它一崩，守护进程手里的宿主登记随之消失，主控端就再也连不上。
硬编是厂商的 DLL（Intel 的 MFT 在真机上崩过），这事不能靠「修掉崩溃」，要靠「崩了能回来」：

```text
桌面端登记（caps + exe_path）──▶ 守护进程 HostBridge
桌面端托盘退出 ──▶ desktop_host_unregister ──▶ exit_announced = true（自己走的，不拉）
桌面端崩溃   ──▶ 控制连接断开、没有注销 ──▶ 等 2 秒 ──▶ 限频允许？──▶ 以登录用户身份拉起 exe_path
                                                        │
主控端：帧泵发 remote-closed ──▶ store.ended ──▶ 页面每 2 秒 reopen，最多 6 次
```

* **只拉安装包里的那一份**（路径与守护进程自己的位置对得上）；**以登录用户的身份**起
  （`WTSQueryUserToken` + 用户环境块 + `winsta0\Default`），不是安全桌面 helper 那套 SYSTEM token；
* **限频**：10 分钟内最多 3 次，两次之间至少 5 秒；
* **等 2 秒再决定**：注销请求和控制连接的 EOF 走两条连接，谁先到没有保证；
* 硬编 **同一时刻只留一个实例**：换编码器时先彻底释放旧的（发 `END_OF_STREAM` / `END_STREAMING`），
  再建新的。

### 编码：硬编优先，软编兜底

被控端优先用 **Media Foundation 硬编**（`MFTEnumEx(MFT_ENUM_FLAG_HARDWARE)`）——
Intel QSV / NVIDIA NVENC / AMD AMF 走同一个接口。硬编建不起来（枚举不到 / 初始化失败 /
并发满 3 路）就**自动回落软编**（OpenH264），用户无感。
`HelloAck.encoder` **如实**回报实际用的是哪个（`openh264` / `hw-mft:<厂商>`）。

硬编的分辨率是**建的时候定死的** —— 所以编码器在**协商完参数之后**才建；
会话中改分辨率要**重建编码器**（Intel 侧先 `MFT_MESSAGE_COMMAND_FLUSH`）。

MFT 的三个必踩的坑（Intel QSV 实测）：

* `ProcessOutput` 第一次必返 `MF_E_TRANSFORM_STREAM_CHANGE` —— 要重新 `SetOutputType` 再重试，
  不处理就**永远出不来帧**；
* `ProcessInput` 要等 `METransformNeedInput` 事件，提前送会 `MF_E_NOTACCEPTING`；
* 输入帧要**留到出输出时再出队**，否则时间戳对不上。

Profile 固定 **Baseline（66）** —— High profile 的 SPS 带 `scaling_list`，
前端 `parseSps()` 解析不了会回退到固定 codec，表现是黑屏。

**像素格式随编码器走**：软编吃平面 I420，硬编 MFT 只吃 NV12 ——
抓屏那一级按 `Encoder::wants_nv12()` 选转换函数（`OwnedYuv` 信封）。
喂错格式硬编会每帧报错，5 帧后静默降级软编（而 `HelloAck.encoder`
还报着 `hw-mft:intel` —— **说谎**）。编码器被替换时这个标志跟着换，
格式对不上的那一帧丢掉即可。

### 信任模型

同一账号（或同一共享网络）里的设备即可控，**不做被控端授权弹窗**。
被控端守护进程校验对端**在自己的设备表里**，不在就拒绝（fail-closed）。
**注意**：共享网络里设备表是**全网设备**且没有账号字段，
所以「同账号」与「同网络」目前**分不开**（见 `HANDOFF.md` §2）。

## 五、本地 API 协议

**NDJSON 是主通道**：本机 TCP，一行一个 JSON，以 `\n` 结尾，默认 `127.0.0.1:47832`。
CLI 与桌面端都走它。

**Web 控制台是同一份处理器的第二个视图**（HTTP + SSE，`127.0.0.1:47831`）：
请求 / 响应用同一个 `api::Request` / `api::Response` 的形状，
只是传输从「一行一行」换成了「一个 POST 加一条事件流」（见本章最后一节）。

```text
客户端 → {"token":"<api-token>"}                  ← 必须是第一行
服务端 → {"type":"ok","result":{}}                  ← 令牌对了才回
服务端 → （令牌不对：直接断开，不回任何东西）

客户端 → {"method":"status"}
服务端 → {"type":"ok","result":{...}}
服务端 → {"type":"err","code":"not_joined","message":"还没有加入网络"}

客户端 → {"method":"subscribe"}
服务端 → {"type":"ok","result":{"subscribed":true}}
服务端 → {"type":"event","result":{"type":"devices","devices":[...]}}
服务端 → {"type":"event","result":{"type":"status","status":{...}}}
```

* **令牌比对是常量时间的**（长度不同直接拒，长度相同逐字节异或累加），
  免得本机端口上的旁路靠计时猜令牌。
* 一行最多 1 MiB（`MAX_LINE`）；客户端事件缓冲区 256 条，满了丢最旧的，不阻塞读循环。
* **方法名**（`api::Request`，与前端 `packages/ui/src/api/types.ts` 的 `ApiRequest` 逐字一致）：

  | 方法 | 参数 | 说明 |
  |---|---|---|
  | `status` | – | 守护进程状态 |
  | `login` / `register` | `username` / `password` / `device_name` / `server?` / `network_id?` | 登录 / 注册（成功即入网） |
  | `logout` | – | 注销（令牌作废 + 清本地凭据） |
  | `account` | – | 当前账号 |
  | `leave` | – | 离开网络（保留节点 ID 与令牌） |
  | `devices` | – | 设备列表 |
  | `set_alias` | `alias` | 改本机别名（去首尾空白 → 按字符截到 32） |
  | `rename_device` / `remove_device` | `id`（+`name`） | 改 / 移除账号里的某台设备 |
  | `forward` / `forward_list` / `forward_remove` | `listen` / `peer` / `target` | 端口转发 |
  | `forward_policy` / `set_forward_policy` | `policy` | 入站隧道的目标许可策略 |
  | `firewall_status` / `ensure_firewall` | – | 查 / 放行入站 UDP |
  | `doctor` | – | 逐项体检 |
  | `support_bundle` | `out?` | 导出支持包（已脱敏） |
  | `speed_test` | `peer` / `bytes?` | 测一条链路有多快 |
  | `resolve` | `name` | 名字 → 虚拟 IP |
  | `networks` / `create_network` / `join_network` / `leave_network` / `switch_network` / `switch_to_personal_room` | 见类型 | 共享网络 |
  | `service` | `action`（`install` / `uninstall` / `start` / `stop` / `restart` / `status`）/ `copy?` | **服务管理**（装 / 启 / 停 / 查）—— 特权在守护进程这边 |
  | `subscribe` | – | 订阅事件推送 |

* **`service` 的两条约束**（踩过的坑）：
  * **`--forward-lan-listen` 不在 API 里**：那是运维级别的决定（`run.rs` 的注释写明了）。
    经 API 重装服务时**保留现有设置**；要改只能在机器上直接跑
    `meshlinkd service install --forward-lan-listen`（要 root）。
  * **守护进程给自己装服务时，停 + 起交给脱离本进程的 job**：
    systemd 的 `KillMode=control-group` / launchd 的 `bootout` 会把同一组的进程一起带走。
    Linux 用 `systemd-run`、macOS 用 `launchctl submit`，守护进程用
    `INVOCATION_ID` / `XPC_SERVICE_NAME` 判断「我是不是那个服务」。
* **错误码**：`not_joined`（还没加入网络）、`needs_admin`（要管理员权限）、
  `api`（其它）。前端按这几个码分派提示。
* 事件只有两种：`devices`（设备列表变了）与 `status`（状态变了）。
  订阅那一刻会先推一次**当前值**（`watch` 的语义），客户端一订阅就能拿到状态。

### 第二个视图：Web 控制台（HTTP + SSE）

同一份 `ApiHandler` 还可以从 HTTP 用（`crates/meshlink-core/src/api/web.rs`），
浏览器拿同一枚令牌就能用：

| 端点 | 作用 |
|---|---|
| `POST /api` | body 是 `api::Request`，回的是 `api::Response`（与 NDJSON 逐字一致） |
| `GET /api/events` | SSE，推的也是 `api::Response::Event`（同样的 JSON 形状） |
| `GET /api/health` | 存活探针 |
| 其它路径 | 静态资源（界面本体，`apps/web/dist`） |

**三个必须记住的边界**：

* **鉴权只在 `/api` 上**，静态资源不鉴权（否则加载完 `index.html` 之后 JS/CSS 全被拦）；
* **令牌可以放在查询参数里**（`?token=`）：浏览器的 `EventSource` 不能设自定义头 ——
  代价是它会出现在地址栏历史里（前端取完就抹掉）；
* **401 的响应体不回显令牌**（回了就等于把它写进日志）。

事件推送的「版本变了才推」逻辑只有一份
（`ndjson::snapshot_events`），NDJSON 与 Web 共用 —— 两边各写一份的话，
迟早有一边漏掉「版本没变就别推」，界面就会一直显示离线（踩过一次）。

## 六、自动更新与发布

### 版本从哪来

产物与版本清单发在构建仓库 [`xinggaoya/meshlink-build`](https://github.com/xinggaoya/meshlink-build)
的 Release 里。那个仓库**不装源码** —— 它检出本仓库源码、编译、把二进制发成 Release。

```text
本仓库                              meshlink-build（构建仓库）
────────────                       ──────────────────
scripts/publish-release.ps1
  ├─ 核对 6 处版本号
  ├─ 打 tag v0.2.0
  └─ gh workflow run ────────────▶ build-release.yml
                                    ├─ 检出源码
                                    ├─ Windows / macOS / Linux 打包
                                    ├─ 安卓 APK（CI 里带 NDK 交叉编译）
                                    └─ 发 Release（含 manifest.json）
```

本仓库没有 `.github/workflows` —— 质量门也在构建仓库跑（`scripts/ci.ps1` 触发）。

### 客户端怎么用

```text
启动 → 延迟 30 秒 → 静默查版本（不弹窗）
                    ↓ 有新版
                  静默下载（进度走事件）
                    ↓ 下完
       「我的」页出现「安装」→ 用户点 → 系统安装器接管
```

* 版本清单：`https://github.com/xinggaoya/meshlink-build/releases/latest/download/manifest.json`
  —— 公开仓库的资产匿名可下；不用 GitHub API（它有限流）。
* 校验只做 **sha256**；**不做代码签名**、**不做静默替换**。
* 平台键（`windows-x86_64` / `macos-aarch64` / `linux-x86_64` / `android-universal`）
  与 `updater::asset_key_for` 一一对应。
* 共享逻辑在 `crates/meshlink-core/src/updater.rs`（清单解析、版本比较、
  平台选择、下载 + 校验）；**怎么装**是各平台自己的事
  （桌面端 `apps/desktop/src-tauri/src/updater.rs`、安卓端
  `apps/android/src-tauri/src/updater.rs` + `plugins/installer`）。

## 七、目录索引

```text
crates/meshlink-core/src/
  api/        本地 API：类型（mod）、编解码与客户端（ndjson）、
              Web 控制台（web）、数据目录（paths）、配置（config）、账号（account）
  desktop/    串流远程桌面：帧协议（frame）、键码表（keys）、码率决策（control）、
              参数协商（negotiate）、信任判定（trust）
  link/       链路层：manager / board / upgrade / punch/ / probe / control / nat / sampler
  mesh/       组网层：mod（Mesh 泵）、ip（IP 隧道）
  tun/        虚拟网卡：PacketIo 抽象、内存网卡、真 TUN（tun_io）
  router/     系统路由：windows / unix
  proto.rs    会合 / 打洞 / 中继报文（客户端这一侧）
  quic.rs     QUIC 端点与房间密钥认证
  auth.rs     房间号派生与握手认证
  stun.rs     STUN Binding 与 NAT 映射分类
  firewall.rs 入站防火墙放行（Windows / Linux / macOS 三套实现，平台代码在 firewall/）
  tunnel.rs   TCP ↔ QUIC 流 的端口转发（**当前实现**的核心：core 里只有这一份）
crates/meshlink-server/src/
  server.rs       服务装配
  rendezvous.rs   节点目录 + 中继端口粘性分配
  relay.rs        UDP 中继
  vip.rs          虚拟 IP 表（持久化）
  coloring.rs     圆桌法边着色
  account.rs      账号 API（注册 / 登录 / 设备 / 网络）
  api.rs          账号 API 的 HTTP 入口（TLS + 挑战应答）
  proto.rs        会合报文（服务端这一侧的独立实现）
crates/meshlink-daemon/src/
  app.rs      守护进程状态 + ApiHandler 实现
  online.rs   上线：链路层 → 虚拟网卡 → IP 泵 → 主机路由
  forward.rs  端口转发：转发表 + TCP 监听 + 按 peer 找链路（搬运字节在 core 的 tunnel.rs）
  routing.rs  主机路由集合计算（纯函数）
  route_cmd.rs 删虚拟网段路由
  token.rs    令牌的两目录方案
  logging.rs  日志（stdout + 文件，按大小轮转）
  elevate.rs  判断是不是提权跑的
  run.rs      启动流程（`run` 子命令与服务入口共用）
  service.rs  服务托管门面（纯函数 + handle）
  service/    平台实现：windows（SCM）/ linux（systemd）/ macos（launchd）
  web.rs      Web 控制台：资源目录解析 + 起服务
crates/meshlink-cli/src/     meshlink：命令行客户端（含 service / web 子命令）
apps/
  desktop/    Tauri 桌面端（三个平台都能构建）
  android/    Tauri 安卓端（VpnService）
  web/        Web 控制台前端（复用 packages/ui）
packages/ui/  @meshlink/ui：桌面端、安卓端、Web 端共用的界面层
packaging/    Linux systemd 与 macOS LaunchDaemon 的安装脚本、单元 / plist 模板
```

## 八、已知偏差（实现与 spec 的出入）

规格书在 `docs/superpowers/specs/2026-11-23-virtual-ip-mesh-design.md`（历史依据），
下面两处**实现与 spec 的字面描述不一致**，以**实现**为准：

### 1. 中继端口的「粘性」是**对还在线的边**而言（spec §6.1）

* **spec 说的**：端口分配随成员加入 / 离开**不会漂**。
* **实际的**：粘性只对**两端都还活跃**的边成立。
  活跃窗口是 **30 秒**（`crates/meshlink-server/src/rendezvous.rs` 的 `ACTIVE_TTL`）：
  成员超过 30 秒没注册 / 活跃，就不再出现在 `/P` 推送里，
  它占的那对端口会被 `prune_ports()` **回收**（`pair_alive()` 两端都活跃才保留）。
  成员重新加入时**可能拿到别的端口**。
* **为什么没炸**：链路自己记住了那个端口
  （`crates/meshlink-core/src/link/manager.rs` 的 `Link.relay_port`，
  `relay_addr()` 用它 + 中继 IP 拼地址），所以老链路继续用老端口；
  真正会变的是**重新加入后的新链路**，以及服务端把端口重新分配给别的那对节点。

### 2. MTU 是 **mesh 层每 5 秒重算**，网卡 MTU **建卡时定死**（spec §6.3）

* **spec 说的**：链路变化时**下调** MTU（听着像是网卡的 MTU 会跟着变）。
* **实际的**：分两层 ——
  * **mesh 层**：每 **5 秒**重算一次（`crates/meshlink-core/src/mesh/mod.rs` 的
    `MTU_REFRESH_INTERVAL`），按各链路 `max_datagram_size()` 的最小值推导；
    超过当时 MTU 的 IP 包**直接丢**（`dropped_oversize`），不做分片。
  * **网卡层**：MTU 在**建卡时定死**。守护进程会先等第一条链路建好
    （`crates/meshlink-daemon/src/online.rs` 的 `wait_any_link()`），
    用**那一刻**的 `max_datagram_size()` 算一次 MTU
    （`routing::mtu_for_links(...)` → `open_tun(..., mtu)` → `TunIo::open`），建完就不再改。
    所以链路变窄后，mesh 层会更早地丢包（按新 MTU），
    但**网卡的 MTU 仍是建卡时的那个值**。
* **后果**：网卡 MTU 反映的是**建卡那一刻**的链路能力；后来切直连、路径 MTU 变小，
  mesh 层按新 MTU 丢包，而网卡 MTU 不降 —— 大包会在 mesh 层被丢，而不是在网卡层被分片。
  这一层要改得**重建网卡**，本轮没做。
