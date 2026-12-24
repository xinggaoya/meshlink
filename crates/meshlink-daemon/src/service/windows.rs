//! Windows 服务的实现（碰 SCM 的全在这儿）。
//!
//! **只有 Windows 上编译**（父模块里的 `#[cfg(target_os = "windows")]` 门禁）。
//! 这样 `windows-service` 这个只在 Windows 上存在的依赖不会漏到别的平台上 ——
//! 以前平台代码跟跨平台代码混在一个文件里，漏一处门禁整个 crate 就编不过。

use std::ffi::OsString;
use std::path::Path;

use windows_service::service::{
    ServiceAccess, ServiceErrorControl, ServiceInfo, ServiceStartType, ServiceType,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

use super::{run_arguments, SERVICE_DESCRIPTION, SERVICE_DISPLAY_NAME, SERVICE_NAME};
use crate::error::{Error, Result};

/// 装服务（管理员权限）+ 立刻启动。
pub(super) fn install(exe: &Path, forward_lan_listen: bool, _copy: bool) -> Result<()> {
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CREATE_SERVICE | ServiceManagerAccess::CONNECT,
    )
    .map_err(|err| Error::Other(format!("打开服务管理器失败：{err}")))?;

    // 已经有（旧版本 / 升级）→ 停掉、删掉，下面按新路径重建。
    if let Ok(old) = manager.open_service(
        SERVICE_NAME,
        ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
    ) {
        let _ = old.stop();
        for _ in 0..50 {
            match old.query_status().map(|s| s.current_state) {
                Ok(windows_service::service::ServiceState::Stopped) | Err(_) => break,
                _ => std::thread::sleep(std::time::Duration::from_millis(100)),
            }
        }
        old.delete()
            .map_err(|err| Error::Other(format!("删除旧服务失败：{err}")))?;
    }

    let args = run_arguments(forward_lan_listen);
    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from(SERVICE_DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        // **只给纯路径**：库会自己给带空格的路径加引号、再把参数拼在后面。
        // 自己先加一层引号的话，库会把整串再转义一层 →
        // ImagePath 变成 `\"C:\...exe\" service run`，SCM 找不到文件 → 启动失败。
        executable_path: exe.to_path_buf(),
        launch_arguments: args.into_iter().map(OsString::from).collect(),
        dependencies: vec![],
        // LocalSystem：服务自己就有全部权限，不需要账号密码。
        account_name: None,
        account_password: None,
    };

    let service = manager
        .create_service(&info, ServiceAccess::CHANGE_CONFIG)
        .map_err(|err| {
            Error::Other(format!(
                "创建服务失败（退出码 {}）：{err}",
                win_error_code(&err)
            ))
        })?;
    let _ = service.set_description(SERVICE_DESCRIPTION);

    // **让本机的交互式用户能启动服务**：桌面端是**普通用户**进程，
    // 服务没在跑时它要能自己把它叫醒（`sc start` 不需要管理员，
    // 但前提是服务的安全描述符允许）。
    // 只给「启动 + 查状态」两个权限（0x0014），不给别的。
    if let Err(err) = grant_start_to_interactive_users() {
        tracing::warn!("给交互式用户加「启动服务」权限失败（桌面端可能要手动启动）：{err}");
    }

    // 守护进程崩了就自动重启（对标同类产品的做法）：
    // 组网的可用性比「进程死得干净」重要。
    let _ = service.update_failure_actions(windows_service::service::ServiceFailureActions {
        reset_period: windows_service::service::ServiceFailureResetPeriod::After(
            std::time::Duration::from_secs(86400),
        ),
        reboot_msg: None,
        command: None,
        actions: Some(vec![
            windows_service::service::ServiceAction {
                action_type: windows_service::service::ServiceActionType::Restart,
                delay: std::time::Duration::from_secs(5),
            },
            windows_service::service::ServiceAction {
                action_type: windows_service::service::ServiceActionType::Restart,
                delay: std::time::Duration::from_secs(15),
            },
            windows_service::service::ServiceAction {
                action_type: windows_service::service::ServiceActionType::None,
                delay: std::time::Duration::default(),
            },
        ]),
    });

    // 建完就启动：装完立刻能用，不用等下次开机。
    //
    // **刚建完就启动可能失败**（SCM 内部还没把服务对象完全注册好，
    // 报「拒绝访问」）→ 重试几次。
    start_with_retry(5).map_err(|err| Error::Other(format!("服务已创建，但启动失败：{err}")))?;
    Ok(())
}

