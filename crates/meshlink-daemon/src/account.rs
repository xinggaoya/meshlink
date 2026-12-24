//! 账号：默认账号服务器地址、凭据存取、账号客户端的封装、设备列表合并。
//!
//! **账号是新的「分组单位」**：没有房间口令了 —— 同一个账号的设备在一个组里，
//! 组号由服务端下发的 `room_key` 与 `account_id` 派生（core 的
//! [`derive_room_id`]）。
//!
//! 这一层管四件事：
//!
//! 1. **默认账号 API 地址**（[`DEFAULT_ACCOUNT_API`]）与自建服务器地址的解析；
//! 2. **凭据存取**（`<数据目录>/account.json`，走 core 的
//!    [`load_account`] / [`save_account`] / [`clear_account`]）；
//! 3. **账号客户端**（core 的 [`AccountClient`]）的封装 —— 包成 trait 是为了
//!    单测：登录流程要能**不连真的账号服务器**就跑一遍；
//! 4. **设备列表的合并规则**（账号的全集 + 链路层的在线信息）。

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use meshlink_core::api::account::{
    account_path, clear_account, load_account, own_room_key_of, room_id_of, save_account,
    AccountClient, AccountDeviceView, AccountError, AccountFile, AccountNetwork, AccountSession,
};
use meshlink_core::api::{AccountInfo, Device};

/// 默认**账号 API** 地址（指向本机 `https://127.0.0.1:8443`，供本地开发）。
///
/// **账号 API 与会合服务器是两回事**：
///
/// * 账号 API：TCP + TLS，端口 [`DEFAULT_ACCOUNT_API_PORT`]（443）——
///   登录 / 注册 / 设备列表都在这儿；
/// * 会合服务器：UDP，端口 [`DEFAULT_RENDEZVOUS_PORT`]（7000）——
///   会合、打洞、虚拟 IP 都在这儿。
///
/// 默认的本地服务器把两者放在同一台机器上，所以账号 API 的**主机**就是会合服务器的
/// 主机（端口按约定取 7000）。
///
/// **想用自建服务器**：客户端 `meshlink login --server https://<host>:<port>`
/// （守护进程 CLI 是 `meshlinkd login --server …`），凭据按服务器存
/// （换服务器要重新登录）。
pub const DEFAULT_ACCOUNT_API: &str = "https://127.0.0.1:8443";

/// 账号 API 不写端口时的默认端口（HTTPS 443，域名反代走标准端口）。
pub const DEFAULT_ACCOUNT_API_PORT: u16 = 443;

/// 会合服务器的默认端口（账号 API 的主机 + 这个端口）。
pub const DEFAULT_RENDEZVOUS_PORT: u16 = 7000;

/// 设备名的最大长度（按字符计）。
pub const DEVICE_NAME_MAX_CHARS: usize = 32;

/// 机器标识的长度（节点 ID 的后 6 位十六进制）。
pub const MACHINE_TAG_LEN: usize = 6;

/// 登录还是注册。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginMode {
    /// 登录（账号必须已经存在）。
    Login,
    /// 注册（服务端建账号）。
    Register,
}

/// 登录请求（守护进程内部用的结构）。
#[derive(Debug, Clone)]
pub struct LoginRequest {
    /// 用户名。
    pub username: String,
    /// 密码（**只在内存里过一遍**，不落盘、不进日志）。
    pub password: String,
    /// 本机设备名（账号里的设备列表里显示的名字）。
    pub device_name: String,
    /// 账号服务器地址（`https://host:port`）；空 → 默认地址。
    pub server: Option<String>,
    /// 登录还是注册。
    pub mode: LoginMode,
    /// 进哪个**共享网络**（`None` / 空串 = 账号自己的房间；共享网络要显式点名）。
    pub network_id: Option<String>,
}

/// 账号服务（core 的 [`AccountClient`] 的抽象）。
///
/// **为什么要包一层**：登录流程要能单测（不连真的账号服务器），
/// 而「凭据存取」与「入网」又得分开测。真的那个是 [`CoreAccountService`]，
/// 测试里换成假的（[`FakeAccountService`]）。
#[async_trait]
pub trait AccountService: Send + Sync {
    /// 登录（账号必须已经存在）。
    async fn login(
        &self,
        username: &str,
        password: &str,
        device_name: &str,
    ) -> Result<AccountSession, AccountError>;

    /// 注册（服务端建账号）。
    async fn register(
        &self,
        username: &str,
        password: &str,
        device_name: &str,
    ) -> Result<AccountSession, AccountError>;

    /// 账号的设备列表（**全集**：含离线设备）。
    async fn devices(&self, token: &str) -> Result<Vec<AccountDeviceView>, AccountError>;

    /// **一个共享网络里所有成员的设备**。
    ///
    /// 在共享网络里，「有哪些设备」要看**整个网络**的
    /// （别的账号的设备也在里面）—— 只看本账号的会漏掉大半。
    async fn network_devices(
        &self,
        token: &str,
        network_id: &str,
    ) -> Result<Vec<AccountDeviceView>, AccountError>;

    /// 改设备名。
    async fn rename(&self, token: &str, device_id: &str, name: &str) -> Result<(), AccountError>;

    /// 把账号里的某台设备移除（凭据立即作废）。
    async fn remove(&self, token: &str, device_id: &str) -> Result<(), AccountError>;

    /// 注销（令牌作废）。
    async fn logout(&self, token: &str) -> Result<(), AccountError>;

    /// 我加入的共享网络。
    async fn networks(&self, token: &str) -> Result<Vec<AccountNetwork>, AccountError>;

    /// 创建一个共享网络。
    async fn create_network(&self, token: &str, name: &str)
        -> Result<AccountNetwork, AccountError>;

    /// 用加入口令加入一个共享网络。
    async fn join_network(
        &self,
        token: &str,
        join_key: &str,
    ) -> Result<AccountNetwork, AccountError>;

    /// 退出（或解散）一个共享网络。
    async fn leave_network(&self, token: &str, network_id: &str) -> Result<(), AccountError>;

    /// 服务器证书指纹（TOFU；写进凭据文件里）。
    fn tls_fingerprint(&self) -> String;
}

