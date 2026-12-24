//! 前端 `invoke` 的唯一入口。
//!
//! 命令名与签名是**前端写死的契约**（`apps/android/src/bridge.ts`）：
//!
//! | 命令 | 参数 | 返回 |
//! | --- | --- | --- |
//! | `get_status` | — | `Status` |
//! | `get_devices` | — | `Device[]` |
//! | `login` | `username`, `password`, `device_name`, `server` | `()` |
//! | `register` | 同上 | `()` |
//! | `logout` | — | `()` |
//! | `account` | — | `AccountInfo \| null` |
//! | `rename_device` | `device_id`, `name` | `()` |
//! | `remove_device` | `device_id` | `()` |
//! | `set_alias` | `alias` | `()` |
//! | `start_daemon` | — | `()` |
//! | `join` | `server`, `room`, `alias` | `()` | ← 老流程（房间口令），前端已不用
//! | `leave` | — | `()` | ← 老流程，前端已不用 |
//!
//! 与桌面端的差别：**安卓没有守护进程**，所以
//!
//! * `login` / `register` = 账号登录（**不需要 VPN 授权**）+ 后台入网；
//! * `start_daemon` = 申请 VPN 授权 + 起内嵌的链路层与 IP 泵（安卓上它就是「拉起守护进程」）。
//!
//! 失败时 reject 一个对象 `{"kind":"daemon_down"|"needs_admin"|"not_joined"|"api","message":"..."}`，
//! 载荷形状见 [`BridgeError`]。

use std::sync::Arc;

use meshlink_core::api::account::AccountNetwork;
use meshlink_core::api::{AccountInfo, Device, Status};
use meshlink_core::updater::UpdateInfo;
use tauri::ipc::{Channel, CommandArg, CommandItem, InvokeBody, InvokeError, InvokeResponseBody};
use tauri::{AppHandle, Runtime, State};

use crate::error::BridgeError;
use crate::state::AppState;

/// 守护进程状态。
#[tauri::command]
pub async fn get_status<R: Runtime>(
    _app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
) -> Result<Status, BridgeError> {
    Ok(state.status())
}

/// 设备列表。
#[tauri::command]
pub async fn get_devices<R: Runtime>(
    _app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<Device>, BridgeError> {
    Ok(state.devices())
}

/// 加入网络：写配置 + 申请 VPN 授权 + 起内嵌守护逻辑。
#[tauri::command]
pub async fn join<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    server: String,
    room: String,
    alias: String,
) -> Result<(), BridgeError> {
    let server: std::net::SocketAddr = server
        .trim()
        .parse()
        .map_err(|_| BridgeError::api(format!("会合服务器地址不合法：{server}")))?;
    let room = room.trim().to_string();
    if room.is_empty() {
        return Err(BridgeError::api("房间口令不能为空"));
    }
    // 别名的整理（去空白、截到 32 个字符）由 core 的 `clamp_alias` 做，
    // 这一层不再实现第二套规则。
    let alias = meshlink_core::api::config::clamp_alias(&alias)
        .map_err(|err| BridgeError::api(err.to_string()))?;

    let config = meshlink_core::api::config::Config {
        server,
        room,
        alias,
    };
    state.write_config(config)?;
    state.start(&app).await
}

/// 离开网络：停泵、关网卡、断 VPN。
#[tauri::command]
pub async fn leave<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
) -> Result<(), BridgeError> {
    state.leave(&app).await
}

/// 改本机别名。
///
/// 别名是会合服务器的 `/R3` 报文里报给对端的，**要重启链路层才对端生效**；
/// 安卓上就是「重启 App」。这里先把别名写进配置，界面立刻显示新别名。
#[tauri::command]
pub async fn set_alias<R: Runtime>(
    _app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    alias: String,
) -> Result<(), BridgeError> {
    state.set_alias(&alias)?;
    tracing::info!("别名已改（对端要等安卓端重启后才看得到）：{alias}");
    Ok(())
}

/// 拉起守护进程（安卓上 = 申请 VPN 授权 + 起内嵌的链路层与 IP 泵）。
#[tauri::command]
pub async fn start_daemon<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
) -> Result<(), BridgeError> {
    state.start(&app).await
}

// ------------------------------------------------------------------ //
// 账号
// ------------------------------------------------------------------ //

/// 登录（**成功即入网**）。
///
/// **登录不需要 VPN 授权**：VPN 授权是入网（建 TUN）时的事。
/// 所以登录命令只做账号那部分（登录 → 存凭据 → 拉设备列表），
/// 入网在**后台**跑（要弹系统授权框，不能挡着命令）。
///
/// 参数：`username` / `password` / `device_name` / `server`（空 = 默认服务器）。
#[tauri::command]
pub async fn login<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    username: String,
    password: String,
    device_name: DeviceNameArg,
    server: Option<String>,
    network_id: Option<String>,
) -> Result<(), BridgeError> {
    state
        .inner()
        .login_account(
            &app,
            &username,
            &password,
            &device_name.0,
            server.as_deref(),
            false,
            network_id.as_deref(),
        )
        .await
}

