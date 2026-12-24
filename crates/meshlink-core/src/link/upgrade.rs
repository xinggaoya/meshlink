//! 后台升级：把一条链路从「经中继」换成「直连」。
//!
//! 这一层是从老的 `node.rs` 搬过来的，行为逐行保留，只改了四处与「多链路」有关的地方：
//!
//! | 位置 | 单 peer 时 | 多链路时 |
//! |---|---|---|
//! | 打洞命中 | 只登记第一条命中 | **每一条**命中都登记入站改写 |
//! | 切换 | 武装整板通道 | 只武装**本链路**的通道 |
//! | 回退 | 撤整板改写 | 只撤**本链路**的改写 |
//! | 开/关通道 | 整板 | 只作用于**本链路**的通道 |
//!
//! ## 打洞结束时，通道怎么收
//!
//! 池式打洞会在「池」那一侧一口气开 `pool_size`（默认 128）条备用通道。
//! 打洞结束（收到对端的 `Cancel`，或者本端超时放弃）时，这些通道必须收回来：
//! 留着就是白占 fd 和端口（实测打洞前后全板通道数 129 → 129，一分没少）。
//!
//! 回收的规矩：
//!
//! * 只关**本链路自己**开的通道——通道是全板共享的（socket 共用），
//!   但**归属**是链路的，别家链路的通道不能碰；
//! * 关掉的通道，它的入站改写也一起作废（`board.close_lanes` 自己清：
//!   槽位会被复用，残留的改写会把新通道的包改错）；
//! * 直连已经在用的话，要留下直连要用的那几条（见 [`keep_lanes`]）。
//!
//! 三条退出路径的取舍：
//!
//! | 路径 | 备用通道 | 理由 |
//! |---|---|---|
//! | 收到对端 `Cancel` | 收（直连在用就留直连要用的） | 对端不打了，留着没用 |
//! | 直连确认完成 | 收（留直连要用的） | 直连只跑在命中的那条上，其余是白占 |
//! | 回退（rollback） | **不收** | 打洞还在继续（还能再打通），关了就没得试了 |
//!
//! 流程（和单 peer 时一模一样）：
//!
//! ```text
//!   t0  等 NAT 画像（会合地址 + STUN 两类样本）
//!   t1  控制流协商：Hello → Prepare → Ready → Start
//!   t2  探测：普通打洞 / 池式打洞
//!   t3  命中 → 登记改写 → 通知对端 → 两端都就绪后切换
//!   t4  验证：发一块数据，等对端回执；确认了就停在直连上
//! ```

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::link::board::{ProbeDatagram, Switchboard};
use crate::link::control::{self, Msg};
use crate::link::manager::{Lanes, Link, Member, PathKind, PathState, PathVia};
use crate::link::nat;
use crate::link::probe;
use crate::link::punch::{self, Event, Punch, Step};
use crate::link::sampler::Sampler;
use crate::link::v6;
use crate::quic;
use crate::stun;

/// 等 STUN 采样结果的最长时间。
const SAMPLE_WAIT: Duration = Duration::from_secs(4);
/// 切换路径后，等对端确认的时间。
const SWITCH_TIMEOUT: Duration = Duration::from_secs(8);
/// 验证数据块的大小：要占满好几个包，才能测出路径 MTU 有没有问题。
const VERIFY_SIZE: usize = 12 * 1024;

/// 升级任务的状态：当前这条直连是从哪个阶段来的。
///
/// 「这个直连是不是从 IPv6 来的」必须记清楚：IPv6 切过去的直连验证不过时，
/// 要能退回 IPv4（而不是就这么停在中继）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Progress {
    /// 当前这条直连是不是走 IPv6 的。
    from_v6: bool,
}

impl Progress {
    /// 新建。
    fn new() -> Self {
        Self { from_v6: false }
    }

    /// 打通了一条直连路径。`from_v6` = 它是不是走 IPv6 的。
    fn on_punched(&mut self, from_v6: bool) {
        if from_v6 {
            self.from_v6 = true;
        }
    }

    /// 直连回退。
    ///
    /// 来自 IPv6 的直连回退 → 清掉标记（之后走 IPv4）；
    /// 本来就是 IPv4 的 → 不动。
    fn after_rollback(&mut self) {
        self.from_v6 = false;
    }
}

/// 升级任务的上下文。
pub(crate) struct UpgradeCtx {
    /// 这条链路。
    pub link: Arc<Link>,
    /// 交换板（所有链路共用）。
    pub board: Arc<Switchboard>,
    /// 升级控制流。
    pub control: control::Control,
    /// 打洞预算。
    pub budget: control::Budget,
    /// 后台升级的窗口时长。
    pub upgrade_window: Duration,
    /// 强制本端的 NAT 行为（调试用）。
    pub nat_override: Option<stun::MappingBehavior>,
    /// 会合地址列表（NAT 画像覆盖时用）。
    pub servers: Vec<SocketAddr>,
    /// 对端的信息。
    pub peer: Member,
    /// 会合地址看到的本方公网地址。
    pub my_public: Option<SocketAddr>,
    /// 会合地址看到的本方映射样本（带分配序号）。
    pub profile_rx: watch::Receiver<Vec<nat::Observed>>,
    /// STUN 采样器。
    pub sampler: Sampler,
    /// 本机的共享预算（池式打洞按设备限流）。
    pub shared: Arc<punch::budget::SharedBudget>,
    /// 这条链路自己的探测包队列。
    pub probe_rx: mpsc::Receiver<ProbeDatagram>,
    /// 路径变化的通知。
    pub path_tx: watch::Sender<PathState>,
}