/// 账号服务的工厂（按服务器地址 + 数据目录造一个客户端）。
///
/// 守护进程持有它，测试里换成假的。
#[async_trait]
pub trait AccountServiceFactory: Send + Sync {
    /// 连账号服务器，造一个账号客户端。
    ///
    /// `dir` 是**数据目录**：证书指纹（TOFU）存在这儿。
    async fn create(
        &self,
        server: &str,
        dir: &Path,
    ) -> Result<Arc<dyn AccountService>, AccountError>;
}

/// core 的账号客户端（真的那个）。
pub struct CoreAccountService {
    /// core 的客户端（`register` / `login` 要 `&mut self`，所以用锁包着）。
    client: tokio::sync::Mutex<AccountClient>,
    /// 服务器证书指纹（TOFU；连上时就知道，不用再问客户端）。
    fingerprint: String,
}

impl CoreAccountService {
    /// 连账号服务器（`AccountClient::new_in`）。
    ///
    /// **用 `new_in` 而不是 `new`**：`new` 把证书指纹存在「未提权的默认目录」，
    /// 守护进程要用**自己的**数据目录（提权目录）。
    pub async fn connect(server: &str, dir: &Path) -> Result<Self, AccountError> {
        let client = AccountClient::new_in(server, dir).await?;
        let fingerprint = client.tls_fingerprint();
        Ok(Self {
            client: tokio::sync::Mutex::new(client),
            fingerprint,
        })
    }
}

#[async_trait]
impl AccountService for CoreAccountService {
    async fn login(
        &self,
        username: &str,
        password: &str,
        device_name: &str,
    ) -> Result<AccountSession, AccountError> {
        let mut client = self.client.lock().await;
        client.login(username, password, device_name).await
    }

    async fn register(
        &self,
        username: &str,
        password: &str,
        device_name: &str,
    ) -> Result<AccountSession, AccountError> {
        let mut client = self.client.lock().await;
        client.register(username, password, device_name).await
    }

    async fn devices(&self, token: &str) -> Result<Vec<AccountDeviceView>, AccountError> {
        let client = self.client.lock().await;
        client.devices(token).await
    }

    async fn network_devices(
        &self,
        token: &str,
        network_id: &str,
    ) -> Result<Vec<AccountDeviceView>, AccountError> {
        let client = self.client.lock().await;
        client.network_devices(token, network_id).await
    }

    async fn rename(&self, token: &str, device_id: &str, name: &str) -> Result<(), AccountError> {
        let client = self.client.lock().await;
        client.rename(token, device_id, name).await
    }

    async fn remove(&self, token: &str, device_id: &str) -> Result<(), AccountError> {
        let client = self.client.lock().await;
        client.remove(token, device_id).await
    }

    async fn logout(&self, token: &str) -> Result<(), AccountError> {
        let client = self.client.lock().await;
        client.logout(token).await
    }

    async fn networks(&self, token: &str) -> Result<Vec<AccountNetwork>, AccountError> {
        let client = self.client.lock().await;
        client.networks(token).await
    }

    async fn create_network(
        &self,
        token: &str,
        name: &str,
    ) -> Result<AccountNetwork, AccountError> {
        let client = self.client.lock().await;
        client.create_network(token, name).await
    }

    async fn join_network(
        &self,
        token: &str,
        join_key: &str,
    ) -> Result<AccountNetwork, AccountError> {
        let client = self.client.lock().await;
        client.join_network(token, join_key).await
    }

    async fn leave_network(&self, token: &str, network_id: &str) -> Result<(), AccountError> {
        let client = self.client.lock().await;
        client.leave_network(token, network_id).await
    }

    fn tls_fingerprint(&self) -> String {
        self.fingerprint.clone()
    }
}

/// 真的那个工厂（连真的账号服务器）。
pub struct CoreAccountFactory;

#[async_trait]
impl AccountServiceFactory for CoreAccountFactory {
    async fn create(
        &self,
        server: &str,
        dir: &Path,
    ) -> Result<Arc<dyn AccountService>, AccountError> {
        Ok(Arc::new(CoreAccountService::connect(server, dir).await?))
    }
}

/// 假的账号服务（**单测用**：不连网络，按预设回答）。
///
/// 放在正式代码里是因为守护进程的集成测试（`tests/`）要用它 ——
/// 集成测试只能用 crate 的公开 API。
#[doc(hidden)]
pub struct FakeAccountService {
    /// 登录 / 注册时返回的会话。
    session: std::sync::Mutex<Option<AccountSession>>,
    /// 设备列表。
    devices: std::sync::Mutex<Vec<AccountDeviceView>>,
    /// 登录 / 注册时报这个错（`None` = 成功）。
    failure: std::sync::Mutex<Option<String>>,
    /// 拉设备列表时报这个错（`None` = 成功）。
    device_failure: std::sync::Mutex<Option<String>>,
    /// 收到过的调用（测试用来断言「登录走的是 login 还是 register」）。
    calls: std::sync::Mutex<Vec<String>>,
    /// 共享网络列表。
    networks: std::sync::Mutex<Vec<AccountNetwork>>,
}

#[doc(hidden)]
impl FakeAccountService {
    /// 造一个假的账号服务。
    pub fn new(session: AccountSession) -> Self {
        Self {
            session: std::sync::Mutex::new(Some(session)),
            devices: std::sync::Mutex::new(Vec::new()),
            failure: std::sync::Mutex::new(None),
            device_failure: std::sync::Mutex::new(None),
            calls: std::sync::Mutex::new(Vec::new()),
            networks: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// 账号服务器连不上（登录 / 注册都报这个错）。
    pub fn fail_with(&self, message: &str) {
        *self.failure.lock().expect("锁中毒了") = Some(message.to_string());
    }

    /// **只有设备列表**拉不到（登录照常成功）——
    /// 用来测「账号服务器半死不活时，设备列表退回本地链路层」。
    pub fn fail_devices_with(&self, message: &str) {
        *self.device_failure.lock().expect("锁中毒了") = Some(message.to_string());
    }

    /// 设账号的设备列表。
    pub fn set_devices(&self, devices: Vec<AccountDeviceView>) {
        *self.devices.lock().expect("锁中毒了") = devices;
    }

    /// 收到过的调用（`"login"` / `"register"` / `"devices"` / `"logout"`）。
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("锁中毒了").clone()
    }

    /// 记一笔调用。
    fn record(&self, call: &str) {
        self.calls.lock().expect("锁中毒了").push(call.to_string());
    }

    /// 登录 / 注册的结果（按预设回答）。
    fn session_or_fail(&self) -> Result<AccountSession, AccountError> {
        if let Some(message) = self.failure.lock().expect("锁中毒了").clone() {
            return Err(AccountError::Network(message));
        }
        self.session
            .lock()
            .expect("锁中毒了")
            .clone()
            .ok_or_else(|| AccountError::Server("假的账号服务没有会话".to_string()))
    }
}

#[async_trait]
impl AccountService for FakeAccountService {
    async fn login(
        &self,
        username: &str,
        password: &str,
        device_name: &str,
    ) -> Result<AccountSession, AccountError> {
        self.record(&format!("login:{username}:{device_name}"));
        let _ = password;
        self.session_or_fail()
    }

