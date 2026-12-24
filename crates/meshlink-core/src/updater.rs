//! 自动更新：版本清单、版本比较、下载与校验。
//!
//! ## 为什么自己写，不用 `tauri-plugin-updater`
//!
//! 官方的更新插件要求 minisign 签名 + 应用内嵌公钥，签名密钥还要另外保管。
//! 这里的定位是「够用就好」：**更新包是普通安装包**（Windows NSIS / macOS dmg /
//! Linux deb / Android APK），下载完由用户点「安装」，系统安装器接管。
//! 校验只做 **sha256**（清单里写着，下载端核对）。
//!
//! ## 清单从哪来
//!
//! 公开构建仓库 `xinggaoya/meshlink-build` 的最新 Release 里有一个固定文件名的
//! 资产 [`MANIFEST_URL`]。客户端只读这一个 URL：
//!
//! * 不用 GitHub API（有限流，客户端不该为查版本号去调 API）；
//! * 不用鉴权（公开仓库的 Release 资产匿名可下）。
//!
//! ## 分层
//!
//! ```text
//! updater::Version          版本号解析与比较（纯函数）
//! updater::UpdateManifest   清单的格式（serde）
//! updater::asset_key_for    本机对应清单里的哪个资产
//! updater::check            拉清单、比版本、挑资产
//! updater::download         下载 + sha256 校验
//! ```
//!
//! 「怎么把下载好的东西装上去」不在这里 —— 那是各平台自己的事
//! （桌面端 `apps/desktop/src-tauri/src/updater.rs`、
//! 安卓端 `apps/android/src-tauri/src/updater.rs`）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::Digest;
use tokio::io::AsyncWriteExt;

/// 版本清单的固定地址（公开构建仓库最新 Release 里的 `manifest.json`）。
pub const MANIFEST_URL: &str =
    "https://github.com/xinggaoya/meshlink-build/releases/latest/download/manifest.json";

/// 下载超时（秒）。安装包几十 MB，慢网要留够时间。
const DOWNLOAD_TIMEOUT_SECS: u64 = 1800;

/// 自动更新的错误类型。
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// 网络错误（连不上、超时、中断）。
    #[error("网络错误：{0}")]
    Http(#[from] reqwest::Error),

    /// IO 错误（写文件、读文件失败）。
    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),

    /// 清单格式不对（不是 JSON、字段缺了、类型不对）。
    #[error("版本清单格式不对：{0}")]
    Manifest(String),

    /// 下载下来的文件与清单里的 sha256 对不上。
    #[error("校验失败：文件的 sha256 与清单不符")]
    ChecksumMismatch,

    /// 清单里没有本平台可用的产物。
    #[error("没有适配本平台的更新包")]
    NoAsset,

    /// 版本号解析不了。
    #[error("版本号看不懂：{0}")]
    BadVersion(String),
}

/// 一个可下载的产物。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateAsset {
    /// 文件名（Release 资产名）。
    pub file: String,
    /// 下载地址。
    pub url: String,
    /// 十六进制的 sha256。
    pub sha256: String,
    /// 字节数。
    pub size: u64,
}

/// 版本清单（公开构建仓库的 Release 资产 `manifest.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateManifest {
    /// 版本号（`0.2.0` 这种三段式，可带预发布后缀）。
    pub version: String,
    /// 更新说明（可以有，可以为空）。
    #[serde(default)]
    pub notes: String,
    /// 发布时间（ISO 8601，可以为空）。
    #[serde(default)]
    pub published_at: String,
    /// 各平台的产物，键是「平台-架构」（见 [`asset_key_for`]）。
    #[serde(default)]
    pub assets: BTreeMap<String, UpdateAsset>,
}

/// 检查更新时给出的结论。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCandidate {
    /// 新版本号。
    pub version: String,
    /// 更新说明。
    pub notes: String,
    /// 本平台对应的产物。
    pub asset: UpdateAsset,
}

/// 界面看到的更新信息。
///
/// **桌面端与安卓端逐字一致**（前端 `packages/ui/src/api/types.ts`
/// 的 `UpdateInfo` 与之一一对应）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateInfo {
    /// 新版本号；`None` = 已是最新。
    pub version: Option<String>,
    /// 更新说明。
    pub notes: String,
    /// 安装包的文件名；`None` = 没有可用的包。
    pub file: Option<String>,
    /// 安装包的大小（字节）。
    pub size: u64,
    /// 安装包是不是已经下载好（可以装了）。
    pub ready: bool,
}

impl UpdateInfo {
    /// 从检查结果构造（`None` = 已是最新）。
    pub fn from_candidate(candidate: &UpdateCandidate) -> UpdateInfo {
        UpdateInfo {
            version: Some(candidate.version.clone()),
            notes: candidate.notes.clone(),
            file: Some(candidate.asset.file.clone()),
            size: candidate.asset.size,
            ready: false,
        }
    }
}