/// 后台升级：打洞 → 切换 → 验证。
pub(crate) async fn run(ctx: UpgradeCtx) {
    let UpgradeCtx {
        link,
        board,
        mut control,
        budget,
        upgrade_window,
        nat_override,
        servers,
        peer,
        my_public,
        profile_rx,
        sampler,
        shared,
        mut probe_rx,
        path_tx,
    } = ctx;

    let alias = link.alias;
    let is_dialer = link.is_dialer;

    // 起点：采样等待从这一刻起算。
    //
    // IPv6 先行阶段的 2 秒**包含在这 4 秒里** —— 先探 IPv6，探完如果采样
    // 还没好，再等到 4 秒才发协商。发 Hello 的最坏时刻仍是「启动后 4 秒」，
    // 不会因为多了先行阶段而拖爆对端的协商超时。
    let started = Instant::now();
    let sample_wait_until = started + SAMPLE_WAIT;

    // 探测密钥：提前算（IPv6 先行阶段也要用）。
    let keys = quic::probe_keys(&link.conn, is_dialer);

    // ── IPv6 先行 ──
    //
    // 两台设备都有公网 IPv6 时，直连那一段可以走 IPv6：各自从 IPv6 通道
    // 向对端的 IPv6 候选发探测包，收到回应就算这条路双向可通。
    let v6_lane = board.v6_lane();
    let v6_targets = v6::targets(&peer.candidates);
    let has_v6 = v6_lane.is_some() && !v6_targets.is_empty();
    let mut progress = Progress::new();
    // 互探的状态机**等协商完成再建**（见下面的「协商完成」处）：
    // 协商完成 = 双方链路都建好了 —— 先拨号的那端连上之前，后启动的那端
    // 还没链路，探测包会被白白丢掉。
    let mut v6_probe: Option<v6::V6Probe> = None;
    let mut v6_started = false;

    // 先行阶段收到的协商消息：先缓存，进 IPv4 阶段再回放。
    //
    // **不能丢**：对端（尤其是旧客户端）不知道我们要先探 IPv6，
    // 它会照常发协商；这些消息丢了，对端协商 5 秒后超时 —— 连 IPv4 直连
    // 也建不起来，链路停在中继。
    let mut pending: Vec<Msg> = Vec::new();

    // IPv4 阶段才有打洞状态机（先行阶段不用它）。
    let mut punch: Option<Punch> = None;
    // 打洞的截止时刻：整个升级窗口（含先行阶段）。
    let deadline = started + upgrade_window;

    let mut steps: Vec<Step> = Vec::new();
    let mut events: Vec<Event> = Vec::new();
    let mut switch = SwitchCoord::default();
    let mut verify_deadline: Option<Instant> = None;
    let mut verify_nonce = 0u32;
    let mut confirmed = false;

    // IPv6 互探命中的对端直连地址（**只有收到回应才算**）。
    let mut v6_hit: Option<SocketAddr> = None;

    let mut ticker = tokio::time::interval(crate::link::punch::TICK);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        // 链路作废了（被新链路取代 / 被摘掉 / 停机）：别再碰交换板。
        //
        // 它的别名（通常是中继地址）会被新链路复用：晚一步的「切直连 / 登记改写」
        // 会把新链路的东西一起弄坏。
        if link.is_released() {
            tracing::info!("链路 {} 已作废，升级任务退出", link.peer_id);
            break;
        }
        tokio::select! {
            msg = control.rx.recv() => {
                let Some(msg) = msg else { break };
                match msg {
                    Msg::Switching => {
                        // 对端要切过来了。
                        //
                        // 如果我们早就打通了（而且比它先发通知），此刻正是切换的时机：
                        // 切换的判定只写在 `SwitchCoord` 里，两种时序都能走到底。
                        switch.on_peer_ready();
                        try_switch(
                            &board, &link, &control, alias, &mut switch, v6_lane,
                            v6_probe.is_some(),
                            &mut verify_nonce, &mut verify_deadline,
                        );
                        tracing::info!("对端也找到直连路径了");
                    }
                    Msg::Verify { nonce, .. } => {
                        // 收到了对端发来的验证数据：回执就说明这条路双向可通
                        let _ = control.tx.send(Msg::Verified { nonce });
                    }
                    Msg::Verified { nonce } => {
                        if Some(nonce) == Some(verify_nonce) {
                            if let Some((lane, direct)) = switch.switched {
                                let _ = control.tx.send(Msg::Confirmed { nonce });
                                confirmed = true;
                                let _ = path_tx.send(PathState::new(
                                    PathKind::Direct,
                                    lane,
                                    path_via(lane, v6_lane),
                                ));
                                tracing::info!("直连路径已确认：{direct}");
                            }
                        }
                    }
                    Msg::Confirmed { .. } => {
                        if !confirmed {
                            if let Some((lane, direct)) = switch.switched {
                                confirmed = true;
                                let _ = path_tx.send(PathState::new(
                                    PathKind::Direct,
                                    lane,
                                    path_via(lane, v6_lane),
                                ));
                                tracing::info!("直连路径已确认：{direct}");
                            }
                        }
                    }
                    Msg::Rollback => {
                        tracing::warn!("对端说直连验证没通过，退回中继");
                        // **先记住切过去的是哪条路**（下面要用它标记「这条路走不通」）。
                        let switched = switch.switched;
                        rollback(&board, &link, alias, switched, &path_tx);
                        // **别把 IPv4 的命中一起清掉**：IPv4 打洞早就命中了
                        // （那正是进 IPv6 优先窗口的前提），清掉就再也起不来直连。
                        // 只放弃 IPv6 那条（它已经作废）。
                        drop_v6_hit(&board, &mut switch, alias, v6_lane);
                        // **把「已经切过去」这个状态清掉**：
                        // 不清的话 `take_switch` 一直返回 false（它以为已经切过了），
                        // 这一轮升级就**再也切不了直连** ——
                        // 链路会一直停在中继上，直到升级窗口结束。
                        switch.on_rollback(switched);
                        // **那条路走不通**（对端验证没过）→ 记住它，
                        // 之后的打洞不再选它（否则一遍遍试同一条坏路）。
                        if let Some((lane, direct)) = switched {
                            if let Some(p) = punch.as_mut() {
                                p.mark_failed(lane, direct);
                            }
                        }
                        confirmed = false;
                        verify_deadline = None;
                        // 来自 IPv6 的直连回退 → 之后走 IPv4。
                        progress.after_rollback();
                    }
                    Msg::Cancel(reason) => {
                        match punch.as_ref() {
                            Some(p) => tracing::info!(
                                "对端结束打洞：{reason}（本端 {}；{}）",
                                p.role_label(),
                                p.stats().summary()
                            ),
                            None => tracing::info!("对端结束打洞：{reason}"),
                        }
                        // 对端已经切到直连了（`direct`），而我们还没切 → **立刻跟上**。
                        //
                        // 不能等 IPv6 的优先窗口：对端确认完就退出，
                        // 它退出之后没人回应我们的验证 —— 等下去这条连接就废了。
                        // 对端用这条路切过去，说明它已经验证过这条路是通的。
                        if reason == "direct" && switch.switched.is_none() {
                            if let Some((lane, direct)) = switch.hit {
                                switch.force_switch(lane, direct);
                                board.add_rewrite(lane, direct, alias);
                                do_switch(&board, &link, alias, lane, direct);
                                confirmed = true;
                                let _ = path_tx.send(PathState::new(
                                    PathKind::Direct,
                                    lane,
                                    path_via(lane, v6_lane),
                                ));
                                tracing::info!("对端已切直连，本端跟上：{direct}");
                            }
                        }
                        // 对端不打了 → 本链路开的备用通道（池式打洞那一批）要收回来。
                        // 不收的话它们会一直占着 fd 和端口（实测打洞前后 129 → 129）。
                        //
                        // 直连是不是已经在用：
                        // * 「direct」= 对端已经切到直连了；
                        // * 我们自己已经切过去了（`switched`）也算。
                        // 直连没在用的话，一条备用通道都不留。
                        let direct = reason == "direct" || switch.switched.is_some();
                        reclaim_lanes(&board, link.lanes_ref(), punch.as_ref(), direct);
                        // 兜底规则的通道集合跟着变
                        arm_fallback(&board, &link);
                        break;
                    }
                    other => {
                        // 打洞状态机还没建起来时（还在等采样、或在先行阶段），
                        // 消息**先缓存**，进 IPv4 阶段再回放。
                        //
                        // **不能丢**：对端（尤其是旧客户端）不知道我们要先探 IPv6，
                        // 它会照常发协商；这些消息丢了，对端协商 5 秒后超时 ——
                        // 连 IPv4 直连也建不起来，链路停在中继。
                        match punch.as_mut() {
                            Some(punch) => {
                                punch.on_msg(other, Instant::now(), &mut steps, &mut events);
                            }
                            None => pending.push(other),
                        }
                    }
                }
            }
            Some(packet) = probe_rx.recv() => {
                // IPv6 通道上的包 → 互探；其余 → 打洞状态机。
                // 两者是**并行**的，所以这一拍可能两边都要看。
                let mut taken = false;
                if let Some(probe) = v6_probe.as_mut() {
                    if packet.lane == probe.lane() && packet.from.is_ipv6() {
                        let lane = probe.lane();
                        let mut out = Vec::new();
                        let hit = probe.on_probe(packet.from, &packet.data, &mut out);
                        for step in out {
                            let v6::V6Step::Send { to, bytes } = step;
                            board.try_send_to(lane, to, &bytes);
                        }
                        if let Some(direct) = hit {
                            // **收到回应才算命中**（只收到对方的探测不算）。
                            v6_hit = Some(direct);
                            progress.on_punched(true);
                            link.set_v6_active(true);
                            on_punched(
                                &board, &link, &control, alias, lane, direct,
                                &mut switch, v6_lane,
                                // IPv6 命中：立刻切，不用等优先窗口。
                                false,
                                &mut verify_nonce, &mut verify_deadline,
                            );
                        }
                        taken = true;
                    }
                }
                if !taken {
                    if let Some(punch) = punch.as_mut() {
                        punch.on_probe(
                            packet.lane,
                            packet.from,
                            &packet.data,
                            Instant::now(),
                            &mut events,
                        );
                    }
                }
            }
            _ = ticker.tick() => {
                // ── IPv6 互探（与下面的 IPv4 打洞并行）──
                if let Some(probe) = v6_probe.as_mut() {
                        let lane = probe.lane();
                        let mut out = Vec::new();
                        let alive = probe.tick(Instant::now(), &mut out);
                        for step in out {
                            let v6::V6Step::Send { to, bytes } = step;
                            board.try_send_to(lane, to, &bytes);
                        }
                        if !alive {
                            // 先行阶段到点了。
                            let sent = probe.probes_sent();
                            // 收包侧的计数：分清「一个包都没收到」「收到探测没收到回应」
                            // 「收到回应但地址对不上」三种情况。
                            let rx_probe = probe.probes_rx();
                            let rx_ack = probe.acks_rx();
                            let probed = probe.peer_probed();
                            let acked = probe.acked_peer();
                            v6_probe = None;
                            match v6_hit {
                                Some(direct) if switch.switched.is_some() => {
                                    // 命中了、也切过去了 → 不再打洞。
                                    tracing::info!("IPv6 直连已生效：{direct}");
                                    }
                                Some(_) => {
                                    // 命中了但对端没跟上（没发 `Switching`）→ 作废，走 IPv4。
                                    tracing::info!("IPv6 命中但对端没跟上，改用 IPv4 打洞");
                                    link.set_v6_active(false);
                                    drop_v6_hit(&board, &mut switch, alias, v6_lane);
                                }
                                None => {
                                    tracing::info!(
                                        "IPv6 探测未通（已发 {sent} 个，收到对端探测 {rx_probe} 次、收到回应 {rx_ack} 次，\
                                         对端探测来源 {probed:?}，回应来源 {acked:?}），改用 IPv4 打洞"
                                    );
                                    link.set_v6_active(false);
                                    drop_v6_hit(&board, &mut switch, alias, v6_lane);
                                }
                            }
                        }
                }
                // ── 协商 / IPv4 打洞 ──
                //
                // **IPv6 探测与 IPv4 打洞并行**：谁先命中用谁。
                //
                // 为什么不是「先探 2 秒 IPv6，不通再打洞」：那个固定窗口
                // 会整个落空 —— 先拨号的那端连上之前，后启动的那端还没链路，
                // 探测包发过去也没人收（回环里实测两端就绪相差 2.03 秒）。
                // 并行之后：IPv6 命中就用 IPv6（一样快），IPv4 命中就用 IPv4（一样快）。
                if let Some(punch) = punch.as_mut() {
                    //
                    // 协商完成（双方都就绪了）且本机能走 IPv6 → 插上 IPv6 互探。
                    // **必须等协商完成**：协商完成意味着双方链路都建好了，
                    // 否则探测包会发在对端还没链路的时候（那会儿它根本收不到）。
                    if has_v6 && !v6_started && punch.is_probing() {
                        v6_started = true;
                        let lane = v6_lane.expect("有 IPv6 就一定有通道");
                        tracing::info!(
                            "IPv6 直连探测开始：通道 {lane}，目标 {} 个（与 IPv4 打洞并行）：{v6_targets:?}",
                            v6_targets.len()
                        );
                        // 窗口：互探最多探 `V6_PHASE`（不够长的话，
                        // 两端就绪的时间差会让探测整个落空）。
                        let until = (Instant::now() + v6::V6_PHASE).min(deadline);
                        v6_probe = Some(v6::V6Probe::new(
                            keys.clone(),
                            if is_dialer {
                                probe::Sender::Dialer
                            } else {
                                probe::Sender::Listener
                            },
                            lane,
                            v6_targets.clone(),
                            Instant::now(),
                            until,
                        ));
                    }
                    punch.tick(Instant::now(), &mut steps, &mut events);
                    // IPv4 命中后要等 IPv6 的优先窗口，这一刀补在这里。
                    try_switch(
                        &board, &link, &control, alias, &mut switch, v6_lane,
                        v6_probe.is_some(),
                        &mut verify_nonce, &mut verify_deadline,
                    );
                } else if Instant::now() >= sample_wait_until {
                    // ── 采样到齐 → 建打洞状态机，开始协商 ──
                    //
                    // 发 Hello 的最坏时刻是「启动后 4 秒」。
                    start_punch(
                        &board,
                        &control,
                        &link,
                        is_dialer,
                        &keys,
                        budget,
                        &sampler,
                        &profile_rx,
                        &shared,
                        nat_override,
                        my_public,
                        &servers,
                        &peer,
                        deadline,
                        sample_wait_until,
                        &mut pending,
                        &mut punch,
                        &mut steps,
                        &mut events,
                    )
                    .await;
                }
            }
        }

        // 打洞事件的处理
        for event in events.drain(..) {
            // 链路作废了：这些事件都是过期信息，别再登记改写、别再切路径
            if link.is_released() {
                break;
            }
            match event {
                Event::Punched { lane, peer: direct } => {
                    progress.on_punched(false);
                    on_punched(
                        &board,
                        &link,
                        &control,
                        alias,
                        lane,
                        direct,
                        &mut switch,
                        v6_lane,
                        v6_probe.is_some(),
                        &mut verify_nonce,
                        &mut verify_deadline,
                    );
                }
                Event::Finished { reason } => {
                    // 记下结论（断链日志要用）：现场「为什么只能中继」看这一条就行。
                    let rounds = punch.as_ref().map(|p| p.stats().rounds as u32).unwrap_or(0);
                    link.note_punch(&reason, rounds);
                    match punch.as_ref() {
                        Some(p) => tracing::info!(
                            "打洞结束：{reason}（{}；{}）",
                            p.role_label(),
                            p.stats().summary()
                        ),
                        None => tracing::info!("打洞结束：{reason}"),
                    }
                    // 状态机产出的步骤必须执行：
                    // `Step::Send(Cancel)` 告诉对端我们放弃了，
                    // `Step::CloseLanes` 关掉不再需要的备用通道。
                    // （以前这里直接 break，那一步就被丢掉了。）
                    run_steps(
                        &board,
                        &control,
                        link.lanes_ref(),
                        punch.as_mut(),
                        &mut steps,
                    )
                    .await;
                    // 打洞没走通的话，一条备用通道都不留
                    //（中继路径只走 0 号主通道，留着就是白占 fd 和端口）。
                    let direct = switch.switched.is_some();
                    reclaim_lanes(&board, link.lanes_ref(), punch.as_ref(), direct);
                    arm_fallback(&board, &link);
                    break;
                }
            }
        }

        // 直连确认了：停止打洞，别再发探测包了
        if confirmed && punch.as_ref().is_some_and(|p| !p.is_done()) {
            if let Some(punch) = punch.as_mut() {
                punch.stop(&mut steps);
            }
            tracing::info!("打洞已停止，连接保持在直连路径上");
            // 记下结论（断链日志要用）。
            let rounds = punch.as_ref().map(|p| p.stats().rounds as u32).unwrap_or(0);
            link.note_punch("direct", rounds);
            // 备用通道收回来：直连只跑在「命中的那条」上，
            // 其余的留着就是白占 fd 和端口（池式打洞一口气开 128 条）。
            reclaim_lanes(&board, link.lanes_ref(), punch.as_ref(), true);
            arm_fallback(&board, &link);
            break;
        }

        // 验证超时：退回中继
        if let Some(limit) = verify_deadline {
            if Instant::now() >= limit && !confirmed {
                tracing::warn!("直连路径验证超时，退回中继");
                let _ = control.tx.send(Msg::Rollback);
                let switched = switch.switched;
                rollback(&board, &link, alias, switched, &path_tx);
                // 同上：只放弃 IPv6 的命中，IPv4 的留着（见 `Msg::Rollback` 分支）。
                drop_v6_hit(&board, &mut switch, alias, v6_lane);
                // **清掉「已经切过去」**：这一轮还能再切（见 `on_rollback`）。
                switch.on_rollback(switched);
                // **那条路走不通**（验证超时）→ 记住它，之后不再选它。
                if let Some((lane, direct)) = switched {
                    if let Some(p) = punch.as_mut() {
                        p.mark_failed(lane, direct);
                    }
                }
                verify_deadline = None;
            }
        }

        let lane_count = link.lanes().len();
        run_steps(
            &board,
            &control,
            link.lanes_ref(),
            punch.as_mut(),
            &mut steps,
        )
        .await;
        // 通道可能有增减：兜底规则的通道集合要跟着变
        if link.lanes().len() != lane_count {
            arm_fallback(&board, &link);
        }
    }

    if confirmed && !link.is_released() {
        // 直连已经用上了：告诉对端别再打洞了
        // （正常路径上 punch.stop() 已经发过了，这里只是兜底）
        let _ = control.tx.send(Msg::Cancel("direct".into()));
    }
}

