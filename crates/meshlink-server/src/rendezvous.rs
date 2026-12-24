//! 节点目录：房间 → 成员表；以及中继端口的**粘性**分配。
//!
//! 成员表（规格 §6.1）：
//!
//! * 注册 `/R5` 时加入（分配虚拟 IP），重新注册就刷新（别名、候选、标志、公网映射）。
//!   **先校验挑战应答**（见 [`register`]）：证明不对 → 不进成员表。
//! * **活跃窗口 30 秒**（[`ACTIVE_TTL`]）：最近 30 秒注册/活跃的成员算「活跃」。
//! * **清理窗口 5 分钟**（[`MEMBER_TTL`]）：不活跃的成员**还留在成员表里**
//!   （虚拟 IP 映射不变，重启回来还是同一个 IP），满 5 分钟才清出去。
//! * `/U5` 注销 → 立即移除。
//!
//! 每秒向每个**活跃**成员推**其它活跃**成员（一条 `/P` 一个成员）。
//!
//! **两个窗口是分开的**：
//!
//! * 30 秒（活跃窗口）决定「**推不推**」：不活跃的成员不再出现在 `/P` 推送里，
//!   客户端据此判断它离线了（设备列表里不再有它）。
//! * 5 分钟（清理窗口）决定「**还留不留**」：不活跃的成员在表里多留 5 分钟，
//!   期间它的虚拟 IP 映射不变（回来还是同一个 IP），只是没人推它。
//!
//! 活跃成员之间才分中继端口（端口是稀缺资源，8 个端口够 8 台设备满 mesh）。
//!
//! 中继端口组：房间里节点两两成链路，每条链路一个端口，
//! **同一个节点的不同链路端口互不相同**（交换板按中继别名地址路由，共用端口就分不清谁是谁）。
//! 分配按圆桌法（[`crate::coloring`]）给边着色，端口不够时退让，
//! 并且是**粘性**的：成员加入/离开不会改动已经分配好的端口
//! （节点之间那条链路已经用这个端口在发 `/L` 了，换端口等于断链重来）。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rand::RngCore;
use tokio::net::UdpSocket;
use tokio::sync::Mutex;

use crate::coloring::factorization_color;
use crate::proto::{self, PeerFlags};
use crate::vip::{shadow_key, Cidr, VipTable};

/// **活跃窗口**：多久没消息算不活跃（不再出现在 `/P` 推送里；成员还留在表里）。
///
/// 这个窗口决定「推不推」：客户端在 `/P` 里看不到某个成员，就当它离线了。
pub const ACTIVE_TTL: Duration = Duration::from_secs(30);
/// **清理窗口**：多久没消息从成员表里清掉（虚拟 IP 映射不变，回来还是同一个 IP）。
///
/// 这个窗口决定「还留不留」：比 [`ACTIVE_TTL`] 长，留着是为了让节点短暂掉线后
/// 回来还能拿回同一个虚拟 IP。
pub const MEMBER_TTL: Duration = Duration::from_secs(300);
/// 一个成员最多保留多少个公网映射。
pub const MAX_PUBLICS: usize = 8;

/// 判定「来的这个」是不是「原来那个成员」本人：**看来源地址的 IP**。
///
/// 同一个出口 IP 就算同一个人（正常重连时本地端口会变，公网 IP 一般不变）；
/// IP 不同 → 有人在冒用别人的节点 ID。
///
/// **注意**：这只是一道**兜底**防线 —— 会合 v4 里设备还要带**凭据**
/// （服务端按「设备 id + 凭据」校验），凭据对了就一定是那台设备，
/// 不该因为换了出口 IP（手机切 Wi-Fi/流量）就当成冒名者。
/// 拿不准的时候**偏向保护原成员**：宁可把新来的当新人处理，
/// 也不能把原成员的虚拟 IP 抢走（两台设备撞同一个 `100.66.x.y`，
/// 一台的包会被另一台当 spoof 丢掉，受害者的流量直接断）。
fn same_person(prev: &Member, from: SocketAddr) -> bool {
    prev.publics
        .iter()
        .any(|(_, mapped)| mapped.ip() == from.ip())
}

/// 一条要发出去的报文。
#[derive(Debug, Clone)]
pub struct Outgoing {
    /// 从哪个 socket 发（要原路回：回包必须从注册时那个端口出去，
    /// 否则过不了对方 NAT 的过滤）。
    pub socket: Arc<UdpSocket>,
    /// 发给谁（服务器看到的那个公网映射）。
    pub to: SocketAddr,
    /// 报文内容。
    pub data: Vec<u8>,
}

/// 成员表里一个成员的对外信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberInfo {
    pub id: String,
    pub alias: String,
    pub vip: Option<Ipv4Addr>,
    pub public: Option<SocketAddr>,
    pub candidates: Vec<SocketAddr>,
    pub flags: PeerFlags,
    /// 是不是活跃（活跃窗口 30 秒内注册/活跃过）。
    ///
    /// `false` = 不活跃：成员还在表里（等清理窗口），但不再出现在 `/P` 推送里。
    pub online: bool,
}

/// 房间里的一个成员。
#[derive(Debug, Clone)]
struct Member {
    /// 本端 id（`节点.随机数`）。
    id: String,
    /// 别名（明文；发出去时才 base64url 编码）。
    alias: String,
    /// 首次注册的序号：做边着色时用它定「圈里的位置」。
    seq: u64,
    /// 服务端分配的虚拟 IP。
    vip: Option<Ipv4Addr>,
    /// 本端在各个会合地址上的公网映射：`(会合地址, 公网映射)`。
    ///
    /// 对称 NAT 给不同目的地分配不同端口，多留几个映射，
    /// 对端就多几个可以探测的目标地址。
    publics: Vec<(SocketAddr, SocketAddr)>,
    candidates: Vec<SocketAddr>,
    flags: PeerFlags,
    last_seen: Instant,
    /// 从哪个监听端口进来的：回包必须从同一个端口发。
    socket: Arc<UdpSocket>,
    /// 这是不是**冒名者**？是的话记着它冒的是哪个 ID。
    ///
    /// 影子身份（`ID#记号`）在**中继端口**上要当成原 ID 看：
    /// 中继会话键是 `房间|小 ID|大 ID` 算出来的（core 的 `auth::relay_key`），
    /// 冒名者与受害者对同一个对端的会话键**相同** ——
    /// 两条链路共用一个中继端口就会串包。
    impersonated: Option<String>,
}

impl Member {
    /// 是不是活跃（活跃窗口 30 秒内注册/活跃过）。
    ///
    /// 活跃的成员出现在 `/P` 推送里，也参与中继端口分配。
    fn active(&self) -> bool {
        Instant::now().duration_since(self.last_seen) < ACTIVE_TTL
    }

    /// 主公网映射：**按会合地址固定选**（最小那个地址看到的映射）。
    ///
    /// **不能用「最近一次注册看到的」**：客户端轮流往各会合端口注册，
    /// 而对称 NAT 下每个端口的映射端口不同 → 「最近一次」每半秒变一次 →
    /// 对端的成员信息跟着每秒变（拨号目标乱抖、日志被刷爆）。
    /// 真机日志里的「对端 node.xxx 的信息有更新」刷几千条就是它。
    fn primary_public(&self) -> Option<SocketAddr> {
        self.publics
            .iter()
            .min_by_key(|(server, _)| (server.ip(), server.port()))
            .map(|(_, mapped)| *mapped)
    }

    /// 对外报告的地址：主公网映射 + 候选列表（其余映射也并进候选）。
    fn reported(&self) -> (Option<SocketAddr>, Vec<SocketAddr>) {
        let primary = self.primary_public();
        let mut candidates = self.candidates.clone();
        for (_, mapped) in self.publics.iter() {
            if Some(*mapped) != primary && !candidates.contains(mapped) {
                candidates.push(*mapped);
            }
        }
        (primary, candidates)
    }

    fn info(&self) -> MemberInfo {
        let (public, candidates) = self.reported();
        MemberInfo {
            id: self.id.clone(),
            alias: self.alias.clone(),
            vip: self.vip,
            public,
            candidates,
            flags: self.flags.clone(),
            online: self.active(),
        }
    }
}

/// 装箱的 future：trait 的异步方法用它，才能做成 `dyn` 对象。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 凭据校验的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Authorize {
    /// 通过：账号在，设备凭据也对。
    Ok,
    /// 房间里**没有**这个账号（房间号不是本服务器发的，或者账号被删了）。
    NoAccount,
    /// 账号在，但这个设备的**凭据不对**。
    BadCredential,
}

/// 会合侧要的账号能力。
///
/// 生产实现是 [`crate::server::SharedAccounts`]：它直接转调 `account.rs` 里的
/// `AccountStore::account_of_room` / `AccountStore::device_credential_of` /
/// `AccountStore::mark_seen` 三个方法（**签名照抄那边的**，不另写一套）。
///
/// 这里抽成 trait 只是为了**单元测试能塞一个假的账号源**：
/// 「证明不对就不注册」这条安全断言不该绑死在「怎么造一个账号」的实现细节上。
///
/// **v5 的变化**：服务端不再收到凭据本身（客户端只送证明），
/// 所以这里给的是「房间里有没有账号」与「这台设备的凭据」两样，
/// 剩下的验证（算证明、比对）在会合层做。
pub trait AccountSource: Send + Sync + 'static {
    /// 这个房间里有没有账号（没有 → 客户端的账号已失效，重新登录即可）。
    fn room_exists(&self, room_id: &str) -> BoxFuture<'_, bool>;

    /// 这台设备的凭据（`None` = 房间里没有这台设备）。
    fn device_credential(&self, room_id: &str, device_id: &str) -> BoxFuture<'_, Option<Vec<u8>>>;

    /// 注册成功后更新设备的 `last_seen`（在线状态用它）。
    fn touch_device(&self, room_id: &str, device_id: &str) -> BoxFuture<'_, ()>;
}

/// 注册被拒的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    /// 房间里没有对应的账号。
    NoAccount,
    /// 设备凭据不对。
    BadCredential,
}

/// 被拒的注册次数（按原因）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rejected {
    /// 房间里没有对应的账号。
    pub no_account: u64,
    /// 设备凭据不对。
    pub bad_credential: u64,
}

