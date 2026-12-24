//! 账号 API 客户端：TLS + 挑战应答、凭据存储、房间号派生。
//!
//! 契约见 `docs/superpowers/specs/2026-11-24-account-system-design.md`（§2.3 / §3.1）。
//!
//! **登录流程**（客户端自助注册，登录即绑定设备）：
//!
//! ```text
//! GET  /api/salt?username=alice        → {"salt":"<hex 16B>","nonce":"<一次性>"}
//! derived = PBKDF2-HMAC-SHA256(password, salt, 210_000 次)
//! proof   = HMAC-SHA256(derived, "meshlink-auth|" + nonce + "|" + username + "|" + action)
//! POST /api/register                   → {"account_id","username","token","room_key","device":{…}}
//! ```
//!
//! **密码明文不上网**：上网的只有 `proof`（服务端拿它跟自己算的比）。
//!
//! **传输一律 TLS**：设备凭据与会话令牌是长期密钥，明文过公网等于把账号交出去。
//! 服务端是**自签证书**，所以客户端用 **TOFU**（Trust On First Use）：
//! 首次连接接受证书并把**指纹**记下来（存在数据目录），之后指纹变了就报
//! [`AccountError::CertificateChanged`]。
//!
//! **指纹算法**：`sha256(叶子证书的 DER)`，小写 hex（64 个字符）。
//! 服务端那边要用同一个算法（见账号核心报告）；要改就改本文件里的
//! [`cert_fingerprint`]。
//!
//! **房间号**：账号体系里房间号不再由用户口令派生，而是由服务端下发的 `room_key` 派生：
//!
//! ```text
//! room_id = hex(HMAC-SHA256(room_key, "meshlink-room|" + account_id))
//! ```
//!
//! `room_key` 是 32 字节随机数（以 hex 字符串下发，用之前先 hex 解码）。
//! **服务端必须用同一个算法** —— 算出来不一样，两台设备就进不了同一个房间。

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

use super::Device;
use crate::auth;

use super::config::write_private;
use super::paths;

type HmacSha256 = Hmac<Sha256>;

/// PBKDF2-HMAC-SHA256 的迭代次数（**与服务端一致**，改了要对齐）。
pub const PBKDF2_ROUNDS: u32 = 210_000;

/// 账号 API 的默认端口（服务端 `--api-listen` 的默认端口）。
pub const DEFAULT_API_PORT: u16 = 8443;

/// 挑战应答的域分隔前缀。
pub const AUTH_TAG: &str = "meshlink-auth|";

/// 账号凭据文件名（数据目录里）。
pub const ACCOUNT_FILE: &str = "account.json";

/// 证书指纹文件名（数据目录里，TOFU 用）。
pub const TLS_FINGERPRINT_FILE: &str = "tls-fingerprint.json";

// ------------------------------------------------------------------ //
// 错误
// ------------------------------------------------------------------ //

/// 账号 API 的错误类型。
#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    /// 网络 / IO 失败（连不上、TLS 握手失败、文件读写失败……）。
    #[error("网络错误：{0}")]
    Network(String),

    /// 服务端返回了错误状态码。
    #[error("服务器返回错误：{0}")]
    Server(String),

    /// 服务器证书的指纹变了（第一次连之后换证书 = 可能是中间人）。
    #[error("服务器证书变了，拒绝连接：{0}")]
    CertificateChanged(String),

    /// 令牌无效 / 已作废（HTTP 401 / 403）。
    #[error("未授权：令牌无效或已作废")]
    Unauthorized,

    /// 数据不合法（服务端返回的 JSON 不认识、本地凭据文件坏了……）。
    #[error("数据不合法：{0}")]
    Invalid(String),
}

/// 把 IO 错误归到 [`AccountError::Network`]（这个枚举里没有单独的 IO 变体）。
fn io_err(what: &str, err: io::Error) -> AccountError {
    AccountError::Network(format!("{what}：{err}"))
}

// ------------------------------------------------------------------ //
// 数据类型
// ------------------------------------------------------------------ //

/// 登录 / 注册成功后拿到的会话。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountSession {
    /// 账号 ID（`acct.<16 hex>`）。
    pub account_id: String,
    /// 用户名。
    pub username: String,
    /// 会话令牌（明文保存；服务端只存它的 sha256）。
    pub token: String,
    /// 房间密钥（hex 字符串，32 字节）——房间号由它派生。
    pub room_key: String,
    /// 本次登录绑定的设备。
    pub device: AccountDevice,
    /// 我加入的**共享网络**（客户端挑一个进；没有就用账号自己的房间）。
    pub networks: Vec<AccountNetwork>,
}

/// 一台设备（账号下的一台机器）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AccountDevice {
    /// 设备 ID（`node.<16 hex>`）。
    pub id: String,
    /// 设备凭据（hex 字符串，32 字节）——**只留在本地**：
    /// 会合报文里带的是拿它算出来的证明（协议 v5 的挑战应答）。
    pub credential: String,
    /// 设备名（用户起的，可能有中文）。
    pub name: String,
}

impl AccountDevice {
    /// 设备凭据的原始字节（hex 解码）。
    ///
    /// 会合报文里**不带**这些字节（只用它本地算证明）。
    pub fn credential_bytes(&self) -> Result<Vec<u8>, AccountError> {
        hex::decode(&self.credential).map_err(|e| {
            AccountError::Invalid(format!("设备凭据不是合法的 hex（{}）：{e}", self.id))
        })
    }
}

