//! 统一错误类型。

use std::net::SocketAddr;

/// meshlink-core 的通用错误。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),

    #[error("打洞超时：{0} 秒内没有打通直连")]
    PunchTimeout(u64),

    #[error("打洞失败：{0}")]
    PunchFailed(String),

    #[error("等不到对端：{0}")]
    NoPeer(String),

    #[error("连不上会合服务器 {server}：{reason}")]
    Rendezvous { server: SocketAddr, reason: String },

    #[error("中继没有回应：{0}")]
    Relay(String),

    #[error("房间密钥认证失败：对方不是这个房间的成员")]
    AuthFailed,

    #[error("QUIC 错误：{0}")]
    Quic(String),

    #[error("协议报文非法：{0}")]
    Protocol(String),

    #[error("{0}")]
    Other(String),
}

impl From<quinn::ConnectionError> for Error {
    fn from(e: quinn::ConnectionError) -> Self {
        Error::Quic(e.to_string())
    }
}

impl From<quinn::ConnectError> for Error {
    fn from(e: quinn::ConnectError) -> Self {
        Error::Quic(e.to_string())
    }
}

impl From<quinn::WriteError> for Error {
    fn from(e: quinn::WriteError) -> Self {
        Error::Quic(e.to_string())
    }
}

impl From<quinn::ReadError> for Error {
    fn from(e: quinn::ReadError) -> Self {
        Error::Quic(e.to_string())
    }
}

impl From<quinn::ReadExactError> for Error {
    fn from(e: quinn::ReadExactError) -> Self {
        Error::Quic(e.to_string())
    }
}

impl From<quinn::crypto::rustls::Error> for Error {
    fn from(e: quinn::crypto::rustls::Error) -> Self {
        Error::Quic(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
