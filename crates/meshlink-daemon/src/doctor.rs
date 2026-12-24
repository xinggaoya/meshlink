//! 诊断：把「为什么连不通」变成一份**逐项有结论**的报告。
//!
//! 以前用户反馈「连不上」，能拿到的信息只有一句「链路断开」，
//! 剩下的全靠猜（是没放行入站 UDP？是网段被别的 VPN 占了？
//! 是根本没提权建不出网卡？）。这个模块把散在各处的事实收拢成
//! 一份报告：**每一项都有结论、有说明、有下一步该做什么**。
//!
//! 诊断**只读不改**：不改路由、不改防火墙、不建网卡 ——
//! 诊断命令在用户没提权时也要能跑（能跑的部分照跑，不能跑的标「跳过」）。
//!
//! 分工：
//!
//! * 本模块只做「判断」：拿到事实，给出结论；
//! * 事实由 [`crate::app::App`] 收集（它才有会话与状态的真相）。

use std::net::Ipv4Addr;

use meshlink_core::api::{AccountInfo, DoctorReport, DoctorStatus, FirewallInfo, Status};
use meshlink_core::link::LinkInfo;

/// 诊断用的事实（由 [`crate::app::App`] 收集）。
///
/// **单独抽出来是为了能单测**：判断逻辑不依赖守护进程，
/// 也不依赖真网卡 / 真路由。
#[derive(Debug, Default, Clone)]
pub struct Facts {
    /// 守护进程状态。
    pub status: Status,
    /// 账号信息（没登录是 `None`）。
    pub account: Option<AccountInfo>,
    /// 当前用的会合服务器地址。
    pub server: Option<std::net::SocketAddr>,
    /// 防火墙入站放行的状态。
    pub firewall: FirewallInfo,
    /// 链路信息。
    pub links: Vec<LinkInfo>,
    /// 房间里其它成员的数量。
    pub peer_count: usize,
    /// 进程是不是提权跑的。
    pub elevated: bool,
    /// 是不是「不建虚拟网卡」模式（`--no-tun`）。
    pub no_tun: bool,
    /// 虚拟网段 `100.66.0.0/16` 的选中路由落在哪块网卡上。
    ///
    /// `None` = 查不到（平台不支持 / 没权限）。
    pub segment_route_owner: Option<String>,
    /// 入站隧道的目标许可策略（`loopback` / `all` / `allow:…`）。
    pub forward_policy: String,
    /// 本机 DNS 应答器监听在哪个地址（`None` = 没起 / 没查）。
    pub dns_addr: Option<String>,
    /// 本机的 NAT 映射行为（`unknown` / `stable` / `dependent`）。
    ///
    /// `dependent` = 对称 NAT（换个目的地，外部映射地址就变）——
    /// **两端都对称时直连建不起来**，只能走中继。
    pub nat: String,
    /// 超过路径 MTU 而被丢掉的包数（PMTUD）。
    ///
    /// **不为 0 说明路径 MTU 偏小**（比如走了窄路径），
    /// 大包会被丢掉 —— 已经回过 ICMP 让对方重新分片，
    /// 但传输确实会变慢。
    pub dropped_oversize: u64,
}

/// 跑一遍诊断，出一份报告。
pub fn report(facts: &Facts) -> DoctorReport {
    let mut report = DoctorReport::default();
    check_account(&mut report, facts);
    check_online(&mut report, facts);
    check_privilege(&mut report, facts);
    check_tun(&mut report, facts);
    check_routes(&mut report, facts);
    check_firewall(&mut report, facts);
    check_links(&mut report, facts);
    check_nat(&mut report, facts);
    check_dns(&mut report, facts);
    check_forward_policy(&mut report, facts);
    report
}

/// 账号：登录了没有、账号服务器在哪。
fn check_account(report: &mut DoctorReport, facts: &Facts) {
    match &facts.account {
        Some(account) => {
            report.push(
                "账号",
                DoctorStatus::Ok,
                format!(
                    "已登录 {}（本机设备 {}）",
                    account.username, account.device_name
                ),
            );
        }
        None => report.push_with_hint(
            "账号",
            DoctorStatus::Fail,
            "还没登录账号",
            "先在「登录」页登录或注册账号，再加入网络",
        ),
    }
}