/// **按链路收窄通道上限**。
///
/// 交换板是**整台设备共享**的（512 条）：几十个对端同时打洞时，
/// 一条链路开满 128 条就把别人的额度抢光 —— 后开的开不到通道，打不成直连。
///
/// 池大小是**两端取小**（[`control::Budget::merge`]）：本机报小一点，
/// 协商出来的就是小的那（两端一致，不会对不上）。
///
/// 至少留 1 条：一条都开不了的话，这条链路干脆别打池（回退普通打洞）。
fn narrow_budget(board: &Arc<Switchboard>, budget: control::Budget) -> control::Budget {
    let remaining = board.remaining_lanes();
    let capped = (remaining as u16).min(budget.pool_size).max(1);
    if capped == budget.pool_size {
        return budget;
    }
    tracing::info!(
        "板上的通道快满了（还剩 {remaining} 条），这条链路的池从 {} 条收窄到 {capped} 条",
        budget.pool_size
    );
    control::Budget {
        pool_size: capped,
        ..budget
    }
}

/// 执行打洞状态机吐出来的动作。
///
/// `punch` 是 `None` 时（IPv6 先行阶段还没有打洞状态机），
/// 与打洞有关的步骤一律跳过。
async fn run_steps(
    board: &Arc<Switchboard>,
    control: &control::Control,
    lanes: &Lanes,
    mut punch: Option<&mut Punch>,
    steps: &mut Vec<Step>,
) {
    // 步骤会派生新步骤（开完备用通道可能要发 Ready），所以得排队跑到底，
    // 不能只把收到的那一批执行一遍。
    let mut queue: VecDeque<Step> = steps.drain(..).collect();
    while let Some(step) = queue.pop_front() {
        match step {
            Step::Send(msg) => {
                let _ = control.tx.send(msg);
            }
            Step::SendProbe { lane, to, packet } => {
                let Some(punch) = punch.as_ref() else {
                    continue;
                };
                let bytes = punch.encode_probe(&packet);
                board.try_send_to(lane, to, &bytes);
            }
            Step::OpenLanes(count) => {
                // **在阻塞线程里开通道**（2026-11-26 修的真 bug）：
                //
                // 安卓上每开一条通道都要跑一次 `protect(fd)` —— 那是**跨线程的
                // JNI 调用**（要调到 Kotlin 那边），一次几毫秒。
                // 池式打洞一口气开 128 条 → **几秒**。
                //
                // 在异步任务里直接开 → **占住一个 Tokio 工作线程**几秒：
                // 运行时的工作线程数有限，几个链路一起开池就把运行时占满了
                // ⇒ 收包、发包、探测全部停摆 → **直接错过打洞窗口**
                // （现场表现：安卓端「基本不能直连」）。
                let board = board.clone();
                let opened = tokio::task::spawn_blocking(move || {
                    let mut opened = Vec::new();
                    for _ in 0..count {
                        match board.open_lane() {
                            Ok(lane) => opened.push(lane),
                            Err(e) => {
                                tracing::warn!("开备用通道失败：{e}");
                                break;
                            }
                        }
                    }
                    opened
                })
                .await
                .unwrap_or_default();
                // 新开的通道记到**本链路**名下：关通道、武装通道都只认自己那几个
                lanes.add(&opened);
                let mut inner = Vec::new();
                if let Some(punch) = punch.as_deref_mut() {
                    punch.lanes_opened(opened, Instant::now(), &mut inner);
                }
                // 通道开好后可能产生新步骤——池式打洞时接听端这时才发 `Ready`。
                // 这些步骤必须继续执行，漏掉它协商就永远走不完。
                queue.extend(inner);
            }
            Step::CloseLanes => {
                // 只关本链路自己的通道，而且要留着正在用的那条
                let keep = match punch.as_ref() {
                    Some(punch) => keep_lanes(Some(punch), true),
                    None => Vec::new(),
                };
                close_lanes(board, lanes, &keep);
            }
        }
    }
}

