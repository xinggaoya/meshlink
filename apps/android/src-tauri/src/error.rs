//! 跨进程错误载荷：命令失败时抛给前端的对象。
//!
//! 形状必须与 `packages/ui/src/api/types.ts` 的 `BridgeError` **逐字一致**：
//!
//! ```json
//! {"kind":"daemon_down","message":"守护进程没有在 127.0.0.1:47832 上运行"}
//! ```
//!
//! `kind` 用蛇形，前端靠它区分「未连接」（`daemon_down`）、
//! 「需要额外授权」（`needs_admin`，安卓上就是「用户没给 VPN 授权」）、
//! 「还没加入网络」（`not_joined`）和「其它错误」（`api`）。
//!
//! 与桌面端的差别只有一个：**安卓没有守护进程**，所以 `daemon_down`
//! 在这里表示「内嵌的守护逻辑没起来」，而不是「连不上本地 API」。

use serde::Serialize;

/// 后端命令失败时抛给前端的对象。
///
/// 用**相邻标签**（`tag` + `content`）序列化：serde 的内部标签
/// 不支持装着字符串的 newtype 变体，相邻标签可以。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
pub enum BridgeError {
    /// 内嵌的守护逻辑没跑起来（起链路层失败、进程被杀……）。
    DaemonDown(String),
    /// 需要用户额外授权（安卓上：系统 VPN 授权框被拒了）。
    NeedsAdmin(String),
    /// 还没加入网络（没有配置 / 没有房间口令）。
    NotJoined(String),
    /// 其它错误（参数不合法、写配置失败、组网失败……）。
    Api(String),
}

impl BridgeError {
    /// 内嵌守护逻辑没起来。
    pub fn daemon_down(msg: impl Into<String>) -> Self {
        Self::DaemonDown(msg.into())
    }

    /// 需要用户额外授权。
    pub fn needs_admin(msg: impl Into<String>) -> Self {
        Self::NeedsAdmin(msg.into())
    }

    /// 还没加入网络。
    pub fn not_joined(msg: impl Into<String>) -> Self {
        Self::NotJoined(msg.into())
    }

    /// 其它错误。
    pub fn api(msg: impl Into<String>) -> Self {
        Self::Api(msg.into())
    }

    /// 账号 API 的错误（core 的 `AccountError`）→ 跨进程错误载荷。
    ///
    /// **都归到 `api`**：账号相关的失败（密码不对、服务器连不上……）
    /// 不应该把界面切到「未连接」——那是 `daemon_down` / `needs_admin` 的意思。
    pub fn account(err: &meshlink_core::api::account::AccountError) -> Self {
        use meshlink_core::api::account::AccountError;
        match err {
            AccountError::Network(message) => Self::api(format!("连不上账号服务器：{message}")),
            AccountError::Server(message) => Self::api(format!("账号服务器报错：{message}")),
            AccountError::CertificateChanged(message) => {
                Self::api(format!("账号服务器的证书变了（可能有中间人）：{message}"))
            }
            AccountError::Unauthorized => Self::api("账号或密码不对（登录已过期也是这个错）"),
            AccountError::Invalid(message) => Self::api(format!("参数不合法：{message}")),
        }
    }

    /// 错误描述（给人看的那一句）。
    pub fn message(&self) -> &str {
        match self {
            Self::DaemonDown(msg)
            | Self::NeedsAdmin(msg)
            | Self::NotJoined(msg)
            | Self::Api(msg) => msg,
        }
    }
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for BridgeError {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kind_is_snake_case() {
        assert_eq!(
            serde_json::to_value(BridgeError::needs_admin("没给 VPN 授权")).unwrap(),
            json!({ "kind": "needs_admin", "message": "没给 VPN 授权" })
        );
        assert_eq!(
            serde_json::to_value(BridgeError::not_joined("还没加入")).unwrap()["kind"],
            json!("not_joined")
        );
        assert_eq!(
            serde_json::to_value(BridgeError::daemon_down("没跑")).unwrap()["kind"],
            json!("daemon_down")
        );
        assert_eq!(
            serde_json::to_value(BridgeError::api("其它")).unwrap()["kind"],
            json!("api")
        );
    }
}
