//! meshlink 桌面客户端（Tauri v2 后端）。
//!
//! 桌面端是「界面」：不跑协议栈，不碰网卡，**永远不提权**
//! （WebView 跑在管理员下是反目标）。特权全在守护进程里。
//!
//! 后端只做四件事：
//!
//! 1. 通过本机 NDJSON API（`127.0.0.1:47832`）把前端的命令转发给守护进程；
//! 2. 把守护进程推的事件转成 Tauri 事件（`meshlink://status` / `meshlink://devices`）；
//! 3. 托盘常驻（关窗口 = 隐藏到托盘，不是退出）；
//! 4. 需要时叫醒守护进程（最高权限的计划任务，不弹 UAC）。

// 开机自启（官方插件的封装）。
pub mod autostart;
pub mod commands;
pub mod daemon;
pub mod desktop_host;
pub mod desktop_state;
pub mod desktop_view;
/// 提权启动（Windows 专用：只有 Windows 的安装包需要管理员权限）。
#[cfg(target_os = "windows")]
pub mod elevate;
pub mod error;
pub mod install;
pub mod logging;
pub mod state;
pub mod tray;
pub mod updater;

pub use error::BridgeError;

use tauri::Manager;

/// Tauri 应用的入口。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
/// 登记成被控宿主，然后一直等会话。
///
/// **失败不致命**：登记不上只是「本机不能被控」，别的功能照常。
///
/// **登记失效会自动重登记**：守护进程重启后旧的 `host_port` 就作废了，
/// 看门狗发现「守护进程不认我了」就重新走一遍登记。
/// 恢复上次没恢复完的显示模式（桌面端崩溃过的兜底）。
fn restore_pending_display_mode() {
    let settings = desktop_host::settings::Settings::load();
    let Some((w, h, fps)) = settings.original_display_mode else {
        return;
    };
    match desktop_host::display_mode::restore_size(w, h, fps) {
        Ok(()) => {
            tracing::info!("已恢复上次的显示模式（{w}x{h}@{fps}）");
            let mut settings = desktop_host::settings::Settings::load();
            settings.original_display_mode = None;
            let _ = settings.save();
        }
        Err(err) => {
            tracing::warn!("恢复上次的显示模式失败：{err}");
        }
    }
}

async fn start_host(app: &tauri::AppHandle) {
    use std::time::Duration;
    // **上次崩了没恢复的显示模式** —— 启动时补上。
    //
    // 桌面端改被控端的显示模式时把原模式记在设置文件里；
    // 万一进程崩了（没走到正常的恢复路径），这次启动补上。
    restore_pending_display_mode();
    // 重登记之间的退避（1s 起，最多 10s）。
    let mut backoff = Duration::from_secs(1);
    loop {
        let client = match desktop_state::connect_desktop_client().await {
            Ok(client) => client,
            Err(err) => {
                tracing::warn!("连守护进程失败（暂时不能被控）：{err}");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(10));
                continue;
            }
        };
        let registration = match desktop_host::register::register(&client).await {
            Ok(registration) => registration,
            Err(err) => {
                tracing::warn!("登记被控宿主失败：{err}");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(10));
                continue;
            }
        };
        backoff = Duration::from_secs(1);
        tracing::info!("已登记成被控宿主（端口 {}）", registration.host_port);
        let handle = app.clone();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let loop_handle = tauri::async_runtime::spawn(desktop_host::register::run_host_loop(
            registration.clone(),
            shutdown_rx,
            move |registered| {
                handle
                    .state::<desktop_state::DesktopState>()
                    .set_host_registered(registered);
            },
        ));
        // 看门狗：每 3 秒问一次守护进程「我还登记着吗」。
        // 宿主循环自己不会因为登记失效而退出（控制连接断了它只会重连旧的死端口）。
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let alive = match client
                .call(meshlink_core::api::Request::DesktopStatus)
                .await
            {
                Ok(value) => value.get("host").and_then(|v| v.as_bool()).unwrap_or(false),
                Err(_) => false,
            };
            if !alive {
                break;
            }
        }
        {
            tracing::warn!("被控宿主登记失效了（守护进程重启？），重新登记");
            let _ = shutdown_tx.send(true);
            loop_handle.abort();
            app.state::<desktop_state::DesktopState>()
                .set_host_registered(false);
        }
    }
}

