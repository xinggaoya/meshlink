//! 账号与设备的存储：`<data-dir>/account.json`。
//!
//! 规格见 `docs/superpowers/specs/2026-11-24-account-system-design.md` §2.1。
//!
//! ## 里面存了什么
//!
//! * **账号**：用户名（大小写不敏感唯一）、密码派生值、房间密钥、房间号、设备表。
//! * **设备**：设备 id（`node.<16 hex>`）、名字、会话令牌哈希、设备凭据、绑定时间、最后露面时间。
//! * **会话**：`sha256(token) → 会话`。**明文令牌只给客户端**（见设计文档 §2.3）。
//!
//! ## 密码不上网
//!
//! 服务端存的是 `derived = PBKDF2-HMAC-SHA256(password, salt, 210_000 次)` 的 32 字节结果
//! （**不再套一层哈希** —— 要能验 `HMAC(derived, …)` 就得存 `derived` 本身，见设计文档 §2.3 的裁决）。
//! 登录时客户端只发证明：
//!
//! ```text
//! proof = HMAC-SHA256(derived, "meshlink-auth|" + nonce + "|" + username + "|" + action)
//! ```
//!
//! `action` ∈ {`register`, `login`}。服务端用自己的 `derived` 算一遍同样的证明来比对。
//!
//! 注册是唯一一次服务端需要知道 `derived` 的时刻（那时账号还不存在），
//! 所以注册请求里带一个 `derived`（hex）；密码本身**永远不离开客户端**。
//!
//! ## 房间号
//!
//! 房间号必须与客户端**逐字节一致**，否则两台设备互相看不见。
//! 客户端那边用的是 `meshlink_core::auth::room_id`，它的算法是
//!
//! ```text
//! room_id = hex(HMAC-SHA256(secret, "rendezvous")[..16])
//! ```
//!
//! 服务端不依赖 `meshlink-core`（见 `Cargo.toml` 的说明），所以这里**照抄**了同一段算法：
//! 密钥取**房间密钥的 hex 字符串**（客户端把它原样塞进 `ManagerConfig::room`，
//! `ManagerConfig::room_id()` 会自己再算一遍 —— 客户端**不要**自己多算一次）。
//! 见 [`derive_room_id`]。

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::api::ApiError;

type HmacSha256 = Hmac<Sha256>;

/// PBKDF2 的迭代次数（设计文档 §2.1）。
pub const PBKDF2_ITERATIONS: u32 = 210_000;
/// 派生密钥长度（字节）。
pub const DERIVED_LEN: usize = 32;
/// 盐长度（字节）。
pub const SALT_LEN: usize = 16;
/// 随机 id 的字节数（账号 id / 设备 id = 16 个 hex）。
pub const ID_LEN: usize = 8;
/// 设备凭据长度（字节）。
pub const CREDENTIAL_LEN: usize = 32;
/// 会话令牌长度（字节）。
pub const TOKEN_LEN: usize = 32;
/// nonce 长度（字节）。
pub const NONCE_LEN: usize = 16;
/// nonce 的有效期（设计文档 §2.3：一次性，60 秒）。
pub const NONCE_TTL: Duration = Duration::from_secs(60);
/// 设备「在线」的判定窗口（与会合的活跃窗口一致）。
pub const ONLINE_WINDOW: Duration = Duration::from_secs(30);
/// 证明里的动作：注册。
pub const ACTION_REGISTER: &str = "register";
/// 证明里的动作：登录。
pub const ACTION_LOGIN: &str = "login";
/// 证明消息的前缀（设计文档 §2.3）。
pub const AUTH_PREFIX: &str = "meshlink-auth|";

/// 设备凭据与房间密钥的随机长度（字节）。
const KEY_LEN: usize = 32;

/// 一个账号。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    /// 账号 id：`acct.<16 hex>`。
    pub id: String,
    /// 用户名（原样保留大小写）。
    pub username: String,
    /// 用户名的小写形式（唯一性判定用它）。
    pub username_lower: String,
    /// `PBKDF2(password, salt)` 的 hex。
    pub password_hash: String,
    /// 盐（hex，16 字节）。
    pub salt: String,
    /// 房间密钥（hex，32 字节）—— 下发给客户端，客户端用它派生房间号。
    pub room_key: String,
    /// 房间号（算好的，会合层直接查表，不反推）。
    pub room_id: String,
    /// 创建时间（RFC3339）。
    pub created_at: String,
    /// 设备表：设备 id → 设备。
    #[serde(default)]
    pub devices: BTreeMap<String, Device>,
}

/// 一个**共享网络**：多个账号的设备在**同一个房间**里互相可见。
///
/// **为什么要有**：现在每个账号自带一个房间（组号由 `room_key + account_id` 派生），
/// 两个账号的设备**互相看不见**。共享网络让一批账号共用一个房间 ——
/// 谁的设备都在里面，彼此能访问（组网软件最常见的用法：
/// 「把我家人的设备加进来」）。
///
/// 房间密钥与房间号是**网络自己的**（不是某个账号的）——
/// 所有成员的设备都用它派生同一个组号。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Network {
    /// 网络 id：`net.<16 hex>`。
    pub id: String,
    /// 网络名（用户起的）。
    pub name: String,
    /// 房间密钥（hex，32 字节）—— 成员用它派生房间号。
    pub room_key: String,
    /// 房间号（算好的，会合层直接查表，不反推）。
    pub room_id: String,
    /// **加入口令**（hex，32 字节）—— 别人拿它加入这个网络。
    pub join_key: String,
    /// 创建者（账号 id）。
    pub owner: String,
    /// 成员：账号 id → 角色（`owner` / `member`）。
    #[serde(default)]
    pub members: BTreeMap<String, String>,
    /// 创建时间（RFC3339）。
    pub created_at: String,
}

/// 网络列表里的一项（给客户端看的）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkView {
    /// 网络 id。
    pub id: String,
    /// 网络名。
    pub name: String,
    /// 我的角色（`owner` / `member`）。
    pub role: String,
    /// 成员数（账号数）。
    pub member_count: usize,
    /// 设备数（整个网络的）。
    pub device_count: usize,
    /// **加入口令**（成员都能看到 —— 用来邀请别人）。
    pub join_key: String,
    /// 房间密钥（hex）—— 客户端用它派生房间号。
    pub room_key: String,
    /// 房间号（算好的）。
    pub room_id: String,
}

/// 账号下的一台设备。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    /// 设备 id：`node.<16 hex>`。
    pub id: String,
    /// **设备编码**：客户端数据目录里随机生成、持久化的一份标识。
    ///
    /// 身份由它决定，名字只是显示：两台同名机器（同一镜像装出来的 Windows、
    /// 同型号手机）不会互相顶号；用户改名也不影响「这是哪台设备」。
    ///
    /// 空串 = 旧客户端（没这个字段）→ 退回按名字复用。
    #[serde(default)]
    pub code: String,
    /// 设备名（用户起的，可能是中文）。
    pub name: String,
    /// 设备凭据（hex，32 字节）——**只留在服务端**：
    /// 会合报文里带的是拿它算出来的证明（协议 v5 的挑战应答）。
    pub credential: String,
    /// 绑定时间（RFC3339）。
    pub bound_at: String,
    /// 最后露面时间（RFC3339）。
    pub last_seen: String,
}

/// 一次会话（令牌）。
///
/// 表的键是 `sha256(token)` 的 hex —— **明文令牌只回给客户端**。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    /// 账号 id。
    pub account_id: String,
    /// 设备 id。
    pub device_id: String,
    /// 签发时间（RFC3339）。
    pub created_at: String,
}

/// 设备列表里的一项（`GET /api/devices` 的元素）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceView {
    /// 设备 id。
    pub id: String,
    /// 设备名。
    pub name: String,
    /// 最后露面时间（RFC3339）。
    pub last_seen: String,
    /// 最后露面在 30 秒内就算在线。
    pub online: bool,
}

/// 下发给客户端的设备凭据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceCredential {
    /// 设备 id。
    pub id: String,
    /// 设备凭据（hex，32 字节）。
    pub credential: String,
    /// 设备名。
    pub name: String,
}

/// 登录/注册的结果（响应体）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginResult {
    /// 账号 id。
    pub account_id: String,
    /// 用户名。
    pub username: String,
    /// 会话令牌（明文，客户端自己存；服务端只存它的 sha256）。
    pub token: String,
    /// 房间密钥（hex，32 字节）—— 客户端用它派生房间号。
    pub room_key: String,
    /// 本次绑定的设备。
    pub device: DeviceCredential,
    /// 本账号加入的**共享网络**（客户端可以挑一个进）。
    ///
    /// **没有网络时是空数组** —— 客户端就用账号自己的房间。
    #[serde(default)]
    pub networks: Vec<NetworkView>,
}

