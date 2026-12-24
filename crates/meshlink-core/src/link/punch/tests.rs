//! 打洞状态机的仿真测试。
//!
//! 不开任何真实端口：把状态机吐出来的动作，按一个假 NAT 的规则直接投递给对端。
//! 假 NAT 模拟的是最难的那种组合——
//!
//! * 池一侧：每条通道一个对外端口（依赖映射），且只放行「这条通道发过包的地址」；
//! * 锚点一侧：对外端口固定（稳定映射），过滤规则相同。
//!
//! 在这种组合下，池发出的探测**到不了**锚点（锚点没向那个端口发过包），
//! 唯一能打通的方式就是锚点撞上某条通道的对外端口。测试要证明的正是这条路。

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::budget::{Lease, SharedBudget};
use super::*;

mod negotiation;

const ANCHOR_PUB: &str = "203.0.113.1:40000";
const POOL_IP: [u8; 4] = [198, 51, 100, 7];
/// 池的备用通道对外端口从这里开始分配：`lane` 号通道的对外端口是 `POOL_PORT_BASE + lane - 1`。
const POOL_PORT_BASE: u16 = 32000;
/// 模拟时钟最多走多少格（每格 10ms）。
const MAX_TICKS: usize = 6_000;

fn addr(ip: [u8; 4], port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port)
}

/// 池的 `lane` 号通道的对外地址。
fn pool_public(lane: usize) -> SocketAddr {
    addr(POOL_IP, POOL_PORT_BASE + lane as u16 - 1)
}

/// 稳定映射的采样：两个目的地看到的地址相同。
fn stable_samples(now: Instant) -> Vec<MappingSample> {
    let mapped: SocketAddr = ANCHOR_PUB.parse().unwrap();
    [1, 2]
        .iter()
        .map(|i| MappingSample {
            server: addr([1, 1, 1, *i], 3478),
            mapped,
            at: now,
        })
        .collect()
}

/// 依赖映射的采样：两个目的地看到的端口不同。
fn dependent_samples(now: Instant) -> Vec<MappingSample> {
    [30001u16, 30002]
        .iter()
        .enumerate()
        .map(|(i, port)| MappingSample {
            server: addr([8, 8, 8, i as u8 + 1], 3478),
            mapped: addr(POOL_IP, *port),
            at: now,
        })
        .collect()
}

/// 仿真里的一个端点：一个状态机 + 它背后那个假 NAT。
struct Node {
    pool: Punch,
    /// 通道 → 对外地址。
    public: HashMap<usize, SocketAddr>,
    /// 通道 → 这条通道发过包的地址（「地址端口依赖过滤」就看这张表）。
    sent_to: HashMap<usize, HashSet<SocketAddr>>,
    inbox: Vec<Msg>,
    punched: Vec<(usize, SocketAddr)>,
    finished: Option<String>,
    /// 被要求开出的备用通道数。
    opened: usize,
    /// 是否收到过「关掉备用通道」。
    closed: bool,
    /// 最近收到的一条 `Hello`（用来重放）。
    last_hello: Option<Msg>,
    /// 发出过几份方案。
    sent_prepare: usize,
    /// 发出过几次 `Ready`。
    sent_ready: usize,
    /// 这一端启动了没有（没启动就还不收控制消息）。
    started: bool,
}

/// 两个端点 + 密钥 + 模拟时钟。
struct World {
    now: Instant,
    keys: probe::Keys,
    /// 0 = 拨号端，1 = 接听端。
    nodes: [Node; 2],
    /// 谁从哪条通道发过探测：`(端点, 通道)`。
    sent_probes: Vec<(usize, usize)>,
    /// 测试开关：把控制消息全部丢掉（模拟对端不响应）。
    drop_control: bool,
    /// 测试开关：篡改拨号端发出的方案（模拟对端指定任意地址）。
    tamper_plan: bool,
    /// 测试开关：篡改发出的 Hello 里的预算（模拟对端报了一个越界的预算）。
    tamper_budget: Option<control::Budget>,
    /// 被推迟启动的端点与延迟（模拟对端起得晚）。
    delayed: Option<(usize, Duration)>,
    /// 模拟时钟的起点。
    started_at: Instant,
}

