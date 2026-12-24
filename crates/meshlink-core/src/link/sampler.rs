//! STUN 采样：测出本机 NAT 的映射行为。
//!
//! 做法很简单：拿**同一个 socket** 分别向几个不同的 STUN 服务器问一次「你看我是谁」，
//! 比较回来的地址：
//!
//! * 端口都一样 → 稳定映射（锥形）：普通打洞就够；
//! * 端口不一样 → 依赖映射（对称）：要靠池式打洞。
//!
//! 采样是后台做的，不影响连接建立。问不到的服务器直接跳过——
//! 采样不全时只能走普通打洞（会合服务器给的公网地址作为目标）。
//!
//! 两件容易被忽略的事：
//!
//! * **地址是域名**：公共 STUN 服务器给的是域名（`stun.qq.com`），
//!   域名得由采样器自己解析（`tokio::net::lookup_host`），限时 3 秒；
//! * **启动时连发一轮**：样本挨得紧才看得出端口步长（顺序分配的 NAT 每建一条映射
//!   计数器就走一格），所以启动时对每个目的地各问一次，间隔 50 毫秒。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::board::{StunReply, Switchboard};
use super::nat;
use crate::stun::{self, MappingBehavior};

/// 两次采样之间的间隔。
///
/// 不宜太密：每个目的地都会在 NAT 上留下一条映射，运营商 CGNAT 的映射表是共享的。
const INTERVAL: Duration = Duration::from_secs(2);
/// 一次采样的超时：问完了还没回就当没问成。
const TIMEOUT: Duration = Duration::from_secs(2);
/// 启动时连发一轮的间隔。
const BURST_GAP: Duration = Duration::from_millis(50);
/// 域名解析的时限：解析不出来就跳过，不能拖住采样。
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(3);
/// 多久重解一次域名（STUN 服务器的地址会变）。
const RESOLVE_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// STUN 的默认端口。
const DEFAULT_PORT: u16 = 3478;

/// 一个 STUN 端点：字面地址或域名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// 字面地址（`1.2.3.4:3478`）。
    Addr(SocketAddr),
    /// 域名（`stun.qq.com`，或带端口的 `stun.l.google.com:19302`）。
    Host { host: String, port: u16 },
}

/// 解析一个 STUN 端点的写法。写错了返回 `None`。
pub fn parse_endpoint(spec: &str) -> Option<Endpoint> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }
    if let Ok(addr) = spec.parse::<SocketAddr>() {
        return Some(Endpoint::Addr(addr));
    }
    // 域名（可以带端口）
    let (host, port) = match spec.rsplit_once(':') {
        Some((host, port)) => {
            let port = port.parse::<u16>().ok()?;
            if port == 0 {
                return None;
            }
            (host, port)
        }
        None => (spec, DEFAULT_PORT),
    };
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return None;
    }
    Some(Endpoint::Host {
        host: host.to_string(),
        port,
    })
}

/// 采样器内部状态。
#[derive(Debug, Default)]
struct State {
    /// 采到的观测（带分配序号）。
    entries: Vec<nat::Observed>,
    /// 已经问过、还在等回应的请求。
    pending: HashMap<[u8; 12], Instant>,
    /// 采样循环转了多少圈。
    ///
    /// 诊断用：圈数在涨但样本一直是 0 → 采样任务活着，只是没问成
    /// （域名没解析出来 / 网络不通）。
    cycles: u64,
}

/// 采样结果的句柄。
#[derive(Clone, Debug)]
pub struct Sampler {
    state: Arc<Mutex<State>>,
}

impl Sampler {
    /// 目前采到的观测（**按分配先后**）。
    pub fn samples(&self) -> Vec<nat::Observed> {
        let state = self.state.lock().unwrap();
        let mut samples = state.entries.clone();
        samples.sort_by_key(|o| o.seq);
        samples
    }

    /// 按目前的样本判断本机 NAT 的映射行为。
    pub fn behavior(&self) -> MappingBehavior {
        stun::classify(
            &nat::samples_of(&self.samples()),
            Instant::now(),
            stun::MAX_AGE,
        )
    }

