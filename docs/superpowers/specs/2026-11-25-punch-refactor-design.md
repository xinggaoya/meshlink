# 打洞模块重构设计（参考 MiniRTC 的分层）

> 日期：2026-11-25　范围：`crates/meshlink-core/src/link/` 下的打洞与 NAT 画像
> （`punch*`、`control`、`sampler`、`stun.rs`，新增 `nat`），外加守护进程 / 安卓端的 STUN 配置接线与文档。
> **线上报文格式、服务端、IPv6 直连路径一行不改；与已部署的旧版对端（MINI、安卓 APK）照常互通。**
> 状态：待评审

> 这份设计按你的要求跳过了逐项讨论、直接成文。§4 的每一条取舍都是**我的判断**，
> 读的时候重点看那一节；不认可的直接划掉，我改。

---

## 1. 背景与目标

### 1.1 现状（已核实的代码事实，基于 `b84ee43`）

| 事实 | 出处 | 影响 |
|---|---|---|
| 打洞是一个千行状态机：协商、开通道、探测调度、命中判定全在 `Punch` 里 | `link/punch.rs`（1049 行，`Punch` 有 43 个字段） | 协商与调度的时序只能靠整套仿真测试间接覆盖，改一处要读完全文 |
| **公共 STUN 在生产环境没跑**：`stun::DEFAULT_SERVERS` 全是域名，守护进程与安卓端用 `parse::<SocketAddr>()` 去转，全部失败 → 列表为空 → 采样器直接返回 | `meshlink-daemon/src/app.rs:1056`、`apps/android/src-tauri/src/state.rs:873`、`link/sampler.rs` 的 `spawn` | NAT 画像只有会合服务器的 2 个端口；端口预测要 3 个样本才采信步长，于是永远退回「邻位」 |
| 端口预测的样本顺序是反的：`pack_samples` 按「最新在前」排，预测器把第一条当成最早分配的 | `link/control.rs` 的 `pack_samples`、`link/punch.rs` 的 `PortPredictor` | 线性分配的 NAT 上步长方向推反，预测打到已经用过的端口 |
| 预算没有上下限：Hello 里的 `Budget` 解出来就认 | `link/control.rs` 的 `Dec::budget` | 对端报 `pool_size = 65535` 时会真去开这么多通道（最后被交换板上限拦住，日志是一串失败） |
| 没有跨链路的预算：每条链路各开 128 条通道、各 128 pps | `link/punch.rs`、`link/board.rs` 的 `MAX_LANES = 512` | 多台设备同时上线时互相抢通道，后到的链路开不满、成功率下降 |
| 协商 5 秒超时后，这条链路就留在中继，直到重连 | `NEGOTIATE_TIMEOUT`、`upgrade::run` 的一次性窗口 | 2026-11-25 07:22 重启后，MINI 那条边协商 5 秒超时，一直走中继，14 分钟后重连才直连。对端只是起得晚的话，多等一会儿就能救回来 |
| 打洞结束只有一句原因，没有收发计数 | `link/upgrade.rs` 的 `打洞结束：{reason}` | 现场分不清「包没到对端」还是「对端没回」 |

### 1.2 目标

1. **按职责拆分**：NAT 分析 / 定方案 / 共享预算 / 协商 / 调度 / 运行时，各管各的，每块有自己的单测。
2. **NAT 画像做实**：公共 STUN 真正参与；认得出「线性分配 / 乱跳」；预测按分配顺序推。
3. **多链路并发有度**：池式打洞按设备限流，不再互相抢通道。
4. **协商耐等**：对端起得晚不再 5 秒放弃（窗口内一直等）。
5. **可诊断**：结束日志带收发计数，一行看出去向。

### 1.3 非目标

- 「两端都是对称 NAT」的直连（本机 ↔ 安卓）——另议。
- 更大范围的整体重构——另议。
- 线上报文格式（升级控制流的消息、探测报文、会合报文）与服务端。
- IPv6 直连路径（`link/v6.rs`、切换与验证 `SwitchCoord`）。
- 升级窗口（30 秒）过后再试、借对端中转、NAT **过滤**行为的分类。

