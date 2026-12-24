//! macOS 的服务托管：LaunchDaemon。
//!
//! 与 Linux 一样：纯函数（plist 渲染 / 命令拼装 / 输出解析）**全平台可测**，
//! 执行部分门禁在 `target_os = "macos"`。
//!
//! **plist 模板与安装脚本共用一份**：`packaging/macos/cn.meshlink.daemon.plist`。

#![allow(dead_code)]

use crate::service::ServiceState;

/// launchd 的标签（服务名）。
pub(super) const LABEL: &str = "cn.meshlink.daemon";
/// plist 的安装路径。
pub(super) const PLIST_PATH: &str = "/Library/LaunchDaemons/cn.meshlink.daemon.plist";
/// 二进制的约定安装位置。
pub(super) const BIN_PATH: &str = "/usr/local/bin/meshlinkd";
/// 数据目录的约定位置。
pub(super) const DATA_DIR: &str = "/Library/Application Support/meshlink";
/// 日志目录的约定位置。
pub(super) const LOG_DIR: &str = "/Library/Logs/meshlink";
/// plist 模板（与 `packaging/macos/install.sh` 用的是同一份）。
const PLIST_TEMPLATE: &str = include_str!("../../../../packaging/macos/cn.meshlink.daemon.plist");

/// 渲染 plist：换掉可执行文件、数据目录与日志目录。
///
/// **带空格的值不用加引号** —— plist 的 `<string>` 元素本身就能装路径，
/// 加了引号就变成路径的一部分了（这是 plist 与命令行最大的区别）。
pub(super) fn render_plist(exec_path: &str, data_dir: &str, log_dir: &str) -> String {
    PLIST_TEMPLATE
        .replace(
            "<string>/usr/local/bin/meshlinkd</string>",
            &format!("<string>{exec_path}</string>"),
        )
        .replace(
            "<string>/Library/Application Support/meshlink</string>",
            &format!("<string>{data_dir}</string>"),
        )
        .replace(
            "<string>/Library/Logs/meshlink/meshlinkd.out.log</string>",
            &format!("<string>{log_dir}/meshlinkd.out.log</string>"),
        )
        .replace(
            "<string>/Library/Logs/meshlink/meshlinkd.err.log</string>",
            &format!("<string>{log_dir}/meshlinkd.err.log</string>"),
        )
}

/// `launchctl <子命令>` 的参数（纯函数）。
///
/// **两个特例**：
///
/// * `bootstrap` 的语法是 `launchctl bootstrap <域> <plist 路径>` ——
///   域是 `system`（不是 `system/<标签>`），标签由 plist 里的 `Label` 决定；
/// * `kickstart` 要带 `-k`（先停后起，不然「已经在跑」会被当成成功而什么都不做）。
pub(super) fn launchctl_args(subcommand: &str) -> Vec<String> {
    match subcommand {
        "kickstart" => vec![
            "kickstart".to_string(),
            "-k".to_string(),
            format!("system/{LABEL}"),
        ],
        other => vec![other.to_string(), format!("system/{LABEL}")],
    }
}

/// `launchctl bootstrap system <plist>` 的参数（纯函数）。
pub(super) fn launchctl_bootstrap_args(plist_path: &str) -> Vec<String> {
    vec![
        "bootstrap".to_string(),
        "system".to_string(),
        plist_path.to_string(),
    ]
}

/// 解析 `launchctl print` 的输出 → 服务状态。
pub(super) fn parse_print_state(output: &str) -> ServiceState {
    if output.contains("Could not find service") {
        return ServiceState::NotInstalled;
    }
    if output.contains("state = running") {
        return ServiceState::Running;
    }
    if output.contains("state = not running") {
        return ServiceState::Stopped;
    }
    ServiceState::Unknown
}

