//! 探测目标的选择：这一轮往哪儿发探测包。
//!
//! 两端要发的东西不一样：
//!
//! * **普通打洞**：往对端上报的各个地址（公网映射、公网地址、内网候选）轮着发；
//! * **池式打洞**：池那一侧往锚点发（已知目标每条通道一份，因为 NAT 的过滤是
//!   **按通道记**的），锚点那一侧往池的公网 IP 喷端口。
//!
//! 端口预测（[`crate::link::nat::PortPredictor`]）的结果也在这里汇入：
//! 预测出来的端口排在已知目标后面。

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};

use crate::link::control;
use crate::link::nat;

/// 一轮打洞要用的探测目标。
pub(crate) struct Targets {
    /// 普通打洞要探测的对端地址。
    pub basic: Vec<SocketAddr>,
    /// 池式打洞的探测目标（池侧用；锚点侧是喷端口，不看这个）。
    pub pool: Vec<SocketAddr>,
    /// 端口预测的结果：对端「朝我们」的映射端口的候选。
    pub predicted: Vec<u16>,
    /// 对端已知的 IP 集合：探测包只要来自这些 IP 才认。
    ///
    /// 端口不设限——NAT 的端口映射随目的地变，对端从哪个端口发过来事先说不准。
    /// 真正的身份校验靠探测包的 HMAC 签名。
    pub peer_ips: Vec<IpAddr>,
    /// 锚点不试的端口（对端登记过的、跟池同一个 IP 的端口）。
    pub skip_ports: HashSet<u16>,
    /// 池的公网 IP（锚点往它喷端口）。
    pub pool_ip: IpAddr,
}

impl Targets {
    /// 空的目��集（方案还没定下来时用）。
    pub fn empty() -> Self {
        Self {
            basic: Vec::new(),
            pool: Vec::new(),
            predicted: Vec::new(),
            peer_ips: Vec::new(),
            skip_ports: HashSet::new(),
            pool_ip: IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
        }
    }