/// 停服务 + 删服务。
/// 当前服务有没有开着「允许对外监听」。
///
/// 服务的启动参数在注册表的 `ImagePath` 里（`"服务 run --forward-lan-listen"`）——
/// 装服务时**保留这个设置**（那是运维级别的决定，不在本地 API 里）。
pub(super) fn current_forward_lan_listen() -> bool {
    let key = format!(r"HKLM\SYSTEM\CurrentControlSet\Services\{SERVICE_NAME}");
    let Ok(output) = std::process::Command::new("reg")
        .args(["query", &key, "/v", "ImagePath"])
        .output()
    else {
        return false;
    };
    String::from_utf8_lossy(&output.stdout).contains("--forward-lan-listen")
}

pub(super) fn uninstall() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|err| Error::Other(format!("打开服务管理器失败：{err}")))?;

    let service = match manager.open_service(SERVICE_NAME, ServiceAccess::DELETE) {
        Ok(service) => service,
        Err(err) if win_error_code(&err) == 1060 => {
            // 1060 = 服务不存在 → 不用删。
            return Ok(());
        }
        Err(err) => {
            return Err(Error::Other(format!(
                "打开服务失败（退出码 {}）：{err}",
                win_error_code(&err)
            )));
        }
    };

    // 先停（正在跑的话）。
    let _ = service.stop();
    // 等它停下来再删。
    for _ in 0..50 {
        match service.query_status().map(|s| s.current_state) {
            Ok(windows_service::service::ServiceState::Stopped) | Err(_) => break,
            _ => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    }
    service
        .delete()
        .map_err(|err| Error::Other(format!("删除服务失败：{err}")))?;
    Ok(())
}

/// 启动服务（**不需要管理员**：启动已装的服务谁都能做）。
pub(super) fn start() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|err| Error::Other(format!("打开服务管理器失败：{err}")))?;
    let service = manager
        .open_service(
            SERVICE_NAME,
            ServiceAccess::START | ServiceAccess::QUERY_STATUS,
        )
        .map_err(|err| {
            Error::Other(format!(
                "服务 {SERVICE_NAME} 没装或打不开（退出码 {}）：{err}；\
                 重新安装一次 meshlink 即可",
                win_error_code(&err)
            ))
        })?;
    if matches!(
        service.query_status().map(|s| s.current_state),
        Ok(windows_service::service::ServiceState::Running)
    ) {
        return Ok(());
    }
    service
        .start::<&str>(&[])
        .map_err(|err| Error::Other(format!("启动服务失败：{err}")))?;
    Ok(())
}

/// 停服务。
pub(super) fn stop() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|err| Error::Other(format!("打开服务管理器失败：{err}")))?;
    let service = manager
        .open_service(
            SERVICE_NAME,
            ServiceAccess::STOP | ServiceAccess::QUERY_STATUS,
        )
        .map_err(|err| Error::Other(format!("打开服务失败：{err}")))?;
    if matches!(
        service.query_status().map(|s| s.current_state),
        Ok(windows_service::service::ServiceState::Stopped)
    ) {
        return Ok(());
    }
    service
        .stop()
        .map_err(|err| Error::Other(format!("停止服务失败：{err}")))?;
    Ok(())
}

