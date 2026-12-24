//! NAT 分析：把采样变成「能不能打、怎么打」的结论。
//!
//! 这一层只做判断，不碰网络：
//!
//! * [`analyze`]：样本 → 映射行为（锥形 / 对称）+ 端口模式（线性 / 乱跳）；
//! * [`Observed`]：带**分配序号**的观测——端口预测必须按「NAT 先后分配」的顺序算，
//!   而样本里的时间是「最近一次看到的时间」，拿它排序会推反步长；
//! * [`PortPredictor`]：按观测到的端口推算对端「朝我们」的映射端口。
//!
//! 端口模式来自 MiniRTC 的 `AnalyzeNatMappings`（`src/ice/nat_traversal.h`）：
//! 认得出「线性分配」就能按步长猜端口；认不出就退回邻位试探。

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use rand::Rng;

use crate::stun::{self, MappingBehavior, MappingSample};

/// 目标端口的采样范围（1024 以下是系统保留端口，NAT 不会往外分）。
pub const PORT_LO: u16 = 1024;
/// 目标端口的采样范围上界。
pub const PORT_HI: u16 = 65535;
/// 端口「线性分配」的步长上限：相邻差超过这个数就不算线性（那是按目的地散列）。
pub const LINEAR_STEP_LIMIT: i32 = 1024;

/// 分配序号的全局计数器。
static SEQ: AtomicU32 = AtomicU32::new(1);

/// 一次 NAT 映射观测：样本 + 它是第几个被分配出来的。
///
/// `seq` 在**第一次**看到某个目的地时取，之后同一个目的地再被看到只更新
/// 映射地址与时间，`seq` 不变——它记的是「NAT 分配这条映射的先后」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observed {
    /// 采样本体。
    pub sample: MappingSample,
    /// 分配序号（全局递增）。
    pub seq: u32,
}

impl Observed {
    /// 第一次看到某个目的地：取一个新的分配序号。
    pub fn new(server: SocketAddr, mapped: SocketAddr, at: Instant) -> Self {
        Self {
            sample: MappingSample { server, mapped, at },
            seq: SEQ.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// 同一个目的地又被看到：只更新映射与时间，分配序号不变。
    pub fn note(&mut self, mapped: SocketAddr, at: Instant) {
        self.sample.mapped = mapped;
        self.sample.at = at;
    }
}

/// 观测 → 采样（保持输入顺序）。
pub fn samples_of(obs: &[Observed]) -> Vec<MappingSample> {
    obs.iter().map(|o| o.sample).collect()
}

/// 合成两路观测成一份画像：按目的地去重（会合的优先），**按分配先后排**。
///
/// 顺序很重要：报给对端的采样列表就是这个顺序，对端会把它当作「分配先后」来推步长。
pub fn profile_samples(rendezvous: &[Observed], stun_obs: &[Observed]) -> Vec<MappingSample> {
    let mut seen: HashSet<SocketAddr> = HashSet::new();
    let mut out: Vec<(u32, MappingSample)> = Vec::new();
    for o in rendezvous.iter().chain(stun_obs.iter()) {
        if seen.insert(o.sample.server) {
            out.push((o.seq, o.sample));
        }
    }
    // 稳定排序：序号相同就保持输入顺序
    out.sort_by_key(|(seq, _)| *seq);
    out.into_iter().map(|(_, sample)| sample).collect()
}

/// 端口分配模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortPattern {
    /// 看不出来（样本太少，或公网 IP 不一致）。
    Unknown,
    /// 稳定映射：所有目的地看到同一个端口。
    Stable,
    /// 线性分配：相邻端口差都等于 `step`。
    Linear(i32),
    /// 乱跳：不是线性分配。
    Irregular,
}

/// NAT 分析结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Analysis {
    /// 映射行为：锥形 / 对称 / 还不知道。
    pub mapping: MappingBehavior,
    /// 端口分配模式。
    pub pattern: PortPattern,
    /// 参与判断的样本数（去重、剔除过期之后）。
    pub samples: usize,
    /// 参与判断的样本来自几个不同的**目的地 IP**。
    ///
    /// 全都来自同一个 IP 时，「映射行为」的结论可能偏乐观（换一条线路端口就变了）。
    pub distinct_ips: usize,
}

