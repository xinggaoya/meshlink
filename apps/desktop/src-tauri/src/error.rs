//! 跨进程错误载荷：命令失败时抛给前端的对象。
//!
//! 形状必须与前端 `packages/ui/src/api/types.ts` 的 `BridgeError` **逐字一致**：
//!
//! ```json
//! {"kind":"daemon_down","message":"守护进程没有在 127.0.0.1:47832 上运行"}
//! ```
//!
//! `kind` 用蛇形，前端靠它区分「未连接」（`daemon_down`）和
//! 「需要管理员权限」（`needs_admin`）—— 这两者的界面与按钮行为完全不同。

use meshlink_core::api::ApiError;
use serde::Serialize;

/// 错误种类（与 core 里的同名类型一致，转出一下方便前端对照）。
pub use meshlink_core::api::BridgeErrorKind;

/// 后端命令失败时抛给前端的对象。
///
/// 用**相邻标签**（`tag` + `content`）序列化：serde 的内部标签
/// 不支持装着字符串的 newtype 变体，相邻标签可以。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
pub enum BridgeError {
    /// 守护进程没在跑（连不上本地 API）。
    DaemonDown(String),
    /// 需要管理员权限（例如还没装出开机自启的计划任务）。
    NeedsAdmin(String),
    /// 还没加入网络。
    NotJoined(String),
    /// 其它 API 错误（超时、令牌不对、参数不合法……）。
    Api(String),
}

impl BridgeError {
    /// 错误种类（与 `meshlink_core::api::BridgeErrorKind` 一一对应）。
    pub fn kind(&self) -> BridgeErrorKind {
        match self {
            BridgeError::DaemonDown(_) => BridgeErrorKind::DaemonDown,
            BridgeError::NeedsAdmin(_) => BridgeErrorKind::NeedsAdmin,
            BridgeError::NotJoined(_) => BridgeErrorKind::NotJoined,
            BridgeError::Api(_) => BridgeErrorKind::Api,
        }
    }

