//! Windows 服务：把守护进程托管给 SCM（开机自启）。
//!
//! **为什么用服务，不用计划任务**：
//!
//! * 计划任务要靠 `/TR "路径 带空格"` 转义 —— 实测**很容易写错**
//!   （`schtasks` 会把 `C:\Program Files\...` 拆成 `C:\Program` + 参数，
//!   任务能建成功但永远启动失败，界面只显示「守护进程没起来」）；
//! * 服务的启动 / 停止 / 开机自启都由 SCM 托管，状态可查、错误可见；
//! * 服务以 **LocalSystem** 身份跑 → 建虚拟网卡、加路由、改防火墙都不需要提权。
//!
//! 服务名：`meshlinkd`（与老版本计划任务同名，老任务由安装包删掉）。
//!
//! 入口：
//!
//! ```text
//! meshlinkd service install     # 装服务（管理员）+ 立刻启动；已存在则「停 → 删 → 重装」
//! meshlinkd service uninstall   # 停服务 + 删服务
//! meshlinkd service start       # 启动
//! meshlinkd service stop        # 停止
//! meshlinkd service restart     # 重启（升级后换二进制用）
//! meshlinkd service status      # 看状态
//! meshlinkd service run         # 服务入口（由 SCM 拉起，不要手工跑）
//! ```
//!
//! **升级 / 重装怎么走**：安装包在装之前先 `service stop`（正在运行的服务会占着
//! 文件，装不进去），装完再 `service install` —— 老的删掉、新的按新路径重建并启动。
//! 所以**升级不需要用户做任何事**，也不会出现「服务还指着旧路径」的情况。
//!
//! ## 平台实现放在哪
//!
//! 这个文件里**只有跨平台的部分**（服务名、状态枚举、命令行、纯函数）。
//! 真正碰系统服务管理器的代码全在子模块里：
//!
//! * [`windows`]（`service/windows.rs`）—— Windows（SCM）；
//! * [`linux`]（`service/linux.rs`）—— Linux（systemd）；
//! * [`macos`]（`service/macos.rs`）—— macOS（LaunchDaemon）；
//! * [`other`]（`service/other.rs`）—— 其它平台的桩（返回「不支持服务托管」）。
//!
//! **为什么这么拆**：`windows-service` 这个依赖只在
//! `[target.'cfg(windows)'.dependencies]` 里声明，非 Windows 上**连类型都不存在**
//! —— 平台代码跟跨平台代码混在一个文件里时，一处漏门禁就整个 crate 在
//! Linux / macOS / Android 上编译不过（本仓库踩过一次）。
//! 拆开之后，「非 Windows 能编译」是**结构上**保证的，不靠人记得加 `#[cfg]`。
//!
//! **Linux / macOS 的模块在所有平台都编译**：里面的「命令拼装 / 单元渲染 /
//! 输出解析」是纯函数，在 Windows CI 上就能测（只有「真的执行命令」的部分
//! 按平台门禁）。

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use meshlink_core::api;

use crate::error::{Error, Result};

#[cfg(target_os = "windows")]
mod windows;

// Linux（systemd）与 macOS（launchd）的实现**在所有平台都编译**：
// 里面的「命令拼装 / 单元渲染 / 输出解析」是纯函数，在 Windows CI 上就能测；
// 只有「真的执行命令」的部分按平台门禁。
// （照 crates/meshlink-core/src/firewall/linux.rs 的做法。）
mod linux;
mod macos;

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
mod other;

#[cfg(target_os = "windows")]
use windows as imp;

#[cfg(target_os = "linux")]
use linux as imp;

#[cfg(target_os = "macos")]
use macos as imp;

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
use other as imp;

/// 服务名。
pub const SERVICE_NAME: &str = "meshlinkd";

/// 服务显示名（任务管理器里看到的）。
pub const SERVICE_DISPLAY_NAME: &str = "meshlink 守护进程";

/// 服务描述。
pub const SERVICE_DESCRIPTION: &str = "meshlink 组网守护进程：虚拟网卡、链路与本地 API";

/// 服务状态（给界面 / 命令行看的）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    /// 没装这个服务。
    NotInstalled,
    /// 装了但没在跑。
    Stopped,
    /// 正在跑。
    Running,
    /// 状态不认识（启动中 / 停止中）。
    Unknown,
}

