//! 协商与共享预算的场景：两端怎么谈定「这一轮怎么打」、名额怎么排队。
//!
//! 用上一层夹具里的假 NAT 把两端对接起来。

use super::*;

#[test]
fn 等_ready时再收到_hello_不会重定方案() {
    let mut world = World::new(false, control::Budget::DEFAULT);
    let mut hints: Vec<u16> = (40000..40300).collect();
    hints.extend([4, 11, 41].map(|lane| pool_public(lane).port()));
    world.nodes[0].pool.set_port_hints(hints);
    world.start();
    world.deliver(); // 拨号端在等 Ready
    let again = world.nodes[1].last_hello.clone().unwrap();
    world.inject_front(0, again); // 重放的 Hello 排在 Ready 前面，先被处理
    world.continue_until(|w| w.both_punched(1));
    assert_eq!(world.nodes[0].sent_prepare, 1, "只该发出一份方案");
    assert_eq!(
        world.nodes[0].pool.round(),
        world.nodes[1].pool.round(),
        "两端用的是同一轮"
    );
}

#[test]
fn 等_start时再收到_hello_不会重发_ready() {
    let mut world = World::new(false, control::Budget::DEFAULT);
    world.start();
    world.deliver(); // 池已开通道、已发 Ready，在等 Start
    let again = world.nodes[0].last_hello.clone().unwrap();
    world.inject(1, again); // 下一轮里它排在 Start 前面
    world.deliver();
    assert_eq!(world.nodes[1].sent_ready, 1);
    world.continue_until(|w| w.both_probing());
    assert_eq!(world.nodes[1].sent_ready, 1);
}

#[test]
fn 池一侧等共享预算_拿到名额才开通道() {
    let shared = Arc::new(SharedBudget::new());
    let held = World::occupy(&shared); // 名额被别的链路占着
    let mut world = World::new_with(
        false,
        control::Budget::DEFAULT,
        Duration::from_secs(30),
        [shared.clone(), shared.clone()],
    );
    // 锚点只喷一个端口（第 6 条通道的对外端口），撞不撞得上是确定的事
    world.nodes[0]
        .pool
        .set_port_hints(vec![pool_public(6).port()]);
    world.start();
    world.continue_until(|w| w.now >= w.started_at + Duration::from_secs(2));
    assert_eq!(world.nodes[1].opened, 0, "池没拿到名额，一条通道都不开");
    assert!(!world.probing());
    let [_still_held, freed] = held;
    drop(freed); // 别的链路打完了
    world.continue_until(|w| w.both_punched(1));
    assert_eq!(world.nodes[1].opened, 128);
}

#[test]
fn 等不到共享预算就放弃() {
    let shared = Arc::new(SharedBudget::new());
    let mut world = World::new_with(
        false,
        control::Budget::DEFAULT,
        Duration::from_secs(30),
        [shared.clone(), shared.clone()],
    );
    let _held = World::occupy(&shared);
    world.run();
    assert_eq!(
        world.nodes[1].finished.as_deref(),
        Some("budget"),
        "池一侧报的是等预算"
    );
    assert!(world.nodes[0].finished.is_some(), "锚点一侧也跟着结束");
    assert_eq!(world.nodes[1].opened, 0);
}

#[test]
fn 对端晚到八秒也能协商() {
    let mut world = World::new(false, control::Budget::DEFAULT);
    world.start_delayed(1, Duration::from_secs(8)); // 接听端 8 秒后才发 Hello
    world.run_until(|w| w.both_probing());
    assert!(world.probing(), "以前 5 秒就放弃，现在窗口内一直等");
}

#[test]
fn 窗口快用完时不再等对端() {
    let mut world = World::new_with_window(false, control::Budget::DEFAULT, Duration::from_secs(7));
    world.drop_control = true;
    world.run();
    assert!(world
        .nodes
        .iter()
        .all(|n| n.finished.as_deref() == Some("negotiation-timeout")));
    assert!(
        world.now <= world.started_at + Duration::from_secs(2),
        "最晚开始时刻 = 7 − 3 − 3 = 1 秒"
    );
}

#[test]
fn 统计里能看出包到了哪一步() {
    let mut world = World::new(false, control::Budget::DEFAULT);
    world.nodes[0]
        .pool
        .set_port_hints(vec![pool_public(6).port()]);
    world.run_until(|w| w.both_punched(1));
    for _ in 0..200 {
        world.tick();
    }
    let (anchor, pool) = (world.nodes[0].pool.stats(), world.nodes[1].pool.stats());
    assert_eq!((anchor.hits, pool.hits), (1, 1), "两端都打通了");
    // 这一轮里：锚点往池的第 6 条通道喷了一个探测，但那时池的那条通道
    // 还没向锚点发过包 → 探测被 NAT 的过滤规则丢了（`收到对端探测 = 0`）；
    // 反过来池的探测到了锚点，锚点的回应也回了池。
    assert!(anchor.probes_rx >= 1, "锚点收到了池的探测");
    assert!(pool.acks_rx >= 1, "池收到了锚点的回应");
    assert_eq!((pool.lanes, anchor.lanes), (128, 1));
}