/// 装服务（幂等）：写 plist → 卸载旧的 → 装新的 → 启用 → 起。
///
/// **「我就是服务」时**，整个序列交给**脱离本进程**的 job
/// （`launchctl bootout` 会把同一 job 里的进程一起带走 ——
/// 包括我们自己，后面的 `bootstrap` / `kickstart` 就执行不到了）。
#[cfg(target_os = "macos")]
pub(super) fn install(
    exe: &std::path::Path,
    forward_lan_listen: bool,
    copy: bool,
) -> crate::error::Result<()> {
    ensure_root()?;
    ensure_launchd()?;
    let bin = if copy {
        install_binary(exe)?
    } else {
        exe.to_path_buf()
    };

    let plist = render_plist(&bin.display().to_string(), DATA_DIR, LOG_DIR);

    // 日志目录 launchd **不会**替我们建（目录不存在 → 服务起不来，错误还很含糊）。
    std::fs::create_dir_all(LOG_DIR)
        .map_err(|err| crate::error::Error::Other(format!("建日志目录 {LOG_DIR} 失败：{err}")))?;

    // 「允许对外监听」写进启动参数。
    let plist = if forward_lan_listen {
        plist_with_forward_lan_listen(&plist)
    } else {
        plist
    };
    write_plist(&plist)?;

    let script = reinstall_script(LABEL, PLIST_PATH);
    if crate::service::running_as_the_service() {
        return spawn_reinstall_job(&script);
    }
    // 已经加载过的话 bootstrap 会报 "service already loaded" —— 先停掉。
    let _ = run_launchctl(&launchctl_args("bootout"));
    run_launchctl(&launchctl_bootstrap_args(PLIST_PATH))?;
    run_launchctl(&launchctl_args("enable"))?;
    run_launchctl(&launchctl_args("kickstart"))?;
    Ok(())
}

/// 「卸载旧的 → 装新的 → 启用 → 起」这段脚本（纯函数，便于单测）。
pub(super) fn reinstall_script(label: &str, plist_path: &str) -> String {
    format!(
        "sleep 1; launchctl bootout system/{label} || true;          launchctl bootstrap system {plist_path};          launchctl enable system/{label}; launchctl kickstart -k system/{label}"
    )
}

/// 把脚本交给 launchd 另起一个 job 去做。
///
/// **为什么不用普通子进程**：`launchctl bootout` 会带走**同一个 job** 里的
/// 所有进程（包括我们自己）；`launchctl submit` 起的是**另一个 job**，
/// 不受影响。
#[cfg(target_os = "macos")]
pub(super) fn spawn_reinstall_job(script: &str) -> crate::error::Result<()> {
    let output = std::process::Command::new("launchctl")
        .args([
            "submit",
            "-l",
            "cn.meshlink.reinstall",
            "--",
            "/bin/sh",
            "-c",
            script,
        ])
        .output()
        .map_err(|err| crate::error::Error::Other(format!("起 launchctl submit 失败：{err}")))?;
    if !output.status.success() {
        return Err(crate::error::Error::Other(format!(
            "launchctl submit 起 job 失败：{}",
            describe(&output)
        )));
    }
    Ok(())
}

/// 这台机器上有 launchd 吗（正常 macOS 都有，容器里没有）。
///
/// **探测要在任何写入之前** —— 否则会「装了一半」。
#[cfg(target_os = "macos")]
fn ensure_launchd() -> crate::error::Result<()> {
    if crate::service::tool_exists("launchctl") {
        return Ok(());
    }
    Err(crate::error::Error::Other(
        "这台机器上没有 launchd：装不了开机自启的服务；直接跑 `meshlinkd run` 就行".to_string(),
    ))
}

/// 当前服务有没有开着「允许对外监听」（从 plist 里读）。
#[cfg(target_os = "macos")]
pub(super) fn current_forward_lan_listen() -> bool {
    match std::fs::read_to_string(PLIST_PATH) {
        Ok(text) => plist_has_forward_lan_listen(&text),
        Err(_) => false,
    }
}

/// 给 plist 的 `ProgramArguments` 加上 `--forward-lan-listen`（纯函数）。
///
/// 插在 `</array>` 之前 —— 那是 `ProgramArguments` 数组的结尾。
pub(super) fn plist_with_forward_lan_listen(plist: &str) -> String {
    plist.replace(
        "	</array>",
        "		<string>--forward-lan-listen</string>
	</array>",
    )
}

/// plist 里有没有 `--forward-lan-listen`（纯函数）。
pub(super) fn plist_has_forward_lan_listen(text: &str) -> bool {
    text.contains("<string>--forward-lan-listen</string>")
}

/// 卸服务：`bootout` → `disable` → 删 plist。
///
/// **「我就是服务」时**交给脱离本进程的 job（bootout 会带走我们自己）。
#[cfg(target_os = "macos")]
pub(super) fn uninstall() -> crate::error::Result<()> {
    ensure_root()?;
    ensure_launchd()?;
    if crate::service::running_as_the_service() {
        let script = format!(
            "sleep 1; launchctl bootout system/{LABEL} || true;              launchctl disable system/{LABEL}; rm -f {PLIST_PATH}"
        );
        return spawn_reinstall_job(&script);
    }
    let _ = run_launchctl(&launchctl_args("bootout"));
    let _ = run_launchctl(&launchctl_args("disable"));
    let path = std::path::Path::new(PLIST_PATH);
    if path.is_file() {
        std::fs::remove_file(path)
            .map_err(|err| crate::error::Error::Other(format!("删 plist 失败：{err}")))?;
    }
    Ok(())
}