impl World {
    /// `dialer_is_pool`：拨号端是不是依赖映射那一侧。
    fn new(dialer_is_pool: bool, budget: control::Budget) -> Self {
        Self::new_with(
            dialer_is_pool,
            budget,
            Duration::from_secs(30),
            [Arc::new(SharedBudget::new()), Arc::new(SharedBudget::new())],
        )
    }

    /// 指定窗口时长（升级窗口）。
    fn new_with_window(dialer_is_pool: bool, budget: control::Budget, window: Duration) -> Self {
        Self::new_with(
            dialer_is_pool,
            budget,
            window,
            [Arc::new(SharedBudget::new()), Arc::new(SharedBudget::new())],
        )
    }

    /// 指定窗口时长与每台设备的共享预算。
    fn new_with(
        dialer_is_pool: bool,
        budget: control::Budget,
        window: Duration,
        shared: [Arc<SharedBudget>; 2],
    ) -> Self {
        let now = Instant::now();
        let deadline = now + window;
        let keys = probe::Keys {
            dialer: [1; 32],
            listener: [2; 32],
            generation: [3; 16],
            v6_round: [4; 16],
        };
        let anchor_public: SocketAddr = ANCHOR_PUB.parse().unwrap();
        let pool_public0 = addr(POOL_IP, 31000);
        let node_keys = keys.clone();
        let node = |is_dialer: bool,
                    _is_pool: bool,
                    samples: Vec<MappingSample>,
                    my_public: SocketAddr,
                    peer_public: SocketAddr,
                    shared: Arc<SharedBudget>| {
            let public = HashMap::from([(0, my_public)]);
            Node {
                pool: Punch::new(
                    is_dialer,
                    node_keys.clone(),
                    budget,
                    samples,
                    Some(my_public),
                    Some(peer_public),
                    Vec::new(),
                    deadline,
                    shared,
                ),
                public,
                sent_to: HashMap::new(),
                inbox: Vec::new(),
                punched: Vec::new(),
                finished: None,
                opened: 0,
                closed: false,
                last_hello: None,
                sent_prepare: 0,
                sent_ready: 0,
                started: false,
            }
        };
        Self {
            now,
            started_at: now,
            keys,
            nodes: [
                node(
                    true,
                    dialer_is_pool,
                    if dialer_is_pool {
                        dependent_samples(now)
                    } else {
                        stable_samples(now)
                    },
                    if dialer_is_pool {
                        pool_public0
                    } else {
                        anchor_public
                    },
                    if dialer_is_pool {
                        anchor_public
                    } else {
                        pool_public0
                    },
                    shared[0].clone(),
                ),
                node(
                    false,
                    !dialer_is_pool,
                    if dialer_is_pool {
                        stable_samples(now)
                    } else {
                        dependent_samples(now)
                    },
                    if dialer_is_pool {
                        anchor_public
                    } else {
                        pool_public0
                    },
                    if dialer_is_pool {
                        pool_public0
                    } else {
                        anchor_public
                    },
                    shared[1].clone(),
                ),
            ],
            sent_probes: Vec::new(),
            drop_control: false,
            tamper_plan: false,
            tamper_budget: None,
            delayed: None,
        }
    }

    /// 把设备上的名额占满（模拟别的链路正在打洞）。
    fn occupy(shared: &Arc<SharedBudget>) -> [Lease; 2] {
        let mut a = shared.acquire();
        let mut b = shared.acquire();
        assert!(a.poll() && b.poll(), "两个名额都要拿到");
        [a, b]
    }

    /// 对一个端点做一次回调，并把它产出的动作和事件处理掉。
    fn with<R>(
        &mut self,
        i: usize,
        f: impl FnOnce(&mut Punch, Instant, &mut Vec<Step>, &mut Vec<Event>) -> R,
    ) -> R {
        let mut out = Vec::new();
        let mut events = Vec::new();
        let result = f(&mut self.nodes[i].pool, self.now, &mut out, &mut events);
        for event in events {
            match event {
                Event::Punched { lane, peer } => self.nodes[i].punched.push((lane, peer)),
                Event::Finished { reason } => self.nodes[i].finished = Some(reason),
            }
        }
        self.apply(i, out);
        result
    }