/// 会合侧的**注册入口**（协议 v5 的挑战应答）。
///
/// 流程：
///
/// 1. **房间在不在**：不在 → 回 `/RJ no-account`（客户端会提示「重新登录」）。
/// 2. **这台设备在不在账号里**：不在 → 回 `/RJ bad-credential`。
/// 3. **有没有有效的随机数**：没有 → 发一个挑战（`/C`），客户端拿它算证明再来。
/// 4. **验证明**：证明为空或对不上 → 发新挑战（换随机数，让截获的旧证明失效）。
/// 5. 通过 → 正常注册（别名、公网映射、候选、标志、活跃/清理窗口），
///    成功后调 [`AccountSource::touch_device`] 更新 `last_seen`。
///
/// **凭据本身不上网**：客户端只送证明（`HMAC(凭据, 随机数 | 房间 | id)`），
/// 服务端用**存着的**凭据算一遍同样的值来比对。
#[allow(clippy::too_many_arguments)]
pub async fn register(
    directory: &Arc<Mutex<Directory>>,
    accounts: &dyn AccountSource,
    challenges: &Arc<Mutex<Challenges>>,
    room: &str,
    id: &str,
    alias: &str,
    candidates: &[SocketAddr],
    flags: PeerFlags,
    proof: &[u8],
    from: SocketAddr,
    via: Arc<UdpSocket>,
    extra_ports: &[SocketAddr],
) -> anyhow::Result<Vec<Outgoing>> {
    // 1) 房间在不在 —— 这一步**不需要凭据**。
    if !accounts.room_exists(room).await {
        tracing::warn!("room={room} id={id} 注册被拒：房间里没有这个账号");
        directory
            .lock()
            .await
            .note_rejected(RejectReason::NoAccount);
        // **告诉客户端**：以前只记服务端自己的日志，客户端一点都不知道，
        // 于是无限静默重试 —— 用户只看到「这台设备一直离线」。
        // 房间密钥过期（账号被重建、换了服务器）时，重新登录就能好，
        // 客户端得知道才行。
        let _ = via.send_to(&proto::fmt_reject("no-account"), from).await;
        return Ok(Vec::new());
    }
    // 2) 这台设备在不在账号里（拿它的凭据）。
    let Some(credential) = accounts.device_credential(room, id).await else {
        tracing::warn!("room={room} id={id} 注册被拒：账号里没有这台设备");
        directory
            .lock()
            .await
            .note_rejected(RejectReason::BadCredential);
        let _ = via
            .send_to(&proto::fmt_reject("bad-credential"), from)
            .await;
        return Ok(Vec::new());
    };
    // 3) 拿当前的随机数（没有 / 过期了 → 发一个挑战）。
    let Some(nonce) = challenges.lock().await.nonce_of(room, id) else {
        let nonce = random_nonce();
        challenges.lock().await.issue(room, id, nonce.clone());
        let _ = via.send_to(&proto::fmt_challenge(&nonce), from).await;
        return Ok(Vec::new());
    };
    // 4) 验证明。
    //
    //    **证明为空** = 客户端还没用上挑战（第一次注册，或包丢了）：
    //    **把同一个挑战再发一遍**，不要换新的 ——
    //    换了的话，客户端手里那个随机数就废了，它算出来的证明永远对不上
    //    （死循环：服务端换 → 客户端用旧的 → 不对 → 服务端再换）。
    if proof.is_empty() {
        let _ = via.send_to(&proto::fmt_challenge(&nonce), from).await;
        return Ok(Vec::new());
    }
    //    **多个随机数都要试**：换发随机数时旧的仍在宽限期内有效
    //    （多端口注册的竞态，见 [`Challenges`] 的说明）。
    let valid = challenges.lock().await.valid_nonces(room, id);
    let ok = valid.iter().any(|candidate| {
        constant_time_eq(&proto::reg_proof(&credential, candidate, room, id), proof)
    });
    if !ok {
        tracing::warn!("room={room} id={id} 注册被拒：证明不对");
        directory
            .lock()
            .await
            .note_rejected(RejectReason::BadCredential);
        // **换一个新随机数**：截获的旧证明立刻失效（防重放）。
        //
        // **但旧的仍在宽限期内有效**（[`CHALLENGE_GRACE`]）——
        // 否则客户端同时向多个会合端口注册时，一个端口换发随机数
        // 会让另一个端口手里那份证明失效，两个端口互相作废 → 挑战风暴。
        let nonce = random_nonce();
        challenges.lock().await.issue(room, id, nonce.clone());
        let _ = via.send_to(&proto::fmt_challenge(&nonce), from).await;
        return Ok(Vec::new());
    }
    let out = {
        let mut guard = directory.lock().await;
        // `verified = true`：证明刚验过，这个 id 就是那台设备本身，
        // 不能再按出口 IP 判它「冒名」（手机换网会被误判）。
        guard.register(
            room,
            id,
            alias,
            candidates,
            flags,
            from,
            via,
            extra_ports,
            true,
        )?
    };
    // 在线状态靠 `last_seen`：注册成功就更新一次。
    accounts.touch_device(room, id).await;
    Ok(out)
}

/// 会合侧的**注销入口**（`/U5`）：证明不对就不注销。
///
/// 理由和注册一样：只有设备自己能把自己从房间里摘掉。
pub async fn unregister(
    directory: &Arc<Mutex<Directory>>,
    accounts: &dyn AccountSource,
    challenges: &Arc<Mutex<Challenges>>,
    room: &str,
    id: &str,
    proof: &[u8],
    from: SocketAddr,
) {
    // 注销也要挑战应答：光有节点 ID 的话，别人可以拿受害者的 ID
    // 发 `/U5` 把受害者踢出房间（节点 ID 是自声明的）。
    let Some(credential) = accounts.device_credential(room, id).await else {
        return;
    };
    // **多个随机数都要试**：换发随机数时旧的仍在宽限期内有效
    // （多端口注册的竞态，见 [`Challenges`] 的说明）。
    let candidates = challenges.lock().await.valid_nonces(room, id);
    if candidates.is_empty() {
        // 没有有效的随机数 = 服务端没发过挑战（或都过期了）→ 没法验。
        return;
    }
    let ok = candidates.iter().any(|candidate| {
        constant_time_eq(&proto::reg_proof(&credential, candidate, room, id), proof)
    });
    if proof.is_empty() || !ok {
        tracing::warn!("room={room} id={id} 注销被拒：证明不对");
        directory
            .lock()
            .await
            .note_rejected(RejectReason::BadCredential);
        return;
    }
    let mut guard = directory.lock().await;
    // 带上来源地址：节点 ID 是自声明的，别人可以拿受害者的 ID
    // 发 `/U5` 把受害者踢出房间（详见 `Directory::unregister`）。
    guard.unregister(room, id, from);
}

/// **挑战表**：`(房间, 设备)` → 当前有效的随机数**集合**。
///
/// **为什么服务端要记着**：客户端拿随机数算证明，服务端要**用同一个随机数**
/// 重算一遍才能验证（证明里不带随机数的话，截获的证明就能一直重放）。
/// 随机数有有效期（[`CHALLENGE_TTL`]）：过期后客户端要重新拿一个。
///
/// ## 为什么是「集合」而不是一个（2026-11-26 修的真 bug）
///
/// 客户端**同时向多个会合端口注册**（默认 `7000` 与 `7002`）——
/// 那是 NAT 画像的采样需要（不同端口看到的映射端口一样 → 锥形 NAT）。
/// 每一轮它把**同一份证明**发给所有端口。
///
/// 于是会出现这个时序：
///
/// ```text
/// t0  挑战过期 → 客户端向端口 A 发「没有证明的注册」
/// t1  端口 A：发新挑战 nonce_2
/// t2  客户端收到 nonce_2，算出证明 P2
/// t3  客户端向端口 A、B 同时发 P2
/// t4  端口 A：P2 对得上 → 注册成功
/// t5  端口 B：P2 也对得上 → 注册成功      ← 本来是好事
/// ```
///
/// 但只要**任何一个端口先换发了随机数**，另一个端口就会把**同一份证明**
/// 当成「用了旧随机数」而拒掉：
///
/// ```text
/// t5' 端口 A：刚过期 → 签发 nonce_3（旧的 nonce_2 作废）
/// t6' 端口 B：收到迟到的 P2 → nonce_2 已经作废 → **换发 nonce_4**
/// t7' 客户端收到 nonce_4 → 又算一份 P4 → 回到 t3' …
/// ```
///
/// ⇒ **挑战风暴**：两个端口互相把对方的随机数作废，客户端永远注册不成功。
/// 现象是「连上后大约 45 秒自动变成离线」：
/// 45 秒 = 挑战有效期 15 秒 × 3（服务端先作废一次、另一端口再作废一次，
/// 客户端重新握手要再等一轮）。
///
/// **解法**：**换发随机数时不要立刻作废旧的**——旧的在宽限期内仍然有效。
/// 宽限期（[`CHALLENGE_GRACE`]）要盖住「客户端把新证明送到所有端口」这一轮
/// （客户端每 500 ms 注册一次，几秒足够）。
/// 宽限期过了之后旧随机数自动作废，防重放的安全性质不变
/// （旧随机数本来也只有 15 秒的有效期）。
#[derive(Debug, Default)]
pub struct Challenges {
    items: HashMap<(String, String), Vec<Challenge>>,
}

/// 一次挑战。
#[derive(Debug, Clone)]
struct Challenge {
    /// 随机数。
    nonce: Vec<u8>,
    /// 过期时刻。
    expires: Instant,
}

/// **随机数的有效期**。
///
/// 客户端每 500 ms 注册一次，所以这个窗口只要够覆盖「几轮注册 + 一点丢包」就行。
/// 太长 → 截获的证明能重放更久；太短 → 网络抖动时客户端要反复重新挑战。
pub const CHALLENGE_TTL: Duration = Duration::from_secs(15);

/// **换发随机数时，旧随机数的宽限期**。
///
/// 要盖住「客户端把新证明送到所有会合端口」这一轮：客户端 500 ms 注册一次，
/// 端口之间的延迟在局域网里是毫秒级、跨网也不到 1 秒。
/// 给 10 秒是「几轮注册」的余量，足够宽松。
///
/// **安全性质不变**：宽限期过了旧随机数就作废，截获的证明能重放的时间
/// 最多是「有效期 + 宽限期」，而不是无限期。
pub const CHALLENGE_GRACE: Duration = Duration::from_secs(10);

