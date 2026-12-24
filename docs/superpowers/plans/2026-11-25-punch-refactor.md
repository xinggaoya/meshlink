# 打洞模块重构 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use subagent-driven-development (recommended) or executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 参照 MiniRTC 的分层，把 meshlink 的打洞模块拆成「NAT 分析 / 定方案 / 共享预算 / 协商 / 调度 / 运行时」六块，顺手修掉四个真问题（公共 STUN 没跑、预测方向反了、预算无校验、多链路抢通道），并让结束日志带收发计数。

**Architecture:** `link/punch.rs` 变成目录 `link/punch/`：`mod.rs` 里的 `Punch` 只负责接线（协商 + 调度 + 探测往来 + 命中/失败账本），对外给 `upgrade.rs` 的 `Step` / `Event` 接口不变。新拆出 `negotiate.rs`（纯协商状态机）、`schedule.rs`（纯探测调度）、`targets.rs` / `ports.rs`（目标与端口选择）、`budget.rs`（每台设备一个的并发租约）；NAT 分析（端口模式、带分配序号的观测、端口预测）独立成 `link/nat.rs`。线上报文格式与服务端一行不改。

**Tech Stack:** Rust 2021、tokio（`tokio::net::lookup_host` 做 STUN 域名解析）、rand 0.8、tracing。不新增第三方 crate。

**Spec:** `docs/superpowers/specs/2026-11-25-punch-refactor-design.md`

> 状态：**待评审**。行号基于 `main` 的 `b84ee43`（`git status` 干净）。
> 开工前用 using-git-worktrees 技能开隔离工作区。

## Global Constraints