/// 下载进度（事件载荷）。
///
/// **桌面端与安卓端逐字一致**（前端 `UpdateProgress`）。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct UpdateProgress {
    /// 已下载的字节数。
    pub downloaded: u64,
    /// 总字节数（`0` = 服务器没说，百分比按 0 算）。
    pub total: u64,
    /// 百分比（0-100）。
    pub percent: u8,
    /// 是不是已经下完（并且校验通过）。
    pub done: bool,
}

impl UpdateProgress {
    /// 由 core 的进度类型转过来。
    pub fn from_progress(progress: Progress, done: bool) -> UpdateProgress {
        UpdateProgress {
            downloaded: progress.downloaded,
            total: progress.total,
            percent: progress.percent(),
            done,
        }
    }
}

/// 版本号：`主.次.修订`，可带预发布后缀（`0.3.0-beta.1`）。
///
/// 只认三段式 —— 少段按 0 补（`0.3` = `0.3.0`），多段不看
/// （`1.2.3.4` 取前三段）。这不是完整的 semver，但够用：
/// 项目自己的版本号就是三段式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// 主版本。
    pub major: u64,
    /// 次版本。
    pub minor: u64,
    /// 修订号。
    pub patch: u64,
    /// 预发布后缀（`beta.1` 里的 `beta.1`）。正式版是 `None`。
    pub pre: Option<String>,
}

impl Version {
    /// 解析版本号。认不出来返回 `None`。
    pub fn parse(raw: &str) -> Option<Version> {
        let raw = raw.trim();
        let raw = raw.strip_prefix('v').unwrap_or(raw);
        if raw.is_empty() {
            return None;
        }
        // 预发布后缀：`-` 之后（`0.3.0-beta.1`）。
        let (core, pre) = match raw.split_once('-') {
            Some((core, pre)) => (core, Some(pre.to_string())),
            None => (raw, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().unwrap_or("0").parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        Some(Version {
            major,
            minor,
            patch,
            pre,
        })
    }

    /// 是不是预发布版（有 `-` 后缀）。
    pub fn is_prerelease(&self) -> bool {
        self.pre.is_some()
    }
}

/// `candidate` 是不是比 `current` 新（**只比先后**，不管该不该推）。
///
/// 规则（semver 的优先级）：
///
/// * 主体（主.次.修订）大的更新；
/// * 主体一样时，**正式版比预发布版新**（`0.3.0` > `0.3.0-beta.1`）；
/// * 两个预发布版比后缀（按 semver 的标识符规则：数字段按数值比，
///   数字段小于字符串段，字符串段按字典序比）。
///
/// 认不出来的版本号一律返回 `false` —— **宁可不提示，也不提示错**。
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let (Some(candidate), Some(current)) = (Version::parse(candidate), Version::parse(current))
    else {
        return false;
    };
    match (
        candidate.major.cmp(&current.major),
        candidate.minor.cmp(&current.minor),
        candidate.patch.cmp(&current.patch),
    ) {
        (std::cmp::Ordering::Greater, _, _) => true,
        (std::cmp::Ordering::Less, _, _) => false,
        (_, std::cmp::Ordering::Greater, _) => true,
        (_, std::cmp::Ordering::Less, _) => false,
        (_, _, std::cmp::Ordering::Greater) => true,
        (_, _, std::cmp::Ordering::Less) => false,
        // 主体一样：比预发布后缀。
        (std::cmp::Ordering::Equal, std::cmp::Ordering::Equal, std::cmp::Ordering::Equal) => {
            match (&candidate.pre, &current.pre) {
                (None, None) => false,
                // 正式版比预发布版新。
                (None, Some(_)) => true,
                (Some(_), None) => false,
                (Some(a), Some(b)) => compare_pre(a, b) == std::cmp::Ordering::Greater,
            }
        }
    }
}

/// 该不该把 `candidate` 这个版本推给现在跑 `current` 的用户。
///
/// 比 [`is_newer`] 多一条：**预发布版不推给正式版用户**。
///
/// 推了会怎样：用户装的是 `0.3.0-beta.1`，正式版 `0.3.0` 一发布就被顶掉了 ——
/// 除非用户自己想试预发布版，否则没人该被推着走 beta。
pub fn should_offer(candidate: &str, current: &str) -> bool {
    if !is_newer(candidate, current) {
        return false;
    }
    let (Some(candidate), Some(current)) = (Version::parse(candidate), Version::parse(current))
    else {
        return false;
    };
    // 候选是预发布版，而本机是正式版 → 不推。
    !(candidate.is_prerelease() && !current.is_prerelease())
}

/// 比两个预发布后缀（semver 的标识符规则）。
fn compare_pre(a: &str, b: &str) -> std::cmp::Ordering {
    let mut left = a.split('.');
    let mut right = b.split('.');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return std::cmp::Ordering::Equal,
            // 标识符少的那个更小（`1.0.0-alpha` < `1.0.0-alpha.1`）。
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(x), Some(y)) => {
                let order = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(nx), Ok(ny)) => nx.cmp(&ny),
                    // 数字段小于字符串段（semver 规定）。
                    (Ok(_), Err(_)) => std::cmp::Ordering::Less,
                    (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
                    (Err(_), Err(_)) => x.cmp(y),
                };
                if order != std::cmp::Ordering::Equal {
                    return order;
                }
            }
        }
    }
}