    /// 执行一个端点吐出来的动作：控制消息进对端收件箱，探测包过两边的假 NAT。
    fn apply(&mut self, i: usize, steps: Vec<Step>) {
        for step in steps {
            match step {
                Step::Send(mut msg) => {
                    if self.drop_control {
                        continue;
                    }
                    if let Msg::Prepare(plan) = &mut msg {
                        if self.tamper_plan {
                            plan.duration_ms += 1;
                        }
                    }
                    if let (Msg::Hello(hello), Some(budget)) = (&mut msg, self.tamper_budget) {
                        hello.budget = budget;
                    }
                    match &msg {
                        Msg::Prepare(_) => self.nodes[i].sent_prepare += 1,
                        Msg::Ready => self.nodes[i].sent_ready += 1,
                        _ => {}
                    }
                    self.nodes[1 - i].inbox.push(msg);
                }
                Step::OpenLanes(count) => {
                    self.nodes[i].opened += count;
                    // 假 NAT 给每条新通道现分一个对外端口
                    let lanes: Vec<usize> = (1..=count).collect();
                    for lane in &lanes {
                        self.nodes[i].public.insert(*lane, pool_public(*lane));
                    }
                    self.with(i, |pool, now, out, _| pool.lanes_opened(lanes, now, out));
                }
                Step::CloseLanes => self.nodes[i].closed = true,
                Step::SendProbe { lane, to, packet } => {
                    self.sent_probes.push((i, lane));
                    let keys = self.keys.clone();
                    let sender = self.nodes[i].pool.sender();
                    let bytes = probe::encode(&packet, &keys, sender);
                    let Some(src) = self.nodes[i].public.get(&lane).copied() else {
                        continue;
                    };
                    // 发包 = 在自己的 NAT 上为这条通道放行对方
                    self.nodes[i].sent_to.entry(lane).or_default().insert(to);

                    // 目标地址对应的是对端的哪条通道？
                    let j = 1 - i;
                    let Some(dst_lane) = self.nodes[j]
                        .public
                        .iter()
                        .find(|(_, p)| **p == to)
                        .map(|(l, _)| *l)
                    else {
                        continue;
                    };
                    // 过滤：对端这条通道没向我发过包，就丢掉
                    if !self.nodes[j]
                        .sent_to
                        .get(&dst_lane)
                        .is_some_and(|s| s.contains(&src))
                    {
                        continue;
                    }
                    self.with(j, |pool, now, _out, ev| {
                        pool.on_probe(dst_lane, src, &bytes, now, ev)
                    });
                }
            }
        }
    }

    /// 两端各发 Hello（被推迟的那一端除外）。
    fn start(&mut self) {
        for i in 0..2 {
            if self.delayed.map(|(node, _)| node == i).unwrap_or(false) {
                continue;
            }
            self.with(i, |pool, now, out, _| pool.begin(now, out));
            self.nodes[i].started = true;
        }
    }

    /// 推迟某一端启动（模拟对端起得晚）。
    fn start_delayed(&mut self, node: usize, delay: Duration) {
        self.delayed = Some((node, delay));
    }

    /// 把收件箱里的控制消息交给状态机。
    fn deliver(&mut self) {
        for i in 0..2 {
            // 还没启动的一端不听消息（收件箱先留着）
            if !self.nodes[i].started {
                continue;
            }
            let inbox = std::mem::take(&mut self.nodes[i].inbox);
            for msg in inbox {
                if let Msg::Hello(_) = &msg {
                    self.nodes[i].last_hello = Some(msg.clone());
                }
                self.with(i, move |pool, now, out, ev| pool.on_msg(msg, now, out, ev));
            }
        }
    }

    /// 往某个端点的收件箱**末尾**塞一条消息（下一轮才被处理）。
    fn inject(&mut self, i: usize, msg: Msg) {
        self.nodes[i].inbox.push(msg);
    }