/// 合并设备列表（账号的全集 + 链路层的信息）。
///
/// 规则（设计文档 §3.3）：
///
/// * **账号的设备列表是全集**（含离线设备）——「有哪些设备、叫什么」看它；
/// * **链路层给链路信息**（直连 / 中继 / 连接中）与虚拟 IP；
/// * 账号里有、链路层里没有 → 用账号服务器的在线判定
///   （它按 `last_seen` 算：30 秒内露面过就算在线）；
/// * 链路层里有、账号列表里没有（刚绑定完还没同步）→ 也显示；
/// * 本机排第一个，`is_self = true`。
///
/// ## 「在线」与「链路」是两件事
///
/// * **在线** = 设备**确实还在网里**。
///   判据是「**任一**证据成立」：
///
///   1. **账号服务器说它还活着**（`last_seen` 在 30 秒内）——远程权威；
///   2. **本地有一条**活着的**链路**（`path` 已知）—— 本地最直接的证据。
///
/// * **链路**（`path`）= 直连、中继、连接中还是没有 —— **只有本地知道**
///   （服务器看不到别人之间的链路）。
///
/// **别把两者混成一个**：以前“在线”只看“链路是不是已经连上”，
/// 于是链路一重建（重拨的那几秒）设备就显示「离线」。
///
/// ## 为什么在线判定要加上「本地有活链路」（2026-11-26 修的真 bug）
///
/// 以前在线**只看**远程的 `last_seen`。那有个致命的前提：
/// 「只要注册成功，`last_seen` 就一直会被刷新」。
/// 这个前提一旦不成立（会合协议出了竞态、服务端重启、UDP 丢包……），
/// 界面就会显示「**离线 + 直连**」这种自相矛盾的状态：
///
/// ```text
/// 离线设备  HOME-PC  100.66.0.9  离线  直连  395 ms
/// ```
///
/// —— 链路明明是通的（延迟都在测），却标着「离线」。
/// 用户看到这种自相矛盾的东西，只能理解为「程序坏了」。
///
/// **本地有活链路时，就把它当成在线**：链路通着就说明对端确实在网里，
/// 远程的 `last_seen` 过期只是「服务端那边没看到它」，
/// 不能反过来否定本地**看得见**的事实。
///
/// 桌面端（守护进程）与安卓端都用这一份（以前两边各写一份，
/// 改一处就忘了另一处）。
pub fn merge_devices(
    account: &[AccountDeviceView],
    local: &[Device],
    self_id: &str,
) -> Vec<Device> {
    let local_by_id: BTreeMap<&str, &Device> = local
        .iter()
        .map(|device| (device.id.as_str(), device))
        .collect();

    /// 这台设备**是不是确实还在线**。
    ///
    /// 「本地有活链路」也算在线（见上面的说明）。
    /// 本机（`is_self`）始终在线。
    fn is_online(view_online: bool, local: Option<&Device>, is_self: bool) -> bool {
        if is_self {
            return true;
        }
        if view_online {
            return true;
        }
        // 本地链路活着 → 设备确实在网里（远程的 last_seen 过期不算数）。
        local.is_some_and(|device| device.path.is_some())
    }

    // **显示用的名字剥掉机器编号**（`HOME-PC (b8ee2e)` → `HOME-PC`）。
    // 编号是给服务端区分同名设备用的，给人看不该带。
    let display_name = |name: &str| alias_of_device_name(name);

    let mut out: Vec<Device> = Vec::with_capacity(local.len() + account.len());

    // 本机排第一个：链路层里有就以链路层为准（虚拟 IP 在那儿），
    // 没有就用账号里的（还没入网，但账号已经绑上这台设备了）。
    let self_view = account.iter().find(|view| view.id == self_id);
    match local_by_id.get(self_id) {
        Some(device) => {
            let mut device = (*device).clone();
            // 名字以账号为准（账号里改过名字，这里要跟上）。
            if let Some(view) = self_view {
                if !view.name.trim().is_empty() {
                    device.alias = display_name(&view.name);
                }
            }
            out.push(device);
        }
        None => {
            if let Some(view) = self_view {
                out.push(Device {
                    id: view.id.clone(),
                    alias: if view.name.trim().is_empty() {
                        view.id.clone()
                    } else {
                        display_name(&view.name)
                    },
                    vip: None,
                    online: view.online,
                    path: None,
                    path_family: None,
                    is_self: true,
                    rtt_ms: None,
                    tx_bytes: 0,
                    rx_bytes: 0,
                });
            }
        }
    }

    // 账号的设备（全集）。
    for view in account {
        if view.id == self_id {
            continue;
        }
        let local_device = local_by_id.get(view.id.as_str());
        let alias = if view.name.trim().is_empty() {
            local_device
                .map(|device| device.alias.clone())
                .unwrap_or_else(|| view.id.clone())
        } else {
            display_name(&view.name)
        };
        // **在线判定**：远程的 `last_seen` **或** 本地的活链路，任一成立就算在线
        // （见本函数的说明：以前只看远程，会显示「离线 + 直连」这种矛盾状态）。
        //
        // 延迟与流量也跟着链路走（那是**本端观测**到的数据）。
        let (vip, path, path_family, online, rtt_ms, tx_bytes, rx_bytes) = match local_device {
            Some(device) => (
                device.vip,
                device.path.clone(),
                device.path_family.clone(),
                is_online(view.online, Some(device), false),
                device.rtt_ms,
                device.tx_bytes,
                device.rx_bytes,
            ),
            // 账号里有、链路层里还没有 → 只能看远程。
            None => (None, None, None, view.online, None, 0, 0),
        };
        out.push(Device {
            id: view.id.clone(),
            alias,
            vip,
            online,
            path,
            path_family,
            is_self: false,
            rtt_ms,
            tx_bytes,
            rx_bytes,
        });
    }

    // 链路层里有、账号列表里还没有的（刚绑定完还没同步）→ 也显示。
    for device in local {
        if device.id == self_id {
            continue;
        }
        if account.iter().any(|view| view.id == device.id) {
            continue;
        }
        out.push(device.clone());
    }

    out
}

/// 账号下的设备列表里的一项（在线状态由服务端给）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AccountDeviceView {
    /// 设备 ID。
    pub id: String,
    /// 设备名。
    pub name: String,
    /// 最后在线时间（RFC3339 字符串）。
    pub last_seen: String,
    /// 是否在线。
    pub online: bool,
}

/// 一个**共享网络**（多个账号的设备在同一个房间里互联）。
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountNetwork {
    /// 网络 ID。
    pub id: String,
    /// 网络名。
    pub name: String,
    /// 我的角色（`owner` / `member`）。
    pub role: String,
    /// 成员数（账号数）。
    pub member_count: usize,
    /// 设备数（整个网络的）。
    pub device_count: usize,
    /// 加入口令（成员都能看到 —— 用来邀请别人）。
    pub join_key: String,
    /// 房间密钥（hex）—— 客户端用它派生房间号。
    pub room_key: String,
    /// 房间号（算好的）。
    pub room_id: String,
}

/// 本地保存的账号凭据（`<数据目录>/account.json`）。
///
/// 字段名与设计文档 §3.1 **逐字一致**。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AccountFile {
    /// 账号 ID。
    pub account_id: String,
    /// 用户名。
    pub username: String,
    /// 会话令牌。
    pub token: String,
    /// 房间密钥（hex）。
    ///
    /// **选了共享网络时，这里存的是那个网络的房间密钥**（不是账号自己的）——
    /// 房间号由它 + [`AccountFile::network_id`] 派生。
    pub room_key: String,
    /// 选的**共享网络**（`None` = 用账号自己的房间）。
    #[serde(default)]
    pub network_id: Option<String>,
    /// **账号自己房间的房间密钥**（永远保留着）。
    ///
    /// **为什么单独存一份**：切进共享网络时 [`AccountFile::room_key`] 被换成
    /// 网络的密钥 —— 没有这一份就**切不回个人房间**了
    /// （用户会发现自己再也回不去「同账号自己的设备」那张网）。
    ///
    /// 空串 = 旧格式的凭据文件（那时还没有共享网络），
    /// 那时 [`AccountFile::room_key`] 就是账号自己的密钥。
    #[serde(default)]
    pub own_room_key: String,
    /// 本机设备。
    pub device: AccountDevice,
    /// 账号服务器地址（`https://host:port`）。
    pub server: String,
    /// 服务器证书指纹（`sha256(DER)` 的 hex）。
    #[serde(default)]
    pub tls_fingerprint: String,
}

