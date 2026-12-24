//! 锚点每一轮喷哪些端口。
//!
//! 池式打洞里，锚点只有一条通道，它要往池的公网 IP 喷一堆端口，
//! 撞上池某条通道的对外端口才算打通。这个「喷哪些」的决策单独放这里：
//!
//! * 先试**预测**出来的端口（数量少、命中率高）；
//! * 不够就均匀采样补齐（[`crate::link::nat::sample_ports`]）；
//! * 轮次之间不重复（用过的端口记进排除集）；
//! * 测试用的端口提示保留（按给定顺序分批取，让「撞上」变成确定的事）。

use std::collections::HashSet;
use std::net::IpAddr;

use crate::link::nat;

/// 锚点这一轮喷的端口。
pub(crate) struct Ports {
    /// 池的公网 IP（喷的目标地址）。
    #[allow(dead_code)]
    pool_ip: IpAddr,
    /// 端口预测的结果：先试它们。
    predicted: Vec<u16>,
    /// 已经用过的端口（轮次之间不重复）。
    excluded: HashSet<u16>,
    /// 测试用的端口提示（按给定顺序分批取）。
    hints: Option<Vec<u16>>,
    /// 提示取到哪儿了。
    hints_cursor: usize,
    /// 这一轮的端口。
    current: Vec<u16>,
    /// 这一轮取到哪儿了。
    cursor: usize,
}

impl Ports {
    /// 新建一个端口集。
    ///
    /// * `pool_ip`：池的公网 IP；
    /// * `predicted`：端口预测的结果；
    /// * `skip`：一开始就跳过的端口（对端登记过的、跟池同一个 IP 的端口）。
    pub fn new(pool_ip: IpAddr, predicted: Vec<u16>, skip: HashSet<u16>) -> Self {
        Self {
            pool_ip,
            predicted,
            excluded: skip,
            hints: None,
            hints_cursor: 0,
            current: Vec::new(),
            cursor: 0,
        }
    }

    /// 指定端口提示（代替随机采样）。只给测试用。
    pub fn set_hints(&mut self, ports: Vec<u16>) {
        self.hints = Some(ports);
        self.hints_cursor = 0;
    }

    /// 开始一轮：挑出这一轮要喷的端口（升序）。
    pub fn begin_round(&mut self, count: usize) {
        self.cursor = 0;
        // 测试模式：按给定列表依次取
        if let Some(hints) = &self.hints {
            let start = self.hints_cursor.min(hints.len());
            let end = (start + count).min(hints.len());
            self.hints_cursor = end;
            self.current = hints[start..end].to_vec();
            return;
        }
        let mut picked: Vec<u16> = Vec::new();
        // 1) 先试**预测**出来的端口（数量很少，但命中率高）。
        //    **已试过的跳过**：第二轮不重复第一轮的端口。
        for port in &self.predicted {
            if picked.len() >= count {
                break;
            }
            if self.excluded.contains(port) || picked.contains(port) {
                continue;
            }
            picked.push(*port);
        }
        // 2) 不够就均匀采样（预测不准时至少还有采样兜底）。
        if picked.len() < count {
            let mut avoid = self.excluded.clone();
            avoid.extend(picked.iter().copied());
            picked.extend(nat::sample_ports(count - picked.len(), &avoid));
        }
        // 排序只是为了按升序发；采样本身是均匀覆盖整个范围的
        picked.sort_unstable();
        self.excluded.extend(picked.iter().copied());
        self.current = picked;
    }

    /// 这一轮的下一个可用端口（验证失败过的端口不再返回）。
    pub fn next_port(&mut self, failed: &HashSet<u16>) -> Option<u16> {
        while let Some(&port) = self.current.get(self.cursor) {
            self.cursor += 1;
            if !failed.contains(&port) {
                return Some(port);
            }
        }
        None
    }

    /// 这一轮的端口（升序）。
    pub fn current(&self) -> &[u16] {
        &self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip() -> IpAddr {
        "198.51.100.7".parse().unwrap()
    }

    #[test]
    fn 锚点先试预测端口再随机喷() {
        let mut ports = Ports::new(ip(), vec![31001, 31002], HashSet::new());
        ports.begin_round(1000);
        let cur = ports.current().to_vec();
        assert_eq!(cur.len(), 1000);
        assert!(
            cur.contains(&31001) && cur.contains(&31002),
            "预测的端口要排在前面：{cur:?}"
        );
        assert!(cur.windows(2).all(|w| w[0] < w[1]), "按升序发");
    }

    #[test]
    fn 第二轮不重复第一轮() {
        let mut ports = Ports::new(ip(), vec![], HashSet::new());
        ports.begin_round(500);
        let first = ports.current().to_vec();
        ports.begin_round(500);
        let second = ports.current().to_vec();
        assert_eq!(first.len(), 500);
        assert_eq!(second.len(), 500);
        assert!(
            first.iter().all(|p| !second.contains(p)),
            "两轮的端口不该重复"
        );
    }

    #[test]
    fn 测试提示按顺序分批取() {
        let mut ports = Ports::new(ip(), vec![], HashSet::new());
        let hints: Vec<u16> = (40000..40400).collect();
        ports.set_hints(hints.clone());
        ports.begin_round(200);
        assert_eq!(ports.current(), &hints[..200]);
        ports.begin_round(200);
        assert_eq!(ports.current(), &hints[200..400]);
    }

    #[test]
    fn 排除项不会被选中() {
        let mut ports = Ports::new(ip(), vec![31001], HashSet::from([31001u16]));
        ports.begin_round(10);
        assert!(
            !ports.current().contains(&31001),
            "排除的端口不该被选中：{:?}",
            ports.current()
        );
    }

    #[test]
    fn 验证失败过的端口不再返回() {
        let mut ports = Ports::new(ip(), vec![], HashSet::new());
        ports.begin_round(10);
        let cur = ports.current().to_vec();
        assert_eq!(ports.next_port(&HashSet::new()), Some(cur[0]));
        assert_eq!(ports.next_port(&HashSet::new()), Some(cur[1]));
        // 第 2 个端口验证失败 → 跳过它
        let failed = HashSet::from([cur[1]]);
        assert_eq!(ports.next_port(&failed), Some(cur[2]));
    }
}