/// 本机在清单里对应哪个资产键。
///
/// 参数是 `std::env::consts::OS` 与 `std::env::consts::ARCH`（安卓上 OS 是
/// `"android"`、ARCH 是 `"aarch64"` / `"arm"`）。
///
/// 安卓只有**一个**键 `android-universal`：APK 里带 arm64 + armv7 两套
/// 库，装到哪台机器都装得上，所以不按 CPU 拆。
pub fn asset_key_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("windows", "x86_64") => Some("windows-x86_64"),
        ("macos", "aarch64") => Some("macos-aarch64"),
        ("macos", "x86_64") => Some("macos-x86_64"),
        ("linux", "x86_64") => Some("linux-x86_64"),
        ("linux", "aarch64") => Some("linux-aarch64"),
        ("android", "aarch64") | ("android", "arm") => Some("android-universal"),
        _ => None,
    }
}

/// 本机的资产键（拿运行环境的 OS / 架构）。
pub fn current_asset_key() -> Option<&'static str> {
    asset_key_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// 拉版本清单。
pub async fn fetch_manifest() -> Result<UpdateManifest, UpdateError> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .user_agent(concat!("meshlink/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let text = client
        .get(MANIFEST_URL)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    serde_json::from_str(&text).map_err(|err| UpdateError::Manifest(err.to_string()))
}

/// 检查有没有新版本。
///
/// * `current_version`：本机的版本号。
/// * `asset_key`：本机对应的资产键（[`current_asset_key`]）。
///
/// 没有新版本返回 `Ok(None)`；清单里没有本平台的产物返回
/// [`UpdateError::NoAsset`]（界面据此说「该平台暂无可用更新」）。
pub async fn check(
    current_version: &str,
    asset_key: &str,
) -> Result<Option<UpdateCandidate>, UpdateError> {
    let manifest = fetch_manifest().await?;
    check_with_manifest(&manifest, current_version, asset_key)
}

/// 用已经拉到的清单做判断（纯函数，好测）。
pub fn check_with_manifest(
    manifest: &UpdateManifest,
    current_version: &str,
    asset_key: &str,
) -> Result<Option<UpdateCandidate>, UpdateError> {
    if !should_offer(&manifest.version, current_version) {
        return Ok(None);
    }
    let asset = manifest
        .assets
        .get(asset_key)
        .cloned()
        .ok_or(UpdateError::NoAsset)?;
    Ok(Some(UpdateCandidate {
        version: manifest.version.clone(),
        notes: manifest.notes.clone(),
        asset,
    }))
}

/// 下载进度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// 已下载的字节数。
    pub downloaded: u64,
    /// 总字节数（服务器没给 Content-Length 时是 0，表示不知道）。
    pub total: u64,
}

impl Progress {
    /// 百分比（0-100）。总大小未知时返回 0。
    pub fn percent(&self) -> u8 {
        if self.total == 0 {
            return 0;
        }
        let ratio = (self.downloaded as f64 / self.total as f64 * 100.0).clamp(0.0, 100.0);
        ratio as u8
    }
}