- **线上报文格式一行不改**：`control::encode` / `decode` 的字节布局、`link/probe.rs` 的探测报文、会合报文 `/R4` `/Y` `/P`。不新增消息类型（旧版对端认不出的消息会让它断开控制流）。
- **`Punch` 对 `upgrade.rs` 的接口不变**：`Step`、`Event` 与各公开方法签名照旧；唯一例外是 `Punch::new` 末尾多一个 `Arc<SharedBudget>` 参数（Task 6）。
- **现有仿真用例（`link/punch/tests.rs`）与回环用例（`tests/mesh_loopback.rs`）的断言不变**。HANDOFF §4.5 的每一条都必须继续成立，尤其是：13/14（直连后不关备用通道、两条链路的通道都武装）、19（回应从收到探测的那条通道发回）、20（验证失败的路径彻底不理）、25/26（地址翻译两端都做、断链撤改道）、34/35（协商消息缓存回放、命中即登记改写）。
- 常量：`nat::PORT_LO = 1024`、`nat::PORT_HI = 65535`、`nat::LINEAR_STEP_LIMIT = 1024`、`PortPredictor::MAX_PREDICTIONS = 32`、预测采信步长 `|step| ≤ 64`；`punch::budget::MAX_ACTIVE_POOL_ROUNDS = 2`；`NEGOTIATE_TIMEOUT = 5 s`（只管普通打洞的 `Preparing`）；采样器 `RESOLVE_TIMEOUT = 3 s`、`RESOLVE_INTERVAL = 5 min`、`BURST_GAP = 50 ms`、`INTERVAL = 2 s`、`TIMEOUT = 2 s`。
- `Punch` 的子模块一律私有（`mod negotiate;` + `pub(crate)` 项），不新增对外 API；`link::nat` 是 `pub mod`。
- 代码注释、日志、测试名用简体中文；提交信息 Conventional Commits：`refactor(core): …` / `fix(core): …` / `feat(core): …` / `docs: …`。
- 每个任务结束跑：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`，三条都必须零告警全绿。
- 动到 `ManagerConfig` 或 `Manager` 字段的任务（Task 2、6）：`apps/desktop/src-tauri` 里单独 `cargo check`；安卓端有 NDK 就跑 `pwsh scripts/build-android.ps1 -Target x86_64`，没有就在交付说明里写明「安卓端未单独编译验证」。
- 不新增第三方 crate；不为测试放宽任何校验。

## 文件结构

| 文件 | 职责 | 任务 |
|---|---|---|
| `crates/meshlink-core/src/link/nat.rs` | **新建**。NAT 分析：`Observed`（带分配序号的观测）、`analyze`（映射行为 + 端口模式）、`PortPredictor`、`sample_ports` | 1 |
| `crates/meshlink-core/src/link/control.rs` | 消息、定方案、编解码、流。改：样本顺序、预算校验、`latest_start` | 1、3、6 |
| `crates/meshlink-core/src/link/sampler.rs` | STUN 采样。改：解析域名、启动连发、按分配顺序出样本 | 2 |
| `crates/meshlink-core/src/link/punch/mod.rs` | 由 `punch.rs` 改名。`Punch` 运行时：接线 + `probe::Channel` + 账本 + 统计 | 1、3–8 |
| `crates/meshlink-core/src/link/punch/targets.rs` | **新建**。探测目标的选择 | 4 |
| `crates/meshlink-core/src/link/punch/ports.rs` | **新建**。锚点每一轮喷哪些端口 | 4 |
| `crates/meshlink-core/src/link/punch/negotiate.rs` | **新建**。纯协商状态机 | 5、6 |
| `crates/meshlink-core/src/link/punch/budget.rs` | **新建**。共享预算（并发租约） | 6 |
| `crates/meshlink-core/src/link/punch/schedule.rs` | **新建**。纯探测调度 | 7 |
| `crates/meshlink-core/src/link/punch/tests.rs` | 仿真测试：迁移用例、补夹具能力、新增用例 | 1、3、4、5、6、8 |
| `crates/meshlink-core/src/link/manager.rs` | 接线：`ManagerConfig.stun` 类型、画像通道类型、`Manager.shared` | 2、6 |
| `crates/meshlink-core/src/link/upgrade.rs` | 接线：`UpgradeCtx` 字段、结束日志、画像合成 | 2、6、8 |
| `crates/meshlink-core/src/cli.rs` | `--stun` 接受域名；预算夹回范围 | 2、3 |
| `crates/meshlink-daemon/src/app.rs`、`apps/android/src-tauri/src/state.rs` | 把 `stun::DEFAULT_SERVERS` 原样传进配置 | 2 |
| `docs/architecture.md`、`docs/HANDOFF.md`、`README.md` | 文档同步 | 9 |

## Review Focus

规格书隐含、但最容易咬到使用者的五种情况；每条都有测试钉在负责它的任务里：

1. **旧版对端发来的 `Hello` 仍是「最新在前」**——新端可能把乱跳误读成线性。预期：不崩、不越界，预测照旧不超过 32 个、不含已观测端口。→ Task 1「预测有上限_不含已观测端口」。
2. **DNS 卡住或被墙**（飞行模式、企业网）——采样器不能拖住管理器启动，更不能让字面地址陪着等。预期：字面地址立刻采，域名各限时 3 秒、并发解析。→ Task 2「字面地址不用等域名_解析不出的只记一条日志」。
3. **对端报一个越界的预算**（`pool_size = 65535`）——不能真去开这么多通道。预期：这一轮不打，原因 `ineligible`，一条通道都不开。→ Task 3「对端的预算越界就不打」。
4. **名额被占着不还**（链路卡死、升级任务被中止）——等待方不能永远等。预期：窗口内放弃并报 `budget`；句柄析构即归还。→ Task 6「等不到共享预算就放弃」「句柄销毁就归还」。
5. **窗口只剩一点时才协商完**——不能挤占收尾时间。预期：到了「最晚开始时刻」就收手，报 `negotiation-timeout`。→ Task 6「窗口快用完时不再等对端」。

---

### Task 1：NAT 分析层 `link/nat.rs`

**Files:**
- Create: `crates/meshlink-core/src/link/nat.rs`
- Modify: `crates/meshlink-core/src/link/mod.rs`（声明 `pub mod nat;`，顶部示意图加一行）
- Modify: `crates/meshlink-core/src/link/punch.rs:60-168`（删掉 `PortPredictor`）、`punch.rs:747-771`（`predict_observations`）、`punch.rs:700-745`（`pick_ports` 改用 `nat::PORT_LO` / `nat::PORT_HI`）
- Modify: `crates/meshlink-core/src/link/punch/tests.rs:426-475`（四个预测器用例迁到 `nat.rs`）
- Modify: `crates/meshlink-core/src/link/control.rs:210-215`（`behavior`）、`control.rs:322-350`（`pack_samples`）、`control.rs:972-993`（`采样打包` 用例）

**Interfaces:**
- Consumes: `stun::MappingSample { server, mapped, at }`、`stun::MappingBehavior`、`control::Hello { samples, public, .. }`。
- Produces:
  - `pub struct Observed { pub sample: stun::MappingSample, pub seq: u32 }`；`Observed::new(server: SocketAddr, mapped: SocketAddr, at: Instant) -> Self`（`seq` 取自全局递增计数器）；`Observed::note(&mut self, mapped: SocketAddr, at: Instant)`（同一目的地再次看到：只更新映射与时间，`seq` 不变）。
  - `pub fn samples_of(obs: &[Observed]) -> Vec<stun::MappingSample>`（保持输入顺序）。
  - `pub fn profile_samples(rendezvous: &[Observed], stun: &[Observed]) -> Vec<stun::MappingSample>`：按目的地去重（会合的优先），**按 `seq` 升序**（`seq` 相同保持输入顺序）。
  - `pub enum PortPattern { Unknown, Stable, Linear(i32), Irregular }`；`pub struct Analysis { pub mapping: stun::MappingBehavior, pub pattern: PortPattern, pub samples: usize, pub distinct_ips: usize }`。
  - `pub fn analyze(samples: &[stun::MappingSample], now: Instant) -> Analysis`：**把输入顺序当分配顺序**；同一目的地只留一条（位置取第一次出现处，映射取最新），过期的丢弃。
  - `pub fn describe(analysis: &Analysis) -> String`。
  - `pub fn observations(hello: &control::Hello, peer_public: Option<SocketAddr>) -> Vec<u16>`：对端公网 IPv4 的映射端口，**按 `Hello` 里的顺序**，去重，最后补 `hello.public`、`peer_public`。
  - `pub fn sample_ports(count: usize, exclude: &HashSet<u16>) -> Vec<u16>`：`PORT_LO..=PORT_HI` 里均匀、无放回地取 `count` 个，升序返回。
  - `pub struct PortPredictor`：`MAX_PREDICTIONS = 32`、`new()`、`observe(&mut self, port: u16) -> Vec<u16>`、`predictions(&self) -> usize`、`predict(ports: impl IntoIterator<Item = u16>) -> Vec<u16>`。逻辑照搬现在的实现。
  - `pub const PORT_LO: u16 = 1024; pub const PORT_HI: u16 = 65535; pub const LINEAR_STEP_LIMIT: i32 = 1024;`

- [ ] **Step 1：在 `nat.rs` 写失败测试**

  辅助函数：`fn sample(server: [u8; 4], port: u16, at: Instant) -> MappingSample`（`mapped` 固定是 `203.0.113.9:{port}`）。

  ```rust
  #[test] fn 线性分配能认出步长() {
      // 按「分配先后」给：40000、40002、40004
      assert_eq!(analyze(&s, now), Analysis { mapping: Dependent, pattern: Linear(2), samples: 3, distinct_ips: 3 });
  }
  #[test] fn 步长不一致或太大都算乱跳() {
      // [40000, 40010, 40030] → Irregular；[40000, 41500, 43000] → Irregular（步长 1500 > 1024）
  }
  #[test] fn 样本不足三个或公网_ip不同看不出模式() {
      // 两个样本 → pattern Unknown；三个样本但 mapped 的 IP 各不相同 → pattern Unknown
  }
  #[test] fn 稳定映射的模式就是稳定()          // 三个目的地同一端口 → (Stable, Stable)
  #[test] fn 过期和重复目的地的样本不参与() {
      // a→100、a→200（更新）、b→300、c→400（已过期）→ samples == 2，a 留下的是 200
  }
  #[test] fn 描述里带端口模式() {
      assert_eq!(describe(&(Dependent, Linear(2), ..)), "依赖映射（对称，端口步长 +2）");
      assert_eq!(describe(&(Dependent, Irregular, ..)), "依赖映射（对称，端口乱跳）");
      assert_eq!(describe(&(Dependent, Unknown, ..)), "依赖映射（对称）");
      assert_eq!(describe(&(Stable, Stable, ..)), "稳定映射（锥形）");
  }
  #[test] fn 与_stun_classify_结论一致() {
      // 对上面每一组样本：analyze(s, now).mapping == stun::classify(s, now, stun::MAX_AGE)
  }
  #[test] fn 观测按分配先后合成画像() {
      // 会合：A(seq 1)、D(seq 7)；STUN：A'（与 A 同目的地、映射不同，seq 2）、B(seq 3)、C(seq 4)
      // profile_samples 的顺序是 A、B、C、D，且 A 的映射取会合那一份
  }
  #[test] fn 预测往前推_不回头() {
      // 这是上一轮提交里的 bug：样本按「最新在前」喂进去，第三个样本算出的步长是 −2，
      // 预测落在 39998、39996 —— 已经用过的端口上
      let predicted = PortPredictor::predict([40000, 40002, 40004]);
      assert!(predicted.contains(&40006) && predicted.contains(&40008), "按步长 +2 往后推：{predicted:?}");
      assert!(!predicted.contains(&39998) && !predicted.contains(&39996), "不该往回预测：{predicted:?}");
  }
  #[test] fn 两个样本时试最新端口的邻位()       // predict([40000, 40010]) 含 40011、40009
  #[test] fn 步长太大不采信()                   // predict([40000, 41500, 43000]) 不含 44500
  #[test] fn 预测有上限_不含已观测端口() {
      // 8 个观测、间隔 100：predicted.len() <= 32，且没有一个落在观测集合里
  }
  #[test] fn 采样不重复_避开排除项_升序() {
      let exclude: HashSet<u16> = (2000..2100).chain(60000..60001).collect();
      let ports = sample_ports(1000, &exclude);
      assert_eq!(ports.len(), 1000);
      assert!(ports.windows(2).all(|w| w[0] < w[1]), "严格升序 = 没有重复");
      assert!(ports.iter().all(|p| (PORT_LO..=PORT_HI).contains(p) && !exclude.contains(p)));
  }
  ```

- [ ] **Step 2：跑测试确认失败**

  Run: `cargo test -p meshlink-core --lib link::nat`
  Expected: 编译失败（`could not find nat in link`）。

- [ ] **Step 3：实现 `nat.rs`**

  `analyze` 的去重规则与 `stun::classify` 相同（按 `server` 找、只认 `MAX_AGE` 内的），之后：全部 `mapped` 相等 → `Stable`；否则 `Dependent`，再按规格书 §3.2 的表定 `pattern`。`sample_ports` 用部分 Fisher–Yates：对候选数组只洗前 `count` 个（`rng.gen_range(i..len)` 后 `swap`），再截断、排序。

- [ ] **Step 4：跑测试确认通过**

  Run: `cargo test -p meshlink-core --lib link::nat`
  Expected: 全部 PASS。

- [ ] **Step 5：替换 `punch.rs` 里的旧实现**

  - 删掉 `PortPredictor` 与 `predict_observations`；`adopt` 里改成 `self.predicted_ports = PortPredictor::predict(nat::observations(peer_hello, self.peer_public));`。
  - 删掉本地的 `PORT_LO` / `PORT_HI`，`pick_ports` 改用 `nat::PORT_LO` / `nat::PORT_HI`。
  - `tests.rs` 的四个预测器用例迁到 `nat.rs`（断言原样；「两个样本试邻位」那条按 Step 1 的新名字保留）。

- [ ] **Step 6：`pack_samples` 改成保持输入顺序，`behavior` 改走 `nat::analyze`**

  - `control::pack_samples`：不再 `sort_by_key(Reverse(at))`；同一目的地留最新的，位置取第一次出现处。
  - `control::behavior(hello, now)`：由 `hello.samples` 还原出 `MappingSample`（`at = now − age_ms`），返回 `nat::analyze(..).mapping`。
  - `control.rs` 的用例改名「采样打包_保持输入顺序_每个目的地留最新_过期剔除」：输入 `a(9000ms)→100、a(1000ms)→200、b(500ms)→200、b(40s)→999`，断言长度 2、`packed[0].server == a`、`packed[0].mapped.port() == 200`、`packed[1].server == b`。

- [ ] **Step 7：跑全量并提交**

  Run: `cargo test -p meshlink-core`，然后 Global Constraints 的三条质量门。
  Expected: 全绿。

  ```bash
  git add crates/meshlink-core/src/link/nat.rs crates/meshlink-core/src/link/mod.rs crates/meshlink-core/src/link/punch.rs crates/meshlink-core/src/link/punch/tests.rs crates/meshlink-core/src/link/control.rs
  git commit -m "refactor(core): NAT 分析独立成模块，端口预测按分配顺序"
  ```

---

### Task 2：让公共 STUN 真正参与画像

**Files:**
- Modify: `crates/meshlink-core/src/link/sampler.rs`（任务体整体改写）
- Modify: `crates/meshlink-core/src/stun.rs`（加 `#[cfg(test)] pub(crate) fn mapping_response`，既有测试的 `response` 辅助函数改用它）
- Modify: `crates/meshlink-core/src/link/manager.rs:147`（`stun` 类型）、`:654-656`、`:742`、`:747`、`:1582-1597`、`:1888-1923`（`Rendezvous` / `Mapping`）、`:2055-2090`（`/Y` 处理）、`:2819-2863`（测试）
- Modify: `crates/meshlink-core/src/link/upgrade.rs:122`（`UpgradeCtx.profile_rx`）、`:783-797`（`start_punch` 合成画像）
- Modify: `crates/meshlink-core/src/cli.rs:120-133`、新增 `#[cfg(test)] mod tests`
- Modify: `crates/meshlink-daemon/src/app.rs:1056-1059`、`apps/android/src-tauri/src/state.rs:876-879`