### 1.4 反目标（做成了也算失败）

- 与旧版对端出现任何互通性回退（新消息类型会让旧端断开控制流）。
- 现有仿真（`link/punch/tests.rs`）与回环（`tests/mesh_loopback.rs`）用例的语义变化。
- 为了分层而分层：拆出来的每块都得有它自己兜得住的测试，否则不拆。
- 新增第三方 crate。

---

## 2. 与参考实现（MiniRTC `mcp` 分支）的对照

| MiniRTC | meshlink 现状 | 本次 |
|---|---|---|
| `nat_traversal.h`：`AnalyzeNatMappings`（映射行为 + 端口模式 + 步长）、`RemotePortPredictor` | `stun::classify` 只分稳定 / 依赖；预测器已移植 | 独立成 `link/nat.rs`，补端口模式，预测按分配顺序（§3.2） |
| 多 STUN 采集（libnice 补丁 `multi_stun`，最多 8 个端点，带序号） | 公共 STUN 没跑（域名解析不了） | 采样器自己解析域名，启动时连发一轮（§3.3） |
| `punch_scheduler.cpp` 的 `MakePunchPlan`：预算逐项取小，剩余时间不够就不打 | 已有（`control::make_plan`） | 不动 |
| `punch_config.cpp` 的 `Validate()` | 无 | `Budget::is_valid`（§3.4） |
| `punch_budget.cpp`：进程级名额（最多 2 轮同时进行）+ 共享限速、回应优先 | 无 | 每台设备一个 `SharedBudget`：**池一侧**最多 2 轮同时进行（§3.6）；共享限速不做 |
| `punch_coordinator.cpp`：纯协商状态机；等对端 Hello 一直等到窗口尽头 | 协商揉在 `Punch` 里，5 秒超时 | 拆成 `negotiate.rs`，等待按窗口算（§3.7） |
| 控制消息走媒体路径：HMAC、重放窗口、超时重传、HELLO 摘要绑定 | 控制走 QUIC 流，可靠、有序、已认证 | **不移植**（§4） |
| `punch_runtime.cpp`：池收到回执才提升套接字，再交给 ICE 检查确认 | `Event::Punched` → 切换 → 12 KB 验证 | 不动 |
| 日志 `ICE STUN sample: … port_pattern=… step=…` | 无端口模式 | 方案日志与结束日志补齐（§3.9） |

---

## 3. 设计

### 3.1 模块结构

```text
crates/meshlink-core/src/
  stun.rs                 STUN 编解码 + MappingSample / MappingBehavior（对外路径不变）
  link/
    nat.rs        【新】NAT 分析：Observed（带分配序号）、analyze、PortPredictor、sample_ports
    control.rs            升级控制流的消息、定方案、编解码、流（补预算校验）
    sampler.rs            STUN 采样：解析域名、启动连发、按分配顺序出样本
    punch/
      mod.rs      【原 punch.rs】运行时 Punch：把下面几块接起来
      negotiate.rs【新】纯协商状态机
      schedule.rs 【新】纯探测调度（令牌桶、轮转、换轮、截止）
      targets.rs  【新】探测目标的选择（普通 / 池 / 预测端口 / 对端 IP）
      ports.rs    【新】锚点每一轮喷哪些端口
      budget.rs   【新】共享预算（并发租约）
      tests.rs             仿真测试（现有用例的断言全部保留）
```

**`Punch` 对 `upgrade.rs` 的接口不变**：`Step`、`Event`、各方法签名照旧，只有 `Punch::new`
多一个共享预算参数。`upgrade.rs` 只改三处：结束日志、画像样本的类型、传共享预算。
`punch` 的子模块一律 `pub(crate)`，不新增对外 API；`link::nat` 公开（`Sampler` 的返回类型要用）。

### 3.2 NAT 画像：分配顺序、端口模式、预测