    async fn register(
        &self,
        username: &str,
        password: &str,
        device_name: &str,
    ) -> Result<AccountSession, AccountError> {
        self.record(&format!("register:{username}:{device_name}"));
        let _ = password;
        self.session_or_fail()
    }

    async fn devices(&self, _token: &str) -> Result<Vec<AccountDeviceView>, AccountError> {
        self.record("devices");
        if let Some(message) = self.device_failure.lock().expect("锁中毒了").clone() {
            return Err(AccountError::Network(message));
        }
        Ok(self.devices.lock().expect("锁中毒了").clone())
    }

    async fn network_devices(
        &self,
        _token: &str,
        network_id: &str,
    ) -> Result<Vec<AccountDeviceView>, AccountError> {
        self.record(&format!("network_devices:{network_id}"));
        if let Some(message) = self.device_failure.lock().expect("锁中毒了").clone() {
            return Err(AccountError::Network(message));
        }
        Ok(self.devices.lock().expect("锁中毒了").clone())
    }

    async fn remove(&self, _token: &str, device_id: &str) -> Result<(), AccountError> {
        self.record(&format!("remove:{device_id}"));
        Ok(())
    }

    async fn rename(&self, _token: &str, device_id: &str, name: &str) -> Result<(), AccountError> {
        self.record(&format!("rename:{device_id}:{name}"));
        Ok(())
    }

    async fn logout(&self, _token: &str) -> Result<(), AccountError> {
        self.record("logout");
        Ok(())
    }

    async fn networks(&self, _token: &str) -> Result<Vec<AccountNetwork>, AccountError> {
        self.record("networks");
        Ok(self.networks.lock().expect("锁中毒了").clone())
    }

    async fn create_network(
        &self,
        _token: &str,
        name: &str,
    ) -> Result<AccountNetwork, AccountError> {
        self.record(&format!("create_network:{name}"));
        let network = AccountNetwork {
            id: "net.fake00000000".to_string(),
            name: name.to_string(),
            role: "owner".to_string(),
            member_count: 1,
            device_count: 1,
            join_key: "fake-join-key".to_string(),
            room_key: "fake-room-key".to_string(),
            room_id: "fake-room-id".to_string(),
        };
        self.networks
            .lock()
            .expect("锁中毒了")
            .push(network.clone());
        Ok(network)
    }

    async fn join_network(
        &self,
        _token: &str,
        join_key: &str,
    ) -> Result<AccountNetwork, AccountError> {
        self.record(&format!("join_network:{join_key}"));
        let network = AccountNetwork {
            id: "net.fake00000000".to_string(),
            name: "假网络".to_string(),
            role: "member".to_string(),
            member_count: 2,
            device_count: 2,
            join_key: join_key.to_string(),
            room_key: "fake-room-key".to_string(),
            room_id: "fake-room-id".to_string(),
        };
        self.networks
            .lock()
            .expect("锁中毒了")
            .push(network.clone());
        Ok(network)
    }

    async fn leave_network(&self, _token: &str, network_id: &str) -> Result<(), AccountError> {
        self.record(&format!("leave_network:{network_id}"));
        self.networks
            .lock()
            .expect("锁中毒了")
            .retain(|network| network.id != network_id);
        Ok(())
    }

    fn tls_fingerprint(&self) -> String {
        "fake-fingerprint".to_string()
    }
}

/// 假的账号服务工厂（**单测用**）。
#[doc(hidden)]
pub struct FakeAccountFactory {
    /// 造出来的服务（每次都返回同一个 —— 测试里好断言调用）。
    service: Arc<FakeAccountService>,
}

#[doc(hidden)]
impl FakeAccountFactory {
    /// 造一个假的工厂。
    pub fn new(service: Arc<FakeAccountService>) -> Self {
        Self { service }
    }
}

#[async_trait]
impl AccountServiceFactory for FakeAccountFactory {
    async fn create(
        &self,
        _server: &str,
        _dir: &Path,
    ) -> Result<Arc<dyn AccountService>, AccountError> {
        Ok(self.service.clone())
    }
}

/// 凭据文件路径（`<数据目录>/account.json`）。
pub fn account_file_path(dir: &Path) -> PathBuf {
    account_path(dir)
}

/// 读凭据（没有就是 `None`）。
pub fn load(dir: &Path) -> Result<Option<AccountFile>, AccountError> {
    load_account(dir)
}

/// 写凭据。
pub fn save(dir: &Path, file: &AccountFile) -> Result<(), AccountError> {
    save_account(dir, file)
}

/// 清凭据（注销时用）。
pub fn clear(dir: &Path) -> Result<(), AccountError> {
    clear_account(dir)
}

/// 组号（房间号）：**core 的 [`room_id_of`]**（**唯一的一份推导**）。
///
/// 以前这段逻辑在这个文件、安卓端的 `state.rs`、登录流程里**各写了一份**，
/// 安卓端那份还少了「共享网络」的分支 —— 于是两端进了不同的房间。
/// 现在只有 core 里的 [`room_id_of`] 一份，三个调用方都用它。
pub fn room_id(file: &AccountFile) -> String {
    room_id_of(file)
}

/// **账号自己房间的房间密钥**（兼容旧格式的凭据文件）。
///
/// 切进共享网络时 [`AccountFile::room_key`] 被换成网络的密钥，
/// 这一份**永远保留着** —— 没有它就切不回个人房间了。
pub fn own_room_key(file: &AccountFile) -> &str {
    own_room_key_of(file)
}

/// 状态里报给用户看的账号信息。
pub fn info(file: &AccountFile) -> AccountInfo {
    AccountInfo {
        account_id: file.account_id.clone(),
        username: file.username.clone(),
        device_id: file.device.id.clone(),
        device_name: file.device.name.clone(),
    }
}

/// 设备凭据的原始字节（**只留在本地**：会合报文里带的是拿它算出来的证明）。
pub fn credential_bytes(file: &AccountFile) -> Result<Vec<u8>, AccountError> {
    file.device.credential_bytes()
}

/// 账号 API 地址：空 → 默认地址；填了 → 用它（**自建服务器走的就是这条路**）。
pub fn resolve_server(raw: Option<&str>) -> Result<String, String> {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_ACCOUNT_API.to_string());
    }
    let trimmed = trimmed.trim_end_matches('/');
    if !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
        return Err(format!(
            "账号服务器地址要带协议（https://host:port）：{trimmed}"
        ));
    }
    if host_of(trimmed).is_err() {
        return Err(format!("账号服务器地址不合法：{trimmed}"));
    }
    Ok(trimmed.to_string())
}