impl Challenges {
    /// 这台设备当前的随机数（用来**发起**挑战）。
    ///
    /// 返回**最新**那个（客户端要算证明，得知道服务端现在认哪个）。
    pub fn nonce_of(&self, room: &str, id: &str) -> Option<Vec<u8>> {
        let list = self.items.get(&(room.to_string(), id.to_string()))?;
        list.iter()
            .filter(|challenge| challenge.expires > Instant::now())
            .max_by_key(|challenge| challenge.expires)
            .map(|challenge| challenge.nonce.clone())
    }

    /// 这台设备**当前还能用**的随机数（用来**验证**证明）。
    ///
    /// **为什么要多个**：见 [`Challenges`] 的说明——换发随机数时旧的在
    /// 宽限期内仍然有效，否则多端口注册会互相作废（挑战风暴）。
    pub fn valid_nonces(&self, room: &str, id: &str) -> Vec<Vec<u8>> {
        let Some(list) = self.items.get(&(room.to_string(), id.to_string())) else {
            return Vec::new();
        };
        let now = Instant::now();
        list.iter()
            .filter(|challenge| challenge.expires > now)
            .map(|challenge| challenge.nonce.clone())
            .collect()
    }

    /// 记一个新随机数。
    ///
    /// **旧的不会立刻作废**：它在宽限期内仍然有效（见 [`CHALLENGE_GRACE`]）。
    /// 这是修「挑战风暴」的关键 —— 多端口注册时，一个端口换发随机数
    /// 不能让另一个端口手里那份证明失效。
    pub fn issue(&mut self, room: &str, id: &str, nonce: Vec<u8>) {
        let entry = self
            .items
            .entry((room.to_string(), id.to_string()))
            .or_default();
        entry.push(Challenge {
            nonce,
            expires: Instant::now() + CHALLENGE_TTL + CHALLENGE_GRACE,
        });
        // 表里最多留 4 个（正常只有 1~2 个）：免得异常情况下无限长。
        let len = entry.len();
        if len > 4 {
            entry.drain(..len - 4);
        }
    }

    /// 清掉过期的（免得表无限长）。
    pub fn sweep(&mut self) {
        let now = Instant::now();
        self.items.retain(|_, list| {
            list.retain(|challenge| challenge.expires > now);
            !list.is_empty()
        });
    }
}

/// 随机数（32 字节）。
fn random_nonce() -> Vec<u8> {
    let mut buf = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    buf.to_vec()
}

/// 定长比较（避免时序侧信道）。
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// 节点目录：房间 → (id → 成员)。
pub struct Directory {
    /// 虚拟 IP 网段。
    cidr: Cidr,
    /// 中继端口组（对外端口）。空表示没有中继兜底。
    relay_ports: Vec<u16>,
    /// 虚拟 IP 表（键是**设备 id**，全局唯一）。
    vips: VipTable,
    rooms: HashMap<String, HashMap<String, Member>>,
    /// 成员序号计数器（做边着色时定「圈里的位置」）。
    next_seq: u64,
    /// `(房间, 小的 id, 大的 id)` → 中继端口。
    ///
    /// 用 `RefCell` 是因为 `relay_port()` 是只读接口，却可能顺手分配一个端口
    /// （查不到就现场分配，保证同一个问题永远得到同一个答案）。
    pair_ports: RefCell<HashMap<(String, String, String), u16>>,
    /// 冒名者：`(房间, 被冒用的 ID, 源 IP)` → 影子成员的区分记号。
    ///
    /// 记着是为了**同一个冒名者反复注册时认得出它**：客户端每 500 ms 注册一次，
    /// 不记的话每次都新开一个影子成员、每次都占一个虚拟 IP。
    impersonators: HashMap<(String, String, IpAddr), String>,
    /// 被拒的注册（按原因计数）。
    rejected: Rejected,
}

impl Directory {
    /// 建一个空目录。
    pub fn new(cidr: Cidr, relay_ports: Vec<u16>, vips: VipTable) -> anyhow::Result<Self> {
        Ok(Directory {
            cidr,
            relay_ports,
            vips,
            rooms: HashMap::new(),
            next_seq: 0,
            pair_ports: RefCell::new(HashMap::new()),
            impersonators: HashMap::new(),
            rejected: Rejected::default(),
        })
    }

    /// 被拒的注册次数（按原因）。
    pub fn rejected(&self) -> Rejected {
        self.rejected
    }

    /// 记一次被拒的注册。
    pub fn note_rejected(&mut self, reason: RejectReason) {
        match reason {
            RejectReason::NoAccount => self.rejected.no_account += 1,
            RejectReason::BadCredential => self.rejected.bad_credential += 1,
        }
    }

    /// 虚拟 IP 网段。
    pub fn cidr(&self) -> Cidr {
        self.cidr
    }

    /// 中继端口组。
    pub fn relay_ports(&self) -> &[u16] {
        &self.relay_ports
    }

    /// 注册（或重新注册）一个成员。
    ///
    /// 返回要发出去的报文：`/Y` 回执（本端的公网映射 + 虚拟 IP + 服务器的其它端口），
    /// 以及房间里其它成员的 `/P`（新节点马上就能看见别人，不用等下一秒的 tick）。
    ///
    /// ## 节点 ID 冒用
    ///
    /// 节点 ID 是**自声明**的：知道房间号的人可以拿别人的 ID 注册。
    /// 以前这里直接覆盖（`members.entry(id).or_insert_with(...)`），
    /// 后果是冒名者把受害者的别名/公网映射/候选全改了，
    /// **还直接拿到受害者的虚拟 IP**（虚拟 IP 表按 `ID` 存）——
    /// 同一张网里两台设备拿着同一个 `100.66.x.y`，
    /// 一台的包会被另一台当 spoof 丢掉，受害者的流量直接断。
    ///
    /// 现在：发现「同 ID 已存在，但来源地址变了」（见 [`same_person`]）时
    /// **不覆盖原成员**，而是：
    ///
    /// * 打一条告警日志（房间、ID、旧来源、新来源）；
    /// * 给冒名者另分配一个虚拟 IP（受害者那条映射原封不动）；
    /// * 冒名者以**影子身份**（`ID#记号`）入座 —— 自己的 ID 键、自己的虚拟 IP、
    ///   自己的中继端口，不和受害者共用任何东西。
    ///
    /// 注意：**凭据校验不在这里**（在 [`register`] 这个自由函数里）——
    /// 成员表只管「进来以后怎么记」。
    #[allow(clippy::too_many_arguments)]
    pub fn register(
        &mut self,
        room: &str,
        id: &str,
        alias: &str,
        candidates: &[SocketAddr],
        flags: PeerFlags,
        from: SocketAddr,
        via: Arc<UdpSocket>,
        extra_ports: &[SocketAddr],
        verified: bool,
    ) -> anyhow::Result<Vec<Outgoing>> {
        // 这个 ID 在房间里是不是已经有人了？
        let existing = self.rooms.get(room).and_then(|m| m.get(id)).cloned();

        // 冒名判定：同一个 ID，来源 IP 变了。
        //
        // **凭据验证过的设备不判**：会合 v4 里设备带的是**设备凭据**，
        // 服务端按「设备 id + 凭据」校验过 —— 能过校验的就是那台设备本身。
        // 再按出口 IP 判一次，会把「手机从 Wi-Fi 切到流量」当成冒名，
        // 给它另开一个影子身份（新的设备 id + 新的虚拟 IP）→
        // 设备列表里多出一台幽灵设备，原来那条也断了。
        let impersonated = !verified
            && existing
                .as_ref()
                .is_some_and(|prev| !same_person(prev, from));
        // 冒名者冒的是哪个 ID（中继端口分配时要用）。
        let impersonated_base: Option<&str> = if impersonated { Some(id) } else { None };

        // 成员键 + 虚拟 IP：
        // * 本人 → 还是那个键、那个地址（正常重连）；
        // * 冒名 → 影子键 + **另一个**地址（受害者的映射一个字不动）。
        let (key, vip) = if impersonated {
            let prev = existing.as_ref().expect("冒名时原成员一定在");
            let tag = self.shadow_tag(room, id, from.ip());
            let key = shadow_key(id, &tag);
            let vip = self.vips.assign_shadow(id, &tag);
            tracing::warn!(
                "room={room} id={id} 节点 ID 被冒用：原成员来自 {old}（别名 {old_alias}，虚拟 IP {old_vip}），\
                 新来的来自 {from}（别名 {alias}）；原成员保持不变，冒名者另分配虚拟 IP {new_vip}（影子身份 {key}）",
                old = prev
                    .primary_public()
                    .map(|a| a.to_string())
                    .unwrap_or_else(|| "-".into()),
                old_alias = prev.alias,
                old_vip = prev.vip.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
                new_vip = vip.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
            );
            (key, vip)
        } else {
            (id.to_string(), self.vips.assign(id))
        };

        let seq = self.next_seq;
        self.next_seq += 1;

        {
            let members = self.rooms.entry(room.to_string()).or_default();
            let is_new = !members.contains_key(&key);
            let member = members.entry(key.clone()).or_insert_with(|| Member {
                id: key.clone(),
                alias: alias.to_string(),
                seq,
                vip: None,
                publics: Vec::new(),
                candidates: Vec::new(),
                flags: PeerFlags::default(),
                last_seen: Instant::now(),
                socket: via.clone(),
                impersonated: impersonated_base.map(|s| s.to_string()),
            });
            member.alias = alias.to_string();
            member.vip = vip;
            // 同一个 id 可能从多个会合地址注册过来（用来探测 NAT 行为），
            // 把每个映射都留下来，对端可以逐个试。
            //
            // **按会合地址存**（而不是按到达顺序）：主公网地址要按会合地址
            // 固定选，不能跟着「最近一次注册」变（见 `primary_public`）。
            let server_addr = via.local_addr().unwrap_or(from);
            match member.publics.iter_mut().find(|(s, _)| *s == server_addr) {
                Some(entry) => entry.1 = from,
                None => member.publics.push((server_addr, from)),
            }
            member.publics.truncate(MAX_PUBLICS);
            member.candidates = candidates.to_vec();
            member.flags = flags.clone();
            member.last_seen = Instant::now();
            member.socket = via.clone();
            if is_new {
                tracing::info!(
                    "room={room} id={key} 别名={alias} 虚拟IP={} 公网={from} 候选={} 标志={:?}",
                    vip.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
                    candidates.len(),
                    flags
                );
            }
        }

        let mut out = Vec::new();
        // 回执：告诉本端你在服务器眼里的公网映射和虚拟 IP，
        // 顺便把本服务器的其它端口告诉它（客户端靠这个做 NAT 画像）。
        out.push(Outgoing {
            socket: via.clone(),
            to: from,
            data: proto::fmt_you(from, vip, extra_ports),
        });
        // 房间里其它**活跃**成员：新节点马上就能看见。
        //
        // 不活跃的成员（超过活跃窗口 30 秒没注册）这会儿**不推**：
        // 客户端在 `/P` 里看不到它，就当它离线了。
        for other in self.members(room) {
            if other.id == key || !other.online {
                continue;
            }
            let relay = self.relay_port_between(room, &key, &other.id);
            out.push(Outgoing {
                socket: via.clone(),
                to: from,
                data: proto::fmt_peer(
                    &other.id,
                    other.vip,
                    other.public,
                    &other.candidates,
                    &other.flags,
                    relay,
                    &other.alias,
                ),
            });
        }
        Ok(out)
    }

