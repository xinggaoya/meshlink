//! 守护进程的错误类型。
//!
//! 业务错误带一个**错误码**（`not_joined` / `needs_admin` / `api`）——
//! 前端的 `errorKindOf` 认这三个，别的码会被当成「一般 API 错误」。

use meshlink_core::api;

/// 守护进程的错误。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// IO 错误。
    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),

    /// core 的 API 模块的错误。
    #[error("API 错误：{0}")]
    Api(#[from] api::ApiError),

    /// 还没加入网络。
    #[error("还没有加入网络")]
    NotJoined,

    /// 需要管理员权限。
    #[error("需要管理员权限：{0}")]
    NeedsAdmin(String),

    /// 其它错误。
    #[error("{0}")]
    Other(String),
}

impl Error {
    /// 业务错误码（前端 `errorKindOf` 认得这三个）。
    pub fn code(&self) -> &'static str {
        match self {
            Error::NotJoined => "not_joined",
            Error::NeedsAdmin(_) => "needs_admin",
            _ => "api",
        }
    }
}

/// 守护进程的 `Result`。
pub type Result<T> = std::result::Result<T, Error>;