/// 账号 API 地址里的主机（不含端口、不含协议）。
fn host_of(api_base: &str) -> Result<String, String> {
    let rest = api_base
        .strip_prefix("https://")
        .or_else(|| api_base.strip_prefix("http://"))
        .unwrap_or(api_base);
    let rest = rest.split('/').next().unwrap_or("");
    if rest.is_empty() {
        return Err(format!("账号服务器地址里没有主机：{api_base}"));
    }
    // IPv6 写成 `[::1]:8443`；裸的 `::1` 端口分不开，不支持。
    let host = if let Some(rest) = rest.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        match rest.rsplit_once(':') {
            Some((host, _port)) => host,
            None => rest,
        }
    };
    if host.is_empty() {
        return Err(format!("账号服务器地址里没有主机：{api_base}"));
    }
    Ok(host.to_string())
}

/// 会合服务器地址：账号 API 地址的**主机** + 默认端口（7000）。
///
/// 默认（本地）服务器把账号 API 与会合服务器放在同一台机器上，所以这么推。
///
/// **自建服务器**：端口得跟内置约定一致（会合 7000、账号 API 8443）。
/// 不一致的话要改这里（或让服务端在登录响应里下发会合地址 —— 见报告里的建议）。
pub fn rendezvous_addr(api_base: &str) -> Result<SocketAddr, String> {
    let host = host_of(api_base)?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, DEFAULT_RENDEZVOUS_PORT));
    }
    // 不是 IP（域名）→ 解析一次（会做一次 DNS 查询）。
    use std::net::ToSocketAddrs;
    (host.as_str(), DEFAULT_RENDEZVOUS_PORT)
        .to_socket_addrs()
        .map_err(|err| format!("解析会合服务器地址 {host} 失败：{err}"))?
        .next()
        .ok_or_else(|| format!("解析会合服务器地址 {host} 失败：没有地址"))
}

/// 设备名（**发给账号 API 的**）：就是别名本身，**不带机器编号**。
///
/// 编号是给服务端区分同名设备用的，**给人看不该带**（界面显示的也是剥掉编号的名字）。
///
/// **身份不再靠名字**（2026-11-24 定案）：服务端按「设备编码 → 客户端记得的设备 id」
/// 认设备，改名字不会丢身份；设备 id 与虚拟 IP 不变 → 中继会话键不变 → 不会连不上。
/// （之前靠「名字 + 编号」稳定身份，改个名就是另一台设备 —— 今天就栽在这。）
///
/// 别名本身仍作为 `/R5` 的 alias 上报 —— 链路上别的设备看到的也是你填的名字。
pub fn resolve_device_name(raw: &str, node_id: &str) -> String {
    resolve_alias(raw, node_id)
}

/// 本机的别名（`/R5` 的 alias 上报用）：用户给的名字，没给就用主机名。
pub fn resolve_alias(raw: &str, node_id: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_empty() {
        return trimmed.chars().take(DEVICE_NAME_MAX_CHARS).collect();
    }
    let host = hostname();
    if host.trim().is_empty() {
        node_id.to_string()
    } else {
        host.chars().take(DEVICE_NAME_MAX_CHARS).collect()
    }
}

/// 没给名字时的**默认设备名**（主机名；连主机名都没有才用节点 ID）。
///
/// 界面上没名字会退化成显示节点 ID（一串十六进制）——
/// 所以「还没登录 / 还没入网」时也给个主机名。
pub fn default_alias(node_id: &str) -> String {
    resolve_alias("", node_id)
}

/// 这个设备名**是不是节点 ID**（`node.` + 一串十六进制）。
///
/// **用来认出「老版本的产物」**：以前在 Linux 上拿不到主机名，
/// 账号里本机的设备名被注册成了**节点 ID**（`node.f54ef22baf9bfeb2`）——
/// 界面上看到的就是一串十六进制。
/// 现在能拿到主机名了 → 把它改回主机名（见 `App::heal_own_device_name`）。
pub fn looks_like_node_id(name: &str) -> bool {
    let Some(hex) = name.trim().strip_prefix("node.") else {
        return false;
    };
    !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit())
}

/// 机器标识：节点 ID 的后 6 位十六进制（`node.0123456789abcdef` → `abcdef`）。
pub fn machine_tag(node_id: &str) -> String {
    let hex: String = node_id
        .strip_prefix("node.")
        .unwrap_or(node_id)
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect();
    if hex.len() >= MACHINE_TAG_LEN {
        hex[hex.len() - MACHINE_TAG_LEN..].to_string()
    } else {
        hex
    }
}

/// 从账号里的设备名里取回别名（去掉旧版的 ` (机器标识)` 后缀）。
///
/// 旧账号文件里的设备名带后缀（`客厅 PC (abcdef)`），现在名字不再拼标识，
/// 但**存量文件里还留着** —— 读的时候要去掉它。
/// `客厅 PC (abcdef)` → `客厅 PC`；`客厅 PC` → `客厅 PC`。
pub fn alias_of_device_name(name: &str) -> String {
    let trimmed = name.trim();
    let Some(open) = trimmed.rfind(" (") else {
        return trimmed.to_string();
    };
    let suffix = &trimmed[open + 2..];
    let Some(tag) = suffix.strip_suffix(')') else {
        return trimmed.to_string();
    };
    if tag.len() == MACHINE_TAG_LEN && tag.chars().all(|c| c.is_ascii_hexdigit()) {
        trimmed[..open].to_string()
    } else {
        trimmed.to_string()
    }
}