    /// 冒名者的影子记号。
    ///
    /// 同一个冒名者反复注册（客户端每 500 ms 注册一次）要认得出是同一个，
    /// 否则每次都新开一个影子成员、每次都占一个虚拟 IP。
    /// 影子成员没了（被清理窗口清掉了）就另起一个。
    fn shadow_tag(&mut self, room: &str, id: &str, ip: IpAddr) -> String {
        let map_key = (room.to_string(), id.to_string(), ip);
        if let Some(tag) = self.impersonators.get(&map_key) {
            let key = shadow_key(id, tag);
            if self.rooms.get(room).is_some_and(|m| m.contains_key(&key)) {
                return tag.clone();
            }
        }
        // 新开一个：键不能和房间里的成员撞（客户端可以自报任意 ID）。
        let mut n = 1u32;
        let tag = loop {
            let candidate = n.to_string();
            let key = shadow_key(id, &candidate);
            if !self.rooms.get(room).is_some_and(|m| m.contains_key(&key)) {
                break candidate;
            }
            n += 1;
        };
        self.impersonators.insert(map_key, tag.clone());
        tag
    }

    /// 注销一个成员（`/U4`）：立刻从成员表里移除。
    ///
    /// **来源 IP 对不上就不注销**：节点 ID 是自声明的，别人可以拿受害者的 ID
    /// 发 `/U4` 把受害者从房间里踢出去（踢出去之后房间里的人就不再推它，
    /// 受害者的链路直接断）。拿不准就偏向**保护原成员**：
    /// 不注销，等清理窗口（5 分钟）自己过期。
    pub fn unregister(&mut self, room: &str, id: &str, from: SocketAddr) {
        let Some(members) = self.rooms.get(room) else {
            return;
        };
        let Some(member) = members.get(id) else {
            return;
        };
        if !member
            .publics
            .iter()
            .any(|(_, mapped)| mapped.ip() == from.ip())
        {
            tracing::warn!(
                "room={room} id={id} 注销被拒：来源 {from} 与登记地址不符（冒名者想踢人？）"
            );
            return;
        }
        let empty = if let Some(members) = self.rooms.get_mut(room) {
            members.remove(id);
            members.is_empty()
        } else {
            false
        };
        if empty {
            self.rooms.remove(room);
        }
        // 这个成员参与的链路没了，端口也还回去。
        self.pair_ports
            .borrow_mut()
            .retain(|(r, a, b), _| !(r == room && (a == id || b == id)));
        // 影子身份作废：影子成员没了，记号也用不着了。
        self.impersonators
            .retain(|(r, i, _), _| !(r == room && i == id));
        tracing::info!("room={room} id={id} 注销");
    }

    /// 每秒跑一次：清理过期成员 → 给活跃成员两两分配中继端口 → 向每个活跃成员推其它**活跃**成员。
    pub fn tick(&mut self, _extra_ports: &[SocketAddr]) -> Vec<Outgoing> {
        self.gc();
        self.prune_ports();

        let mut out = Vec::new();
        for (room, members) in self.rooms.iter() {
            // 先把活跃成员两两配好中继端口（端口要粘住，不能每轮重排）。
            let active: Vec<&str> = members
                .values()
                .filter(|m| m.active())
                .map(|m| m.id.as_str())
                .collect();
            for i in 0..active.len() {
                for j in i + 1..active.len() {
                    self.assign_port(room, active[i], active[j]);
                }
            }
            // 再向每个活跃成员推其它**活跃**成员。
            //
            // 只推活跃的（活跃窗口 30 秒）：不活跃的成员保留在成员表里（清理窗口 5 分钟，
            // 虚拟 IP 映射不变），但**不再出现在推送里**——客户端据此判断它离线了。
            for me in members.values().filter(|m| m.active()) {
                let to = match me.primary_public() {
                    Some(addr) => addr,
                    None => continue,
                };
                for other in members.values().filter(|m| m.active()) {
                    if other.id == me.id {
                        continue;
                    }
                    let (public, candidates) = other.reported();
                    // 两端都活跃 → 一定有中继兜底（端口不够时才是 None）。
                    let relay = self.assign_port(room, &me.id, &other.id);
                    out.push(Outgoing {
                        socket: me.socket.clone(),
                        to,
                        data: proto::fmt_peer(
                            &other.id,
                            other.vip,
                            public,
                            &candidates,
                            &other.flags,
                            relay,
                            &other.alias,
                        ),
                    });
                }
            }
        }
        out
    }

    /// 清理过期成员（**清理窗口 5 分钟**没消息），返回清掉的数量。
    ///
    /// 这是两个窗口里的第二个：超过活跃窗口（30 秒）的成员已经不推了，
    /// 但还留在表里；超过清理窗口（5 分钟）才真的清出去。
    pub fn gc(&mut self) -> usize {
        let now = Instant::now();
        let mut removed = 0usize;
        self.rooms.retain(|_, members| {
            let before = members.len();
            members.retain(|_, m| now.duration_since(m.last_seen) < MEMBER_TTL);
            removed += before - members.len();
            !members.is_empty()
        });
        // 影子成员被清掉了 → 记号也作废（否则下次会指向一个不存在的成员）。
        let rooms = &self.rooms;
        self.impersonators.retain(|(room, id, _), tag| {
            let key = shadow_key(id, tag);
            rooms.get(room).is_some_and(|m| m.contains_key(&key))
        });
        if removed > 0 {
            tracing::info!("清理过期成员：{removed} 个");
        }
        removed
    }

    /// 房间里还有几条边占着中继端口（**仅测试用**：看端口有没有被回收）。
    ///
    /// 中继端口是**粘性**的：分给一条边之后成员进出都不改它；
    /// 只有当这条边的两端不再都活跃时，服务器下一次 [`Directory::tick`]
    /// 才会把它收回来（见 `prune_ports`）。测试要造出「端口被收回再分给别的边」
    /// 的现场，就得等这个数变成 0。
    pub fn pair_port_count(&self, room: &str) -> usize {
        self.pair_ports
            .borrow()
            .keys()
            .filter(|(r, _, _)| r == room)
            .count()
    }