/// 注册（自助注册：服务端建账号，**登录即绑定设备**）。
///
/// 参数与 [`login`] 一样。
#[tauri::command]
pub async fn register<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    username: String,
    password: String,
    device_name: DeviceNameArg,
    server: Option<String>,
    network_id: Option<String>,
) -> Result<(), BridgeError> {
    state
        .inner()
        .login_account(
            &app,
            &username,
            &password,
            &device_name.0,
            server.as_deref(),
            true,
            network_id.as_deref(),
        )
        .await
}

/// 退出登录：令牌作废 + 清凭据 + 停链路层。
#[tauri::command]
pub async fn logout<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
) -> Result<(), BridgeError> {
    state.inner().logout_account(&app).await
}

/// 当前账号（没登录时是 `null`）。
#[tauri::command]
pub async fn account(state: State<'_, Arc<AppState>>) -> Result<Option<AccountInfo>, BridgeError> {
    Ok(state.inner().account_info())
}

/// 给账号里的某台设备改名。
#[tauri::command]
pub async fn rename_device(
    state: State<'_, Arc<AppState>>,
    device_id: DeviceIdArg,
    name: String,
) -> Result<(), BridgeError> {
    state.inner().rename_device(&device_id.0, &name).await
}

/// 移除账号里的某台设备（该设备的凭据立即失效）。
#[tauri::command]
pub async fn remove_device<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    device_id: DeviceIdArg,
) -> Result<(), BridgeError> {
    state.inner().remove_device(&app, &device_id.0).await
}

// ------------------------------------------------------------------ //
// 共享网络
// ------------------------------------------------------------------ //

/// 我加入的共享网络。
#[tauri::command]
pub async fn networks(state: State<'_, Arc<AppState>>) -> Result<Vec<AccountNetwork>, BridgeError> {
    state.inner().list_networks().await
}

/// 创建一个共享网络（**建完就进去**）。
#[tauri::command]
pub async fn create_network<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    name: String,
) -> Result<AccountNetwork, BridgeError> {
    state.inner().create_network(&app, &name).await
}

/// 用加入口令加入一个共享网络（**加完就进去**）。
#[tauri::command]
pub async fn join_network<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    join_key: String,
) -> Result<AccountNetwork, BridgeError> {
    state.inner().join_network(&app, &join_key).await
}

/// 退出（或解散）一个共享网络。
#[tauri::command]
pub async fn leave_network<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    network_id: NetworkIdArg,
) -> Result<(), BridgeError> {
    state.inner().leave_network(&app, &network_id.0).await
}

/// 切换到另一个共享网络（**不用密码**）。
#[tauri::command]
pub async fn switch_network<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    network_id: NetworkIdArg,
) -> Result<(), BridgeError> {
    state.inner().switch_network(&app, &network_id.0).await
}

/// **切回账号自己的房间**（退出共享网络，回到「同账号设备都在这里」那张网）。
#[tauri::command]
pub async fn switch_to_personal_room<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, Arc<AppState>>,
) -> Result<(), BridgeError> {
    state.inner().switch_to_personal_room(&app).await
}

// ------------------------------------------------------------------ //
// 参数（前端的名字有几种写法，这里都收）
// ------------------------------------------------------------------ //

/// 设备 ID 参数。
///
/// 前端把它叫过 `id`（`apps/android/src/bridge.ts`）、`device_id`
/// （命令契约里写的）、`deviceId`（Tauri v2 的 camelCase 约定）——
/// Tauri 的参数名**只能选一种约定**（`rename_all`），所以这里自己
/// 从 IPC 载荷里按别名找。
#[derive(Debug, Clone)]
pub struct DeviceIdArg(pub String);

/// 设备名参数（前端可能叫 `device_name` 或 `deviceName`）。
#[derive(Debug, Clone)]
pub struct DeviceNameArg(pub String);

/// 网络 ID 参数（前端可能叫 `network_id` 或 `networkId`）。
#[derive(Debug, Clone)]
pub struct NetworkIdArg(pub String);

/// 从 IPC 载荷里按别名找一个字符串参数（取第一个有的）。
fn pick_alias(payload: &serde_json::Value, aliases: &[&str]) -> Option<String> {
    aliases.iter().find_map(|alias| {
        payload
            .get(*alias)
            .and_then(|value| value.as_str())
            .map(str::to_string)
    })
}