/// 打洞命中（或 IPv6 互探命中）了一条直连路径：登记改写、通知对端、必要时切换。
///
/// IPv4 打洞与 IPv6 互探走的是**同一条**切换路径 —— 改写、通知、切换、验证
/// 一步都不能少，差了哪一步就会出现「界面显示直连但实际不通」。
#[allow(clippy::too_many_arguments)]
fn on_punched(
    board: &Arc<Switchboard>,
    link: &Arc<Link>,
    control: &control::Control,
    alias: SocketAddr,
    lane: usize,
    direct: SocketAddr,
    switch: &mut SwitchCoord,
    v6_lane: Option<usize>,
    v6_window_open: bool,
    verify_nonce: &mut u32,
    verify_deadline: &mut Option<Instant>,
) {
    // **先打开入站改写**，再通知对端。
    //
    // 两端不是同时切过去的：谁先切，谁发来的直连包就落在还没切的那端手里。
    // 而 quinn 的拨号端会把「来源地址不是当前对端」的包直接丢弃，
    // 所以改写必须**在命中那一刻**就位，不能等到切换 —— 对端可能已经切过来了。
    //
    // 改写是精确的：只认「这条通道 + 打洞探测拿到的那个地址」。
    board.add_rewrite(lane, direct, alias);
    // 窄兜底：直连之后对端实际发包的地址可能 ≠ 命中地址
    //（对称 NAT 给备用通道分配的端口从不在候选里），
    // 精确改写对不上时靠它兜住。**只作用于本链路**。
    arm_fallback(board, link);
    if switch.switched.is_some() {
        return;
    }
    // 只报第一条、只通知一次：池式打洞里每条通道都可能被撞上，
    // 挨个通知会把对端淹在消息里。
    if !switch.announced {
        switch.announced = true;
        tracing::info!("找到直连路径：通道 {lane} → {direct}");
        // 通知对端：我要切了
        let _ = control.tx.send(Msg::Switching);
    }
    // 记下命中（只记第一条）；切不切由 `try_switch` 判定
    //（IPv4 命中要先给 IPv6 一点优先的时间）。
    switch.on_hit(lane, direct, Instant::now(), v6_lane);
    try_switch(
        board,
        link,
        control,
        alias,
        switch,
        v6_lane,
        v6_window_open,
        verify_nonce,
        verify_deadline,
    );
}

/// 放弃 IPv6 的那条命中（IPv6 路径作废）。
///
/// * 当前命中是 IPv6 → 放弃它，恢复之前记下的 IPv4 命中（并重新登记它的入站改写）；
/// * 当前命中本来就是 IPv4 → **不动它**（那条路可能已经通了）。
///
/// 为什么不能 `switch.reset()`：IPv4 打洞早在并行阶段就命中了，
/// 清掉它就再也起不来直连 —— 明明 IPv4 直连是通的，界面却一直显示「中继」。
fn drop_v6_hit(
    board: &Arc<Switchboard>,
    switch: &mut SwitchCoord,
    alias: SocketAddr,
    v6_lane: Option<usize>,
) {
    let was_v6 = switch.hit.is_some_and(|(lane, _)| Some(lane) == v6_lane);
    switch.drop_hit(v6_lane);
    if was_v6 {
        // 撤掉为 IPv6 登记的精确改写。
        board.clear_rewrites(alias);
        // IPv4 的命中恢复了 → 它的入站改写要重新登记（上面清掉了）。
        if let Some((lane, direct)) = switch.hit {
            board.add_rewrite(lane, direct, alias);
        }
    }
}

/// 该切了吗？切了就执行切换与验证。
///
/// 「什么时候切」的判定只写一处（[`SwitchCoord::take_switch`]）——
/// 写两处就一定有一种时序走不到底。
#[allow(clippy::too_many_arguments)]
fn try_switch(
    board: &Arc<Switchboard>,
    link: &Arc<Link>,
    control: &control::Control,
    alias: SocketAddr,
    switch: &mut SwitchCoord,
    v6_lane: Option<usize>,
    v6_window_open: bool,
    verify_nonce: &mut u32,
    verify_deadline: &mut Option<Instant>,
) {
    if !switch.take_switch(Instant::now(), v6_window_open, v6_lane) {
        return;
    }
    let (lane, direct) = switch.switched.expect("切换了就一定有路径");
    // **先打开入站改写**，再切换。
    //
    // 两端不是同时切过去的：谁先切，谁发来的直连包就落在还没切的那端手里。
    // 而 quinn 的拨号端会把「来源地址不是当前对端」的包直接丢弃，
    // 所以改写必须赶在切换之前就位。
    //
    // 改写是精确的：只认「这条通道 + 打洞探测拿到的那个地址」。
    board.add_rewrite(lane, direct, alias);
    do_switch(board, link, alias, lane, direct);
    start_verify(control, verify_nonce, verify_deadline);
}

/// 直连走的是哪一族的地址：走 IPv6 通道就是 IPv6。
fn path_via(lane: usize, v6_lane: Option<usize>) -> PathVia {
    if Some(lane) == v6_lane {
        PathVia::V6
    } else {
        PathVia::V4
    }
}

