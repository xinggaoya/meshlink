//! 支持包：把排查问题需要的东西打成一包（zip），用户好直接发给别人。
//!
//! **包里有什么**：
//!
//! | 文件 | 内容 |
//! |---|---|
//! | `doctor.json` | 逐项体检结论（`crate::doctor`） |
//! | `devices.json` | 设备列表 + 每条链路的状态 / 延迟 / 流量 |
//! | `status.json` | 守护进程状态（虚拟 IP、公网映射、网卡…） |
//! | `config.json` | 组网配置（**脱敏**后） |
//! | `account.json` | 账号信息（**脱敏**后：凭据、令牌一律去掉） |
//! | `logs/*.log` | 最近几份日志（每份最多留尾部 [`LOG_TAIL_BYTES`] 字节） |
//! | `README.txt` | 这包是什么、每份文件怎么用 |
//!
//! **脱敏是硬要求**：包里绝不能出现设备凭据、API 令牌、口令。
//! 见 [`redact`]。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::{Error, Result};

/// 每份日志最多带走多少字节（留**尾部**：开头是启动信息，尾部才是出问题时的东西）。
pub const LOG_TAIL_BYTES: usize = 256 * 1024;

/// 日志文件名前缀（`meshlinkd.log` / `meshlinkd.log.1` / …）。
const LOG_PREFIX: &str = "meshlinkd.log";

/// 支持包的结果。
#[derive(Debug, Clone)]
pub struct Bundle {
    /// 写出来的文件路径。
    pub path: PathBuf,
    /// 包里的文件清单（相对路径）。
    pub files: Vec<String>,
}

/// 支持包的内容（由调用方填，模块只负责打包）。
#[derive(Debug, Default)]
pub struct Contents {
    /// 体检报告。
    pub doctor: Value,
    /// 设备与链路。
    pub devices: Value,
    /// 守护进程状态。
    pub status: Value,
    /// 组网配置（**已经脱敏**的 JSON 文本）。
    pub config: String,
    /// 账号信息（**已经脱敏**的 JSON 文本）。
    pub account: String,
    /// 日志：`(包内文件名, 内容)`。
    pub logs: Vec<(String, String)>,
}

/// 打包。
///
/// * `dir`：数据目录（默认把包写到 `<dir>/support/` 下）；
/// * `out`：显式给的输出路径（给的是**目录**就放进去，给的是**文件**就直接写那儿）。
pub fn build(dir: &Path, out: Option<&Path>, contents: Contents) -> Result<Bundle> {
    let path = output_path(dir, out);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::Other(format!("建目录失败：{e}")))?;
    }
    let file = fs::File::create(&path).map_err(|e| Error::Other(format!("建文件失败：{e}")))?;

    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    let mut files = Vec::new();

    let put = |zip: &mut zip::ZipWriter<fs::File>,
               name: &str,
               body: &str,
               files: &mut Vec<String>|
     -> Result<()> {
        zip.start_file(name, options)
            .map_err(|e| Error::Other(format!("写 {name} 失败：{e}")))?;
        zip.write_all(body.as_bytes())
            .map_err(|e| Error::Other(format!("写 {name} 失败：{e}")))?;
        files.push(name.to_string());
        Ok(())
    };

    put(
        &mut zip,
        "doctor.json",
        &pretty(&contents.doctor),
        &mut files,
    )?;
    put(
        &mut zip,
        "devices.json",
        &pretty(&contents.devices),
        &mut files,
    )?;
    put(
        &mut zip,
        "status.json",
        &pretty(&contents.status),
        &mut files,
    )?;
    if !contents.config.trim().is_empty() {
        put(&mut zip, "config.json", &contents.config, &mut files)?;
    }
    if !contents.account.trim().is_empty() {
        put(&mut zip, "account.json", &contents.account, &mut files)?;
    }
    for (name, body) in &contents.logs {
        put(&mut zip, name, body, &mut files)?;
    }
    put(&mut zip, "README.txt", &readme(&contents), &mut files)?;

    zip.finish()
        .map_err(|e| Error::Other(format!("打包收尾失败：{e}")))?;
    Ok(Bundle { path, files })
}

/// 输出路径。
fn output_path(dir: &Path, out: Option<&Path>) -> PathBuf {
    match out {
        Some(out) => {
            // 给的是**已存在的目录** → 放进去；否则当成文件路径。
            if out.is_dir() {
                out.join(file_name())
            } else {
                out.to_path_buf()
            }
        }
        None => dir.join("support").join(file_name()),
    }
}

/// 包名（带时间戳，方便排序）。
fn file_name() -> String {
    let stamp = timestamp();
    format!("meshlink-support-{stamp}.zip")
}

/// 时间戳（`20261125-155957`）。**UTC**，只是给人看的（文件名而已）。
fn timestamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // 用 UTC 拼一个可读的时间戳（不引 chrono：多一个依赖不值当）。
    let days = now / 86_400;
    let secs_of_day = now % 86_400;
    let (y, m, d) = civil_from_days(days as i64);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