    /// 按方案与对端的上报，算出这一轮的目标。
    ///
    /// * `plan`：两端谈定的方案；
    /// * `is_dialer`：本端是不是拨号端；
    /// * `peer`：对端上报的 Hello（采样 + 公网地址）；
    /// * `peer_public`：会合服务器眼里的对端公网地址；
    /// * `peer_addrs`：对端登记过的其它地址（内网候选）。
    pub fn build(
        plan: &control::Plan,
        is_dialer: bool,
        peer: &control::Hello,
        peer_public: Option<SocketAddr>,
        peer_addrs: &[SocketAddr],
    ) -> Self {
        let is_pool = plan.mode == control::Mode::Pool && plan.anchor_is_dialer != is_dialer;

        // 普通打洞：要探测对端的哪些地址。
        // 首选对端 STUN 看到的映射（那是「对端发包用的端口」），其次是会合服务器看到的公网地址。
        let mut basic: Vec<SocketAddr> = Vec::new();
        for sample in &peer.samples {
            if !basic.contains(&sample.mapped) {
                basic.push(sample.mapped);
            }
        }
        if let Some(public) = peer.public {
            if !basic.contains(&public) {
                basic.push(public);
            }
        }
        // 会合服务器眼里的对端公网地址：STUN 不可用时，这是唯一的线索
        if let Some(public) = peer_public {
            if !basic.contains(&public) {
                basic.push(public);
            }
        }
        for addr in peer_addrs {
            if !basic.contains(addr) {
                basic.push(*addr);
            }
        }

        // 池式打洞：池要知道往哪儿发。
        //
        // 只用**对端上报的地址**（会合服务器看到的公网映射、对端报给自己的公网地址），
        // 不用对端登记的局域网候选：局域网地址只在同网段才有意义，
        // 跨网时不但没用，还会让池改从局域网地址发包——那条路常被防火墙挡掉，
        // 表现是「路径切换成功、验证也过了，之后连接却静悄悄地断掉」。
        let mut known: Vec<SocketAddr> = vec![plan.anchor_endpoint];
        for sample in &peer.samples {
            if !known.contains(&sample.mapped) {
                known.push(sample.mapped);
            }
        }
        if let Some(public) = peer.public {
            if !known.contains(&public) {
                known.push(public);
            }
        }
        if let Some(public) = peer_public {
            if !known.contains(&public) {
                known.push(public);
            }
        }

        // **端口预测**（见 [`nat::PortPredictor`]）：两端都是对称 NAT 时，
        // 锚点只认「池发给锚点那个目的地映射端口」的包 —— 锚点对服务器的映射端口
        // （我们从会合服务器看到的那个）不是它对我们的映射端口，必须猜。
        // 按观测到的映射端口推算（步长/邻位），几十个端口就能覆盖到。
        let predicted_ports = nat::PortPredictor::predict(nat::observations(peer, peer_public));
        let anchor_ip = plan.anchor_endpoint.ip();
        let predicted_addrs: Vec<SocketAddr> = predicted_ports
            .iter()
            .map(|port| SocketAddr::new(anchor_ip, *port))
            .collect();

        // **已知目标要先给每条通道都打一遍**：NAT 的过滤是**按通道记的**
        // （这条通道没向对方发过包，对方发来的包就被丢）。
        // 目标列表是逐个探测轮着用的，所以把第一个已知目标重复「通道数」份，
        // 让每条通道都轮到它。
        let mut pool: Vec<SocketAddr> = Vec::new();
        if let Some(first) = known.first() {
            for _ in 0..plan.budget.pool_size.max(1) {
                pool.push(*first);
            }
        }
        for addr in known.iter().skip(1) {
            if !pool.contains(addr) {
                pool.push(*addr);
            }
        }
        for addr in predicted_addrs {
            if !pool.contains(&addr) {
                pool.push(addr);
            }
        }

        // 对端可能用到的 IP：探测包来自这些 IP 才认。
        let mut ips: Vec<IpAddr> = peer.samples.iter().map(|s| s.mapped.ip()).collect();
        if let Some(public) = peer.public {
            ips.push(public.ip());
        }
        if let Some(public) = peer_public {
            ips.push(public.ip());
        }
        ips.extend(peer_addrs.iter().map(|a| a.ip()));
        ips.sort();
        ips.dedup();

        // 锚点不用去试对端登记过的端口：它们要是不通，普通打洞早就成了
        let mut skip_ports: HashSet<u16> = HashSet::new();
        if !is_pool && plan.mode == control::Mode::Pool {
            let pool_ip = plan.pool_ip;
            skip_ports.extend(
                peer_addrs
                    .iter()
                    .filter(|a| a.ip() == pool_ip)
                    .map(|a| a.port()),
            );
        }

        Self {
            basic,
            pool,
            predicted: predicted_ports,
            peer_ips: ips,
            skip_ports,
            pool_ip: plan.pool_ip,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(raw: &str) -> SocketAddr {
        raw.parse().unwrap()
    }

    /// 一个池式方案。
    fn plan(anchor: SocketAddr, pool_ip: &str, anchor_is_dialer: bool) -> control::Plan {
        control::Plan {
            round: [1; 16],
            mode: control::Mode::Pool,
            anchor_is_dialer,
            anchor_endpoint: anchor,
            pool_ip: pool_ip.parse().unwrap(),
            budget: control::Budget::DEFAULT,
            duration_ms: 10_000,
        }
    }

    /// 一条采样。
    fn sample(server: &str, mapped: &str) -> control::Sample {
        control::Sample {
            server: addr(server),
            mapped: addr(mapped),
            age_ms: 500,
        }
    }

    fn hello(samples: Vec<control::Sample>, public: Option<&str>) -> control::Hello {
        control::Hello {
            samples,
            public: public.map(addr),
            budget: control::Budget::DEFAULT,
            remaining_ms: 30_000,
        }
    }

    #[test]
    fn 池的已知目标每条通道一份_预测排在后面() {
        let anchor = addr("203.0.113.1:40000");
        let plan = plan(anchor, "198.51.100.7", true);
        // 对端（池）上报的采样：第一个就是锚点的公网地址
        let peer = hello(
            vec![
                sample("1.1.1.1:3478", "203.0.113.1:40000"),
                sample("2.2.2.2:3478", "198.51.100.7:31000"),
            ],
            Some("203.0.113.1:40000"),
        );
        let targets = Targets::build(&plan, true, &peer, None, &[]);
        let pool = &targets.pool;
        let predicted = nat::PortPredictor::predict(nat::observations(&peer, None));
        assert!(predicted.len() >= 2, "要有预测端口：{predicted:?}");
        assert_eq!(
            pool.len(),
            128 + 1 + predicted.len(),
            "128 个已知目标 + 1 个其它已知目标 + 预测端口"
        );
        assert!(
            pool[..128].iter().all(|a| *a == anchor),
            "已知目标要每条通道一份：{:?}",
            &pool[..128]
        );
        assert_eq!(pool[128], addr("198.51.100.7:31000"), "接着是其它已知目标");
        assert_eq!(
            pool[129],
            SocketAddr::new(anchor.ip(), predicted[0]),
            "预测端口排在后面"
        );
        assert_eq!(pool[130], SocketAddr::new(anchor.ip(), predicted[1]));
        let mut seen = HashSet::new();
        assert!(
            pool[128..].iter().all(|a| seen.insert(*a)),
            "除已知目标外不重复：{:?}",
            &pool[128..]
        );
    }

    #[test]
    fn 预测只取公网_ipv4_样本() {
        let anchor = addr("203.0.113.1:40000");
        let plan = plan(anchor, "198.51.100.7", true);
        let peer = hello(
            vec![
                sample("1.1.1.1:3478", "192.168.1.5:4000"),
                sample("2.2.2.2:3478", "[240e::1]:4001"),
                sample("3.3.3.3:3478", "203.0.113.9:40002"),
                sample("4.4.4.4:3478", "203.0.113.9:40004"),
            ],
            Some("203.0.113.9:40006"),
        );
        let targets = Targets::build(&plan, true, &peer, None, &[]);
        assert!(
            targets.predicted.contains(&40008),
            "按步长 +2 往后推：{:?}",
            targets.predicted
        );
        assert!(
            !targets.predicted.contains(&4000) && !targets.predicted.contains(&4001),
            "局域网地址与 IPv6 不参与预测：{:?}",
            targets.predicted
        );
    }

    #[test]
    fn 锚点跳过对端登记的同_ip_端口() {
        let anchor = addr("203.0.113.1:40000");
        let plan = plan(anchor, "198.51.100.7", true);
        let peer = hello(vec![], None);
        let peer_addrs = vec![addr("198.51.100.7:55555")];
        // 本端是锚点 → 跳过对端登记的、跟池同一个 IP 的端口
        let anchor_side = Targets::build(&plan, true, &peer, None, &peer_addrs);
        assert_eq!(anchor_side.skip_ports, HashSet::from([55_555u16]));
        // 本端是池 → 不跳过
        let pool_side = Targets::build(&plan, false, &peer, None, &peer_addrs);
        assert!(pool_side.skip_ports.is_empty());
    }

    #[test]
    fn 普通打洞的目标不重复() {
        let mut plan = plan(addr("203.0.113.1:40000"), "198.51.100.7", true);
        plan.mode = control::Mode::Basic;
        let peer = hello(
            vec![
                sample("1.1.1.1:3478", "203.0.113.9:40000"),
                sample("2.2.2.2:3478", "203.0.113.9:40000"),
            ],
            Some("203.0.113.9:40000"),
        );
        let peer_addrs = vec![addr("203.0.113.9:40000"), addr("192.168.1.9:5000")];
        let targets = Targets::build(
            &plan,
            true,
            &peer,
            Some(addr("203.0.113.9:40000")),
            &peer_addrs,
        );
        assert_eq!(
            targets.basic,
            vec![addr("203.0.113.9:40000"), addr("192.168.1.9:5000")],
            "同一个地址只出现一次"
        );
    }
}