#[test]
fn 打洞结束后名额还回去() {
    let shared = Arc::new(SharedBudget::new());
    let mut world = World::new_with(
        false,
        control::Budget::DEFAULT,
        Duration::from_secs(30),
        [shared.clone(), shared.clone()],
    );
    world.nodes[0]
        .pool
        .set_port_hints(vec![pool_public(6).port()]);
    world.run_until(|w| w.both_punched(1));
    // 直连成了 → 停止打洞 → 池那一侧的名额要还回来
    // （不然这一轮打完之后名额会被占满整个窗口，同设备的别的链路打不了池式打洞）
    let mut out = Vec::new();
    world.nodes[1].pool.stop(&mut out);
    let (mut a, mut b) = (shared.acquire(), shared.acquire());
    assert!(a.poll() && b.poll(), "打完之后两个名额都应该空出来");
}

#[test]
fn 对端的预算越界就不打() {
    let mut world = World::new(false, control::Budget::DEFAULT);
    world.tamper_budget = Some(control::Budget {
        pool_size: 65_535,
        ..control::Budget::DEFAULT
    });
    world.run();
    assert_eq!(world.nodes[0].finished.as_deref(), Some("ineligible"));
    assert_eq!(
        world.nodes[1].finished.as_deref(),
        Some("对端取消：ineligible")
    );
    assert_eq!(
        (world.nodes[1].opened, world.nodes[0].pool.probes_sent()),
        (0, 0),
        "预算越界就不该开通道、不该发探测"
    );
}

#[test]
fn 对端指定的方案和自己算的不一样_不认() {
    let mut world = World::new(false, control::Budget::DEFAULT);
    world.tamper_plan = true;
    world.run();

    assert_eq!(world.nodes[1].finished.as_deref(), Some("conflict"));
    assert_eq!(world.nodes[1].opened, 0, "方案对不上，一条通道都不开");
    assert_eq!(
        world.nodes[0].finished.as_deref(),
        Some("对端取消：conflict")
    );
    assert_eq!(world.nodes[0].pool.probes_sent(), 0);
}

#[test]
fn 对端一直不回应_协商超时结束() {
    // 等到最晚开始时刻才放弃（窗口 30 秒 → 30 − 3 − 3 = 24 秒）
    let mut world = World::new(false, control::Budget::DEFAULT);
    world.drop_control = true;
    world.run();

    for node in &world.nodes {
        assert_eq!(node.finished.as_deref(), Some("negotiation-timeout"));
        assert!(node.closed);
        assert_eq!(node.pool.probes_sent(), 0);
    }
}

#[test]
fn 直连用上之后_停止打洞并通知对端() {
    let mut world = World::new(false, control::Budget::DEFAULT);
    let hints: Vec<u16> = vec![pool_public(9).port()];
    world.nodes[0].pool.set_port_hints(hints);
    world.run_until(|w| w.both_punched(1));

    // 外层验证通过，告诉池一侧停下来
    let mut out = Vec::new();
    world.nodes[1].pool.stop(&mut out);
    assert!(out.contains(&Step::Send(Msg::Cancel("direct".into()))));
    // 直连成功时**不关备用通道**：池式打洞里对端用的那条通道可能不是自己
    // 命中的那条，关掉就等于把对端发来的包全丢了
    assert!(!out.contains(&Step::CloseLanes));
    assert!(world.nodes[1].pool.is_done());

    // 停下之后再推时间，也不该再发任何探测
    world.apply(1, out);
    let before = world.nodes[1].pool.probes_sent();
    for _ in 0..50 {
        world.deliver();
        world.tick();
    }
    assert_eq!(world.nodes[1].pool.probes_sent(), before);

    // Cancel 送达对端：对端也结束
    world.deliver();
    assert_eq!(world.nodes[0].finished.as_deref(), Some("对端取消：direct"));
}

#[test]
fn 旧端发来的_hello_是倒序的_协商照样走得完() {
    // 旧版对端把采样按「最新在前」排（新的按分配先后排）。
    // 新端不能因此崩、不能越界，协商要能走完。
    let mut world = World::new(false, control::Budget::DEFAULT);
    let deadline = world.now + Duration::from_secs(30);
    let mut reversed = dependent_samples(world.now);
    reversed.reverse();
    world.nodes[1].pool = Punch::new(
        false,
        world.keys.clone(),
        control::Budget::DEFAULT,
        reversed,
        Some(addr(POOL_IP, 31000)),
        Some(ANCHOR_PUB.parse().unwrap()),
        Vec::new(),
        deadline,
        Arc::new(SharedBudget::new()),
    );
    world.nodes[0]
        .pool
        .set_port_hints(vec![pool_public(6).port()]);
    world.run_until(|w| w.both_punched(1));
    assert!(world.both_punched(1), "旧端的采样顺序不该影响协商");
    // 探测数不超过预算（每一轮最多 probe_packet_budget − ACK_RESERVE 个）
    let budget = control::Budget::DEFAULT;
    let limit = (budget.probe_packet_budget - 32) as u64 * (budget.retry_rounds as u64 + 1);
    assert!(
        world.nodes[0].pool.probes_sent() <= limit,
        "探测数不越界：{} ≤ {limit}",
        world.nodes[0].pool.probes_sent()
    );
}