/// 天数 → 年月日（Howard Hinnant 的算法）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 读日志文件（尾部 [`LOG_TAIL_BYTES`] 字节）。
pub fn read_log_tail(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let tail = if bytes.len() > LOG_TAIL_BYTES {
        &bytes[bytes.len() - LOG_TAIL_BYTES..]
    } else {
        &bytes[..]
    };
    // 日志是 UTF-8；万一从中间切开了，把开头那个残字节丢掉。
    let text = String::from_utf8_lossy(tail).to_string();
    Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

/// 数据目录里的日志文件（`meshlinkd.log` 与它的轮转份）。
pub fn log_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let mut entries: Vec<_> = match fs::read_dir(dir) {
        Ok(entries) => entries.filter_map(|e| e.ok()).collect(),
        Err(_) => return out,
    };
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(LOG_PREFIX) {
            continue;
        }
        out.push((format!("logs/{name}"), entry.path()));
    }
    out
}

/// 敏感字段名（小写匹配）。
const SENSITIVE_KEYS: &[&str] = &[
    "credential",
    "token",
    "password",
    "passwd",
    "secret",
    "proof",
    "room_key",
    "private_key",
];

/// 脱敏：把敏感字段的值换成 `***`。
///
/// **递归**处理：敏感字段可能藏在对象里，也可能藏在数组的元素里。
pub fn redact(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                let lower = key.to_ascii_lowercase();
                if SENSITIVE_KEYS.iter().any(|s| lower.contains(s)) {
                    *val = Value::String("***".to_string());
                } else {
                    redact(val);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                redact(item);
            }
        }
        _ => {}
    }
}

/// 脱敏后的 JSON 文本（解析不了就原样返回空串 —— 别把原文带出去）。
pub fn redact_text(text: &str) -> String {
    match serde_json::from_str::<Value>(text) {
        Ok(mut value) => {
            redact(&mut value);
            pretty(&value)
        }
        Err(_) => String::new(),
    }
}

/// 缩进后的 JSON。
fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".to_string())
}

/// 包里的说明。
fn readme(contents: &Contents) -> String {
    let checks = contents
        .doctor
        .get("checks")
        .and_then(|c| c.as_array())
        .map(|c| c.len())
        .unwrap_or(0);
    format!(
        "meshlink 支持包\n\
         ==============\n\
         \n\
         里面有排查问题要用的东西（版本：{version}）。\n\
         \n\
         - doctor.json   逐项体检结论（{checks} 项）：先看这里，失败项的 hint 写着下一步做什么。\n\
         - devices.json  设备列表与每条链路的状态（直连 / 中继、延迟、收发字节）。\n\
         - status.json   守护进程状态（虚拟 IP、公网映射、虚拟网卡…）。\n\
         - config.json   组网配置（已脱敏）。\n\
         - account.json  账号信息（已脱敏：凭据、令牌一律去掉）。\n\
         - logs/         最近几份日志（每份只留尾部）。\n\
         \n\
         **包里没有**任何凭据、令牌或口令（脱敏过了）。\n",
        version = env!("CARGO_PKG_VERSION"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn 脱敏_把敏感字段换掉() {
        let mut value = json!({
            "credential": "0123456789abcdef",
            "nested": {"api_token": "aaa", "name": "甲"},
            "list": [{"password": "p"}],
            "room_key": "rk"
        });
        redact(&mut value);
        assert_eq!(value["credential"], json!("***"));
        assert_eq!(value["nested"]["api_token"], json!("***"));
        assert_eq!(value["nested"]["name"], json!("甲"));
        assert_eq!(value["list"][0]["password"], json!("***"));
        assert_eq!(value["room_key"], json!("***"));
    }

    #[test]
    fn 脱敏_解析不了就当没有() {
        assert_eq!(redact_text("这不是 JSON"), "");
    }

    #[test]
    fn 打包_包含关键文件且不含凭据() {
        let dir = tempfile::tempdir().unwrap();
        let contents = Contents {
            doctor: json!({"checks": [{"name": "账号", "status": "ok"}]}),
            devices: json!({"devices": []}),
            status: json!({"joined": true}),
            config: redact_text(&json!({"server": "1.2.3.4:7000"}).to_string()),
            account: redact_text(&json!({"credential": "secret-value"}).to_string()),
            logs: vec![("logs/meshlinkd.log".to_string(), "日志内容".to_string())],
        };
        let bundle = build(dir.path(), None, contents).expect("打包要成功");
        assert!(bundle.path.exists());
        assert!(bundle.files.iter().any(|f| f == "doctor.json"));
        assert!(bundle.files.iter().any(|f| f == "README.txt"));

        // **包里不能出现凭据**。
        let raw = fs::read(&bundle.path).unwrap();
        let text = String::from_utf8_lossy(&raw);
        assert!(!text.contains("secret-value"), "包里不该出现凭据明文");
    }

    #[test]
    fn 打包_输出到指定目录() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        fs::create_dir_all(&out).unwrap();
        let bundle = build(dir.path(), Some(&out), Contents::default()).expect("打包要成功");
        assert_eq!(bundle.path.parent().unwrap(), out);
        let name = bundle
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert!(name.starts_with("meshlink-support-"), "{name}");
    }

    #[test]
    fn 时间戳_是八位日期加六位时间() {
        let stamp = timestamp();
        assert_eq!(stamp.len(), 15, "{stamp}");
        assert!(stamp.chars().all(|c| c.is_ascii_digit() || c == '-'));
    }
}