impl ServiceState {
    /// 中文标签。
    pub fn label(self) -> &'static str {
        match self {
            ServiceState::NotInstalled => "未安装",
            ServiceState::Stopped => "已停止",
            ServiceState::Running => "运行中",
            ServiceState::Unknown => "未知",
        }
    }

    /// 机器可读的状态名（回给客户端的 `state` 字段）。
    pub fn as_str(self) -> &'static str {
        match self {
            ServiceState::NotInstalled => "not_installed",
            ServiceState::Stopped => "stopped",
            ServiceState::Running => "running",
            ServiceState::Unknown => "unknown",
        }
    }
}

/// 这个平台支不支持服务托管（Windows / Linux / macOS 支持）。
pub const SUPPORTED: bool = cfg!(any(
    target_os = "windows",
    target_os = "linux",
    target_os = "macos"
));

/// 服务在 SCM 里的启动命令长什么样（纯函数，测试 / 文档用）。
///
/// **注意**：建服务时**不要**自己拼这个串再塞进 `executable_path` ——
/// `windows-service` 库会自己给路径加引号、把参数拼在后面，
/// 自己先加一层引号会被再转义一次（`\"C:\...exe\" service run`）→
/// SCM 找不到文件 → 服务启动失败。
///
/// 这个函数给出的是**最终结果**：路径带空格时带引号，参数不带。
pub fn image_path(exe: &Path, args: &[&str]) -> String {
    let mut out = format!("\"{}\"", exe.display());
    for arg in args {
        out.push(' ');
        out.push_str(arg);
    }
    out
}

/// 服务入口的命令行参数（`service run`）。
///
/// `forward_lan_listen` = 允许把转发监听开在非回环地址上 ——
/// **写进服务的启动参数**，也就是**运维级别**的决定（改它要重装服务）。
pub fn run_arguments(forward_lan_listen: bool) -> Vec<String> {
    let mut args = vec!["service".to_string(), "run".to_string()];
    if forward_lan_listen {
        args.push("--forward-lan-listen".to_string());
    }
    args
}

/// 装服务（管理员权限）+ 立刻启动。
///
/// **幂等**：服务已经存在时（升级 / 重装）→ 先停、再删、再按当前路径重建 → 启动。
/// 这样服务指向的永远是**当前安装目录**里的二进制。
///
/// `exe_path` 默认用当前进程的可执行文件（安装包调用时就是它自己）。
///
/// `forward_lan_listen`：允许把转发监听开在非回环地址上（写进服务的启动参数）。
///
/// `copy`：把守护进程二进制复制到平台约定的安装目录
/// （Linux `/usr/bin/meshlinkd`、macOS `/usr/local/bin/meshlinkd`）。
/// **Windows 上忽略这个开关** —— 那边的二进制由安装包放置，
/// 服务直接指向它。
pub fn install(exe_path: Option<&Path>, forward_lan_listen: bool, copy: bool) -> Result<()> {
    ensure_supported()?;
    let exe = match exe_path {
        Some(path) => path.to_path_buf(),
        None => std::env::current_exe()
            .map_err(|err| Error::Other(format!("拿不到自己的可执行文件路径：{err}")))?,
    };
    if !exe.is_file() {
        return Err(Error::Other(format!(
            "服务要跑的执行文件不存在：{}",
            exe.display()
        )));
    }
    imp::install(&exe, forward_lan_listen, copy)
}

/// 停服务 + 删服务。
pub fn uninstall() -> Result<()> {
    ensure_supported()?;
    imp::uninstall()
}

/// 启动服务（**不需要管理员**：启动已装的服务谁都能做）。
pub fn start() -> Result<()> {
    ensure_supported()?;
    imp::start()
}

/// 停服务。
pub fn stop() -> Result<()> {
    ensure_supported()?;
    imp::stop()
}

