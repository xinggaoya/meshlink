//! Linux 的服务托管：systemd。
//!
//! **纯函数在所有平台都编译**（命令拼装 / 单元渲染 / 输出解析），
//! 只有「真的执行命令」的部分用 `#[cfg(target_os = "linux")]` 门禁 ——
//! 这样 Windows CI 上也能测 Linux 的代码路径
//! （照 `crates/meshlink-core/src/firewall/linux.rs` 的做法）。
//!
//! **单元模板与安装脚本共用一份**：`packaging/linux/meshlinkd.service`，
//! 用 `include_str!` 引进来 —— 改一处两边都跟着变，不会漂移。

#![allow(dead_code)]

use crate::service::ServiceState;

/// 单元名（systemd 里的 service 名）。
pub(super) const UNIT_NAME: &str = "meshlinkd.service";
/// 本工具（`install.sh` / `meshlinkd service install`）写的单元路径。
pub(super) const UNIT_PATH: &str = "/etc/systemd/system/meshlinkd.service";
/// deb 安装包里带的单元路径（`tauri.linux.conf.json` 的 `bundle.linux.deb.files`）。
///
/// **和 [`UNIT_PATH`] 不是一回事**：`/etc` 里的优先级更高，是管理员/安装脚本的覆盖；
/// `/lib` 里的是 dpkg 的包文件，**不能由 `meshlinkd service uninstall` 删**。
pub(super) const PACKAGED_UNIT_PATH: &str = "/lib/systemd/system/meshlinkd.service";
/// 有的发行版把 `/lib` 直接并进 `/usr/lib`：两个都查一下。
pub(super) const PACKAGED_UNIT_PATH_USR: &str = "/usr/lib/systemd/system/meshlinkd.service";
/// 二进制的约定安装位置。
pub(super) const BIN_PATH: &str = "/usr/bin/meshlinkd";
/// 数据目录的约定位置。
pub(super) const DATA_DIR: &str = "/var/lib/meshlink";
/// 单元模板（与 `packaging/linux/install.sh` 用的是同一份）。
const UNIT_TEMPLATE: &str = include_str!("../../../../packaging/linux/meshlinkd.service");