/// 服务状态。
pub(super) fn status() -> Result<super::ServiceState> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|err| Error::Other(format!("打开服务管理器失败：{err}")))?;
    let service = match manager.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS) {
        Ok(service) => service,
        Err(err) if win_error_code(&err) == 1060 => {
            return Ok(super::ServiceState::NotInstalled);
        }
        Err(err) => return Err(Error::Other(format!("打开服务失败：{err}"))),
    };
    let status = service
        .query_status()
        .map_err(|err| Error::Other(format!("查服务状态失败：{err}")))?;
    Ok(match status.current_state {
        windows_service::service::ServiceState::Running => super::ServiceState::Running,
        windows_service::service::ServiceState::Stopped => super::ServiceState::Stopped,
        _ => super::ServiceState::Unknown,
    })
}

/// 允许把转发监听开在非回环地址上（由服务的启动参数决定）。
///
/// **为什么用全局量**：`define_windows_service!` 宏生成的入口是**函数项**
/// （不是闭包），捕不到外层的变量 —— 所以只能靠一个进程级的全局量传进去。
static FORWARD_LAN_LISTEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// **服务入口**：由 SCM 拉起时执行。
pub(super) fn run_as_service(forward_lan_listen: bool) -> Result<()> {
    FORWARD_LAN_LISTEN.store(forward_lan_listen, std::sync::atomic::Ordering::Relaxed);
    use std::sync::Arc;
    use windows_service::define_windows_service;

    use windows_service::service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
    };
    use windows_service::service_control_handler::ServiceStatusHandle;
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};

    define_windows_service!(ffi_service_main, service_main);

    /// SCM 叫我们启动。
    fn service_main(_args: Vec<OsString>) {
        let forward_lan_listen = FORWARD_LAN_LISTEN.load(std::sync::atomic::Ordering::Relaxed);
        if let Err(err) = run_service_body(forward_lan_listen) {
            tracing::error!("服务跑起来了但出错了：{err}");
            eprintln!("错误：服务跑失败了：{err}");
        }
    }

    fn run_service_body(forward_lan_listen: bool) -> Result<()> {
        // 状态句柄：控制处理闭包里要用，但它是注册完才有的 →
        // 放一个共享槽，注册完再填进去。
        let slot: Arc<std::sync::Mutex<Option<ServiceStatusHandle>>> =
            Arc::new(std::sync::Mutex::new(None));
        let slot_for_handler = slot.clone();
        let status_handle = service_control_handler::register(SERVICE_NAME, move |control| {
            match control {
                // 停服务：报「正在停止」，然后**请求本体收摊后退出**。
                ServiceControl::Stop => {
                    if let Ok(guard) = slot_for_handler.lock() {
                        if let Some(handle) = guard.as_ref() {
                            handle
                                .set_service_status(ServiceStatus {
                                    service_type: ServiceType::OWN_PROCESS,
                                    current_state: ServiceState::StopPending,
                                    controls_accepted: ServiceControlAccept::empty(),
                                    exit_code: ServiceExitCode::Win32(0),
                                    checkpoint: 1,
                                    wait_hint: std::time::Duration::from_secs(20),
                                    process_id: None,
                                })
                                .ok();
                        }
                    }
                    // **请求本体收摊后退出**（不是直接 `process::exit`）。
                    //
                    // 直接退的话守护进程**不收摊**：不向会合服务器发注销、
                    // 不删主机路由、不关虚拟网卡 —— 残留的路由要等下次启动
                    // 才回收（用户在这中间连不上组网）。
                    //
                    // 收完摊，本体自己把状态报成「已停止」再退出
                    // （见 `run_service_body` 的收尾）—— 进程正常退出，
                    // SCM 记的是「已停止」而不是「意外停止」（事件 7034），
                    // 不会触发我们配的「失败自动重启」。
                    crate::shutdown::request_shutdown();

                    // 看门狗：收摊卡住时兜底强退（不让 `sc stop` 永远挂着）。
                    let slot_for_watchdog = slot_for_handler.clone();
                    std::thread::spawn(move || {
                        for _ in 0..200 {
                            // 本体收完摊后会自己退出，这里不用管。
                            if crate::shutdown::shutdown_completed() {
                                return;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                        tracing::error!("守护进程收摊超时（20 秒），强制退出");
                        if let Ok(guard) = slot_for_watchdog.lock() {
                            if let Some(handle) = guard.as_ref() {
                                handle
                                    .set_service_status(ServiceStatus {
                                        service_type: ServiceType::OWN_PROCESS,
                                        current_state: ServiceState::Stopped,
                                        controls_accepted: ServiceControlAccept::empty(),
                                        exit_code: ServiceExitCode::Win32(0),
                                        checkpoint: 0,
                                        wait_hint: std::time::Duration::default(),
                                        process_id: None,
                                    })
                                    .ok();
                            }
                        }
                        std::process::exit(0);
                    });
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
                _ => ServiceControlHandlerResult::NotImplemented,
            }
        })
        .map_err(|err| Error::Other(format!("注册服务控制处理失败：{err}")))?;
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(status_handle);
        }

        status_handle
            .set_service_status(ServiceStatus {
                service_type: ServiceType::OWN_PROCESS,
                current_state: ServiceState::Running,
                controls_accepted: ServiceControlAccept::STOP,
                exit_code: ServiceExitCode::Win32(0),
                checkpoint: 0,
                wait_hint: std::time::Duration::default(),
                process_id: None,
            })
            .map_err(|err| Error::Other(format!("设置服务状态失败：{err}")))?;

        // 守护进程本体（tokio 运行时跑在当前线程）。
        let runtime = tokio::runtime::Runtime::new()
            .map_err(|err| Error::Other(format!("起 tokio 运行时失败：{err}")))?;
        let result = runtime.block_on(crate::run::run_daemon(crate::run::RunOptions {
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
        }));

        status_handle
            .set_service_status(ServiceStatus {
                service_type: ServiceType::OWN_PROCESS,
                current_state: ServiceState::Stopped,
                controls_accepted: ServiceControlAccept::empty(),
                exit_code: match &result {
                    Ok(()) => ServiceExitCode::Win32(0),
                    Err(err) => {
                        tracing::error!("守护进程退出：{err}");
                        ServiceExitCode::ServiceSpecific(1)
                    }
                },
                checkpoint: 0,
                wait_hint: std::time::Duration::default(),
                process_id: None,
            })
            .ok();

        result
    }

    // 把控制处理与状态上报接上（阻塞到服务被停）。
    windows_service::service_dispatcher::start(SERVICE_NAME, ffi_service_main)
        .map_err(|err| Error::Other(format!("服务控制分发器启动失败：{err}")))
}

/// 从 `windows-service` 的错误里掏出 Win32 错误码（0 = 没有）。
fn win_error_code(err: &windows_service::Error) -> u32 {
    match err {
        windows_service::Error::Winapi(io_err) => io_err.raw_os_error().unwrap_or(0) as u32,
        _ => 0,
    }
}

/// 启动服务，失败就重试（刚创建的服务立刻启动可能报「拒绝访问」）。
fn start_with_retry(times: usize) -> Result<()> {
    let mut last = Err(Error::Other("没试过".to_string()));
    for attempt in 0..times {
        match super::start() {
            Ok(()) => return Ok(()),
            Err(err) => {
                tracing::debug!("启动服务第 {} 次失败：{err}", attempt + 1);
                last = Err(err);
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
    }
    last
}

/// 给服务的 DACL 加一条「交互式用户可启动」（纯函数，测试用）。
///
/// 在 DACL 的 ACE 列表末尾插一条 `(A;;0x0014;;;IU)`：
/// * `0x0014` = SERVICE_START(0x10) | SERVICE_QUERY_STATUS(0x04)；
/// * `IU` = BUILTIN\Interactive Users（**只限本机交互登录的人**，
///   网络登录的账号拿不到这个权限）。
///
/// 其它部分原样保留（SYSTEM / 管理员的完全控制不动）。
pub(super) fn dacl_with_start_for_interactive_users(dacl: &str) -> Option<String> {
    // SDDL 形如 `D:(ACE)(ACE) S:(ACE) G:(ACE)`（各段用空格分开）。
    // DACL 段 = `D:` 之后、下一个段（` S:` / ` G:`）或行尾之前。
    let start = dacl.find("D:")? + 2;
    let rest = &dacl[start..];
    // DACL 段到下一个段（`S:` / `G:`）之前为止（sc 的输出里两段是**紧挨着**的，
    // 中间没有空格）。
    let end_rel = rest
        .find("S:")
        .or_else(|| rest.find("G:"))
        .unwrap_or(rest.len());
    let mut out = String::with_capacity(dacl.len() + 24);
    out.push_str(&dacl[..start + end_rel]);
    out.push_str("(A;;0x0014;;;IU)");
    out.push_str(&dacl[start + end_rel..]);
    Some(out)
}

/// 给服务加「交互式用户可启动」的权限（读 DACL → 插一条 ACE → 写回）。
fn grant_start_to_interactive_users() -> Result<()> {
    let show = std::process::Command::new("sc")
        .args(["sdshow", SERVICE_NAME])
        .output()
        .map_err(|err| Error::Other(format!("读服务的权限失败：{err}")))?;
    if !show.status.success() {
        return Err(Error::Other("读服务的权限失败".to_string()));
    }
    let text = decode_sc_output(&show.stdout);
    let dacl = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("D:("))
        .map(|rest| format!("D:({rest}"))
        .unwrap_or_else(|| text.trim().to_string());
    let Some(new_dacl) = dacl_with_start_for_interactive_users(&dacl) else {
        return Err(Error::Other("看不懂服务的权限串".to_string()));
    };
    let out = std::process::Command::new("sc")
        .args(["sdset", SERVICE_NAME, &new_dacl])
        .output()
        .map_err(|err| Error::Other(format!("写服务的权限失败：{err}")))?;
    if !out.status.success() {
        return Err(Error::Other(format!(
            "写服务的权限失败：{}",
            decode_sc_output(&out.stderr).trim()
        )));
    }
    Ok(())
}

/// `sc.exe` 的输出解码。
///
/// **坑**：`sc.exe` 的输出被**重定向**时是 **UTF-16LE**（带 BOM），
/// 直接按 UTF-8 解会得到一堆乱码 → 解析 SDDL 失败。
fn decode_sc_output(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    // 没有 BOM，但看着像 UTF-16LE（奇数位基本都是 0）→ 按 UTF-16 解。
    let sample: Vec<u8> = bytes.iter().skip(1).step_by(2).take(8).copied().collect();
    if sample.len() >= 4 && sample.iter().filter(|b| **b == 0).count() > sample.len() / 2 {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dacl_插一条交互式用户可启动() {
        let dacl = "D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWLOCRRC;;;IU)(A;;CCLCSWLOCRRC;;;SU)S:(AU;FA;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;WD)";
        let out = dacl_with_start_for_interactive_users(dacl).unwrap();
        assert!(
            out.contains(";;;SU)(A;;0x0014;;;IU)S:"),
            "插在 DACL 末尾、S: 段之前：{out}"
        );
        assert!(
            out.starts_with("D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)"),
            "原样保留了：{out}"
        );
    }

    #[test]
    fn dacl_看不懂就返回空() {
        assert!(dacl_with_start_for_interactive_users("看不懂").is_none());
    }

    #[test]
    fn sc输出按_utf16解码() {
        // UTF-16LE + BOM
        let text = "D:(A;;X;;;SY)"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect::<Vec<u8>>();
        let mut with_bom = vec![0xFF, 0xFE];
        with_bom.extend_from_slice(&text);
        assert_eq!(decode_sc_output(&with_bom), "D:(A;;X;;;SY)");
        // UTF-8
        assert_eq!(decode_sc_output(b"D:(A;;X;;;SY)"), "D:(A;;X;;;SY)");
    }
}