/// 组网：入网了没有、会合服务器连上没有。
fn check_online(report: &mut DoctorReport, facts: &Facts) {
    let server = facts
        .server
        .map(|addr| addr.to_string())
        .unwrap_or_else(|| "未设置".to_string());
    match facts.status.server_connected {
        Some(true) => report.push("会合服务器", DoctorStatus::Ok, format!("已连上 {server}")),
        Some(false) => report.push_with_hint(
            "会合服务器",
            DoctorStatus::Fail,
            format!("连不上 {server}"),
            "检查网络与服务器地址；确认服务器上的端口是通的",
        ),
        None => report.push_with_hint(
            "会合服务器",
            DoctorStatus::Warn,
            format!("还没加入网络（当前配置：{server}）"),
            "加入网络后这里会显示连接状态",
        ),
    }
}

/// 权限：建网卡、加路由都要管理员 / root。
fn check_privilege(report: &mut DoctorReport, facts: &Facts) {
    if facts.elevated {
        report.push("进程权限", DoctorStatus::Ok, "已提权");
        return;
    }
    if facts.no_tun {
        report.push(
            "进程权限",
            DoctorStatus::Skip,
            "未提权（不建虚拟网卡的模式，不建网卡也不改路由）",
        );
        return;
    }
    report.push_with_hint(
        "进程权限",
        DoctorStatus::Warn,
        "未提权：建不了虚拟网卡，也加不了系统路由",
        "用管理员身份启动守护进程（Windows 靠服务启动时自动提权）",
    );
}

/// 虚拟网卡：建了没有、地址与 MTU。
fn check_tun(report: &mut DoctorReport, facts: &Facts) {
    if facts.no_tun {
        report.push(
            "虚拟网卡",
            DoctorStatus::Skip,
            "不建虚拟网卡的模式（--no-tun）",
        );
        return;
    }
    match &facts.status.tun {
        Some(tun) => report.push(
            "虚拟网卡",
            DoctorStatus::Ok,
            format!("{} · {} · MTU {}", tun.iface, tun.addr, tun.mtu),
        ),
        None => report.push_with_hint(
            "虚拟网卡",
            DoctorStatus::Fail,
            "虚拟网卡还没建起来",
            "看日志里的建网卡报错（数据目录下的 meshlinkd.log）",
        ),
    }
}

/// 路由自检：虚拟网段的路由落在谁身上。
fn check_routes(report: &mut DoctorReport, facts: &Facts) {
    let Some(tun) = facts.status.tun.as_ref() else {
        report.push("路由", DoctorStatus::Skip, "没有虚拟网卡，路由无从谈起");
        return;
    };
    // 网段被别的 VPN / 代理 TUN 占了 —— 症状是「ping 不通虚拟 IP」。
    if let Some(conflict) = facts.status.conflict.as_ref() {
        report.push_with_hint(
            "路由",
            DoctorStatus::Fail,
            conflict.clone(),
            "先退出占用的 VPN / 代理软件，再重新加入网络",
        );
        return;
    }
    match facts.segment_route_owner.as_deref() {
        Some(owner) if owner != tun.iface => report.push_with_hint(
            "路由",
            DoctorStatus::Fail,
            format!(
                "虚拟网段 100.66.0.0/16 的路由落在「{owner}」上，不是 {}",
                tun.iface
            ),
            "先退出占用的 VPN / 代理软件，再重新加入网络",
        ),
        Some(owner) => report.push(
            "路由",
            DoctorStatus::Ok,
            format!("虚拟网段的路由落在 {owner} 上"),
        ),
        // 查不到选中路由：可能没权限，也可能平台不支持。
        None => report.push(
            "路由",
            DoctorStatus::Skip,
            "查不到虚拟网段的选中路由（权限不足或平台不支持）",
        ),
    }
}

/// 防火墙：入站 UDP 放行了没有。
fn check_firewall(report: &mut DoctorReport, facts: &Facts) {
    let info = &facts.firewall;
    if let Some(error) = info.error.as_ref() {
        report.push_with_hint(
            "入站 UDP",
            DoctorStatus::Fail,
            format!("配置入站放行失败：{error}"),
            "以管理员身份重试，或手工放行守护进程的 UDP 端口",
        );
        return;
    }
    match info.allowed {
        Some(true) => report.push("入站 UDP", DoctorStatus::Ok, "已放行（能打洞直连）"),
        Some(false) => report.push_with_hint(
            "入站 UDP",
            DoctorStatus::Warn,
            "没放行：只能走中继，直连打不通（延迟高）",
            "在界面点「授权放行」，或手工放行守护进程的 UDP 入站",
        ),
        None => report.push(
            "入站 UDP",
            DoctorStatus::Skip,
            info.note
                .clone()
                .unwrap_or_else(|| "本平台查不到入站放行状态".to_string()),
        ),
    }
}

