//! 进程内可启动的测试服务端。
//!
//! 给别的 crate 的集成测试拉一个**真的**服务端起来用：走 v4 报文、
//! 校验设备凭据、分配虚拟 IP、按边着色分配中继端口、每秒推送成员 ——
//! 和生产路径同一份代码。
//!
//! ```no_run
//! # async fn demo() -> std::io::Result<()> {
//! let server = meshlink_server::test_support::TestServer::start().await?;
//! // 两个会合地址（都绑在 127.0.0.1 上）
//! let rendezvous = server.rendezvous[0];
//! // 中继端口组：客户端拿到端口号后拼上 127.0.0.1 就是中继地址
//! let relay_ports = server.relay_ports.len();
//! // 账号 API（TLS）：注册一个账号，拿进网要用的房间号 + 设备凭据
//! # let _ = (rendezvous, relay_ports);
//! # Ok(()) }
//! ```
//!
//! 全部绑 `127.0.0.1:0`（端口由系统分配），并行测试互不冲突。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::Mutex;

use crate::account::{derive_room_id, AccountStore};
use crate::server::{Config, Server, SharedAccounts};
use crate::vip::Cidr;

/// 账号存储的文件名（放在测试服务端的数据目录下面）。
pub const ACCOUNT_FILE: &str = "account.json";

/// hex → 字节。
///
/// 账号里的凭据存的是 hex（[`crate::account::Device::credential`]），
/// 会合报文里发的是**原文字节**（base64url 编码后发出去）。
fn hex_bytes(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i + 1 < bytes.len() {
        let hi = (bytes[i] as char).to_digit(16);
        let lo = (bytes[i + 1] as char).to_digit(16);
        let (Some(hi), Some(lo)) = (hi, lo) else {
            break;
        };
        out.push((hi * 16 + lo) as u8);
        i += 2;
    }
    out
}

/// 下一个设备名。
///
/// **设备名要各不相同**：账号存储按**名字**去重（同名就是同一台设备，
/// 不会新绑一台）。测试里要多个设备，就得给不同的名字。
fn next_device_name() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    format!("测试设备 {}", N.fetch_add(1, Ordering::SeqCst) + 1)
}

/// 每台测试设备一个**编码**（身份由它决定，不靠名字）。
fn next_device_code() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    format!("测试编码 {}", N.fetch_add(1, Ordering::SeqCst) + 1)
}

/// 注册一个账号后，进网需要的东西。
#[derive(Debug, Clone)]
pub struct TestAccount {
    /// 账号 id（`acct.<16 hex>`）。
    pub account_id: String,
    /// 房间号（= `HMAC(room_key, account_id)`）—— 注册报文里的 `<房间>`。
    pub room_id: String,
    /// 设备 id（`node.<16 hex>`）—— 注册报文里的 `<id>`。
    pub device_id: String,
    /// 设备凭据 —— 注册报文里的最后一个字段（base64url 编码后发出去）。
    pub credential: Vec<u8>,
    /// 账号令牌（账号 API 的 Bearer）。
    pub token: String,
}

/// 进程内的测试服务端。
pub struct TestServer {
    /// 两个会合地址（都绑在 `127.0.0.1` 上）。
    pub rendezvous: Vec<SocketAddr>,
    /// 中继端口组（至少两个），全部绑 `127.0.0.1:0`。
    pub relay_ports: Vec<SocketAddr>,
    /// 账号 API 的地址（TLS）；`None` = 没起账号 API。
    pub api_addr: Option<SocketAddr>,
    /// 账号存储（会合侧与账号 API **共用同一个实例**）。
    pub accounts: Arc<Mutex<AccountStore>>,
    /// 虚拟 IP 表的目录（临时目录，测试进程退出时自然消失）。
    pub data_dir: PathBuf,
    /// 后台任务句柄（别删：字段名带下划线就是「只用来看，不用碰」）。
    _server: Server,
    /// 临时目录句柄：drop 时自动删目录。
    _tmp: tempfile::TempDir,
}