/// 本机主机名。
///
/// * Windows：`COMPUTERNAME` 环境变量；
/// * 其它平台：环境的 `HOSTNAME` 变量 —— **但它拿不到就完蛋**：
///   `HOSTNAME` 是 **bash 的 shell 变量**，默认**不导出**，
///   systemd 拉起来的服务里更是压根没有这个变量。
///   所以拿不到时用 **`gethostname(2)`**（真·系统主机名）。
///
/// **为什么非要这一步**（2026-11-30 Linux 真机踩的坑）：
/// 主机名拿不到 → 别名退化成**节点 ID**（`node.xxxx`）→
/// 界面上设备名就是一串十六进制，而不是「这台机器的名字」。
fn hostname() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(name) = std::env::var(key) {
            let name = name.trim();
            if !name.is_empty() {
                return name.to_string();
            }
        }
    }
    #[cfg(unix)]
    {
        sys_hostname()
    }
    #[cfg(not(unix))]
    {
        String::new()
    }
}

/// 系统主机名（`gethostname(2)`）。
///
/// **不用 `/proc/sys/kernel/hostname`** —— 那只是 Linux 的；
/// macOS 上得走 `sysctl`，而 `gethostname` 两个平台都有。
#[cfg(unix)]
fn sys_hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY：`buf` 是合法的可变字节数组；`gethostname` 最多写 `buf.len()` 字节
    // （含结尾的 NUL；名字太长时会失败并返回 -1）。
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return String::new();
    }
    // 名字刚好填满缓冲区时可能没有 NUL → 取第一个 0 之前的内容。
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

/// 登录 / 注册并把凭据写进数据目录。
///
/// **这是登录流程里唯一与「入网」无关的部分**（入网在守护进程的 `App` 里做），
/// 所以它能被单独测：传一个假的账号服务进去就行。
pub async fn login_and_store(
    service: &dyn AccountService,
    dir: &Path,
    server: &str,
    request: &LoginRequest,
    node_id: &str,
) -> Result<AccountFile, AccountError> {
    let username = request.username.trim();
    if username.is_empty() {
        return Err(AccountError::Invalid("用户名不能为空".to_string()));
    }
    if request.password.is_empty() {
        return Err(AccountError::Invalid("密码不能为空".to_string()));
    }
    let device_name = resolve_device_name(&request.device_name, node_id);
    let session = match request.mode {
        LoginMode::Login => {
            service
                .login(username, &request.password, &device_name)
                .await?
        }
        LoginMode::Register => {
            service
                .register(username, &request.password, &device_name)
                .await?
        }
    };
    let mut file = session.to_file(server, &service.tls_fingerprint());
    // **选一个共享网络**。
    //
    // **2026-11-26 改了默认行为**：以前是「没点名就进第一个网络」——
    // 那意味着「账号一旦建过共享网络，重新登录就会自动跳进那个网络」，
    // 而**已经登录**的其它设备（安卓端、另一台电脑）还留在旧房间里，
    // 于是同账号的设备被拆散到不同的网里（互相看不见、界面全显示离线）。
    //
    // **现在**：登录**默认进账号自己的房间**（同账号的所有设备天然在一起，
    // 不需要任何额外操作）。共享网络是**显式**切换过去的
    // （「我的 → 共享网络 → 进入」），随时能切回个人房间。
    let networks = &session.networks;
    // 空串 / 纯空白 **= 没点名**（进账号自己的房间）。
    //
    // 桌面端桥接曾经把「不选网络」发成空串（`network_id: ''`）——只要把
    // `None` 当成「没点名」，**每次登录**都会去找一个 id 为空串的网络，
    // 直接报「没有这个共享网络（）」（界面上就是「登录不了」）。
    // 安卓端一直是这么归一化的（trim + 判空），这里对齐。
    let wanted = request
        .network_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let picked = match wanted {
        // 用户点名了：找不到就**说清楚**（别默默进别的网络）。
        Some(wanted) => Some(
            networks
                .iter()
                .find(|network| network.id == wanted)
                .ok_or_else(|| AccountError::Invalid(format!("没有这个共享网络（{wanted}）")))?
                .clone(),
        ),
        // 没点名：**不进任何共享网络**（用账号自己的房间）。
        None => None,
    };
    if let Some(network) = picked {
        file.room_key = network.room_key.clone();
        file.network_id = Some(network.id.clone());
    }
    save(dir, &file)?;
    Ok(file)
}

/// 合并设备列表（**实现在 core 里**：桌面端与安卓端共用同一份）。
///
/// 见 [`meshlink_core::api::account::merge_devices`]。
pub fn merge_devices(
    account: &[AccountDeviceView],
    local: &[Device],
    self_id: &str,
) -> Vec<Device> {
    meshlink_core::api::account::merge_devices(account, local, self_id)
}