    /// 往某个端点的收件箱**开头**塞一条消息（下一轮里先被处理）。
    fn inject_front(&mut self, i: usize, msg: Msg) {
        self.nodes[i].inbox.insert(0, msg);
    }

    /// 模拟时钟走一格（10ms）。
    fn tick(&mut self) {
        self.now += TICK;
        for i in 0..2 {
            self.with(i, |pool, now, out, ev| pool.tick(now, out, ev));
        }
    }

    /// 跑到 `done` 成立，或者两端都结束，或者模拟时钟用完。
    fn run_until(&mut self, done: impl Fn(&World) -> bool) {
        self.start();
        self.continue_until(done);
    }

    /// 不重新开始，直接往下跑。
    fn continue_until(&mut self, done: impl Fn(&World) -> bool) {
        for _ in 0..MAX_TICKS {
            // 被推迟的那一端到点了就启动
            if let Some((node, delay)) = self.delayed {
                if self.now >= self.started_at + delay {
                    self.with(node, |pool, now, out, _| pool.begin(now, out));
                    self.nodes[node].started = true;
                    self.delayed = None;
                }
            }
            self.deliver();
            if done(self) || self.nodes.iter().all(|n| n.finished.is_some()) {
                return;
            }
            self.tick();
        }
    }

    /// 跑到两端都结束。
    fn run(&mut self) {
        self.run_until(|_| false);
    }

    /// 两边都在探测中了吗。
    fn probing(&self) -> bool {
        self.nodes.iter().all(|n| n.pool.is_probing())
    }

    /// 两端都各自报出了至少 `count` 条直连。
    fn both_punched(&self, count: usize) -> bool {
        self.nodes.iter().all(|n| n.punched.len() >= count)
    }

    /// 两端都进入探测阶段。
    fn both_probing(&self) -> bool {
        self.nodes.iter().all(|n| n.pool.is_probing())
    }
}

#[test]
fn 接听端是对称_nat_时_锚点撞上通道后两端得到同一条直连() {
    let mut world = World::new(false, control::Budget::DEFAULT);
    // 锚点的目标端口：前面一大段都撞不上，中间夹着池的 3 条通道的对外端口
    let mut hints: Vec<u16> = (40000..40300).collect();
    hints.extend([4, 11, 41].map(|lane| pool_public(lane).port()));
    world.nodes[0].pool.set_port_hints(hints);

    world.run_until(|w| w.both_punched(3));

    let (dialer, listener) = (&world.nodes[0], &world.nodes[1]);
    assert!(!dialer.pool.is_pool(), "拨号端稳定映射，是锚点");
    assert!(listener.pool.is_pool(), "接听端依赖映射，是池");
    assert_eq!(
        listener.opened,
        control::Budget::DEFAULT.pool_size as usize,
        "池开了约定数量的通道"
    );
    assert_eq!(dialer.opened, 0, "锚点不开备用通道");
    assert!(
        dialer.finished.is_none() && listener.finished.is_none(),
        "打通了就不该自己结束"
    );

    let expected: Vec<(usize, SocketAddr)> =
        [4, 11, 41].map(|lane| (0, pool_public(lane))).to_vec();
    assert_eq!(dialer.punched, expected, "锚点：主通道能打通池的这几条通道");
    let anchor: SocketAddr = ANCHOR_PUB.parse().unwrap();
    let lanes: Vec<usize> = listener.punched.iter().map(|(lane, _)| *lane).collect();
    assert_eq!(lanes, vec![4, 11, 41], "池：正好是这几条通道，对端都是锚点");
    assert!(listener.punched.iter().all(|(_, peer)| *peer == anchor));
}

#[test]
fn 拨号端是对称_nat_时_角色反过来一样能打通() {
    let mut world = World::new(true, control::Budget::DEFAULT);
    let mut hints: Vec<u16> = (40000..40050).collect();
    hints.push(pool_public(18).port());
    hints.extend(60000..60100);
    world.nodes[1].pool.set_port_hints(hints);

    world.run_until(|w| w.both_punched(1));

    let (dialer, listener) = (&world.nodes[0], &world.nodes[1]);
    assert!(dialer.pool.is_pool(), "拨号端依赖映射，是池");
    assert!(!listener.pool.is_pool(), "接听端稳定映射，是锚点");
    assert_eq!(dialer.opened, control::Budget::DEFAULT.pool_size as usize);
    assert_eq!(
        dialer.punched,
        vec![(18, ANCHOR_PUB.parse().unwrap())],
        "只有第 18 条通道被撞上"
    );
    assert_eq!(listener.punched, vec![(0, pool_public(18))]);
}