// ------------------------------------------------------------------ //
// 串流远程桌面（只做主控）
// ------------------------------------------------------------------ //

/// 开一个串流远程桌面会话（看桌面设备）。
///
/// **安卓端在进程内持有链路层**，所以直接开流 ——
/// 不像桌面端要经守护进程代开。
#[tauri::command]
pub async fn remote_desktop_open(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    desktop: State<'_, Arc<crate::desktop_state::DesktopState>>,
    input: crate::desktop_view::RemoteOpenInput,
    on_frame: Channel<InvokeResponseBody>,
) -> Result<crate::desktop_view::RemoteSession, BridgeError> {
    let manager = state
        .manager()
        .ok_or_else(|| BridgeError::NotJoined("还没有加入网络".to_string()))?;
    let options = crate::desktop_view::OpenOptions {
        peer: input.peer.clone(),
        max_w: input.max_w.unwrap_or(0),
        max_h: input.max_h.unwrap_or(0),
        max_fps: input.max_fps.unwrap_or(30),
        // **0 = 被控端按尺寸算码率**（固定值会把大窗口夹回 1080p）。
        bitrate_kbps: input.bitrate_kbps.unwrap_or(0),
        controls: input.controls.unwrap_or(true),
        monitor: input.monitor,
        prefer_hw: input.prefer_hw.unwrap_or(true),
        scale_mode: input
            .scale_mode
            .unwrap_or_else(|| "follow_viewer".to_string()),
        viewer_w: input.viewer_w.unwrap_or(0),
        viewer_h: input.viewer_h.unwrap_or(0),
    };
    let (viewer, w, h, fps, bitrate_kbps, encoder, max_fps) =
        crate::desktop_view::Viewer::open(app, &manager, options, on_frame)
            .await
            .map_err(|err| BridgeError::Api(err.to_string()))?;
    let session_id = viewer.session_id().to_string();
    desktop
        .insert(crate::desktop_state::Session { viewer })
        .await;
    Ok(crate::desktop_view::RemoteSession {
        session_id,
        w,
        h,
        fps,
        bitrate_kbps,
        encoder,
        max_fps,
    })
}

/// 送一批输入事件给被控端。
#[tauri::command]
pub async fn remote_desktop_input(
    desktop: State<'_, Arc<crate::desktop_state::DesktopState>>,
    session_id: String,
    events: Vec<crate::desktop_view::RemoteInputEvent>,
) -> Result<(), BridgeError> {
    let session = desktop
        .get(&session_id)
        .await
        .ok_or_else(|| BridgeError::Api(format!("没有这个串流会话：{session_id}")))?;
    let events: Vec<meshlink_core::desktop::frame::InputEvent> = events
        .into_iter()
        .map(|event| event.into_frame_event())
        .collect();
    session
        .viewer
        .send_input(&events)
        .await
        .map_err(|err| BridgeError::Api(err.to_string()))
}

/// 请求一个关键帧（画面花屏时用）。
#[tauri::command]
pub async fn remote_desktop_keyframe(
    desktop: State<'_, Arc<crate::desktop_state::DesktopState>>,
    session_id: String,
) -> Result<(), BridgeError> {
    let session = desktop
        .get(&session_id)
        .await
        .ok_or_else(|| BridgeError::Api(format!("没有这个串流会话：{session_id}")))?;
    session
        .viewer
        .request_keyframe()
        .await
        .map_err(|err| BridgeError::Api(err.to_string()))
}

/// **发起一次延迟探测**（Ping / Pong）。
///
/// 安卓端自己发 `Ping`、自己算往返延迟，
/// 然后推给界面（`meshlink://remote-latency`）。
#[tauri::command]
pub async fn remote_desktop_ping(
    desktop: State<'_, Arc<crate::desktop_state::DesktopState>>,
    session_id: String,
) -> Result<(), BridgeError> {
    let session = desktop
        .get(&session_id)
        .await
        .ok_or_else(|| BridgeError::Api(format!("没有这个串流会话：{session_id}")))?;
    session
        .viewer
        .ping()
        .await
        .map_err(|err| BridgeError::Api(err.to_string()))
}

/// **改分辨率 / 帧率 / 码率**（会话中切换，不重建会话）。
#[tauri::command]
pub async fn remote_desktop_set_display(
    desktop: State<'_, Arc<crate::desktop_state::DesktopState>>,
    session_id: String,
    scale_mode: String,
    w: u32,
    h: u32,
    fps: u32,
    bitrate_kbps: u32,
) -> Result<(), BridgeError> {
    let session = desktop
        .get(&session_id)
        .await
        .ok_or_else(|| BridgeError::Api(format!("没有这个串流会话：{session_id}")))?;
    session
        .viewer
        .set_display(&scale_mode, w, h, fps, bitrate_kbps)
        .await
        .map_err(|err| BridgeError::Api(err.to_string()))
}