    /// 房间里某个成员的信息。
    pub fn members(&self, room: &str) -> Vec<MemberInfo> {
        let Some(members) = self.rooms.get(room) else {
            return Vec::new();
        };
        let mut out: Vec<MemberInfo> = members.values().map(|m| m.info()).collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// 房间里的成员数量。
    pub fn member_count(&self, room: &str) -> usize {
        self.rooms.get(room).map(|m| m.len()).unwrap_or(0)
    }

    /// 两个成员之间的中继端口。
    ///
    /// 已经分配过就原样返回（**粘性**：成员进出都不会改动别的链路已分到的端口）；
    /// 没分配过就现场分配一个（同一个问题永远得到同一个答案）。
    pub fn relay_port(&self, room: &str, a: &str, b: &str) -> Option<u16> {
        if !self.rooms.get(room)?.contains_key(a) || !self.rooms.get(room)?.contains_key(b) {
            return None;
        }
        self.assign_port(room, a, b)
    }

    /// 把所有成员的最后活跃时间往前挪（**仅测试用**：模拟时间流逝）。
    pub fn age_all_by(&mut self, by: Duration) {
        for members in self.rooms.values_mut() {
            for m in members.values_mut() {
                m.last_seen -= by;
            }
        }
    }

    /// 把某个成员的最后活跃时间往前挪（**仅测试用**）。
    pub fn age_member_by(&mut self, room: &str, id: &str, by: Duration) {
        if let Some(members) = self.rooms.get_mut(room) {
            if let Some(m) = members.get_mut(id) {
                m.last_seen -= by;
            }
        }
    }

    /// 查这条边分到的中继端口（**只读，不分配**）。
    ///
    /// 中继用它来验「这条边真的是我的吗」——端口是按边分配的，
    /// 不归本端口的键不认（见 [`crate::relay::EdgeCheck`]）。
    pub fn relay_port_for_edge(&self, room: &str, x: &str, y: &str) -> Option<u16> {
        let (x, y) = if x <= y { (x, y) } else { (y, x) };
        self.pair_ports
            .borrow()
            .get(&(room.to_string(), x.to_string(), y.to_string()))
            .copied()
    }

    /// 分配（或查回）两个成员之间的中继端口。
    fn assign_port(&self, room: &str, a: &str, b: &str) -> Option<u16> {
        if self.relay_ports.is_empty() {
            return None;
        }
        let (x, y) = if a <= b { (a, b) } else { (b, a) };
        if x == y {
            // 自己跟自己没有链路
            return None;
        }
        let key = (room.to_string(), x.to_string(), y.to_string());
        if let Some(p) = self.pair_ports.borrow().get(&key) {
            return Some(*p);
        }
        let members = self.rooms.get(room)?;
        let n = members.len();
        let (ri, rj) = (self.rank_of(room, x)?, self.rank_of(room, y)?);
        let (i, j) = if ri < rj { (ri, rj) } else { (rj, ri) };
        let color = factorization_color(i, j, n);

        // 先试圆桌法给的颜色，再按端口组顺序退让。
        let mut order = Vec::with_capacity(self.relay_ports.len() + 1);
        order.push(self.relay_ports[color % self.relay_ports.len()]);
        order.extend(self.relay_ports.iter().copied());

        // 同一个节点的其它链路已经占用的端口不能用：
        // 两条链路共用一个中继端口，交换板就分不清谁是谁了。
        //
        // **影子身份按原 ID 算**：中继会话键是 `房间|小 ID|大 ID`（core 的
        // `auth::relay_key`），冒名者与受害者对同一个对端的会话键**相同** ——
        // 两条链路共用一个中继端口就会互相串包。
        let bx = self.base_id_of(room, x);
        let by = self.base_id_of(room, y);
        let taken: HashSet<u16> = self
            .pair_ports
            .borrow()
            .iter()
            .filter(|(k, _)| {
                if k.0 != room {
                    return false;
                }
                let ka = self.base_id_of(room, &k.1);
                let kb = self.base_id_of(room, &k.2);
                ka == bx || kb == bx || ka == by || kb == by
            })
            .map(|(_, p)| *p)
            .collect();
        let pick = order.into_iter().find(|p| !taken.contains(p))?;
        self.pair_ports.borrow_mut().insert(key, pick);
        Some(pick)
    }

    /// 这个成员**本来的 ID**是什么。
    ///
    /// 影子身份（冒名者）算它冒的那个 ID —— 中继会话键按 ID 算，
    /// 冒名者与受害者不能共用一个中继端口。
    fn base_id_of(&self, room: &str, key: &str) -> String {
        self.rooms
            .get(room)
            .and_then(|members| members.get(key))
            .and_then(|m| m.impersonated.clone())
            .unwrap_or_else(|| key.to_string())
    }

    /// 成员在房间里的「圈里位置」（按加入顺序排）。
    fn rank_of(&self, room: &str, id: &str) -> Option<usize> {
        let members = self.rooms.get(room)?;
        let mut ids: Vec<(&String, u64)> = members.iter().map(|(k, m)| (k, m.seq)).collect();
        ids.sort_by_key(|(_, seq)| *seq);
        ids.iter().position(|(k, _)| k.as_str() == id)
    }

    /// 两个成员之间的中继端口（两端都要活跃才有中继兜底）。
    fn relay_port_between(&self, room: &str, a: &str, b: &str) -> Option<u16> {
        if !self.is_active(room, a) || !self.is_active(room, b) {
            return None;
        }
        self.assign_port(room, a, b)
    }

    /// 成员是不是活跃（活跃窗口 30 秒内注册/活跃过）。
    fn is_active(&self, room: &str, id: &str) -> bool {
        self.rooms
            .get(room)
            .and_then(|members| members.get(id))
            .map(|m| m.active())
            .unwrap_or(false)
    }

    /// 把已经没有活跃成员的链路占用的端口收回来。
    fn prune_ports(&self) {
        let mut ports = self.pair_ports.borrow_mut();
        ports.retain(|(room, a, b), _| self.pair_alive(room, a, b));
    }

    fn pair_alive(&self, room: &str, a: &str, b: &str) -> bool {
        match self.rooms.get(room) {
            Some(members) => {
                members.get(a).map(|m| m.active()).unwrap_or(false)
                    && members.get(b).map(|m| m.active()).unwrap_or(false)
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CIDR: Cidr = (Ipv4Addr::new(100, 66, 0, 0), 16);

    fn dir() -> Directory {
        let vips = VipTable::load(None, CIDR).unwrap();
        Directory::new(CIDR, vec![7001, 7011, 7012, 7013], vips).unwrap()
    }

    async fn socket() -> Arc<UdpSocket> {
        Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap())
    }

    async fn reg(d: &mut Directory, sock: &Arc<UdpSocket>, room: &str, id: &str, alias: &str) {
        d.register(
            room,
            id,
            alias,
            &[],
            PeerFlags::default(),
            sock.local_addr().unwrap(),
            sock.clone(),
            &[],
            false,
        )
        .unwrap();
    }

    #[tokio::test]
    async fn 注册后互相能收到对方() {
        let mut d = dir();
        let a = socket().await;
        let b = socket().await;
        reg(&mut d, &a, "room", "a", "别名甲").await;
        reg(&mut d, &b, "room", "b", "别名乙").await;

        let out = d.tick(&[]);
        let to_a: Vec<_> = out
            .iter()
            .filter(|o| o.to == a.local_addr().unwrap())
            .collect();
        let to_b: Vec<_> = out
            .iter()
            .filter(|o| o.to == b.local_addr().unwrap())
            .collect();
        assert_eq!(to_a.len(), 1, "a 应收到 b 的一条 /P");
        assert_eq!(to_b.len(), 1, "b 应收到 a 的一条 /P");

        let peer = proto::parse_peer(&to_a[0].data).unwrap();
        assert_eq!(peer.id, "b");
        assert_eq!(peer.alias, "别名乙");
        assert_eq!(peer.vip, Some("100.66.0.2".parse().unwrap()));
        assert!(peer.relay_port.is_some(), "在线成员之间要有中继端口");
    }

    #[tokio::test]
    async fn 注册时能立刻拿到房间里其它成员() {
        let mut d = dir();
        let a = socket().await;
        let b = socket().await;
        reg(&mut d, &a, "room", "a", "甲").await;
        let outs = d
            .register(
                "room",
                "b",
                "乙",
                &[],
                PeerFlags::default(),
                b.local_addr().unwrap(),
                b.clone(),
                &[],
                false,
            )
            .unwrap();
        let peers: Vec<_> = outs
            .iter()
            .filter_map(|o| proto::parse_peer(&o.data))
            .collect();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].id, "a");
        assert_eq!(peers[0].alias, "甲");
        // 回执里有自己的虚拟 IP
        let you = outs
            .iter()
            .find_map(|o| proto::parse_you(&o.data))
            .expect("要有 /Y 回执");
        assert_eq!(you.vip, Some("100.66.0.2".parse().unwrap()));
    }

    #[tokio::test]
    async fn 同一个节点的不同链路中继端口互不相同() {
        let mut d = dir();
        let socks: Vec<_> = vec![
            socket().await,
            socket().await,
            socket().await,
            socket().await,
        ];
        for (i, s) in socks.iter().enumerate() {
            reg(&mut d, s, "room", &format!("n{i}"), &format!("别名{i}")).await;
        }
        d.tick(&[]);

        for i in 0..socks.len() {
            let mut ports = HashSet::new();
            for j in 0..socks.len() {
                if i == j {
                    continue;
                }
                let p = d
                    .relay_port("room", &format!("n{i}"), &format!("n{j}"))
                    .unwrap();
                assert!(ports.insert(p), "节点 n{i} 的两条链路用了同一个端口 {p}");
            }
        }
    }

    #[tokio::test]
    async fn 端口分配是粘性的_新成员加入不改旧端口() {
        let mut d = dir();
        let a = socket().await;
        let b = socket().await;
        let c = socket().await;
        reg(&mut d, &a, "room", "a", "甲").await;
        reg(&mut d, &b, "room", "b", "乙").await;
        d.tick(&[]);
        let ab = d.relay_port("room", "a", "b").unwrap();

        reg(&mut d, &c, "room", "c", "丙").await;
        d.tick(&[]);
        assert_eq!(d.relay_port("room", "a", "b"), Some(ab), "a-b 的端口不能变");

        let ac = d.relay_port("room", "a", "c").unwrap();
        let bc = d.relay_port("room", "b", "c").unwrap();
        assert_ne!(ac, ab);
        assert_ne!(bc, ab);
        assert_ne!(bc, ac);
    }

    #[tokio::test]
    async fn 成员离开后其它链路的端口不变() {
        let mut d = dir();
        let a = socket().await;
        let b = socket().await;
        let c = socket().await;
        reg(&mut d, &a, "room", "a", "甲").await;
        reg(&mut d, &b, "room", "b", "乙").await;
        reg(&mut d, &c, "room", "c", "丙").await;
        d.tick(&[]);
        let ab = d.relay_port("room", "a", "b").unwrap();
        let ac = d.relay_port("room", "a", "c").unwrap();

        d.unregister("room", "b", b.local_addr().unwrap());
        d.tick(&[]);
        assert_eq!(d.relay_port("room", "a", "c"), Some(ac), "a-c 的端口不能变");
        assert_eq!(d.relay_port("room", "a", "b"), None, "b 已经不在房间里了");
        assert!(ab != ac);
    }

    #[tokio::test]
    async fn 清理会移除过期成员() {
        let mut d = dir();
        let a = socket().await;
        reg(&mut d, &a, "room", "a", "甲").await;
        d.age_all_by(Duration::from_secs(301));
        assert_eq!(d.gc(), 1);
        assert!(d.members("room").is_empty());
    }

    #[tokio::test]
    async fn 注销会立刻移除成员() {
        let mut d = dir();
        let a = socket().await;
        reg(&mut d, &a, "room", "a", "甲").await;
        assert_eq!(d.member_count("room"), 1);
        d.unregister("room", "a", a.local_addr().unwrap());
        assert_eq!(d.member_count("room"), 0);
        assert!(d.members("room").is_empty());
    }

    #[tokio::test]
    async fn 不活跃成员不再出现在推送里() {
        let mut d = dir();
        let a = socket().await;
        let b = socket().await;
        reg(&mut d, &a, "room", "a", "甲").await;
        reg(&mut d, &b, "room", "b", "乙").await;
        // b 超过活跃窗口（30 秒）没注册：a 还活跃
        d.age_member_by("room", "b", Duration::from_secs(31));
        let out = d.tick(&[]);
        let to_a: Vec<_> = out
            .iter()
            .filter(|o| o.to == a.local_addr().unwrap())
            .collect();
        assert!(
            to_a.is_empty(),
            "只推活跃成员：b 不活跃了，不该再出现在 a 的推送里"
        );
        // b 自己也不收推送
        let to_b: Vec<_> = out
            .iter()
            .filter(|o| o.to == b.local_addr().unwrap())
            .collect();
        assert!(to_b.is_empty(), "b 不活跃了，不该再收推送");
    }

    #[tokio::test]
    async fn 不活跃成员自己不再收到推送() {
        let mut d = dir();
        let a = socket().await;
        let b = socket().await;
        reg(&mut d, &a, "room", "a", "甲").await;
        reg(&mut d, &b, "room", "b", "乙").await;
        d.age_member_by("room", "a", Duration::from_secs(31));
        let out = d.tick(&[]);
        let to_a: Vec<_> = out
            .iter()
            .filter(|o| o.to == a.local_addr().unwrap())
            .collect();
        assert!(to_a.is_empty(), "a 自己不活跃了，不该再收推送");
    }

    #[tokio::test]
    async fn 不活跃成员还留在表里但不算在线() {
        let mut d = dir();
        let a = socket().await;
        reg(&mut d, &a, "room", "a", "甲").await;
        d.age_all_by(Duration::from_secs(31));
        let members = d.members("room");
        assert_eq!(members.len(), 1, "活跃窗口过了也还留在成员表里");
        assert!(!members[0].online, "但不再算活跃");
    }

    #[tokio::test]
    async fn 不活跃成员到清理窗口才被清出去() {
        let mut d = dir();
        let a = socket().await;
        reg(&mut d, &a, "room", "a", "甲").await;
        // 过了活跃窗口（30 秒）但没过清理窗口（5 分钟）：还在表里
        d.age_all_by(Duration::from_secs(31));
        d.tick(&[]);
        assert_eq!(d.member_count("room"), 1, "清理窗口没过，成员还在");
        // 过了清理窗口：清出去
        d.age_all_by(Duration::from_secs(271));
        assert_eq!(d.gc(), 1);
        assert_eq!(d.member_count("room"), 0);
    }

    #[tokio::test]
    async fn 不活跃成员回来还是同一个虚拟ip() {
        let mut d = dir();
        let a = socket().await;
        reg(&mut d, &a, "room", "a", "甲").await;
        let vip = d.members("room")[0].vip;
        assert_eq!(vip, Some("100.66.0.1".parse().unwrap()));

        // 掉线（超过活跃窗口）后重新注册
        d.age_member_by("room", "a", Duration::from_secs(31));
        let outs = d
            .register(
                "room",
                "a",
                "甲",
                &[],
                PeerFlags::default(),
                a.local_addr().unwrap(),
                a.clone(),
                &[],
                false,
            )
            .unwrap();
        let you = outs
            .iter()
            .find_map(|o| proto::parse_you(&o.data))
            .expect("要有 /Y 回执");
        assert_eq!(you.vip, vip, "虚拟 IP 映射不变");
        assert!(d.members("room")[0].online, "重新注册后又活跃了");
    }

    #[tokio::test]
    async fn 注册时只拿到活跃成员() {
        let mut d = dir();
        let a = socket().await;
        let b = socket().await;
        reg(&mut d, &a, "room", "a", "甲").await;
        // a 掉线了（超过活跃窗口）
        d.age_member_by("room", "a", Duration::from_secs(31));
        let outs = d
            .register(
                "room",
                "b",
                "乙",
                &[],
                PeerFlags::default(),
                b.local_addr().unwrap(),
                b.clone(),
                &[],
                false,
            )
            .unwrap();
        let peers: Vec<_> = outs
            .iter()
            .filter_map(|o| proto::parse_peer(&o.data))
            .collect();
        assert!(
            peers.is_empty(),
            "不活跃的成员不下发：新节点看不到 a（客户端据此判断 a 离线了）"
        );
    }

    #[tokio::test]
    async fn 端口不够时没有中继兜底() {
        // 只有 1 个端口，3 个节点：至少一个节点的两条链路要共用端口 → 分不出来
        let vips = VipTable::load(None, CIDR).unwrap();
        let mut d = Directory::new(CIDR, vec![7001], vips).unwrap();
        let a = socket().await;
        let b = socket().await;
        let c = socket().await;
        reg(&mut d, &a, "room", "a", "甲").await;
        reg(&mut d, &b, "room", "b", "乙").await;
        reg(&mut d, &c, "room", "c", "丙").await;
        d.tick(&[]);
        // a 的两条链路：端口只有一个，另一条分不到
        let ab = d.relay_port("room", "a", "b");
        let ac = d.relay_port("room", "a", "c");
        assert!(ab.is_some());
        assert!(ac.is_none(), "端口不够时这条链路没有中继兜底");
    }

    #[tokio::test]
    async fn 没有中继端口组时也没有兜底() {
        let vips = VipTable::load(None, CIDR).unwrap();
        let mut d = Directory::new(CIDR, vec![], vips).unwrap();
        let a = socket().await;
        let b = socket().await;
        reg(&mut d, &a, "room", "a", "甲").await;
        reg(&mut d, &b, "room", "b", "乙").await;
        d.tick(&[]);
        assert_eq!(d.relay_port("room", "a", "b"), None);
    }

    // ── 节点 ID 冒用 ───────────────────────────────────────────────────

    /// 用指定的来源地址注册（冒名测试要用假的来源地址）。
    async fn reg_from(
        d: &mut Directory,
        sock: &Arc<UdpSocket>,
        room: &str,
        id: &str,
        alias: &str,
        from: SocketAddr,
    ) -> Option<Ipv4Addr> {
        let outs = d
            .register(
                room,
                id,
                alias,
                &[],
                PeerFlags::default(),
                from,
                sock.clone(),
                &[],
                false,
            )
            .unwrap();
        outs.iter()
            .find_map(|o| proto::parse_you(&o.data))
            .and_then(|you| you.vip)
    }

    #[tokio::test]
    async fn 对称_nat_成员的公网地址是稳定的() {
        // 客户端轮流往各会合端口注册，对称 NAT 下每个端口的映射端口不同。
        // 服务端若把「最近一次注册看到的」当主地址，对端的成员信息就**每秒都在变**
        // （拨号目标跟着抖、日志被刷爆），真机日志里就是这个：
        // 「对端 node.xxx 的信息有更新（公网 Some(...:12832)）」刷了几千条。
        let mut d = dir();
        let server_a = socket().await;
        let server_b = socket().await;
        let via_a = "10.0.0.1:5000".parse().unwrap();
        let via_b = "10.0.0.1:6000".parse().unwrap();

        reg_from(&mut d, &server_a, "room", "node.a", "甲", via_a).await;
        reg_from(&mut d, &server_b, "room", "node.a", "甲", via_b).await;
        let first = d.members("room")[0].public;

        // 再注册一次（顺序反过来）→ 主地址不能变。
        reg_from(&mut d, &server_b, "room", "node.a", "甲", via_b).await;
        reg_from(&mut d, &server_a, "room", "node.a", "甲", via_a).await;
        let second = d.members("room")[0].public;

        assert_eq!(
            first, second,
            "主公网地址要稳定：成员信息每秒变一次会把拨号目标也带得乱抖"
        );
    }

    #[tokio::test]
    async fn 同一个id从别的来源注册_原成员的虚拟ip不被抢走() {
        let mut d = dir();
        let a = socket().await;
        let b = socket().await;
        let victim: SocketAddr = "10.0.0.1:5000".parse().unwrap();
        let impostor: SocketAddr = "10.0.0.2:6000".parse().unwrap();

        let victim_vip = reg_from(&mut d, &a, "room", "node.a", "受害者", victim).await;
        assert_eq!(victim_vip, Some("100.66.0.1".parse().unwrap()));

        // 同一个 ID、不同的来源 IP → 有人在冒名
        let impostor_vip = reg_from(&mut d, &b, "room", "node.a", "冒充的", impostor).await;
        assert!(
            impostor_vip.is_some(),
            "冒名者也得有个虚拟 IP（否则它会跟受害者撞）"
        );
        assert_ne!(impostor_vip, victim_vip, "冒名者不能拿到受害者的虚拟 IP");

        // 原成员的记录一个字都没动
        let members = d.members("room");
        let kept = members
            .iter()
            .find(|m| m.id == "node.a")
            .expect("原成员还在房间里");
        assert_eq!(kept.alias, "受害者", "原成员的别名不能被改");
        assert_eq!(kept.vip, victim_vip, "原成员的虚拟 IP 不能变");
        assert_eq!(kept.public, Some(victim), "原成员的公网映射不能被改");
        assert!(kept.online, "原成员还活跃（冒名不影响它）");

        // 冒名者以影子身份入座：自己的 ID 键、自己的虚拟 IP、自己的公网映射
        let shadow = members
            .iter()
            .find(|m| m.id != "node.a")
            .expect("冒名者也在房间里");
        assert_eq!(shadow.vip, impostor_vip);
        assert_eq!(shadow.public, Some(impostor));
        assert_eq!(shadow.alias, "冒充的");
        assert_eq!(members.len(), 2, "房间里是两个人（原成员 + 冒名者）");
    }

    #[tokio::test]
    async fn 同一个ip换个端口_算同一个人_不另开影子() {
        let mut d = dir();
        let a = socket().await;
        let b = socket().await;
        let first: SocketAddr = "10.0.0.1:5000".parse().unwrap();
        let again: SocketAddr = "10.0.0.1:6001".parse().unwrap();

        let vip = reg_from(&mut d, &a, "room", "node.a", "本人", first).await;
        // 同一个出口 IP、端口变了（正常重连就是这样）→ 还是本人
        let vip2 = reg_from(&mut d, &b, "room", "node.a", "本人", again).await;
        assert_eq!(vip, vip2, "同一个 IP 的重连不能换虚拟 IP");
        let members = d.members("room");
        assert_eq!(members.len(), 1, "本人重连不该多出一个成员");
        assert_eq!(members[0].id, "node.a");
        // 公网地址**按会合地址固定选**（不是「最近一次注册看到的」）：
        // 客户端轮流往各会合端口注册，对称 NAT 下每个端口的映射端口不同，
        // 「最近一次」会每半秒变一次 → 对端的成员信息跟着每秒变。
        assert!(
            members[0].public == Some(first) || members[0].public == Some(again),
            "公网地址要来自某个会合地址看到的映射：{:?}",
            members[0].public
        );
        // 同一个会合地址再报一次 → 那个地址的映射要刷新成最新的。
        reg_from(&mut d, &a, "room", "node.a", "本人", again).await;
        let members = d.members("room");
        assert_eq!(members.len(), 1, "还是同一台设备");
    }

    #[tokio::test]
    async fn 冒名者反复注册_不新开影子成员() {
        let mut d = dir();
        let a = socket().await;
        let b = socket().await;
        let victim: SocketAddr = "10.0.0.1:5000".parse().unwrap();
        let impostor: SocketAddr = "10.0.0.2:6000".parse().unwrap();

        reg_from(&mut d, &a, "room", "node.a", "受害者", victim).await;
        let first = reg_from(&mut d, &b, "room", "node.a", "冒充的", impostor).await;
        // 客户端每 500 ms 注册一次：不能每次都新开一个影子、每次都占一个地址
        let second = reg_from(&mut d, &b, "room", "node.a", "冒充的", impostor).await;
        assert_eq!(first, second, "同一个冒名者的虚拟 IP 要保持不变");
        assert_eq!(d.member_count("room"), 2, "还是原成员 + 冒名者两个人");
    }

    #[tokio::test]
    async fn 冒名者与受害者不共用中继端口() {
        let mut d = dir();
        let a = socket().await;
        let b = socket().await;
        let c = socket().await;
        let victim: SocketAddr = "10.0.0.1:5000".parse().unwrap();
        let impostor: SocketAddr = "10.0.0.2:6000".parse().unwrap();
        let third: SocketAddr = "10.0.0.3:7000".parse().unwrap();

        reg_from(&mut d, &a, "room", "node.a", "受害者", victim).await;
        reg_from(&mut d, &b, "room", "node.a", "冒充的", impostor).await;
        reg_from(&mut d, &c, "room", "node.c", "丙", third).await;
        d.tick(&[]);

        // 中继会话键是按两个 ID 算的（core 的 `auth::relay_key`）：
        // 冒名者与受害者对同一个对端的会话键相同 → 不能共用一个端口。
        let victim_c = d.relay_port("room", "node.a", "node.c").unwrap();
        let impostor_c = d.relay_port("room", "node.a#1", "node.c").unwrap();
        assert_ne!(victim_c, impostor_c, "冒名者与受害者共用中继端口会串包");
    }

    #[tokio::test]
    async fn 冒名者不能把受害者踢出房间() {
        let mut d = dir();
        let a = socket().await;
        let b = socket().await;
        let victim: SocketAddr = "10.0.0.1:5000".parse().unwrap();
        let impostor: SocketAddr = "10.0.0.2:6000".parse().unwrap();

        reg_from(&mut d, &a, "room", "node.a", "受害者", victim).await;
        reg_from(&mut d, &b, "room", "node.a", "冒充的", impostor).await;
        assert_eq!(d.member_count("room"), 2);
        // 冒名者拿受害者的 ID 发注销：不能生效
        d.unregister("room", "node.a", impostor);
        assert_eq!(d.member_count("room"), 2, "受害者不能被踢出房间");
        // 本人注销：正常生效
        d.unregister("room", "node.a", victim);
        assert_eq!(d.member_count("room"), 1, "本人的注销要生效");
    }

    // ── 设备凭据（会合 v4） ───────────────────────────────────────────

    /// 假的账号源：单元测试不用真的造账号。
    ///
    /// 生产的实现是 `server::SharedAccounts`（转调 `account.rs` 的 `AccountStore`）。
    struct FakeAccounts {
        /// 房间 → (设备 id, 凭据)。
        accounts: HashMap<String, (String, Vec<u8>)>,
        /// 被 touch 过的 (房间, 设备)：`touch_device` 要被调用。
        touched: std::sync::Mutex<Vec<(String, String)>>,
    }

    impl FakeAccounts {
        fn new() -> Self {
            FakeAccounts {
                accounts: HashMap::new(),
                touched: std::sync::Mutex::new(Vec::new()),
            }
        }

        /// 加一个账号（一个房间 = 一个账号）。
        fn add(&mut self, room: &str, device: &str, credential: &[u8]) {
            self.accounts
                .insert(room.to_string(), (device.to_string(), credential.to_vec()));
        }

        fn touched(&self) -> Vec<(String, String)> {
            self.touched.lock().unwrap().clone()
        }
    }

    impl AccountSource for FakeAccounts {
        fn room_exists(&self, room_id: &str) -> BoxFuture<'_, bool> {
            let room_id = room_id.to_string();
            Box::pin(async move { self.accounts.contains_key(&room_id) })
        }

        fn device_credential(
            &self,
            room_id: &str,
            device_id: &str,
        ) -> BoxFuture<'_, Option<Vec<u8>>> {
            let room_id = room_id.to_string();
            let device_id = device_id.to_string();
            Box::pin(async move {
                match self.accounts.get(&room_id) {
                    Some((dev, cred)) if *dev == device_id => Some(cred.clone()),
                    _ => None,
                }
            })
        }