**Interfaces:**
- Consumes: Task 1 的 `nat::Observed`、`nat::samples_of`、`nat::profile_samples`；`board::StunReply { txid, server, mapped }`。
- Produces:
  - `ManagerConfig.stun: Vec<String>`（每项 `host:port`，`host` 可以是域名；没写端口按 3478）。
  - `pub enum sampler::Endpoint { Addr(SocketAddr), Host { host: String, port: u16 } }`；`pub fn sampler::parse_endpoint(spec: &str) -> Option<Endpoint>`。
  - `pub fn sampler::spawn(board: Arc<Switchboard>, endpoints: Vec<String>, inbox: mpsc::Receiver<StunReply>) -> Sampler`。
  - `Sampler::samples(&self) -> Vec<nat::Observed>`（按 `seq` 升序）；`behavior()`、`ready()` 不变。
  - `Manager.profile_tx / profile_rx` 与 `UpgradeCtx.profile_rx`：`watch::Sender/Receiver<Vec<nat::Observed>>`。
  - `CommonArgs::stun_servers(&self) -> Result<Vec<String>>`。

- [ ] **Step 1：写失败测试**

  `sampler.rs`：

  ```rust
  #[test] fn 端点既可以是字面地址也可以是域名() {
      assert_eq!(parse_endpoint("1.2.3.4:3478"), Some(Endpoint::Addr("1.2.3.4:3478".parse().unwrap())));
      assert_eq!(parse_endpoint("[::1]:3478"), Some(Endpoint::Addr("[::1]:3478".parse().unwrap())));
      assert_eq!(parse_endpoint("stun.qq.com"), Some(Endpoint::Host { host: "stun.qq.com".into(), port: 3478 }));
      assert_eq!(parse_endpoint("stun.l.google.com:19302"), Some(Endpoint::Host { host: "stun.l.google.com".into(), port: 19302 }));
      for bad in ["", "a b", "a.com:0", "a.com:99999", "a.com:x"] { assert_eq!(parse_endpoint(bad), None, "{bad:?}"); }
  }

  #[tokio::test] async fn 字面地址不用等域名_解析不出的只记一条日志() {
      // 两个假 STUN 服务器（127.0.0.1 上），收到 Binding 请求就回 XOR-MAPPED-ADDRESS
      // spawn(board, vec!["does-not-exist.invalid.:3478".into(), "<字面地址 1>", "<字面地址 2>"], inbox.stun)
      // 1 秒内：samples 里正好是那两个字面地址（启动连发），且都带 seq > 0；那个域名从不出现
      assert_eq!(sampler.behavior(), MappingBehavior::Stable);   // 两个假服务器回同一个映射 → 两个样本都到了
  }
  ```

  `cli.rs`：

  ```rust
  #[test] fn stun_参数接受域名_也接受字面地址() {
      // 默认：stun::DEFAULT_SERVERS 原样；"-"：空；"a.com,2.2.2.2:3478"：["a.com:3478", "2.2.2.2:3478"]
      // "a.com:99999"：Err
  }
  ```

  `manager.rs` 既有用例「映射没变时也刷新_nat_画像」：`samples[0].at` → `samples[0].sample.at`；`stun::classify(&samples, ..)` → `stun::classify(&nat::samples_of(&samples), ..)`；加一句 `assert!(samples[0].seq < samples[1].seq, "分配先后要记下来")`。

- [ ] **Step 2：跑测试确认失败**

  Run: `cargo test -p meshlink-core --lib link::sampler`
  Expected: 编译失败（`parse_endpoint`、`Endpoint` 不存在）。

- [ ] **Step 3：实现采样器**

  `State { entries: Vec<Observed>, pending: HashMap<[u8; 12], Instant> }`。任务体：
  1. 字面地址立刻启动连发（每个目的地一条 Binding 请求，间隔 `BURST_GAP`）；域名用 `tokio::spawn` 各起一个解析任务（`tokio::time::timeout(RESOLVE_TIMEOUT, tokio::net::lookup_host((host, port)))`，取第一个 IPv4），解析完补发一轮；失败的记一条 INFO（`STUN 服务器 {spec} 解析不出地址`）。
  2. 之后慢速轮询：每 `INTERVAL` 问下一个目的地；每 `RESOLVE_INTERVAL` 重解一次域名。
  3. 收到回应：按 `reply.server` 找条目 → `note(reply.mapped, now)`；没有就 `Observed::new(..)` 推进去。

  `stun::mapping_response(txid, mapped) -> Vec<u8>`：造一个带 `XOR-MAPPED-ADDRESS` 的 Binding Success 响应。

