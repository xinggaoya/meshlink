//! 日志：同时写 **stdout** 与 `<data_dir>/meshlinkd.log`。
//!
//! 日志文件按大小轮转（默认 10 MB），保留 3 份：
//!
//! ```text
//! meshlinkd.log      ← 当前
//! meshlinkd.log.1    ← 上一份
//! meshlinkd.log.2    ← 上上一份
//! ```
//!
//! 轮转是自己写的（`tracing-appender` 只有按时间轮转，没有按大小），
//! 所以「轮转」这件事能单独测。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::prelude::*;
use tracing_subscriber::EnvFilter;

/// 日志文件名。
pub const LOG_FILE_NAME: &str = "meshlinkd.log";

/// 单个日志文件的最大字节数（10 MB）。
pub const MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;

/// 保留几份日志文件（**含**当前文件）。
pub const KEEP_FILES: usize = 3;

/// 初始化日志（stdout + 日志文件）。
pub fn init(dir: &Path) -> io::Result<()> {
    let file = LogFile::open(dir)?;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stdout))
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(file),
        )
        .with(filter)
        .try_init()
        .map_err(|err| io::Error::new(io::ErrorKind::AlreadyExists, err.to_string()))
}

/// 日志文件句柄（内部加锁，可以克隆后交给 `tracing`）。
#[derive(Clone)]
pub struct LogFile {
    inner: Arc<Mutex<LogState>>,
}

/// 日志文件的内部状态。
struct LogState {
    /// 当前写的文件。
    path: PathBuf,
    /// 文件句柄。
    file: File,
    /// 已经写了多少字节。
    size: u64,
    /// 超过多少字节就轮转。
    max_bytes: u64,
}

impl LogFile {
    /// 打开（或创建）`<dir>/meshlinkd.log`。
    pub fn open(dir: &Path) -> io::Result<Self> {
        Self::open_with_max(dir, MAX_LOG_BYTES)
    }

    /// 打开日志文件，并指定轮转阈值（测试用小阈值）。
    pub fn open_with_max(dir: &Path, max_bytes: u64) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let path = dir.join(LOG_FILE_NAME);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            inner: Arc::new(Mutex::new(LogState {
                path,
                file,
                size,
                max_bytes,
            })),
        })
    }

    /// 日志文件的路径。
    pub fn path(&self) -> PathBuf {
        self.inner.lock().expect("日志锁中毒了").path.clone()
    }

    /// 轮转一次：`.2` 删掉、`.1` 变成 `.2`、当前文件变成 `.1`。
    fn rotate(state: &mut LogState) -> io::Result<()> {
        // 最老的那份直接删掉。
        let oldest = rotated_path(&state.path, KEEP_FILES - 1);
        if oldest.exists() {
            fs::remove_file(&oldest)?;
        }
        // 往回数：`.1` → `.2`。
        for index in (1..KEEP_FILES - 1).rev() {
            let from = rotated_path(&state.path, index);
            let to = rotated_path(&state.path, index + 1);
            if from.exists() {
                fs::rename(&from, &to)?;
            }
        }
        // 当前文件 → `.1`。
        let first = rotated_path(&state.path, 1);
        fs::rename(&state.path, &first)?;

        // 重新开一个空文件。
        state.file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&state.path)?;
        state.size = 0;
        Ok(())
    }
}

impl Write for LogFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut state = self.inner.lock().expect("日志锁中毒了");
        // 写之前先看看会不会超限（超了就先轮转）。
        if state.size > 0 && state.size + buf.len() as u64 > state.max_bytes {
            LogFile::rotate(&mut state)?;
        }
        let written = state.file.write(buf)?;
        state.size += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut state = self.inner.lock().expect("日志锁中毒了");
        state.file.flush()
    }
}

impl<'a> MakeWriter<'a> for LogFile {
    type Writer = LogFile;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// 轮转出来的文件名（`<原名>.1`、`<原名>.2` …）。
pub fn rotated_path(path: &Path, index: usize) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| LOG_FILE_NAME.to_string());
    path.with_file_name(format!("{name}.{index}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 轮转文件名：`<原名>.1`。
    #[test]
    fn rotated_names_are_suffixed() {
        let path = Path::new("/tmp/x/meshlinkd.log");
        assert_eq!(rotated_path(path, 1), Path::new("/tmp/x/meshlinkd.log.1"));
        assert_eq!(rotated_path(path, 2), Path::new("/tmp/x/meshlinkd.log.2"));
    }

    /// 轮转：保留 3 份（当前 + `.1` + `.2`），最老的被删掉。
    #[test]
    fn rotation_keeps_three_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LOG_FILE_NAME);

        // 造两份「历史」文件 + 当前文件。
        fs::write(rotated_path(&path, 1), "old-1").unwrap();
        fs::write(rotated_path(&path, 2), "old-2").unwrap();
        fs::write(&path, "current").unwrap();

        let log = LogFile::open(dir.path()).unwrap();
        {
            let mut state = log.inner.lock().unwrap();
            LogFile::rotate(&mut state).unwrap();
        }

        // 当前文件空了，`.1` 是刚才那份，`.2` 是原来的 `.1`。
        assert_eq!(fs::read_to_string(&path).unwrap(), "");
        assert_eq!(
            fs::read_to_string(rotated_path(&path, 1)).unwrap(),
            "current"
        );
        assert_eq!(fs::read_to_string(rotated_path(&path, 2)).unwrap(), "old-1");
        // 原来的 `.2`（最老的那份）被删了。
        assert!(!rotated_path(&path, 3).exists(), "第 4 份不该存在");
        let left: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| fs::read_to_string(entry.path()).unwrap_or_default())
            .collect();
        assert!(
            !left.iter().any(|text| text.contains("old-2")),
            "最老的那份应该被删掉：{left:?}"
        );
    }

    /// 写日志：内容真的落到文件里。
    #[test]
    fn writes_go_to_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = LogFile::open(dir.path()).unwrap();
        log.write_all(b"hello\n").unwrap();
        log.flush().unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(LOG_FILE_NAME)).unwrap(),
            "hello\n"
        );
    }

    /// 超过阈值就轮转（用小阈值代替 10 MB）。
    #[test]
    fn writing_past_the_threshold_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = LogFile::open_with_max(dir.path(), 16).unwrap();
        log.write_all(b"0123456789").unwrap();
        log.flush().unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(LOG_FILE_NAME)).unwrap(),
            "0123456789"
        );

        // 再写就超了 → 先轮转，当前文件重新开始。
        log.write_all(b"abcdefghij").unwrap();
        log.flush().unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(LOG_FILE_NAME)).unwrap(),
            "abcdefghij"
        );
        assert_eq!(
            fs::read_to_string(rotated_path(&dir.path().join(LOG_FILE_NAME), 1)).unwrap(),
            "0123456789"
        );
    }
}
