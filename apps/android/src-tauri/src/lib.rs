//! meshlink 安卓客户端（Tauri v2 后端）。
//!
//! 安卓端**没有守护进程**：链路层（`meshlink_core::link::Manager`）与
//! IP 泵（`meshlink_core::mesh::Mesh`）都跑在本进程里，虚拟网卡是
//! `VpnService` 给的 fd（`meshlink_core::tun::TunIo::from_fd` 接管）。
//!
//! ## 结构
//!
//! | 文件 | 干什么 |
//! |---|---|
//! | `state.rs` | 运行时状态机 + 「内嵌守护逻辑」（起链路层、等虚拟 IP、建网卡、起泵）+ 账号（登录 / 登出 / 设备列表合并） |
//! | `commands.rs` | 前端 `invoke` 的命令（命令名与桌面前端一致） |
//! | `error.rs` | 跨进程错误载荷（与 `packages/ui` 的 `BridgeError` 一致） |
//! | `plugins/vpn` | `VpnService` 的 Kotlin 实现（授权、建 TUN、`protect`） |
//!
//! ## 与桌面的差别
//!
//! * 数据目录：安卓的应用私有目录（`/data/data/<包名>/files`），
//!   由 `meshlink_core::api::paths` 的安卓分支给出。
//! * 没有「提权」这回事：`needs_admin` 在安卓上表示「用户没给 VPN 授权」。
//! * 虚拟网卡的地址就是**虚拟 IP**（会合服务器按节点 ID 分配的），
//!   所以顺序是「先起链路层（拿虚拟 IP）→ 后建网卡」。
//!
//! ## 账号与入网是分开的
//!
//! * **登录**（`login` / `register`）= 账号 API + 存凭据 + 拉设备列表。
//!   **不需要 VPN 授权**。
//! * **入网**（建 TUN）= 要 VPN 授权。
//!
//! 所以「已登录但还没授权 VPN」是个合法的中间状态：
//! `Status.logged_in = true` 而 `Status.tun = None`（文案由界面那边定）。

mod commands;
mod desktop_state;
mod desktop_view;
mod error;
mod state;
mod updater;

use std::path::PathBuf;
use std::sync::Arc;

use tauri::Manager;

/// Tauri 应用的入口。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let context = tauri::generate_context!();
    // 数据目录要在**别的线程起来之前**定下来（环境变量在多线程下改不安全）。
    let dir = init_data_dir(context.config().identifier.as_str());

    tauri::Builder::default()
        .plugin(vpn::init())
        .plugin(installer::init())
        // 自动更新的状态（查到的新版本、下载好的 APK）。
        .manage(updater::UpdateState::default())
        .setup(|app| {
            // 日志：安卓上 stdout 会进 logcat（标签 RustStdoutStderr）。
            let _ = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::INFO)
                .with_target(false)
                .try_init();

            let node_id = meshlink_core::api::config::node_id(&dir)
                .map_err(|err| format!("读节点 ID 失败：{err}"))?;
            tracing::info!("节点 ID {node_id}，数据目录 {}", dir.display());

            let state = Arc::new(state::AppState::new(dir, node_id));
            app.manage(state.clone());
            // 状态推送（事件名与桌面前端一致）。
            state::spawn_publisher(app.handle().clone(), state.clone());
            // 账号的设备列表定期刷新（账号服务器连不上就退回链路层的成员表）。
            state::spawn_account_refresher(state.clone());

            // 后台：启动后延迟一会儿**静默**查一次更新。
            //
            // 延迟是刻意的：刚启动就去问网络会拖慢开机（还是在用户最不想等的时候）。
            // 查到了也只是推个事件，**不弹窗** —— 界面在「我的」页给一个入口。
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                let state = handle.state::<updater::UpdateState>();
                match updater::check(&handle, &state).await {
                    Ok(info) => {
                        if let Some(version) = info.version {
                            tracing::info!("发现新版本 {version}");
                        }
                    }
                    Err(err) => tracing::warn!("查更新失败：{err}"),
                }
            });

            // 恢复上次的状态：App 被系统杀掉后重开 → 读凭据 → 自动登录 → 自动入网。
            // （VPN 已经授权过的话，系统不会再弹框。）
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let state = handle.state::<Arc<state::AppState>>();
                // 有账号凭据 → 自动登录（用本地凭据，不用再输密码）→ 自动入网。
                if state.logged_in() {
                    tracing::info!("发现本地账号凭据，自动登录");
                    if !state.has_config() {
                        // 用户离开过网络（组号被清空）：账号还在，但不自动入网。
                        tracing::info!("用户离开过网络：账号还在，但不自动入网");
                        return;
                    }
                    if let Err(err) = state.start(&handle).await {
                        tracing::warn!("自动入网失败：{err}");
                    }
                    return;
                }
                // 没有账号 → 看是不是还有上次的组网配置（房间口令的老流程）。
                if !state.has_config() {
                    return;
                }
                tracing::info!("发现上次的组网配置，重新入网");
                if let Err(err) = state.start(&handle).await {
                    tracing::warn!("重新入网失败：{err}");
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_status,
            commands::get_devices,
            commands::join,
            commands::leave,
            commands::set_alias,
            commands::start_daemon,
            commands::login,
            commands::register,
            commands::logout,
            commands::account,
            commands::rename_device,
            commands::remove_device,
            // 共享网络（与桌面对齐：安卓也能建 / 加 / 切）。
            commands::networks,
            commands::create_network,
            commands::join_network,
            commands::leave_network,
            commands::switch_network,
            commands::switch_to_personal_room,
            commands::remote_desktop_open,
            commands::remote_desktop_input,
            commands::remote_desktop_keyframe,
            commands::remote_desktop_ping,
            commands::remote_desktop_set_display,
            commands::remote_desktop_set_display_mode,
            commands::remote_desktop_feedback,
            commands::remote_desktop_close,
            commands::check_update,
            commands::download_update,
            commands::install_update,
            commands::app_version,
        ])
        .run(context)
        .expect("启动 meshlink 安卓端失败");
}

/// 定下数据目录，并把它写进环境变量（安卓上 `api::paths` 靠它找配置）。
#[cfg(target_os = "android")]
fn init_data_dir(identifier: &str) -> PathBuf {
    let files = android_files_dir(identifier);
    // SAFETY: 进程刚起来，只有主线程；此时还没有别的线程会读这个环境变量。
    unsafe {
        std::env::set_var(
            meshlink_core::api::paths::ANDROID_DATA_DIR_ENV,
            files.to_string_lossy().as_ref(),
        );
    }
    files.join(meshlink_core::api::paths::APP_DIR)
}

/// 定下数据目录（非安卓：走 core 的平台规则）。
#[cfg(not(target_os = "android"))]
fn init_data_dir(_identifier: &str) -> PathBuf {
    meshlink_core::api::paths::data_dir(false, None)
}

/// 安卓的应用私有目录（`Context.getFilesDir()` 的等价物）。
///
/// 新版 Android 是 `/data/user/0/<包名>`，老的是 `/data/data/<包名>`（软链）——
/// 两个都试一下，先能建出来的那个算数。
#[cfg(target_os = "android")]
fn android_files_dir(identifier: &str) -> PathBuf {
    for base in ["/data/user/0", "/data/data"] {
        let dir = std::path::Path::new(base).join(identifier).join("files");
        if std::fs::create_dir_all(&dir).is_ok() {
            return dir;
        }
    }
    std::path::Path::new("/data/data")
        .join(identifier)
        .join("files")
}
