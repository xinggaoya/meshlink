//! 桌面端的日志：写 `<数据目录>/meshlink-desktop.log`（**按大小轮转**）。
//!
//! ## 为什么必须有
//!
//! 桌面端是 **GUI 程序**（`windows_subsystem = "windows"`，没有控制台）——
//! `tracing` 默认写 stdout，**一个字都看不到**。真机排障全靠守护进程的日志，
//! 而串流的大多数故障（抓屏失败、桥连不上、会话握手挂了）恰恰发生在桌面端。
//!
//! 数据目录与守护进程同一个（`api::paths::data_dir`）：
//! 服务身份跑时在 `%ProgramData%\meshlink`，文件里能直接看到两边的日志对时间线。
//!
//! ## 为什么按大小轮转
//!
//! 这里的文档一直写着「5 MB 轮转」，实现却是 `rolling::never`（从不轮转）——
//! 真机上抓屏循环空转刷日志，**30 分钟写满 15.8 GB**。任何循环里的日志都可能被
//! 意外的错误放大，日志文件必须有硬上限。

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// 单个日志文件的上限（8 MiB）。
const MAX_BYTES: u64 = 8 * 1024 * 1024;

/// 轮转保留的份数（不含当前文件）；连同当前文件最多占 `KEEP + 1` 份。
const KEEP: usize = 3;

/// 日志文件名。
const FILE_NAME: &str = "meshlink-desktop.log";

/// 初始化日志（进程序早段调用一次）。
///
/// * 文件：`<data_dir>/meshlink-desktop.log`，单份 8 MiB，写满轮转为 `.1`…`.3`；
/// * 控制台：调试构建才开（release 是 GUI，没有控制台可看）；
/// * 过滤：默认 `info`，环境变量 `MESHLINK_DESKTOP_LOG` 可覆盖（如 `debug`）。
pub fn init() {
    let dir = data_dir();
    if let Err(err) = std::fs::create_dir_all(&dir) {
        // 连目录都建不出来（权限被收走之类）—— 日志退化为只写 stderr。
        eprintln!("建日志目录失败（{}）：{err}", dir.display());
    }

    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,openh264=warn"));

    // 文件端（非阻塞：日志先缓冲，后台线程落盘）。
    let (file_writer, guard) = match SizeRotatingFile::new(&dir, FILE_NAME, MAX_BYTES, KEEP) {
        Ok(rotating) => tracing_appender::non_blocking(rotating),
        Err(err) => {
            eprintln!("打开日志文件失败（{}）：{err}", dir.display());
            tracing_appender::non_blocking(std::io::sink())
        }
    };
    // **guard 不能丢**：丢了的话缓冲里的日志不落盘。泄漏它（程序生命周期 = 日志生命周期）。
    std::mem::forget(guard);
    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(file_writer)
        .with_ansi(false)
        .with_target(true);

    // 控制台端：调试构建才有意义（release 是 GUI，没控制台可看）。
    #[cfg(debug_assertions)]
    let console_layer = tracing_subscriber::fmt::layer().with_target(true);
    #[cfg(not(debug_assertions))]
    let console_layer = tracing_subscriber::fmt::layer().with_writer(std::io::sink);

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(console_layer)
        .try_init();
}

/// 日志目录（与守护进程同一个数据目录）。
fn data_dir() -> PathBuf {
    // **非提权视角**：桌面端永远不提权（仓库铁律），
    // 用「普通用户」的那份数据目录 —— 与守护进程（提权跑）那份不同，
    // 但日志各记各的反而好对时间线。
    meshlink_core::api::paths::data_dir(false, None)
}

/// 按大小轮转的日志文件：当前文件写满 `max_bytes` 就改名为 `<名字>.1`，
/// 旧的 `.1`→`.2`…，最老的一份删掉，最多保留 `keep` 份。
struct SizeRotatingFile {
    /// 当前文件路径。
    path: PathBuf,
    /// 当前文件（第一次写入时才打开）。
    file: Option<std::fs::File>,
    /// 当前文件已写入的字节数。
    written: u64,
    /// 单份上限。
    max_bytes: u64,
    /// 轮转保留的份数。
    keep: usize,
}