**分配顺序要显式记。** 步长是否有意义，取决于样本是不是按「NAT 先后分配」的顺序排的。
样本的 `at` 是**最近一次**看到的时间（会合服务器每 500 ms 刷新一次），拿它排序得不到分配顺序。

- `nat::Observed { sample: MappingSample, seq: u32 }`：`seq` 在**第一次**看到某个目的地时从全局计数器取，
  之后同一目的地只更新映射与时间、`seq` 不变。
- 两个采样来源都产出 `Observed`：会合服务器的 `/Y`（`Rendezvous`）与公共 STUN（`Sampler`）。
- 合成画像（`nat::profile_samples`）按 `seq` 升序，所以**本地样本 = 分配先后**。
- 报给对端时 `Hello.samples` **按这个顺序原样放**（`pack_samples` 不再倒序）。
  接收方把 `Hello` 里的顺序当作对端的分配顺序。

**端口模式**（`nat::analyze`，对应 `AnalyzeNatMappings`）：

| 条件 | `pattern` |
|---|---|
| 稳定映射 | `Stable` |
| 依赖映射，但各样本的公网 IP 不一样，或样本少于 3 个 | `Unknown` |
| 依赖映射，相邻端口差全相等、不为 0、绝对值 ≤ 1024 | `Linear(step)` |
| 其余 | `Irregular` |

映射行为的判定规则（至少两个不同目的地的未过期样本）**不变**，`stun::classify` 保留，
`control::behavior` 改走 `nat::analyze`，两者结论必须一致（有测试钉住）。

**预测**（`nat::PortPredictor`，即 `RemotePortPredictor`，逻辑不变）：

* 步长只在 ≥ 3 个样本、相邻差一致、`|step| ≤ 64` 时采信；
* 没有可信步长就在**最新**观测端口的邻位试（+1、−1、+2、−2 …）；
* 每次观测最多 8 个、总共最多 32 个；不含已观测的端口；
* 只用**公网 IPv4** 的样本。

修掉的 bug：样本现在按分配顺序进预测器，线性分配时预测落在**尚未分配**的端口上。

**兼容性**：旧版对端发来的 `Hello` 仍是「最新在前」，新端可能把顺序读错——最坏情况是把
乱跳误读成线性，白试几十个端口（预算的 3%），不影响正确性。

### 3.3 采样：域名解析、启动连发

- `ManagerConfig.stun` 从 `Vec<SocketAddr>` 改成 `Vec<String>`（`host:port`，`host` 可以是域名；没写端口按 3478）。
  守护进程与安卓端把 `stun::DEFAULT_SERVERS` 原样传进去。
- `sampler::spawn` 自己解析：字面地址直接用；域名走 `tokio::net::lookup_host`，单个限时 3 秒，
  每 5 分钟重解一次。解析不出 / 超时的只记一条 INFO，采样器照常跑剩下的。
- **启动时连发一轮**：对每个可用目的地各问一次，间隔 50 ms。样本要挨得近才看得出步长
  （顺序分配的 NAT 每建一条映射计数器就走一格）。之后回到原来的慢节奏（每 2 秒问一个）。
- `Sampler::samples()` 按 `seq` 返回 `Vec<nat::Observed>`。
- CLI 的 `--stun` 同样接受域名。

### 3.4 方案：预算校验、日志

- `Budget::is_valid`（对应 `Validate()`）：`pool_size` 1–128、`target_port_count` 1–1024、
  `probe_pps` 1–200、`burst_packets` 1–8、`pool_probe_rounds` 1–3、`round_duration_ms` 1–15000、
  `finish_reserve_ms` 3000–15000、`probe_packet_budget` 1–1024、`retry_rounds` 0–3。
- 收到的 `Hello` 预算越界 → 不打（`ineligible`），记一条 INFO。旧版对端发的都是默认值，在范围内。
- CLI 给的越界值夹回范围（`Budget::clamped`），不报错。
- 方案日志带上端口模式：
  `打洞方案：池式打洞（拨号端 NAT：依赖映射（对称，端口步长 +2），接听端 NAT：稳定映射（锥形）；锚点是拨号端）`。