/// `/api/salt` 发放的东西。
#[derive(Debug, Clone)]
pub struct NonceGrant {
    /// 一次性 nonce（hex）。
    pub nonce: String,
    /// 盐（hex）—— 客户端拿它算 `PBKDF2(password, salt)`。
    pub salt: String,
    /// 这个 nonce 允许的动作（`register` / `login`）。
    pub action: String,
}

/// 落盘的文件内容。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AccountDoc {
    /// 账号表：账号 id → 账号。
    #[serde(default)]
    accounts: BTreeMap<String, Account>,
    /// 共享网络表：网络 id → 网络。
    #[serde(default)]
    networks: BTreeMap<String, Network>,
    /// 会话表：`sha256(token)` → 会话。
    ///
    /// 设计文档 §2.1 的文件结构里没有这一项，但令牌必须落盘
    /// （否则服务端一重启，所有客户端的令牌全废），所以放在账号表**旁边**，
    /// 不动账号记录本身的字段。
    #[serde(default)]
    sessions: BTreeMap<String, Session>,
}

/// 一次性 nonce。
#[derive(Debug, Clone)]
struct NonceEntry {
    /// 用户名（小写）。
    username_lower: String,
    /// 动作（`register` / `login`）。
    action: String,
    /// 这次发放的盐。
    salt: Vec<u8>,
    /// 过期时间。
    expiry: SystemTime,
}

/// 待注册用户的盐（还没建账号时也要记住客户端用的是哪个盐）。
#[derive(Debug, Clone)]
struct PendingSalt {
    /// 盐。
    salt: Vec<u8>,
    /// 过期时间。
    expiry: SystemTime,
}

/// 账号库。
///
/// 落盘在 `--data-dir/account.json`：原子写（临时文件 + rename），
/// 文件坏了就改名成 `.corrupt` 留证据并从空库继续（**不能崩** —— 服务端起不来整张网就废了）。
pub struct AccountStore {
    /// 落盘路径。
    path: PathBuf,
    /// 账号表：账号 id → 账号。
    accounts: BTreeMap<String, Account>,
    /// 共享网络表：网络 id → 网络。
    networks: BTreeMap<String, Network>,
    /// 会话表：`sha256(token)` → 会话。
    sessions: BTreeMap<String, Session>,
    /// 一次性 nonce（只在内存里：重启后旧 nonce 自然作废）。
    nonces: Mutex<HashMap<String, NonceEntry>>,
    /// 待注册用户的盐（只在内存里）。
    pending: Mutex<HashMap<String, PendingSalt>>,
    /// 上次落盘的时间（会合每 500ms 报一次到，不能每次都写盘）。
    last_save: Mutex<Option<SystemTime>>,
}