- [ ] **Step 4：改类型与接线**

  - `ManagerConfig.stun` → `Vec<String>`；文档注释写明「`host:port`，可以是域名」。
  - `Rendezvous.mappings: Vec<nat::Observed>`，删掉 `Mapping`；`/Y` 处理：找到同目的地就先比较再 `note`，否则 `Observed::new` 推入；`profile_tx` 发 `self.mappings.clone()`。
  - `profile_tx` / `profile_rx`（`Manager`、`UpgradeCtx`、`test_rendezvous` 相关处）类型换成 `Vec<nat::Observed>`。
  - `start_punch`：`let mut samples = nat::profile_samples(&profile_rx.borrow(), &sampler.samples());`。
  - `cli::stun_servers`：默认返回 `DEFAULT_SERVERS` 的 `String`；`-` / 空 → 空；否则 `parse_endpoint` 校验后按 `host:port` 原样收集。
  - 守护进程与安卓端：`stun: stun::DEFAULT_SERVERS.iter().map(|s| s.to_string()).collect(),`。

- [ ] **Step 5：跑测试并跨工程验证**

  Run: `cargo test -p meshlink-core`
  Expected: 全绿（含 `mesh_loopback`、`mesh` 里构造 `ManagerConfig` 的用例）。

  Run: `cargo check -p meshlink-daemon`；在 `apps/desktop/src-tauri` 里 `cargo check`。
  Expected: 零告警。

- [ ] **Step 6：提交**

  ```bash
  git add crates/meshlink-core/src/link/sampler.rs crates/meshlink-core/src/stun.rs crates/meshlink-core/src/link/manager.rs crates/meshlink-core/src/link/upgrade.rs crates/meshlink-core/src/cli.rs crates/meshlink-daemon/src/app.rs apps/android/src-tauri/src/state.rs
  git commit -m "fix(core): 公共 STUN 真正参与 NAT 画像（域名解析 + 启动连发）"
  ```

---

### Task 3：预算校验与方案日志

**Files:**
- Modify: `crates/meshlink-core/src/link/control.rs:90-107`（`impl Budget`）、`:236-320`（`make_plan` 里的日志与 `describe_plan_mode`）、测试模块
- Modify: `crates/meshlink-core/src/link/punch.rs:418-440`（`Msg::Hello` 分支）
- Modify: `crates/meshlink-core/src/link/punch/tests.rs`（`World` 加 `tamper_budget`）
- Modify: `crates/meshlink-core/src/cli.rs:155-160`（`budget()`）

**Interfaces:**
- Produces: `Budget::is_valid(self) -> bool`、`Budget::clamped(self) -> Budget`（逐项夹回 `is_valid` 的范围）。

- [ ] **Step 1：写失败测试**

  `control.rs`：

  ```rust
  #[test] fn 预算有上下限() {
      assert!(Budget::DEFAULT.is_valid());
      for bad in [
          Budget { pool_size: 0, ..Budget::DEFAULT },
          Budget { pool_size: 129, ..Budget::DEFAULT },
          Budget { target_port_count: 1_025, ..Budget::DEFAULT },
          Budget { probe_pps: 201, ..Budget::DEFAULT },
          Budget { finish_reserve_ms: 2_999, ..Budget::DEFAULT },
          Budget { retry_rounds: 4, ..Budget::DEFAULT },
      ] { assert!(!bad.is_valid(), "{bad:?}"); }
  }
  #[test] fn 越界的预算夹回范围() {
      let clamped = Budget { pool_size: 65_535, probe_pps: 0, retry_rounds: 9, ..Budget::DEFAULT }.clamped();
      assert_eq!((clamped.pool_size, clamped.probe_pps, clamped.retry_rounds), (128, 1, 3));
      assert_eq!(clamped.round_duration_ms, Budget::DEFAULT.round_duration_ms);
  }
  ```

  `punch/tests.rs`（`World` 加字段 `tamper_budget: Option<control::Budget>`，`apply` 里发 `Msg::Hello` 时替换其 `budget`）：

  ```rust
  #[test] fn 对端的预算越界就不打() {
      let mut world = World::new(false, control::Budget::DEFAULT);
      world.tamper_budget = Some(control::Budget { pool_size: 65_535, ..control::Budget::DEFAULT });
      world.run();
      assert_eq!(world.nodes[0].finished.as_deref(), Some("ineligible"));
      assert_eq!(world.nodes[1].finished.as_deref(), Some("对端取消：ineligible"));
      assert_eq!((world.nodes[1].opened, world.nodes[0].pool.probes_sent()), (0, 0));
  }
  ```

- [ ] **Step 2：跑测试确认失败**

  Run: `cargo test -p meshlink-core --lib -- 预算 对端的预算`
  Expected: FAIL（`is_valid`、`clamped` 不存在）。

- [ ] **Step 3：实现**

  - `Budget::is_valid` / `clamped` 按规格书 §3.4 的范围。
  - `Punch::on_msg` 的 `Msg::Hello(peer)` 分支：拨号端在 `make_plan` 之前先判 `peer.budget.is_valid()`，不合法就 `tracing::info!("对端报的打洞预算不在合法范围内：{:?}，这一轮不打", peer.budget)` 并 `finish("ineligible", ..)`。
  - `make_plan`：`let (d, l) = (nat::analyze(..), nat::analyze(..));` 方案日志的两个 NAT 描述用 `nat::describe`；`describe_plan(plan, dialer: MappingBehavior, listener: MappingBehavior)` 签名与输出不变（内部改调一个接收 `&str` 描述的私有函数）。
  - `cli::budget()`：返回值过一遍 `.clamped()`。

- [ ] **Step 4：跑测试并提交**

  Run: `cargo test -p meshlink-core`，然后三条质量门。

  ```bash
  git add crates/meshlink-core/src/link/control.rs crates/meshlink-core/src/link/punch.rs crates/meshlink-core/src/link/punch/tests.rs crates/meshlink-core/src/cli.rs
  git commit -m "fix(core): 打洞预算加上下限校验，方案日志带端口模式"
  ```

---

### Task 4：目标与端口选择独立成模块

**Files:**
- Move: `git mv crates/meshlink-core/src/link/punch.rs crates/meshlink-core/src/link/punch/mod.rs`
- Create: `crates/meshlink-core/src/link/punch/targets.rs`、`crates/meshlink-core/src/link/punch/ports.rs`
- Modify: `crates/meshlink-core/src/link/punch/mod.rs`（`adopt`、`pick_ports`、相关字段）、`crates/meshlink-core/src/link/punch/tests.rs:476-521`（两个戳私有字段的用例）

**Interfaces:**
- Consumes: Task 1 的 `nat::observations`、`nat::PortPredictor`、`nat::sample_ports`。
- Produces:
  - `pub(crate) struct Targets { pub basic: Vec<SocketAddr>, pub pool: Vec<SocketAddr>, pub predicted: Vec<u16>, pub peer_ips: Vec<IpAddr>, pub skip_ports: HashSet<u16> }`
  - `Targets::build(plan: &control::Plan, is_dialer: bool, peer: &control::Hello, peer_public: Option<SocketAddr>, peer_addrs: &[SocketAddr]) -> Targets`
  - `pub(crate) struct Ports`：`Ports::new(pool_ip: IpAddr, predicted: Vec<u16>, skip: HashSet<u16>) -> Self`、`set_hints(&mut self, ports: Vec<u16>)`、`begin_round(&mut self, count: usize)`、`next_port(&mut self, failed: &HashSet<u16>) -> Option<u16>`、`current(&self) -> &[u16]`