/// core 的账号错误 → 守护进程的错误。
pub fn account_error(err: AccountError) -> crate::error::Error {
    use crate::error::Error;
    match err {
        AccountError::Network(message) => Error::Other(format!("连不上账号服务器：{message}")),
        AccountError::Server(message) => Error::Other(format!("账号服务器报错：{message}")),
        AccountError::CertificateChanged(message) => {
            Error::Other(format!("账号服务器的证书变了（要重新确认）：{message}"))
        }
        AccountError::Unauthorized => {
            Error::Other("账号或密码不对（令牌过期了也是这个错）".to_string())
        }
        AccountError::Invalid(message) => Error::Other(format!("参数不合法：{message}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 造一个账号设备视图。
    ///
    /// **走 JSON 构造**（而不是逐字段写）：core 的 `AccountDeviceView`
    /// 以后加字段时，这里不会编译不过。
    fn view(id: &str, name: &str, online: bool) -> AccountDeviceView {
        serde_json::from_value(json!({
            "id": id,
            "name": name,
            "last_seen": "2026-11-24T00:00:00Z",
            "online": online,
        }))
        .expect("账号设备视图")
    }

    fn device(
        id: &str,
        alias: &str,
        vip: Option<&str>,
        online: bool,
        path: Option<&str>,
        path_family: Option<&str>,
    ) -> Device {
        Device {
            id: id.to_string(),
            alias: alias.to_string(),
            vip: vip.map(|vip| vip.parse().expect("虚拟 IP")),
            online,
            path: path.map(str::to_string),
            path_family: path_family.map(str::to_string),
            rtt_ms: None,
            tx_bytes: 0,
            rx_bytes: 0,
            is_self: false,
        }
    }

    /// 账号 API 地址：空 → 默认地址。
    #[test]
    fn an_empty_server_falls_back_to_the_built_in_one() {
        assert_eq!(resolve_server(None).unwrap(), DEFAULT_ACCOUNT_API);
        assert_eq!(resolve_server(Some("")).unwrap(), DEFAULT_ACCOUNT_API);
        assert_eq!(resolve_server(Some("   ")).unwrap(), DEFAULT_ACCOUNT_API);
    }

    /// 账号 API 地址：不带协议 → 报错（不能悄悄用默认地址）。
    #[test]
    fn a_server_without_a_scheme_is_rejected() {
        assert!(resolve_server(Some("203.0.113.10:8443")).is_err());
        assert!(resolve_server(Some("不是地址")).is_err());
    }

    /// 账号 API 地址：自建服务器（带协议）→ 原样用。
    #[test]
    fn a_self_hosted_server_is_used_as_given() {
        assert_eq!(
            resolve_server(Some("https://192.168.1.10:8443")).unwrap(),
            "https://192.168.1.10:8443"
        );
        // 结尾的斜杠去掉（免得拼出 `//api/...`）。
        assert_eq!(
            resolve_server(Some("https://192.168.1.10:8443/")).unwrap(),
            "https://192.168.1.10:8443"
        );
    }

    /// 会合服务器地址：账号 API 的主机 + 7000。
    #[test]
    fn the_rendezvous_address_comes_from_the_account_server_host() {
        let addr = rendezvous_addr(DEFAULT_ACCOUNT_API).unwrap();
        assert_eq!(addr.to_string(), "127.0.0.1:7000");
        assert_eq!(
            rendezvous_addr("https://192.168.1.10:8443").unwrap(),
            "192.168.1.10:7000".parse::<SocketAddr>().unwrap()
        );
    }

    /// 设备名：用户给了就用用户的（**加上机器标识**）；没给用主机名。
    ///
    /// **后缀不能少**：名字是服务端的绑定依据，改了就成「另一台设备」
    /// （新设备 id → 中继会话键不同 → 永远连不上）。
    #[test]
    fn the_device_name_falls_back_sensibly() {
        // 用户给的名字原样用（**不带编号**：编号只给服务端区分同名设备用）。
        assert_eq!(
            resolve_device_name("  客厅 PC  ", "node.0123456789abcdef"),
            "客厅 PC"
        );
        // 没给名字 → 用主机名。
        let fallback = resolve_device_name("", "node.0123456789abcdef");
        assert!(!fallback.contains(" ("), "名字不带编号：{fallback}");
        // 别名（`/R5` 的 alias）同样不带编号。
        assert_eq!(
            resolve_alias("  客厅 PC  ", "node.0123456789abcdef"),
            "客厅 PC"
        );
        // 太长要截断。
        let long = resolve_device_name(&"x".repeat(80), "node.0123456789abcdef");
        assert_eq!(long.chars().count(), DEVICE_NAME_MAX_CHARS);
    }

    /// **主机名拿得到时，默认设备名就该是主机名**（不是节点 ID）。
    ///
    /// Linux 上 `HOSTNAME` 是 bash 的 shell 变量、默认不导出，
    /// systemd 的服务里也没有 —— 以前就是这样退化成节点 ID 的。
    #[test]
    fn 默认设备名优先用主机名() {
        let fallback = default_alias("node.0123456789abcdef");
        assert!(!fallback.is_empty());
        // 拿得到主机名 → 不是节点 ID。
        if !hostname().trim().is_empty() {
            assert_ne!(fallback, "node.0123456789abcdef");
            assert!(fallback.chars().count() <= DEVICE_NAME_MAX_CHARS);
        }
        // 与「空名字」等价。
        assert_eq!(fallback, resolve_alias("", "node.0123456789abcdef"));
    }

    /// 「设备名其实是节点 ID」要认得出（老版本在 Linux 上的遗留）。
    #[test]
    fn 认得出设备名其实是节点_id() {
        assert!(looks_like_node_id("node.f54ef22baf9bfeb2"));
        assert!(looks_like_node_id("  node.f54ef22baf9bfeb2  "));
        // 真名字不是节点 ID。
        assert!(!looks_like_node_id("客厅 PC"));
        assert!(!looks_like_node_id("node."));
        assert!(!looks_like_node_id("node.zzz"));
        assert!(!looks_like_node_id(""));
    }

    /// 合并：账号的列表是全集（离线设备也在），链路层给在线信息。
    #[test]
    fn the_account_list_is_the_whole_set() {
        let account = vec![
            view("node.self", "本机", true),
            view("node.online", "书房 PC", true),
            view("node.offline", "卧室手机", false),
        ];
        let local = vec![
            Device {
                id: "node.self".to_string(),
                alias: "旧名字".to_string(),
                vip: Some("100.66.0.1".parse().unwrap()),
                online: true,
                path: None,
                path_family: None,
                rtt_ms: None,
                tx_bytes: 0,
                rx_bytes: 0,
                is_self: true,
            },
            device(
                "node.online",
                "书房",
                Some("100.66.0.2"),
                true,
                Some("direct"),
                None,
            ),
        ];

        let merged = merge_devices(&account, &local, "node.self");
        assert_eq!(merged.len(), 3, "离线设备也要在列表里：{merged:?}");

        // 本机排第一，名字以账号为准，虚拟 IP 用链路层的。
        assert!(merged[0].is_self);
        assert_eq!(merged[0].alias, "本机");
        assert_eq!(merged[0].vip, Some("100.66.0.1".parse().unwrap()));

        // 链路层里有的：在线 + 有虚拟 IP + 有路径。
        let online = merged.iter().find(|d| d.id == "node.online").unwrap();
        assert!(online.online);
        assert_eq!(online.vip, Some("100.66.0.2".parse().unwrap()));
        assert_eq!(online.path.as_deref(), Some("direct"));
        assert_eq!(online.alias, "书房 PC", "名字以账号为准");

        // 账号里有、链路层里没有的：离线，没有虚拟 IP、没有路径。
        let offline = merged.iter().find(|d| d.id == "node.offline").unwrap();
        assert!(!offline.online);
        assert_eq!(offline.vip, None);
        assert_eq!(offline.path, None);
        assert_eq!(offline.alias, "卧室手机");
    }

    /// 合并：链路层里有、账号列表里还没有的（刚绑定完还没同步）→ 也显示。
    #[test]
    fn link_only_devices_are_still_shown() {
        let account = vec![view("node.self", "本机", true)];
        let local = vec![
            Device {
                id: "node.self".to_string(),
                alias: "本机".to_string(),
                vip: None,
                online: true,
                path: None,
                path_family: None,
                rtt_ms: None,
                tx_bytes: 0,
                rx_bytes: 0,
                is_self: true,
            },
            device(
                "node.fresh",
                "刚绑定的",
                Some("100.66.0.9"),
                true,
                Some("relay"),
                None,
            ),
        ];
        let merged = merge_devices(&account, &local, "node.self");
        assert_eq!(merged.len(), 2);
        let fresh = merged.iter().find(|d| d.id == "node.fresh").unwrap();
        assert!(fresh.online);
        assert_eq!(fresh.path.as_deref(), Some("relay"));
    }

    /// 合并：账号列表为空（账号服务器没连上）→ 退回链路层的成员表。
    #[test]
    fn an_empty_account_list_falls_back_to_the_link_layer() {
        let local = vec![
            Device {
                id: "node.self".to_string(),
                alias: "本机".to_string(),
                vip: Some("100.66.0.1".parse().unwrap()),
                online: true,
                path: None,
                path_family: None,
                rtt_ms: None,
                tx_bytes: 0,
                rx_bytes: 0,
                is_self: true,
            },
            device(
                "node.peer",
                "对端",
                Some("100.66.0.2"),
                true,
                Some("direct"),
                None,
            ),
        ];
        let merged = merge_devices(&[], &local, "node.self");
        assert_eq!(
            merged.len(),
            2,
            "账号服务器挂了也不能让列表变空：{merged:?}"
        );
        assert!(merged[0].is_self);
        assert_eq!(merged[1].id, "node.peer");
    }

    /// 造一个会话。
    fn session() -> AccountSession {
        AccountSession {
            networks: Vec::new(),
            account_id: "acct.0123456789abcdef".to_string(),
            username: "alice".to_string(),
            token: "token-hex".to_string(),
            room_key: "room-key-hex".to_string(),
            device: meshlink_core::api::account::AccountDevice {
                id: "node.0123456789abcdef".to_string(),
                credential: "00".repeat(32),
                // 服务端把客户端报的名字**原样存下来** → 回的也是带标识的那个。
                name: "客厅 PC".to_string(),
            },
        }
    }

    /// 登录流程（用假的账号客户端）：凭据落盘、组号派生得对。
    #[tokio::test]
    async fn the_login_flow_stores_the_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let service = FakeAccountService::new(session());
        let request = LoginRequest {
            username: "alice".to_string(),
            password: "pw".to_string(),
            device_name: "客厅 PC".to_string(),
            server: None,
            mode: LoginMode::Register,
            network_id: None,
        };

        let file = login_and_store(
            &service,
            dir.path(),
            "https://127.0.0.1:8443",
            &request,
            "node.0123456789abcdef",
        )
        .await
        .expect("登录要成功");

        // 走的是「注册」那条路（登录 / 注册是**分开**的两个动作）。
        //
        // 设备名**不带编号**（身份由设备编码 + 设备 id 决定，不靠名字）。
        assert_eq!(service.calls(), vec!["register:alice:客厅 PC"]);

        assert_eq!(file.username, "alice");
        assert_eq!(file.device.name, "客厅 PC");
        assert_eq!(file.device.id, "node.0123456789abcdef");
        assert_eq!(file.token, "token-hex");
        assert_eq!(file.server, "https://127.0.0.1:8443");
        assert_eq!(file.tls_fingerprint, "fake-fingerprint");

        // 组号是 `derive_room_id(room_key, account_id)` 派生出来的。
        assert_eq!(
            room_id(&file),
            meshlink_core::api::account::derive_room_id("room-key-hex", "acct.0123456789abcdef")
        );

        // 凭据真的写进了数据目录（`account.json`）。
        let loaded = load(dir.path()).expect("读凭据").expect("凭据在");
        assert_eq!(loaded, file, "写进去的凭据要能原样读回来");
    }

    /// 登录（不是注册）走的是 login 那条路。
    #[tokio::test]
    async fn the_login_mode_calls_login() {
        let dir = tempfile::tempdir().unwrap();
        let service = FakeAccountService::new(session());
        let request = LoginRequest {
            username: "alice".to_string(),
            password: "pw".to_string(),
            device_name: String::new(),
            server: None,
            mode: LoginMode::Login,
            network_id: None,
        };
        login_and_store(
            &service,
            dir.path(),
            "https://127.0.0.1:8443",
            &request,
            "node.0123456789abcdef",
        )
        .await
        .expect("登录要成功");
        assert_eq!(service.calls().len(), 1);
        assert!(
            service.calls()[0].starts_with("login:"),
            "{:?}",
            service.calls()
        );
    }

    /// **登录默认进账号自己的房间**（不自动跳进共享网络）。
    ///
    /// 2026-11-26 修的真 bug：以前是「没点名就进第一个网络」——
    /// 于是「账号一旦建过共享网络，重新登录就自动跳进那个网络」，
    /// 而**已经登录**的其它设备（安卓端、另一台电脑）还留在旧房间里，
    /// 同账号的设备被拆散到不同的网里（互相看不见、界面全显示离线）。
    ///
    /// 现在登录默认在**个人房间**（同账号的所有设备天然在一起），
    /// 共享网络是**显式**切换过去的。
    #[tokio::test]
    async fn 登录默认进个人房间_不自动跳进共享网络() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = session();
        // 账号里有一个共享网络。
        session.networks = vec![AccountNetwork {
            id: "net.0123456789abcdef".to_string(),
            name: "家里".to_string(),
            role: "owner".to_string(),
            member_count: 1,
            device_count: 1,
            join_key: "join-key".to_string(),
            room_key: "network-room-key".to_string(),
            room_id: "network-room-id".to_string(),
        }];
        let service = FakeAccountService::new(session);
        let request = LoginRequest {
            username: "alice".to_string(),
            password: "pw".to_string(),
            device_name: "客厅 PC".to_string(),
            server: None,
            mode: LoginMode::Login,
            network_id: None,
        };

        let file = login_and_store(
            &service,
            dir.path(),
            "https://127.0.0.1:8443",
            &request,
            "node.0123456789abcdef",
        )
        .await
        .expect("登录要成功");

        assert_eq!(
            file.network_id, None,
            "登录不该自动进共享网络（同账号的设备要待在一个房间里）"
        );
        assert_eq!(
            file.room_key, "room-key-hex",
            "房间密钥要是**账号自己**的那份"
        );
        assert_eq!(
            file.own_room_key, "room-key-hex",
            "账号自己的房间密钥要保留着（才能切回去）"
        );
        // 组号按账号 id 派生（不是按网络 id）。
        assert_eq!(
            room_id(&file),
            meshlink_core::api::account::derive_room_id("room-key-hex", "acct.0123456789abcdef")
        );
    }

    /// **共享网络留空串 = 没点名**（进账号自己的房间）。
    ///
    /// 2026-11-27 修的真 bug：桌面端桥接把「不选网络」发成了**空串**
    /// （`network_id: ''`），而这里以前只把 `None` 当成「没点名」——
    /// 于是**每次登录**都在找一个 id 为空串的网络，直接报
    /// `参数不合法：没有这个共享网络（）`（界面上就是「登录不了」）。
    #[tokio::test]
    async fn 共享网络留空串_按个人房间处理() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = session();
        session.networks = vec![AccountNetwork {
            id: "net.0123456789abcdef".to_string(),
            name: "家里".to_string(),
            role: "owner".to_string(),
            member_count: 1,
            device_count: 1,
            join_key: "join-key".to_string(),
            room_key: "network-room-key".to_string(),
            room_id: "network-room-id".to_string(),
        }];
        let service = FakeAccountService::new(session);
        for blank in ["", "   "] {
            let request = LoginRequest {
                username: "alice".to_string(),
                password: "pw".to_string(),
                device_name: "客厅 PC".to_string(),
                server: None,
                mode: LoginMode::Login,
                network_id: Some(blank.to_string()),
            };

            let file = login_and_store(
                &service,
                dir.path(),
                "https://127.0.0.1:8443",
                &request,
                "node.0123456789abcdef",
            )
            .await
            .unwrap_or_else(|err| panic!("空串（{blank:?}）要按「没点名」处理：{err}"));

            assert_eq!(file.network_id, None, "空串不该被当成共享网络 id");
            assert_eq!(file.room_key, "room-key-hex");
        }
    }

    /// **点名进共享网络**时：组号按网络派生，且**账号自己的房间密钥保留着**。
    #[tokio::test]
    async fn 点名进共享网络时组号按网络派生() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = session();
        session.networks = vec![AccountNetwork {
            id: "net.0123456789abcdef".to_string(),
            name: "家里".to_string(),
            role: "owner".to_string(),
            member_count: 1,
            device_count: 1,
            join_key: "join-key".to_string(),
            room_key: "network-room-key".to_string(),
            room_id: "network-room-id".to_string(),
        }];
        let service = FakeAccountService::new(session);
        let request = LoginRequest {
            username: "alice".to_string(),
            password: "pw".to_string(),
            device_name: "客厅 PC".to_string(),
            server: None,
            mode: LoginMode::Login,
            network_id: Some("net.0123456789abcdef".to_string()),
        };

        let file = login_and_store(
            &service,
            dir.path(),
            "https://127.0.0.1:8443",
            &request,
            "node.0123456789abcdef",
        )
        .await
        .expect("登录要成功");

        assert_eq!(
            file.network_id.as_deref(),
            Some("net.0123456789abcdef"),
            "点名的网络要生效"
        );
        assert_eq!(file.room_key, "network-room-key");
        assert_eq!(
            file.own_room_key, "room-key-hex",
            "账号自己的房间密钥要保留着（才能切回去）"
        );
        // 组号按**网络 id** 派生。
        assert_eq!(
            room_id(&file),
            meshlink_core::api::account::derive_room_id("network-room-key", "net.0123456789abcdef")
        );
    }

    /// 点名的共享网络**不存在** → 说清楚，不默默进别的网络。
    #[tokio::test]
    async fn 点名的共享网络不存在时报错() {
        let dir = tempfile::tempdir().unwrap();
        let service = FakeAccountService::new(session());
        let request = LoginRequest {
            username: "alice".to_string(),
            password: "pw".to_string(),
            device_name: "客厅 PC".to_string(),
            server: None,
            mode: LoginMode::Login,
            network_id: Some("net.doesnotexist".to_string()),
        };
        let err = login_and_store(
            &service,
            dir.path(),
            "https://127.0.0.1:8443",
            &request,
            "node.0123456789abcdef",
        )
        .await
        .expect_err("网络不存在就要报错");
        assert!(
            matches!(err, AccountError::Invalid(_)),
            "unexpected: {err:?}"
        );
    }

    /// 账号服务器连不上 → 报错，**不写凭据**。
    #[tokio::test]
    async fn a_failing_account_server_does_not_store_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let service = FakeAccountService::new(session());
        service.fail_with("连不上");
        let request = LoginRequest {
            username: "alice".to_string(),
            password: "pw".to_string(),
            device_name: "客厅 PC".to_string(),
            server: None,
            mode: LoginMode::Login,
            network_id: None,
        };
        let err = login_and_store(
            &service,
            dir.path(),
            "https://127.0.0.1:8443",
            &request,
            "node.0123456789abcdef",
        )
        .await
        .expect_err("连不上就要报错");
        assert!(
            matches!(err, AccountError::Network(_)),
            "unexpected: {err:?}"
        );
        assert!(
            load(dir.path()).expect("读凭据").is_none(),
            "不能写下半截凭据"
        );
    }

    /// 用户名 / 密码为空 → 报错（不连网络）。
    #[tokio::test]
    async fn an_empty_username_or_password_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let service = FakeAccountService::new(session());
        for (username, password) in [("", "pw"), ("alice", ""), ("  ", "pw")] {
            let request = LoginRequest {
                network_id: None,
                username: username.to_string(),
                password: password.to_string(),
                device_name: "客厅 PC".to_string(),
                server: None,
                mode: LoginMode::Login,
            };
            let err = login_and_store(
                &service,
                dir.path(),
                "https://127.0.0.1:8443",
                &request,
                "node.0123456789abcdef",
            )
            .await
            .expect_err("空的用户名 / 密码要报错");
            assert!(
                matches!(err, AccountError::Invalid(_)),
                "unexpected: {err:?}"
            );
        }
        assert!(service.calls().is_empty(), "参数都不对，不该去连账号服务器");
    }
}