impl AccountStore {
    /// 读库。文件不存在 → 空库；文件坏了 → 改名成 `.corrupt` 并从空库继续。
    pub fn load(path: &Path) -> io::Result<Self> {
        let store = AccountStore {
            path: path.to_path_buf(),
            accounts: BTreeMap::new(),
            networks: BTreeMap::new(),
            sessions: BTreeMap::new(),
            nonces: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            last_save: Mutex::new(None),
        };
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(store),
            Err(e) => return Err(e),
        };
        match serde_json::from_slice::<AccountDoc>(&bytes) {
            Ok(doc) => {
                let mut store = store;
                store.accounts = doc.accounts;
                store.networks = doc.networks;
                store.sessions = doc.sessions;
                Ok(store)
            }
            Err(e) => {
                // 文件坏了：留证据，从空库继续。
                let corrupt = corrupt_path(path);
                tracing::warn!(
                    "账号库 {} 解析失败（{e}），改名成 {} 后从空库继续",
                    path.display(),
                    corrupt.display()
                );
                let _ = std::fs::rename(path, &corrupt);
                Ok(store)
            }
        }
    }

    /// 落盘（原子写：临时文件 + rename）。
    pub fn save(&self) -> io::Result<()> {
        let doc = AccountDoc {
            accounts: self.accounts.clone(),
            networks: self.networks.clone(),
            sessions: self.sessions.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&doc).map_err(|e| {
            io::Error::new(io::ErrorKind::InvalidData, format!("账号库序列化失败：{e}"))
        })?;
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let tmp = tmp_path(&self.path);
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, &self.path)?;
        if let Ok(mut last) = self.last_save.lock() {
            *last = Some(SystemTime::now());
        }
        Ok(())
    }

    /// 注册一个账号（**用密码**）。
    ///
    /// 客户端自助注册：用户名 + 密码，服务端建账号并绑定第一台设备。
    /// 用户名大小写不敏感唯一；重名返回 [`ApiError`]（409）。
    pub fn register(
        &mut self,
        username: &str,
        password: &str,
        device_name: &str,
        device_code: &str,
        known_device_id: &str,
    ) -> Result<LoginResult, ApiError> {
        let username = username.trim();
        if username.is_empty() {
            return Err(ApiError::bad_request("用户名不能为空"));
        }
        if password.is_empty() {
            return Err(ApiError::bad_request("密码不能为空"));
        }
        if self.find_account(username).is_some() {
            return Err(ApiError::conflict("用户名已被占用"));
        }
        // 用客户端在 `/api/salt` 拿到的盐（没有就现编一个）。
        let salt = match self.pending_salt_of(username) {
            Some(salt) => salt,
            None => random_bytes(SALT_LEN).to_vec(),
        };
        let derived = pbkdf2(password.as_bytes(), &salt);
        self.create_account(
            username,
            &derived,
            &salt,
            device_name,
            device_code,
            known_device_id,
        )
    }

    /// 用密码登录（**用密码**）。
    ///
    /// 密码算出的 `derived` 与库里存的不一样 → 401（不告诉调用方是用户不存在还是密码错）。
    pub fn login(
        &mut self,
        username: &str,
        password: &str,
        device_name: &str,
        device_code: &str,
        known_device_id: &str,
    ) -> Result<LoginResult, ApiError> {
        let username = username.trim();
        let account = self
            .find_account(username)
            .ok_or_else(|| ApiError::unauthorized("用户名或密码不对"))?;
        let salt =
            hex::decode(&account.salt).map_err(|_| ApiError::unauthorized("用户名或密码不对"))?;
        let derived = pbkdf2(password.as_bytes(), &salt);
        if !ct_eq_hex(&account.password_hash, &derived) {
            return Err(ApiError::unauthorized("用户名或密码不对"));
        }
        let account_id = account.id.clone();
        let result = self.bind_device(&account_id, device_name, device_code, known_device_id);
        self.save()?;
        Ok(result)
    }

    /// 注册一个账号（**用客户端给的 `derived`**）。
    ///
    /// 这是账号 API 走的路：注册时服务端还不知道密码，客户端把
    /// `derived = PBKDF2(password, salt)` 一并发过来（**密码本身不上网**），
    /// 证明由 [`AccountStore::verify_proof_with`] 单独校验。
    pub fn register_with_derived(
        &mut self,
        username: &str,
        derived: &[u8],
        device_name: &str,
        device_code: &str,
        known_device_id: &str,
    ) -> Result<LoginResult, ApiError> {
        let username = username.trim();
        if username.is_empty() {
            return Err(ApiError::bad_request("用户名不能为空"));
        }
        if self.find_account(username).is_some() {
            return Err(ApiError::conflict("用户名已被占用"));
        }
        let salt = self
            .pending_salt_of(username)
            .ok_or_else(|| ApiError::bad_request("先调用 /api/salt 拿盐"))?;
        self.create_account(
            username,
            derived,
            &salt,
            device_name,
            device_code,
            known_device_id,
        )
    }

    /// 证明验过之后的登录：绑定设备 + 发令牌。
    ///
    /// 调用前必须已经用 [`AccountStore::verify_proof`] 验过证明。
    pub fn login_verified(
        &mut self,
        username: &str,
        device_name: &str,
        device_code: &str,
        known_device_id: &str,
    ) -> Result<LoginResult, ApiError> {
        let username = username.trim();
        let account = self
            .find_account(username)
            .ok_or_else(|| ApiError::unauthorized("用户名或密码不对"))?;
        let account_id = account.id.clone();
        let result = self.bind_device(&account_id, device_name, device_code, known_device_id);
        self.save()?;
        Ok(result)
    }

    /// 发放一次性 nonce（`GET /api/salt`）。
    ///
    /// 账号已存在 → 盐是账号自己的盐，动作是 `login`；
    /// 账号不存在 → 现编一个盐（**记在 pending 里**，注册时要存同一个盐），动作是 `register`。
    pub fn issue_nonce(&mut self, username: &str) -> Result<NonceGrant, ApiError> {
        let username = username.trim();
        if username.is_empty() {
            return Err(ApiError::bad_request("用户名不能为空"));
        }
        let now = SystemTime::now();
        let expiry = now + NONCE_TTL;
        let (salt, action) = match self.find_account(username) {
            Some(account) => (hex::decode(&account.salt).unwrap_or_default(), ACTION_LOGIN),
            None => {
                let salt = self
                    .pending_salt_of(username)
                    .unwrap_or_else(|| random_bytes(SALT_LEN).to_vec());
                (salt, ACTION_REGISTER)
            }
        };
        // pending 里的盐在有效期内保持不变：客户端拿着 /api/salt 给的盐算出来的
        // derived，注册时服务端存的盐必须就是它。
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(
                username.to_lowercase(),
                PendingSalt {
                    salt: salt.clone(),
                    expiry,
                },
            );
        }
        let nonce = random_hex(NONCE_LEN);
        if let Ok(mut nonces) = self.nonces.lock() {
            nonces.insert(
                nonce.clone(),
                NonceEntry {
                    username_lower: username.to_lowercase(),
                    action: action.to_string(),
                    salt: salt.clone(),
                    expiry,
                },
            );
        }
        Ok(NonceGrant {
            nonce,
            salt: hex::encode(&salt),
            action: action.to_string(),
        })
    }

    /// 校验证明（用账号里存的 `derived`）。
    ///
    /// `nonce` 传空串表示「该用户名下还没用过的 nonce 里逐个试」
    /// （客户端没把 nonce 发过来时的兜底）。
    pub fn verify_proof(
        &self,
        username: &str,
        salt: &[u8],
        nonce: &str,
        action: &str,
        proof: &[u8],
    ) -> Result<(), ApiError> {
        let username = username.trim();
        let account = self
            .find_account(username)
            .ok_or_else(|| ApiError::unauthorized("用户名或密码不对"))?;
        let derived = hex::decode(&account.password_hash)
            .map_err(|_| ApiError::unauthorized("用户名或密码不对"))?;
        if !salt.is_empty() {
            let account_salt = hex::decode(&account.salt).unwrap_or_default();
            if !ct_eq(&account_salt, salt) {
                return Err(ApiError::bad_request("盐对不上"));
            }
        }
        self.verify_proof_inner(username, salt, nonce, action, proof, &derived)
    }

    /// 校验证明（用客户端给的 `derived`）—— 注册时账号还不存在，只能这样。
    pub fn verify_proof_with(
        &self,
        username: &str,
        derived: &[u8],
        salt: &[u8],
        nonce: &str,
        action: &str,
        proof: &[u8],
    ) -> Result<(), ApiError> {
        let username = username.trim();
        self.verify_proof_inner(username, salt, nonce, action, proof, derived)
    }

    /// 设备列表（`GET /api/devices`）。
    pub fn devices(&self, token: &str) -> Result<Vec<DeviceView>, ApiError> {
        let session = self
            .session_of(token)
            .ok_or_else(|| ApiError::unauthorized("令牌无效"))?;
        let account = self
            .accounts
            .get(&session.account_id)
            .ok_or_else(|| ApiError::unauthorized("令牌无效"))?;
        let now = SystemTime::now();
        Ok(account
            .devices
            .values()
            .map(|device| DeviceView {
                id: device.id.clone(),
                name: device.name.clone(),
                last_seen: device.last_seen.clone(),
                online: is_online(&device.last_seen, now),
            })
            .collect())
    }

    /// 改设备名（`POST /api/rename`）。
    pub fn rename(&mut self, token: &str, device_id: &str, name: &str) -> Result<(), ApiError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(ApiError::bad_request("设备名不能为空"));
        }
        let session = self
            .session_of(token)
            .ok_or_else(|| ApiError::unauthorized("令牌无效"))?;
        let account_id = session.account_id.clone();
        let account = self
            .accounts
            .get_mut(&account_id)
            .ok_or_else(|| ApiError::unauthorized("令牌无效"))?;
        let device = account
            .devices
            .get_mut(device_id)
            .ok_or_else(|| ApiError::not_found("没有这台设备"))?;
        device.name = name.to_string();
        self.save()?;
        Ok(())
    }

    /// 移除设备（`POST /api/remove`）—— 凭据立即失效，这台设备的令牌也一起作废。
    pub fn remove(&mut self, token: &str, device_id: &str) -> Result<(), ApiError> {
        let session = self
            .session_of(token)
            .ok_or_else(|| ApiError::unauthorized("令牌无效"))?;
        let account_id = session.account_id.clone();
        let account = self
            .accounts
            .get_mut(&account_id)
            .ok_or_else(|| ApiError::unauthorized("令牌无效"))?;
        if account.devices.remove(device_id).is_none() {
            return Err(ApiError::not_found("没有这台设备"));
        }
        self.sessions
            .retain(|_, s| !(s.account_id == account_id && s.device_id == device_id));
        self.save()?;
        Ok(())
    }

    /// 注销（`POST /api/logout`）—— 令牌作废。
    pub fn logout(&mut self, token: &str) -> Result<(), ApiError> {
        let hash = token_hash(token);
        if self.sessions.remove(&hash).is_none() {
            return Err(ApiError::unauthorized("令牌无效"));
        }
        self.save()?;
        Ok(())
    }

    /// 按用户名查账号（大小写不敏感）。
    pub fn account_by_username(&self, username: &str) -> Option<&Account> {
        self.find_account(username)
    }

    // ── 共享网络 ────────────────────────────────────────────────────────

    /// 创建一个共享网络（当前登录的账号是创建者）。
    pub fn create_network(&mut self, token: &str, name: &str) -> Result<NetworkView, ApiError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(ApiError::bad_request("网络名不能为空"));
        }
        if name.chars().count() > 64 {
            return Err(ApiError::bad_request("网络名太长（最多 64 个字）"));
        }
        // **只拿账号 id**（不持引用）：后面要改网络表。
        let account_id = self.account_of_token(token)?.id.clone();
        let room_key = random_hex(KEY_LEN);
        let id = format!("net.{}", random_hex(8));
        let room_id = derive_room_id_for(&room_key, &id);
        let network = Network {
            id: id.clone(),
            name: name.to_string(),
            room_key: room_key.clone(),
            room_id: room_id.clone(),
            join_key: random_hex(KEY_LEN),
            owner: account_id.clone(),
            members: BTreeMap::from([(account_id.clone(), "owner".to_string())]),
            created_at: now_rfc3339(),
        };
        self.networks.insert(id.clone(), network);
        self.save()?;
        self.network_view(&id, &account_id)
    }

    /// 我加入的共享网络。
    pub fn list_networks(&self, token: &str) -> Result<Vec<NetworkView>, ApiError> {
        let account = self.account_of_token(token)?;
        let mut out: Vec<NetworkView> = self
            .networks
            .values()
            .filter(|network| network.members.contains_key(&account.id))
            .map(|network| self.network_view_of(network, &account.id))
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// 用**加入口令**加入一个网络。
    pub fn join_network(&mut self, token: &str, join_key: &str) -> Result<NetworkView, ApiError> {
        let account_id = self.account_of_token(token)?.id.clone();
        let key = join_key.trim();
        if key.is_empty() {
            return Err(ApiError::bad_request("加入口令不能为空"));
        }
        let id = self
            .networks
            .values()
            .find(|network| ct_eq(network.join_key.as_bytes(), key.as_bytes()))
            .map(|network| network.id.clone())
            .ok_or_else(|| ApiError::not_found("没有这个网络（加入口令不对）"))?;
        let network = self
            .networks
            .get_mut(&id)
            .ok_or_else(|| ApiError::not_found("没有这个网络"))?;
        network
            .members
            .insert(account_id.clone(), "member".to_string());
        self.save()?;
        self.network_view(&id, &account_id)
    }

    /// 退出一个网络（成员才能退；创建者要先解散）。
    pub fn leave_network(&mut self, token: &str, network_id: &str) -> Result<(), ApiError> {
        let account_id = self.account_of_token(token)?.id.clone();
        let network = self
            .networks
            .get_mut(network_id)
            .ok_or_else(|| ApiError::not_found("没有这个网络"))?;
        if network.owner == account_id {
            return Err(ApiError::conflict("创建者要先解散这个网络"));
        }
        network.members.remove(&account_id);
        if network.members.is_empty() {
            self.networks.remove(network_id);
        }
        self.save()?;
        Ok(())
    }

    /// 解散一个网络（**只有创建者**能解散）。
    pub fn delete_network(&mut self, token: &str, network_id: &str) -> Result<(), ApiError> {
        let account_id = self.account_of_token(token)?.id.clone();
        let network = self
            .networks
            .get(network_id)
            .ok_or_else(|| ApiError::not_found("没有这个网络"))?;
        if network.owner != account_id {
            return Err(ApiError::conflict("只有创建者能解散这个网络"));
        }
        self.networks.remove(network_id);
        self.save()?;
        Ok(())
    }

    /// 一个网络里的**所有设备**（所有成员的）。
    pub fn network_devices(
        &self,
        token: &str,
        network_id: &str,
    ) -> Result<Vec<DeviceView>, ApiError> {
        let account_id = self.account_of_token(token)?.id.clone();
        let network = self
            .networks
            .get(network_id)
            .ok_or_else(|| ApiError::not_found("没有这个网络"))?;
        if !network.members.contains_key(&account_id) {
            return Err(ApiError::conflict("你不是这个网络的成员"));
        }
        let mut out = Vec::new();
        for member_id in network.members.keys() {
            let Some(member) = self.accounts.get(member_id) else {
                continue;
            };
            for device in member.devices.values() {
                out.push(DeviceView {
                    id: device.id.clone(),
                    name: device.name.clone(),
                    last_seen: device.last_seen.clone(),
                    online: is_online(&device.last_seen, SystemTime::now()),
                });
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// 网络的视图（成员视角）。
    fn network_view(&self, network_id: &str, account_id: &str) -> Result<NetworkView, ApiError> {
        let network = self
            .networks
            .get(network_id)
            .ok_or_else(|| ApiError::not_found("没有这个网络"))?;
        Ok(self.network_view_of(network, account_id))
    }

    /// 网络的视图（成员视角）。
    fn network_view_of(&self, network: &Network, account_id: &str) -> NetworkView {
        let role = network
            .members
            .get(account_id)
            .cloned()
            .unwrap_or_else(|| "member".to_string());
        let device_count = network
            .members
            .keys()
            .filter_map(|id| self.accounts.get(id))
            .map(|account| account.devices.len())
            .sum();
        NetworkView {
            id: network.id.clone(),
            name: network.name.clone(),
            role,
            member_count: network.members.len(),
            device_count,
            join_key: network.join_key.clone(),
            room_key: network.room_key.clone(),
            room_id: network.room_id.clone(),
        }
    }

    /// 这个网络是不是当前账号创建的（`Err` = 不是成员 / 没有这个网络）。
    pub fn network_owner_of(&self, token: &str, network_id: &str) -> Result<bool, ApiError> {
        let account = self.account_of_token(token)?;
        let network = self
            .networks
            .get(network_id)
            .ok_or_else(|| ApiError::not_found("没有这个网络"))?;
        if !network.members.contains_key(&account.id) {
            return Err(ApiError::conflict("你不是这个网络的成员"));
        }
        Ok(network.owner == account.id)
    }

    /// 按房间号查**账号们**（个人房间一个；共享网络里是所有成员）。
    ///
    /// 会合层用它：共享网络里一个房间有多个账号，设备凭据要在**所有成员**里找。
    pub fn accounts_of_room(&self, room_id: &str) -> Vec<&Account> {
        // 个人房间：一个账号。
        for account in self.accounts.values() {
            for candidate in room_id_variants(account) {
                if ct_eq(candidate.as_bytes(), room_id.as_bytes()) {
                    return vec![account];
                }
            }
        }
        // 共享网络：所有成员。
        let Some(network) = self.network_of_room(room_id) else {
            return Vec::new();
        };
        network
            .members
            .keys()
            .filter_map(|id| self.accounts.get(id))
            .collect()
    }

    /// 按房间号查**网络**（共享网络）。
    pub fn network_of_room(&self, room_id: &str) -> Option<&Network> {
        self.networks.values().find(|network| {
            ct_eq(network.room_id.as_bytes(), room_id.as_bytes())
                || ct_eq(
                    derive_room_id_for(&network.room_key, &network.id).as_bytes(),
                    room_id.as_bytes(),
                )
        })
    }

    /// 房间存在吗（个人房间或共享网络）。
    pub fn room_exists(&self, room_id: &str) -> bool {
        self.network_of_room(room_id).is_some() || self.account_of_room(room_id).is_some()
    }

    /// 房间里的**某台设备**属于哪个账号（共享网络里要跨成员找）。
    pub fn account_of_device_in_room(&self, room_id: &str, device_id: &str) -> Option<&Account> {
        self.accounts_of_room(room_id)
            .into_iter()
            .find(|account| account.devices.contains_key(device_id))
    }

    /// 按房间号查账号 —— **会合层（`/R4`）用它**。
    ///
    /// 除了库里记着的 `room_id`，还接受几种**等价的派生写法**
    /// （见 [`room_id_variants`]）：客户端与服务端各写一套派生是这里最容易出错的地方，
    /// 宁可多认几种，也不要让两台设备互相看不见。
    pub fn account_of_room(&self, room_id: &str) -> Option<&Account> {
        for account in self.accounts.values() {
            for candidate in room_id_variants(account) {
                if ct_eq(candidate.as_bytes(), room_id.as_bytes()) {
                    return Some(account);
                }
            }
        }
        None
    }

    /// 设备凭据对不对 —— **会合层（`/R5` 的旧写法）用它**。
    ///
    /// 房间号是 HMAC 派生的，拿到房间号就能进房间；所以每台设备还要有**自己的凭据**，
    /// 冒名者拿不到就进不来。
    pub fn device_credential_ok(
        &self,
        account: &Account,
        device_id: &str,
        credential: &[u8],
    ) -> bool {
        let Some(device) = account.devices.get(device_id) else {
            return false;
        };
        let Ok(stored) = hex::decode(&device.credential) else {
            return false;
        };
        ct_eq(&stored, credential)
    }

    /// 这台设备的凭据（**会合层 v5 用它**：服务端拿它算挑战应答的证明）。
    ///
    /// **凭据只留在服务端**：客户端那边只送证明（`HMAC(凭据, 随机数…)`），
    /// 服务端用这里取出的凭据算一遍同样的值来比对 —— 凭据本身不上网。
    ///
    /// `None` = 账号里没有这台设备（或凭据存坏了）。
    pub fn device_credential_of(&self, account: &Account, device_id: &str) -> Option<Vec<u8>> {
        let device = account.devices.get(device_id)?;
        hex::decode(&device.credential).ok()
    }

    /// 会合层在 `/R4` 验过凭据之后调用：更新设备的 `last_seen`。
    ///
    /// 落盘按 5 秒节流 —— 会合每 500ms 报一次到，不能每次都写盘。
    pub fn mark_seen(&mut self, room_id: &str, device_id: &str) -> Result<(), ApiError> {
        // **共享网络里一个房间有多个账号** → 先找到「有这台设备」的那个账号。
        let account_id = self
            .account_of_device_in_room(room_id, device_id)
            .map(|a| a.id.clone())
            .ok_or_else(|| ApiError::not_found("没有这个房间或设备"))?;
        let account = self
            .accounts
            .get_mut(&account_id)
            .ok_or_else(|| ApiError::not_found("没有这个房间"))?;
        let device = account
            .devices
            .get_mut(device_id)
            .ok_or_else(|| ApiError::not_found("没有这台设备"))?;
        device.last_seen = now_rfc3339();
        self.save_throttled()?;
        Ok(())
    }

    // —— 内部 ——

    /// 校验证明的真正实现。
    fn verify_proof_inner(
        &self,
        username: &str,
        salt: &[u8],
        nonce: &str,
        action: &str,
        proof: &[u8],
        derived: &[u8],
    ) -> Result<(), ApiError> {
        let candidates: Vec<String> = if nonce.is_empty() {
            // 客户端没把 nonce 发过来：在该用户名下还没用过的 nonce 里逐个试。
            let lower = username.to_lowercase();
            let mut list: Vec<(SystemTime, String)> = Vec::new();
            if let Ok(nonces) = self.nonces.lock() {
                for (nonce, entry) in nonces.iter() {
                    if entry.username_lower == lower
                        && entry.action == action
                        && entry.expiry > SystemTime::now()
                    {
                        list.push((entry.expiry, nonce.clone()));
                    }
                }
            }
            list.sort();
            list.dedup();
            list.into_iter().map(|(_, n)| n).collect()
        } else {
            vec![nonce.to_string()]
        };
        if candidates.is_empty() {
            return Err(ApiError::bad_request("nonce 无效或已过期"));
        }
        let mut last_err = ApiError::unauthorized("证明不对");
        for candidate in candidates {
            match self.check_one_nonce(username, salt, &candidate, action, proof, derived) {
                Ok(()) => return Ok(()),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    /// 用一个具体的 nonce 校验证明；成功就把 nonce 作废（**一次性**）。
    fn check_one_nonce(
        &self,
        username: &str,
        salt: &[u8],
        nonce: &str,
        action: &str,
        proof: &[u8],
        derived: &[u8],
    ) -> Result<(), ApiError> {
        let entry = {
            let nonces = self
                .nonces
                .lock()
                .map_err(|_| ApiError::internal("nonce 表坏了"))?;
            nonces.get(nonce).cloned()
        };
        let Some(entry) = entry else {
            return Err(ApiError::bad_request("nonce 无效或已过期"));
        };
        if entry.expiry <= SystemTime::now() {
            if let Ok(mut nonces) = self.nonces.lock() {
                nonces.remove(nonce);
            }
            return Err(ApiError::bad_request("nonce 无效或已过期"));
        }
        if entry.username_lower != username.to_lowercase() {
            return Err(ApiError::bad_request("nonce 与用户名对不上"));
        }
        if entry.action != action {
            return Err(ApiError::bad_request("nonce 与操作对不上"));
        }
        if !salt.is_empty() && !entry.salt.is_empty() && !ct_eq(&entry.salt, salt) {
            return Err(ApiError::bad_request("盐对不上"));
        }
        let expected = auth_proof(derived, nonce, username, action);
        if !ct_eq(&expected, proof) {
            return Err(ApiError::unauthorized("证明不对"));
        }
        // 过了就把 nonce 作废：一次性。
        if let Ok(mut nonces) = self.nonces.lock() {
            nonces.remove(nonce);
        }
        Ok(())
    }

    /// 建账号（盐与 `derived` 都已确定）。
    fn create_account(
        &mut self,
        username: &str,
        derived: &[u8],
        salt: &[u8],
        device_name: &str,
        device_code: &str,
        known_device_id: &str,
    ) -> Result<LoginResult, ApiError> {
        let account_id = format!("acct.{}", random_hex(ID_LEN));
        let room_key = random_hex(KEY_LEN);
        let now = now_rfc3339();
        let account = Account {
            id: account_id.clone(),
            username: username.to_string(),
            username_lower: username.to_lowercase(),
            password_hash: hex::encode(derived),
            salt: hex::encode(salt),
            room_id: derive_room_id_for(&room_key, &account_id),
            room_key: room_key.clone(),
            created_at: now.clone(),
            devices: BTreeMap::new(),
        };
        self.accounts.insert(account_id.clone(), account);
        let result = self.bind_device(&account_id, device_name, device_code, known_device_id);
        self.save()?;
        Ok(result)
    }

    /// 绑定设备 + 发令牌。
    ///
    /// 同名设备**复用**（换设备 id 会让虚拟 IP 也变，客户端重启一次换一次 IP 就乱套了）。
    fn bind_device(
        &mut self,
        account_id: &str,
        device_name: &str,
        device_code: &str,
        known_device_id: &str,
    ) -> LoginResult {
        let now = now_rfc3339();
        let name = device_name.trim();
        let code = device_code.trim();
        let account = self
            .accounts
            .get_mut(account_id)
            .expect("账号刚建好，不会没有");
        // **身份按两个线索认**（第一个命中就复用那个设备）：
        //
        // 1. **设备编码**：最可靠 —— 同一台机器永远是同一个编码（名字改了也不变）。
        // 2. **客户端记得的设备 id**（`known_device_id`）：本地存着自己上次拿到的
        //    设备 id。靠它就能认出「还是我」→ 名字随便改，**设备 id 和虚拟 IP 不变**
        //    （设备 id 变了的话，中继会话键也会变 → 两端配不上 → 永远连不上）。
        //
        // **不做按名字的兼容**：名字是给人看的，随时会改；按名字认身份会让
        // 「改个名 = 换台设备」（新设备 id + 新虚拟 IP + 中继键对不上）。
        // 老客户端不带这两个线索 → 一律当新设备（协议本来就声明新旧不互通）。
        let known = known_device_id.trim();
        let existing = if !code.is_empty() {
            account
                .devices
                .iter()
                .find(|(_, d)| d.code == code)
                .map(|(id, _)| id.clone())
        } else {
            None
        }
        .or_else(|| {
            if known.is_empty() {
                None
            } else {
                account.devices.get(known).map(|_| known.to_string())
            }
        });
        let device_id = match existing {
            Some(id) => {
                if let Some(device) = account.devices.get_mut(&id) {
                    device.last_seen = now.clone();
                    // 名字跟着最新上报的走（用户改名了要跟上）。
                    if !name.is_empty() {
                        device.name = name.to_string();
                    }
                    // 旧设备第一次带编码来 → 把编码记上（下次就按编码认它了）。
                    if !code.is_empty() && device.code.is_empty() {
                        device.code = code.to_string();
                    }
                }
                id
            }
            None => {
                let id = format!("node.{}", random_hex(ID_LEN));
                let device = Device {
                    id: id.clone(),
                    code: code.to_string(),
                    name: name.to_string(),
                    credential: hex::encode(random_bytes(CREDENTIAL_LEN)),
                    bound_at: now.clone(),
                    last_seen: now.clone(),
                };
                account.devices.insert(id.clone(), device);
                id
            }
        };
        let credential = account
            .devices
            .get(&device_id)
            .map(|d| d.credential.clone())
            .unwrap_or_default();
        let username = account.username.clone();
        let room_key = account.room_key.clone();
        let token = self.issue_token(account_id, &device_id);
        // 我加入的共享网络（没有就是空的 —— 客户端用账号自己的房间）。
        let networks = self
            .networks
            .values()
            .filter(|network| network.members.contains_key(account_id))
            .map(|network| self.network_view_of(network, account_id))
            .collect();
        LoginResult {
            account_id: account_id.to_string(),
            username,
            token,
            room_key,
            device: DeviceCredential {
                id: device_id,
                credential,
                name: name.to_string(),
            },
            networks,
        }
    }

    /// 发一个会话令牌（明文只在这里出现一次）。
    fn issue_token(&mut self, account_id: &str, device_id: &str) -> String {
        let token = random_hex(TOKEN_LEN);
        let hash = token_hash(&token);
        self.sessions.insert(
            hash,
            Session {
                account_id: account_id.to_string(),
                device_id: device_id.to_string(),
                created_at: now_rfc3339(),
            },
        );
        token
    }

    /// 令牌 → 会话。
    fn session_of(&self, token: &str) -> Option<&Session> {
        self.sessions.get(&token_hash(token))
    }

    /// 令牌 → 账号（会话过期或令牌不对就是 `Err`）。
    pub fn account_of_token(&self, token: &str) -> Result<&Account, ApiError> {
        let session = self
            .session_of(token)
            .ok_or_else(|| ApiError::unauthorized("令牌不对或已过期"))?;
        self.accounts
            .get(&session.account_id)
            .ok_or_else(|| ApiError::unauthorized("令牌对应的账号不在了"))
    }

    /// 按用户名找账号（大小写不敏感）。
    fn find_account(&self, username: &str) -> Option<&Account> {
        let lower = username.trim().to_lowercase();
        self.accounts.values().find(|a| a.username_lower == lower)
    }

    /// 待注册用户的盐（有效期内保持不变）。
    ///
    /// 账号 API 用它算 `derived`（客户端把密码发过来时）或核对客户端用的盐。
    pub fn pending_salt_of(&self, username: &str) -> Option<Vec<u8>> {
        let lower = username.trim().to_lowercase();
        let pending = self.pending.lock().ok()?;
        let entry = pending.get(&lower)?;
        if entry.expiry <= SystemTime::now() {
            return None;
        }
        Some(entry.salt.clone())
    }

    /// 节流落盘（会合的 `/R4` 高频调用 `last_seen` 更新，不能每次都写盘）。
    fn save_throttled(&mut self) -> io::Result<()> {
        let now = SystemTime::now();
        if let Ok(last) = self.last_save.lock() {
            if let Some(last) = *last {
                if now.duration_since(last).unwrap_or_default() < Duration::from_secs(5) {
                    return Ok(());
                }
            }
        }
        self.save()
    }
}

/// 房间号的等价派生写法。
///
/// 库里记的 `room_id` 是**权威**那个（[`derive_room_id_for`]，与客户端
/// `meshlink_core::api::account::derive_room_id` 逐字节一致）。
/// 这里再列出几种**写法不同但语义相同**的派生，纯粹是为了兜住「客户端和服务端各写一套」的情况：
///
/// 1. 权威那个：`hex(HMAC-SHA256(room_key_bytes, "meshlink-room|" + account_id))`；
/// 2. `hex(HMAC-SHA256(room_id, "rendezvous")[..16])` —— 客户端 `ManagerConfig::room_id()`
///    会把上面那个再算一遍（它拿到的 `room` 已经是房间号了），**线上实际用的就是这一种**；
/// 3. `hex(HMAC-SHA256(room_key_hex, "rendezvous")[..16])` —— 只有房间密钥的那套（[`derive_room_id`]）；
/// 4. `hex(HMAC-SHA256(room_key_bytes, "rendezvous")[..16])` —— 同上但密钥取原始字节；
/// 5. `hex(HMAC-SHA256(room_key_hex, "meshlink-room|" + account_id))` —— 密钥取 hex 字符串。
///
/// 认得越多越不容易出现「两台设备互相看不见」这种查不出原因的问题；
/// 安全上没有代价：每一种都要拿到 `room_key`（或房间号）才算得出来，
/// 而会合的 `/R4` 还要另外验设备凭据。
fn room_id_variants(account: &Account) -> Vec<String> {
    let key_hex = account.room_key.as_bytes();
    let key_raw = hex::decode(&account.room_key).unwrap_or_default();
    let mut list = vec![account.room_id.clone()];
    list.push(room_id_of_secret(account.room_id.as_bytes()));
    list.push(derive_room_id(&account.room_key));
    list.push(room_id_of_secret(&key_raw));
    list.push(hex::encode(hmac_sha256(
        key_hex,
        &[b"meshlink-room|", account.id.as_bytes()],
    )));
    list
}

/// 由房间密钥 + 账号 id 派生房间号 —— **权威那套**。
///
/// 与客户端 `meshlink_core::api::account::derive_room_id`
/// （内部是 `auth::room_id_from_key`）**逐字节一致**：
///
/// ```text
/// room_id = hex(HMAC-SHA256(hex_decode(room_key), "meshlink-room|" + account_id))
/// ```
///
/// * `room_key` 是 32 字节随机数，以 hex 字符串下发，用之前**先 hex 解码**；
/// * 输出是 32 字节 HMAC 的**完整** hex（64 个字符），**不截断**；
/// * `account_id` 混在 HMAC 的消息里，所以两个账号即使用同一个 `room_key` 也不会撞房间。
///
/// 客户端那边（`crates/meshlink-core/src/api/account/tests.rs`）钉了同一个常量向量，
/// 两边对同一个常量。
pub fn derive_room_id_for(room_key_hex: &str, account_id: &str) -> String {
    let key = match hex::decode(room_key_hex) {
        Ok(key) => key,
        // 不是 hex 就按原始字节算（客户端也是这么兜底的），不能崩。
        Err(_) => room_key_hex.as_bytes().to_vec(),
    };
    hex::encode(hmac_sha256(
        &key,
        &[b"meshlink-room|", account_id.as_bytes()],
    ))
}

/// 只用房间密钥派生房间号（core 的 `auth::room_id` 那套）。
///
/// ```text
/// room_id = hex(HMAC-SHA256(room_key, "rendezvous")[..16])
/// ```
///
/// **不是权威那个**（权威的是 [`derive_room_id_for`]，它还要混 `account_id`）；
/// 留着是因为「只有房间密钥」时也得有个能算的地方（会合侧的老代码、测试）。
pub fn derive_room_id(room_key_hex: &str) -> String {
    room_id_of_secret(room_key_hex.as_bytes())
}

/// `meshlink_core::auth::room_id` 的算法（照抄）。
fn room_id_of_secret(secret: &[u8]) -> String {
    let digest = hmac_sha256(secret, &[b"rendezvous"]);
    hex::encode(&digest[..16])
}

/// 认证证明：`HMAC-SHA256(derived, "meshlink-auth|" + nonce + "|" + username + "|" + action)`。
pub fn auth_proof(derived: &[u8], nonce: &str, username: &str, action: &str) -> Vec<u8> {
    hmac_sha256(
        derived,
        &[
            AUTH_PREFIX.as_bytes(),
            nonce.as_bytes(),
            b"|",
            username.as_bytes(),
            b"|",
            action.as_bytes(),
        ],
    )
}

/// PBKDF2-HMAC-SHA256（自己实现，不引新依赖），迭代次数用 [`PBKDF2_ITERATIONS`]。
pub fn pbkdf2(password: &[u8], salt: &[u8]) -> Vec<u8> {
    pbkdf2_with(password, salt, PBKDF2_ITERATIONS)
}

/// PBKDF2-HMAC-SHA256，迭代次数自己给。
pub fn pbkdf2_with(password: &[u8], salt: &[u8], iterations: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(DERIVED_LEN);
    let mut block: u32 = 1;
    while out.len() < DERIVED_LEN {
        let mut mac = HmacSha256::new_from_slice(password).expect("HMAC 接受任意长度密钥");
        mac.update(salt);
        mac.update(&block.to_be_bytes());
        let mut u = mac.finalize().into_bytes();
        let mut acc = u;
        for _ in 1..iterations {
            let mut mac = HmacSha256::new_from_slice(password).expect("HMAC 接受任意长度密钥");
            mac.update(&u);
            u = mac.finalize().into_bytes();
            for (a, b) in acc.iter_mut().zip(u.iter()) {
                *a ^= *b;
            }
        }
        out.extend_from_slice(&acc);
        block += 1;
    }
    out.truncate(DERIVED_LEN);
    out
}

/// HMAC-SHA256（多段拼起来算）。
pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC 接受任意长度密钥");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().to_vec()
}

/// SHA-256。
pub fn sha256(data: &[u8]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize().to_vec()
}

/// 会话令牌的哈希（服务端只存它）。
fn token_hash(token: &str) -> String {
    hex::encode(sha256(token.as_bytes()))
}

/// 随机字节。
pub fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    buf
}

/// 随机字节的 hex。
pub fn random_hex(len: usize) -> String {
    hex::encode(random_bytes(len))
}

/// 定长比较（避免时序侧信道）。
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// 比较两个 hex 串（定长）。
fn ct_eq_hex(a_hex: &str, b: &[u8]) -> bool {
    match hex::decode(a_hex) {
        Ok(a) => ct_eq(&a, b),
        Err(_) => false,
    }
}

/// 设备是不是「在线」（最后露面在 30 秒内）。
fn is_online(last_seen: &str, now: SystemTime) -> bool {
    match parse_rfc3339(last_seen) {
        Some(t) => now
            .duration_since(t)
            .map(|d| d <= ONLINE_WINDOW)
            .unwrap_or(false),
        None => false,
    }
}

/// 当前时间（RFC3339，UTC，秒精度）。
pub fn now_rfc3339() -> String {
    format_rfc3339(SystemTime::now())
}

/// 把系统时间格式化成 RFC3339（UTC，形如 `2026-11-24T08:00:00Z`）。
pub fn format_rfc3339(t: SystemTime) -> String {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// 解析 RFC3339（UTC，形如 `2026-11-24T08:00:00Z`）。
pub fn parse_rfc3339(s: &str) -> Option<SystemTime> {
    let s = s.trim();
    if s.len() < 20 {
        return None;
    }
    let bytes = s.as_bytes();
    let num = |from: usize, to: usize| -> Option<i64> {
        std::str::from_utf8(&bytes[from..to])
            .ok()
            .and_then(|t| t.parse::<i64>().ok())
    };
    if bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    let year = num(0, 4)?;
    let month = num(5, 7)?;
    let day = num(8, 10)?;
    let hour = num(11, 13)?;
    let minute = num(14, 16)?;
    let second = num(17, 19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month as u32, day as u32);
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second;
    if secs < 0 {
        return None;
    }
    UNIX_EPOCH.checked_add(Duration::from_secs(secs as u64))
}

/// 天数 → 公历年月日（Howard Hinnant 的算法）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 公历年月日 → 天数（Howard Hinnant 的算法）。
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// 坏文件改名用的路径：`account.json` → `account.json.corrupt`。
fn corrupt_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".corrupt");
    PathBuf::from(name)
}

/// 临时文件路径：`account.json` → `account.json.tmp`。
fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".tmp");
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// 造一个临时账号库。
    fn store(dir: &TempDir) -> AccountStore {
        AccountStore::load(&dir.path().join("account.json")).expect("建库")
    }

    /// 走一遍「拿盐 → 算 derived → 算证明 → 校验」。
    fn proof_for(
        store: &mut AccountStore,
        username: &str,
        password: &str,
        action: &str,
    ) -> (String, Vec<u8>, Vec<u8>) {
        let grant = store.issue_nonce(username).expect("发 nonce");
        let salt = hex::decode(&grant.salt).expect("盐是 hex");
        let derived = pbkdf2(password.as_bytes(), &salt);
        let proof = auth_proof(&derived, &grant.nonce, username, action);
        (grant.nonce, derived, proof)
    }

    /// 共享网络：两个账号加入同一个网络后，在**同一个房间**里。
    #[test]
    fn 共享网络_让两个账号进同一个房间() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let alice = s
            .register("alice", "pw123", "甲", "code-a", "")
            .expect("注册");
        let bob = s
            .register("bob", "pw123", "乙", "code-b", "")
            .expect("注册");

        // alice 建一个网络。
        let network = s.create_network(&alice.token, "家里").expect("建网络");
        assert_eq!(network.name, "家里");
        assert_eq!(network.role, "owner");
        assert_eq!(network.member_count, 1);
        assert!(network.join_key.len() == 64, "加入口令要给客户端");
        assert_eq!(network.room_id.len(), 64);

        // bob 用加入口令加入。
        let joined = s
            .join_network(&bob.token, &network.join_key)
            .expect("加入网络");
        assert_eq!(joined.id, network.id);
        assert_eq!(joined.role, "member");
        assert_eq!(joined.member_count, 2);
        assert_eq!(joined.room_id, network.room_id, "同一个房间");

        // 两个人的房间号都算得出来（客户端就是靠 room_key 派生）。
        assert_eq!(
            derive_room_id_for(&network.room_key, &network.id),
            network.room_id
        );

        // **会合层能找到这个房间**（两个成员的设备凭据都能查出来）。
        assert!(s.room_exists(&network.room_id), "网络房间要存在");
        let accounts = s.accounts_of_room(&network.room_id);
        assert_eq!(accounts.len(), 2, "房间里有���个成员的账号");
        for account in &accounts {
            let device_id = account.devices.keys().next().expect("有设备");
            let credential = s.device_credential_of(account, device_id).expect("凭据在");
            assert!(!credential.is_empty());
        }
    }

    /// 加入口令不对 → 加不进去。
    #[test]
    fn 共享网络_口令不对_加不进去() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let alice = s
            .register("alice", "pw123", "甲", "code-a", "")
            .expect("注册");
        let bob = s
            .register("bob", "pw123", "乙", "code-b", "")
            .expect("注册");
        s.create_network(&alice.token, "家里").expect("建网络");

        assert!(s.join_network(&bob.token, "口令不对").is_err());
        // 加不进去 → 成员还是一个。
        assert_eq!(s.list_networks(&bob.token).expect("列网络").len(), 0);
    }

    /// 退出网络 → 不再是成员；创建者要先解散。
    #[test]
    fn 共享网络_退出与解散() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let alice = s
            .register("alice", "pw123", "甲", "code-a", "")
            .expect("注册");
        let bob = s
            .register("bob", "pw123", "乙", "code-b", "")
            .expect("注册");
        let network = s.create_network(&alice.token, "家里").expect("建网络");
        s.join_network(&bob.token, &network.join_key).expect("加入");

        // 成员能退出。
        s.leave_network(&bob.token, &network.id).expect("退出");
        assert_eq!(s.list_networks(&bob.token).expect("列网络").len(), 0);

        // 创建者不能直接退出（要先解散）。
        assert!(s.leave_network(&alice.token, &network.id).is_err());
        s.delete_network(&alice.token, &network.id).expect("解散");
        assert!(s.list_networks(&alice.token).expect("列网络").is_empty());
    }

    /// 网络里的设备列表：所有成员的设备都在里面。
    #[test]
    fn 共享网络_设备列表含所有成员() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let alice = s
            .register("alice", "pw123", "甲", "code-a", "")
            .expect("注册");
        let bob = s
            .register("bob", "pw123", "乙", "code-b", "")
            .expect("注册");
        let network = s.create_network(&alice.token, "家里").expect("建网络");
        s.join_network(&bob.token, &network.join_key).expect("加入");

        let devices = s
            .network_devices(&alice.token, &network.id)
            .expect("设备列表");
        assert_eq!(devices.len(), 2, "两个账号各一台设备");
        // 不是成员 → 看不到。
        let carol = s
            .register("carol", "pw123", "丙", "code-c", "")
            .expect("注册");
        assert!(s.network_devices(&carol.token, &network.id).is_err());
    }

    /// 登录结果里带着我加入的网络（客户端靠它选房间）。
    #[test]
    fn 登录结果里带着网络() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let alice = s
            .register("alice", "pw123", "甲", "code-a", "")
            .expect("注册");
        let network = s.create_network(&alice.token, "家里").expect("建网络");

        let login = s.login("alice", "pw123", "甲", "code-a", "").expect("登录");
        assert_eq!(login.networks.len(), 1);
        assert_eq!(login.networks[0].id, network.id);
        assert_eq!(login.networks[0].room_id, network.room_id);
    }

    #[test]
    fn 注册后能登录() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let reg = s
            .register("alice", "pw123", "客厅 PC", "code-a", "")
            .expect("注册");
        assert_eq!(reg.username, "alice");
        assert_eq!(reg.account_id.len(), "acct.".len() + 16);
        assert_eq!(reg.device.id.len(), "node.".len() + 16);
        assert_eq!(reg.room_key.len(), 64);
        assert_eq!(reg.token.len(), 64);

        let login = s
            .login("alice", "pw123", "客厅 PC", "code-a", "")
            .expect("登录");
        assert_eq!(login.account_id, reg.account_id);
        assert_eq!(login.device.id, reg.device.id);
        // 库里不存明文令牌
        let raw = std::fs::read_to_string(dir.path().join("account.json")).unwrap();
        assert!(!raw.contains(&reg.token), "明文令牌不能落盘");
        assert!(!raw.contains("pw123"), "密码不能落盘");
    }

    /// **同一个编码 = 同一台设备**，哪怕名字不一样。
    ///
    /// 身份由编码决定，名字只是显示：用户改了名、或两台机器碰巧同名，
    /// 都不该影响「这是哪台设备」。
    #[test]
    fn 同一个编码是同一台设备() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let first = s
            .register("alice", "pw123", "客厅 PC", "code-a", "")
            .expect("注册");
        let again = s
            .login("alice", "pw123", "书房本", "code-a", "")
            .expect("登录");

        assert_eq!(again.device.id, first.device.id, "同一个编码 → 同一台设备");
        assert_eq!(again.device.name, "书房本", "名字跟着最新的走");
        assert_eq!(
            s.devices(&first.token).unwrap().len(),
            1,
            "不该多出一台设备"
        );
    }

    /// **同名但编码不同 = 两台设备**。
    ///
    /// 以前按名字去重：同型号 Windows、同型号手机会互相顶号。
    #[test]
    fn 同名但编码不同是两台设备() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let first = s
            .register("alice", "pw123", "Xiaomi 14", "code-a", "")
            .expect("注册");
        let second = s
            .login("alice", "pw123", "Xiaomi 14", "code-b", "")
            .expect("登录");

        assert_ne!(second.device.id, first.device.id, "编码不同 → 两台设备");
        assert_eq!(s.devices(&first.token).unwrap().len(), 2);
    }

    /// **不带线索的客户端**（没有编码、也不记得设备 id）：当新设备。
    ///
    /// 不做按名字的兼容：名字是给人看的，随时会改；
    /// 按名字认身份会让「改个名 = 换台设备」（新设备 id + 新虚拟 IP +
    /// 中继会话键对不上 → 两端永远连不上）。
    #[test]
    fn 没有线索时是新设备() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let first = s
            .register("alice", "pw123", "客厅 PC", "", "")
            .expect("注册");
        let again = s.login("alice", "pw123", "客厅 PC", "", "").expect("登录");
        assert_ne!(
            again.device.id, first.device.id,
            "没有身份线索 → 另一台设备"
        );
        assert_eq!(s.devices(&first.token).unwrap().len(), 2);
    }

    /// **客户端记得自己的设备 id** → 换个名字登录，**还是同一台设备**。
    ///
    /// 这是「改名字不丢身份」的关键：设备 id 不变 → 虚拟 IP 不变 →
    /// 中继会话键不变 → 两端配得上。
    #[test]
    fn 记得设备_id_时改名字还是同一台设备() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let first = s
            .register("alice", "pw123", "客厅 PC", "code-a", "")
            .expect("注册");

        // 这次登录带了设备 id（本地记得的），名字换了。
        let again = s
            .login("alice", "pw123", "客厅书房", "code-a", &first.device.id)
            .expect("登录");

        assert_eq!(again.device.id, first.device.id, "设备 id 不能变");
        assert_eq!(again.device.name, "客厅书房", "名字跟着最新的走");
        assert_eq!(s.devices(&first.token).unwrap().len(), 1, "不该多出设备");
    }

    /// **只记得设备 id、没有编码**（第一次升级到带编码的客户端）→ 仍是同一台，
    /// 并把编码记上（下次就按编码认了）。
    #[test]
    fn 第一次带编码时认回旧设备并记下编码() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let first = s
            .register("alice", "pw123", "客厅 PC", "", "")
            .expect("注册");

        let again = s
            .login("alice", "pw123", "客厅 PC", "code-new", &first.device.id)
            .expect("登录");
        assert_eq!(again.device.id, first.device.id, "靠设备 id 认回同一台");
        assert_eq!(s.devices(&first.token).unwrap().len(), 1);

        // 编码已记下 → 以后只靠编码也能认回。
        let third = s
            .login("alice", "pw123", "客厅 PC", "code-new", "")
            .expect("登录");
        assert_eq!(third.device.id, first.device.id, "靠编码认回同一台");
    }

    #[test]
    fn 密码错了登不进去() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        s.register("alice", "pw123", "客厅 PC", "code-a", "")
            .unwrap();
        let err = s
            .login("alice", "pw456", "客厅 PC", "code-a", "")
            .unwrap_err();
        assert_eq!(err.status, 401);
    }

    #[test]
    fn 用户名大小写不敏感_重名不行() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        s.register("Alice", "pw123", "PC", "code-a", "").unwrap();
        // 大小写不同的同名注册要报错
        let err = s
            .register("alice", "pw123", "PC", "code-a", "")
            .unwrap_err();
        assert_eq!(err.status, 409);
        // 但登录认大小写
        assert!(s.login("ALICE", "pw123", "PC", "code-a", "").is_ok());
    }

    #[test]
    fn 证明对了才过_错了不行() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let (nonce, _derived, proof) = proof_for(&mut s, "alice", "pw123", ACTION_LOGIN);
        // 账号还不存在 → 证明失败
        assert!(s
            .verify_proof("alice", &[], &nonce, ACTION_LOGIN, &proof)
            .is_err());

        s.register("alice", "pw123", "PC", "code-a", "").unwrap();
        let grant = s.issue_nonce("alice").unwrap();
        let salt = hex::decode(&grant.salt).unwrap();
        let derived = pbkdf2(b"pw123", &salt);
        let good = auth_proof(&derived, &grant.nonce, "alice", ACTION_LOGIN);
        assert!(s
            .verify_proof("alice", &salt, &grant.nonce, ACTION_LOGIN, &good)
            .is_ok());
        // nonce 一次性：用过就废
        assert!(s
            .verify_proof("alice", &salt, &grant.nonce, ACTION_LOGIN, &good)
            .is_err());
    }

    #[test]
    fn 证明错了不行() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        s.register("alice", "pw123", "PC", "code-a", "").unwrap();
        let grant = s.issue_nonce("alice").unwrap();
        let salt = hex::decode(&grant.salt).unwrap();
        let bad = [0u8; 32];
        assert!(s
            .verify_proof("alice", &salt, &grant.nonce, ACTION_LOGIN, &bad)
            .is_err());
    }

    #[test]
    fn 过期_nonce_不行() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        s.register("alice", "pw123", "PC", "code-a", "").unwrap();
        let grant = s.issue_nonce("alice").unwrap();
        let salt = hex::decode(&grant.salt).unwrap();
        let derived = pbkdf2(b"pw123", &salt);
        let proof = auth_proof(&derived, &grant.nonce, "alice", ACTION_LOGIN);
        // 把 nonce 改成过期的
        {
            let mut nonces = s.nonces.lock().unwrap();
            let entry = nonces.get_mut(&grant.nonce).unwrap();
            entry.expiry = SystemTime::now() - Duration::from_secs(1);
        }
        assert!(s
            .verify_proof("alice", &salt, &grant.nonce, ACTION_LOGIN, &proof)
            .is_err());
    }

    #[test]
    fn 注册证明走_derived_那条路() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let grant = s.issue_nonce("bob").unwrap();
        assert_eq!(grant.action, ACTION_REGISTER);
        let salt = hex::decode(&grant.salt).unwrap();
        let derived = pbkdf2(b"pw123", &salt);
        let proof = auth_proof(&derived, &grant.nonce, "bob", ACTION_REGISTER);
        s.verify_proof_with(
            "bob",
            &derived,
            &salt,
            &grant.nonce,
            ACTION_REGISTER,
            &proof,
        )
        .expect("证明应该过");
        let result = s
            .register_with_derived("bob", &derived, "书房本", "code-bob", "")
            .expect("注册");
        assert_eq!(result.username, "bob");
        // 之后能用密码登录（服务端存的 derived 就是客户端发来的那个）
        assert!(s.login("bob", "pw123", "书房本", "code-a", "").is_ok());
    }

    #[test]
    fn 令牌对才认_错了不认() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let reg = s.register("alice", "pw123", "PC", "code-a", "").unwrap();
        assert_eq!(s.devices(&reg.token).unwrap().len(), 1);
        assert!(s.devices("deadbeef").is_err());
    }

    #[test]
    fn 移除设备后凭据失效() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let reg = s.register("alice", "pw123", "PC", "code-a", "").unwrap();
        let account = s.find_account("alice").unwrap().clone();
        let credential = hex::decode(&reg.device.credential).unwrap();
        assert!(s.device_credential_ok(&account, &reg.device.id, &credential));
        s.remove(&reg.token, &reg.device.id).unwrap();
        let account = s.find_account("alice").unwrap();
        assert!(!s.device_credential_ok(account, &reg.device.id, &credential));
        // 令牌也跟着作废
        assert!(s.devices(&reg.token).is_err());
    }

    #[test]
    fn 注销后令牌失效() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let reg = s.register("alice", "pw123", "PC", "code-a", "").unwrap();
        s.logout(&reg.token).unwrap();
        assert!(s.devices(&reg.token).is_err());
    }

    #[test]
    fn 存盘再读回来一样() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("account.json");
        let reg = {
            let mut s = AccountStore::load(&path).unwrap();
            let reg = s
                .register("alice", "pw123", "客厅 PC", "code-a", "")
                .unwrap();
            s.save().unwrap();
            reg
        };
        let s2 = AccountStore::load(&path).unwrap();
        let account = s2.find_account("alice").expect("账号还在");
        assert_eq!(account.id, reg.account_id);
        assert_eq!(account.room_key, reg.room_key);
        assert_eq!(account.room_id.len(), 64);
        assert_eq!(account.devices.len(), 1);
        // 令牌还能用
        assert_eq!(s2.devices(&reg.token).unwrap().len(), 1);
    }

    #[test]
    fn 坏文件不崩_留_corrupt() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("account.json");
        std::fs::write(&path, b"{ this is not json").unwrap();
        let s = AccountStore::load(&path).expect("不能崩");
        assert!(s.find_account("alice").is_none());
        assert!(dir.path().join("account.json.corrupt").exists());
    }

    #[test]
    fn 文件不存在是空库() {
        let dir = TempDir::new().unwrap();
        let s = AccountStore::load(&dir.path().join("account.json")).unwrap();
        assert!(s.find_account("alice").is_none());
    }

    #[test]
    fn 房间号与_core_一致() {
        // core::auth::room_id 的算法：hex(HMAC-SHA256(secret, "rendezvous")[..16])
        // 这条向量是照着 core 的实现算出来的（见报告）。
        assert_eq!(
            room_id_of_secret(b"super-secret-room"),
            "2c3c272cae5919012d0fbec91450cf2f"
        );
        assert_eq!(derive_room_id("616263").len(), 32);
    }

    #[test]
    fn 房间号能反查账号() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let reg = s.register("alice", "pw123", "PC", "code-a", "").unwrap();
        let account = s.account_by_username("alice").expect("账号在").clone();
        // 库里记的就是权威那个
        assert_eq!(
            account.room_id,
            derive_room_id_for(&account.room_key, &account.id)
        );
        // 权威那个能查到
        let found = s.account_of_room(&account.room_id).expect("能查到");
        assert_eq!(found.id, reg.account_id);
        // 客户端 Manager 再算一遍的那个也能查到
        let doubled = room_id_of_secret(account.room_id.as_bytes());
        assert!(s.account_of_room(&doubled).is_some());
        // 只有房间密钥的那套也能查到
        assert!(s
            .account_of_room(&derive_room_id(&account.room_key))
            .is_some());
        // 查不到的就是查不到
        assert!(s.account_of_room("nope").is_none());
    }

    #[test]
    fn 设备改名与在线判定() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let reg = s
            .register("alice", "pw123", "客厅 PC", "code-a", "")
            .unwrap();
        s.rename(&reg.token, &reg.device.id, "卧室本").unwrap();
        let devices = s.devices(&reg.token).unwrap();
        assert_eq!(devices[0].name, "卧室本");
        assert!(devices[0].online, "刚绑定的设备算在线");
        assert!(!devices[0].last_seen.is_empty());
    }

    #[test]
    fn rfc3339_往返() {
        let t = UNIX_EPOCH + Duration::from_secs(1_763_000_000);
        let text = format_rfc3339(t);
        assert_eq!(text, "2025-11-13T02:13:20Z");
        assert_eq!(parse_rfc3339(&text), Some(t));
        assert_eq!(parse_rfc3339("garbage"), None);
    }

    #[test]
    fn 改名与移除都要令牌() {
        let dir = TempDir::new().unwrap();
        let mut s = store(&dir);
        let reg = s.register("alice", "pw123", "PC", "code-a", "").unwrap();
        assert!(s.rename("bogus", &reg.device.id, "x").is_err());
        assert!(s.remove("bogus", &reg.device.id).is_err());
        assert!(s.rename(&reg.token, "node.nope", "x").is_err());
    }
}