/// 渲染单元文件：替换 `ExecStart=` 与 `StateDirectory=` 两行。
///
/// **为什么要改 `StateDirectory`**：它只认 `/var/lib/<名字>` ——
/// 数据目录换到别处时它用不上（目录得自己建），留着会让 systemd 建错地方。
///
/// **为什么要改 `Group`**：单元里的 `Group=meshlink` 要求那个组存在，
/// 否则 systemd 起不来（`Failed to determine group credentials`）。
/// 组不存在时把这行**注释掉** —— 服务照常起，
/// 只是普通用户读不到令牌（用 CLI 得 sudo）。
pub(super) fn render_unit(exec_start: &str, data_dir: &str, access_group: Option<&str>) -> String {
    let mut out = String::new();
    for line in UNIT_TEMPLATE.lines() {
        if line.starts_with("ExecStart=") {
            out.push_str(&format!("ExecStart={exec_start}"));
        } else if line.starts_with("StateDirectory=") {
            if data_dir == DATA_DIR {
                out.push_str("StateDirectory=meshlink");
            } else {
                out.push_str(&format!(
                    "# StateDirectory=meshlink（数据目录改成了 {data_dir}，不用 systemd 建）"
                ));
            }
        } else if line.starts_with("Group=") {
            match access_group {
                Some(group) => out.push_str(&format!("Group={group}")),
                None => {
                    out.push_str("# Group=meshlink（本机没有 meshlink 组，用这一行单元起不来）")
                }
            }
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// `systemctl <子命令> <单元>` 的参数（纯函数）。
pub(super) fn systemctl_args(subcommand: &str) -> Vec<String> {
    vec![subcommand.to_string(), UNIT_NAME.to_string()]
}

/// `systemctl disable --now <单元>` 的参数（纯函数）。
pub(super) fn systemctl_disable_args() -> Vec<String> {
    vec![
        "disable".to_string(),
        "--now".to_string(),
        UNIT_NAME.to_string(),
    ]
}

/// 解析 `systemctl is-active` 的输出 → 服务状态。
pub(super) fn parse_active(output: &str) -> ServiceState {
    match output.trim() {
        "active" | "activating" | "reloading" => ServiceState::Running,
        "inactive" | "failed" | "deactivating" => ServiceState::Stopped,
        _ => ServiceState::Unknown,
    }
}

/// 单元装没装：直接问 systemd（`LoadState=loaded`）。
///
/// **不要只查 `/etc/systemd/system/`** —— deb 把单元装在
/// `/lib/systemd/system/`，只查 `/etc` 会得到「服务在跑、状态却显示未安装」。
#[cfg(target_os = "linux")]
pub(super) fn unit_installed() -> bool {
    let args = vec![
        "show".to_string(),
        UNIT_NAME.to_string(),
        "--property=LoadState".to_string(),
        "--value".to_string(),
    ];
    matches!(
        run_systemctl_ignore_failure(&args),
        Ok(output) if output.trim() == "loaded"
    )
}

/// 单元是不是由 deb 安装包提供的（`/lib` 或 `/usr/lib` 下有文件）。
///
/// 包里的文件属于 dpkg：`meshlinkd service uninstall` 只能删自己写的 `/etc` 覆盖，
/// 不能删它，否则 dpkg 的文件清单就对不上。
#[cfg(target_os = "linux")]
fn packaged_unit_installed() -> bool {
    for path in [PACKAGED_UNIT_PATH, PACKAGED_UNIT_PATH_USR] {
        if std::path::Path::new(path).is_file() {
            return true;
        }
    }
    false
}

/// 装服务（幂等）：写单元 → `daemon-reload` → 启用 → 重启。
///
/// **「我就是服务」时**，「停 + 起」交给一个**脱离本进程**的临时单元去做
/// （见 [`spawn_reinstall_job`]）—— 否则守护进程把自己停掉之后，
/// 后面的步骤就执行不到了，服务会留在 stopped。
#[cfg(target_os = "linux")]
pub(super) fn install(
    exe: &std::path::Path,
    forward_lan_listen: bool,
    copy: bool,
) -> crate::error::Result<()> {
    ensure_root()?;
    ensure_systemd()?;
    let bin = if copy {
        install_binary(exe)?
    } else {
        exe.to_path_buf()
    };

    let mut exec_start = format!("{} run --data-dir {}", bin.display(), DATA_DIR);
    if forward_lan_listen {
        exec_start.push_str(" --forward-lan-listen");
    }
    // 普通用户组（meshlink）：组不存在就不能写 `Group=`（systemd 会起不来）。
    let access_group = if crate::access::group_exists(crate::access::ACCESS_GROUP) {
        Some(crate::access::ACCESS_GROUP)
    } else {
        tracing::warn!(
            "本机没有 {} 组：单元里不写 Group=，普通用户读不到令牌（用 CLI 要 sudo）",
            crate::access::ACCESS_GROUP
        );
        None
    };
    let unit = render_unit(&exec_start, DATA_DIR, access_group);
    // deb 已经把单元装在 `/lib` 了：设置一样就别再写一份 `/etc` 覆盖，
    // 免得出现「两处单元、`service uninstall` 不知道删哪份」的迷惑状态。
    // 只有真的要改「允许对外监听」时才写覆盖（`/etc` 的优先级更高）。
    if !packaged_unit_installed()
        || access_group.is_none()
        || current_forward_lan_listen() != forward_lan_listen
    {
        write_unit(&unit)?;
    }

    if crate::service::running_as_the_service() {
        // 我就是那个服务 → 交给脱离本进程的 job 去做「停 + 重载 + 启用 + 起」。
        let script = reinstall_script(UNIT_NAME);
        return spawn_reinstall_job(&script);
    }

    run_systemctl(&["daemon-reload".to_string()])?;
    run_systemctl(&systemctl_args("enable"))?;
    // 单元刚改过时 start 对已经在跑的服务是 no-op —— 用 restart（先停后起）。
    run_systemctl(&systemctl_args("restart"))?;
    // 给交互式用户写一份令牌镜像（桌面端 / CLI 在自己家目录里找令牌）。
    crate::mirror::refresh_user_mirrors();
    Ok(())
}

/// 「停 + 重载 + 启用 + 起」这段脚本（纯函数，便于单测）。
///
/// **要停的是服务本身**（我就是那个服务）→ 这段必须跑在**脱离本进程**的地方，
/// 否则我一停，后面几步就执行不到了。
pub(super) fn reinstall_script(unit: &str) -> String {
    format!(
        "sleep 1; systemctl disable --now {unit} || true;          systemctl daemon-reload; systemctl enable {unit}; systemctl restart {unit}"
    )
}

/// 把脚本交给 systemd 另起一个**临时单元**去做。
///
/// **为什么不用普通子进程**：systemd 的默认 `KillMode=control-group` 会把
/// 服务 cgroup 里的**所有**进程一起杀掉（包括我们 spawn 的那个）——
/// `systemd-run` 起的临时单元在**自己的 cgroup** 里，不受牵连。
#[cfg(target_os = "linux")]
pub(super) fn spawn_reinstall_job(script: &str) -> crate::error::Result<()> {
    let output = std::process::Command::new("systemd-run")
        .args([
            "--unit",
            "meshlinkd-reinstall",
            "--collect",
            "--",
            "/bin/sh",
            "-c",
            script,
        ])
        .output()
        .map_err(|err| {
            crate::error::Error::Other(format!(
                "起 systemd-run 失败（这台机器上 systemd 装了吗）：{err}"
            ))
        })?;
    if !output.status.success() {
        return Err(crate::error::Error::Other(format!(
            "systemd-run 起临时单元失败：{}",
            describe(&output)
        )));
    }
    Ok(())
}

/// 这台机器上有 systemd 吗（容器 / WSL / 开发机常常没有）。
///
/// **探测要在任何写入之前** —— 否则会「装了一半」：
/// 二进制复制了、单元文件写了，却起不来。
#[cfg(target_os = "linux")]
fn ensure_systemd() -> crate::error::Result<()> {
    if crate::service::tool_exists("systemctl") {
        return Ok(());
    }
    Err(crate::error::Error::Other(
        "这台机器上没有 systemd（容器 / WSL / 开发机常见）：装不了开机自启的服务；         直接跑 `meshlinkd run` 就行"
            .to_string(),
    ))
}

/// 当前服务有没有开着「允许对外监听」。
///
/// 从单元文件里读 ExecStart —— **服务重装时要保留这个设置**
/// （那是运维级别的决定，不在本地 API 里）。
///
/// 先看 `/etc` 的覆盖，再看 deb 装的 `/lib` —— 与 systemd 的查找顺序一致。
#[cfg(target_os = "linux")]
pub(super) fn current_forward_lan_listen() -> bool {
    for path in [UNIT_PATH, PACKAGED_UNIT_PATH, PACKAGED_UNIT_PATH_USR] {
        if let Ok(text) = std::fs::read_to_string(path) {
            return unit_has_forward_lan_listen(&text);
        }
    }
    false
}

/// 单元文件里有没有 `--forward-lan-listen`（纯函数）。
pub(super) fn unit_has_forward_lan_listen(text: &str) -> bool {
    text.lines()
        .filter(|line| line.starts_with("ExecStart="))
        .any(|line| line.contains("--forward-lan-listen"))
}

/// 卸服务：停用 → 删单元 → `daemon-reload`。
///
/// **「我就是服务」时**，整个序列交给脱离本进程的 job
/// （停服务会把我自己带走 → 后面的删单元就执行不到了）。
#[cfg(target_os = "linux")]
pub(super) fn uninstall() -> crate::error::Result<()> {
    ensure_root()?;
    ensure_systemd()?;
    // deb 的单元在 `/lib`，是 dpkg 的包文件：删了 dpkg 的文件清单就对不上。
    // 这种情况让用户走包管理器（普通卸载保留数据，purge 连数据一起删）。
    if packaged_unit_installed() {
        return Err(crate::error::Error::Other(format!(
            "服务由 MeshLink 安装包提供（{PACKAGED_UNIT_PATH}）：请用 apt/dpkg 卸载安装包；\
             普通卸载保留数据，purge 连数据一起删"
        )));
    }
    if crate::service::running_as_the_service() {
        let script = format!(
            "sleep 1; systemctl disable --now {UNIT_NAME} || true;              rm -f {UNIT_PATH}; systemctl daemon-reload"
        );
        return spawn_reinstall_job(&script);
    }
    let _ = run_systemctl(&systemctl_disable_args());
    let path = std::path::Path::new(UNIT_PATH);
    if path.is_file() {
        std::fs::remove_file(path)
            .map_err(|err| crate::error::Error::Other(format!("删单元失败：{err}")))?;
    }
    run_systemctl(&["daemon-reload".to_string()])?;
    Ok(())
}

/// 启动服务。
#[cfg(target_os = "linux")]
pub(super) fn start() -> crate::error::Result<()> {
    run_systemctl(&systemctl_args("start"))?;
    Ok(())
}

/// 停止服务。
#[cfg(target_os = "linux")]
pub(super) fn stop() -> crate::error::Result<()> {
    run_systemctl(&systemctl_args("stop"))?;
    Ok(())
}

/// 服务状态：单元文件不在 = 没装过；`systemctl` 不存在（容器里）= 查不到。
#[cfg(target_os = "linux")]
pub(super) fn status() -> crate::error::Result<ServiceState> {
    if !unit_installed() {
        return Ok(ServiceState::NotInstalled);
    }
    match run_systemctl_ignore_failure(&systemctl_args("is-active")) {
        Ok(out) => Ok(parse_active(&out)),
        Err(_) => Ok(ServiceState::Unknown),
    }
}

/// 把当前可执行文件复制到 `/usr/bin/meshlinkd`。
///
/// **同一个文件就跳过**（见 [`crate::service::copy_binary`]）——
/// 从已安装的位置再装一次时，源与目标就是同一个文件。
#[cfg(target_os = "linux")]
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
    Ok(target)
}

/// 写单元文件（旧的先备份成 `.bak`）。
#[cfg(target_os = "linux")]
fn write_unit(unit: &str) -> crate::error::Result<()> {
    let path = std::path::Path::new(UNIT_PATH);
    if path.is_file() {
        let _ = std::fs::copy(path, path.with_extension("service.bak"));
    }
    std::fs::write(path, unit)
        .map_err(|err| crate::error::Error::Other(format!("写单元 {UNIT_PATH} 失败：{err}")))?;
    Ok(())
}

/// 跑 `systemctl`（失败时报一句人话：把 stdout 与 stderr 都带上）。
#[cfg(target_os = "linux")]
fn run_systemctl(args: &[String]) -> crate::error::Result<String> {
    let out = std::process::Command::new("systemctl")
        .args(args)
        .output()
        .map_err(|err| {
            crate::error::Error::Other(format!("跑 systemctl {} 失败：{err}", args.join(" ")))
        })?;
    if !out.status.success() {
        return Err(crate::error::Error::Other(format!(
            "systemctl {} 失败：{}",
            args.join(" "),
            describe(&out)
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// 跑 `systemctl`，**退出码非 0 也算成功**（`is-active` 就是这样：
/// 服务没跑时它退出码是 3，但 stdout 里有答案）。
#[cfg(target_os = "linux")]
fn run_systemctl_ignore_failure(args: &[String]) -> crate::error::Result<String> {
    let out = std::process::Command::new("systemctl")
        .args(args)
        .output()
        .map_err(|err| {
            crate::error::Error::Other(format!("跑 systemctl {} 失败：{err}", args.join(" ")))
        })?;
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// 把命令输出拼成一句人话。
#[cfg(target_os = "linux")]
fn describe(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let text = format!("{stdout}{stderr}");
    let text = text.trim();
    if text.is_empty() {
        format!("退出码 {:?}", output.status.code())
    } else {
        text.to_string()
    }
}

/// 装 / 卸服务都要 root（写 `/etc/systemd/system` 与 `systemctl enable`）。
#[cfg(target_os = "linux")]
fn ensure_root() -> crate::error::Result<()> {
    if crate::elevate::is_elevated() {
        Ok(())
    } else {
        Err(crate::error::Error::NeedsAdmin(
            "装服务要 root 权限：用 sudo 跑一次".to_string(),
        ))
    }
}

/// **服务入口**：在 systemd 单元里跑（`meshlinkd run` 的等价物）。
///
/// systemd 的 `ExecStart` 直接写 `meshlinkd run`，但这个口子留着 ——
/// 单元想指向 `service run` 时也能用。
#[cfg(target_os = "linux")]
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

    /// 单元里的 `ExecStart` 要换成实际路径（不能还指着模板里的默认值）。
    #[test]
    fn 单元把_exec_start_换成实际路径() {
        let unit = render_unit(
            "/usr/bin/meshlinkd run --data-dir /var/lib/meshlink",
            DATA_DIR,
            Some("meshlink"),
        );
        assert!(unit.contains("ExecStart=/usr/bin/meshlinkd run --data-dir /var/lib/meshlink"));
        // 不能出现两条 ExecStart（systemd 只认最后一条，前面那条会被忽略）。
        assert_eq!(unit.matches("ExecStart=").count(), 1);
    }

    /// 数据目录不是默认位置时，`StateDirectory` 用不上（它只认 /var/lib/<名字>）。
    #[test]
    fn 单元数据目录不是默认时不用_state_directory() {
        let unit = render_unit(
            "/usr/bin/meshlinkd run --data-dir /srv/ml",
            "/srv/ml",
            Some("meshlink"),
        );
        assert!(unit.contains("/srv/ml"));
        assert!(!unit.contains("\nStateDirectory=meshlink"));
    }

    /// 默认数据目录要保留 `StateDirectory`（目录由 systemd 建）。
    #[test]
    fn 单元默认数据目录保留_state_directory() {
        let unit = render_unit(
            "/usr/bin/meshlinkd run --data-dir /var/lib/meshlink",
            DATA_DIR,
            Some("meshlink"),
        );
        assert!(unit.contains("\nStateDirectory=meshlink"));
    }

    /// 转发监听开关要写进启动参数（这是运维级别的决定）。
    #[test]
    fn 单元能带上转发监听开关() {
        let unit = render_unit(
            "/usr/bin/meshlinkd run --data-dir /var/lib/meshlink --forward-lan-listen",
            DATA_DIR,
            Some("meshlink"),
        );
        assert!(unit.contains("--forward-lan-listen"));
    }

    /// `systemctl` 的参数是纯函数（能直接断言，不用真机）。
    #[test]
    fn systemctl_参数是纯函数() {
        assert_eq!(
            systemctl_args("is-active"),
            vec!["is-active".to_string(), UNIT_NAME.to_string()]
        );
        assert_eq!(
            systemctl_disable_args(),
            vec![
                "disable".to_string(),
                "--now".to_string(),
                UNIT_NAME.to_string()
            ]
        );
    }

    /// deb 的单元路径和脚本写的 `/etc` 覆盖是两回事：
    /// 状态查询必须问 systemd，不能只查其中一个目录。
    #[test]
    fn deb_单元路径与_etc_覆盖分开() {
        assert_ne!(UNIT_PATH, PACKAGED_UNIT_PATH);
        assert!(UNIT_PATH.ends_with(UNIT_NAME));
        assert!(PACKAGED_UNIT_PATH.ends_with(UNIT_NAME));
        assert!(PACKAGED_UNIT_PATH_USR.ends_with(UNIT_NAME));
    }

    /// 单元里有没有「允许对外监听」—— 重装时要保留它。
    #[test]
    fn 单元里的对外监听开关能读出来() {
        let unit = render_unit(
            "/usr/bin/meshlinkd run --data-dir /var/lib/meshlink --forward-lan-listen",
            DATA_DIR,
            Some("meshlink"),
        );
        assert!(unit_has_forward_lan_listen(&unit));
        assert!(!unit_has_forward_lan_listen(&render_unit(
            "/usr/bin/meshlinkd run --data-dir /var/lib/meshlink",
            DATA_DIR,
            Some("meshlink"),
        )));
    }

    /// 组不存在时不能写 `Group=`（systemd 会报 “Failed to determine group credentials”）。
    #[test]
    fn 没组就把_group_那行注释掉() {
        let unit = render_unit(
            "/usr/bin/meshlinkd run --data-dir /var/lib/meshlink",
            DATA_DIR,
            None,
        );
        assert!(!unit.contains("\nGroup=meshlink"));
        assert!(unit.contains("# Group=meshlink"));
    }

    /// 有组时 `Group=` 要留着（systemd 拿它给状态目录 chown）。
    #[test]
    fn 有组就保留_group_那行() {
        let unit = render_unit(
            "/usr/bin/meshlinkd run --data-dir /var/lib/meshlink",
            DATA_DIR,
            Some("meshlink"),
        );
        assert!(unit.contains("\nGroup=meshlink"));
    }

    /// 「停 + 重载 + 启用 + 起」的脚本：顺序不能错。
    #[test]
    fn 重装脚本的顺序对() {
        let script = reinstall_script(UNIT_NAME);
        let stop = script.find("disable --now").expect("脚本要先停");
        let reload = script.find("daemon-reload").expect("脚本要重载");
        let enable = script.find("enable").expect("脚本要启用");
        let start = script.find("restart").expect("脚本要起");
        assert!(
            stop < reload && reload < enable && enable < start,
            "{script}"
        );
    }

    /// `systemctl is-active` 的输出 → 状态。
    #[test]
    fn 解析_is_active_的输出() {
        assert_eq!(parse_active("active\n"), ServiceState::Running);
        assert_eq!(parse_active("activating\n"), ServiceState::Running);
        assert_eq!(parse_active("inactive\n"), ServiceState::Stopped);
        assert_eq!(parse_active("failed\n"), ServiceState::Stopped);
        assert_eq!(parse_active(""), ServiceState::Unknown);
    }
}
