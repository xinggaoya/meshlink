//! 协商状态机：两端怎么谈定「这一轮怎么打」。
//!
//! 消息的编解码与校验都在 [`crate::link::control`]，这里只管**时序**：
//!
//! ```text
//!   Idle ──begin──▶ Hello ──方案定下──▶ Preparing ──双方就绪──▶ Probing
//!     │               │                    │                    │
//!     └───────────────┴────────────────────┴────────────────────┴──▶ Done
//! ```
//!
//! 几条关键规则：
//!
//! * **方案由拨号端定**：接听端只核对（「自己也算一遍，对得上才认」——
//!   不让对端指定任意地址）；
//! * **池那一侧要等通道开好**：开好了才发 `Ready`；
//! * **`Hello` 不重发**：控制流是有序可靠的 QUIC 流，不丢消息；
//!   重发还会和旧版拨号端竞态（它收到第二个 `Hello` 会重新定方案、换轮次编号，
//!   两端轮次对不上，整轮作废）。

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::budget::{Lease, SharedBudget};
use super::control::{self, Msg};
use super::Step;

/// 协商的每一步最多等多久。
pub(crate) const NEGOTIATE_TIMEOUT: Duration = Duration::from_secs(5);

/// 协商到了哪一步。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    /// 已发 `Hello`，等对端的 `Hello`（拨号端）或方案（接听端）。
    Hello,
    /// 方案已定，等通道开好、等对端就绪。
    Preparing,
    /// 双方都就绪了，可以探测。
    Probing,
    /// 结束了。
    Done,
}

/// 一条控制消息带来的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// 还在等对端。
    Pending,
    /// 方案定了（本端要采用它）。
    Adopted,
    /// 可以开始探测了。
    Probing,
    /// 这次打洞结束了。
    Finished { reason: String },
}

/// 协商状态机。
pub(crate) struct Negotiation {
    /// 本端是不是拨号端（拨号端定方案）。
    is_dialer: bool,
    /// 到哪一步了。
    phase: Phase,
    /// 进入当前阶段的时刻（算超时用）。
    phase_at: Instant,
    /// 整个升级窗口的截止时刻。
    #[allow(dead_code)]
    deadline: Instant,
    /// 本端的预算。
    #[allow(dead_code)]
    budget: control::Budget,
    /// 发出去的 `Hello`。
    my_hello: Option<control::Hello>,
    /// 对端发来的 `Hello`。
    peer_hello: Option<control::Hello>,
    /// 谈定的方案。
    plan: Option<control::Plan>,
    /// 本端参与打洞的通道（`None` = 还没准备好）。
    lanes: Option<Vec<usize>>,
    /// `Ready` 发过了没有。
    ready_sent: bool,
    /// 对端说「可以开始了」。
    go: bool,
    /// 本机的共享预算（池那一侧用它申请名额）。
    shared: Arc<SharedBudget>,
    /// 池那一侧的名额申请单。
    lease: Option<Lease>,
}

impl Negotiation {
    /// 开始协商：建好状态机，返回要发的 `Hello`。
    pub fn new(
        is_dialer: bool,
        budget: control::Budget,
        deadline: Instant,
        now: Instant,
        my_hello: control::Hello,
        shared: Arc<SharedBudget>,
    ) -> (Self, Msg) {
        let msg = Msg::Hello(my_hello.clone());
        (
            Self {
                is_dialer,
                phase: Phase::Hello,
                phase_at: now,
                deadline,
                budget,
                my_hello: Some(my_hello),
                peer_hello: None,
                plan: None,
                lanes: None,
                ready_sent: false,
                go: false,
                shared,
                lease: None,
            },
            msg,
        )
    }

    /// 到哪一步了。
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// 谈定的方案。
    pub fn plan(&self) -> Option<&control::Plan> {
        self.plan.as_ref()
    }

    /// 对端发来的 `Hello`。
    pub fn peer_hello(&self) -> Option<&control::Hello> {
        self.peer_hello.as_ref()
    }

    /// 本端是不是「池」那一侧。
    fn is_pool(&self) -> bool {
        self.plan.as_ref().is_some_and(|plan| {
            plan.mode == control::Mode::Pool && plan.anchor_is_dialer != self.is_dialer
        })
    }