/// 启动服务（`kickstart -k` = 先停后起）。
#[cfg(target_os = "macos")]
pub(super) fn start() -> crate::error::Result<()> {
    run_launchctl(&launchctl_args("kickstart"))?;
    Ok(())
}

/// 停止服务（`bootout`）。
#[cfg(target_os = "macos")]
pub(super) fn stop() -> crate::error::Result<()> {
    run_launchctl(&launchctl_args("bootout"))?;
    Ok(())
}

/// 服务状态：plist 不在 → 没装过；`launchctl` 不存在 → 查不到。
#[cfg(target_os = "macos")]
pub(super) fn status() -> crate::error::Result<ServiceState> {
    if !std::path::Path::new(PLIST_PATH).is_file() {
        return Ok(ServiceState::NotInstalled);
    }
    match run_launchctl_ignore_failure(&launchctl_args("print")) {
        Ok(out) => Ok(parse_print_state(&out)),
        Err(_) => Ok(ServiceState::Unknown),
    }
}

/// 把当前可执行文件复制到 `/usr/local/bin/meshlinkd`（并去掉 quarantine 属性）。
///
/// **同一个文件就跳过**（见 [`crate::service::copy_binary`]）——
/// 从已安装的位置再装一次时，源与目标就是同一个文件。
#[cfg(target_os = "macos")]
fn install_binary(exe: &std::path::Path) -> crate::error::Result<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let target = std::path::PathBuf::from(BIN_PATH);
    let target = crate::service::copy_binary(exe, &target)?;
    let mut perms = std::fs::metadata(&target)
        .map_err(|err| crate::error::Error::Other(format!("读 {BIN_PATH} 的属性失败：{err}")))?
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&target, perms)
        .map_err(|err| crate::error::Error::Other(format!("设 {BIN_PATH} 的权限失败：{err}")))?;

    // 从网上下载的二进制会带 quarantine 属性，launchd 启动它会报
    // 「无法验证开发者」—— 去掉。
    let _ = std::process::Command::new("xattr")
        .args(["-d", "com.apple.quarantine", BIN_PATH])
        .output();
    Ok(target)
}

/// 写 plist（旧的先备份成 `.bak`）。
#[cfg(target_os = "macos")]
fn write_plist(plist: &str) -> crate::error::Result<()> {
    let path = std::path::Path::new(PLIST_PATH);
    if path.is_file() {
        let _ = std::fs::copy(path, path.with_extension("plist.bak"));
    }
    std::fs::write(path, plist)
        .map_err(|err| crate::error::Error::Other(format!("写 plist {PLIST_PATH} 失败：{err}")))?;
    Ok(())
}