impl SizeRotatingFile {
    /// 建一个轮转文件。
    ///
    /// 打开时已有的文件若已经超限（上一版从不轮转留下的巨型文件），先轮转掉。
    fn new(dir: &Path, filename: &str, max_bytes: u64, keep: usize) -> io::Result<Self> {
        let mut this = Self {
            path: dir.join(filename),
            file: None,
            written: 0,
            max_bytes,
            keep: keep.max(1),
        };
        if this.path.try_exists()? && std::fs::metadata(&this.path)?.len() > max_bytes {
            this.rotate()?;
        }
        Ok(this)
    }

    /// 第 `index` 份旧日志的路径（`index ≥ 1`）。
    fn sibling(&self, index: usize) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(format!(".{index}"));
        PathBuf::from(name)
    }

    /// 把当前文件转成 `.1`，其余顺延，最老的删掉。
    fn rotate(&mut self) -> io::Result<()> {
        self.file = None;
        self.written = 0;
        for index in (1..self.keep).rev() {
            let from = self.sibling(index);
            if from.try_exists()? {
                let to = self.sibling(index + 1);
                let _ = std::fs::remove_file(&to);
                std::fs::rename(&from, &to)?;
            }
        }
        if self.path.try_exists()? {
            std::fs::rename(&self.path, self.sibling(1))?;
        }
        Ok(())
    }

    /// 没打开就打开（追加），并记下已有的字节数。
    fn ensure_open(&mut self) -> io::Result<()> {
        if self.file.is_none() {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            self.written = file.metadata()?.len();
            self.file = Some(file);
        }
        Ok(())
    }
}

impl Write for SizeRotatingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.ensure_open()?;
        // 这一行写下去会超限 → 先轮转（单行再长也只占一份，不会死循环）。
        if self.written > 0 && self.written + buf.len() as u64 > self.max_bytes {
            self.rotate()?;
            self.ensure_open()?;
        }
        let file = self.file.as_mut().expect("ensure_open 之后一定打开了文件");
        let written = file.write(buf)?;
        self.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.file.as_mut() {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个测试用自己的临时目录（按进程号 + 名字区分，互不干扰）。
    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("meshlink-log-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        dir
    }

    /// **写满上限就轮转，份数有上限**（真机刷 15.8 GB 的教训）。
    #[test]
    fn 写满上限就轮转且份数有上限() {
        let dir = temp_dir("rotate");
        let mut file = SizeRotatingFile::new(&dir, "app.log", 100, 2).expect("建轮转文件");
        let line = [b'x'; 30];
        // 600 字节 → 至少 5 次轮转。
        for _ in 0..20 {
            file.write_all(&line).expect("写日志");
        }
        file.flush().expect("刷盘");
        drop(file);

        // 当前 + `.1` + `.2`，不能有 `.3`。
        for name in ["app.log", "app.log.1", "app.log.2"] {
            let size = std::fs::metadata(dir.join(name))
                .unwrap_or_else(|err| panic!("{name} 应该存在：{err}"))
                .len();
            assert!(size <= 100, "{name} 有 {size} 字节，超过上限");
        }
        assert!(!dir.join("app.log.3").exists(), "只保留 2 份，不该有 .3");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **打开时已经超限的旧文件先轮转掉**（不轮转的老版本留下的）。
    #[test]
    fn 已超限的旧文件打开时先轮转掉() {
        let dir = temp_dir("oversized");
        std::fs::write(dir.join("app.log"), vec![b'o'; 500]).expect("造一个超限的旧文件");
        let mut file = SizeRotatingFile::new(&dir, "app.log", 100, 2).expect("建轮转文件");
        file.write_all(b"new").expect("写新日志");
        drop(file);
        assert_eq!(
            std::fs::metadata(dir.join("app.log.1"))
                .expect("旧文件应转存为 .1")
                .len(),
            500
        );
        assert_eq!(
            std::fs::metadata(dir.join("app.log"))
                .expect("当前文件是新开的")
                .len(),
            3
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