/// 去掉过期的样本，同一目的地只留最新的一条（位置取第一次出现处）。
pub fn dedup(samples: &[MappingSample], now: Instant) -> Vec<MappingSample> {
    let mut latest: Vec<MappingSample> = Vec::new();
    for sample in samples.iter().copied() {
        if now.saturating_duration_since(sample.at) > stun::MAX_AGE {
            continue;
        }
        match latest.iter_mut().find(|s| s.server == sample.server) {
            Some(known) => {
                if sample.at > known.at {
                    *known = sample;
                }
            }
            None => latest.push(sample),
        }
    }
    latest
}

/// 分析一份采样：映射行为 + 端口模式。
///
/// **输入顺序即分配先后**（端口模式靠它判断步长方向）。
pub fn analyze(samples: &[MappingSample], now: Instant) -> Analysis {
    let latest = dedup(samples, now);
    let count = latest.len();
    let distinct_ips = {
        let mut ips: Vec<IpAddr> = latest.iter().map(|s| s.server.ip()).collect();
        ips.sort();
        ips.dedup();
        ips.len()
    };
    let mapping = stun::classify(samples, now, stun::MAX_AGE);
    let pattern = match mapping {
        MappingBehavior::Unknown => PortPattern::Unknown,
        MappingBehavior::Stable => PortPattern::Stable,
        MappingBehavior::Dependent => {
            // 公网 IP 都不一致时，端口之间的差说明不了问题（可能是多出口）
            let mut mapped_ips: Vec<IpAddr> = latest.iter().map(|s| s.mapped.ip()).collect();
            mapped_ips.sort();
            mapped_ips.dedup();
            if mapped_ips.len() > 1 || count < 3 {
                PortPattern::Unknown
            } else {
                let ports: Vec<i32> = latest.iter().map(|s| s.mapped.port() as i32).collect();
                let step = ports[1] - ports[0];
                let consistent = ports.windows(2).all(|w| w[1] - w[0] == step);
                if consistent && step != 0 && step.abs() <= LINEAR_STEP_LIMIT {
                    PortPattern::Linear(step)
                } else {
                    PortPattern::Irregular
                }
            }
        }
    };
    Analysis {
        mapping,
        pattern,
        samples: count,
        distinct_ips,
    }
}

/// 分析结论的中文描述（给日志用）。
pub fn describe(analysis: &Analysis) -> String {
    match analysis.mapping {
        MappingBehavior::Unknown => "未知".to_string(),
        MappingBehavior::Stable => "稳定映射（锥形）".to_string(),
        MappingBehavior::Dependent => match analysis.pattern {
            PortPattern::Linear(step) => format!("依赖映射（对称，端口步长 {step:+}）"),
            PortPattern::Irregular => "依赖映射（对称，端口乱跳）".to_string(),
            _ => "依赖映射（对称）".to_string(),
        },
    }
}

/// 端口预测的观测来源：对端**已经公网可见**的那些映射端口。
///
/// 来源：对端上报的采样、对端报给自己的公网地址、会合服务器眼里的对端公网地址。
/// **只取公网 IPv4**（局域网地址的端口分配跟公网映射不是一回事，
/// 拿来推步长会带偏 —— 参考 MiniRTC 的 `IsPublicIpv4ForPrediction`）。
pub fn observations(hello: &super::control::Hello, peer_public: Option<SocketAddr>) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::new();
    let push = |addr: SocketAddr, out: &mut Vec<u16>| {
        if !crate::candidate::is_public_v4(addr.ip()) {
            return;
        }
        if !out.contains(&addr.port()) {
            out.push(addr.port());
        }
    };
    for sample in &hello.samples {
        push(sample.mapped, &mut out);
    }
    if let Some(public) = hello.public {
        push(public, &mut out);
    }
    if let Some(public) = peer_public {
        push(public, &mut out);
    }
    out
}

