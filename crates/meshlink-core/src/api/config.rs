//! 节点配置：节点 ID、API 令牌、组网参数。
//!
//! 这几样东西的规则**只写一份** —— 守护进程、CLI、Tauri 后端都从这里取。
//! 令牌对不上、节点 ID 变了这类 bug 最难查，所以不能让两边的生成规则各写一遍。
//!
//! * [`node_id`]：`<dir>/node-id`，没有就生成 `node.<16 hex>` 写回去。
//! * [`api_token`]：`<dir>/api-token`，没有就生成 32 字节随机（hex 后 64 个字符）写回去；
//!   Unix 下权限 `0600`。
//! * [`Config`]：`<dir>/config.json`，JSON。
//! * [`clamp_alias`]：别名规则（去首尾空白 → 按**字符**截到 32 个 → 全空白非法）。
//! * [`DEFAULT_SERVER`] / [`default_server`]：默认会合服务器（指向本机
//!   `127.0.0.1:7000`，供本地开发；自建服务器的用户填自己的地址）。
//!
//! 别名按字符而不是按字节截断：emoji（代理对）算 1 个字符，
//! 和前端 `apps/desktop/src/api/alias.ts` 的 `Array.from(...)` 一致。

use std::fs;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use rand::RngCore;
use serde::{Deserialize, Serialize};

use super::paths;
use super::{ApiError, Result};

/// 别名最大长度（按字符计）。
pub const ALIAS_MAX_CHARS: usize = 32;

/// 默认会合/中继服务器（指向本机 `127.0.0.1:7000`，供本地开发）。
///
/// **这不是「硬编码、不可改」的项**：它只是「用户什么都没填时用哪台会合服务器」
/// 的默认值而已；正式使用时在客户端里填自己的自建服务器地址
/// （`meshlink join --server <host>:7000 …`）。
///
/// * 想用**自建服务器**的用户：在客户端里填自己的地址就行，自建是**受支持**的路径，
///   不是「不支持的功能」。
/// * 桌面端 / 安卓端也是同一套规则（规则只写一份，见 [`default_server`]）。
///
/// 值是 `host:port`，与 `Config::server` 的格式一致。
pub const DEFAULT_SERVER: &str = "127.0.0.1:7000";

/// 默认服务器的地址。
///
/// [`DEFAULT_SERVER`] 解析不出来时回退到 `127.0.0.1:7000`（本机开发服务器）——
/// 常量写错了也不该让整个客户端起不来。
pub fn default_server() -> SocketAddr {
    DEFAULT_SERVER
        .parse()
        .unwrap_or_else(|_| SocketAddr::from((Ipv4Addr::LOCALHOST, 7000)))
}

/// 用户给的会合服务器地址 → 实际要用的地址。
///
/// * **空串**（没填，或者只填了空格）→ 默认服务器（[`default_server`]）；
/// * **填了地址** → 用它（**自建服务器走的就是这条路**）。
///
/// 客户端（CLI / 桌面端）与守护进程共用这一份规则，别各写一遍。
pub fn resolve_server(raw: &str) -> Result<SocketAddr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(default_server());
    }
    trimmed
        .parse()
        .map_err(|_| ApiError::Invalid(format!("会合服务器地址不合法：{raw}")))
}

/// 节点 ID 前缀。
const NODE_ID_PREFIX: &str = "node.";

/// 节点 ID 里随机部分的字节数（hex 后 16 个字符）。
const NODE_ID_BYTES: usize = 8;

/// API 令牌的字节数（hex 后 64 个字符）。
const API_TOKEN_BYTES: usize = 32;

/// 取本机节点 ID；没有就生成一个并写进 `<dir>/node-id`。
pub fn node_id(dir: &Path) -> Result<String> {
    let path = paths::node_id_path(dir);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let id = text.trim().to_string();
            if id.is_empty() {
                return Err(ApiError::Invalid(format!(
                    "节点 ID 文件是空的：{}",
                    path.display()
                )));
            }
            Ok(id)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let id = generate_node_id();
            write_private(&path, &id)?;
            Ok(id)
        }
        Err(err) => Err(ApiError::Io(err)),
    }
}