    /// 收到对端的一条控制消息。
    pub fn on_msg(&mut self, msg: Msg, now: Instant, out: &mut Vec<Step>) -> Outcome {
        if self.phase == Phase::Done {
            return Outcome::Pending;
        }
        tracing::trace!("收到控制消息：{msg:?}（当前状态 {:?}）", self.phase);
        match msg {
            Msg::Hello(peer) => {
                if self.phase != Phase::Hello {
                    return Outcome::Pending;
                }
                self.peer_hello = Some(peer.clone());
                // 方案由拨号端来定；接听端把对端的话记下就行
                if !self.is_dialer {
                    return Outcome::Pending;
                }
                // 对端报的预算要过合法性这一关：它报一个越界的预算
                // （比如 pool_size = 65535），真去开这么多通道只会把本机坑掉。
                if !peer.budget.is_valid() {
                    tracing::info!(
                        "对端报的打洞预算不在合法范围内：{:?}，这一轮不打",
                        peer.budget
                    );
                    return self.finish("ineligible", out);
                }
                let mine = self.my_hello.clone().expect("begin 之后才有 Hello");
                match control::make_plan(&mine, &peer, now) {
                    None => self.finish("ineligible", out),
                    Some(mut plan) => {
                        plan.round = control::random_round();
                        out.push(Step::Send(Msg::Prepare(plan.clone())));
                        self.plan = Some(plan);
                        self.phase = Phase::Preparing;
                        self.phase_at = now;
                        self.allocate(out);
                        Outcome::Adopted
                    }
                }
            }
            Msg::Prepare(plan) => {
                if self.is_dialer || self.phase != Phase::Hello || plan.round == [0; 16] {
                    return Outcome::Pending;
                }
                // 控制流是有序的：对端的 Hello 一定先于它的 Prepare 到达
                let (Some(mine), Some(theirs)) = (self.my_hello.clone(), self.peer_hello.clone())
                else {
                    return Outcome::Pending;
                };
                // 自己也算一遍，对得上才认——不让对端指定任意地址
                match control::make_plan(&theirs, &mine, now) {
                    Some(expected) if expected.same_as(&plan) => {
                        self.plan = Some(plan);
                        self.phase = Phase::Preparing;
                        self.phase_at = now;
                        self.allocate(out);
                        // 通道还没开好（池那一侧要等外层开完），这里不会进探测阶段
                        self.settle(now, out);
                        Outcome::Adopted
                    }
                    // 算不出方案 = 两端的预算合并后不合法（对端可能是旧版本）
                    None => self.finish("ineligible", out),
                    _ => self.finish("conflict", out),
                }
            }
            Msg::Ready => {
                if self.is_dialer && self.phase == Phase::Preparing {
                    self.go = true;
                    out.push(Step::Send(Msg::Start));
                    self.settle(now, out)
                } else {
                    Outcome::Pending
                }
            }
            Msg::Start => {
                if !self.is_dialer && self.phase == Phase::Preparing {
                    self.go = true;
                    out.push(Step::Send(Msg::Started));
                    self.settle(now, out)
                } else {
                    Outcome::Pending
                }
            }
            Msg::Started => Outcome::Pending,
            Msg::Cancel(reason) => {
                self.phase = Phase::Done;
                out.push(Step::CloseLanes);
                Outcome::Finished {
                    reason: format!("对端取消：{reason}"),
                }
            }
            _ => Outcome::Pending,
        }
    }

    /// 按角色准备本地资源：池要开通道（先拿名额），锚点只用主通道。
    fn allocate(&mut self, out: &mut Vec<Step>) {
        if self.is_pool() {
            // 池那一侧要开 128 条通道：先在共享预算里排队，拿到名额才开。
            self.lease = Some(self.shared.acquire());
            self.request_lane_budget(out);
        } else {
            self.lanes = Some(vec![0]);
        }
    }

    /// 池那一侧：拿到名额就开通道（只开一次）。
    fn request_lane_budget(&mut self, out: &mut Vec<Step>) {
        let Some(lease) = self.lease.as_mut() else {
            return;
        };
        if lease.held() {
            return;
        }
        if !lease.poll() {
            return;
        }
        let count = self
            .plan
            .as_ref()
            .map(|plan| plan.budget.pool_size as usize)
            .unwrap_or(0);
        out.push(Step::OpenLanes(count));
    }

    /// 名额拿到了没有（拿到才开通道）。
    fn has_lane_budget(&self) -> bool {
        self.lease.as_ref().is_some_and(|lease| lease.held())
    }