/// 在端口空间里均匀、无放回地采 `count` 个端口（升序返回）。
pub fn sample_ports(count: usize, exclude: &HashSet<u16>) -> Vec<u16> {
    let mut candidates: Vec<u16> = (PORT_LO..=PORT_HI)
        .filter(|port| !exclude.contains(port))
        .collect();
    let take = count.min(candidates.len());
    let mut rng = rand::thread_rng();
    // 部分 Fisher–Yates：只洗前 take 个
    for i in 0..take {
        let j = rng.gen_range(i..candidates.len());
        candidates.swap(i, j);
    }
    let mut out: Vec<u16> = candidates.into_iter().take(take).collect();
    out.sort_unstable();
    out
}

/// 端口预测器：按**观测到的**对端映射端口，推算它「朝我们」的映射端口。
///
/// 参考 MiniRTC 的 `RemotePortPredictor`（`src/ice/nat_traversal.h`）：
///
/// * 观测到的端口按顺序记下来；同一台 NAT 给不同目的地分配的端口
///   之间**可能有固定步长**；
/// * **步长只在 ≥3 个样本、相邻差一致、且 |步长| ≤ 64 时才采信**
///   （路由器按目的地散列时差是乱的，这时预测没意义）；
/// * 没有可信步长时，就在已观测端口的**邻位**试（±1、±2、±3……）——
///   端口一般落在已观测端口附近；
/// * 预测数量有上限（每次观测 8 个、总共 32 个），
///   不铺满整个端口空间（铺满了也没预算）。
///
/// **为什么需要它**（两端都是对称 NAT 时的硬伤）：
///
/// 对称 NAT 的映射端口**随目的地变**。锚点给池发包用的那个映射端口，
/// 和池给锚点发包用的那个映射端口，**不是同一个**：
///
/// * 池发给锚点的探测包，打到锚点「对服务器」的映射端口上 —— 锚点的 NAT
///   认不出这个源地址，包直接被丢（**这正是两边都对称时打不通的原因**）；
/// * 要让探测包进得去，必须打到锚点「对池」的映射端口上，而那个端口
///   事先谁也不知道 —— 只能猜。
///
/// 盲猜整个 1024–65535（64512 个端口）的话，一轮预算 1024 个 ≈ 1.6%，
/// 两轮下来 3% —— 实际表现就是「一直只能走中继」。
/// 按观测到的步长/邻位猜，几十个端口就能覆盖到。
pub struct PortPredictor {
    /// 观测到的端口（按观测顺序 = 分配先后）。
    observed: Vec<u16>,
    /// 按当前整段观测算出来的候选端口。
    candidates: Vec<u16>,
}

impl PortPredictor {
    /// 预测总数上限。
    pub const MAX_PREDICTIONS: usize = 32;
    /// 一次观测最多给出几个预测。
    const PER_OBSERVATION: usize = 8;
    /// 步长的采信上限。
    const STEP_LIMIT: i32 = 64;

    /// 新建一个空的预测器。
    pub fn new() -> Self {
        Self {
            observed: Vec::new(),
            candidates: Vec::new(),
        }
    }

    /// 已经给出多少个预测。
    pub fn predictions(&self) -> usize {
        self.candidates.len()
    }

    /// 记一个观测到的端口，返回当前的候选端口。
    ///
    /// 候选是按**整段观测**算出来的：有可信步长就按步长往后推，
    /// 没有就在**最新**观测端口的邻位试（规格书 §3.2）。
    pub fn observe(&mut self, port: u16) -> Vec<u16> {
        if port == 0
            || !(PORT_LO..=PORT_HI).contains(&port)
            || self.observed.contains(&port)
            || self.observed.len() >= 8
        {
            return self.candidates.clone();
        }
        self.observed.push(port);
        self.candidates = self.compute();
        self.candidates.clone()
    }