/// URL 里的百分号编码（只保留「不保留字符」）。
///
/// 网络 id 之类的值拼进查询串前要用它 —— 免得值里有 `&`、`#` 把查询串弄坏。
fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// 账号信息（[`crate::api::Status`] 里带的那一份）。
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountInfo {
    /// 账号 ID。
    pub account_id: String,
    /// 用户名。
    pub username: String,
    /// 本机设备 ID。
    pub device_id: String,
    /// 本机设备名。
    pub device_name: String,
}

impl AccountSession {
    /// 把会话拼成要落盘的 [`AccountFile`]。
    pub fn to_file(&self, server: &str, tls_fingerprint: &str) -> AccountFile {
        AccountFile {
            account_id: self.account_id.clone(),
            username: self.username.clone(),
            token: self.token.clone(),
            room_key: self.room_key.clone(),
            network_id: None,
            // 账号自己房间的密钥：**永远保留着**（切进共享网络后还能切回来）。
            own_room_key: self.room_key.clone(),
            device: self.device.clone(),
            server: server.to_string(),
            tls_fingerprint: tls_fingerprint.to_string(),
        }
    }
}

// ------------------------------------------------------------------ //
// 凭据存储
// ------------------------------------------------------------------ //

/// 账号凭据文件路径：`<dir>/account.json`。
pub fn account_path(dir: &Path) -> PathBuf {
    dir.join(ACCOUNT_FILE)
}

/// 读账号凭据；**没有登录过就是 `Ok(None)`**。
///
/// 文件存在但坏了 → [`AccountError::Invalid`]（不崩，也不悄悄当成没登录）。
pub fn load_account(dir: &Path) -> Result<Option<AccountFile>, AccountError> {
    let path = account_path(dir);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let acc: AccountFile = serde_json::from_str(&text).map_err(|e| {
                AccountError::Invalid(format!("账号文件坏了（{}）：{e}", path.display()))
            })?;
            Ok(Some(acc))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_err(&format!("读账号文件失败：{}", path.display()), err)),
    }
}

/// 写账号凭据（先写临时文件再改名，避免写一半被读到）。
///
/// 权限 `0600`（Unix）——这个文件里是**会话令牌 + 设备凭据**，
/// 让本地别的用户读到就等于把账号交出去。
pub fn save_account(dir: &Path, acc: &AccountFile) -> Result<(), AccountError> {
    let path = account_path(dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| io_err("建数据目录失败", e))?;
    }
    let text = serde_json::to_string_pretty(acc)
        .map_err(|e| AccountError::Invalid(format!("账号凭据序列化失败：{e}")))?;
    let tmp = path.with_extension("json.tmp");
    write_private(&tmp, &text).map_err(|e| AccountError::Network(e.to_string()))?;
    fs::rename(&tmp, &path).map_err(|e| io_err("写账号文件失败", e))?;
    Ok(())
}

/// 删掉账号凭据（注销时用）。**没有文件也算成功**（幂等）。
pub fn clear_account(dir: &Path) -> Result<(), AccountError> {
    let path = account_path(dir);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_err("删账号文件失败", err)),
    }
}

// ------------------------------------------------------------------ //
// 房间号派生
// ------------------------------------------------------------------ //

/// 由账号的 `room_key`（hex 字符串）派生这个账号的房间号。
///
/// ```text
/// room_id = hex(HMAC-SHA256(hex_decode(room_key), "meshlink-room|" + account_id))
/// ```
///
/// **与服务端必须逐字节一致**（单测里钉了常量向量）。
/// `room_key` 不是合法 hex 时退回用它的原始字节算（并记一条警告）——
/// 服务端下发的永远是合法 hex，这种情况说明数据被改坏了。
pub fn derive_room_id(room_key: &str, account_id: &str) -> String {
    match hex::decode(room_key) {
        Ok(key) => auth::room_id_from_key(&key, account_id),
        Err(err) => {
            tracing::warn!("room_key 不是合法 hex（{err}），退回按原始字节派生房间号");
            auth::room_id_from_key(room_key.as_bytes(), account_id)
        }
    }
}

/// [`derive_room_id`] 的严格版：`room_key` 不是合法 hex 就报错。
pub fn derive_room_id_checked(room_key: &str, account_id: &str) -> Result<String, AccountError> {
    let key = hex::decode(room_key)
        .map_err(|e| AccountError::Invalid(format!("room_key 不是合法 hex：{e}")))?;
    Ok(auth::room_id_from_key(&key, account_id))
}

/// **凭据文件对应的房间号**（**唯一的房间号推导入口**）。
///
/// ```text
/// 选了共享网络 → room_id = derive_room_id(room_key, network_id)
/// 没选（个人房间）→ room_id = derive_room_id(room_key, account_id)
/// ```
///
/// ## 为什么要有这个函数（2026-11-26 修的真 bug）
///
/// 以前「推导房间号」这段逻辑在**三个地方各写了一份**：
///
/// * 守护进程（`crates/meshlink-daemon/src/account.rs` 的 `room_id`）；
/// * 安卓端（`apps/android/src-tauri/src/state.rs` 的 `link_config_of`）；
/// * 登录流程（`crates/meshlink-daemon/src/account.rs` 的 `login_and_store`）。
///
/// 安卓端那份**只认个人房间**（没有共享网络的分支）——
/// 于是「桌面端进了共享网络、安卓端还在个人房间」，
/// 两台设备在**不同的房间**里：互相看不见、界面全显示离线。
///
/// 现在只有这一份实现，三个调用方都用它 —— 改一处就够。
pub fn room_id_of(file: &AccountFile) -> String {
    match file.network_id.as_deref() {
        // **选了共享网络**：房间号由「网络的房间密钥 + 网络 id」派生
        // （服务端算的也是这个 —— 见服务端的 `derive_room_id_for`）。
        Some(network_id) => derive_room_id(&file.room_key, network_id),
        None => derive_room_id(&file.room_key, &file.account_id),
    }
}

/// **账号自己房间的房间密钥**（兼容旧格式的凭据文件）。
///
/// 旧文件没有 [`AccountFile::own_room_key`] 字段，那时
/// [`AccountFile::room_key`] 就是账号自己的密钥。
pub fn own_room_key_of(file: &AccountFile) -> &str {
    if file.own_room_key.is_empty() {
        &file.room_key
    } else {
        &file.own_room_key
    }
}

// ------------------------------------------------------------------ //
// 口令派生与挑战应答
// ------------------------------------------------------------------ //

/// 挑战应答的动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthAction {
    /// 注册。
    Register,
    /// 登录。
    Login,
}

impl AuthAction {
    /// 动作名（进 HMAC 的消息里，也是接口路径）。
    pub fn as_str(&self) -> &'static str {
        match self {
            AuthAction::Register => "register",
            AuthAction::Login => "login",
        }
    }
}

/// PBKDF2-HMAC-SHA256（自己实现，**不引新依赖**）。
///
/// 标准实现（RFC 2898）：`U1 = HMAC(password, salt || INT(1))`，
/// `U(i+1) = HMAC(password, U(i))`，输出 `U1 xor U2 xor … xor U(iterations)`。
pub fn pbkdf2_sha256(password: &[u8], salt: &[u8], rounds: u32) -> Vec<u8> {
    let mut block = Vec::with_capacity(salt.len() + 4);
    block.extend_from_slice(salt);
    block.extend_from_slice(&1u32.to_be_bytes());

    let mut u = hmac_sha256(password, &block);
    let mut acc = u.clone();
    for _ in 1..rounds {
        u = hmac_sha256(password, &u);
        for (a, b) in acc.iter_mut().zip(u.iter()) {
            *a ^= *b;
        }
    }
    acc
}