### 3.5 目标与端口选择

从 `Punch::adopt` / `pick_ports` 里原样搬出来，行为不变，只求可单测：

- `targets::Targets::build(plan, is_dialer, peer_hello, peer_public, peer_addrs)`：
  普通打洞的目标、池的探测目标（第一个已知目标重复「通道数」份）、预测端口、对端 IP、锚点跳过的端口。
- `ports::Ports`：锚点每一轮的端口集——先预测端口，再均匀无放回地随机补（`nat::sample_ports`），
  已试过的轮次间不重复，升序发；测试用的端口提示保留。

### 3.6 共享预算（并发租约）

`punch::budget::SharedBudget`，**每台设备一个**（`Manager` 持有，所有链路共用）：

- `acquire()` 拿一个 `Lease`（排进先来先得的队列），每个 tick 用 `lease.poll()` 问一次「轮到我了吗」；
- 同时进行的池式打洞最多 `MAX_ACTIVE_POOL_ROUNDS = 2` 轮 → 一台设备最多 256 条池通道、约 256 pps；
- `Lease` 析构即归还（升级任务被中止也不会漏名额）。

**只有池一侧申请名额。** 它才是开 128 条通道、发大头流量的那一侧；锚点只有一条通道。
如果两端都申请：A 链路的拨号端占着一个名额等对端就绪，而对端在等 B 链路占着的名额，
B 链路又反过来等 A——两边各拿一个名额互相等，直到窗口尽头。

拿不到名额的池一侧在窗口内一直等；过了「最晚开始时刻」（§3.7）就放弃，原因记 `budget`。
普通打洞不占名额、不受影响。

共享限速**不做**：每个轮次自带令牌桶，租约已经把并发的池式轮次压到 2 个。

### 3.7 协商：等待窗口、名额门控

协商拆成纯状态机 `negotiate::Negotiation`（`Phase = Hello | Preparing | Probing | Done`），
消息的收发与校验逻辑不变，只改两处**时间**：

| 状态 | 现在 | 改后 |
|---|---|---|
| `Hello`（等对端的 Hello / 方案） | 5 秒 | 等到**最晚开始时刻**：`deadline − finish_reserve − 3000 ms`（再晚方案也定不成） |
| `Preparing`，普通打洞（等 Ready / Start） | 5 秒 | 不变 |
| `Preparing`，池式打洞 | 5 秒 | 等到最晚开始时刻（对端可能在排队等名额） |

名额门控（池一侧）：方案定了先申请名额，**拿到才开通道**，开好了才发 `Ready`（接听端）/
`Start`（拨号端）。窗口内没拿到 → `budget`。

**Hello 不重发**：QUIC 流不会丢消息；重发还会和旧版拨号端竞态（§4）。

### 3.8 调度

`schedule::Schedule`（纯逻辑、时钟由调用方传入）承接现在 `tick_probing` / `tick_pool` /
`tick_basic` / `begin_round` 的全部行为：令牌桶（`probe_pps`、`burst_packets`）、
回应优先、排空阶段只发回应、池按通道轮 `pool_probe_rounds` 遍、锚点按端口升序、
验证失败的通道/端口不再碰、一轮到点换一批端口重试、预算用完结束、对端先进入下一轮时跟着换轮。
这些行为全部由现有仿真用例钉住，**一条都不改**（两个直接戳私有字段的用例，
断言原样搬到 `targets.rs` / `ports.rs` 的单测里）。

### 3.9 运行时与可观测性

`Punch` 收缩成「协商 + 调度 + 探测往来（`probe::Channel`）+ 命中/失败账本」的接线，
另加计数：

```text
打洞结束：exhausted（池式·锚点；发出探测 2080，收到对端探测 0，收到回应 0；直连 0 条；2 轮；通道 1 条）
```

