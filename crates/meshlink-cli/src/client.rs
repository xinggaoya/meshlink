//! 与守护进程说话：连接、握手、发请求。
//!
//! 常规请求走 core 的 [`meshlink_core::api::ndjson::Client`]（类型化的 `Request`）。
//! [`Daemon::raw`] 只在需要拼原始 JSON 时用（比如调试时手写一个方法名）。

use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

use meshlink_core::api::ndjson::Client;
use meshlink_core::api::ApiError;

/// 连接与请求的超时（守护进程在本机，5 秒足够）。
const TIMEOUT: Duration = Duration::from_secs(5);

/// CLI 的错误类型：一律渲染成一行人话，不带 Rust 的 backtrace。
#[derive(Debug)]
pub enum CliError {
    /// 守护进程没在跑。
    NotRunning(SocketAddr),
    /// 连不上守护进程（地址不对、端口被占等）。
    Connect(SocketAddr, String),
    /// 令牌不对（守护进程核对不过就断开）。
    Unauthorized,
    /// 守护进程回了业务错误。
    Remote {
        /// 错误码。
        code: String,
        /// 错误描述。
        message: String,
    },
    /// 其它错误。
    Other(String),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::NotRunning(addr) => write!(f, "守护进程未运行（{addr}）"),
            CliError::Connect(addr, reason) => write!(f, "连不上守护进程（{addr}）：{reason}"),
            CliError::Unauthorized => write!(
                f,
                "令牌不匹配，守护进程拒绝了连接（用 --token-file 指定正确的令牌）"
            ),
            CliError::Remote { code, message } => {
                write!(f, "守护进程返回错误（{code}）：{message}")
            }
            CliError::Other(message) => write!(f, "{message}"),
        }
    }
}

impl CliError {
    /// 把 core 的 [`ApiError`] 翻成 CLI 的错误。
    pub fn from_api(err: ApiError, addr: SocketAddr) -> Self {
        match err {
            ApiError::NotRunning(addr) => CliError::NotRunning(addr),
            ApiError::Io(err) => CliError::Connect(addr, err.to_string()),
            ApiError::Unauthorized => CliError::Unauthorized,
            ApiError::Remote { code, message } => CliError::Remote { code, message },
            other => CliError::Other(other.to_string()),
        }
    }
}

/// 守护进程的连接参数（地址 + 令牌）。
pub struct Daemon {
    /// 守护进程的本机 API 地址。
    addr: SocketAddr,
    /// API 令牌。
    token: String,
}

impl Daemon {
    /// 新建一个连接参数。
    pub fn new(addr: SocketAddr, token: String) -> Self {
        Self { addr, token }
    }

    /// 建立类型化连接（core 的 [`Client`]）。
    pub async fn connect(&self) -> Result<Client, CliError> {
        match tokio::time::timeout(TIMEOUT, Client::connect(self.addr, &self.token)).await {
            Ok(Ok(client)) => Ok(client),
            Ok(Err(err)) => Err(CliError::from_api(err, self.addr)),
            Err(_) => Err(CliError::Other(format!("连守护进程超时（{}）", self.addr))),
        }
    }
}