        fn touch_device(&self, room_id: &str, device_id: &str) -> BoxFuture<'_, ()> {
            let room_id = room_id.to_string();
            let device_id = device_id.to_string();
            Box::pin(async move {
                self.touched.lock().unwrap().push((room_id, device_id));
            })
        }
    }

    const CRED: &[u8] = b"0123456789abcdef0123456789abcdef";
    const OTHER_CRED: &[u8] = b"ffffffffffffffffffffffffffffffff";

    async fn shared_dir() -> Arc<Mutex<Directory>> {
        Arc::new(Mutex::new(dir()))
    }

    /// 一份挑战表（每组用例自己一份）。
    async fn challenges() -> Arc<Mutex<Challenges>> {
        Arc::new(Mutex::new(Challenges::default()))
    }

    /// 走会合入口注册（**走一遍真实的挑战应答流程**）。
    ///
    /// 第一步发一条**没有证明**的注册 → 服务端发挑战；
    /// 第二步拿挑战算出证明 → 再注册一次。
    /// 与客户端做的事一模一样（客户端也不会拿凭据直接注册）。
    #[allow(clippy::too_many_arguments)]
    async fn reg_with_cred(
        d: &Arc<Mutex<Directory>>,
        accounts: &FakeAccounts,
        challenges: &Arc<Mutex<Challenges>>,
        room: &str,
        id: &str,
        alias: &str,
        credential: &[u8],
        sock: &Arc<UdpSocket>,
    ) -> Vec<Outgoing> {
        let from = sock.local_addr().unwrap();
        reg_with_cred_from(
            d, accounts, challenges, room, id, alias, credential, sock, from,
        )
        .await
    }

    /// 走会合入口注册，**来源地址自己给**（用来模拟「换了出口 IP」）。
    #[allow(clippy::too_many_arguments)]
    async fn reg_with_cred_from(
        d: &Arc<Mutex<Directory>>,
        accounts: &FakeAccounts,
        challenges: &Arc<Mutex<Challenges>>,
        room: &str,
        id: &str,
        alias: &str,
        credential: &[u8],
        sock: &Arc<UdpSocket>,
        from: SocketAddr,
    ) -> Vec<Outgoing> {
        // 1) 没有证明 → 服务端发挑战。
        let _ = register(
            d,
            accounts,
            challenges,
            room,
            id,
            alias,
            &[],
            PeerFlags::default(),
            &[],
            from,
            sock.clone(),
            &[],
        )
        .await
        .unwrap();
        // 2) 拿挑战算证明。
        //    **没有挑战 = 服务端已经拒了**（房间 / 设备不存在）→ 到此为止，
        //    别硬造一个证明（那样测的就不是「服务端拒了」了）。
        let Some(nonce) = challenges.lock().await.nonce_of(room, id) else {
            return Vec::new();
        };
        let proof = crate::proto::reg_proof(credential, &nonce, room, id);
        // 3) 带证明注册。
        register(
            d,
            accounts,
            challenges,
            room,
            id,
            alias,
            &[],
            PeerFlags::default(),
            &proof,
            from,
            sock.clone(),
            &[],
        )
        .await
        .unwrap()
    }

    /// 拿当前挑战算一个证明（注销用）。
    async fn proof_for(
        challenges: &Arc<Mutex<Challenges>>,
        credential: &[u8],
        room: &str,
        id: &str,
    ) -> Vec<u8> {
        let nonce = challenges
            .lock()
            .await
            .nonce_of(room, id)
            .expect("应该还有挑战");
        crate::proto::reg_proof(credential, &nonce, room, id)
    }

    /// **多端口注册的挑战风暴**（2026-11-26 修的真 bug）。
    ///
    /// 客户端同时向多个会合端口注册（NAT 画像的采样需要），每一轮把
    /// **同一份证明**发给所有端口。以前服务端「换发随机数 = 旧的立刻作废」，
    /// 于是两个端口互相把对方的随机数作废 → 客户端永远注册不成功。
    ///
    /// 现象：连上后大约 45 秒自动变成离线（`last_seen` 不再刷新），
    /// 但已建好的 QUIC 直连照样能用 —— 界面于是显示「离线 + 直连」自相矛盾。
    #[tokio::test]
    async fn 多端口注册_换发随机数不会让另一端口的证明失效() {
        let d = shared_dir().await;
        let ch = challenges().await;
        let mut accounts = FakeAccounts::new();
        accounts.add("room-alice", "node.a", CRED);
        let a = socket().await;

        // 1) 第一次注册：拿挑战 + 算证明（客户端的第一次握手）。
        let outs = reg_with_cred(&d, &accounts, &ch, "room-alice", "node.a", "甲", CRED, &a).await;
        assert_eq!(
            d.lock().await.member_count("room-alice"),
            1,
            "第一次注册要成功"
        );
        assert!(outs.iter().any(|o| proto::parse_you(&o.data).is_some()));

        // 2) 客户端算出的证明（当前用的那份）。
        let nonce = ch
            .lock()
            .await
            .nonce_of("room-alice", "node.a")
            .expect("有挑战");
        let proof = crate::proto::reg_proof(CRED, &nonce, "room-alice", "node.a");

        // 3) **另一个会合端口**先换发了随机数（模拟端口 A 过期、签发新随机数）。
        ch.lock().await.issue("room-alice", "node.a", vec![9u8; 32]);

        // 4) 客户端把**同一份证明**发到另一个端口 —— 它必须仍然被接受。
        //    （以前这里会被拒 → 端口再换发随机数 → 挑战风暴。）
        let outs = register(
            &d,
            &accounts,
            &ch,
            "room-alice",
            "node.a",
            "甲",
            &[],
            PeerFlags::default(),
            &proof,
            a.local_addr().unwrap(),
            a.clone(),
            &[],
        )
        .await
        .unwrap();

        assert!(
            outs.iter().any(|o| proto::parse_you(&o.data).is_some()),
            "换发随机数之后，另一端口仍然要认这份证明（否则是挑战风暴）"
        );
        assert_eq!(
            d.lock().await.rejected().bad_credential,
            0,
            "证明不该被判成「不对」"
        );
    }

    /// **真的用了旧随机数的证明**（截获后重放）要被拒。
    ///
    /// 宽限期只保护「**合法**的并发注册」，
    /// 不能让一个**随便编的**证明蒙混过关。
    #[tokio::test]
    async fn 宽限期内的旧随机数仍然有效_但随便编的证明不行() {
        let d = shared_dir().await;
        let ch = challenges().await;
        let mut accounts = FakeAccounts::new();
        accounts.add("room-alice", "node.a", CRED);
        let a = socket().await;

        reg_with_cred(&d, &accounts, &ch, "room-alice", "node.a", "甲", CRED, &a).await;
        let nonce = ch
            .lock()
            .await
            .nonce_of("room-alice", "node.a")
            .expect("有挑战");
        // 换发一个新随机数（旧的在宽限期内仍然有效）。
        ch.lock().await.issue("room-alice", "node.a", vec![7u8; 32]);

        // 旧随机数算出来的证明：仍然有效（宽限期）。
        let old_proof = crate::proto::reg_proof(CRED, &nonce, "room-alice", "node.a");
        let outs = register(
            &d,
            &accounts,
            &ch,
            "room-alice",
            "node.a",
            "甲",
            &[],
            PeerFlags::default(),
            &old_proof,
            a.local_addr().unwrap(),
            a.clone(),
            &[],
        )
        .await
        .unwrap();
        assert!(
            outs.iter().any(|o| proto::parse_you(&o.data).is_some()),
            "宽限期内的旧随机数仍然有效"
        );

        // **随便编的证明**：必须被拒。
        let outs = register(
            &d,
            &accounts,
            &ch,
            "room-alice",
            "node.a",
            "甲",
            &[],
            PeerFlags::default(),
            &[0xabu8; 32],
            a.local_addr().unwrap(),
            a.clone(),
            &[],
        )
        .await
        .unwrap();
        assert!(outs.is_empty(), "随便编的证明不能通过");
        assert_eq!(d.lock().await.rejected().bad_credential, 1, "要被拒并计数");
    }

    #[tokio::test]
    async fn 凭据错误_不注册() {
        // **这一轮最关键的安全断言**：拿不到设备凭据就进不了房间。
        let d = shared_dir().await;
        let ch = challenges().await;
        let mut accounts = FakeAccounts::new();
        accounts.add("room-alice", "node.a", CRED);
        let a = socket().await;

        // 凭据不对
        let outs = reg_with_cred(
            &d,
            &accounts,
            &ch,
            "room-alice",
            "node.a",
            "冒充的",
            OTHER_CRED,
            &a,
        )
        .await;
        assert!(outs.is_empty(), "凭据不对不能回任何报文");
        assert_eq!(
            d.lock().await.member_count("room-alice"),
            0,
            "凭据不对不能进成员表"
        );
        assert_eq!(
            d.lock().await.rejected().bad_credential,
            1,
            "被拒的注册要计数"
        );
        assert_eq!(d.lock().await.rejected().no_account, 0);

        // 设备 id 也不对（同一个凭据、别的设备 id）
        let outs = reg_with_cred(
            &d,
            &accounts,
            &ch,
            "room-alice",
            "node.evil",
            "冒充的",
            CRED,
            &a,
        )
        .await;
        assert!(outs.is_empty());
        assert_eq!(d.lock().await.member_count("room-alice"), 0);
    }

    /// **凭据通过的设备换网后还是同一台**。
    ///
    /// 手机从 Wi-Fi 切到流量，出口 IP 就变了。以前这会被当成「节点 ID 被冒用」，
    /// 给它另开一个**影子身份**（新的设备 id + 新的虚拟 IP）→
    /// 设备列表里多出一台「幽灵设备」，而原来那条也断了
    /// （中继会话键按设备 id 算，影子身份与真身不是一个会话）。
    #[tokio::test]
    async fn 凭据通过的设备换网后还是同一台() {
        let d = shared_dir().await;
        let ch = challenges().await;
        let mut accounts = FakeAccounts::new();
        accounts.add("room-alice", "node.a", CRED);
        let a = socket().await;

        // 第一次：Wi-Fi 出口。
        let outs = reg_with_cred_from(
            &d,
            &accounts,
            &ch,
            "room-alice",
            "node.a",
            "甲",
            CRED,
            &a,
            "10.0.0.1:5000".parse().unwrap(),
        )
        .await;
        let vip = outs
            .iter()
            .find_map(|o| proto::parse_you(&o.data))
            .and_then(|you| you.vip);

        // 第二次：换了出口 IP（手机切流量）。
        reg_with_cred_from(
            &d,
            &accounts,
            &ch,
            "room-alice",
            "node.a",
            "甲",
            CRED,
            &a,
            "10.0.0.2:6000".parse().unwrap(),
        )
        .await;

        let members = d.lock().await.members("room-alice");
        assert_eq!(members.len(), 1, "换网不该多出一台设备：{members:?}");
        assert_eq!(members[0].id, "node.a", "还是同一个 id（不该是影子身份）");
        assert_eq!(members[0].vip, vip, "虚拟 IP 不能变");
    }

    #[tokio::test]
    async fn 凭据正确_注册成功() {
        let d = shared_dir().await;
        let ch = challenges().await;
        let mut accounts = FakeAccounts::new();
        accounts.add("room-alice", "node.a", CRED);
        let a = socket().await;

        let outs = reg_with_cred(
            &d,
            &accounts,
            &ch,
            "room-alice",
            "node.a",
            "客厅 PC",
            CRED,
            &a,
        )
        .await;
        assert!(!outs.is_empty(), "注册成功要有回执");
        let you = outs
            .iter()
            .find_map(|o| proto::parse_you(&o.data))
            .expect("要有 /Y 回执");
        assert_eq!(you.vip, Some("100.66.0.1".parse().unwrap()));
        assert_eq!(d.lock().await.member_count("room-alice"), 1);
        assert_eq!(d.lock().await.rejected().bad_credential, 0);
        // 在线状态靠 last_seen：注册成功要 touch 一下
        assert_eq!(
            accounts.touched(),
            vec![("room-alice".to_string(), "node.a".to_string())]
        );
    }

    #[tokio::test]
    async fn 房间里没有账号_不注册() {
        let d = shared_dir().await;
        let ch = challenges().await;
        let accounts = FakeAccounts::new();
        let a = socket().await;

        let outs =
            reg_with_cred(&d, &accounts, &ch, "room-ghost", "node.a", "幽灵", CRED, &a).await;
        assert!(outs.is_empty());
        assert_eq!(d.lock().await.member_count("room-ghost"), 0);
        assert_eq!(d.lock().await.rejected().no_account, 1);

        // **要告诉客户端**：否则客户端一直静默重试，
        // 用户只看到「这台设备一直离线」，根本猜不到是房间密钥过期了。
        let mut buf = [0u8; 256];
        let (n, _) = tokio::time::timeout(std::time::Duration::from_secs(2), a.recv_from(&mut buf))
            .await
            .expect("要收到拒绝通知")
            .expect("收包");
        let text = String::from_utf8_lossy(&buf[..n]).to_string();
        assert!(text.starts_with("/RJ"), "拒绝通知的报文：{text}");
        assert!(text.contains("no-account"), "要说清原因：{text}");
    }

    #[tokio::test]
    async fn 注销也要凭据() {
        let d = shared_dir().await;
        let ch = challenges().await;
        let mut accounts = FakeAccounts::new();
        accounts.add("room-alice", "node.a", CRED);
        let a = socket().await;
        reg_with_cred(
            &d,
            &accounts,
            &ch,
            "room-alice",
            "node.a",
            "客厅 PC",
            CRED,
            &a,
        )
        .await;
        assert_eq!(d.lock().await.member_count("room-alice"), 1);

        // 证明不对 → 不注销
        let wrong = proof_for(&ch, OTHER_CRED, "room-alice", "node.a").await;
        unregister(
            &d,
            &accounts,
            &ch,
            "room-alice",
            "node.a",
            &wrong,
            a.local_addr().unwrap(),
        )
        .await;
        assert_eq!(
            d.lock().await.member_count("room-alice"),
            1,
            "证明不对不能把人踢出房间"
        );

        // 证明对 → 注销生效
        let right = proof_for(&ch, CRED, "room-alice", "node.a").await;
        unregister(
            &d,
            &accounts,
            &ch,
            "room-alice",
            "node.a",
            &right,
            a.local_addr().unwrap(),
        )
        .await;
        assert_eq!(d.lock().await.member_count("room-alice"), 0);
    }

    #[tokio::test]
    async fn 不同账号的设备拿到不同的虚拟ip() {
        // 虚拟 IP 表的键是设备 id（全局唯一）：不同账号的设备不能撞 IP。
        let d = shared_dir().await;
        let ch = challenges().await;
        let mut accounts = FakeAccounts::new();
        accounts.add("room-alice", "node.alice", CRED);
        accounts.add("room-bob", "node.bob", OTHER_CRED);
        let a = socket().await;
        let b = socket().await;

        let outs_a = reg_with_cred(
            &d,
            &accounts,
            &ch,
            "room-alice",
            "node.alice",
            "甲",
            CRED,
            &a,
        )
        .await;
        let outs_b = reg_with_cred(
            &d, &accounts, &ch, "room-bob", "node.bob", "乙", OTHER_CRED, &b,
        )
        .await;
        let vip_a = outs_a
            .iter()
            .find_map(|o| proto::parse_you(&o.data))
            .and_then(|y| y.vip)
            .unwrap();
        let vip_b = outs_b
            .iter()
            .find_map(|o| proto::parse_you(&o.data))
            .and_then(|y| y.vip)
            .unwrap();
        assert_ne!(vip_a, vip_b, "不同账号的设备不能拿到同一个虚拟 IP");
    }
}