/// 取本地 API 的令牌；没有就生成一个并写进 `<dir>/api-token`。
///
/// 令牌是 32 字节随机数的 hex（64 个字符），Unix 下文件权限 `0600`。
pub fn api_token(dir: &Path) -> Result<String> {
    let path = paths::api_token_path(dir);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let token = text.trim().to_string();
            if token.is_empty() {
                return Err(ApiError::Invalid(format!(
                    "令牌文件是空的：{}",
                    path.display()
                )));
            }
            Ok(token)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let token = generate_api_token();
            write_private(&path, &token)?;
            Ok(token)
        }
        Err(err) => Err(ApiError::Io(err)),
    }
}

/// 整理别名：去首尾空白，按字符截到 [`ALIAS_MAX_CHARS`] 个；全空白非法。
///
/// 按**字符**（不是字节）截断，emoji 算 1 个 —— 和前端 `alias.ts` 的规则一致。
pub fn clamp_alias(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::Invalid("别名不能为空".to_string()));
    }
    Ok(trimmed.chars().take(ALIAS_MAX_CHARS).collect())
}

/// 在候选目录里找守护进程的 API 令牌。
///
/// 守护进程一般是提权跑的（Windows 写 `%ProgramData%\meshlink`），
/// 而 CLI / 桌面端不提权（它们读 `%APPDATA%\meshlink`）——
/// 所以客户端得**两边都找**。
pub fn find_api_token(override_dir: Option<&Path>) -> Result<String> {
    for dir in paths::candidate_dirs(override_dir) {
        if paths::api_token_path(&dir).exists() {
            return api_token(&dir);
        }
    }
    Err(ApiError::NotFound(format!(
        "API 令牌文件（找过：{}）",
        paths::candidate_dirs(override_dir)
            .iter()
            .map(|d| paths::api_token_path(d).display().to_string())
            .collect::<Vec<_>>()
            .join("、")
    )))
}

/// 在候选目录里找守护进程的节点 ID（规则同 [`find_api_token`]）。
pub fn find_node_id(override_dir: Option<&Path>) -> Result<String> {
    for dir in paths::candidate_dirs(override_dir) {
        if paths::node_id_path(&dir).exists() {
            return node_id(&dir);
        }
    }
    Err(ApiError::NotFound(format!(
        "节点 ID 文件（找过：{}）",
        paths::candidate_dirs(override_dir)
            .iter()
            .map(|d| paths::node_id_path(d).display().to_string())
            .collect::<Vec<_>>()
            .join("、")
    )))
}

/// 组网参数（会合服务器 / 房间 / 别名）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// 会合服务器地址（`host:port`）。
    pub server: SocketAddr,
    /// 房间口令。
    pub room: String,
    /// 本机别名。
    pub alias: String,
}

impl Config {
    /// 配置文件路径。
    pub fn path(dir: &Path) -> PathBuf {
        paths::config_path(dir)
    }

    /// 读 `<dir>/config.json`；文件不存在会报错。
    pub fn load(dir: &Path) -> Result<Self> {
        let path = Self::path(dir);
        let text = fs::read_to_string(&path)?;
        Ok(serde_json::from_str(&text)?)
    }