    /// 最晚开始时刻：再晚方案也定不成。
    fn latest_start(&self) -> Instant {
        control::latest_start(self.deadline, self.budget)
    }

    /// 外层把通道开好了。
    pub fn lanes_opened(
        &mut self,
        lanes: Vec<usize>,
        now: Instant,
        out: &mut Vec<Step>,
    ) -> Outcome {
        if self.phase != Phase::Preparing {
            return Outcome::Pending;
        }
        self.lanes = Some(lanes);
        self.settle(now, out)
    }

    /// 条件齐了就往下走：接听端先发 `Ready`，等双方都就绪了开始探测。
    fn settle(&mut self, _now: Instant, out: &mut Vec<Step>) -> Outcome {
        if self.phase != Phase::Preparing {
            return Outcome::Pending;
        }
        let lanes = self.lanes.as_deref().unwrap_or(&[]);
        if lanes.is_empty() {
            return Outcome::Pending;
        }
        if !self.is_dialer && !self.ready_sent {
            self.ready_sent = true;
            out.push(Step::Send(Msg::Ready));
        }
        if self.go && (self.is_dialer || self.ready_sent) {
            self.phase = Phase::Probing;
            return Outcome::Probing;
        }
        Outcome::Pending
    }

    /// 超时判定。
    ///
    /// * 等对端的 `Hello` / 方案：一直接等**最晚开始时刻**（对端起得晚也能成）；
    /// * 普通打洞的 `Preparing`：仍是 [`NEGOTIATE_TIMEOUT`]；
    /// * 池式打洞的 `Preparing`：等到最晚开始时刻（对端可能在排队等名额）。
    pub fn tick(&mut self, now: Instant, out: &mut Vec<Step>) -> Option<Outcome> {
        if self.phase == Phase::Done {
            return None;
        }
        // 池那一侧：等共享预算
        if self.is_pool() && !self.has_lane_budget() {
            self.request_lane_budget(out);
            if !self.has_lane_budget() && now >= self.latest_start() {
                tracing::info!(
                    "等共享预算没等到（已有 {} 轮在打，{} 轮在排队），这一轮不打",
                    self.shared.active(),
                    self.shared.waiting()
                );
                return Some(self.finish("budget", out));
            }
        }
        let until = self.wait_until()?;
        if now >= until {
            tracing::info!(
                "等对端的 Hello / 方案等到 {:?}，放弃",
                until.saturating_duration_since(now)
            );
            return Some(self.finish("negotiation-timeout", out));
        }
        None
    }

    /// 这一阶段最多等到什么时候。
    fn wait_until(&self) -> Option<Instant> {
        match self.phase {
            Phase::Hello => Some(self.latest_start()),
            Phase::Preparing => {
                let pool_mode = self
                    .plan
                    .as_ref()
                    .is_some_and(|plan| plan.mode == control::Mode::Pool);
                if pool_mode {
                    Some(self.latest_start())
                } else {
                    Some(self.phase_at + NEGOTIATE_TIMEOUT)
                }
            }
            _ => None,
        }
    }

    /// 直连已经用上了，结束这次打洞。
    ///
    /// 这里**只发 `Cancel`**，不关通道：池式打洞里，锚点用的那条通道和池自己命中的
    /// 那条可能不是同一条（锚点用的是「它先收到探测的那条」，池用的是
    /// 「它收到回执的那条」）。关了锚点正在用的那条，锚点发来的包就全丢了，
    /// 表现是「路径切换成功、验证也过了，但过一会儿连接自己断掉」。
    pub fn stop(&mut self, out: &mut Vec<Step>) {
        if self.phase == Phase::Done {
            return;
        }
        self.phase = Phase::Done;
        self.release_lease();
        out.push(Step::Send(Msg::Cancel("direct".into())));
    }

    /// 这一轮结束了（本端放弃）。
    fn finish(&mut self, reason: &str, out: &mut Vec<Step>) -> Outcome {
        self.phase = Phase::Done;
        self.release_lease();
        out.push(Step::Send(Msg::Cancel(reason.to_string())));
        out.push(Step::CloseLanes);
        Outcome::Finished {
            reason: reason.to_string(),
        }
    }

    /// 把共享预算的名额还回去。
    ///
    /// 不还的话，这个名额会被占满整个升级窗口 —— 同设备上别的链路
    /// 等不到名额，只能一直走中继。
    pub fn release_lease(&mut self) {
        self.lease = None;
    }
}