    /// 样本是否已经够下结论（至少两个不同目的地的有效样本）。
    pub fn ready(&self) -> bool {
        self.behavior() != MappingBehavior::Unknown
    }

    /// 采样循环转了多少圈（诊断用：圈数在涨但样本一直是 0 → 任务活着，只是没问成）。
    pub fn cycles(&self) -> u64 {
        self.state.lock().unwrap().cycles
    }
}

/// 启动采样任务。
///
/// * `board`：用来发探测包和收响应的交换板（走主通道）；
/// * `endpoints`：STUN 服务器列表，每项是 `host:port`（`host` 可以是域名）；
/// * `inbox`：交换板给出的 STUN 响应接收端。
pub fn spawn(
    board: Arc<Switchboard>,
    endpoints: Vec<String>,
    inbox: mpsc::Receiver<StunReply>,
) -> Sampler {
    spawn_inner(board, endpoints, inbox, RESOLVE_INTERVAL)
}

/// 采样任务本体（`resolve_interval` 单独抽出来，是为了能测「DNS 恢复后能接着采」）。
fn spawn_inner(
    board: Arc<Switchboard>,
    endpoints: Vec<String>,
    mut inbox: mpsc::Receiver<StunReply>,
    resolve_interval: Duration,
) -> Sampler {
    let state = Arc::new(Mutex::new(State::default()));
    let handle = Sampler {
        state: state.clone(),
    };
    if endpoints.is_empty() {
        return handle;
    }

    // 字面地址直接用；域名交给解析任务
    let mut addrs: Vec<SocketAddr> = Vec::new();
    let mut hosts: Vec<(String, String, u16)> = Vec::new();
    for spec in &endpoints {
        match parse_endpoint(spec) {
            Some(Endpoint::Addr(addr)) => addrs.push(addr),
            Some(Endpoint::Host { host, port }) => hosts.push((spec.clone(), host, port)),
            None => tracing::info!("STUN 服务器 {spec} 的写法不对，忽略"),
        }
    }

    tokio::spawn(async move {
        let mut txid = [0u8; 12];

        // 1) 字面地址：立刻连发一轮（不等域名）
        if !addrs.is_empty() {
            burst(&board, &state, &addrs, &mut inbox, &mut txid).await;
        }

        // 2) 域名：并发解析，解析出来补发一轮
        let mut resolved = resolve_all(&hosts).await;
        if !resolved.is_empty() {
            burst(&board, &state, &resolved, &mut inbox, &mut txid).await;
        }

        let mut targets: Vec<SocketAddr> = addrs.clone();
        targets.extend(resolved.iter().copied());

        // 3) 慢速轮询：每 INTERVAL 问下一个目的地
        let mut next = 0usize;
        let mut last_resolve = Instant::now();
        let mut next_send = Instant::now();
        loop {
            // **一个目的地都没有时不退出**：可能是启动那一刻 DNS 就没通
            // （开机自启时解析器比进程慢）。退出 = 整个进程生命周期都不再采样，
            // 画像就只剩会合服务器那两条样本（端口预测永远不够样本）。
            // 这里改成等下一轮重解析，解析出来了接着采。
            if targets.is_empty() {
                if last_resolve.elapsed() >= resolve_interval {
                    last_resolve = Instant::now();
                    resolved = resolve_all(&hosts).await;
                    targets = addrs.clone();
                    targets.extend(resolved.iter().copied());
                    if !resolved.is_empty() {
                        burst(&board, &state, &resolved, &mut inbox, &mut txid).await;
                    }
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
                bump_cycles(&state);
                continue;
            }
            let now = Instant::now();
            if now < next_send {
                tokio::time::sleep(next_send - now).await;
            }
            let target = targets[next % targets.len()];
            next += 1;
            send(&board, &state, target, &mut txid);
            next_send = Instant::now() + INTERVAL;

            // 等回应（最多 TIMEOUT）
            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline {
                let wait = deadline.saturating_duration_since(Instant::now());
                match tokio::time::timeout(wait, inbox.recv()).await {
                    Ok(Some(reply)) => record(&state, reply),
                    Ok(None) => return,
                    Err(_) => break,
                }
            }
            bump_cycles(&state);

            // 域名每 5 分钟重解一次（STUN 服务器的地址会变）
            if last_resolve.elapsed() >= resolve_interval {
                last_resolve = Instant::now();
                resolved = resolve_all(&hosts).await;
                if !resolved.is_empty() {
                    targets = addrs.clone();
                    targets.extend(resolved.iter().copied());
                    next = 0;
                }
            }
        }
    });
    handle
}

/// 解析一批域名（并发、限时）。解析不出来只记一条日志，不影响其它目的地。
async fn resolve_all(hosts: &[(String, String, u16)]) -> Vec<SocketAddr> {
    if hosts.is_empty() {
        return Vec::new();
    }
    let mut tasks = Vec::new();
    for (spec, host, port) in hosts {
        let spec = spec.clone();
        let host = host.clone();
        let port = *port;
        tasks.push(tokio::spawn(async move {
            resolve_one(&spec, &host, port).await
        }));
    }
    let mut out = Vec::new();
    for task in tasks {
        if let Ok(Some(addr)) = task.await {
            out.push(addr);
        }
    }
    out
}

/// 解析一个域名，取第一个 IPv4 地址。
async fn resolve_one(spec: &str, host: &str, port: u16) -> Option<SocketAddr> {
    match tokio::time::timeout(RESOLVE_TIMEOUT, tokio::net::lookup_host((host, port))).await {
        Ok(Ok(mut addrs)) => match addrs.find(|a| a.is_ipv4()) {
            Some(addr) => Some(addr),
            None => {
                tracing::info!("STUN 服务器 {spec} 解析不出 IPv4 地址");
                None
            }
        },
        Ok(Err(_)) => {
            tracing::info!("STUN 服务器 {spec} 解析不出地址");
            None
        }
        Err(_) => {
            tracing::info!("STUN 服务器 {spec} 解析超时");
            None
        }
    }
}

/// 连发一轮：对每个目的地各问一次，间隔 50 毫秒，然后收一波回应。
///
/// 挨得近才看得出端口步长（顺序分配的 NAT 每建一条映射计数器就走一格）。
async fn burst(
    board: &Arc<Switchboard>,
    state: &Arc<Mutex<State>>,
    targets: &[SocketAddr],
    inbox: &mut mpsc::Receiver<StunReply>,
    txid: &mut [u8; 12],
) {
    for target in targets {
        send(board, state, *target, txid);
        tokio::time::sleep(BURST_GAP).await;
    }
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        let wait = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(wait, inbox.recv()).await {
            Ok(Some(reply)) => record(state, reply),
            Ok(None) => return,
            Err(_) => break,
        }
    }
}

