# IPv6 直连设计（两台设备都有公网 IPv6 时，直连那一段走 IPv6）

> 日期：2026-11-24　范围：`crates/meshlink-core` 的链路层为主，外加守护进程 / 安卓端的配置接线、
> 桌面端的 IPv6 主机路由、界面层的路径标注。
> **服务端、会合与中继协议、虚拟网络（`100.66.0.0/16`）都不改。**
> 状态：待评审

---

> **实施修订（2026-11-24，实施过程中定下来的）**
>
> 下面 §4.5 与 §3 的时序图写的是「**先行 2 秒，不通再 IPv4**」。
> 实现时改成了**并行 + IPv6 优先**，理由与最终形态见
> [§4.5·修订](#45修订并行--ipv6-优先)。
>
> 一句话：**IPv6 互探与 IPv4 打洞同时跑，谁先命中用谁；IPv4 命中后留 1 秒优先窗口给 IPv6，
> IPv6 命中可以覆盖 IPv4 命中。**
>
> 改动的原因：那个固定的 2 秒窗口会**整个落空** ——
> 先拨号的那端连上之前，后启动的那端**还没链路**，探测包发过去也没人收
> （真机与回环都实测到两端就绪相差 2 秒以上）。

## 1. 背景与目标

### 1.1 现状

- 每条链路永远先经 **IPv4 中继**建立（立刻可用），后台打洞换成 **IPv4 直连**。
- 能不能换成直连，完全由两端 **IPv4 NAT** 的映射行为决定：一端是对称 NAT（依赖映射）时
  只能靠池式打洞碰运气；两端画像里有一端不是「新鲜」的就退化成普通打洞，
  对面是对称 NAT 时永远打不通。
- IPv6 其实已经做了一半：`candidate.rs` 把本机的公网 IPv6 地址收进候选，随 `/R4` 注册、
  由 `/P` 原样转发给对端。但**所有 UDP socket 都绑在 IPv4 上**——守护进程与安卓端都写死
  `bind: "0.0.0.0:0"`，备用通道跟着 0 号通道的地址族。IPv6 候选连端口都是 0 号通道的；
  探测包从 IPv4 socket 发往 IPv6 地址，`try_send_to` 直接返回 `false`，静默丢弃。
- 结果：两台都有公网 IPv6 的设备（2026-11-24 真机：HOME-PC 与 Xiaomi 14 Ultra）
  也只能靠 IPv4 池式打洞，打不通就留在中继。

### 1.2 目标

1. **两台都有公网 IPv6 时，直连那一段走 IPv6**：没有 NAT、不用 NAT 画像、不挑两端 NAT 类型。
2. **不改变任何现有行为**：没有 IPv6 的一方、或 IPv6 探测不通时，链路按现在的 IPv4 方案走，
   结果与今天逐字节一致。
3. **可诊断**：日志能回答「为什么没走 IPv6 / 为什么走了又退回」；
   界面和本地 API 能看出直连用的是 IPv4 还是 IPv6。

### 1.3 非目标

- 虚拟网络本身不支持 IPv6（不分配虚拟 IPv6、不承载 IPv6 包、不访问对端的 IPv6 局域网地址）。
- 会合服务器、中继、账号 API 不上 IPv6；**只有 IPv6 没有 IPv4 的网络不能入网**。
- 不改任何线上报文格式（`/R4` `/Y` `/P`、探测报文、升级控制流的消息）。
- 不做「IPv6 与 IPv4 并行探测、谁先通用谁」：两套探测同时跑要加仲裁，首版不做。
- 不做「这个对端的 IPv6 已知不通，就跳过先行阶段」的冷却记忆：先行阶段最多 2 秒，
  重连并不频繁。
- 不修 STUN 采样器不解析域名的问题（独立缺陷，另开）。

### 1.4 反目标（做成了也算失败）

- 没有 IPv6 的环境里出现任何回归：多出的等待、改变的打洞方案、多发的报文。
- 为了 IPv6 放宽探测报文的身份保证（来源 IP 校验或 HMAC 校验）。
- 把 0 号主通道改成双栈。
- 为了 IPv6 直连去改服务端或部署。

---

## 2. 约束（已核实的代码事实）

| 事实 | 出处 | 对设计的影响 |
|---|---|---|
| quinn 在 IPv6 socket 上会把所有 IPv4 地址映射成 `::ffff:a.b.c.d`，且不会映射回来 | `quinn-0.11.12/src/endpoint.rs` 的 `connect_with` → `ensure_ipv6` | 0 号通道**不能**绑 `[::]`：否则中继别名、改写表、可信服务器判断、探测的 `target == from` 全部对不上。IPv6 必须用独立 socket |
| quinn 路由入站包**优先按连接 ID**；四元组（含本地地址）只用于零长度连接 ID 的入站握手。`local_ip` 只影响 `Transmit.src_ip`，而交换板的 `try_send` 本来就丢弃它 | `quinn-proto-0.11.19/src/endpoint.rs` 的 `ConnectionIndex::get`；`board.rs` 的 `try_send` | 从 IPv6 通道交给 QUIC 的包能对上原连接，`dst_ip` 原样透传即可，不需要特殊处理 |
| Linux 上绑 `[::]` 的 socket 默认是双栈的，IPv4 包会以 `::ffff:` 源地址进来 | `net.ipv6.bindv6only` 默认为 0 | IPv6 通道必须显式设 `IPV6_V6ONLY` |
| `Punch::on_probe` 收到探测、收到回应都会产出 `Punched`，所以今天的「命中」是单边的；真正防止单边**切换**的是 `SwitchCoord`（本端命中 + 对端 `Switching`，缺一不切），而它只记第一条命中 | `link/punch.rs` 的 `on_probe`；`link/upgrade.rs` 的 `SwitchCoord::on_hit` | `V6Probe` 反过来：只有收到回应才算命中（回应能回来 = 双向可通）。离开先行阶段时没凑齐的命中一律作废，不能带进 IPv4 阶段 |
| 探测报文带 16 字节轮次编号，两端必须一致，并带序号与重放窗口 | `link/probe.rs` 的 `decode`、`Channel::on_packet` | 先行阶段没有协商，轮次要能由两端各自算出同一个值 |
| 0 号通道永不关闭、永不解除武装；其余通道归链路所有 | `link/board.rs` 的 `close_lanes` / `disarm_lanes` | IPv6 通道是板级资源，要享受和 0 号通道同等的待遇 |
| 探测分拣要同时满足三条：通道归属、来源 IP 在对端 IP 集合里、这条链路的密钥验签 | `link/manager.rs` 的 `ProbeVerifier::owns` | 对端 IP 集合（`member_ips`）已经包含 IPv6 候选；只需让 IPv6 通道算作「归属」 |
| 一条链路的对端 IP 集合与对端候选是**建立链路时的快照**，链路存续期内不随 `/P` 更新 | `link/manager.rs` 的 `install_link`（`member_ips`、`UpgradeCtx::peer`） | 先行阶段只认快照里的地址；本端中途换了源地址，对端会丢弃（见 §4.2、§7 风险 8） |
| `/P` 一条报文只描述一个成员；交换板收包缓冲 2048 字节 | `meshlink-server/src/rendezvous.rs` 模块注释；`board.rs` 的 `BUF_LEN` | 候选可以带 IPv6，但要设上限 |
| QUIC 包长上限 1340 字节（含 QUIC 头）；实测 quinn 的 MTU 探测包比上限再多约 46 字节 | `quic.rs` 的 `MAX_UDP_PAYLOAD` 及其注释 | IPv6 下线上最长约 1340 + 46 + 20 = 1406 字节；1492 / 1500 的路径放得下，更小的见 §7 风险 3 |
| `Punch` 在 `begin` 之前状态是 `Done`，`on_msg` 直接丢弃 | `link/punch.rs` 的 `Punch::new` / `on_msg` | 先行阶段收到的 `Hello` 必须缓存，否则协商会超时（见 §4.5） |
| 桌面端只给 IPv4 加主机路由，物理网关只认 IPv4 默认路由 | `router/mod.rs` 的 `need_v4`、`meshlink-daemon/src/routing.rs`、`online.rs` | 代理 TUN 开着 IPv6 时，IPv6 探测包会被它截走 |
| 守护进程把链路路径映射成三个字面量 `direct` / `relay` / `connecting`，前端按字面量精确匹配 | `meshlink-daemon/src/app.rs` 的 `path_label`；`packages/ui/src/api/device.ts` 的 `linkStateOf` | 路径族要另加字段，不能往 `path` 里塞新值 |

---

## 3. 方案对比与选择

| 方案 | 做法 | 换来什么 | 付出什么 | 结论 |
|---|---|---|---|---|
| **A. 独立 IPv6 通道 + IPv6 互探**（**选定**，实施时改为并行，见 §4.5·修订） | 0 号通道和全部 IPv4 逻辑不动；本机有公网 IPv6 时多开一个板级常驻的 IPv6 socket。升级任务里 IPv6 互探与 IPv4 打洞**同时**跑，谁先命中用谁（IPv6 优先） | IPv4 世界零改动；quinn 始终是纯 IPv4 端点，映射地址问题根本不出现；旧客户端、旧服务端都不受影响 | 多一个常驻 socket；桌面端要补 IPv6 主机路由；候选要换端口 | **做这个** |
| B. 双栈主通道 | 0 号通道改绑 `[::]` 并关掉 `V6ONLY`，一个 socket 收发两族 | 不新增通道，候选只有一个端口 | quinn 把 IPv4 全部映射成 `::ffff:`；中继别名、改写表、可信服务器、探测的「目标等于来源」、中继端口槽全要对映射地址归一化，且 quinn 内部仍用映射地址。三个平台逐一验证，改动面反而最大 | 不做 |
| C. IPv6 / IPv4 并行探测 | 两套探测同时跑，谁先确认用谁 | IPv6 不通时 IPv4 不必等 2 秒 | 要给「两边同时命中」加仲裁，还得处理一端已切换、另一端还在探测的时序。而链路本来就在中继上可用，等 2 秒用户感知不到 | 首版不做 |
| D. 全栈 IPv6 | 会合、中继、部署脚本都上 IPv6 | 纯 IPv6 网络也能入网 | 要动服务端、域名（现在没有 AAAA 记录）、部署与防火墙脚本。对「两台都有 IPv6 就直连」不是必需 | 以后单独做 |

---

## 4. 设计

### 4.1 总览

```text
t0  两端各自起链路层：IPv4 的 0 号通道 +（本机有公网 IPv6 时）一个 IPv6 通道
    注册报文里的候选：IPv4 地址带 0 号通道的端口，IPv6 地址带 IPv6 通道的端口

t1  照旧经 IPv4 中继建立 QUIC 连接 → 链路立刻可用

t2  升级任务开始：采样(≤4s) → 协商(Hello/Prepare/Ready/Start)
    协商完成 = **双方链路都建好了**（这时发起 IPv6 互探才不会被丢掉）

t3  协商完成后，**同时**做两件事：
    ├─ IPv6 互探：本机有 IPv6 通道且对端候选里有 IPv6 地址时，
    │            从 IPv6 通道向对端的每个 IPv6 候选发探测，收到探测就回
    └─ IPv4 打洞：照旧
    谁先命中用谁，但 **IPv6 优先**：IPv4 命中后留 1 秒窗口给 IPv6，
    IPv6 命中可以覆盖 IPv4 命中
    ├─ IPv6 命中 → 走现有的「切换 + 验证」→ 确认后取消 IPv4 打洞
    └─ IPv6 没通，或验证没过 → 退回中继 → 按现有 IPv4 流程走
```

**为什么要「互探」而不是「直接连」**：有公网 IPv6 地址不等于对方能主动连进来。
家用路由器和蜂窝基站默认都拦入站，但它们是**有状态**的：两边同时往外发，
各自的出站记录就会放行对方。这和现在的 IPv4 普通打洞是同一个道理，
所以探测、切换、验证的整套流程都能原样复用。

### 4.2 IPv6 通道（交换板）

- 新增 `Switchboard::enable_ipv6(&self, bind: SocketAddr) -> io::Result<usize>`。
  `Manager::start` 在绑定 0 号通道之后调用一次（`ManagerConfig::bind_v6` 为 `Some` 时）。
  **失败只记日志，不影响启动**（没有公网 IPv6 是常态，不是错误）。
- socket 用 `socket2` 建：`Domain::IPV6` → `set_only_v6(true)` → `bind` → `set_nonblocking(true)`，
  再交给现有的 `open_bound`（它负责 fd 钩子、`UdpSocketState::new`、起收包循环）。
  `socket2` 已经在 `Cargo.lock` 里（quinn-udp 的依赖），不引入新 crate。
  `open_bound` 现在是自己 `UdpSocket::bind`，要改成接受一个已经建好的 socket。
- 通道进 `lanes` 向量占一个槽位，编号记在 `v6_lane: RwLock<Option<usize>>`。
  它永不关闭，所以槽位不会被复用，编号在进程生命周期内稳定。
- **常驻通道** = {0 号, IPv6 通道}：`close_lanes`、`disarm_lanes` 一律跳过；
  `max_lanes` 的计数不含它们。
- 新增查询：`v6_lane() -> Option<usize>`、`v6_addr() -> Option<SocketAddr>`
  （IPv6 通道的本地地址，端口给候选用）。
- `try_send_to` 加地址族守卫：通道的地址族与目的地址不一致 → 返回 `false`，并记 debug 日志。
  现在是 `send_to` 报错后才返回 `false`，结果一样，但这条规则要显式写出来。
- 收包分类（`dispatch`）不变：探测报文进 probe 队列并带上 IPv6 通道号；
  QUIC 包在通道武装之后才交给 QUIC；会合报文到了也会被 `is_trusted_server` 丢掉
  （服务器只有 IPv4）；STUN 只认 0 号通道。
- 绑在通配地址 `[::]:0` 上，源地址由系统按目的地址挑（和 0 号通道的做法一致）。
  候选里报本机**全部**公网 IPv6 地址（有上限，见 §4.3），所以对端看到的来源地址一定在它已知的集合里，
  不需要重建通道。
  注意对端手里的集合是**建立链路时的快照**（`install_link` 时取，链路存续期内不随 `/P` 更新）：
  先行阶段里本端若换了源地址（新的临时地址），对端会按「来源 IP 不在集合里」丢弃，
  结果是退回 IPv4，不会改错对象；切到直连之后的数据包靠 §4.6 的 /64 前缀兜底。

### 4.3 候选地址

- `Candidates::local(v4_port: u16, v6_port: Option<u16>)`：IPv4 候选带 `v4_port`，
  IPv6 候选带 `v6_port`。`v6_port` 是 `None` 时**不报 IPv6 候选**
  （今天报的是 0 号通道的端口，对端拿着也用不上）。
  现有的只给一个端口的调用方（守护进程的路由计算）传 `None`。
- IPv6 候选的可用性规则：只收 `2000::/3` 里的全局单播地址，再排除
  `2001:db8::/32`（文档示例）、`3fff::/20`（文档示例）、`2001::/32`（Teredo）、
  `2002::/16`（6to4）、`2001:10::/28` 与 `2001:20::/28`（ORCHID）。
  链路本地和唯一本地已经在排除之列。
- 上限 `MAX_V6_CANDIDATES = 4`（一台设备通常 1～3 个；按网卡顺序取前 4 个）。
  一条 `/P` 只描述一个成员，4 个 IPv6 候选约 210 字节，离 2048 字节的缓冲很远。
- `Rendezvous::register()` 改成 `Candidates::local(0 号通道端口, IPv6 通道端口)`。
- 测试钩子 `ManagerConfig::v6_override: Option<V6Override>`，两种形态：
  `Addresses(Vec<Ipv6Addr>)`——地址配 IPv6 通道的端口（回环测试里 `::1` 是回环地址，正常规则会排除它，
  所以要能显式指定）；`Endpoints(Vec<SocketAddr>)`——地址加端口原样上报，**不需要 IPv6 通道**
  （用来模拟「报了 IPv6 候选、但探不到」的对端，比如旧客户端）。
  守护进程与安卓端都传 `None`。先例：`nat_override`。

### 4.4 探测轮次的派生

- `probe::Keys` 加一个字段 `v6_round: [u8; 16]`，在 `quic::probe_keys` 里算：
  `SHA-256(握手材料 ‖ "meshlink v6 round")` 取前 16 字节。
- 两端用同一份握手材料，算出来必然一致；第三方拿不到握手材料就伪造不出轮次；
  换一条连接轮次就变，旧包自动作废。这与现有的 `generation` 用的是同一种做法。

### 4.5 IPv6 先行阶段（升级任务）

新模块 `link/v6.rs`：一个**纯状态机** `V6Probe`，收发由 `upgrade::run` 驱动，
和 `Punch` 一样可以直接做单元测试。

```rust
pub(crate) struct V6Probe { /* channel、round、targets、lane、next_probe_at、until、cursor、sent */ }
pub(crate) enum V6Step {
    SendProbe { to: SocketAddr, packet: Probe },
    SendAck   { to: SocketAddr, packet: Probe },
}
impl V6Probe {
    fn new(keys: Keys, sender: Sender, lane: usize, targets: Vec<SocketAddr>, now: Instant) -> Self;
    /// 推进一步。返回 `false` 表示 2 秒到了。
    fn tick(&mut self, now: Instant, out: &mut Vec<V6Step>) -> bool;
    /// 收到一个探测报文。返回 `Some(对端地址)` 表示命中。
    fn on_probe(&mut self, from: SocketAddr, buf: &[u8], out: &mut Vec<V6Step>) -> Option<SocketAddr>;
}
```

- **进入条件**：`board.v6_lane()` 有值，且对端候选里至少有一个 `IPv6` 候选
  （`is_ipv6()` 且端口非 0；去重后最多取 `MAX_V6_TARGETS = 4` 个）。两个条件缺一个就跳过。
- **节奏**：整个阶段 `V6_PHASE = 5 s`（**不是 2 秒** —— 见 §4.5·修订），
  每 `V6_PROBE_INTERVAL = 250 ms` 给每个目标发一个探测，每端最多 4 × 20 = 80 个包。
  回应不跟探测抢节奏：收到探测立刻排队，下一个 tick 发出。
- **密钥与身份**：与 `Punch` 相同——`quic::probe_keys(&conn, is_dialer)` 导出的密钥，
  本端是拨号端就用 `Sender::Dialer`。轮次用 §4.4 的 `v6_round`。
- **命中**：必须是**双向**的 —— 既收到了对方的探测（记下它的来源地址），
  自己的探测也拿到了回应（`Outcome::Hit`），**而且两者来自同一个地址**。
  只有回应没有对端的探测 = **单向可达**，不算命中。
  为什么这么严：单向可达时（本端探得到对端、对端探不到本端），只凭「自己的探测有回应」
  就切过去，两端会选到**不同的地址族**（一方切 IPv6、另一方切 IPv4）——
  方向不对称 → 两边验证都超时 → **直连彻底坏掉，比不做 IPv6 更差**。
  收到对方的探测只回应，**不算命中**
  （这一点和 `Punch::on_probe` 不同，是故意的）。命中后产出一条
  `Event::Punched { lane: IPv6 通道, peer }`，交给**现有的**命中处理：登记精确改写、登记窄兜底、
  发 `Switching`、由 `SwitchCoord` 决定何时 `do_switch` 与 `start_verify`。之后的一切与 IPv4 直连完全相同。
- **命中之后等对端**：对方通常在一个探测间隔内也会命中。命中后本阶段延长到
  「命中时刻 + `V6_HIT_GRACE = 1 s`」，等对端的 `Switching`。
- **凑不齐就作废**：宽限期（或 2 秒）到了还没等到对端的 `Switching`，这条命中丢弃——
  撤掉为它登记的精确改写、`switch.reset()`、记一条 INFO「IPv6 命中但对端没跟上，改用 IPv4 打洞」，
  进入 IPv4 阶段。**进入 IPv4 阶段之前一律 `switch.reset()`**：`SwitchCoord` 只记第一条命中，
  把 IPv6 时代的命中或「对端已就绪」带进去，后面的 IPv4 命中就会切到一条死路径。
- **确认之后**：发 `Msg::Cancel("direct")`，结束升级任务。IPv4 的 `Punch` 从未 `begin`。
- **阶段结束没命中**：记一条 INFO「IPv6 探测未通（已发 N 个），改用 IPv4 打洞」，
  然后进入 IPv4 阶段：合并采样、`Punch::new`、`begin`、原有主循环，顺序不变。
- **采样等待与先行阶段重叠**：等采样的窗口（`SAMPLE_WAIT = 4 s`）从升级任务**启动**时算起，
  而不是从进入 IPv4 阶段时算起。先行阶段占用的 2 秒算在这 4 秒里，于是不管有没有先行阶段，
  发出 `Hello` 之前的最坏等待都是 4 秒，与今天相同——对端 `Punch` 的协商超时
  （5 秒，从它 `begin()` 起算）不会被拖爆。
- **IPv6 路径验证超时，或对端发来 `Rollback`**：退回中继（现有 `rollback`），
  记一条 WARN，然后同样进入 IPv4 阶段。探测包过得去、12 KiB 的验证数据过不去，
  说明这条 IPv6 路径的 MTU 太小（线上约 1406 字节的包被丢），不该就此停在中继上。

#### 4.5·修订：并行 + IPv6 优先

实施时把上面「先行 2 秒，不通再 IPv4」改成了**并行**。三处改动：

0. **命中必须是双向的**（见上）：「收到了对端的探测」+「自己的探测拿到了回应」，
   两者来自同一个地址才算命中。这一条把「单边可达 → 两端选到不同地址族 →
   直连彻底坏掉」整类问题挡在外面（回环用例 `one_sided_ipv6_hit_is_discarded_and_ipv4_still_works`
   守着它：故意把判据退回「只看自己的回应」，用例立刻失败）。
1. **互探的起点挪到「协商完成」之后**（`Punch::is_probing()` = 双方链路都建好了）。
   原设计在「链路建立后立刻」发起互探 —— 那时对端可能**还没链路**
   （先拨号的那端连上之前，后启动的那端要等它），探测包白发给空气。
2. **IPv6 互探与 IPv4 打洞同时跑**。原来「2 秒窗口」在两端就绪相差 2 秒以上时
   **整个落空**（真机与回环都实测到）。并行之后：IPv6 命中就用 IPv6（一样快），
   IPv4 命中就用 IPv4（一样快），两边都不通才都放弃。
   窗口因此加长到 `V6_PHASE = 5 s`（要盖住两端就绪的时间差）。
3. **IPv6 优先**：IPv4 打洞更快（探测更密），`SwitchCoord` 只记第一条命中的话
   IPv6 永远赢不了。所以：
   - **IPv6 命中可以覆盖 IPv4 命中**（IPv4 那条留着当备用，IPv6 作废时恢复）；
   - **IPv4 命中后留 1 秒优先窗口**（`V6_HIT_GRACE`），窗口内 IPv6 命中就改走 IPv6；
   - 本机**没有** IPv6 通道时没有可以让路的，IPv4 命中立刻切（不拖 1 秒）。

**还有一条配套的**：对端切直连、验证通过之后会立刻发 `Cancel` 并**退出**。
本端如果还在优先窗口里，收到 `Cancel` 就退出了 → 永远停在**中继**
（界面显示连接中，延迟全走中继）。所以收到 `Cancel("direct")` 而本端还没切时，
**立刻跟上**（对端已经验证过这条路是通的，不用再验证一遍）。

`upgrade::run` 因此要分成三个阶段：

```text
V6 ──命中并确认──▶ 结束
 │  └──没命中 / 验证没过──▶ V4 ──▶ 原有流程
 └──不满足进入条件──▶ V4
```

**两个必须处理的陷阱**：

1. **先行阶段收到的协商消息要缓存后回放。** 旧客户端（或没开 IPv6 通道的对端）会立刻发
   `Hello`，而此时本端的 `Punch` 还没 `begin`，直接交给它会被丢掉；之后本端作为拨号端
   就等不到对端的 `Hello`，5 秒后协商超时，**连 IPv4 直连也建不起来**。
   所以先行阶段里，`Hello` / `Prepare` / `Ready` / `Start` / `Started` 一律先放进
   `pending: Vec<Msg>`，进入 IPv4 阶段、`punch.begin()` 之后按顺序回放给 `punch.on_msg`。
   `Switching` / `Verify` / `Verified` / `Confirmed` / `Rollback` / `Cancel` 照常即时处理。
2. **确认之后的退出条件要改。** 现在是 `if confirmed && !punch.is_done() { …; break; }`，
   而 IPv6 路径上 `Punch` 从未 `begin`、`is_done()` 一直为真，循环不会退出。
   要改成 `if confirmed { if !punch.is_done() { punch.stop(...) } …; break; }`。

先行阶段里，`probe_rx` 只处理「来自 IPv6 通道、且来源是 IPv6 地址」的报文，其余直接丢。

### 4.6 切换、改写与回退

- `do_switch`：命中通道是 IPv6 通道时，`arm_lanes` 的列表要把它带上
  （`link.lanes()` 里没有它——它不归链路所有）。`set_route(alias, direct, lane)` 不用改：
  路由表的值是 `(通道, 目的地址)`，目的地址是 IPv6 也一样工作。
- 窄兜底规则 `Fallback` 加一个字段 `v6_prefixes: Vec<Ipv6Addr>`（按 /64 取整）。
  `rewrite_addr` 对 IPv6 来源地址增加一种命中方式：来源地址的 /64 在 `v6_prefixes` 里。
  前缀集合来自这条链路的对端 IP 集合里的 IPv6 地址，再加上命中地址的 /64。
  **为什么需要**：对端的临时地址会轮换，切到直连之后它实际发包的地址可能不是命中时的那个；
  精确改写对不上时，靠 /64 前缀兜住。「有歧义就不改写」的规则不变。
- `Link::fallback_lanes()`：这条链路的直连在 IPv6 通道上时，把 IPv6 通道号带上。
  `Link` 加一个原子标志 `v6_active`，由升级任务在切换时置位、回退时清零。
- `reclaim_lanes`（确认之后回收备用通道）：只碰链路自己的通道，IPv6 通道不受影响；
  交换板本身也会拒绝关闭它。
- `rollback`：`clear_route`、撤改写、撤兜底、路径置回中继、`v6_active` 清零。
  `disarm_lanes(others)` 里的 `others` 来自 `link.lanes()`，天然不含 IPv6 通道。
- 链路被摘掉时（`drop_link` / `reconcile` / `shutdown`）：`Switchboard::release` 按别名撤改道、改写、
  兜底规则，只关链路自己的通道——IPv6 通道不受影响。中继端口会被会合服务器收回再分给别的边，
  残留的「别名 → IPv6 地址」改道同样会劫走新链路的包，所以这一步对 IPv6 一样不能省。
- MTU：不改。QUIC 包长上限 1340，IPv6 下线上最长约 1406 字节；更小的路径见 §7 风险 3。

### 4.7 探测分拣（链路归属）

- `ProbeVerifier` 加字段 `v6_lane: Option<usize>`（建链路时从 `board.v6_lane()` 取，存在 `Link` 上）。
- `owns` 的第一条从「通道是 0 号或属于这条链路」改成「通道是 0 号、IPv6 通道，或属于这条链路」。
  另外两条不变：**来源 IP 仍必须在 `peer_ips` 里，签名仍必须用这条链路的密钥验过**。
  IPv6 通道是全板共用的，但密钥是每条链路自己的，HMAC 会把包分到正确的链路。

### 4.8 路径族标注（本地 API 与界面）

- `PathState` 加字段 `via: PathVia`（`V4` / `V6`，默认 `V4`），随 `LinkInfo` 发布。
  只有直连有意义；中继路径恒为 `V4`。
- 本地 API 的 `Device` 加字段 `path_family: Option<String>`：直连时是 `"ipv4"` 或 `"ipv6"`，
  其它情况是 `null`。**`path` 字段的三个字面量不变**（前端按字面量精确匹配，不能塞新值）。
- 界面：设备列表的标签不变（仍是「直连」）；设备详情页的「链路」一行显示
  「直连（IPv4）」或「直连（IPv6）」。
- CLI 的 `meshlink devices` 输出不变；`--json` 自动带上新字段。

### 4.9 桌面端 IPv6 主机路由

目的和 IPv4 的那条一样：让自己的 IPv6 流量绕开代理型 TUN（Clash / sing-box 开了 IPv6 时会抢
IPv6 默认路由）。做法是在现有结构旁边加一套平行的 IPv6 实现：

| IPv4（现有） | IPv6（新增） |
|---|---|
| `router::physical_gateway()` | `router::physical_gateway_v6() -> Result<Option<V6Gateway>>`（没有 IPv6 默认路由就是 `None`） |
| `routing::desired_host_routes` | `routing::desired_host_routes_v6`：只收对端候选里的 IPv6 地址 |
| `router::add_host_route` / `remove_host_route` | `router::add_host_route_v6` / `remove_host_route_v6`（/128） |
| `host-routes.json` 里存 `Vec<Ipv4Addr>` | 改成 `{ "v4": [...], "v6": [...] }`；读到旧的数组格式也认 |

- 只有链路层启用了 IPv6 通道**且**找得到物理 IPv6 网关时才计算和下发 IPv6 主机路由。
- 命令：Windows `netsh interface ipv6 add/delete route <addr>/128 <接口索引> <网关>`；
  Linux `ip -6 route add/del <addr>/128 via <网关> dev <网卡>`；macOS `route -n add/delete -inet6 -host`。
  拼命令的纯函数照现有惯例单独放，能拿固定样例做单测。
- 安卓不需要：它没有主机路由，自己的 socket 靠 `protect()` 绕开 VPN。

### 4.10 配置与兼容性

- `ManagerConfig` 加两个字段：`bind_v6: Option<SocketAddr>`、`v6_override: Option<V6Override>`。
  守护进程与安卓端都设 `bind_v6: Some("[::]:0")`；现有测试一律 `None`。
- `dial_targets_of` 不再把 IPv6 候选当拨号目标：QUIC 端点是纯 IPv4 的，拨 IPv6 地址必然失败。
- 不加能力标志、不改 `PeerFlags`、不改 `Hello`。兼容性靠候选地址本身：

| 本端 ＼ 对端 | 新版，有 IPv6 通道 | 新版，没有 IPv6 通道 | 旧版 |
|---|---|---|---|
| 新版，有 IPv6 通道 | 先行 → IPv6 直连，或退回 IPv4 | 对端不报 IPv6 候选 → 直接 IPv4 | 对端报的 IPv6 候选端口其实是它的 0 号通道 → 探测落空 → 2 秒后走 IPv4；期间的 `Hello` 已缓存回放 |
| 新版，没有 IPv6 通道 | 对称：直接 IPv4 | IPv4 | IPv4 |
| 旧版 | 从 IPv4 socket 发不出 IPv6 探测 → 照旧 IPv4 | IPv4 | IPv4 |

与旧版对端共存时，每条链路的多出来的代价是最多 2 秒的等待，链路在此期间就在中继上可用。

### 4.11 日志

| 时机 | 级别 | 内容 |
|---|---|---|
| IPv6 通道建好 | INFO | `IPv6 通道已启用：通道 {n}，本地 {地址}` |
| 绑定失败 / 本机没有公网 IPv6 | INFO | `IPv6 直连未启用：{原因}` |
| 进入先行阶段 | INFO | `IPv6 直连探测：对端 {id} 有 {k} 个 IPv6 候选，最多探测 2 秒` |
| 先行阶段没通 | INFO | `IPv6 探测未通（已发 {n} 个），改用 IPv4 打洞` |
| 命中 | INFO | `找到 IPv6 直连路径：通道 {n} → {地址}` |
| 切换 | INFO | `路径切换：{别名} → {地址}（通道 {n}，IPv6）`——IPv4 时括号里写 `IPv4` |
| 验证没过 | WARN | `IPv6 直连验证超时，退回中继，改用 IPv4 打洞` |
| 命中但对端没跟上 | INFO | `IPv6 命中但对端没跟上，改用 IPv4 打洞` |

---

## 5. 安全

- 探测报文的身份保证不变：HMAC（密钥从这次握手导出）、代编号、轮次编号、序号与重放窗口，
  IPv6 先行阶段全部沿用。轮次从握手材料派生，第三方既拿不到密钥也猜不出轮次。
- IPv6 通道**不放宽任何校验**：来源 IP 仍必须在 `peer_ips` 里，签名仍必须验过。
- IPv6 通道是 v6-only 的 socket，不会收到 `::ffff:` 映射地址的包。
- 隐私面没有扩大：IPv6 候选今天就已经在注册和转发了，只是端口是错的。
- QUIC 包仍然只在通道**武装之后**才从 IPv6 通道交给 QUIC；武装发生在切换那一刻。

---

## 6. 测试

### 6.1 单元测试

| 模块 | 用例 |
|---|---|
| `candidate.rs` | IPv6 可用性：全局地址收；链路本地、唯一本地、回环、文档示例、Teredo、6to4、ORCHID 不收。两种端口各归各的。`v6_port = None` 时没有 IPv6 候选。上限 4 个 |
| `board.rs` | `enable_ipv6` 后 `v6_lane` / `v6_addr` 可用；`close_lanes` 关不掉它、`disarm_lanes` 解除不了它；地址族守卫：从 0 号通道发 IPv6 目的返回 `false`，从 IPv6 通道发 IPv4 目的返回 `false`；`set_route` 的目的地址是 IPv6 时 `hop_for` 正确；窄兜底按 /64 命中，两条链路前缀相同时不改写 |
| `probe.rs` | 两端用同一份密钥算出的 `v6_round` 相同；换一份密钥不同 |
| `link/v6.rs` | 两个 `V6Probe` 用对方的地址对接：都命中；只收到探测不算命中；只有一端能收到探测（模拟单向被挡）→ 都不命中、到期结束；探测数不超过 4 × 8；轮次或签名不对的包不产生命中；回应从收到探测的通道发回 |
| `link/upgrade.rs` | 先行阶段收到 `Hello` 被缓存、进入 IPv4 阶段后回放；单边命中（对端没发 `Switching`）在宽限期后作废并进入 IPv4 阶段，`SwitchCoord` 已复位；确认之后循环退出；验证超时后进入 IPv4 阶段；采样等待窗口从任务启动算起 |
| `manager.rs` | IPv6 通道上的探测能分拣到密钥验签通过的那条链路；`dial_targets_of` 不含 IPv6 候选 |
| 守护进程 | `path_family` 的映射；`desired_host_routes_v6`；`host-routes.json` 新旧两种格式都能读 |

### 6.2 回环端到端（`crates/meshlink-core/tests/mesh_loopback.rs`）

会合服务器与中继仍在 `127.0.0.1`（IPv4），两个节点的 IPv6 通道绑在 `[::1]`，
用 `V6Override::Addresses(vec!["::1"])` 让回环地址成为合法候选。

1. **IPv6 直连**：两端都显示直连、`path.via == V6`；等中继计数安静后观察 6 秒，
   `relay_forwarded()` 不再增长（复用 `after_upgrade_nothing_flows_through_the_relay` 的写法）；
   两个内存网卡之间的 IP 包能互通。
2. **IPv6 不通则回退 IPv4**：一端不设 `v6_override`（对端看不到 IPv6 候选）→ 两端仍升级到 IPv4 直连，
   `path.via == V4`。
3. **单边命中要作废，之后仍能 IPv4 直连**：一端把 IPv6 候选覆盖成不可达的地址
   （`V6Override::Addresses(vec!["2001:db8::1"])`）。本端先行阶段探测落空；对端能收到本端的探测并回应
   （单边命中），但等不到本端的 `Switching` → 两端都作废 → 仍升级到 IPv4 直连。
   这条钉住「单边命中作废」。
4. **急着协商的对端不能被先行阶段拖死**：一端有 IPv6 通道，另一端没有通道、
   用 `V6Override::Endpoints` 报一个没人监听的 IPv6 候选。没有通道的那端立刻发 `Hello`，
   有通道的那端正在先行阶段——`Hello` 必须被缓存并在进入 IPv4 阶段后回放，否则协商超时，
   **连 IPv4 直连也建不起来**（链路停在中继）。期望：两端仍升级到 IPv4 直连。这条钉住 §4.5 的陷阱 1。
   这条钉住 §4.5 的陷阱 1。
5. 环境不支持 IPv6 回环（`[::1]` 绑不上）时，这几条用例打印一行原因后直接返回，不算失败。

### 6.3 真机（发布前必须做）

| 场景 | 期望 |
|---|---|
| HOME-PC ↔ Xiaomi 14 Ultra（两端都有公网 IPv6） | 日志出现「找到 IPv6 直连路径」；`ping <对端虚拟 IP>` 是直连量级；详情页显示「直连（IPv6）」 |
| HOST-A ↔ 上面任一台（MINI 没有 IPv6） | 与今天完全一致：IPv4 池式打洞，`ping` 是 IPv4 直连量级 |
| 小米在蜂窝下切换基站 / 前缀变化 | 链路断开后自动经中继重连，并再次升级到 IPv6 直连 |
| HOME 的路由器 IPv6 防火墙保持默认（拦入站） | 仍然能 IPv6 直连（互探打开有状态防火墙） |
| 桌面端开着 Clash / sing-box 且开启 IPv6 TUN | IPv6 探测仍从物理网卡出去（主机路由生效） |
| 小米在蜂窝网络下 | 先量 IPv6 路径 MTU：≥ 1406 才能用上 IPv6 直连，否则应看到 WARN 后退回 IPv4 |
| 旧版客户端 ↔ 新版客户端 | 最多多 2 秒，之后 IPv4 直连照常建立 |

---

## 7. 风险与待验证项

| # | 风险 | 判断依据 | 对策 |
|---|---|---|---|
| 1 | Windows 防火墙的放行规则是否覆盖 IPv6 | 规则按程序放行、没带地址过滤（`firewall.rs` 的 `inbound_add_args`），应当两族都生效，但**没在真机上验过** | 真机验证项；不生效就给规则补 `IPv6` 版本 |
| 2 | 安卓上 IPv6 socket 经 `protect()` 后能否正常收发 | fd 钩子对每个新建 socket 都跑，`protect(fd)` 与地址族无关 | 真机验证项 |
| 3 | 路径 MTU 小于约 1406 的 IPv6 网络（部分蜂窝网、隧道、6rd） | IPv6 下线上最长约 1406 字节（§2）；全局上限 1340 不能再降——Windows 虚拟网卡的 MTU 下限 1280 决定了它 | 验证会超时并退回 IPv4，不停在中继上，记 WARN。**首版在这类网络上用不上 IPv6 直连**，真机验证时先量蜂窝网的 IPv6 路径 MTU |
| 4 | 蜂窝 / 家用路由器对入站 IPv6 是无状态丢弃 | 少见；绝大多数是有状态的 | 探测落空 → 2 秒后走 IPv4 |
| 5 | 代理 TUN 截走 IPv6 流量 | 与 IPv4 同一类问题 | §4.9 的主机路由 |
| 6 | HOME-PC 的操作系统不确定 | 若是 Linux，`firewall.rs` 是空实现，靠系统自身的连接跟踪放行 | 真机验证时确认系统；Linux 的主机路由命令一并实现 |
| 7 | 与旧客户端共存时每条链路多等 2 秒 | 链路已在 中继上可用 | 接受；全部升级后消失 |
| 8 | 对端临时地址在会话中途轮换 | 新地址不在精确改写表里，也不在对端 IP 集合的快照里 | 数据包靠 §4.6 的 /64 前缀兜底；探测阶段遇到就退回 IPv4；仍不通则走现有的断线重连 |

---

## 8. 留给实施者决定的事

- `link/v6.rs` 里结构体与函数的命名、字段拆分；`upgrade::run` 用枚举还是几个函数表达三个阶段。
- 单元测试与回环用例的命名（沿用仓库里中文测试名的惯例）和具体断言。
- `V6_PHASE` / `V6_PROBE_INTERVAL` / `MAX_V6_CANDIDATES` 放在哪个模块（建议 `link/v6.rs`）。
- `host-routes.json` 的读写兼容具体怎么写（只要新旧两种格式都能读）。
- 各平台路由命令的参数细节，以能过单测的固定样例为准。

---

## 9. 我替你做的选择（请过目）

1. **IPv6 和 IPv4 都能通时优先 IPv6**——所以做成「先行」而不是「并行」。
2. **先行阶段 2 秒**——覆盖两端升级任务启动的时间差和一次重传，又短到用户感知不到。
3. **界面只在设备详情页标地址族**，设备列表的标签不变。
4. **IPv6 通道绑通配地址、候选报全部公网地址**，而不是绑某一个地址：省掉「地址变了要重建通道」
   的一整套逻辑，代价是要加 /64 前缀兜底（§4.6）。
5. **不加能力标志**：兼容性完全靠候选地址，服务端一行不用改。
6. **验证没过就退回 IPv4 流程**，而不是停在中继：探测包能过、大数据过不去，多半是 MTU，
   IPv4 路径可能完全正常。
7. **只有收到回应才算 IPv6 命中，凑不齐就作废**：比 IPv4 流程的「收到探测也算命中」严格，
   单向可达的路径 2 秒内就退回，不会白等 8 秒验证超时。
8. **采样等待与先行阶段重叠**：发 `Hello` 之前的最坏等待仍是 4 秒。

---

## 附：改动文件清单

```text
crates/meshlink-core/
├── Cargo.toml                            # 加 socket2（锁文件里已有）
├── candidate.rs                          # 双族端口、IPv6 可用性、上限
├── quic.rs                               # probe_keys 算 v6_round
├── link/
│   ├── board.rs                          # enable_ipv6、常驻通道、地址族守卫、/64 前缀兜底
│   ├── probe.rs                          # Keys.v6_round
│   ├── v6.rs                             # 新：V6Probe 状态机
│   ├── upgrade.rs                        # 三个阶段、消息缓存回放、退出条件
│   ├── manager.rs                        # ManagerConfig 新字段、register()、ProbeVerifier、dial_targets_of、PathState.via
│   └── mod.rs                            # 声明 v6 模块
├── router/                               # physical_gateway_v6、IPv6 主机路由（windows / unix 各一份）
└── tests/mesh_loopback.rs                # 回环端到端用例
crates/meshlink-daemon/src/
├── app.rs                                # bind_v6、Device.path_family
├── routing.rs                            # desired_host_routes_v6
└── online.rs                             # IPv6 主机路由的下发与回收、host-routes.json 新格式
apps/android/src-tauri/src/state.rs       # bind_v6
packages/ui/src/
├── api/types.ts                          # path_family
└── pages/DeviceDetailPage.vue            # 链路一行标地址族
docs/architecture.md、docs/HANDOFF.md      # 补 IPv6 直连一节与踩坑记录
```