    /// 按整段观测算候选端口。
    fn compute(&self) -> Vec<u16> {
        let Some(&last) = self.observed.last() else {
            return Vec::new();
        };
        if self.observed.len() < 2 {
            return Vec::new();
        }
        // 步长：≥3 个样本、相邻差一致、|步长| ≤ 64 才采信。
        let mut step = 0i32;
        if self.observed.len() >= 3 {
            let candidate = self.observed[1] as i32 - self.observed[0] as i32;
            let consistent = self
                .observed
                .windows(2)
                .all(|w| w[1] as i32 - w[0] as i32 == candidate);
            if consistent && candidate.abs() <= Self::STEP_LIMIT {
                step = candidate;
            }
        }
        let mut out = Vec::new();
        // 步长可信时按步长往后推，推满上限；步长不可信时只在最新观测端口的邻位试
        // （±1…±4，8 个）—— 那时步长是乱的，推得远也是瞎猜。
        let count = if step != 0 {
            Self::MAX_PREDICTIONS
        } else {
            Self::PER_OBSERVATION
        };
        for i in 1..=count as i32 {
            if out.len() >= Self::MAX_PREDICTIONS {
                break;
            }
            // 有可信步长就按步长推；没有就在左右邻位交替试（+1、-1、+2、-2……）。
            let offset = if step != 0 {
                step * i
            } else {
                ((i + 1) / 2) * if i % 2 == 1 { 1 } else { -1 }
            };
            let value = last as i32 + offset;
            if !(PORT_LO as i32..=PORT_HI as i32).contains(&value) {
                continue;
            }
            let candidate = value as u16;
            if self.observed.contains(&candidate) || out.contains(&candidate) {
                continue;
            }
            out.push(candidate);
        }
        out
    }

    /// 用一组观测到的端口建预测器，返回候选端口。
    ///
    /// **端口必须按分配先后给**：线性分配的 NAT，顺序反了推出来的步长方向也反了，
    /// 预测会落到已经用过的端口上。
    pub fn predict(observed: impl IntoIterator<Item = u16>) -> Vec<u16> {
        let mut predictor = Self::new();
        let mut out = Vec::new();
        for port in observed {
            out = predictor.observe(port);
        }
        out
    }
}