/// 由口令与 salt（hex）派生 `derived = PBKDF2(password, salt)`。
///
/// 这是**密码等价物**：它不上网，但服务端要拿它算 `proof`，
/// 所以服务端存的就是它（见设计文档 §2.3 的裁决）。
pub fn derive_password_key(password: &str, salt_hex: &str) -> Result<Vec<u8>, AccountError> {
    let salt = hex::decode(salt_hex.trim())
        .map_err(|e| AccountError::Invalid(format!("服务端给的 salt 不是合法 hex：{e}")))?;
    Ok(pbkdf2_sha256(password.as_bytes(), &salt, PBKDF2_ROUNDS))
}

/// 算 `proof = HMAC-SHA256(derived, "meshlink-auth|" + nonce + "|" + username + "|" + action)`。
///
/// 返回**小写 hex**（64 个字符）。
pub fn compute_proof(derived: &[u8], nonce: &str, username: &str, action: AuthAction) -> String {
    let message = format!("{AUTH_TAG}{nonce}|{username}|{}", action.as_str());
    hex::encode(hmac_sha256(derived, message.as_bytes()))
}

/// HMAC-SHA256。
fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC 接受任意长度密钥");
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

// ------------------------------------------------------------------ //
// 客户端
// ------------------------------------------------------------------ //

/// 把设备名里的**机器编号**去掉（`HOME-PC (b8ee2e)` → `HOME-PC`）。
///
/// 编号是给服务端区分同名设备用的，**给人看不该带**：
/// 界面上显示的就是剥掉编号的名字。
///
/// 认不出来就原样返回（`HOME-PC` → `HOME-PC`）。
pub fn alias_of_device_name(name: &str) -> String {
    let trimmed = name.trim();
    let Some(open) = trimmed.rfind(" (") else {
        return trimmed.to_string();
    };
    let suffix = &trimmed[open + 2..];
    let Some(tag) = suffix.strip_suffix(')') else {
        return trimmed.to_string();
    };
    // 编号是 6 位十六进制（节点 ID 的后 6 位）。
    if tag.len() == 6 && tag.chars().all(|c| c.is_ascii_hexdigit()) {
        trimmed[..open].to_string()
    } else {
        trimmed.to_string()
    }
}

/// 设备编码：身份的唯一依据（**不是名字**）。
///
/// * 存在数据目录的 `device-code` 文件里，**读或生成**（照抄 `config::node_id` 的做法）；
/// * 生成一次就固定下来 → 重启、重装 App 都不变 → 服务端认得出「还是这台设备」；
/// * 清空数据目录 / 重装系统 → 编码没了 → 重新生成 → **当成新设备**（用户已确认的语义）。
///
/// 为什么不用名字：两台同型号机器（同一镜像装出来的 Windows、同型号手机）名字一样，
/// 按名字去重会互相顶号；用户改了名也会「变成另一台」。
///
/// 编码本身不含硬件信息（就是随机数），不上网也没有隐私顾虑。
pub fn device_code(dir: &Path) -> Result<String, AccountError> {
    let path = paths::device_code_path(dir);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let code = text.trim().to_string();
            if code.is_empty() {
                Err(AccountError::Invalid(format!(
                    "设备编码文件是空的：{}",
                    path.display()
                )))
            } else {
                Ok(code)
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let code = generate_device_code();
            write_private(&path, &code)
                .map_err(|e| AccountError::Network(format!("写设备编码文件失败：{e}")))?;
            Ok(code)
        }
        Err(err) => Err(AccountError::Network(format!("读设备编码文件失败：{err}"))),
    }
}

/// 设备编码的字节数（hex 后 32 个字符）。
const DEVICE_CODE_BYTES: usize = 16;