- [ ] **Step 1：写失败测试**

  `targets.rs`（辅助：`plan(anchor: SocketAddr, pool_ip: IpAddr, anchor_is_dialer: bool)` 造一个池式方案，`pool_size` 取默认 128）：

  ```rust
  #[test] fn 池的已知目标每条通道一份_预测排在后面() {
      // peer.samples = [S1, S2]，peer.public = Some(S1)，预测出端口 P1、P2
      // → pool[..128] 全是 anchor；第 129 个是 S2；最后两个是 anchor.ip():P1、anchor.ip():P2；没有重复
  }
  #[test] fn 预测只取公网_ipv4_样本() {
      // peer.samples 里混一个 192.168.1.5:4000、一个 [240e::1]:4001；
      // 公网样本 40002、40004，public 40006 → 预测含 40008（步长 +2），不含 4000、4001
  }
  #[test] fn 锚点跳过对端登记的同_ip_端口() {
      // 本端是锚点、peer_addrs 里有 pool_ip:55555 → skip_ports == {55555}；本端是池 → 空
  }
  #[test] fn 普通打洞的目标不重复() {
      // samples / public / peer_public / peer_addrs 里有重复地址 → basic 里每个地址只出现一次
  }
  ```

  `ports.rs`：

  ```rust
  #[test] fn 锚点先试预测端口再随机喷() {
      let mut ports = Ports::new(ip, vec![31001, 31002], HashSet::new());
      ports.begin_round(1000);
      let cur = ports.current().to_vec();
      assert_eq!(cur.len(), 1000);
      assert!(cur.contains(&31001) && cur.contains(&31002));
      assert!(cur.windows(2).all(|w| w[0] < w[1]));
  }
  #[test] fn 第二轮不重复第一轮() {
      // begin_round(500) 两次，保存两次的 current()：两次的交集为空
  }
  #[test] fn 测试提示按顺序分批取() {
      // set_hints(400 个)；begin_round(200) × 2 → 第一次 == hints[0..200]，第二次 == hints[200..400]
  }
  #[test] fn 排除项不会被选中() {
      // Ports::new(ip, vec![31001], {31001})：begin_round(10) 后 31001 不在 current() 里
  }
  #[test] fn 验证失败过的端口不再返回() {
      // begin_round 后 next_port 依次返回 current()[0]、[1]；把 [1] 记为失败 → 再调用返回 current()[2]
  }
  ```

- [ ] **Step 2：跑测试确认失败**

  Run: `cargo test -p meshlink-core --lib -- link::punch::targets link::punch::ports`
  Expected: 编译失败。

- [ ] **Step 3：实现 `targets.rs` 与 `ports.rs`**

  逻辑原样从 `Punch::adopt`（`basic_targets` / `pool_targets` / `peer_ips` / `excluded` 的构造）和 `pick_ports` 搬过来，**行为不变**。`Ports::begin_round`：有提示按提示分批；否则先放未排除的预测端口，再用 `nat::sample_ports(count − 已选, &(excluded ∪ 已选))` 补齐，升序，记进 `excluded`。

- [ ] **Step 4：`Punch` 改用新模块**

  `Punch` 的字段 `basic_targets`、`pool_targets`、`peer_ips`、`predicted_ports`、`excluded`、`ports`、`port_hints`、`hints_cursor` 合并成 `targets: Targets`、`ports: Option<Ports>`、`pending_hints: Option<Vec<u16>>`（`set_port_hints` 先存着，`adopt` 时建好 `Ports` 再交出去）。`adopt` 只剩「定角色 + `Targets::build` + 建 `Ports` + 日志」。

  `tests.rs`：删掉「锚点先试预测端口再随机喷」「池的已知目标每条通道一份」（断言已在 Step 1 的新用例里）。

- [ ] **Step 5：跑全量并提交**

  Run: `cargo test -p meshlink-core`（仿真用例必须一条不改就全过），然后三条质量门。

  ```bash
  git add crates/meshlink-core/src/link/punch
  git commit -m "refactor(core): 打洞的目标与端口选择独立成模块"
  ```

---

### Task 5：协商状态机 `negotiate.rs`（纯搬家）

**Files:**
- Create: `crates/meshlink-core/src/link/punch/negotiate.rs`
- Modify: `crates/meshlink-core/src/link/punch/mod.rs`（`State`、`begin` / `on_msg` 的协商部分、`allocate`、`lanes_opened`、`settle`、`tick` 的超时判定、`stop` / `finish` 的协商侧）
- Modify: `crates/meshlink-core/src/link/punch/tests.rs`（夹具：`World::continue_until`、`World::inject`、按消息类型计数）

**Interfaces:**
- Produces:
  - `pub(crate) enum Phase { Idle, Hello, Preparing, Probing, Done }`
  - `pub(crate) enum Outcome { Pending, Adopted, Probing, Finished { reason: String } }`
  - `pub(crate) struct Negotiation`
  - `Negotiation::new(is_dialer: bool, budget: control::Budget, deadline: Instant, now: Instant, my_hello: control::Hello) -> (Self, control::Msg)`（返回值就是要发的 `Msg::Hello`）
  - `phase(&self) -> Phase`、`plan(&self) -> Option<&control::Plan>`
  - `on_msg(&mut self, msg: control::Msg, now: Instant, out: &mut Vec<Step>) -> Outcome`
  - `lanes_opened(&mut self, now: Instant, out: &mut Vec<Step>) -> Outcome`
  - `tick(&mut self, now: Instant, out: &mut Vec<Step>) -> Option<Outcome>`（只管超时）
  - `stop(&mut self, out: &mut Vec<Step>)`

- [ ] **Step 1：先写两条刻画现状的仿真用例（现在就该通过）**

  夹具：`World::run_until` 拆成「`start()` + `continue_until(done)`」；加 `World::inject(node, msg)`（排到收件箱**末尾**）与 `World::inject_front(node, msg)`（排到**开头**）；`Node` 加 `last_hello: Option<Msg>`、`sent_prepare: usize`、`sent_ready: usize`（在 `apply` 里数）。

  `deliver()` 一轮里 0 号先处理：拨号端的 `Prepare` 在同一轮就会被接听端处理掉。所以「一次 `deliver()` 之后」的状态是——拨号端已发出 `Prepare`、在等 `Ready`（`Ready` 已躺在它的收件箱里）；接听端已开通道、已发 `Ready`、在等 `Start`。两条用例都卡在这个时刻注入：

  ```rust
  #[test] fn 等_ready时再收到_hello_不会重定方案() {
      let mut world = World::new(false, control::Budget::DEFAULT);
      let mut hints: Vec<u16> = (40000..40300).collect();
      hints.extend([4, 11, 41].map(|lane| pool_public(lane).port()));
      world.nodes[0].pool.set_port_hints(hints);
      world.start();
      world.deliver();                                    // 拨号端在等 Ready
      let again = world.nodes[1].last_hello.clone().unwrap();
      world.inject_front(0, again);                       // 重放的 Hello 排在 Ready 前面，先被处理
      world.continue_until(|w| w.both_punched(1));
      assert_eq!(world.nodes[0].sent_prepare, 1, "只该发出一份方案");
      assert_eq!(world.nodes[0].pool.round(), world.nodes[1].pool.round(), "两端用的是同一轮");
  }

  #[test] fn 等_start时再收到_hello_不会重发_ready() {
      let mut world = World::new(false, control::Budget::DEFAULT);
      world.start();
      world.deliver();                                    // 池已开通道、已发 Ready，在等 Start
      let again = world.nodes[0].last_hello.clone().unwrap();
      world.inject(1, again);                             // 下一轮里它排在 Start 前面
      world.deliver();
      assert_eq!(world.nodes[1].sent_ready, 1);
      world.continue_until(|w| w.both_probing());
      assert_eq!(world.nodes[1].sent_ready, 1);
  }
  ```