/// 下载产物到 `dest`，边下边报进度，下载完核对 sha256。
///
/// * `expected_sha256`：清单里写的 sha256（十六进制）。给了就核对。
/// * `on_progress`：每次收到一块数据调一次。
///
/// 返回落盘的路径。
pub async fn download_asset(
    asset: &UpdateAsset,
    dest: &Path,
    expected_sha256: Option<&str>,
    mut on_progress: impl FnMut(Progress),
) -> Result<PathBuf, UpdateError> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(DOWNLOAD_TIMEOUT_SECS))
        .user_agent(concat!("meshlink/", env!("CARGO_PKG_VERSION")))
        .build()?;

    let response = client.get(&asset.url).send().await?.error_for_status()?;
    let total = response.content_length().unwrap_or(asset.size);
    let mut stream = response.bytes_stream();

    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut file = tokio::fs::File::create(dest).await?;
    let mut downloaded: u64 = 0;
    let mut hasher = sha2::Sha256::new();

    use futures_util::StreamExt;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
        downloaded += chunk.len() as u64;
        on_progress(Progress { downloaded, total });
    }
    file.flush().await?;

    if let Some(expected) = expected_sha256 {
        let actual = hex::encode(hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            // 对不上就别留着一个坏文件在磁盘上。
            let _ = tokio::fs::remove_file(dest).await;
            return Err(UpdateError::ChecksumMismatch);
        }
    }

    Ok(dest.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(version: &str, assets: &[(&str, &str)]) -> UpdateManifest {
        let mut map = BTreeMap::new();
        for (key, file) in assets {
            map.insert(
                (*key).to_string(),
                UpdateAsset {
                    file: (*file).to_string(),
                    url: format!("https://example.invalid/{file}"),
                    sha256: "00".repeat(32),
                    size: 1024,
                },
            );
        }
        UpdateManifest {
            version: version.to_string(),
            notes: String::new(),
            published_at: String::new(),
            assets: map,
        }
    }

    #[test]
    fn 版本号解析() {
        let v = Version::parse("0.2.0").expect("应能解析");
        assert_eq!((v.major, v.minor, v.patch), (0, 2, 0));
        assert!(v.pre.is_none());

        let v = Version::parse("v1.2").expect("少一段按 0 补");
        assert_eq!((v.major, v.minor, v.patch), (1, 2, 0));

        let v = Version::parse("0.3.0-beta.1").expect("带预发布后缀");
        assert_eq!(v.pre.as_deref(), Some("beta.1"));
        assert!(v.is_prerelease());

        assert!(Version::parse("").is_none());
        assert!(Version::parse("abc").is_none());
    }

    #[test]
    fn 新版本判定() {
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        // 预发布版在 semver 里确实比更低的正式版新。
        assert!(is_newer("0.3.0-beta.1", "0.2.0"));
        // 正式版比同主体的预发布版新。
        assert!(is_newer("0.3.0", "0.3.0-beta.1"));
        // 两个预发布版之间比后缀。
        assert!(is_newer("0.3.0-beta.2", "0.3.0-beta.1"));
        assert!(!is_newer("0.3.0-beta.1", "0.3.0-beta.2"));
        assert!(is_newer("0.3.0-beta.10", "0.3.0-beta.9"));
        // 认不出来的版本号一律说不新。
        assert!(!is_newer("garbage", "0.1.0"));
    }

    #[test]
    fn 预发布版不推给正式版用户() {
        // 正式版用户：预发布版不推。
        assert!(!should_offer("0.3.0-beta.1", "0.2.0"));
        // 预发布版用户：同一条线上的更新照推。
        assert!(should_offer("0.3.0-beta.2", "0.3.0-beta.1"));
        // 正式版照推。
        assert!(should_offer("0.3.0", "0.2.0"));
    }

    #[test]
    fn 资产键映射() {
        assert_eq!(asset_key_for("windows", "x86_64"), Some("windows-x86_64"));
        assert_eq!(asset_key_for("macos", "aarch64"), Some("macos-aarch64"));
        assert_eq!(asset_key_for("linux", "x86_64"), Some("linux-x86_64"));
        assert_eq!(
            asset_key_for("android", "aarch64"),
            Some("android-universal")
        );
        assert_eq!(asset_key_for("android", "arm"), Some("android-universal"));
        assert_eq!(asset_key_for("linux", "mips"), None);
    }

    #[test]
    fn 用清单判断() {
        let m = manifest(
            "0.2.0",
            &[("windows-x86_64", "meshlink_0.2.0_x64-setup.exe")],
        );
        // 比当前新，且本平台有产物。
        let hit = check_with_manifest(&m, "0.1.0", "windows-x86_64")
            .expect("不该报错")
            .expect("应该有更新");
        assert_eq!(hit.version, "0.2.0");
        assert_eq!(hit.asset.file, "meshlink_0.2.0_x64-setup.exe");

        // 不比当前新。
        assert!(check_with_manifest(&m, "0.2.0", "windows-x86_64")
            .expect("不该报错")
            .is_none());

        // 新，但本平台没产物。
        let err = check_with_manifest(&m, "0.1.0", "linux-x86_64").expect_err("该报没有产物");
        assert!(matches!(err, UpdateError::NoAsset));
    }

    #[test]
    fn 进度百分比() {
        assert_eq!(
            Progress {
                downloaded: 0,
                total: 0
            }
            .percent(),
            0
        );
        assert_eq!(
            Progress {
                downloaded: 50,
                total: 100
            }
            .percent(),
            50
        );
        assert_eq!(
            Progress {
                downloaded: 100,
                total: 100
            }
            .percent(),
            100
        );
        // 超过总长也不能超过 100。
        assert_eq!(
            Progress {
                downloaded: 120,
                total: 100
            }
            .percent(),
            100
        );
    }
}