- 发出探测 / 收到对端探测 / 收到回应 / 直连条数 / 轮数 / 通道数；
- 「本机 NAT」那行补一句提示：目的地只来自同一个 IP 时，结论可能偏乐观（§3.3 生效后就不常出现了）。

排查口径与 IPv6 那行一致：**收到对端探测 = 0** → 包没到对端；**> 0 但收到回应 = 0** → 对端没回。

### 3.10 兼容性清单

| 改动 | 对旧版对端的影响 |
|---|---|
| `Hello.samples` 改按分配顺序 | 无：旧端只拿第一条当代表地址、全体当探测目标，不依赖顺序 |
| 协商等待变长 | 无：旧端自己 5 秒超时后会发 `Cancel`，新端收到即止 |
| 池一侧拿到名额才发 `Ready` | 无：只是 `Ready` 可能晚几秒；旧端的 `Preparing` 5 秒超时照旧生效 |
| 预算越界不打 | 无：旧端发的都是默认值 |
| 不新增消息类型、不改字段 | 控制流照常（旧端认不出消息会断流） |

---

## 4. 关键取舍

| 取舍 | 选的 | 放弃的与原因 |
|---|---|---|
| 怎么拆 | **保留 meshlink 的报文与 `Step`/`Event` 接口，按 MiniRTC 的职责切分** | ① 原地打补丁：协商与调度的时序还是只能靠整套仿真覆盖，下次再改还得读千行。② 整体照搬 MiniRTC：控制面要搬到 UDP 上做 HMAC / 重传 / 重放窗口，而 QUIC 流已经可靠、有序、已认证，纯属多余，还会和已部署的对端不兼容 |
| 分配顺序怎么记 | **显式 `seq`（`nat::Observed`）** | 靠切片里的位置约定：两个采样来源合并时排不准（会合端口与 STUN 几乎同时起步） |
| `stun` 配置的类型 | **`Vec<String>`，采样器内解析** | 预解析成 IP：守护进程与安卓端建配置的地方是同步函数；常量里写死 IP：STUN 服务器的地址会变 |
| 共享预算的粒度 | **每台设备（`Manager`）一个** | 进程级单例：回环测试里多个 `Manager` 同进程，互相抢名额 |
| 谁申请名额 | **只有池一侧** | 两端都申请会互相等（§3.6） |
| 共享限速 | **不做** | 每轮自带令牌桶，租约已封顶；跨轮「回应优先」在 256 pps 下不会饿到 |
| Hello 重发 | **不做** | QUIC 流不丢消息；且经美国中继往返约 185 ms，200 ms 重发会和旧版拨号端竞态——它收到第二个 Hello 会重新定方案、换轮次编号，两端轮次对不上，整轮作废 |
| 协商等多久 | **窗口内一直等（Hello）；池式的 Preparing 也等到窗口** | 固定 5 秒：对端起得晚就白白丢一条本可以直连的链路 |
| `Hello` 的分配顺序怎么告诉对端 | **复用 `samples` 的排列顺序** | 加字段或加消息：旧端解不出来会断开控制流 |

---

## 5. 留给实施者的

- 各结构体内部字段的命名、私有辅助函数的切分。
- 日志的确切措辞（§3.4、§3.9 给了必须出现的信息与一条示例）。
- `Schedule` 内部把三种模式（普通 / 池 / 锚点）表达成一个枚举还是分开的结构。
- 仿真测试 `World` 为了新参数要加的构造辅助。

## 6. 验证

- 每个任务：`cargo test -p meshlink-core`，任务末尾跑全量质量门
  （`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`）。
- 涉及 `ManagerConfig` 的任务：`apps/desktop/src-tauri` 单独 `cargo check`；
  安卓端有 NDK 就跑 `pwsh scripts/build-android.ps1 -Target x86_64`，没有就在交付说明里标注。
- 全部完成后：`powershell -ExecutionPolicy Bypass -File scripts/smoke-test.ps1`（池式打洞那条必须过）。
- 真机：HOME ↔ MINI 在新版本上仍应 4 秒左右直连；日志里应出现带计数的「打洞结束」行。