- [ ] **Step 2：跑一遍确认现在就通过**

  Run: `cargo test -p meshlink-core --lib 再收到_hello`
  Expected: PASS（这是搬家前的安全网）。

- [ ] **Step 3：搬家**

  `Negotiation` 接管：`is_dialer`、阶段与进入时刻、`deadline`、`my_hello` / `peer_hello`、方案、`ready_sent` / `go` / 「通道已开好」。`Punch::begin` 负责拼 `Hello`，然后调 `Negotiation::new` 并把返回的消息放进 `out`；`Punch::on_msg` 对协商类消息（`Hello` / `Prepare` / `Ready` / `Start` / `Started` / `Cancel`）转交 `Negotiation`，按 `Outcome` 做三件事：`Adopted` → `adopt(plan)`；`Probing` → 进入探测；`Finished` → 发 `Event::Finished`。`Step::OpenLanes` 由 `Negotiation` 产出，`Punch` 记下通道、再调 `lanes_opened`。超时常量 `NEGOTIATE_TIMEOUT` 跟着搬。

- [ ] **Step 4：跑全量并提交**

  Run: `cargo test -p meshlink-core`，然后三条质量门。

  ```bash
  git add crates/meshlink-core/src/link/punch
  git commit -m "refactor(core): 协商从打洞状态机里拆出来"
  ```

---

### Task 6：共享预算、等待窗口、名额门控

**Files:**
- Create: `crates/meshlink-core/src/link/punch/budget.rs`
- Modify: `crates/meshlink-core/src/link/punch/negotiate.rs`、`link/punch/mod.rs`（`Punch::new` 加参数）、`link/punch/tests.rs`（夹具：每端一个 `Arc<SharedBudget>`、`start_delayed`、可配置窗口）
- Modify: `crates/meshlink-core/src/link/control.rs`（`latest_start`）
- Modify: `crates/meshlink-core/src/link/manager.rs`（`Manager.shared`、`Manager::start` 里创建、`UpgradeCtx` 构造处 `:1582-1597`）、`link/upgrade.rs`（`UpgradeCtx.shared`、`start_punch`）

**Interfaces:**
- Consumes: Task 5 的 `Negotiation`。
- Produces:
  - `pub(crate) const MAX_ACTIVE_POOL_ROUNDS: usize = 2;`
  - `pub(crate) struct SharedBudget`：`new() -> Self`、`acquire(self: &Arc<Self>) -> Lease`、`active(&self) -> usize`、`waiting(&self) -> usize`
  - `pub(crate) struct Lease`：`poll(&mut self) -> bool`（轮到我了；拿到之后一直是 `true`）、`held(&self) -> bool`；`Drop` 时归还，排队中的句柄析构则从队列摘掉。
  - `pub fn control::latest_start(deadline: Instant, budget: Budget) -> Instant`：`deadline − finish_reserve_ms − PLAN_MARGIN_MS`。
  - `Negotiation::new(is_dialer, budget, deadline, now, my_hello, shared: Arc<SharedBudget>) -> (Self, Msg)`
  - `Punch::new(is_dialer, keys, budget, samples, my_public, peer_public, peer_addrs, deadline, shared: Arc<SharedBudget>) -> Self`
  - `Manager.shared: Arc<SharedBudget>`、`UpgradeCtx.shared: Arc<SharedBudget>`

- [ ] **Step 1：写失败测试**

  `budget.rs`：

  ```rust
  #[test] fn 最多两轮同时进行_先来先得() {
      let shared = Arc::new(SharedBudget::new());
      let (mut a, mut b, mut c) = (shared.acquire(), shared.acquire(), shared.acquire());
      assert!(a.poll() && b.poll());
      assert!(!c.poll(), "第三个要排队");
      assert_eq!((shared.active(), shared.waiting()), (2, 1));
      drop(a);
      assert!(c.poll(), "空出名额就轮到它");
      assert!(c.poll(), "拿到之后一直是拿到");
      assert_eq!(shared.active(), 2);
  }
  #[test] fn 句柄销毁就归还() {
      let shared = Arc::new(SharedBudget::new());
      let mut a = shared.acquire();
      assert!(a.poll());
      drop(a);
      assert_eq!((shared.active(), shared.waiting()), (0, 0));
      let (mut x, mut y, mut z) = (shared.acquire(), shared.acquire(), shared.acquire());
      assert!(x.poll() && y.poll() && !z.poll());
      drop(z);                                            // 排队中的句柄没了
      assert_eq!(shared.waiting(), 0);
  }
  ```

  `punch/tests.rs` 的夹具：

  - `World::new_with(dialer_is_pool, budget, window: Duration, shared: [Arc<SharedBudget>; 2])`；`World::new(dialer_is_pool, budget)` = 30 秒窗口 + 两个新建的预算；`World::new_with_window(dialer_is_pool, budget, window)` = 指定窗口 + 两个新建的预算。
  - `World.started_at: Instant`（起点，`now` 从这里往后走）。
  - `World::occupy(&shared) -> [Lease; 2]`：申请两个名额并逐个 `poll` 到拿到为止（把设备上的名额占满）。
  - `World::start_delayed(node, delay)`：`start()` 只启动没被推迟的那一端；`continue_until` 每一轮先看被推迟的那一端到点没有，到点就 `begin`。

  ```rust
  #[test] fn 池一侧等共享预算_拿到名额才开通道() {
      let shared = Arc::new(SharedBudget::new());
      let held = World::occupy(&shared);                 // 名额被别的链路占着
      let mut world = World::new_with(false, control::Budget::DEFAULT, Duration::from_secs(30),
                                      [shared.clone(), shared.clone()]);
      // 锚点只喷一个端口（第 6 条通道的对外端口），撞不撞得上是确定的事
      world.nodes[0].pool.set_port_hints(vec![pool_public(6).port()]);
      world.start();
      world.continue_until(|w| w.now >= w.started_at + Duration::from_secs(2));
      assert_eq!(world.nodes[1].opened, 0, "池没拿到名额，一条通道都不开");
      assert!(!world.probing());
      let [_still_held, freed] = held;
      drop(freed);                                        // 别的链路打完了
      world.continue_until(|w| w.both_punched(1));
      assert_eq!(world.nodes[1].opened, 128);
  }
  #[test] fn 等不到共享预算就放弃() {
      // 占满名额不放；窗口内一直等不到
      let shared = Arc::new(SharedBudget::new());
      let mut world = World::new_with(false, control::Budget::DEFAULT, Duration::from_secs(30),
                                      [shared.clone(), shared.clone()]);
      let _held = World::occupy(&shared);
      world.run();
      assert_eq!(world.nodes[1].finished.as_deref(), Some("budget"), "池一侧报的是等预算");
      assert!(world.nodes[0].finished.is_some(), "锚点一侧也跟着结束");
      assert_eq!(world.nodes[1].opened, 0);
  }
  #[test] fn 对端晚到八秒也能协商() {
      let mut world = World::new(false, control::Budget::DEFAULT);
      world.start_delayed(1, Duration::from_secs(8));     // 接听端 8 秒后才发 Hello
      world.run_until(|w| w.both_probing());
      assert!(world.probing(), "以前 5 秒就放弃，现在窗口内一直等");
  }
  #[test] fn 窗口快用完时不再等对端() {
      let mut world = World::new_with_window(false, control::Budget::DEFAULT, Duration::from_secs(7));
      world.drop_control = true;
      world.run();
      assert!(world.nodes.iter().all(|n| n.finished.as_deref() == Some("negotiation-timeout")));
      assert!(world.now <= world.started_at + Duration::from_secs(2), "最晚开始时刻 = 7 − 3 − 3 = 1 秒");
  }
  ```

  「等不到共享预算就放弃」只断言池一侧的原因：两端的最晚开始时刻是同一刻，`tick()` 里 0 号先走到，锚点一侧先报的是它自己的 `negotiation-timeout` 还是后收到的 `对端取消：budget`，取决于处理顺序，不写死。

  既有用例「对端一直不回应_协商超时结束」：注释改成「等到最晚开始时刻才放弃」，断言不变。