/// 重启服务（升级后换二进制用）。
pub fn restart() -> Result<()> {
    ensure_supported()?;
    stop()?;
    // 等它真的停下来。
    for _ in 0..50 {
        if status()? == ServiceState::Stopped {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    start()
}

/// 服务状态。
pub fn status() -> Result<ServiceState> {
    imp::status()
}

/// **服务入口**：由 SCM 拉起时执行。
///
/// 里面跑的是和 `meshlinkd run` **完全一样**的守护进程逻辑
/// （见 [`crate::run::run_daemon`]），只是外层套了 SCM 的控制处理。
pub fn run_as_service(forward_lan_listen: bool) -> Result<()> {
    imp::run_as_service(forward_lan_listen)
}

/// 不支持的平台上明确报错（而不是「安静地什么都不做」）。
fn ensure_supported() -> Result<()> {
    if SUPPORTED {
        Ok(())
    } else {
        Err(Error::Other(
            "这个平台不支持服务托管（只实现了 Windows / Linux / macOS）".to_string(),
        ))
    }
}

/// 把守护进程二进制复制到安装位置。
///
/// **同一个文件就跳过复制** —— `std::fs::copy` 在源与目标是同一个文件时
/// 会把目标**截断成 0 字节**（std 的文档里明说了）。
/// 这不是理论问题：`meshlinkd service install` 从已安装的位置再跑一次时，
/// 源与目标就是同一个文件（`/usr/bin/meshlinkd`）——
/// 不挡一下就把用户的守护进程销毁了。
///
/// **先复制到同目录的临时文件再改名**：中途失败不会留下半个二进制。
// Windows 上不用（那边的二进制由安装包放置），但测试要用 —— 所以允许未使用。
#[allow(dead_code)]
pub(super) fn copy_binary(exe: &Path, target: &Path) -> Result<PathBuf> {
    if same_file(exe, target) {
        tracing::info!("守护进程已经在 {}（不复制）", target.display());
        return Ok(target.to_path_buf());
    }
    let tmp = target.with_extension("tmp-install");
    std::fs::copy(exe, &tmp)
        .map_err(|err| Error::Other(format!("复制守护进程到 {} 失败：{err}", tmp.display())))?;
    if target.exists() {
        // Windows 上 rename 不覆盖已存在的文件 → 先删。
        std::fs::remove_file(target)
            .map_err(|err| Error::Other(format!("删掉旧的 {} 失败：{err}", target.display())))?;
    }
    std::fs::rename(&tmp, target).map_err(|err| {
        Error::Other(format!(
            "把 {} 改名到 {} 失败：{err}",
            tmp.display(),
            target.display()
        ))
    })?;
    Ok(target.to_path_buf())
}

/// 两个路径是不是同一个文件（规范化后比较）。
#[allow(dead_code)]
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// 当前这个进程**就是**那个服务本身吗？
///
/// **为什么要在意**：服务托管的动作里有「停掉服务」——
/// 如果被停掉的正是我们自己，后面的步骤就执行不到了
/// （systemd 的默认 `KillMode=control-group` 还会把 cgroup 里的进程一起带走）。
/// 这时候要把「停 + 起」交给**脱离本进程**的 job 去做。
///
/// systemd 起的服务有 `INVOCATION_ID`，launchd 起的 LaunchDaemon 有
/// `XPC_SERVICE_NAME` —— 手工跑的守护进程两个都没有。
pub fn running_as_the_service() -> bool {
    is_service_invocation(
        std::env::var_os("INVOCATION_ID").as_deref(),
        std::env::var_os("XPC_SERVICE_NAME").as_deref(),
    )
}

/// 「有没有服务托管的环境变量」（纯函数，便于单测）。
///
/// **为什么单独拆出来**：环境变量是**环境**给的，单测不能假设
/// 「测试环境里没有 `INVOCATION_ID`」—— CI 的 runner 跑在 systemd 下面，
/// 那个变量**是有的**（照直环境变量写的测试会在 CI 上挂）。
/// 判定的规则写在这里，环境怎么给由调用方决定。
fn is_service_invocation(invocation_id: Option<&OsStr>, xpc_service_name: Option<&OsStr>) -> bool {
    invocation_id.is_some() || xpc_service_name.is_some()
}

/// 这个工具在不在 PATH 里（systemd / launchd 装了没有）。
// Windows 上用不到（那边只有 SCM），但单测要用 —— 所以允许未使用。
#[allow(dead_code)]
pub(super) fn tool_exists(name: &str) -> bool {
    let Ok(path) = std::env::var("PATH") else {
        return false;
    };
    tool_exists_in(&path, name)
}

/// 在给定的 PATH 里找工具（纯函数，便于单测）。
///
/// Windows 上可执行文件带 `.exe` 后缀，两个都试。
#[allow(dead_code)]
pub(super) fn tool_exists_in(path: &str, name: &str) -> bool {
    std::env::split_paths(path).any(|dir| {
        dir.join(name).is_file()
            || dir.join(format!("{name}.exe")).is_file()
            || dir.join(format!("{name}.cmd")).is_file()
    })
}

/// 执行一次服务操作，把结果整理成回给客户端的形状。
///
/// **错误也回给客户端**（`Err((code, message))`）：CLI 与 Web 要把原因显示出来，
/// 不能只给一个「失败了」。
///
/// **特权全在守护进程这边**：CLI 只是转发，systemd / launchd / SCM 的实际操作
/// 由守护进程以特权身份执行。
pub fn handle(
    action: api::ServiceAction,
    copy: bool,
) -> std::result::Result<api::ServiceStatus, (String, String)> {
    let outcome: Result<String> = match action {
        // **保留现有的「允许对外监听」设置** —— 那是运维级别的决定，
        // 故意**不在本地 API 里**（见 `run.rs` 里 `forward_lan_listen` 的注释）。
        // 要改它得在机器上直接跑 `meshlinkd service install --forward-lan-listen`（要 root）。
        api::ServiceAction::Install => {
            let keep = imp::current_forward_lan_listen();
            install(None, keep, copy).map(|()| {
                if running_as_the_service() {
                    "服务已重装（守护进程自己会被重启掉，连接断开是正常的）".to_string()
                } else {
                    "服务已装好并启动".to_string()
                }
            })
        }
        api::ServiceAction::Uninstall => uninstall().map(|()| "服务已卸掉".to_string()),
        api::ServiceAction::Start => start().map(|()| "服务已启动".to_string()),
        api::ServiceAction::Stop => stop().map(|()| "服务已停止".to_string()),
        // **重启会把守护进程自己带走** —— 它是那个被重启的服务。
        // 回不回得到这句话都不确定（很可能连接先断了），所以先写清楚。
        api::ServiceAction::Restart => {
            restart().map(|()| "服务已重启（守护进程自己也被重启了，连接断开是正常的）".to_string())
        }
        api::ServiceAction::Status => {
            // 查一次就够（后面那段还会再查一次状态）。
            let state = status().map_err(|err| (err.code().to_string(), err.to_string()))?;
            return Ok(api::ServiceStatus {
                state: state.as_str().to_string(),
                supported: SUPPORTED,
                message: format!("服务状态：{}", state.label()),
            });
        }
    };
    match outcome {
        Ok(message) => {
            let state = status().unwrap_or(ServiceState::Unknown);
            Ok(api::ServiceStatus {
                state: state.as_str().to_string(),
                supported: SUPPORTED,
                message,
            })
        }
        Err(err) => Err((err.code().to_string(), err.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn 服务名是_meshlinkd() {
        assert_eq!(SERVICE_NAME, "meshlinkd");
    }

    #[test]
    fn 路径带空格时要加引号() {
        let exe = PathBuf::from(r"C:\Program Files\meshlink\resources\meshlinkd.exe");
        let image = image_path(&exe, &["service", "run"]);
        assert_eq!(
            image,
            r#""C:\Program Files\meshlink\resources\meshlinkd.exe" service run"#
        );
    }

    #[test]
    fn 启动参数是_service_run() {
        assert_eq!(
            run_arguments(false),
            vec!["service".to_string(), "run".to_string()]
        );
    }

    /// 允许对外监听时，启动参数里带上那个开关（服务靠它决定）。
    #[test]
    fn 允许对外监听时启动参数多一个开关() {
        assert_eq!(
            run_arguments(true),
            vec![
                "service".to_string(),
                "run".to_string(),
                "--forward-lan-listen".to_string()
            ]
        );
    }

    #[test]
    fn 状态标签() {
        assert_eq!(ServiceState::Running.label(), "运行中");
        assert_eq!(ServiceState::Stopped.label(), "已停止");
        assert_eq!(ServiceState::NotInstalled.label(), "未安装");
    }

    /// 状态转字符串（回给客户端的 `state` 字段）。
    #[test]
    fn 状态转字符串() {
        assert_eq!(ServiceState::Running.as_str(), "running");
        assert_eq!(ServiceState::Stopped.as_str(), "stopped");
        assert_eq!(ServiceState::NotInstalled.as_str(), "not_installed");
        assert_eq!(ServiceState::Unknown.as_str(), "unknown");
    }

    /// 三大平台都要能装成服务。
    ///
    /// 写法上把平台名取成运行时字符串（否则 clippy 会说这是「断言常量」）。
    #[test]
    fn 三大平台都支持服务托管() {
        let os = std::env::consts::OS.to_string();
        let expected = matches!(os.as_str(), "windows" | "linux" | "macos");
        assert_eq!(SUPPORTED, expected);
    }

    /// `handle` 是 CLI 与 Web 用的入口：查状态要给出合法的状态字符串。
    #[test]
    fn handle_查状态返回状态字符串() {
        let status = handle(api::ServiceAction::Status, false).unwrap();
        assert!(status.supported);
        assert!(matches!(
            status.state.as_str(),
            "running" | "stopped" | "not_installed" | "unknown"
        ));
        assert!(!status.message.is_empty());
    }

    /// 工具探测：不在 PATH 里就是没有。
    #[test]
    fn 工具探测认得出在不在() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_string_lossy().to_string();
        assert!(!tool_exists_in(&path, "systemctl"));
        let tool = dir.path().join("systemctl");
        std::fs::write(
            &tool,
            b"#!/bin/sh
",
        )
        .unwrap();
        assert!(tool_exists_in(&path, "systemctl"));
    }

    /// 测试环境里不是「服务本身」（没有 systemd / launchd 的环境变量）。
    ///
    /// **判的是纯函数，不是环境**：CI 的 runner 跑在 systemd 底下，
    /// `INVOCATION_ID` **是有的**（照直读环境变量的写法会在 CI 上挂）。
    #[test]
    fn 测试环境里不是服务本身() {
        assert!(!is_service_invocation(None, None));
        // systemd 的服务有 `INVOCATION_ID`。
        assert!(is_service_invocation(Some(OsStr::new("abc")), None));
        // launchd 的 LaunchDaemon 有 `XPC_SERVICE_NAME`。
        assert!(is_service_invocation(
            None,
            Some(OsStr::new("cn.meshlink.daemon"))
        ));
    }

    /// **复制到它自己身上不能把文件清空** ——
    /// `std::fs::copy` 在源与目标是同一个文件时会截断目标，
    /// 而 `meshlinkd service install` 从已安装位置再跑一次时正是这种情况。
    #[test]
    fn 复制到同一个文件不会把它清空() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("meshlinkd");
        std::fs::write(&target, b"original").unwrap();

        let result = copy_binary(&target, &target).unwrap();

        assert_eq!(result, target);
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"original".to_vec(),
            "文件不能被清空"
        );
    }

    /// 复制到别的位置：内容不变。
    #[test]
    fn 复制到别的位置内容不变() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("meshlinkd");
        let target = dir.path().join("installed");
        std::fs::write(&exe, b"binary").unwrap();

        copy_binary(&exe, &target).unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"binary".to_vec());
        // 临时文件不能留下。
        assert!(!target.with_extension("tmp-install").exists());
    }

    /// 覆盖已有的二进制：新内容要到位。
    #[test]
    fn 覆盖已有的二进制() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("meshlinkd");
        let target = dir.path().join("installed");
        std::fs::write(&exe, b"new").unwrap();
        std::fs::write(&target, b"old").unwrap();

        copy_binary(&exe, &target).unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"new".to_vec());
    }

    /// **跨平台编译门禁**（这条是本仓库踩过的坑）：
    ///
    /// `windows-service` 只在 Windows 上存在，所以这个文件里**一处**
    /// `windows_service` 都不能出现 —— 平台实现全在 `service/windows.rs` 里，
    /// 而那个文件只在 Windows 上编译。
    ///
    /// 一旦有人把平台代码搬回本文件（或在非门禁的位置引用它），
    /// 整个 crate 在 Linux / macOS / Android 上就编译不过 —— 而 CI 只跑
    /// Windows，这条测试是本地就能发现的唯一一道防线。
    #[test]
    fn 跨平台文件里不许引用_windows_专用依赖() {
        // 依赖名拼起来写，免得这个文件自己被自己扫出来。
        let needle = ["windows", "service"].join("_");
        let source = include_str!("service.rs");
        for (no, line) in source.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            assert!(
                !line.contains(&needle),
                "第 {} 行出现了平台专用依赖（跨平台文件里不该有）：{}",
                no + 1,
                trimmed
            );
        }
    }
}