/// 名字解析：本机 DNS 应答器起没起。
fn check_dns(report: &mut DoctorReport, facts: &Facts) {
    match facts.dns_addr.as_deref() {
        Some(addr) => report.push(
            "名字解析",
            DoctorStatus::Ok,
            format!("本机 DNS 应答器在 {addr}（可以用名字访问对端）"),
        ),
        None => report.push(
            "名字解析",
            DoctorStatus::Skip,
            "本机 DNS 应答器没起（用虚拟 IP 访问不受影响）",
        ),
    }
}

/// 链路：几条直连、几条中继、延迟多少。
fn check_links(report: &mut DoctorReport, facts: &Facts) {
    let connected: Vec<&LinkInfo> = facts
        .links
        .iter()
        .filter(|link| link.state == meshlink_core::link::LinkState::Connected)
        .collect();
    if facts.peer_count == 0 {
        report.push(
            "链路",
            DoctorStatus::Skip,
            "房间里还没有别的设备，没有链路可查",
        );
        return;
    }
    if connected.is_empty() {
        report.push_with_hint(
            "链路",
            DoctorStatus::Fail,
            format!("房间里 {} 台设备，一条链路都没建起来", facts.peer_count),
            "看日志里的拨号失败原因；对端也要在同一个网络里",
        );
        return;
    }
    let direct = connected
        .iter()
        .filter(|link| link.path.kind == meshlink_core::link::PathKind::Direct)
        .count();
    let relay = connected.len() - direct;
    let rtts: Vec<u64> = connected.iter().filter_map(|link| link.rtt_ms).collect();
    let rtt_text = if rtts.is_empty() {
        "延迟未知".to_string()
    } else {
        let avg = rtts.iter().sum::<u64>() / rtts.len() as u64;
        format!("平均延迟 {avg} ms")
    };
    if direct == 0 {
        // **本机是对称 NAT 时**，结论可以更具体：
        // 对端也是对称 → 直连在协议层面就建不起来（NAT 的限制）。
        let hint = if facts.nat == "dependent" {
            "本机在对称 NAT 后面：直连打不通多半是对端也在对称 NAT 后面（NAT 的限制，             只能走中继）；换网络通常能直连"
        } else {
            "直连打不通多半是入站 UDP 没放行，或双方都在对称 NAT 后面"
        };
        report.push_with_hint(
            "链路",
            DoctorStatus::Warn,
            format!("{relay} 条中继、0 条直连（{rtt_text}）"),
            hint,
        );
    } else {
        report.push(
            "链路",
            DoctorStatus::Ok,
            format!("{direct} 条直连、{relay} 条中继（{rtt_text}）"),
        );
    }
    // **包比路径 MTU 大**：传输会慢（已经回过 ICMP 让对方重新分片，
    // 但路径本身的 MTU 就是小）。
    if facts.dropped_oversize > 0 {
        report.push_with_hint(
            "路径 MTU",
            DoctorStatus::Warn,
            format!(
                "有 {} 个包超过路径 MTU 被丢掉（已回 ICMP 让对方重新分片）",
                facts.dropped_oversize
            ),
            "大文件传输会变慢；直连路径的 MTU 通常是 1281，中继路径更小",
        );
    }
}

/// NAT 画像：直连打不通时最常见的原因之一。
///
/// **说清楚「这是 NAT 的限制，不是程序的 bug」**：两端都在对称 NAT 后面时，
/// 直连在协议层面就建不起来（换目的地就换端口 ⇒ 回包从别的端口来 ⇒ 被 NAT 丢掉）。
fn check_nat(report: &mut DoctorReport, facts: &Facts) {
    match facts.nat.as_str() {
        "stable" => report.push(
            "NAT 画像",
            DoctorStatus::Ok,
            "锥形 NAT（发往任何目的地都是同一个外部映射，直连有戏）",
        ),
        "dependent" => report.push_with_hint(
            "NAT 画像",
            DoctorStatus::Warn,
            "对称 NAT（换个目的地，外部映射端口就变）",
            "**对端也是对称 NAT 时直连建不起来，只能走中继** —— 这是 NAT 的限制；             换网络（手机热点 / 换个出口）通常能直连",
        ),
        _ => report.push(
            "NAT 画像",
            DoctorStatus::Skip,
            "还没测出 NAT 行为（样本不够，或还没入网）",
        ),
    }
}