- [ ] **Step 2：跑测试确认失败**

  Run: `cargo test -p meshlink-core --lib link::punch`
  Expected: 编译失败（`SharedBudget` 不存在、`Punch::new` 参数不够）。

- [ ] **Step 3：实现 `budget.rs` 与 `control::latest_start`**

  `SharedBudget` 内部：`active: BTreeSet<u64>`、`waiting: BTreeSet<u64>`（按票据号排，先来先得）、`next: u64`，外面套 `Mutex`。`poll`：已持有 → `true`；自己是 `waiting` 里最小的且 `active.len() < MAX_ACTIVE_POOL_ROUNDS` → 挪进 `active`；否则 `false`。

- [ ] **Step 4：协商改成按窗口等 + 名额门控**

  - `Hello` 阶段：`now >= latest_start` → `Finished { reason: "negotiation-timeout" }`，INFO「等对端的 Hello / 方案等到窗口快用完，放弃」。
  - `Preparing` 阶段：普通打洞照旧 `NEGOTIATE_TIMEOUT`；池式打洞等到 `latest_start`。
  - 池一侧（`plan.mode == Pool && plan.anchor_is_dialer != is_dialer`）在方案定下的那一刻 `shared.acquire()`；每个 `tick` 问一次 `poll()`，拿到才产出 `Step::OpenLanes(plan.budget.pool_size as usize)`（只产一次）；到 `latest_start` 还没拿到 → `Finished { reason: "budget" }`，INFO「等共享预算没等到」。锚点一侧与普通打洞不申请名额，流程不变。
  - `latest_start` 用**本端**的 `budget` 算（那时还没有合并后的预算）。

- [ ] **Step 5：接线**

  `Manager::start` 里 `let shared = Arc::new(SharedBudget::new());`，存进 `Manager` 与每个 `UpgradeCtx`；`start_punch` 把它传给 `Punch::new`。

- [ ] **Step 6：跑全量、跨工程验证、提交**

  Run: `cargo test -p meshlink-core`，然后三条质量门；`apps/desktop/src-tauri` 里 `cargo check`。

  ```bash
  git add crates/meshlink-core/src/link
  git commit -m "feat(core): 池式打洞按设备限流（并发租约），协商窗口内一直等对端"
  ```

---

### Task 7：探测调度 `schedule.rs`（纯搬家）

**Files:**
- Create: `crates/meshlink-core/src/link/punch/schedule.rs`
- Modify: `crates/meshlink-core/src/link/punch/mod.rs:662-925`（`begin_round`、`tick_probing`、`refill`、`tick_basic`、`next_basic_target`、`tick_pool`、`next_pool_target`，以及 `on_probe` 里「对端先进入下一轮」的那段）、相关字段

**Interfaces:**
- Consumes: Task 4 的 `Ports`、`Targets`。
- Produces:
  - `pub(crate) struct TokenBucket`：`new(rate: u16, burst: u8) -> Self`、`refill(&mut self, now: Instant)`、`take(&mut self) -> bool`、`reset(&mut self)`
  - `pub(crate) enum Mode { Basic, Pool, Anchor }`、`pub(crate) enum RoundOver { Retry, Exhausted }`
  - `pub(crate) struct Tick { pub burst: u32, pub over: Option<RoundOver> }`
  - `pub(crate) struct Schedule`：
    - `new(mode: Mode, budget: control::Budget, duration_ms: u32, deadline: Instant, now: Instant) -> Self`（建好即进入第一轮）
    - `tick(&mut self, now: Instant) -> Tick`（到点换轮或结束；`burst` 是这一拍可发的包数上限，含回应）
    - `take_token(&mut self) -> bool`
    - `next_target(&mut self, now: Instant, lanes: &[usize], targets: &Targets, failed_lanes: &HashSet<usize>, punched_lanes: &[usize], failed_ports: &HashSet<u16>) -> Option<(usize, SocketAddr)>`
    - `note_probe(&mut self)`
    - `peer_moved_on(&mut self, now: Instant) -> bool`（对端先进入下一轮：本端跟着换轮；没有重试额度了返回 `false`）
    - `probes_total(&self) -> u64`、`attempt(&self) -> u8`（第几轮尝试，从 1 数起；池内部「把通道轮了几遍」的计数不在此列，留给调度器自己用）

- [ ] **Step 1：写失败测试**

  ```rust
  #[test] fn 令牌桶按速率补充_不超过突发() {
      // rate 128、burst 8：连 take 8 次都成功，第 9 次失败；过 100 ms 再 take，8 次成功、第 9 次失败
  }
  #[test] fn 一轮到点换一轮_重试用完就结束() {
      // 池式、retry_rounds = 1、round_duration = 3 s、finish_reserve = 3 s、窗口足够长
      // tick(+3.5 s).over == None 且不再给目标；tick(+6 s).over == Some(Retry)；tick(+12 s).over == Some(Exhausted)
  }
  #[test] fn 排空阶段只发回应不发探测() {
      // 同上：+3.5 s 时 tick.burst 仍然 > 0（令牌照补），但 next_target 是 None
  }
  #[test] fn 普通打洞每_50_ms_最多一个探测() {
      // 同一时刻连续两次 next_target：第一次 Some，第二次 None；+50 ms 又是 Some
  }
  ```

- [ ] **Step 2：跑测试确认失败**

  Run: `cargo test -p meshlink-core --lib link::punch::schedule`
  Expected: 编译失败。

- [ ] **Step 3：搬家**

  `Schedule` 接管：令牌桶、`attempts_left`、`phase_end` / `finish_at` / `draining`、本轮探测数与累计探测数、`rounds_done`、目标游标、普通打洞的 `next_probe_at`、锚点用的 `Ports`。`Punch::tick` 的探测分支变成：`let tick = self.schedule.tick(now)` → `over == Some(Exhausted)` 就 `finish("exhausted")` → 先发最多 `tick.burst` 个回应（每个先 `take_token`）→ 没在排空就 `while 发出数 < tick.burst` 地取 `next_target`、造探测包、`note_probe`。`Punch::on_probe` 里「对端先进入下一轮」改成调 `peer_moved_on`。`RoundOver::Retry` 时打原来那条 INFO（「这一轮没打通（已发探测 N 个），换一批目标再试一轮」）。

- [ ] **Step 4：跑全量并提交**

  Run: `cargo test -p meshlink-core`（仿真用例一条不改全过），然后三条质量门。

  ```bash
  git add crates/meshlink-core/src/link/punch
  git commit -m "refactor(core): 探测调度从打洞状态机里拆出来"
  ```