/// **改被控端显示器的真实显示模式**（或恢复原状）。
#[tauri::command]
pub async fn remote_desktop_set_display_mode(
    desktop: State<'_, Arc<crate::desktop_state::DesktopState>>,
    session_id: String,
    w: u32,
    h: u32,
    fps: u32,
    restore: bool,
) -> Result<(), BridgeError> {
    let session = desktop
        .get(&session_id)
        .await
        .ok_or_else(|| BridgeError::Api(format!("没有这个串流会话：{session_id}")))?;
    session
        .viewer
        .set_display_mode(w, h, fps, restore)
        .await
        .map_err(|err| BridgeError::Api(err.to_string()))
}

/// 上报接收情况（驱动被控端调码率）。
#[tauri::command]
pub async fn remote_desktop_feedback(
    desktop: State<'_, Arc<crate::desktop_state::DesktopState>>,
    session_id: String,
    recv_frames: u32,
    lost_frames: u32,
    dec_ms: u32,
    queue_ms: u32,
) -> Result<(), BridgeError> {
    let session = desktop
        .get(&session_id)
        .await
        .ok_or_else(|| BridgeError::Api(format!("没有这个串流会话：{session_id}")))?;
    session
        .viewer
        .send_feedback(recv_frames, lost_frames, dec_ms, queue_ms)
        .await
        .map_err(|err| BridgeError::Api(err.to_string()))
}

/// 关掉串流会话。
#[tauri::command]
pub async fn remote_desktop_close(
    desktop: State<'_, Arc<crate::desktop_state::DesktopState>>,
    session_id: String,
) -> Result<(), BridgeError> {
    let Some(session) = desktop.remove(&session_id).await else {
        return Ok(());
    };
    session
        .viewer
        .close()
        .await
        .map_err(|err| BridgeError::Api(err.to_string()))
}

/// 查有没有新版本。
#[tauri::command]
pub async fn check_update<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, crate::updater::UpdateState>,
) -> Result<UpdateInfo, BridgeError> {
    crate::updater::check(&app, &state).await
}

/// 下载新版本（后台跑，进度走 `meshlink://update-progress` 事件）。
#[tauri::command]
pub async fn download_update<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, crate::updater::UpdateState>,
    mesh: State<'_, Arc<AppState>>,
) -> Result<(), BridgeError> {
    let dir = crate::updater::data_dir(&mesh);
    crate::updater::download(&app, &state, &dir).await
}

/// 起系统的安装界面装下载好的 APK（用户在系统界面点「安装」）。
///
/// 返回一句给用户看的话（与桌面端同一个形状）。
#[tauri::command]
pub async fn install_update<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, crate::updater::UpdateState>,
) -> Result<String, BridgeError> {
    crate::updater::install(&app, &state).await?;
    Ok("安装界面已打开，请在系统界面完成安装".to_string())
}

/// 本机版本号（界面显示用）。
#[tauri::command]
pub fn app_version<R: Runtime>(app: AppHandle<R>) -> String {
    crate::updater::app_version(&app)
}

impl<'de, R: Runtime> CommandArg<'de, R> for DeviceIdArg {
    fn from_command(command: CommandItem<'de, R>) -> Result<Self, InvokeError> {
        let found = match command.message.payload() {
            InvokeBody::Json(payload) => pick_alias(payload, &["id", "device_id", "deviceId"]),
            InvokeBody::Raw(_) => None,
        };
        found.map(DeviceIdArg).ok_or_else(|| {
            InvokeError::from("缺少设备 ID（id / device_id / deviceId）".to_string())
        })
    }
}

impl<'de, R: Runtime> CommandArg<'de, R> for DeviceNameArg {
    fn from_command(command: CommandItem<'de, R>) -> Result<Self, InvokeError> {
        let found = match command.message.payload() {
            InvokeBody::Json(payload) => pick_alias(payload, &["device_name", "deviceName"]),
            InvokeBody::Raw(_) => None,
        };
        // 设备名是**可选**的（没给就用本机名）——所以没找到不算错。
        Ok(DeviceNameArg(found.unwrap_or_default()))
    }
}

impl<'de, R: Runtime> CommandArg<'de, R> for NetworkIdArg {
    fn from_command(command: CommandItem<'de, R>) -> Result<Self, InvokeError> {
        let found = match command.message.payload() {
            InvokeBody::Json(payload) => pick_alias(payload, &["network_id", "networkId"]),
            InvokeBody::Raw(_) => None,
        };
        found
            .map(NetworkIdArg)
            .ok_or_else(|| InvokeError::from("缺少网络 ID（network_id / networkId）".to_string()))
    }
}