    /// 读 `<dir>/config.json`；文件不存在就用 `default` 顶上。
    ///
    /// 文件存在但坏了**不**兜底 —— 那是真错误，兜底会把用户的配置悄悄吃掉。
    pub fn load_or_default(dir: &Path, default: Self) -> Result<Self> {
        match Self::load(dir) {
            Ok(config) => Ok(config),
            Err(ApiError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => Ok(default),
            Err(err) => Err(err),
        }
    }

    /// 写 `<dir>/config.json`（先写临时文件再改名，避免写一半被读到）。
    ///
    /// 权限与 `node-id` / `api-token` 一致（Unix 下 `0600`）：
    /// 这个文件里存着**房间口令**，它是这张网的唯一凭证，
    /// 让本地其它用户读到就等于让他们能进这个房间。
    pub fn save(&self, dir: &Path) -> Result<()> {
        let path = Self::path(dir);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension("json.tmp");
        write_private(&tmp, &text)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }
}

/// 生成节点 ID：`node.<16 hex>`。
fn generate_node_id() -> String {
    let mut bytes = [0u8; NODE_ID_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!("{NODE_ID_PREFIX}{}", hex::encode(bytes))
}

/// 生成 API 令牌：32 字节随机的 hex（64 个字符）。
fn generate_api_token() -> String {
    let mut bytes = [0u8; API_TOKEN_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// 写文件（Unix 下权限 `0600`，Windows 下按目录继承的 ACL）。
///
/// **模块内共用**：`api::account` 里的账号凭据文件（`account.json`、证书指纹文件）
/// 也要 `0600`，规则只写一份。
pub(crate) fn write_private(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(content.as_bytes())?;
    file.flush()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::Rng;

    /// 测试用的临时目录（`tempfile` 不在依赖里，自己造一个）。
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut rng = rand::thread_rng();
            let name = format!("meshlink-{tag}-{}-{}", std::process::id(), rng.gen::<u64>());
            let path = std::env::temp_dir().join(name);
            fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// `config.json` 里存着房间口令，权限必须和令牌一样（Unix 0600）。
    #[cfg(unix)]
    #[test]
    fn config_file_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("config-mode");
        let cfg = Config {
            server: "127.0.0.1:7000".parse().unwrap(),
            room: "口令".into(),
            alias: "别名".into(),
        };
        cfg.save(dir.path()).unwrap();

        let mode = fs::metadata(Config::path(dir.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            "config.json 含房间口令，权限必须是 0600，实际 {:o}",
            mode & 0o777
        );
    }

    /// 默认服务器：能解析成 `127.0.0.1:7000`。
    #[test]
    fn default_server_parses() {
        let addr = default_server();
        assert_eq!(
            addr,
            "127.0.0.1:7000".parse::<SocketAddr>().unwrap(),
            "默认服务器就是 {DEFAULT_SERVER}"
        );
        assert_eq!(addr.port(), 7000);
        assert_eq!(addr.ip().to_string(), "127.0.0.1");
    }

    /// 空串 → 落到默认服务器（本机开发服务器）。
    #[test]
    fn resolve_server_falls_back_to_the_default_when_empty() {
        assert_eq!(resolve_server("").unwrap(), default_server());
        assert_eq!(resolve_server("   ").unwrap(), default_server());
        assert_eq!(resolve_server("\t\n").unwrap(), default_server());
    }

    /// 填了地址 → 用它（自建服务器的路径）。
    #[test]
    fn resolve_server_uses_the_given_address() {
        let custom: SocketAddr = "192.168.1.10:7000".parse().unwrap();
        assert_eq!(resolve_server("192.168.1.10:7000").unwrap(), custom);
        assert_eq!(resolve_server("  192.168.1.10:7000  ").unwrap(), custom);
        // 地址不合法 → 报错（不能悄悄用默认地址）。
        assert!(resolve_server("不是地址").is_err());
    }

    #[test]
    fn node_id_is_persisted() {
        let dir = TempDir::new("node-id");
        let first = node_id(dir.path()).unwrap();
        let second = node_id(dir.path()).unwrap();

        assert_eq!(first, second, "两次调用必须拿到同一个节点 ID");
        assert!(first.starts_with("node."), "节点 ID 前缀：{first}");
        let hex_part = &first["node.".len()..];
        assert_eq!(hex_part.len(), 16, "随机部分必须是 16 个 hex 字符：{first}");
        assert!(
            hex_part
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "随机部分必须是小写 hex：{first}"
        );
        assert_eq!(
            fs::read_to_string(paths::node_id_path(dir.path())).unwrap(),
            first
        );
    }

    #[test]
    fn api_token_is_64_hex_and_persisted() {
        let dir = TempDir::new("api-token");
        let first = api_token(dir.path()).unwrap();
        let second = api_token(dir.path()).unwrap();

        assert_eq!(first, second, "两次调用必须拿到同一个令牌");
        assert_eq!(first.len(), 64, "令牌必须是 64 个 hex 字符");
        assert!(
            first.chars().all(|c| c.is_ascii_hexdigit()),
            "令牌必须是 hex：{first}"
        );
        assert_eq!(
            fs::read_to_string(paths::api_token_path(dir.path())).unwrap(),
            first
        );
    }

    #[test]
    fn node_id_and_token_are_independent() {
        let dir = TempDir::new("id-token");
        let id = node_id(dir.path()).unwrap();
        let token = api_token(dir.path()).unwrap();
        assert_ne!(id, token);
        assert!(paths::node_id_path(dir.path()).exists());
        assert!(paths::api_token_path(dir.path()).exists());
    }

    #[test]
    fn find_api_token_scans_candidate_dirs() {
        let dir = TempDir::new("find-token");
        let token = api_token(dir.path()).unwrap();
        assert_eq!(find_api_token(Some(dir.path())).unwrap(), token);

        // 没有令牌文件时明确报错。
        let empty = TempDir::new("find-token-empty");
        assert!(find_api_token(Some(empty.path())).is_err());
        assert!(find_node_id(Some(empty.path())).is_err());
    }

    #[test]
    fn config_roundtrip() {
        let dir = TempDir::new("config");
        let config = Config {
            server: "127.0.0.1:7000".parse().unwrap(),
            room: "客厅".to_string(),
            alias: "客厅 PC".to_string(),
        };
        config.save(dir.path()).unwrap();

        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded, config);

        // 文件是 JSON，且字段名就是 JSON 字段名。
        let text = fs::read_to_string(Config::path(dir.path())).unwrap();
        let raw: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(raw["server"], "127.0.0.1:7000");
        assert_eq!(raw["room"], "客厅");
        assert_eq!(raw["alias"], "客厅 PC");
    }

    #[test]
    fn config_load_or_default_falls_back_only_when_missing() {
        let dir = TempDir::new("config-default");
        let default = Config {
            server: "1.2.3.4:7000".parse().unwrap(),
            room: "r".to_string(),
            alias: "a".to_string(),
        };
        assert_eq!(
            Config::load_or_default(dir.path(), default.clone()).unwrap(),
            default
        );

        // 文件存在但坏了 → 报错，不兜底。
        fs::write(Config::path(dir.path()), b"{ not json").unwrap();
        assert!(Config::load_or_default(dir.path(), default).is_err());
    }

    #[test]
    fn alias_clamped_to_32_chars() {
        // 40 个 a → 32 个。
        let long = "a".repeat(40);
        assert_eq!(clamp_alias(&long).unwrap(), "a".repeat(32));

        // 去首尾空白。
        assert_eq!(clamp_alias("  客厅 PC  ").unwrap(), "客厅 PC");

        // 40 个 emoji → 32 个字符（不是 16 个字节）。
        let emojis = "😀".repeat(40);
        let clamped = clamp_alias(&emojis).unwrap();
        assert_eq!(clamped.chars().count(), 32);
        assert_eq!(clamped, "😀".repeat(32));

        // 恰好 32 个不截断。
        let exact = "x".repeat(32);
        assert_eq!(clamp_alias(&exact).unwrap(), exact);

        // 全空白非法。
        assert!(clamp_alias("   ").is_err());
        assert!(clamp_alias("").is_err());
        assert!(clamp_alias("\t\n ").is_err());
    }
}