impl Default for PortPredictor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::time::Duration;

    fn addr(ip: [u8; 4], port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port)
    }

    /// 一个采样：目的地 `server`，映射端口 `port`，公网 IP 固定。
    fn sample(server: [u8; 4], port: u16, at: Instant) -> MappingSample {
        MappingSample {
            server: addr(server, 3478),
            mapped: addr([203, 0, 113, 9], port),
            at,
        }
    }

    /// 一个采样：目的地与公网 IP 都指定。
    fn sample_with(server: [u8; 4], mapped_ip: [u8; 4], port: u16, at: Instant) -> MappingSample {
        MappingSample {
            server: addr(server, 3478),
            mapped: addr(mapped_ip, port),
            at,
        }
    }

    #[test]
    fn 线性分配能认出步长() {
        let now = Instant::now();
        let s = [
            sample([1, 1, 1, 1], 40000, now),
            sample([2, 2, 2, 2], 40002, now),
            sample([3, 3, 3, 3], 40004, now),
        ];
        assert_eq!(
            analyze(&s, now),
            Analysis {
                mapping: MappingBehavior::Dependent,
                pattern: PortPattern::Linear(2),
                samples: 3,
                distinct_ips: 3,
            }
        );
    }

    #[test]
    fn 步长不一致或太大都算乱跳() {
        let now = Instant::now();
        let uneven = [
            sample([1, 1, 1, 1], 40000, now),
            sample([2, 2, 2, 2], 40010, now),
            sample([3, 3, 3, 3], 40030, now),
        ];
        assert_eq!(analyze(&uneven, now).pattern, PortPattern::Irregular);
        let too_big = [
            sample([1, 1, 1, 1], 40000, now),
            sample([2, 2, 2, 2], 41500, now),
            sample([3, 3, 3, 3], 43000, now),
        ];
        assert_eq!(analyze(&too_big, now).pattern, PortPattern::Irregular);
    }

    #[test]
    fn 样本不足三个或公网_ip不同看不出模式() {
        let now = Instant::now();
        let two = [
            sample([1, 1, 1, 1], 40000, now),
            sample([2, 2, 2, 2], 40002, now),
        ];
        assert_eq!(analyze(&two, now).pattern, PortPattern::Unknown);
        let mixed_ip = [
            sample_with([1, 1, 1, 1], [203, 0, 113, 9], 40000, now),
            sample_with([2, 2, 2, 2], [203, 0, 113, 10], 40002, now),
            sample_with([3, 3, 3, 3], [203, 0, 113, 11], 40004, now),
        ];
        assert_eq!(analyze(&mixed_ip, now).pattern, PortPattern::Unknown);
    }

    #[test]
    fn 稳定映射的模式就是稳定() {
        let now = Instant::now();
        let s = [
            sample([1, 1, 1, 1], 5000, now),
            sample([2, 2, 2, 2], 5000, now),
            sample([3, 3, 3, 3], 5000, now),
        ];
        let analysis = analyze(&s, now);
        assert_eq!(analysis.mapping, MappingBehavior::Stable);
        assert_eq!(analysis.pattern, PortPattern::Stable);
    }

    #[test]
    fn 过期和重复目的地的样本不参与() {
        let now = Instant::now();
        let s = [
            sample([1, 1, 1, 1], 100, now - Duration::from_millis(10)),
            sample([1, 1, 1, 1], 200, now),
            sample([2, 2, 2, 2], 300, now),
            sample([3, 3, 3, 3], 400, now - Duration::from_secs(40)),
        ];
        let analysis = analyze(&s, now);
        assert_eq!(analysis.samples, 2, "过期的不算，重复目的地只留一条");
        let kept = dedup(&s, now);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].mapped.port(), 200, "同一目的地取最新");
        assert_eq!(kept[1].mapped.port(), 300);
    }

    #[test]
    fn 描述里带端口模式() {
        let dependent = Analysis {
            mapping: MappingBehavior::Dependent,
            pattern: PortPattern::Linear(2),
            samples: 3,
            distinct_ips: 3,
        };
        assert_eq!(describe(&dependent), "依赖映射（对称，端口步长 +2）");
        let irregular = Analysis {
            pattern: PortPattern::Irregular,
            ..dependent
        };
        assert_eq!(describe(&irregular), "依赖映射（对称，端口乱跳）");
        let unknown = Analysis {
            pattern: PortPattern::Unknown,
            ..dependent
        };
        assert_eq!(describe(&unknown), "依赖映射（对称）");
        let stable = Analysis {
            mapping: MappingBehavior::Stable,
            pattern: PortPattern::Stable,
            samples: 3,
            distinct_ips: 3,
        };
        assert_eq!(describe(&stable), "稳定映射（锥形）");
    }

    #[test]
    fn 与_stun_classify_结论一致() {
        let now = Instant::now();
        let sets: Vec<Vec<MappingSample>> = vec![
            vec![],
            vec![sample([1, 1, 1, 1], 5000, now)],
            vec![
                sample([1, 1, 1, 1], 5000, now),
                sample([2, 2, 2, 2], 5000, now),
            ],
            vec![
                sample([1, 1, 1, 1], 5000, now),
                sample([2, 2, 2, 2], 5001, now),
            ],
            vec![
                sample([1, 1, 1, 1], 5000, now),
                sample([2, 2, 2, 2], 5001, now),
                sample([3, 3, 3, 3], 5002, now),
            ],
            vec![
                sample([1, 1, 1, 1], 5000, now),
                sample([2, 2, 2, 2], 5001, now - Duration::from_secs(40)),
            ],
        ];
        for s in &sets {
            assert_eq!(
                analyze(s, now).mapping,
                stun::classify(s, now, stun::MAX_AGE),
                "结论要一致：{s:?}"
            );
        }
    }

    #[test]
    fn 观测按分配先后合成画像() {
        let now = Instant::now();
        let dest_a = addr([1, 1, 1, 1], 3478);
        let dest_b = addr([2, 2, 2, 2], 3478);
        let dest_c = addr([3, 3, 3, 3], 3478);
        let dest_d = addr([4, 4, 4, 4], 3478);
        let rendezvous = vec![
            Observed {
                sample: MappingSample {
                    server: dest_a,
                    mapped: addr([203, 0, 113, 9], 1000),
                    at: now,
                },
                seq: 1,
            },
            Observed {
                sample: MappingSample {
                    server: dest_d,
                    mapped: addr([203, 0, 113, 9], 1004),
                    at: now,
                },
                seq: 7,
            },
        ];
        let stun_obs = vec![
            Observed {
                sample: MappingSample {
                    server: dest_a,
                    mapped: addr([203, 0, 113, 9], 2000),
                    at: now,
                },
                seq: 2,
            },
            Observed {
                sample: MappingSample {
                    server: dest_b,
                    mapped: addr([203, 0, 113, 9], 1001),
                    at: now,
                },
                seq: 3,
            },
            Observed {
                sample: MappingSample {
                    server: dest_c,
                    mapped: addr([203, 0, 113, 9], 1002),
                    at: now,
                },
                seq: 4,
            },
        ];
        let profile = profile_samples(&rendezvous, &stun_obs);
        assert_eq!(profile.len(), 4);
        assert_eq!(profile[0].server, dest_a, "按分配先后排");
        assert_eq!(profile[1].server, dest_b);
        assert_eq!(profile[2].server, dest_c);
        assert_eq!(profile[3].server, dest_d);
        assert_eq!(profile[0].mapped.port(), 1000, "同一个目的地取会合那一份");
    }

    #[test]
    fn 预测往前推_不回头() {
        // 样本必须按「分配先后」喂进去：顺序反了推出来的步长方向也反了，
        // 预测会落在已经用过的端口上。
        let predicted = PortPredictor::predict([40000, 40002, 40004]);
        assert!(
            predicted.contains(&40006) && predicted.contains(&40008),
            "按步长 +2 往后推：{predicted:?}"
        );
        assert!(
            !predicted.contains(&39998) && !predicted.contains(&39996),
            "不该往回预测：{predicted:?}"
        );
    }

    #[test]
    fn 两个样本时试最新端口的邻位() {
        let predicted = PortPredictor::predict([40000, 40010]);
        assert!(
            predicted.contains(&40011) && predicted.contains(&40009),
            "没有可信步长就试邻位：{predicted:?}"
        );
        // 三个样本但相邻差不一致 → 同样退回邻位。
        let predicted = PortPredictor::predict([40000, 40010, 40030]);
        assert!(
            !predicted.contains(&40040),
            "步长不一致时不该按步长推：{predicted:?}"
        );
    }

    #[test]
    fn 步长可信时能给到上限_推满未来的分配() {
        // 线性分配的 NAT：观测 40000/40002/40004 → 往后推 32 个（40006…40066）
        let predicted = PortPredictor::predict([40000, 40002, 40004]);
        assert_eq!(
            predicted.len(),
            PortPredictor::MAX_PREDICTIONS,
            "步长可信时推满上限：{predicted:?}"
        );
        assert!(predicted.contains(&40006) && predicted.contains(&40066));
        assert!(
            predicted.iter().all(|p| *p > 40004),
            "只往后推：{predicted:?}"
        );
    }

    #[test]
    fn 步长太大不采信() {
        let predicted = PortPredictor::predict([40000, 41500, 43000]);
        assert!(
            !predicted.contains(&44500),
            "步长太大不该按步长推：{predicted:?}"
        );
    }

    #[test]
    fn 预测有上限_不含已观测端口() {
        let observed: Vec<u16> = (0..8u16).map(|i| 40000 + i * 100).collect();
        let predicted = PortPredictor::predict(observed.clone());
        assert!(
            predicted.len() <= PortPredictor::MAX_PREDICTIONS,
            "预测数量要有限：{} 个",
            predicted.len()
        );
        assert!(
            predicted.iter().all(|p| !observed.contains(p)),
            "不该预测到已经观测过的端口：{predicted:?}"
        );
    }

    #[test]
    fn 采样不重复_避开排除项_升序() {
        let exclude: HashSet<u16> = (2000..2100).chain(60000..60001).collect();
        let ports = sample_ports(1000, &exclude);
        assert_eq!(ports.len(), 1000);
        assert!(ports.windows(2).all(|w| w[0] < w[1]), "严格升序 = 没有重复");
        assert!(ports
            .iter()
            .all(|p| (PORT_LO..=PORT_HI).contains(p) && !exclude.contains(p)));
    }
}