    /// 错误描述（给人看的那一句）。
    pub fn message(&self) -> &str {
        match self {
            BridgeError::DaemonDown(msg)
            | BridgeError::NeedsAdmin(msg)
            | BridgeError::NotJoined(msg)
            | BridgeError::Api(msg) => msg,
        }
    }
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for BridgeError {}

/// `ApiError` → `BridgeError`。
///
/// 映射表与 `api-report.md` §6.2 一致：
///
/// | `ApiError` | `BridgeError` |
/// | --- | --- |
/// | `NotRunning` / `Closed` / `Io` | `daemon_down` |
/// | `Unauthorized` | `daemon_down`（令牌不对） |
/// | `Remote { code: "not_joined" }` | `not_joined` |
/// | `Remote { code: "needs_admin" }` | `needs_admin` |
/// | `Remote { code: 其它 }` | `api`（消息透传） |
/// | `Invalid` / `Protocol` / `Json` | `api` |
impl From<ApiError> for BridgeError {
    fn from(err: ApiError) -> Self {
        match err {
            ApiError::NotRunning(_) | ApiError::Closed | ApiError::Io(_) => {
                BridgeError::DaemonDown(err.to_string())
            }
            ApiError::Unauthorized => {
                BridgeError::DaemonDown("本地 API 令牌不对：守护进程拒绝了握手".to_string())
            }
            ApiError::Remote { code, message } => match code.as_str() {
                "not_joined" => BridgeError::NotJoined(message),
                "needs_admin" => BridgeError::NeedsAdmin(message),
                _ => BridgeError::Api(message),
            },
            other => BridgeError::Api(other.to_string()),
        }
    }
}

/// 账号命令的错误映射。
///
/// 账号相关的失败（密码错、账号不存在、证书指纹变了……）**一律 `api`**：
/// `not_joined` / `needs_admin` 是给「组网」用的，对登录页没有意义；
/// 而界面会把 `message` **原样显示出来** —— 所以后端给的原因必须带上，不能吞掉。
///
/// 连接级的问题（守护进程没跑、令牌不对）仍然是 `daemon_down`。
pub fn account_error(err: ApiError) -> BridgeError {
    match err {
        // 后端的业务错误：原因原样带过去（`message` 就是界面显示的那一句）。
        ApiError::Remote { message, .. } => BridgeError::Api(message),
        other => BridgeError::from(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kind_is_snake_case() {
        assert_eq!(
            serde_json::to_value(BridgeError::NeedsAdmin("要管理员".into())).unwrap(),
            json!({ "kind": "needs_admin", "message": "要管理员" })
        );
        assert_eq!(
            serde_json::to_value(BridgeError::DaemonDown("没跑".into())).unwrap()["kind"],
            "daemon_down"
        );
        assert_eq!(
            serde_json::to_value(BridgeError::NotJoined("没加入".into())).unwrap()["kind"],
            "not_joined"
        );
        assert_eq!(
            serde_json::to_value(BridgeError::Api("其它".into())).unwrap()["kind"],
            "api"
        );
    }

    #[test]
    fn kind_matches_core_bridge_error_kind() {
        // 与 core 里的 `BridgeErrorKind` 一一对应（前端按同一套名字判定）。
        assert_eq!(
            serde_json::to_value(BridgeError::DaemonDown(String::new()).kind()).unwrap(),
            serde_json::to_value(BridgeErrorKind::DaemonDown).unwrap()
        );
        assert_eq!(
            serde_json::to_value(BridgeError::NeedsAdmin(String::new()).kind()).unwrap(),
            serde_json::to_value(BridgeErrorKind::NeedsAdmin).unwrap()
        );
        assert_eq!(
            serde_json::to_value(BridgeError::NotJoined(String::new()).kind()).unwrap(),
            serde_json::to_value(BridgeErrorKind::NotJoined).unwrap()
        );
        assert_eq!(
            serde_json::to_value(BridgeError::Api(String::new()).kind()).unwrap(),
            serde_json::to_value(BridgeErrorKind::Api).unwrap()
        );
    }

    #[test]
    fn api_error_maps_to_kind() {
        let not_running =
            BridgeError::from(ApiError::NotRunning("127.0.0.1:47832".parse().unwrap()));
        assert_eq!(not_running.kind(), BridgeErrorKind::DaemonDown);

        let unauthorized = BridgeError::from(ApiError::Unauthorized);
        assert_eq!(unauthorized.kind(), BridgeErrorKind::DaemonDown);

        let not_joined = BridgeError::from(ApiError::Remote {
            code: "not_joined".to_string(),
            message: "还没有加入网络".to_string(),
        });
        assert_eq!(not_joined.kind(), BridgeErrorKind::NotJoined);
        assert_eq!(not_joined.message(), "还没有加入网络");

        let needs_admin = BridgeError::from(ApiError::Remote {
            code: "needs_admin".to_string(),
            message: "需要管理员权限".to_string(),
        });
        assert_eq!(needs_admin.kind(), BridgeErrorKind::NeedsAdmin);

        let other = BridgeError::from(ApiError::Remote {
            code: "api".to_string(),
            message: "参数不合法".to_string(),
        });
        assert_eq!(other.kind(), BridgeErrorKind::Api);

        let invalid = BridgeError::from(ApiError::Invalid("别名不能为空".to_string()));
        assert_eq!(invalid.kind(), BridgeErrorKind::Api);
    }

    #[test]
    fn account_errors_are_all_api_and_keep_the_reason() {
        // 密码错 / 账号不存在 / 证书指纹变了：后端给什么码都算 `api`。
        for code in ["api", "not_joined", "needs_admin", "whatever"] {
            let err = account_error(ApiError::Remote {
                code: code.to_string(),
                message: "用户名或密码不对".to_string(),
            });
            assert_eq!(
                err.kind(),
                BridgeErrorKind::Api,
                "错误码 `{code}` 应该映射成 api"
            );
            assert_eq!(err.message(), "用户名或密码不对", "后端给的原因不能被吞掉");
        }

        // 连接级的问题仍然是 `daemon_down`（界面要显示「没连上守护进程」）。
        let down = account_error(ApiError::NotRunning("127.0.0.1:47832".parse().unwrap()));
        assert_eq!(down.kind(), BridgeErrorKind::DaemonDown);

        let unauthorized = account_error(ApiError::Unauthorized);
        assert_eq!(unauthorized.kind(), BridgeErrorKind::DaemonDown);
    }
}