#[test]
fn 两端都是稳定映射_走普通打洞_不开备用通道() {
    let mut world = World::new(false, control::Budget::DEFAULT);
    // 把接听端也换成稳定映射的采样：得在 begin 之前塞进去，所以新建一个状态机
    let deadline = world.now + Duration::from_secs(30);
    world.nodes[1].pool = Punch::new(
        false,
        world.keys.clone(),
        control::Budget::DEFAULT,
        stable_samples(world.now),
        Some(addr(POOL_IP, 31000)),
        Some(ANCHOR_PUB.parse().unwrap()),
        Vec::new(),
        deadline,
        Arc::new(SharedBudget::new()),
    );
    // 等到两端都进了探测阶段、并且真的发出了探测包
    world.run_until(|w| w.both_probing() && w.nodes[0].pool.probes_sent() > 0);

    assert!(
        world.nodes[0].pool.probes_sent() > 0,
        "普通打洞应该已经在发探测"
    );
    assert!(world.nodes[1].pool.probes_sent() > 0, "两端都要主动探测");
    assert_eq!(world.nodes[1].opened, 0, "普通打洞不开备用通道");
    assert_eq!(world.nodes[0].opened, 0);
}

#[test]
fn 第一轮撞不上_换一批端口重试后撞上() {
    let mut budget = control::Budget::DEFAULT;
    budget.target_port_count = 200;
    budget.round_duration_ms = 3_000;
    let mut world = World::new(false, budget);
    // 第一批 200 个全撞不上；第二批里夹着第 6 条通道
    let mut hints: Vec<u16> = (40000..40200).collect();
    hints.push(pool_public(6).port());
    hints.extend(50000..50200);
    world.nodes[0].pool.set_port_hints(hints);

    world.run_until(|w| w.both_punched(1));

    assert_eq!(world.nodes[0].punched, vec![(0, pool_public(6))]);
    assert_eq!(
        world.nodes[1].punched,
        vec![(6, ANCHOR_PUB.parse().unwrap())]
    );
    assert!(
        world.nodes[0].pool.probes_sent() > 200,
        "重试发生在第一批 200 个发完之后，实际发了 {} 个",
        world.nodes[0].pool.probes_sent()
    );
}

#[test]
fn 重试也撞不上_用完预算就结束() {
    let mut budget = control::Budget::DEFAULT;
    budget.target_port_count = 200;
    budget.round_duration_ms = 3_000;
    let mut world = World::new(false, budget);
    // 两批各 200 个，全都撞不上
    let hints: Vec<u16> = (40000..40400).collect();
    world.nodes[0].pool.set_port_hints(hints);

    world.run();

    assert_eq!(world.nodes[0].finished.as_deref(), Some("exhausted"));
    assert!(world.nodes[0].closed, "结束时要求关掉备用通道");
    assert!(
        world.nodes[1].punched.is_empty(),
        "没撞上就不该有任何一条直连"
    );
    assert_eq!(world.nodes[0].pool.probes_sent(), 400, "两轮各 200 个");
    let stats = world.nodes[0].pool.stats();
    assert_eq!(
        (
            stats.probes_sent,
            stats.probes_rx,
            stats.acks_rx,
            stats.rounds
        ),
        (400, 0, 0, 2),
        "统计里看得出包停在哪一步：{}",
        stats.summary()
    );
}