impl TestServer {
    /// 拉起一个测试服务端。
    pub async fn start() -> std::io::Result<Self> {
        let tmp = tempfile::tempdir().map_err(std::io::Error::other)?;
        let cidr: Cidr = ("100.66.0.0".parse().unwrap(), 16);
        // 账号存储：放在临时目录里（和生产的 `--data-dir/account.json` 一个位置关系）。
        let account_path = tmp.path().join(ACCOUNT_FILE);
        let store = Arc::new(Mutex::new(
            AccountStore::load(&account_path).map_err(std::io::Error::other)?,
        ));
        let accounts = SharedAccounts::new(store.clone());
        let cfg = Config {
            // 两个会合端口：客户端会分别向它们注册（顺便测 NAT 画像）
            listen: vec![
                "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
                "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
            ],
            // 中继端口组：和生产一样是 8 个（默认 7001 + 7011–7017），
            // 这里端口由系统分配，避免并行测试撞端口。
            relay: (0..8)
                .map(|_| "127.0.0.1:0".parse::<SocketAddr>().unwrap())
                .collect(),
            public: Vec::new(),
            public_ip: Some("127.0.0.1".parse().unwrap()),
            cidr,
            data_dir: Some(tmp.path().to_path_buf()),
            account_source: Some(Arc::new(accounts)),
            account_store: Some(store.clone()),
            // 账号 API：测试里用端口 0（端口由系统分配）。
            api_listen: Some("127.0.0.1:0".parse::<SocketAddr>().unwrap()),
        };
        let server = Server::start(cfg).await.map_err(std::io::Error::other)?;
        Ok(TestServer {
            rendezvous: server.rendezvous.clone(),
            relay_ports: server.relay.clone(),
            api_addr: server.api_addr,
            accounts: store,
            data_dir: tmp.path().to_path_buf(),
            _server: server,
            _tmp: tmp,
        })
    }

    /// 节点目录（外部也能拿来看设备列表）。
    pub fn directory(&self) -> &Arc<Mutex<crate::rendezvous::Directory>> {
        &self._server.directory
    }

    /// 中继一共转发了多少个数据报（`/L` 报到不算）。
    ///
    /// 用来断言「切到直连之后中继上不再有这条连接的包」。
    pub fn relay_forwarded(&self) -> u64 {
        self._server.relay_forwarded()
    }

    /// **注册一个账号**（自助注册），拿到进网要用的房间号与设备凭据。
    ///
    /// 测试里拿它拼注册报文：
    /// `proto::fmt_reg(&account.room_id, &account.device_id, "别名", &[], &flags, &account.credential)`。
    pub async fn register_account(
        &self,
        username: &str,
        password: &str,
    ) -> anyhow::Result<TestAccount> {
        let mut guard = self.accounts.lock().await;
        let result = guard
            .register(
                username,
                password,
                &next_device_name(),
                &next_device_code(),
                "",
            )
            .map_err(|e| anyhow::anyhow!("注册账号失败：{e:?}"))?;
        Ok(TestAccount {
            account_id: result.account_id,
            room_id: derive_room_id(&result.room_key),
            device_id: result.device.id,
            credential: hex_bytes(&result.device.credential),
            token: result.token,
        })
    }

    /// **登录**（登录即绑定设备）：给同一个账号再加一个设备。
    ///
    /// 拿到的房间号和 [`Self::register_account`] 一样（同一个账号 = 同一个房间），
    /// 但设备 id 和凭据是新的 —— 这就是「同一账号的多个设备在一个房间里」。
    pub async fn login(&self, username: &str, password: &str) -> anyhow::Result<TestAccount> {
        let mut guard = self.accounts.lock().await;
        let result = guard
            .login(
                username,
                password,
                &next_device_name(),
                &next_device_code(),
                "",
            )
            .map_err(|e| anyhow::anyhow!("登录失败：{e:?}"))?;
        Ok(TestAccount {
            account_id: result.account_id,
            room_id: derive_room_id(&result.room_key),
            device_id: result.device.id,
            credential: hex_bytes(&result.device.credential),
            token: result.token,
        })
    }
}