/// 建打洞状态机：等 NAT 画像 → 建状态机 → 开始协商 → 回放缓存的消息。
///
/// **回放那一步不能少**：对端（尤其是旧客户端）不知道我们要先探 IPv6，
/// 它会照常发协商；这些消息在先行阶段被缓存下来了，不回放的话对端协商超时，
/// 连 IPv4 直连也建不起来。
#[allow(clippy::too_many_arguments)]
async fn start_punch(
    board: &Arc<Switchboard>,
    control: &control::Control,
    link: &Arc<Link>,
    is_dialer: bool,
    keys: &probe::Keys,
    budget: control::Budget,
    sampler: &Sampler,
    profile_rx: &watch::Receiver<Vec<nat::Observed>>,
    shared: &Arc<punch::budget::SharedBudget>,
    nat_override: Option<stun::MappingBehavior>,
    my_public: Option<SocketAddr>,
    servers: &[SocketAddr],
    peer: &Member,
    deadline: Instant,
    sample_wait_until: Instant,
    pending: &mut Vec<Msg>,
    punch: &mut Option<Punch>,
    steps: &mut Vec<Step>,
    events: &mut Vec<Event>,
) {
    // 等 NAT 画像的结果。
    //
    // 两类样本都能用：
    // * **会合地址**：同一个 socket 分别向 7000 / 7002 注册，看回来的映射端口一不一样。
    //   这是最可靠的一类——会合服务器是自己控制的，必然可达；
    // * **公共 STUN**：多几个目的地，判断更准，但经常被墙（拿不到就当没有）。
    //
    // 至少要两个不同目的地的样本才能下结论。
    while !(sampler.ready() || profile_rx.borrow().len() >= 2) {
        if Instant::now() >= sample_wait_until {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // 合并两类样本（按目的地去重，按分配先后排）
    let samples = nat::profile_samples(&profile_rx.borrow(), &sampler.samples());
    // 调试用：把报给对端的采样换掉，让两端对 NAT 行为有一致的结论
    let samples = apply_nat_override(samples, nat_override, my_public, servers);
    let analysis = nat::analyze(&samples, Instant::now());
    let behavior = analysis.mapping;
    // 目的地都来自同一个 IP 时，「映射行为」的结论可能偏乐观（换一条线路端口就变了）。
    let caveat = if analysis.distinct_ips == 1 && analysis.samples >= 2 {
        "（目的地只来自同一个 IP，映射行为的结论可能偏乐观）"
    } else {
        ""
    };
    tracing::info!(
        "对端 {}：本机 NAT：{}（样本 {} 条：{}）{}",
        link.peer_id,
        behavior.label(),
        samples.len(),
        samples
            .iter()
            .map(|s| format!("{}→{}", s.server, s.mapped))
            .collect::<Vec<_>>()
            .join("、"),
        caveat
    );

    // **按链路收窄通道上限**（板是全设备共享的）。
    let budget = narrow_budget(board, budget);

    let mut p = Punch::new(
        is_dialer,
        keys.clone(),
        budget,
        samples,
        my_public,
        peer.public,
        peer.candidates.clone(),
        deadline,
        shared.clone(),
    );
    p.begin(Instant::now(), steps);
    run_steps(board, control, link.lanes_ref(), Some(&mut p), steps).await;
    // **回放先行阶段缓存的协商消息**。
    for msg in pending.drain(..) {
        p.on_msg(msg, Instant::now(), steps, events);
    }
    run_steps(board, control, link.lanes_ref(), Some(&mut p), steps).await;
    arm_fallback(board, link);
    *punch = Some(p);
}

// ── 通道回收 ────────────────────────────────────────────────────────────────

/// 打洞结束后该保留哪些通道。
///
/// * **直连没走通**（`direct` = `false`）：一条都不留。中继路径只走 0 号主通道，
///   池式打洞开的那一批留着就是白占 fd 和端口（安卓那点 fd 不够用）。
/// * **直连已经在用**（`direct` = `true`）：留两条：
///   - **命中的那条**（[`Punch::active_lane`]）：直连的出站就走它
///     （[`Switchboard::set_route`] 记下的 hop 就是这条通道）；
///   - **打洞用的第一条**（[`Punch::lanes`] 的第一条）：池式打洞里，
///     对端记住的「我们的对外地址」是它收到我们**第一个**探测包时记下的那条，
///     对端切直连之后就是往那儿发包的。回执先到、探测后到时，
///     这两条通道不是同一条——少留一条，对端发来的包就全丢了。
fn keep_lanes(punch: Option<&Punch>, direct: bool) -> Vec<usize> {
    if !direct {
        return Vec::new();
    }
    let Some(punch) = punch else {
        return Vec::new();
    };
    let mut keep = Vec::new();
    if let Some(lane) = punch.active_lane() {
        keep.push(lane);
    }
    if let Some(first) = punch.lanes().first() {
        if !keep.contains(first) {
            keep.push(*first);
        }
    }
    keep
}

/// 关掉本链路的备用通道（`keep` 里的留着）。返回关掉的通道号。
///
/// 只关**本链路自己**开的通道：别家链路的通道不能碰——
/// 通道是全板共享的（socket 共用），但**归属**是链路的，
/// 关错对象会把别的链路的包也一起关掉。
///
/// 关掉的通道，它的入站改写也一起作废（[`Switchboard::close_lanes`] 自己清）：
/// 槽位会被复用，残留的改写会把新通道的包改错。
fn close_lanes(board: &Arc<Switchboard>, lanes: &Lanes, keep: &[usize]) -> Vec<usize> {
    let drop: Vec<usize> = lanes
        .list()
        .into_iter()
        .filter(|lane| !keep.contains(lane))
        .collect();
    if drop.is_empty() {
        return Vec::new();
    }
    board.close_lanes(&drop);
    lanes.remove(&drop);
    drop
}

/// 回收本链路的备用通道：把不再需要的那些关掉。
///
/// `direct` = 直连是不是已经在用：
///
/// * `false`（对端放弃了 / 本端超时放弃）：一条都不留；
/// * `true`（直连已经切过去了）：留直连要用的那几条（见 [`keep_lanes`]）。
///
/// 只关**本链路自己**开的通道：别家链路的通道不能碰。
/// 返回关掉的通道号。
fn reclaim_lanes(
    board: &Arc<Switchboard>,
    lanes: &Lanes,
    punch: Option<&Punch>,
    direct: bool,
) -> Vec<usize> {
    let keep = keep_lanes(punch, direct);
    let dropped = close_lanes(board, lanes, &keep);
    if !dropped.is_empty() {
        tracing::info!("回收本链路的备用通道：关掉 {dropped:?}（保留 {keep:?}）");
    }
    dropped
}

/// 切到直连：告诉交换板把「中继地址」的流量改从直连通道发。
fn do_switch(
    board: &Arc<Switchboard>,
    link: &Arc<Link>,
    alias: SocketAddr,
    lane: usize,
    direct: SocketAddr,
) {
    // 链路作废了：它的别名已经被新链路复用，不能再改道
    if link.is_released() {
        return;
    }
    // **本链路**的通道都要能承载 QUIC：直连的两端可能落在不同通道上。
    // 别家链路的通道不能碰——那会把它们的包也放进来。
    board.arm_lanes(&link.lanes());
    // **直连用的那条通道也要武装**：IPv6 通道不在本链路的通道清单里
    //（它是全板共用的常驻通道），不武装的话从它进来的直连包会被丢掉。
    board.arm_lanes(&[lane]);
    // **不分角色**：接听端也必须把回程改道到直连，否则去程直连、回程绕中继。
    // 先记下这条路径再改道：链路断了的时候要拿它把改道撤掉（见 `Manager::release_link`）。
    link.set_switched(Some((lane, direct)));
    board.set_route(alias, direct, lane);
    // 窄兜底：对端直连后实际发包的地址可能 ≠ 命中地址
    arm_fallback(board, link);
    let via = path_via(lane, link.v6_lane());
    tracing::info!(
        "路径切换：{alias} → {direct}（通道 {lane}，{}）",
        match via {
            PathVia::V6 => "IPv6",
            PathVia::V4 => "IPv4",
        }
    );
}

/// 登记窄兜底规则（只作用于本链路）。
///
/// 精确改写只认「打洞探测拿到的命中地址」；对端直连后实际发包的地址可能不是它
/// （对称 NAT 给备用通道分配的端口从不在候选里），这时靠这条规则兜住。
///
/// 规则带着本链路的别名、对端 IP 白名单和本链路的通道：
/// 同一个 IP 被两条链路共用时有歧义 → 放弃改写（宁可卡住也不能改错对象）。
fn arm_fallback(board: &Arc<Switchboard>, link: &Arc<Link>) {
    board.add_rewrite_fallback(link.alias, link.peer_ips().to_vec(), link.fallback_lanes());
}

/// 发起验证：发一块数据，等对端回执。
fn start_verify(control: &control::Control, nonce: &mut u32, deadline: &mut Option<Instant>) {
    *nonce = control::random_nonce();
    let fill: Vec<u8> = (0..VERIFY_SIZE).map(|_| rand::random::<u8>()).collect();
    let _ = control.tx.send(Msg::Verify {
        nonce: *nonce,
        fill,
    });
    *deadline = Some(Instant::now() + SWITCH_TIMEOUT);
}

/// 退回中继。
///
/// 只撤**本链路**的东西：路由、入站改写、兜底规则、以及本链路的备用通道武装。
fn rollback(
    board: &Arc<Switchboard>,
    link: &Arc<Link>,
    alias: SocketAddr,
    switched: Option<(usize, SocketAddr)>,
    path_tx: &watch::Sender<PathState>,
) {
    if let Some((lane, direct)) = switched {
        board.clear_route(alias, direct);
        link.set_switched(None);
        // 退回中继：除了主通道和这条直连通道，本链路的其余通道不再承载 QUIC。
        //
        // **IPv6 通道不在这里撤武装**（2026-11-27 修）：它是全板共用的常驻通道，
        // 按链路撤会把**别的**还在用 IPv6 直连的链路一起打哑（从 v6 通道进来的包
        // 被丢弃 → 20 秒空闲超时）。没人用时留着武装无害（见
        // [`Switchboard::release`] 的说明）。
        let others: Vec<usize> = link
            .lanes()
            .into_iter()
            .filter(|i| *i != lane && *i != 0)
            .collect();
        board.disarm_lanes(&others);
    }
    // 退回中继：IPv6 直连不再生效
    link.set_v6_active(false);
    // 入站改写全部撤掉：连打洞命中时按 (通道, 来源地址) 登记的也要撤
    board.clear_rewrites(alias);
    // 窄兜底也撤：退回中继之后不该再改写任何包
    board.clear_rewrite_fallback(alias);
    let _ = path_tx.send(PathState::new(PathKind::Relay, 0, PathVia::V4));
}

/// 路径切换的协调状态。
///
/// 两端不是同时切换的：先打通的那端会先发 `Switching` 通知对端，
/// 而收到通知的那端可能早就打通了。
/// 「什么时候切」的判定必须只写一处——写两处就一定有一种时序走不到底。
#[derive(Debug, Default)]
struct SwitchCoord {
    /// 打洞命中的路径：`(通道, 对端直连地址)`。
    hit: Option<(usize, SocketAddr)>,
    /// 已经切过去的路径。
    switched: Option<(usize, SocketAddr)>,
    /// 对端说它也找到直连路径了。
    peer_ready: bool,
    /// 已经通知过对端「我找到直连路径了」。
    announced: bool,
    /// 命中（第一条）的时刻：IPv6 优先的等待窗口从它开始算。
    hit_at: Option<Instant>,
    /// IPv6 覆盖 IPv4 之前，IPv4 那条命中（IPv6 作废时恢复它）。
    hit_backup: Option<(usize, SocketAddr, Instant)>,
}

impl SwitchCoord {
    /// 打洞命中（IPv4 打洞或 IPv6 互探）。
    ///
    /// **IPv6 命中可以覆盖 IPv4 命中**：IPv6 探测与 IPv4 打洞是并行的，
    /// IPv4 打洞通常更快（探测更密），只记第一条的话 IPv6 永远赢不了。
    /// 已经切过去（`switched`）就改不了了 —— 那时由 `try_switch` 挡住。
    fn on_hit(&mut self, lane: usize, direct: SocketAddr, now: Instant, v6_lane: Option<usize>) {
        let is_v6 = v6_lane == Some(lane);
        let hit_is_v6 = self
            .hit
            .is_some_and(|(hit_lane, _)| v6_lane == Some(hit_lane));
        if self.hit.is_none() {
            self.hit = Some((lane, direct));
            self.hit_at = Some(now);
        } else if is_v6 && !hit_is_v6 {
            // IPv6 覆盖 IPv4：**把 IPv4 那条留着当备用** ——
            // 万一对端没跟上（它的回应包丢了），IPv6 作废后还能退回 IPv4。
            let at = self.hit_at.unwrap_or(now);
            self.hit_backup = self.hit.map(|(l, d)| (l, d, at));
            self.hit = Some((lane, direct));
            self.hit_at = Some(now);
        }
    }

    /// 放弃当前这条命中（IPv6 作废）：如果之前有 IPv4 的命中，恢复它。
    ///
    /// **只放弃 IPv6 的命中**：当前命中本来就是 IPv4 的话不动它 ——
    /// 那条路可能已经通了，放弃它就再也起不来直连。
    fn drop_hit(&mut self, v6_lane: Option<usize>) {
        let hit_is_v6 = self.hit.is_some_and(|(lane, _)| Some(lane) == v6_lane);
        if !hit_is_v6 {
            return;
        }
        match self.hit_backup.take() {
            Some((lane, direct, at)) => {
                self.hit = Some((lane, direct));
                self.hit_at = Some(at);
            }
            None => {
                self.hit = None;
                self.hit_at = None;
            }
        }
    }

    /// 对端说它也准备好了。
    fn on_peer_ready(&mut self) {
        self.peer_ready = true;
    }

    /// 退回中继了：**清掉「已经切过去」，并把那条走不通的路从命中里去掉**。
    ///
    /// * `switched` **必须清**：[`SwitchCoord::take_switch`] 看到它有值就直接返回
    ///   false（「已经切过了，别再切」）。回退之后这个前提已经不成立 ——
    ///   不清的话，这一轮升级就**再也切不了直连**，链路会一直停在中继上，
    ///   直到升级窗口结束（30 秒）才有机会重来。
    /// * 命中**只在「命中就是刚退掉那条路」时才清**：那条路验证没过，
    ///   留着它下一拍就会切回同一条坏路（打洞会反复试同一条路）。
    ///   IPv6 回退时命中已经被换成 IPv4 备份了（[`SwitchCoord::drop_hit`]），
    ///   那条 IPv4 路**没被验证过不行**，不能一起清掉。
    fn on_rollback(&mut self, switched: Option<(usize, SocketAddr)>) {
        self.switched = None;
        if let Some((lane, _)) = switched {
            if self.hit.is_some_and(|(hit_lane, _)| hit_lane == lane) {
                self.hit = None;
                self.hit_at = None;
            }
        }
    }

    /// 强制切到某条路径（不等 IPv6 的优先窗口）。
    ///
    /// 用于「对端已经切过去了并准备退出」的情况：再等下去就来不及了 ——
    /// 对端退出后没人回应我们的验证。
    fn force_switch(&mut self, lane: usize, direct: SocketAddr) {
        self.switched = Some((lane, direct));
    }

    /// 命中和对端就绪两件事都齐了才切；切过就不再切。
    ///
    /// **IPv6 优先**：IPv4 命中之后先等 [`v6::V6_HIT_GRACE`]，看 IPv6 会不会命中。
    /// IPv6 探测与 IPv4 打洞是并行的，谁先到不一定是谁对 ——
    /// 不给 IPv6 一点时间，它永远赢不了（IPv4 打洞更快）。
    ///
    /// `v6_window_open` = **IPv6 现在还可能命中吗**（互探还在跑）。
    /// 对端没有 IPv6 候选时它一直是 `false` → IPv4 命中立刻切，**不多等**
    /// （规格书 §6.2 用例 5 的要求）。
    fn take_switch(&mut self, now: Instant, v6_window_open: bool, v6_lane: Option<usize>) -> bool {
        if self.switched.is_some() {
            return false;
        }
        let Some((lane, direct)) = self.hit else {
            return false;
        };
        if !self.peer_ready {
            return false;
        }
        if v6_window_open && Some(lane) != v6_lane {
            // IPv6 互探还在跑、但命中的是 IPv4：给 IPv6 一点优先的时间。
            let Some(at) = self.hit_at else {
                return false;
            };
            if now.duration_since(at) < v6::V6_HIT_GRACE {
                return false;
            }
        }
        self.switched = Some((lane, direct));
        true
    }
}

/// 覆盖 NAT 行为的判定（调试用）。
///
/// 覆盖的是**报出去的采样**，不是本端的判断：两端各自按对方报上来的采样
/// 判断 NAT 行为，只改一端的判断，两端算出来的打洞方案就对不上了。
fn apply_nat_override(
    samples: Vec<stun::MappingSample>,
    behavior: Option<stun::MappingBehavior>,
    my_public: Option<SocketAddr>,
    servers: &[SocketAddr],
) -> Vec<stun::MappingSample> {
    let Some(behavior) = behavior else {
        return samples;
    };
    let Some(mapped) = my_public else {
        tracing::warn!("没有本方公网地址，NAT 行为覆盖不生效");
        return samples;
    };
    // 至少要两个不同目的地，才能下「稳定 / 依赖」的结论
    let servers: Vec<SocketAddr> = if servers.len() >= 2 {
        servers.to_vec()
    } else {
        vec![
            "203.0.113.1:3478".parse().unwrap(),
            "198.51.100.2:3478".parse().unwrap(),
        ]
    };
    let now = Instant::now();
    let older = now - Duration::from_millis(1);
    match behavior {
        stun::MappingBehavior::Unknown => Vec::new(),
        // 稳定映射：两个目的地看到同一个地址
        stun::MappingBehavior::Stable => vec![
            stun::MappingSample {
                server: servers[0],
                mapped,
                at: now,
            },
            stun::MappingSample {
                server: servers[1],
                mapped,
                at: older,
            },
        ],
        // 依赖映射：同一个 IP，端口不一样
        stun::MappingBehavior::Dependent => {
            let other = SocketAddr::new(mapped.ip(), mapped.port().wrapping_add(1));
            vec![
                stun::MappingSample {
                    server: servers[0],
                    mapped,
                    at: now,
                },
                stun::MappingSample {
                    server: servers[1],
                    mapped: other,
                    at: older,
                },
            ]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::probe;
    use crate::stun::MappingSample;
    use std::net::{IpAddr, Ipv4Addr};

    fn addr(ip: [u8; 4], port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port)
    }

    #[tokio::test]
    async fn 通道不够时把池收窄() {
        // 板只有 4 条额度：池不能开 128 条。
        let (board, _inbox) = Switchboard::bind_with("127.0.0.1:0".parse().unwrap(), 4).unwrap();
        let budget = control::Budget::DEFAULT;

        let narrowed = narrow_budget(&board, budget);

        assert!(
            narrowed.pool_size <= 4,
            "池不能超过板上的剩余额度：{:?}",
            narrowed.pool_size
        );
        assert!(narrowed.pool_size >= 1, "至少留一条");
        // 别的项不动（只收窄池大小）。
        assert_eq!(narrowed.probe_pps, budget.probe_pps);
        assert_eq!(narrowed.target_port_count, budget.target_port_count);
    }

    #[tokio::test]
    async fn 通道够时不动预算() {
        let (board, _inbox) = Switchboard::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let budget = control::Budget::DEFAULT;

        assert_eq!(narrow_budget(&board, budget), budget);
    }

    #[tokio::test]
    async fn 收窄后两端取小仍然一致() {
        // 池大小是两端取小 —— 本机报小一点，协商出来就是小的那。
        let (board, _inbox) = Switchboard::bind_with("127.0.0.1:0".parse().unwrap(), 4).unwrap();
        let local = narrow_budget(&board, control::Budget::DEFAULT);
        let remote = control::Budget::DEFAULT;

        assert_eq!(local.merge(remote).pool_size, local.pool_size);
        assert_eq!(remote.merge(local).pool_size, local.pool_size);
    }

    /// 稳定映射（锥形）：两个目的地看到同一个映射地址。
    fn stable_samples(now: Instant, mapped: SocketAddr) -> Vec<MappingSample> {
        vec![
            MappingSample {
                server: addr([1, 1, 1, 1], 3478),
                mapped,
                at: now,
            },
            MappingSample {
                server: addr([1, 1, 1, 2], 3478),
                mapped,
                at: now,
            },
        ]
    }

    /// 依赖映射（对称）：不同目的地看到不同的映射端口。
    fn dependent_samples(now: Instant, ip: [u8; 4], ports: [u16; 2]) -> Vec<MappingSample> {
        vec![
            MappingSample {
                server: addr([8, 8, 8, 1], 3478),
                mapped: addr(ip, ports[0]),
                at: now,
            },
            MappingSample {
                server: addr([8, 8, 8, 2], 3478),
                mapped: addr(ip, ports[1]),
                at: now,
            },
        ]
    }

    /// 池式打洞的协商必须能走完。
    ///
    /// 接听端是池：它得等通道开好才发 `Ready`，而通道是外层开的。
    /// 外层要是把「开完通道」产生的步骤漏掉，`Ready` 就发不出去——
    /// 两端卡在协商阶段，最后协商超时。
    #[tokio::test]
    async fn 池式打洞的协商能走完() {
        let (dialer, _listener, lanes_b, _board_b) = pool_pair(4).await;
        assert!(dialer.is_probing(), "拨号端卡在协商阶段");
        // 池那一侧开的通道要记在自己名下
        assert!(!lanes_b.list().is_empty(), "池开的备用通道应该记进这条链路");
    }

    /// 造一对正在池式打洞的两端。
    ///
    /// 返回 `(拨号端, 池那一侧, 池的通道, 池的交换板)`。
    ///
    /// 拨号端是锥形（当锚点，只用 0 号主通道），接听端是对称（当池，
    /// 会一口气开 `pool_size` 条备用通道）。
    async fn pool_pair(pool_size: u16) -> (Punch, Punch, Lanes, Arc<Switchboard>) {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(30);
        let budget = control::Budget {
            pool_size,
            ..control::Budget::DEFAULT
        };
        let keys = probe::Keys {
            dialer: [1; 32],
            listener: [2; 32],
            generation: [3; 16],
            v6_round: [4; 16],
        };

        let anchor_pub = addr([203, 0, 113, 1], 40000);
        let pool_pub = addr([198, 51, 100, 7], 31000);

        let mut dialer = Punch::new(
            true,
            keys.clone(),
            budget,
            stable_samples(now, anchor_pub),
            Some(anchor_pub),
            Some(pool_pub),
            Vec::new(),
            deadline,
            Arc::new(punch::budget::SharedBudget::new()),
        );
        let mut listener = Punch::new(
            false,
            keys,
            budget,
            dependent_samples(now, [198, 51, 100, 7], [31000, 31001]),
            Some(pool_pub),
            Some(anchor_pub),
            Vec::new(),
            deadline,
            Arc::new(punch::budget::SharedBudget::new()),
        );

        let (mut ctl_a, mut ctl_b) = control::test_pair();
        let (board_a, _inbox_a) = Switchboard::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let (board_b, _inbox_b) = Switchboard::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let lanes_a = Lanes::default();
        let lanes_b = Lanes::default();

        let mut steps = Vec::new();
        dialer.begin(now, &mut steps);
        run_steps(&board_a, &ctl_a, &lanes_a, Some(&mut dialer), &mut steps).await;
        let mut steps = Vec::new();
        listener.begin(now, &mut steps);
        run_steps(&board_b, &ctl_b, &lanes_b, Some(&mut listener), &mut steps).await;

        let mut events = Vec::new();
        // 来回传消息，直到两端都开始探测
        for _ in 0..32 {
            while let Ok(msg) = ctl_b.rx.try_recv() {
                let mut steps = Vec::new();
                listener.on_msg(msg, now, &mut steps, &mut events);
                run_steps(&board_b, &ctl_b, &lanes_b, Some(&mut listener), &mut steps).await;
            }
            while let Ok(msg) = ctl_a.rx.try_recv() {
                let mut steps = Vec::new();
                dialer.on_msg(msg, now, &mut steps, &mut events);
                run_steps(&board_a, &ctl_a, &lanes_a, Some(&mut dialer), &mut steps).await;
            }
            if dialer.is_probing() && listener.is_probing() {
                break;
            }
        }
        assert!(dialer.is_probing(), "拨号端卡在协商阶段");
        assert!(listener.is_probing(), "接听端卡在协商阶段");
        (dialer, listener, lanes_b, board_b)
    }

    /// 交换板上还活着的通道数（0 号主通道算一条）。
    ///
    /// [`Switchboard::lane_count`] 是**槽位总数**（关掉的通道仍占编号），
    /// 真正还在的通道得一条条看。
    fn alive_lanes(board: &Switchboard) -> usize {
        (0..board.lane_count())
            .filter(|idx| board.lane_addr(*idx).is_some())
            .count()
    }

    /// 池式打洞收到对端的 `Cancel` → 备用通道要回收。
    ///
    /// 以前收到 `Cancel` 直接 `break`，池那一侧开的 128 条备用通道就一直占着
    /// （实测打洞前后全板通道数 129 → 129，一分没少）。
    #[tokio::test]
    async fn 收到对端取消后池式打洞的备用通道被回收() {
        let (_dialer, listener, lanes, board) = pool_pair(8).await;
        // 池那一侧开了 8 条备用通道（+ 0 号主通道）
        assert_eq!(lanes.list().len(), 8);
        assert_eq!(alive_lanes(&board), 9);

        // 对端说「打洞结束」（不是「我切直连了」）→ 备用通道一条都不留
        let dropped = reclaim_lanes(&board, &lanes, Some(&listener), false);
        assert_eq!(dropped.len(), 8, "8 条备用通道都要关掉");
        assert!(lanes.list().is_empty(), "本链路的通道清单要清空");
        assert_eq!(alive_lanes(&board), 1, "全板只剩 0 号主通道");
    }

    /// 直连已经在用的时候，不能把「对端往这儿发包的那条通道」关掉。
    ///
    /// 池式打洞里，对端记住的「我们的对外地址」是它收到我们**第一个**探测包时
    /// 记下的那条；直连之后对端就往那儿发包。那条通道关掉 → 对端发来的包全丢。
    #[tokio::test]
    async fn 直连在用时保留对端发包的那条通道() {
        let (_dialer, listener, lanes, board) = pool_pair(8).await;
        assert_eq!(lanes.list().len(), 8);

        // 对端切了直连（`direct` = true）→ 留下直连要用的那条
        let dropped = reclaim_lanes(&board, &lanes, Some(&listener), true);
        assert_eq!(dropped.len(), 7, "只关掉用不上的那 7 条");
        assert_eq!(lanes.list(), vec![listener.lanes()[0]]);
        assert_eq!(alive_lanes(&board), 2, "0 号主通道 + 留用的那条");
    }

    /// 一条链路的 `Cancel` 不能碰到别的链路的通道。
    ///
    /// 通道是全板共享的（socket 共用），但**归属**是链路的：
    /// 关通道只能关自己那几个——这是本轮刚改好的性质，不能因为这次回收又退回去。
    #[tokio::test]
    async fn 一条链路的取消不会影响另一条链路的通道() {
        let (board, _inbox) = Switchboard::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let lanes_a = Lanes::default();
        let lanes_b = Lanes::default();

        // 同一个交换板上，两条链路各开几条备用通道
        let mut opened_a = Vec::new();
        for _ in 0..4 {
            opened_a.push(board.open_lane().unwrap());
        }
        let mut opened_b = Vec::new();
        for _ in 0..3 {
            opened_b.push(board.open_lane().unwrap());
        }
        lanes_a.add(&opened_a);
        lanes_b.add(&opened_b);
        assert_eq!(alive_lanes(&board), 8, "0 号主通道 + A 的 4 条 + B 的 3 条");

        // A 链路收到 Cancel
        let punch = Punch::new(
            false,
            probe::Keys {
                dialer: [1; 32],
                listener: [2; 32],
                generation: [3; 16],
                v6_round: [4; 16],
            },
            control::Budget::DEFAULT,
            Vec::new(),
            None,
            None,
            Vec::new(),
            Instant::now() + Duration::from_secs(30),
            Arc::new(punch::budget::SharedBudget::new()),
        );
        reclaim_lanes(&board, &lanes_a, Some(&punch), false);

        // A 的通道全关掉了，B 的一个都没少
        assert!(lanes_a.list().is_empty(), "A 的备用通道应该都关掉");
        assert_eq!(lanes_b.list(), opened_b, "B 的通道不该被动");
        assert_eq!(alive_lanes(&board), 4, "0 号主通道 + B 的 3 条");
    }

    /// 先打通的一方后收到对端的消息，也要切过去。
    ///
    /// 两端不是同时切换的：谁先打通谁先发通知，先打通的那端如果把切换机会
    /// 用在「发通知的那一刻」，等真收到对端通知时反而不会切了。
    #[test]
    fn 切换时序_先打通的一方也会切() {
        let mut c = SwitchCoord::default();
        let now = Instant::now();
        c.on_hit(0, addr([1, 2, 3, 4], 5000), now, None);
        c.on_peer_ready();
        assert!(
            c.take_switch(now, false, None),
            "本机没有 IPv6 通道，没什么可让的，直接切"
        );
        assert_eq!(c.switched, Some((0, addr([1, 2, 3, 4], 5000))));
    }

    /// 后打通的一方也要切。
    #[test]
    fn 切换时序_后打通的一方也会切() {
        let mut c = SwitchCoord::default();
        let now = Instant::now();
        c.on_peer_ready();
        c.on_hit(3, addr([1, 2, 3, 4], 5001), now, None);
        assert!(
            c.take_switch(now + v6::V6_HIT_GRACE, false, None),
            "打通了，该切"
        );
        assert_eq!(c.switched, Some((3, addr([1, 2, 3, 4], 5001))));
    }

    /// 切过一次就不重复切。
    #[test]
    fn 切换时序_只切一次() {
        let mut c = SwitchCoord::default();
        let now = Instant::now();
        c.on_hit(0, addr([1, 2, 3, 4], 5000), now, None);
        c.on_peer_ready();
        assert!(c.take_switch(now, false, None));
        assert!(!c.take_switch(now, false, None), "已经切过了");
    }

    /// **回退之后还能再切**。
    ///
    /// 以前回退只清了链路上的标记，**协调器里的「已经切过去」还留着** →
    /// `take_switch` 一直返回 false（「已经切过了」）→ 这一轮升级就再也切不了直连，
    /// 链路会一直停在中继上，直到升级窗口结束。
    #[test]
    fn 切换时序_回退之后还能再切() {
        let mut c = SwitchCoord::default();
        let now = Instant::now();
        c.on_hit(0, addr([1, 2, 3, 4], 5000), now, None);
        c.on_peer_ready();
        assert!(c.take_switch(now, false, None), "第一次切");
        let switched = c.switched;

        // 回退（对端说验证没过）→ **那条路不再当命中**：
        // 留着它，下一拍就会切回同一条刚被证伪的路。
        c.on_rollback(switched);
        assert!(
            !c.take_switch(now, false, None),
            "回退之后不该立刻切回刚被证伪的那条路"
        );

        // 打洞找到了**另一条**路 → 能再切。
        c.on_hit(1, addr([1, 2, 3, 4], 5001), now, None);
        assert!(c.take_switch(now, false, None), "回退之后还能再切");
    }

    /// **IPv6 回退不清掉 IPv4 的命中**。
    ///
    /// IPv6 退的时候命中已经被换成 IPv4 备份（[`SwitchCoord::drop_hit`]）——
    /// 那条 IPv4 路**没被证伪**，清了就再也起不来直连。
    #[test]
    fn 切换时序_ipv6_回退保住_ipv4_命中() {
        let mut c = SwitchCoord::default();
        let now = Instant::now();
        // 先命中 IPv4，再被 IPv6 覆盖（IPv4 进了备份）。
        c.on_hit(0, addr([1, 2, 3, 4], 5000), now, Some(3));
        c.on_hit(3, addr([1, 2, 3, 4], 5001), now, Some(3));
        c.on_peer_ready();
        assert!(c.take_switch(now, true, Some(3)), "IPv6 命中立刻切");
        let switched = c.switched;

        // IPv6 回退 → 命中退回 IPv4 那条。
        c.drop_hit(Some(3));
        c.on_rollback(switched);
        assert!(
            c.hit.is_some_and(|(lane, _)| lane == 0),
            "IPv6 回退不能把 IPv4 的命中一起清掉"
        );
    }

    /// **IPv6 命中优先**：IPv6 的命中不等优先窗口，立刻切。
    #[test]
    fn 切换时序_ipv6_命中不用等() {
        let mut c = SwitchCoord::default();
        let now = Instant::now();
        // 3 号是 IPv6 通道
        c.on_hit(3, addr([1, 2, 3, 4], 5000), now, Some(3));
        c.on_peer_ready();
        assert!(c.take_switch(now, true, Some(3)), "IPv6 命中立刻切");
        assert_eq!(c.switched, Some((3, addr([1, 2, 3, 4], 5000))));
    }

    /// **IPv6 命中覆盖 IPv4 命中**：并行时 IPv4 通常先到，但 IPv6 要赢。
    #[test]
    fn 切换时序_ipv6_命中覆盖_ipv4_命中() {
        let mut c = SwitchCoord::default();
        let now = Instant::now();
        c.on_hit(0, addr([1, 2, 3, 4], 5000), now, Some(3));
        c.on_peer_ready();
        // IPv4 命中：先给 IPv6 一点优先的时间
        assert!(!c.take_switch(now, true, Some(3)), "IPv4 命中先等等");
        // IPv6 命中：立刻覆盖
        c.on_hit(3, addr([1, 2, 3, 4], 5001), now, Some(3));
        assert!(c.take_switch(now, true, Some(3)), "IPv6 命中立刻切");
        assert_eq!(c.switched, Some((3, addr([1, 2, 3, 4], 5001))));
    }

    /// 本机没有 IPv6 通道时，IPv4 命中不用等（没有可以让路的）。
    #[test]
    fn 切换时序_没有_ipv6_就不用等() {
        let mut c = SwitchCoord::default();
        let now = Instant::now();
        c.on_hit(0, addr([1, 2, 3, 4], 5000), now, None);
        c.on_peer_ready();
        assert!(c.take_switch(now, false, None), "没有 IPv6 可走，不用让路");
    }

    /// IPv6 的直连回退之后，清掉「从 IPv6 来」的标记（之后走 IPv4）。
    #[test]
    fn ipv6_的直连回退后清掉标记() {
        let mut p = Progress::new();
        p.on_punched(true);
        assert!(p.from_v6);
        p.after_rollback();
        assert!(!p.from_v6);
    }

    /// IPv4 的直连回退，标记本来就是空的。
    #[test]
    fn ipv4_的直连回退标记不动() {
        let mut p = Progress::new();
        p.on_punched(false);
        assert!(!p.from_v6);
        p.after_rollback();
        assert!(!p.from_v6);
    }
}