#[test]
fn 签名不对_来源不对_轮次不对_通道不对的探测包一律无效() {
    let mut world = World::new(false, control::Budget::DEFAULT);
    let hints: Vec<u16> = (40000..40300).collect();
    world.nodes[0].pool.set_port_hints(hints);
    world.run_until(World::probing);
    assert!(world.probing(), "两端应该都进入了探测阶段");

    let keys = world.keys.clone();
    let round = world.nodes[1].pool.round();
    let anchor: SocketAddr = ANCHOR_PUB.parse().unwrap();
    let impostor: SocketAddr = "203.0.113.9:40000".parse().unwrap();
    let make = |round: [u8; 16], sender: probe::Sender| {
        probe::encode(
            &probe::Probe {
                kind: probe::Kind::Probe,
                round,
                seq: 77,
                socket: 0,
                nonce: [9; 12],
            },
            &keys,
            sender,
        )
    };
    // 直接往池一侧的状态机里塞包，绕过假 NAT——伪造者本来就不受 NAT 约束
    let inject = |world: &mut World, lane: usize, from: SocketAddr, bytes: &[u8]| {
        world.with(1, move |pool, now, _out, ev| {
            pool.on_probe(lane, from, bytes, now, ev)
        });
    };

    // 用池自己的密钥签的包（冒充锚点，但拿的是接听端的密钥）
    inject(&mut world, 3, anchor, &make(round, probe::Sender::Listener));
    // 签名对，但来源不是约定的锚点地址
    inject(&mut world, 3, impostor, &make(round, probe::Sender::Dialer));
    // 签名和来源都对，但不是这一轮的
    let mut stale = round;
    stale[0] ^= 0xff;
    inject(&mut world, 3, anchor, &make(stale, probe::Sender::Dialer));
    // 一切都对，但落到了不参与打洞的通道上
    inject(&mut world, 200, anchor, &make(round, probe::Sender::Dialer));
    assert!(world.nodes[1].punched.is_empty(), "上面这些都不该算打通");

    // 对照组：真正的锚点从第 3 条通道打进来
    let good = make(round, probe::Sender::Dialer);
    inject(&mut world, 3, anchor, &good);
    assert_eq!(world.nodes[1].punched, vec![(3, anchor)]);

    // 同一个包重放一遍：不算第二条
    inject(&mut world, 3, anchor, &good);
    assert_eq!(world.nodes[1].punched.len(), 1, "重放的包只认第一次");
}

#[test]
fn 某条通道验证失败后不再碰它() {
    let mut world = World::new(false, control::Budget::DEFAULT);
    let hints: Vec<u16> = vec![pool_public(5).port(), pool_public(6).port()];
    world.nodes[0].pool.set_port_hints(hints);
    world.run_until(|w| w.both_punched(2));
    assert_eq!(
        world.nodes[1]
            .punched
            .iter()
            .map(|(lane, _)| *lane)
            .collect::<Vec<_>>(),
        vec![5, 6]
    );

    // 外层验证发现第 5 条通道走不通
    let anchor: SocketAddr = ANCHOR_PUB.parse().unwrap();
    world.nodes[1].pool.mark_failed(5, anchor);

    // 锚点那边再撞一次第 5 条通道：池一侧不该再把它报成可用
    let keys = world.keys.clone();
    let round = world.nodes[1].pool.round();
    let again = probe::encode(
        &probe::Probe {
            kind: probe::Kind::Probe,
            round,
            seq: 999,
            socket: 0,
            nonce: [3; 12],
        },
        &keys,
        probe::Sender::Dialer,
    );
    world.with(1, |pool, now, _out, ev| {
        pool.on_probe(5, anchor, &again, now, ev)
    });
    assert_eq!(
        world.nodes[1].punched.len(),
        2,
        "失败过的通道不再被报成可用（没有新增）"
    );

    // 池一侧也不再从这条通道发探测，其它通道照常
    world.sent_probes.clear();
    for _ in 0..200 {
        world.tick();
    }
    let mine: Vec<usize> = world
        .sent_probes
        .iter()
        .filter(|(node, _)| *node == 1)
        .map(|(_, lane)| *lane)
        .collect();
    assert!(!mine.is_empty(), "还在探测");
    assert!(!mine.contains(&5), "验证失败的通道不再发探测");
    assert!(mine.contains(&7) || mine.contains(&8), "别的通道照常发");
}