/// 生成设备编码：16 字节随机的 hex（32 个字符）。
fn generate_device_code() -> String {
    let mut bytes = [0u8; DEVICE_CODE_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// 账号 API 客户端（TLS + 挑战应答）。
///
/// 一次请求开一条 TLS 连接（HTTP/1.1 + `Connection: close`）——
/// 账号 API 调用很稀疏（登录一次、刷新一次设备列表），不值得维护长连接。
#[derive(Debug)]
pub struct AccountClient {
    /// 服务器地址（用户填的原始串，例如 `https://203.0.113.10:8443`）。
    server: String,
    /// 主机名（TLS SNI 与 HTTP `Host` 头都用它）。
    host: String,
    /// 端口。
    port: u16,
    /// 解析出来的服务器地址。
    addr: SocketAddr,
    /// 已固定的证书指纹（`sha256(叶子证书 DER)` 的小写 hex）。
    ///
    /// **内部可变**：证书续期后指纹会变（但系统信任库认这张证书），
    /// 那时要在连接里把它更新掉 —— 所以用 `Mutex` 而不是普通字段。
    fingerprint: Mutex<String>,
    /// 数据目录（证书指纹文件存在这儿）。
    data_dir: PathBuf,
}

impl AccountClient {
    /// 连上账号服务器（**做一次 TOFU**：首次接受证书并记下指纹）。
    ///
    /// 数据目录用「未提权」的默认目录（`%APPDATA%\meshlink` 之类）。
    /// 守护进程要用自己的数据目录 → 用 [`AccountClient::new_in`]。
    pub async fn new(server: &str) -> Result<Self, AccountError> {
        let dir = paths::data_dir(false, None);
        Self::new_in(server, &dir).await
    }

    /// 同 [`AccountClient::new`]，但指定数据目录（证书指纹存在这儿）。
    pub async fn new_in(server: &str, data_dir: &Path) -> Result<Self, AccountError> {
        let (host, port) = parse_server(server)?;
        let key = server_key(&host, port);
        let addr = resolve_addr(&host, port).await?;

        // 找已固定的指纹：本目录优先，再找其它候选目录
        // （守护进程多半提权跑，CLI / 桌面端不提权，两边的数据目录不一样）。
        let expected = find_pinned(data_dir, &key);
        let fingerprint = handshake_fingerprint(&addr, &host, expected.as_deref()).await?;

        // 首次连接 = 接受并记下来；已固定且一致 = 原样再记一遍（幂等）。
        write_pinned(data_dir, &key, &fingerprint)?;

        Ok(Self {
            server: server.trim().to_string(),
            host,
            port,
            addr,
            fingerprint: Mutex::new(fingerprint),
            data_dir: data_dir.to_path_buf(),
        })
    }

    /// 服务器地址（写进 `account.json` 的那个）。
    pub fn server(&self) -> &str {
        &self.server
    }

    /// 本地凭据里记着的**设备 id**（没有就是空串 = 首次登录）。
    ///
    /// 登录时带上它，服务端就能认出「还是这台机器」——
    /// 名字随便改，设备 id 与虚拟 IP 都不变。
    fn known_device_id(&self) -> String {
        load_account(&self.data_dir)
            .ok()
            .flatten()
            .map(|file| file.device.id)
            .unwrap_or_default()
    }

    /// 已固定的证书指纹（写进 `account.json` 的那个）。
    pub fn tls_fingerprint(&self) -> String {
        self.fingerprint
            .lock()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    /// 数据目录。
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// 注册一个新账号（**自助注册**：用户名 + 密码，服务端建账号）。
    ///
    /// 成功后这台设备就**绑定**到这个账号上了（登录即绑定设备）。
    pub async fn register(
        &mut self,
        username: &str,
        password: &str,
        device_name: &str,
    ) -> Result<AccountSession, AccountError> {
        self.authenticate(username, password, device_name, AuthAction::Register)
            .await
    }

    /// 登录已有账号（这台设备会被加进账号的设备列表）。
    pub async fn login(
        &mut self,
        username: &str,
        password: &str,
        device_name: &str,
    ) -> Result<AccountSession, AccountError> {
        self.authenticate(username, password, device_name, AuthAction::Login)
            .await
    }

    /// 账号下的设备列表（在线状态由服务端给）。
    pub async fn devices(&self, token: &str) -> Result<Vec<AccountDeviceView>, AccountError> {
        let resp = self
            .request("GET", "/api/devices", Some(token), None)
            .await?;
        // 先看状态码：令牌无效 → Unauthorized（别把它当成「设备列表格式不对」）
        expect_ok(&resp)?;
        let value: serde_json::Value = serde_json::from_slice(&resp.body)
            .map_err(|e| AccountError::Invalid(format!("设备列表不是合法 JSON：{e}")))?;
        // 既接受裸数组，也接受 `{"devices": [...]}`（服务端包一层也认）。
        let list = match &value {
            serde_json::Value::Array(list) => list.clone(),
            serde_json::Value::Object(map) => map
                .get("devices")
                .and_then(|v| v.as_array())
                .cloned()
                .ok_or_else(|| AccountError::Invalid("设备列表里没有 devices 字段".to_string()))?,
            _ => return Err(AccountError::Invalid("设备列表格式不认识".to_string())),
        };
        let mut out = Vec::with_capacity(list.len());
        for item in list {
            out.push(
                serde_json::from_value::<AccountDeviceView>(item)
                    .map_err(|e| AccountError::Invalid(format!("设备列表里有一项不认识：{e}")))?,
            );
        }
        Ok(out)
    }

    /// 我加入的共享网络。
    pub async fn networks(&self, token: &str) -> Result<Vec<AccountNetwork>, AccountError> {
        let resp = self
            .request("GET", "/api/networks", Some(token), None)
            .await?;
        expect_ok(&resp)?;
        let value: serde_json::Value = serde_json::from_slice(&resp.body)
            .map_err(|e| AccountError::Invalid(format!("网络列表不是合法 JSON：{e}")))?;
        let list = match &value {
            serde_json::Value::Array(list) => list.clone(),
            serde_json::Value::Object(map) => map
                .get("networks")
                .and_then(|v| v.as_array())
                .cloned()
                .ok_or_else(|| AccountError::Invalid("网络列表里没有 networks 字段".to_string()))?,
            _ => return Err(AccountError::Invalid("网络列表格式不认识".to_string())),
        };
        let mut out = Vec::with_capacity(list.len());
        for item in list {
            out.push(
                serde_json::from_value::<AccountNetwork>(item)
                    .map_err(|e| AccountError::Invalid(format!("网络列表里有一项不认识：{e}")))?,
            );
        }
        Ok(out)
    }

    /// 创建一个共享网络（**返回网络**，含加入口令与房间密钥）。
    pub async fn create_network(
        &self,
        token: &str,
        name: &str,
    ) -> Result<AccountNetwork, AccountError> {
        let body = serde_json::json!({ "name": name });
        let resp = self
            .request("POST", "/api/networks", Some(token), Some(&body))
            .await?;
        expect_ok(&resp)?;
        serde_json::from_slice::<AccountNetwork>(&resp.body)
            .map_err(|e| AccountError::Invalid(format!("建网络的回包不认识：{e}")))
    }

    /// 用**加入口令**加入一个网络。
    pub async fn join_network(
        &self,
        token: &str,
        join_key: &str,
    ) -> Result<AccountNetwork, AccountError> {
        let body = serde_json::json!({ "join_key": join_key });
        let resp = self
            .request("POST", "/api/networks/join", Some(token), Some(&body))
            .await?;
        expect_ok(&resp)?;
        serde_json::from_slice::<AccountNetwork>(&resp.body)
            .map_err(|e| AccountError::Invalid(format!("加入网络的回包不认识：{e}")))
    }

    /// 退出（或解散）一个网络。
    pub async fn leave_network(&self, token: &str, network_id: &str) -> Result<(), AccountError> {
        let path = format!("/api/networks?network_id={}", urlencode(network_id));
        let resp = self.request("DELETE", &path, Some(token), None).await?;
        expect_ok(&resp)
    }

    /// 一个网络里所有成员的设备。
    pub async fn network_devices(
        &self,
        token: &str,
        network_id: &str,
    ) -> Result<Vec<AccountDeviceView>, AccountError> {
        let path = format!("/api/networks/devices?network_id={}", urlencode(network_id));
        let resp = self.request("GET", &path, Some(token), None).await?;
        expect_ok(&resp)?;
        let value: serde_json::Value = serde_json::from_slice(&resp.body)
            .map_err(|e| AccountError::Invalid(format!("设备列表不是合法 JSON：{e}")))?;
        let list = match &value {
            serde_json::Value::Array(list) => list.clone(),
            serde_json::Value::Object(map) => map
                .get("devices")
                .and_then(|v| v.as_array())
                .cloned()
                .ok_or_else(|| AccountError::Invalid("设备列表里没有 devices 字段".to_string()))?,
            _ => return Err(AccountError::Invalid("设备列表格式不认识".to_string())),
        };
        let mut out = Vec::with_capacity(list.len());
        for item in list {
            out.push(
                serde_json::from_value::<AccountDeviceView>(item)
                    .map_err(|e| AccountError::Invalid(format!("设备列表里有一项不认识：{e}")))?,
            );
        }
        Ok(out)
    }

    /// 给设备改名。
    pub async fn rename(
        &self,
        token: &str,
        device_id: &str,
        name: &str,
    ) -> Result<(), AccountError> {
        let body = serde_json::json!({ "id": device_id, "name": name });
        let resp = self
            .request("POST", "/api/rename", Some(token), Some(&body))
            .await?;
        expect_ok(&resp)
    }

    /// 移除一台设备（**凭据立即失效**）。
    pub async fn remove(&self, token: &str, device_id: &str) -> Result<(), AccountError> {
        let body = serde_json::json!({ "id": device_id });
        let resp = self
            .request("POST", "/api/remove", Some(token), Some(&body))
            .await?;
        expect_ok(&resp)
    }

    /// 注销（令牌作废）。
    pub async fn logout(&self, token: &str) -> Result<(), AccountError> {
        let resp = self
            .request("POST", "/api/logout", Some(token), None)
            .await?;
        expect_ok(&resp)
    }

    /// 注册 / 登录的共同流程：拿 salt → 派生 → 算 proof → 提交。
    async fn authenticate(
        &mut self,
        username: &str,
        password: &str,
        device_name: &str,
        action: AuthAction,
    ) -> Result<AccountSession, AccountError> {
        // **本次登录要带的设备 id**（本地凭据里记着的那个）。
        //
        // 服务端靠它认出「还是这台机器」→ 设备 id 与虚拟 IP 不变
        // （设备 id 变了的话，中继会话键也会变 → 两端配不上 → 永远连不上）。
        let known_device_id = self.known_device_id();
        // 1) 拿 salt 与一次性 nonce
        let path = format!("/api/salt?username={}", percent_encode(username));
        let resp = self.request("GET", &path, None, None).await?;
        let salt: SaltResponse = parse_json(&resp)?;

        // 2) 派生（**别把口令送上网**）
        //    210_000 次 PBKDF2 要跑一会儿，放到阻塞线程里，别把异步运行时占住。
        let password = password.to_string();
        let salt_hex = salt.salt.clone();
        let derived =
            tokio::task::spawn_blocking(move || derive_password_key(&password, &salt_hex))
                .await
                .map_err(|e| AccountError::Invalid(format!("口令派生任务失败：{e}")))??;

        // 3) 挑战应答
        let proof = compute_proof(&derived, &salt.nonce, username, action);

        // 4) 提交
        //    **`derived` 是必须的**：注册时账号还不存在、服务端从没见过密码，
        //    光靠 `proof`（HMAC 不可逆）推不出 `derived`。
        //    服务端要拿 `derived` 当作「密码等价物」存起来（它就是
        //    `PBKDF2(password, salt)`，拿到它也无法反推密码）。
        //    `proof` 一并带上：服务端有就验，没有也不影响。
        // **设备编码**：身份由它决定（服务端按编码绑定设备，不按名字）。
        // 拿不到就发空串 → 服务端退回按名字复用（旧客户端的行为）。
        let code = device_code(&self.data_dir).unwrap_or_default();
        let body = serde_json::json!({
            "username": username,
            "derived": hex::encode(&derived),
            "proof": proof,
            "nonce": salt.nonce,
            "device_name": device_name,
            "device_code": code,
            "device_id": known_device_id,
            "server": self.server,
        });
        let resp = self
            .request(
                "POST",
                &format!("/api/{}", action.as_str()),
                None,
                Some(&body),
            )
            .await?;
        let session: SessionResponse = parse_json(&resp)?;

        Ok(AccountSession {
            account_id: session.account_id,
            username: session.username.unwrap_or_else(|| username.to_string()),
            token: session.token,
            room_key: session.room_key,
            device: AccountDevice {
                id: session.device.id,
                credential: session.device.credential,
                name: session
                    .device
                    .name
                    .unwrap_or_else(|| device_name.to_string()),
            },
            networks: session.networks,
        })
    }

    /// 发一次 HTTP 请求（自己实现的最小 HTTP/1.1 客户端）。
    async fn request(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&serde_json::Value>,
    ) -> Result<HttpResponse, AccountError> {
        let body_bytes = match body {
            Some(value) => serde_json::to_vec(value)
                .map_err(|e| AccountError::Invalid(format!("请求体序列化失败：{e}")))?,
            None => Vec::new(),
        };

        let mut stream = self.connect().await?;

        let mut req = Vec::new();
        req.extend_from_slice(format!("{method} {path} HTTP/1.1\r\n").as_bytes());
        req.extend_from_slice(format!("Host: {}\r\n", self.host_header()).as_bytes());
        req.extend_from_slice(b"User-Agent: meshlink-account/1\r\n");
        req.extend_from_slice(b"Accept: application/json\r\n");
        req.extend_from_slice(b"Connection: close\r\n");
        if let Some(token) = token {
            req.extend_from_slice(format!("Authorization: Bearer {token}\r\n").as_bytes());
        }
        if body.is_some() {
            req.extend_from_slice(b"Content-Type: application/json\r\n");
        }
        req.extend_from_slice(format!("Content-Length: {}\r\n", body_bytes.len()).as_bytes());
        req.extend_from_slice(b"\r\n");
        req.extend_from_slice(&body_bytes);

        stream
            .write_all(&req)
            .await
            .map_err(|e| io_err("写请求失败", e))?;
        stream.flush().await.map_err(|e| io_err("写请求失败", e))?;

        read_response(&mut stream).await
    }

    /// 开一条 TLS 连接（顺带做一次 TOFU 校验）。
    async fn connect(&self) -> Result<TlsStream<TcpStream>, AccountError> {
        let pinned = self.tls_fingerprint();
        let (stream, fingerprint, repinned) =
            tls_connect(&self.addr, &self.host, Some(&pinned)).await?;
        if !fingerprint.eq_ignore_ascii_case(&pinned) {
            // 指纹变了：`tls_connect` 已经判过「系统信任库认不认」——
            // 认（正常续期）就重新固定；不认（中间人）那边已经报错了。
            if repinned {
                if let Ok(mut slot) = self.fingerprint.lock() {
                    *slot = fingerprint.clone();
                }
                let key = server_key(&self.host, self.port);
                write_pinned(&self.data_dir, &key, &fingerprint)?;
            } else {
                return Err(AccountError::CertificateChanged(format!(
                    "期望 {pinned}，实际 {fingerprint}"
                )));
            }
        }
        Ok(stream)
    }

    /// HTTP `Host` 头的值。
    fn host_header(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

// ------------------------------------------------------------------ //
// TLS（TOFU）
// ------------------------------------------------------------------ //

/// 证书指纹：`sha256(叶子证书 DER)` 的小写 hex。
///
/// **服务端那边要用同一个算法**（要改就改这里 + 报告里的说明）。
pub fn cert_fingerprint(der: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(der);
    hex::encode(hasher.finalize())
}

/// TOFU 校验器：把看到的证书指纹记下来；与已固定的指纹不一致时，
/// **先问系统信任库**（证书链有效吗？），系统信任通过就当正常续期接受并重新固定。
///
/// **为什么要这个兼**：账号服务器若使用 CA 签发的域名证书，
/// 证书**续期后会换一把新指纹** —— 只认指纹的话，客户端每过几十天就报
/// 「证书变了」，得手动删指纹文件重登一次。
///
/// 但不能因此就放弃 TOFU：自建服务器常用自签证书（系统信任库不认），
/// 那时靠指纹认。两者取「任一通过」：
///
/// * 指纹一致 → 通过（自签 / 已固定的）；
/// * 指纹变了但**系统信任库认这张证书** → 通过（CA 续期）并重新固定；
/// * 指纹变了、系统也不认 → 失败（中间人）。
#[derive(Debug)]
struct PinnedVerifier {
    /// 已固定的指纹（`None` = 第一次连，还没有）。
    expected: Option<String>,
    /// 看到的指纹。
    observed: Arc<Mutex<Option<String>>>,
    /// 指纹变了（用来把错误变成 [`AccountError::CertificateChanged`]）。
    changed: Arc<Mutex<Option<String>>>,
    /// 「指纹变了但系统信任库认」→ 需要重新固定。
    repin: Arc<Mutex<bool>>,
    /// 系统信任库校验器（拿不到就是 `None` → 只认指纹）。
    ///
    /// 用 trait 对象：测试里能塞一个「什么都认」的假校验器，
    /// 专门测「指纹变了但系统信任库认 → 重新固定」这条路径。
    platform: Option<Arc<dyn rustls::client::danger::ServerCertVerifier>>,
    /// 密码学 provider（验握手签名用）。
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let fingerprint = cert_fingerprint(end_entity.as_ref());
        if let Ok(mut slot) = self.observed.lock() {
            *slot = Some(fingerprint.clone());
        }
        if let Some(expected) = &self.expected {
            if !expected.eq_ignore_ascii_case(&fingerprint) {
                // 指纹对不上：先问系统信任库。
                let trusted = self.platform.as_ref().is_some_and(|verifier| {
                    verifier
                        .verify_server_cert(
                            end_entity,
                            intermediates,
                            server_name,
                            ocsp_response,
                            now,
                        )
                        .is_ok()
                });
                if trusted {
                    // 正常续期：接受，并让调用方重新固定新指纹。
                    if let Ok(mut slot) = self.repin.lock() {
                        *slot = true;
                    }
                    return Ok(rustls::client::danger::ServerCertVerified::assertion());
                }
                let message = format!("期望 {expected}，实际 {fingerprint}");
                if let Ok(mut slot) = self.changed.lock() {
                    *slot = Some(message.clone());
                }
                return Err(rustls::Error::General(format!(
                    "服务器证书指纹变了：{message}"
                )));
            }
        }
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// 连一次 TLS，返回连接与看到的证书指纹。
///
/// `expected` 给了就做 TOFU 校验（不一致 → [`AccountError::CertificateChanged`]）。
async fn tls_connect(
    addr: &SocketAddr,
    host: &str,
    expected: Option<&str>,
) -> Result<(TlsStream<TcpStream>, String, bool), AccountError> {
    let tcp = TcpStream::connect(addr)
        .await
        .map_err(|e| AccountError::Network(format!("连接 {addr} 失败：{e}")))?;
    // TCP_NODELAY：请求都很小，别等 Nagle。
    let _ = tcp.set_nodelay(true);

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let observed = Arc::new(Mutex::new(None::<String>));
    let changed = Arc::new(Mutex::new(None::<String>));
    let repin = Arc::new(Mutex::new(false));
    // 系统信任库校验器（拿不到就退化成「只认指纹」）。
    let platform: Option<Arc<dyn rustls::client::danger::ServerCertVerifier>> =
        rustls_platform_verifier::Verifier::new(provider.clone())
            .ok()
            .map(|verifier| {
                Arc::new(verifier) as Arc<dyn rustls::client::danger::ServerCertVerifier>
            });
    let verifier = Arc::new(PinnedVerifier {
        expected: expected.map(|e| e.to_string()),
        observed: observed.clone(),
        changed: changed.clone(),
        repin: repin.clone(),
        platform,
        provider: provider.clone(),
    });

    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| AccountError::Network(format!("TLS 版本配置失败：{e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(config));

    let server_name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| AccountError::Invalid(format!("服务器主机名不合法：{host}")))?;

    let stream = connector.connect(server_name, tcp).await.map_err(|e| {
        if let Ok(slot) = changed.lock() {
            if let Some(message) = slot.clone() {
                return AccountError::CertificateChanged(message);
            }
        }
        AccountError::Network(format!("TLS 握手失败：{e}"))
    })?;

    let fingerprint = observed
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .unwrap_or_default();
    let repinned = repin.lock().map(|slot| *slot).unwrap_or(false);
    Ok((stream, fingerprint, repinned))
}

/// 握手一次，拿到证书指纹（TOFU 用）。
async fn handshake_fingerprint(
    addr: &SocketAddr,
    host: &str,
    expected: Option<&str>,
) -> Result<String, AccountError> {
    let (_stream, fingerprint, _repinned) = tls_connect(addr, host, expected).await?;
    Ok(fingerprint)
}

// ------------------------------------------------------------------ //
// 最小 HTTP/1.1 客户端
// ------------------------------------------------------------------ //

/// 一次 HTTP 响应。
struct HttpResponse {
    /// 状态码。
    status: u16,
    /// 响应体。
    body: Vec<u8>,
}

/// 读一个 HTTP 响应（状态行 + 头 + 体）。
async fn read_response(stream: &mut TlsStream<TcpStream>) -> Result<HttpResponse, AccountError> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];

    // 1) 读头部（到 `\r\n\r\n` 为止）
    let head_len = loop {
        if let Some(pos) = find_head_end(&buf) {
            break pos;
        }
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| io_err("读响应失败", e))?;
        if n == 0 {
            return Err(AccountError::Network(
                "连接在响应头读完之前就断了".to_string(),
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let head = String::from_utf8_lossy(&buf[..head_len]).to_string();
    let mut body = buf[head_len + 4..].to_vec();

    // 2) 解析状态行与头
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| AccountError::Network(format!("响应状态行不认识：{status_line}")))?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            match name.as_str() {
                "content-length" => content_length = value.parse().ok(),
                "transfer-encoding" => chunked = value.to_ascii_lowercase().contains("chunked"),
                _ => {}
            }
        }
    }

    // 3) 读体
    if chunked {
        loop {
            let (decoded, consumed, done) = decode_chunked(&body)?;
            if done {
                body = decoded;
                break;
            }
            let n = stream
                .read(&mut chunk)
                .await
                .map_err(|e| io_err("读响应失败", e))?;
            if n == 0 {
                return Err(AccountError::Network(
                    "chunked 响应没读完就断了".to_string(),
                ));
            }
            body.extend_from_slice(&chunk[..n]);
            let _ = consumed;
        }
    } else if let Some(len) = content_length {
        while body.len() < len {
            let n = stream
                .read(&mut chunk)
                .await
                .map_err(|e| io_err("读响应失败", e))?;
            if n == 0 {
                return Err(AccountError::Network("响应体没读完就断了".to_string()));
            }
            body.extend_from_slice(&chunk[..n]);
        }
        body.truncate(len);
    } else {
        // 没有 Content-Length 也没有 chunked → 读到连接关闭为止
        loop {
            let n = stream
                .read(&mut chunk)
                .await
                .map_err(|e| io_err("读响应失败", e))?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
    }

    Ok(HttpResponse { status, body })
}

/// 找 `\r\n\r\n` 的位置（响应头的长度）。
fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// 解 chunked 响应体。
///
/// 返回 `(已解出的体, 已消费的字节数, 是否读完)`。
fn decode_chunked(buf: &[u8]) -> Result<(Vec<u8>, usize, bool), AccountError> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let line_end = match find_crlf(&buf[pos..]) {
            Some(end) => pos + end,
            None => return Ok((out, pos, false)),
        };
        let size_line = String::from_utf8_lossy(&buf[pos..line_end]).to_string();
        let size_text = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| AccountError::Network(format!("chunk 长度不认识：{size_line}")))?;
        pos = line_end + 2;
        if size == 0 {
            return Ok((out, pos, true));
        }
        if buf.len() < pos + size + 2 {
            return Ok((out, pos, false));
        }
        out.extend_from_slice(&buf[pos..pos + size]);
        pos += size + 2; // 跳过 chunk 尾部的 CRLF
    }
}

/// 找 `\r\n` 的位置。
fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\r\n")
}

/// 状态码不对就报错。
fn expect_ok(resp: &HttpResponse) -> Result<(), AccountError> {
    if (200..300).contains(&resp.status) {
        return Ok(());
    }
    if resp.status == 401 || resp.status == 403 {
        return Err(AccountError::Unauthorized);
    }
    let text = String::from_utf8_lossy(&resp.body);
    let text: String = text.trim().chars().take(200).collect();
    Err(AccountError::Server(format!(
        "HTTP {}：{text}",
        resp.status
    )))
}

/// 把响应体解成 JSON。
fn parse_json<T: serde::de::DeserializeOwned>(resp: &HttpResponse) -> Result<T, AccountError> {
    expect_ok(resp)?;
    serde_json::from_slice(&resp.body)
        .map_err(|e| AccountError::Invalid(format!("响应不是预期的 JSON：{e}")))
}

// ------------------------------------------------------------------ //
// 服务端返回的数据形状
// ------------------------------------------------------------------ //

/// `GET /api/salt` 的响应。
#[derive(Deserialize)]
struct SaltResponse {
    /// salt（hex）。
    salt: String,
    /// 一次性 nonce。
    nonce: String,
}

/// `POST /api/register` / `/api/login` 的响应。
#[derive(Deserialize)]
struct SessionResponse {
    /// 账号 ID。
    account_id: String,
    /// 用户名（服务端可能不回，用请求里的兜底）。
    #[serde(default)]
    username: Option<String>,
    /// 会话令牌。
    token: String,
    /// 房间密钥（hex）。
    room_key: String,
    /// 本次绑定的设备。
    device: DeviceResponse,
    /// 我加入的共享网络（老服务端没有这个字段 → 空数组）。
    #[serde(default)]
    networks: Vec<AccountNetwork>,
}

/// 响应里的设备。
#[derive(Deserialize)]
struct DeviceResponse {
    /// 设备 ID。
    id: String,
    /// 设备凭据（hex）。
    credential: String,
    /// 设备名（可能没有，用请求里的兜底）。
    #[serde(default)]
    name: Option<String>,
}

// ------------------------------------------------------------------ //
// 地址与指纹文件
// ------------------------------------------------------------------ //

/// 解析服务器地址：`https://host:port` / `host:port` / `host`。
///
/// **没写端口时的默认端口按协议走**：
///
/// * `https://host` → **443**（标准 HTTPS 端口，域名反代就是这么部署的）；
/// * `http://host` → **80**；
/// * 不写协议（`host` / `host:port`）→ [`DEFAULT_API_PORT`]（8443）——
///   这是自建服务器的旧约定，保持不变。
fn parse_server(server: &str) -> Result<(String, u16), AccountError> {
    let raw = server.trim();
    if raw.is_empty() {
        return Err(AccountError::Invalid("服务器地址不能为空".to_string()));
    }
    let (body, default_port) = if let Some(rest) = raw.strip_prefix("https://") {
        (rest, 443u16)
    } else if let Some(rest) = raw.strip_prefix("http://") {
        (rest, 80u16)
    } else {
        (raw, DEFAULT_API_PORT)
    };
    // 去掉路径部分
    let host_port = body.split('/').next().unwrap_or(body);
    // IPv6 要带方括号：`[::1]:8443`
    if let Some(rest) = host_port.strip_prefix('[') {
        if let Some((host, tail)) = rest.split_once(']') {
            let port = tail
                .strip_prefix(':')
                .and_then(|p| p.parse().ok())
                .unwrap_or(default_port);
            return Ok((host.to_string(), port));
        }
    }
    match host_port.rsplit_once(':') {
        Some((host, port)) => {
            let port: u16 = port
                .parse()
                .map_err(|_| AccountError::Invalid(format!("服务器端口不合法：{server}")))?;
            if host.is_empty() {
                return Err(AccountError::Invalid(format!("服务器地址不合法：{server}")));
            }
            Ok((host.to_string(), port))
        }
        None => Ok((host_port.to_string(), default_port)),
    }
}

/// 指纹文件里的键（`host:port`）。
fn server_key(host: &str, port: u16) -> String {
    format!("{host}:{port}")
}

/// 把主机名解析成地址。
async fn resolve_addr(host: &str, port: u16) -> Result<SocketAddr, AccountError> {
    use std::net::ToSocketAddrs;
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| AccountError::Network(format!("解析 {host} 失败：{e}")))?
        .collect();
    addrs
        .into_iter()
        .next()
        .ok_or_else(|| AccountError::Network(format!("解析 {host} 没有结果")))
}

/// 证书指纹文件的内容。
#[derive(Serialize, Deserialize, Default)]
struct PinnedCerts {
    /// 服务器 → 指纹。
    #[serde(default)]
    servers: BTreeMap<String, String>,
}

/// 证书指纹文件路径。
fn pinned_path(dir: &Path) -> PathBuf {
    dir.join(TLS_FINGERPRINT_FILE)
}

/// 读某个服务器已固定的指纹。
fn read_pinned(dir: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(pinned_path(dir)).ok()?;
    let map: PinnedCerts = serde_json::from_str(&text).ok()?;
    map.servers.get(key).cloned()
}

/// 记下某个服务器的指纹（`0600`）。
fn write_pinned(dir: &Path, key: &str, fingerprint: &str) -> Result<(), AccountError> {
    let path = pinned_path(dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| io_err("建数据目录失败", e))?;
    }
    let mut map: PinnedCerts = fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    map.servers.insert(key.to_string(), fingerprint.to_string());
    let text = serde_json::to_string_pretty(&map)
        .map_err(|e| AccountError::Invalid(format!("证书指纹序列化失败：{e}")))?;
    let tmp = path.with_extension("json.tmp");
    write_private(&tmp, &text).map_err(|e| AccountError::Network(e.to_string()))?;
    fs::rename(&tmp, &path).map_err(|e| io_err("写证书指纹文件失败", e))?;
    Ok(())
}

/// 找已固定的指纹：本目录优先，再找其它候选目录。
fn find_pinned(dir: &Path, key: &str) -> Option<String> {
    let mut dirs = vec![dir.to_path_buf()];
    for candidate in paths::candidate_dirs(None) {
        if !dirs.contains(&candidate) {
            dirs.push(candidate);
        }
    }
    dirs.iter().find_map(|d| read_pinned(d, key))
}

/// 查询串百分号编码（用户名可能有中文或特殊字符）。
fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests;