/// 采样循环的圈数 +1（诊断用）。
fn bump_cycles(state: &Arc<Mutex<State>>) {
    let mut guard = state.lock().unwrap();
    guard.cycles += 1;
}

/// 问一个目的地一次。
fn send(
    board: &Arc<Switchboard>,
    state: &Arc<Mutex<State>>,
    target: SocketAddr,
    txid: &mut [u8; 12],
) {
    rand::Rng::fill(&mut rand::thread_rng(), txid);
    let request = stun::make_request(txid);
    if !board.try_send_to(0, target, &request) {
        return;
    }
    let mut guard = state.lock().unwrap();
    guard.pending.insert(*txid, Instant::now());
    // 过期的请求清掉
    let now = Instant::now();
    guard
        .pending
        .retain(|_, at| now.duration_since(*at) <= TIMEOUT);
}

/// 收到一个回应：记进观测（同一目的地只更新映射与时间，分配序号不变）。
fn record(state: &Arc<Mutex<State>>, reply: StunReply) {
    let mut guard = state.lock().unwrap();
    if guard.pending.remove(&reply.txid).is_none() {
        return;
    }
    let now = Instant::now();
    match guard
        .entries
        .iter_mut()
        .find(|e| e.sample.server == reply.server)
    {
        Some(entry) => entry.note(reply.mapped, now),
        None => guard
            .entries
            .push(nat::Observed::new(reply.server, reply.mapped, now)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 没有样本时行为未知() {
        let sampler = Sampler {
            state: Arc::new(Mutex::new(State::default())),
        };
        assert_eq!(sampler.behavior(), MappingBehavior::Unknown);
        assert!(!sampler.ready());
    }

    #[test]
    fn 端点既可以是字面地址也可以是域名() {
        assert_eq!(
            parse_endpoint("1.2.3.4:3478"),
            Some(Endpoint::Addr("1.2.3.4:3478".parse().unwrap()))
        );
        assert_eq!(
            parse_endpoint("[::1]:3478"),
            Some(Endpoint::Addr("[::1]:3478".parse().unwrap()))
        );
        assert_eq!(
            parse_endpoint("stun.qq.com"),
            Some(Endpoint::Host {
                host: "stun.qq.com".into(),
                port: 3478
            })
        );
        assert_eq!(
            parse_endpoint("stun.l.google.com:19302"),
            Some(Endpoint::Host {
                host: "stun.l.google.com".into(),
                port: 19302
            })
        );
        for bad in ["", "a b", "a.com:0", "a.com:99999", "a.com:x"] {
            assert_eq!(parse_endpoint(bad), None, "{bad:?}");
        }
    }

    /// 假 STUN 服务器：收到 Binding 请求就回一个固定的映射地址。
    async fn fake_stun(mapped_port: u16) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("绑定假 STUN");
        let addr = sock.local_addr().expect("假 STUN 的地址");
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 1500];
            loop {
                let Ok((n, from)) = sock.recv_from(&mut buf).await else {
                    return;
                };
                if n < 20 {
                    continue;
                }
                let txid: [u8; 12] = buf[8..20].try_into().expect("事务 id");
                let mapped: SocketAddr = format!("203.0.113.9:{mapped_port}")
                    .parse()
                    .expect("映射地址");
                let reply = crate::stun::mapping_response(&txid, mapped);
                let _ = sock.send_to(&reply, from).await;
            }
        });
        (addr, task)
    }

    #[tokio::test]
    async fn 一个目的地都没有时采样任务不退出_等域名解析出来接着采() {
        // 启动那一刻 DNS 就没通（开机自启、飞行模式）→ 不能把采样任务掉了，
        // 否则整个进程生命周期都采不到样本。
        let (board, inbox) = Switchboard::bind("127.0.0.1:0".parse().unwrap()).expect("绑定主通道");
        let sampler = spawn_inner(
            board,
            vec!["does-not-exist.invalid.:3478".into()],
            inbox.stun,
            Duration::from_millis(50),
        );
        // 任务还活着：圈数在涨
        let deadline = Instant::now() + Duration::from_secs(3);
        while sampler.cycles() < 2 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            sampler.cycles() >= 2,
            "没有目的地时采样任务也要继续转（当前 {} 圈）",
            sampler.cycles()
        );
        assert!(sampler.samples().is_empty(), "解析不出来就一条样本都没有");
    }

    #[tokio::test]
    async fn 字面地址不用等域名_解析不出的只记一条日志() {
        // 两个假服务器回**同一个**映射（锥形 NAT）
        let (addr1, _task1) = fake_stun(50_000).await;
        let (addr2, _task2) = fake_stun(50_000).await;
        let (board, inbox) = Switchboard::bind("127.0.0.1:0".parse().unwrap()).expect("绑定主通道");
        let sampler = spawn(
            board,
            vec![
                "does-not-exist.invalid.:3478".into(),
                addr1.to_string(),
                addr2.to_string(),
            ],
            inbox.stun,
        );

        // 字面地址要立刻采到，不能等域名解析（解析不出来也不能拖住采样）
        let deadline = Instant::now() + Duration::from_secs(3);
        while sampler.samples().len() < 2 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let samples = sampler.samples();
        assert_eq!(samples.len(), 2, "两个字面地址都采到了：{samples:?}");
        assert!(samples.iter().all(|o| o.seq > 0), "分配序号要记上");
        assert!(
            samples
                .iter()
                .all(|o| o.sample.server == addr1 || o.sample.server == addr2),
            "解析不出的域名不该出现在样本里：{samples:?}"
        );
        assert_eq!(sampler.behavior(), MappingBehavior::Stable);
    }
}