/// 跑 `launchctl`（失败时报一句人话）。
#[cfg(target_os = "macos")]
fn run_launchctl(args: &[String]) -> crate::error::Result<String> {
    let out = std::process::Command::new("launchctl")
        .args(args)
        .output()
        .map_err(|err| {
            crate::error::Error::Other(format!("跑 launchctl {} 失败：{err}", args.join(" ")))
        })?;
    if !out.status.success() {
        return Err(crate::error::Error::Other(format!(
            "launchctl {} 失败：{}",
            args.join(" "),
            describe(&out)
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// 跑 `launchctl`，**退出码非 0 也算成功**（`print` 查不到服务时就是这样：
/// 退出码非 0，但输出里有答案）。
#[cfg(target_os = "macos")]
fn run_launchctl_ignore_failure(args: &[String]) -> crate::error::Result<String> {
    let out = std::process::Command::new("launchctl")
        .args(args)
        .output()
        .map_err(|err| {
            crate::error::Error::Other(format!("跑 launchctl {} 失败：{err}", args.join(" ")))
        })?;
    Ok(describe(&out))
}

/// 把命令输出拼成一句人话（stdout + stderr）。
#[cfg(target_os = "macos")]
fn describe(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    format!("{stdout}{stderr}")
}

/// 装 / 卸服务都要 root（写 `/Library/LaunchDaemons` 与 `launchctl bootstrap`）。
#[cfg(target_os = "macos")]
fn ensure_root() -> crate::error::Result<()> {
    if crate::elevate::is_elevated() {
        Ok(())
    } else {
        Err(crate::error::Error::NeedsAdmin(
            "装服务要管理员权限：用 sudo 跑一次".to_string(),
        ))
    }
}

/// **服务入口**：在 LaunchDaemon 里跑（`meshlinkd run` 的等价物）。
#[cfg(target_os = "macos")]
pub(super) fn run_as_service(forward_lan_listen: bool) -> crate::error::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| crate::error::Error::Other(format!("建 tokio 运行时失败：{err}")))?;
    runtime.block_on(crate::run::run_daemon(crate::run::RunOptions {
        data_dir: None,
        no_tun: false,
        server: None,
        relay: None,
        api_port: meshlink_core::api::DEFAULT_PORT,
        firewall: "auto".to_string(),
        nat_behavior: None,
        forward_lan_listen,
        web: false,
        web_addr: std::net::SocketAddr::from((
            [127, 0, 0, 1],
            meshlink_core::api::WEB_DEFAULT_PORT,
        )),
        web_root: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// plist 里的可执行文件、数据目录、日志目录都要换成实际值。
    #[test]
    fn plist_把可执行文件与数据目录换掉() {
        let plist = render_plist(BIN_PATH, DATA_DIR, LOG_DIR);
        assert!(plist.contains("<string>/usr/local/bin/meshlinkd</string>"));
        assert!(plist.contains("<string>/Library/Application Support/meshlink</string>"));
        assert!(plist.contains("<string>/Library/Logs/meshlink/meshlinkd.out.log</string>"));
        assert!(plist.contains("<string>/Library/Logs/meshlink/meshlinkd.err.log</string>"));
    }

    /// 换路径之后模板里不能还留着旧值。
    #[test]
    fn plist_换掉之后不留旧路径() {
        let plist = render_plist("/opt/ml/meshlinkd", "/opt/ml/data", "/opt/ml/log");
        assert!(plist.contains("<string>/opt/ml/meshlinkd</string>"));
        assert!(plist.contains("<string>/opt/ml/data</string>"));
        assert!(plist.contains("<string>/opt/ml/log/meshlinkd.out.log</string>"));
        assert!(!plist.contains("<string>/usr/local/bin/meshlinkd</string>"));
        assert!(!plist.contains("<string>/Library/Application Support/meshlink</string>"));
    }

    /// `launchctl` 的参数是纯函数。
    #[test]
    fn launchctl_参数带上标签() {
        assert_eq!(
            launchctl_args("print"),
            vec!["print".to_string(), format!("system/{LABEL}")]
        );
        assert_eq!(
            launchctl_args("bootout"),
            vec!["bootout".to_string(), format!("system/{LABEL}")]
        );
        assert_eq!(
            launchctl_args("kickstart"),
            vec![
                "kickstart".to_string(),
                "-k".to_string(),
                format!("system/{LABEL}")
            ]
        );
    }

    /// `bootstrap` 的语法特殊：域是 `system`，后面跟 plist 路径。
    #[test]
    fn bootstrap_的参数是域加_plist_路径() {
        assert_eq!(
            launchctl_bootstrap_args(PLIST_PATH),
            vec![
                "bootstrap".to_string(),
                "system".to_string(),
                PLIST_PATH.to_string()
            ]
        );
    }

    /// plist 里的「允许对外监听」开关：能加、也能读出来。
    #[test]
    fn plist_的对外监听开关能加也能读() {
        let plist = plist_with_forward_lan_listen(&render_plist(BIN_PATH, DATA_DIR, LOG_DIR));
        assert!(plist.contains("<string>--forward-lan-listen</string>"));
        assert!(plist_has_forward_lan_listen(&plist));
        assert!(!plist_has_forward_lan_listen(&render_plist(
            BIN_PATH, DATA_DIR, LOG_DIR
        )));
    }

    /// 重装脚本的顺序：先卸旧的，再装新的，最后起。
    #[test]
    fn 重装脚本的顺序对() {
        let script = reinstall_script(LABEL, PLIST_PATH);
        let bootout = script.find("bootout").expect("脚本要先卸");
        let bootstrap = script.find("bootstrap").expect("脚本要装");
        let enable = script.find("enable").expect("脚本要启用");
        let start = script.find("kickstart").expect("脚本要起");
        assert!(
            bootout < bootstrap && bootstrap < enable && enable < start,
            "{script}"
        );
    }

    /// `launchctl print` 的输出 → 服务状态。
    #[test]
    fn 解析_launchctl_print_的状态() {
        assert_eq!(
            parse_print_state("state = running\n\tpid = 123\n"),
            ServiceState::Running
        );
        assert_eq!(
            parse_print_state("state = not running\n"),
            ServiceState::Stopped
        );
        assert_eq!(
            parse_print_state("Could not find service \"cn.meshlink.daemon\"\n"),
            ServiceState::NotInstalled
        );
        assert_eq!(parse_print_state(""), ServiceState::Unknown);
    }
}