---

### Task 8：运行时收口与统计

**Files:**
- Modify: `crates/meshlink-core/src/link/punch/mod.rs`（`Stats`、计数、`role_label`）
- Modify: `crates/meshlink-core/src/link/upgrade.rs:270-300`（`Msg::Cancel` 分支）、`:498-515`（`Event::Finished` 分支）、`:800-812`（「本机 NAT」日志）
- Modify: `crates/meshlink-core/src/link/punch/tests.rs`

**Interfaces:**
- Produces:
  - `#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)] pub struct Stats { pub probes_sent: u64, pub probes_rx: u64, pub acks_rx: u64, pub hits: usize, pub rounds: u8, pub lanes: usize }`
  - `Stats::summary(&self) -> String`：`发出探测 {a}，收到对端探测 {b}，收到回应 {c}；直连 {d} 条；{e} 轮；通道 {f} 条`
  - `Punch::stats(&self) -> Stats`、`Punch::role_label(&self) -> &'static str`（`"普通"` / `"池式·池"` / `"池式·锚点"`）

- [ ] **Step 1：写失败测试**

  ```rust
  #[test] fn 统计里能看出包到了哪一步() {
      let mut world = World::new(false, control::Budget::DEFAULT);
      world.nodes[0].pool.set_port_hints(vec![pool_public(6).port()]);
      world.run_until(|w| w.both_punched(1));
      for _ in 0..200 { world.tick(); }                   // 让两边的探测都跑到
      let (anchor, pool) = (world.nodes[0].pool.stats(), world.nodes[1].pool.stats());
      assert_eq!((anchor.hits, pool.hits), (1, 1));
      assert!(anchor.acks_rx >= 1, "锚点收到了池的回应");
      assert!(anchor.probes_rx >= 1 && pool.probes_rx >= 1, "两边的探测都到了对端");
      assert_eq!((pool.lanes, anchor.lanes), (128, 1));
  }
  ```

  既有用例「重试也撞不上_用完预算就结束」加：

  ```rust
  let stats = world.nodes[0].pool.stats();
  assert_eq!((stats.probes_sent, stats.probes_rx, stats.acks_rx, stats.rounds), (400, 0, 0, 2));
  ```

- [ ] **Step 2：跑测试确认失败**

  Run: `cargo test -p meshlink-core --lib -- 统计里能看出 重试也撞不上`
  Expected: 编译失败（`stats` 不存在）。

- [ ] **Step 3：实现**

  - `Punch::on_probe`：`Outcome::Probe` → `probes_rx += 1`；`Outcome::Hit` → `acks_rx += 1`。验签不过的不计。`hits` 是账本里的条数，`rounds` 取调度器的 `attempt()`，`lanes` 是本端参与打洞的通道数。
  - `upgrade.rs`：`Event::Finished` → `tracing::info!("打洞结束：{reason}（{}；{}）", role_label, stats.summary())`；`Msg::Cancel` → `tracing::info!("对端结束打洞：{reason}（本端 {}；{}）", ..)`。
  - 「本机 NAT」那行：`nat::analyze` 的 `distinct_ips == 1 && samples >= 2` 时追加「（目的地只来自同一个 IP，映射行为的结论可能偏乐观）」。

- [ ] **Step 4：跑全量并提交**

  Run: `cargo test -p meshlink-core`，然后三条质量门。

  ```bash
  git add crates/meshlink-core/src/link
  git commit -m "feat(core): 打洞结束日志带收发计数"
  ```

---

### Task 9：文档同步与整体验收

**Files:**
- Modify: `docs/architecture.md:18-26`（分层图）、`:61-79`（§1 流程）、`:312-322`（目录索引）
- Modify: `docs/HANDOFF.md` §2 第 5 条、§4.5 第 40 条（改写）、§4.5 末尾新增第 43–46 条、§5 新增「IPv4 打洞的排查口径」
- Modify: `README.md:199`（缺口表里 `link/punch.rs` 的路径）
- Modify: `crates/meshlink-core/src/link/mod.rs`（顶部示意图）

- [ ] **Step 1：`architecture.md`**

  - 分层图里 `punch` 一行展开成 `punch/`（`mod` / `negotiate` / `schedule` / `targets` / `ports` / `budget`），加 `nat` 一行；`sampler` 的说明改成「STUN 采样（解析域名、启动连发）」。
  - §1 流程的 NAT 画像一段补三点：样本按分配先后记（`nat::Observed.seq`）、端口模式（线性 / 乱跳）、池一侧最多 2 轮同时进行（`SharedBudget`）。
  - 目录索引的 `link/` 行同步。

- [ ] **Step 2：`HANDOFF.md`**

  - §2 第 5 条：「已加端口预测」后面补「预测按分配顺序推（2026-11-25 重构）」。
  - §4.5 第 40 条改写：预测的样本**必须按分配先后**喂进去——`Hello.samples` 的顺序就是分配顺序，`pack_samples` 不能再倒序排；分配顺序靠 `nat::Observed.seq`，不能拿样本的 `at` 排（那是最近一次看到的时间，每 500 ms 刷新）。
  - 新增：
    - 43. **公共 STUN 的地址是域名，得由采样器自己解析**：守护进程与安卓端曾经用 `parse::<SocketAddr>()` 去转，全部失败 → 采样器根本没启动 → 现场只有会合服务器的 2 个样本。`ManagerConfig.stun` 现在是 `Vec<String>`。
    - 44. **共享预算只有池一侧申请**：两端都申请的话，两条链路会各占一个名额互相等，直到窗口尽头。
    - 45. **协商的等待按窗口算**：对端起得晚不再 5 秒放弃；普通打洞的 `Preparing` 仍是 5 秒。**Hello 不重发**——会和旧版拨号端竞态（它收到第二个 Hello 会重新定方案、换轮次编号）。
    - 46. **排查「只能中继」先看结束日志的三个数**：`收到对端探测 = 0` → 包没到对端；`> 0` 且 `收到回应 = 0` → 对端没回。
  - §5 新增小节「IPv4 打洞的排查口径」，给出看日志的步骤与回环里对应的用例名。

- [ ] **Step 3：`README.md`、`link/mod.rs`**

  - `README.md` 缺口表那一行的位置改成 `crates/meshlink-core/src/link/punch/`。
  - `link/mod.rs` 顶部示意图与实际模块一致。

- [ ] **Step 4：整体验收**

  Run: `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
  Expected: 零告警、全绿。

  Run: 在 `apps/desktop/src-tauri` 里 `cargo check`
  Expected: 零告警。

  Run: `powershell -ExecutionPolicy Bypass -File scripts/smoke-test.ps1`
  Expected: 全部用例通过，其中「池式打洞」一条必须过（两端强制对称 → 池式 → 升级到直连 → 通道数峰值 > 1 → 打完后回收）。

  Run: `wc -l crates/meshlink-core/src/link/punch/*.rs crates/meshlink-core/src/link/nat.rs`
  Expected: `mod.rs` 不超过 550 行（原来 1049 行），其余每个文件（含各自的单测）不超过 700 行。

  真机（手上有设备时才做，结果写进交付说明）：HOME ↔ MINI 在新版本上仍应 4 秒左右直连；守护进程日志里应出现「STUN 服务器：可用 N 个」和带计数的「打洞结束」行。

- [ ] **Step 5：提交**

  ```bash
  git add docs/architecture.md docs/HANDOFF.md README.md crates/meshlink-core/src/link/mod.rs
  git commit -m "docs: 架构与交接文档同步打洞模块重构"
  ```
