//! Web 控制台：守护进程内置的浏览器界面。
//!
//! **为什么内置**：Linux / macOS 上的界面只要这一份就够用了 ——
//! 无桌面的机器（NAS）装个浏览器标签页就能操作，
//! 不用为了「有个界面」去打包原生应用。
//!
//! **静态资源从磁盘读**（不嵌进二进制）：界面那一坨 JS 有几百 KB，
//! 塞进二进制会让每次编译都慢一截，而且升级界面不用重编守护进程。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use meshlink_core::api;

use crate::app::App;
use crate::error::{Error, Result};

/// Web 控制台的启动参数。
#[derive(Debug, Clone)]
pub struct WebOptions {
    /// 监听地址（**默认只监听回环**）。
    pub addr: std::net::SocketAddr,
    /// 静态资源目录（不给就按约定位置找）。
    pub root: Option<PathBuf>,
}

/// 这个地址是不是只在本机（回环）。
///
/// **规格要求**：Web 控制台默认只监听回环；改到别的地址要**明写**
/// 「这等于把控制权开到网络上」。
pub fn is_loopback(addr: std::net::SocketAddr) -> bool {
    addr.ip().is_loopback()
}

/// 找 Web 资源目录。
///
/// **顺序**（第一个存在且是目录的胜出）：
///
/// 1. 显式指定的；
/// 2. `<可执行文件所在目录>/web`（开发模式与「二进制与界面放一起」的打包）；
/// 3. `<可执行文件所在目录>/../share/meshlink/web`（Linux 的 `/usr/bin/../share/meshlink/web`、
///    macOS 的 `/usr/local/bin/../share/meshlink/web`）；
/// 4. `<数据目录>/web`。
pub fn resolve_root(explicit: Option<&Path>, exe_dir: &Path, data_dir: &Path) -> Result<PathBuf> {
    if let Some(root) = explicit {
        if !root.is_dir() {
            return Err(Error::Other(format!(
                "Web 资源目录不存在：{}",
                root.display()
            )));
        }
        return Ok(root.to_path_buf());
    }

    let candidates = vec![
        exe_dir.join("web"),
        exe_dir
            .join("..")
            .join("share")
            .join("meshlink")
            .join("web"),
        data_dir.join("web"),
    ];

    for candidate in &candidates {
        if candidate.is_dir() {
            return Ok(candidate.clone());
        }
    }

    Err(Error::Other(format!(
        "找不到 Web 资源目录（找过：{}）；用 --web-root 指一个（里面要有 index.html）",
        candidates
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("、")
    )))
}

/// 起 Web 控制台（一直跑到进程结束）。
pub async fn serve(app: Arc<App>, token: String, opts: WebOptions) -> Result<()> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let data_dir = app.dir().clone();
    let root = resolve_root(opts.root.as_deref(), &exe_dir, &data_dir)?;

    // 串流帧的数据源（**在把 app 拿去做 handler 之前**取出来）。
    let frames: Arc<dyn api::web::DesktopFrameSource> = app.desktop_frame_source();
    let handler: Arc<dyn api::ApiHandler> = app;
    let options = api::web::WebOptions {
        addr: opts.addr,
        token,
        root,
    };
    api::web::serve_web_with_frames(options, handler, Some(frames))
        .await
        .map_err(|err| Error::Other(err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 资源目录按顺序找() {
        let tmp = tempfile::tempdir().unwrap();
        let exe_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        // 两个候选都在 → 取**靠前**的那个（exe 目录下的）。
        let candidate = exe_dir.join("web");
        std::fs::create_dir_all(&candidate).unwrap();
        std::fs::create_dir_all(data_dir.join("web")).unwrap();
        let found = resolve_root(None, &exe_dir, &data_dir).unwrap();
        assert_eq!(found, candidate);
    }

    #[test]
    fn exe_目录下没有就找数据目录() {
        let tmp = tempfile::tempdir().unwrap();
        let exe_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let candidate = data_dir.join("web");
        std::fs::create_dir_all(&candidate).unwrap();
        let found = resolve_root(None, &exe_dir, &data_dir).unwrap();
        assert_eq!(found, candidate);
    }

    #[test]
    fn 显式指定优先() {
        let tmp = tempfile::tempdir().unwrap();
        let explicit = tmp.path().join("mine");
        std::fs::create_dir_all(&explicit).unwrap();
        let found = resolve_root(Some(&explicit), tmp.path(), tmp.path()).unwrap();
        assert_eq!(found, explicit);
    }

    /// 回环判定：只有 127.0.0.0/8 与 ::1 算「只在本机」。
    #[test]
    fn 回环判定对() {
        assert!(is_loopback("127.0.0.1:47831".parse().unwrap()));
        assert!(is_loopback("[::1]:47831".parse().unwrap()));
        assert!(!is_loopback("0.0.0.0:47831".parse().unwrap()));
        assert!(!is_loopback("192.168.1.10:47831".parse().unwrap()));
    }

    #[test]
    fn 找不到要说清楚() {
        let tmp = tempfile::tempdir().unwrap();
        let err = resolve_root(None, tmp.path(), tmp.path()).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("Web"), "错误里要提 Web：{text}");
        assert!(text.contains("--web-root"), "错误里要说怎么指定：{text}");
    }

    #[test]
    fn 显式指定但目录不存在要报错() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("没有这个");
        let err = resolve_root(Some(&missing), tmp.path(), tmp.path()).unwrap_err();
        assert!(err.to_string().contains("不存在"), "unexpected: {err}");
    }
}