pub fn run() {
    tauri::Builder::default()
        // **单例插件必须是第一个插件**（官方要求）——
        // 否则第二个实例会先跑 setup（建自己的托盘、登记被控宿主），
        // 界面上就会出现两个托盘图标、两份「被控宿主」。
        //
        // 第二个实例启动时：把已有实例的窗口叫到前面来，自己退出。
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            tracing::info!("已有实例在跑：把窗口叫到前面来");
            tray::show_window(app);
        }))
        .plugin(tauri_plugin_opener::init())
        // **开机自启**（官方插件）：条目名 `MeshLink`，自启启动时带 `--autostart` 参数。
        //
        // 放在单例插件之后 —— 单例插件**必须第一个**（官方要求）。
        .plugin(crate::autostart::plugin())
        .manage(state::AppState::default())
        .setup(|app| {
            // **日志先行**：之后的每一行日志都要能落到文件里。
            logging::init();

            // 资源目录（安装包里 meshlinkd.exe / wintun.dll 所在）
            if let Ok(dir) = app.path().resource_dir() {
                daemon::set_resource_dir(dir);
            }

            // 托盘常驻
            tray::create(app.handle())?;

            // **被自启拉起来的时候只进托盘，不弹主窗口**；
            // 用户手动启动才把窗口叫出来（窗口默认不显示，见 tauri.conf.json 的 visible: false）。
            //
            // **为什么不在窗口显示后再隐藏**：那样每次登录都会闪一下窗口。
            //
            // 用 `args_os` 而不是 `args`：后者遇到非 UTF-8 的参数会 panic。
            if !crate::autostart::is_autostart_launch(
                std::env::args_os().map(|arg| arg.to_string_lossy().into_owned()),
            ) {
                tray::show_window(app.handle());
            }

            // 后台：连守护进程；连不上就试着叫醒它（走计划任务，不弹 UAC）。
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Err(err) = state::connect(&handle).await {
                    tracing::warn!("连不上守护进程：{err}");
                    match daemon::ensure_running(&handle).await {
                        Ok(client) => {
                            if let Err(err) = state::adopt(&handle, client).await {
                                tracing::warn!("接上守护进程失败：{err}");
                            }
                        }
                        Err(err) => tracing::warn!("拉不起守护进程：{err}"),
                    }
                }
                // **登记成被控宿主**（本机能被别人看）。
                //
                // 走**自己的连接**（不复用界面命令那条）——
                // 登记是长连接上的第一件事，不该跟界面命令抢锁。
                start_host(&handle).await;
            });

            // 后台：启动后延迟一会儿**静默**查一次更新。
            //
            // 延迟是刻意的：刚启动就去问网络会拖慢开机（还是在用户最不想等的时候）。
            // 查到了也只是记下来，**不弹窗** —— 界面在「我的」页给一个入口。
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                let state = handle.state::<state::AppState>();
                match updater::check(&handle, &state).await {
                    Ok(info) => {
                        if let Some(version) = info.version {
                            tracing::info!("发现新版本 {version}");
                        }
                    }
                    Err(err) => tracing::warn!("查更新失败：{err}"),
                }
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            // 关窗口 = 隐藏到托盘，不是退出（退出走托盘菜单的「退出」）。
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_status,
            commands::get_devices,
            commands::login,
            commands::register,
            commands::logout,
            commands::account,
            commands::rename_device,
            commands::remove_device,
            commands::join,
            commands::leave,
            commands::set_alias,
            commands::start_daemon,
            commands::ensure_firewall,
            commands::doctor,
            commands::support_bundle,
            commands::speed_test,
            commands::networks,
            commands::create_network,
            commands::join_network,
            commands::leave_network,
            commands::switch_network,
            commands::switch_to_personal_room,
            commands::list_forwards,
            commands::add_forward,
            commands::remove_forward,
            commands::remote_desktop_status,
            commands::remote_desktop_open,
            commands::remote_desktop_input,
            commands::remote_desktop_keyframe,
            commands::remote_desktop_ping,
            commands::remote_desktop_set_display,
            commands::remote_desktop_set_display_mode,
            commands::remote_desktop_host_settings,
            commands::remote_desktop_set_host_settings,
            commands::remote_desktop_feedback,
            commands::check_update,
            commands::download_update,
            commands::install_update,
            commands::app_version,
            commands::remote_desktop_close,
            commands::autostart_status,
            commands::autostart_set,
        ])
        .manage(desktop_state::DesktopState::default())
        .build(tauri::generate_context!())
        .expect("启动 meshlink 桌面端失败")
        .run(|_app, event| {
            // 托盘「退出」：先告诉守护进程「这次是我自己走的」——
            // 不然它会把控制连接断开当成崩溃，又把桌面端拉起来。
            if let tauri::RunEvent::ExitRequested { .. } = event {
                desktop_host::register::announce_exit();
            }
        });
}