/// 端口转发的目标许可策略。
fn check_forward_policy(report: &mut DoctorReport, facts: &Facts) {
    match facts.forward_policy.as_str() {
        "loopback" => report.push(
            "入站隧道策略",
            DoctorStatus::Ok,
            "只允许回环目标（默认，最安全）",
        ),
        "all" => report.push_with_hint(
            "入站隧道策略",
            DoctorStatus::Warn,
            "允许连任意目标（同网对端能借本机访问任何地址）",
            "不需要的话改回 loopback：meshlink forward-policy set loopback",
        ),
        other => report.push(
            "入站隧道策略",
            DoctorStatus::Ok,
            format!("只允许 {other} 网段"),
        ),
    }
}

/// 查虚拟网段的选中路由落在哪块网卡上（查不到是 `None`）。
pub fn segment_route_owner() -> Option<String> {
    // 100.66.0.0/16 里的第一个地址：选中路由看的是「这个网段归谁」。
    let probe = Ipv4Addr::new(100, 66, 0, 1);
    meshlink_core::router::route_owner(probe).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshlink_core::api::{Status, TunStatus};
    use meshlink_core::link::{LinkInfo, LinkState, PathKind, PathState, PathVia};

    /// 造一份「一切正常」的事实。
    fn ok_facts() -> Facts {
        Facts {
            status: Status {
                joined: true,
                vip: Some(Ipv4Addr::new(100, 66, 0, 1)),
                tun: Some(TunStatus {
                    iface: "meshlink0".to_string(),
                    addr: Ipv4Addr::new(100, 66, 0, 1),
                    mtu: 1380,
                }),
                server_connected: Some(true),
                ..Status::default()
            },
            account: Some(AccountInfo {
                account_id: "acct-1".to_string(),
                username: "alice".to_string(),
                device_id: "node-1".to_string(),
                device_name: "本机".to_string(),
            }),
            server: Some("203.0.113.5:7001".parse().unwrap()),
            firewall: FirewallInfo {
                mode: "auto".to_string(),
                configured: true,
                allowed: Some(true),
                error: None,
                note: None,
            },
            dropped_oversize: 0,
            nat: "stable".to_string(),
            dns_addr: None,
            links: vec![LinkInfo {
                peer_id: "node-2".to_string(),
                peer_alias: "对端".to_string(),
                vip: Some(Ipv4Addr::new(100, 66, 0, 2)),
                state: LinkState::Connected,
                path: PathState::new(PathKind::Direct, 0, PathVia::V4),
                is_dialer: false,
                rtt_ms: Some(20),
                tx_bytes: 10,
                rx_bytes: 20,
            }],
            peer_count: 1,
            elevated: true,
            no_tun: false,
            segment_route_owner: Some("meshlink0".to_string()),
            forward_policy: "loopback".to_string(),
        }
    }

    /// 按名字找一项检查。
    fn check<'a>(report: &'a DoctorReport, name: &str) -> &'a meshlink_core::api::DoctorCheck {
        report
            .checks
            .iter()
            .find(|check| check.name == name)
            .unwrap_or_else(|| panic!("报告里没有「{name}」这一项"))
    }

    #[test]
    fn 一切正常时没有失败项() {
        let report = report(&ok_facts());

        assert!(!report.has_failure(), "报告：{report:?}");
        assert_eq!(check(&report, "账号").status, DoctorStatus::Ok);
        assert_eq!(check(&report, "虚拟网卡").status, DoctorStatus::Ok);
        assert_eq!(check(&report, "路由").status, DoctorStatus::Ok);
        assert_eq!(check(&report, "入站 UDP").status, DoctorStatus::Ok);
        assert_eq!(check(&report, "链路").status, DoctorStatus::Ok);
    }

    #[test]
    fn 网段被别的网卡占住时报失败() {
        let mut facts = ok_facts();
        facts.segment_route_owner = Some("Clash".to_string());

        let report = report(&facts);

        assert!(report.has_failure());
        assert_eq!(check(&report, "路由").status, DoctorStatus::Fail);
        // 失败项必须带下一步该做什么。
        assert!(check(&report, "路由").hint.is_some());
    }

    #[test]
    fn 入站没放行时只是警告_还能走中继() {
        let mut facts = ok_facts();
        facts.firewall.allowed = Some(false);

        let report = report(&facts);

        assert_eq!(check(&report, "入站 UDP").status, DoctorStatus::Warn);
        // 中继也能用，不算失败。
        assert!(!report.has_failure());
    }

    #[test]
    fn 没登录算失败() {
        let mut facts = ok_facts();
        facts.account = None;

        let report = report(&facts);

        assert!(report.has_failure());
        assert_eq!(check(&report, "账号").status, DoctorStatus::Fail);
    }

    #[test]
    fn 全是中继时给警告并说明原因() {
        let mut facts = ok_facts();
        facts.links[0].path.kind = PathKind::Relay;

        let report = report(&facts);

        assert_eq!(check(&report, "链路").status, DoctorStatus::Warn);
        assert!(check(&report, "链路").hint.is_some());
    }

    /// 有包超过路径 MTU 被丢掉 → 单独一项「路径 MTU」给警告。
    #[test]
    fn 有包超过路径_mtu_时给出警告() {
        let mut facts = ok_facts();
        facts.dropped_oversize = 12;

        let report = report(&facts);

        let check = check(&report, "路径 MTU");
        assert_eq!(check.status, DoctorStatus::Warn);
        assert!(check.detail.contains("12"), "{}", check.detail);
        assert!(check.hint.is_some());
    }

    /// 没有超 MTU 的包 → 不出这一项（别给无意义的提示）。
    #[test]
    fn 没有超_mtu_的包_就不提这一项() {
        let report = report(&ok_facts());
        assert!(report.checks.iter().all(|c| c.name != "路径 MTU"));
    }

    #[test]
    fn 房间里没有设备时链路这一项跳过() {
        let mut facts = ok_facts();
        facts.peer_count = 0;
        facts.links.clear();

        let report = report(&facts);

        assert_eq!(check(&report, "链路").status, DoctorStatus::Skip);
    }

    #[test]
    fn 不建网卡时跳过网卡与路由两项() {
        let mut facts = ok_facts();
        facts.no_tun = true;
        facts.elevated = false;
        facts.status.tun = None;

        let report = report(&facts);

        assert_eq!(check(&report, "虚拟网卡").status, DoctorStatus::Skip);
        assert_eq!(check(&report, "路由").status, DoctorStatus::Skip);
        // 没提权 + 不建网卡 → 这一项「跳过」（不是「警告」：本来就不需要）。
        assert_eq!(check(&report, "进程权限").status, DoctorStatus::Skip);
    }

    #[test]
    fn 未提权时权限这一项给警告() {
        let mut facts = ok_facts();
        facts.elevated = false;

        let report = report(&facts);

        assert_eq!(check(&report, "进程权限").status, DoctorStatus::Warn);
    }

    #[test]
    fn 对称_nat_这一项要说清楚是_nat_的限制() {
        let mut facts = ok_facts();
        facts.nat = "dependent".to_string();

        let report = report(&facts);

        let check = check(&report, "NAT 画像");
        assert_eq!(check.status, DoctorStatus::Warn);
        assert!(
            check
                .hint
                .as_deref()
                .unwrap_or_default()
                .contains("只能走中继"),
            "要说明白：两端都对称时直连建不起来：{check:?}"
        );
    }

    #[test]
    fn 锥形_nat_这一项是好的() {
        let report = report(&ok_facts());
        assert_eq!(check(&report, "NAT 画像").status, DoctorStatus::Ok);
    }

    #[test]
    fn 还没测出_nat_行为时这一项跳过() {
        let mut facts = ok_facts();
        facts.nat = "unknown".to_string();

        let report = report(&facts);

        assert_eq!(check(&report, "NAT 画像").status, DoctorStatus::Skip);
    }

    #[test]
    fn 本机是对称_nat_且全是中继时_链路的提示更具体() {
        let mut facts = ok_facts();
        facts.nat = "dependent".to_string();
        facts.peer_count = 1;
        facts.links = vec![LinkInfo {
            peer_id: "node-2".to_string(),
            peer_alias: "对端".to_string(),
            vip: Some(Ipv4Addr::new(100, 66, 0, 2)),
            state: LinkState::Connected,
            path: PathState::new(PathKind::Relay, 0, PathVia::V4),
            is_dialer: false,
            rtt_ms: Some(40),
            tx_bytes: 10,
            rx_bytes: 20,
        }];

        let report = report(&facts);

        let check = check(&report, "链路");
        assert_eq!(check.status, DoctorStatus::Warn);
        assert!(
            check
                .hint
                .as_deref()
                .unwrap_or_default()
                .contains("对称 NAT"),
            "提示要说清是对称 NAT 的锅：{check:?}"
        );
    }

    #[test]
    fn 允许任意目标时策略这一项给警告() {
        let mut facts = ok_facts();
        facts.forward_policy = "all".to_string();

        let report = report(&facts);

        assert_eq!(check(&report, "入站隧道策略").status, DoctorStatus::Warn);
    }
}
