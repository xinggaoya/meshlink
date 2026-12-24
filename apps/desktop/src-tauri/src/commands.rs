//! Tauri 命令：前端 `invoke` 的唯一入口。
//!
//! 命令名与签名是**前端写死的契约**（`packages/ui/src/api/types.ts`
//! 与 `apps/desktop/src/bridge.ts`）：
//!
//! | 命令 | 参数 | 返回 |
//! | --- | --- | --- |
//! | `get_status` | — | `Status` |
//! | `get_devices` | — | `Device[]` |
//! | `login` | `username`, `password`, `device_name`, `server` | `()` |
//! | `register` | `username`, `password`, `device_name`, `server` | `()` |
//! | `logout` | — | `()` |
//! | `account` | — | `AccountInfo \| null` |
//! | `rename_device` | `device_id`, `name` | `()` |
//! | `remove_device` | `device_id` | `()` |
//! | `join` | `server`, `room`, `alias` | `()` |
//! | `leave` | — | `()` |
//! | `set_alias` | `alias` | `()` |
//! | `start_daemon` | — | `()` |
//! | `list_forwards` | — | `Forward[]` |
//! | `add_forward` | `listen`, `peer`, `target` | `()` |
//! | `remove_forward` | `listen` | `()` |
//! | `doctor` | — | `DoctorReport` |
//! | `support_bundle` | — | `SupportBundle` |
//! | `speed_test` | `peer`, `bytes` | `SpeedTestResult` |
//!
//! 失败时 reject 一个对象 `{"kind":"daemon_down"|"needs_admin"|"not_joined"|"api","message":"..."}`，
//! 载荷形状见 [`BridgeError`]。
//!
//! **账号相关的命令（`login` / `register` / `logout` / `account` /
//! `rename_device` / `remove_device`）全是转发**：桌面端不提权、不碰账号数据，
//! 只把请求交给守护进程（本地 NDJSON API），由它去账号服务器换凭据。

use meshlink_core::api::account::AccountNetwork;
use meshlink_core::api::{
    AccountInfo, Device, DoctorReport, FirewallInfo, Request, SpeedTestResult, Status,
    SupportBundle,
};
use meshlink_core::updater::UpdateInfo;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::SocketAddr;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, State};

use crate::daemon;
use crate::error::{self, BridgeError};
use crate::state::{self, AppState};

/// 一条端口转发规则。
///
/// 与 `packages/ui/src/api/types.ts` 的 `Forward` 逐字对应，
/// 也与守护进程 `forward::ForwardInfo` 的 JSON 形状一致。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Forward {
    /// 本地监听地址（`ip:port`）。
    pub listen: String,
    /// 对端节点 ID（设备列表里的 `Device.id`）。
    pub peer: String,
    /// 对端那台机器上的目标地址（`ip:port`）。
    pub target: String,
    /// 建立时间（Unix 秒）。
    pub created: u64,
}

/// 守护进程状态。
#[tauri::command]
pub async fn get_status(app: AppHandle, state: State<'_, AppState>) -> Result<Status, BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let status = state::call_with_timeout(client.status()).await?;
    state.set_status(status.clone());
    crate::tray::refresh_tooltip(&app);
    Ok(status)
}

/// 设备列表。
#[tauri::command]
pub async fn get_devices(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<Device>, BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    state::call_with_timeout(client.devices()).await
}

// ------------------------------------------------------------------ //
// 账号（全部转发给守护进程）
// ------------------------------------------------------------------ //

/// 登录账号（成功即入网）。
///
/// 桌面端**不碰账号数据**：口令只在内存里过一遍，转发给守护进程，
/// 由它去账号服务器换凭据（凭据落在守护进程的数据目录里）。
///
/// `server` 留空 = 不传（守护进程用内置的默认服务器）。
#[tauri::command(rename_all = "snake_case")]
pub async fn login(
    app: AppHandle,
    state: State<'_, AppState>,
    username: String,
    password: String,
    device_name: Option<String>,
    server: Option<String>,
    network_id: Option<String>,
) -> Result<(), BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let request = login_request(
        username,
        password,
        device_name.unwrap_or_default(),
        normalize_server(server),
        network_id,
        false,
    )?;
    state::call_with_timeout_mapped(client.call(request), error::account_error).await?;
    Ok(())
}

/// 注册账号（自助注册，成功即入网）。
///
/// 与 [`login`] 一样只是转发：**不会**因为「本地已经有凭据」就偷偷改成登录。
#[tauri::command(rename_all = "snake_case")]
pub async fn register(
    app: AppHandle,
    state: State<'_, AppState>,
    username: String,
    password: String,
    device_name: Option<String>,
    server: Option<String>,
    network_id: Option<String>,
) -> Result<(), BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let request = register_request(
        username,
        password,
        device_name.unwrap_or_default(),
        normalize_server(server),
        network_id,
    )?;
    let value = state::call_with_timeout_mapped(client.call(request), error::account_error).await?;
    ensure_registered(&value)?;
    Ok(())
}

/// 退出登录（令牌作废 + 删掉本地凭据）。
#[tauri::command]
pub async fn logout(app: AppHandle, state: State<'_, AppState>) -> Result<(), BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    state::call_with_timeout_mapped(client.call(Request::Logout), error::account_error).await?;
    Ok(())
}

/// 当前账号（没登录时是 `null`）。
///
/// 守护进程回的是 `{"account": {...}, "devices": [...]}`；
/// 万一它改成直接回账号对象，也认（见 [`account_from_response`]）。
/// 实在认不出来就退回状态里的那份（`Status.account`）。
#[tauri::command]
pub async fn account(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<AccountInfo>, BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let value =
        state::call_with_timeout_mapped(client.call(Request::Account), error::account_error)
            .await?;
    match account_from_response(value) {
        Some(account) => Ok(Some(account)),
        None => {
            let status = state::call_with_timeout(client.status()).await?;
            Ok(status.account)
        }
    }
}

/// 给账号里的某台设备改名。
///
/// 改的是**账号里**的名字（守护进程顺便把本机别名也跟上）。
#[tauri::command(rename_all = "snake_case")]
pub async fn rename_device(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: Option<String>,
    id: Option<String>,
    name: String,
) -> Result<(), BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let request = rename_device_request(require_device_id(device_id, id)?, name)?;
    state::call_with_timeout_mapped(client.call(request), error::account_error).await?;
    Ok(())
}

/// 移除账号里的某台设备（该设备的凭据作废）。
#[tauri::command(rename_all = "snake_case")]
pub async fn remove_device(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: Option<String>,
    id: Option<String>,
) -> Result<(), BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let request = remove_device_request(require_device_id(device_id, id)?)?;
    state::call_with_timeout_mapped(client.call(request), error::account_error).await?;
    Ok(())
}

/// 账号服务器地址：空 = 用内置的默认服务器（**不传**给守护进程）。
fn normalize_server(server: Option<String>) -> Option<String> {
    server
        .map(|server| server.trim().to_string())
        .filter(|server| !server.is_empty())
}

/// 取设备 ID。
///
/// 契约键是 `device_id`；`id` 是**旧键**（前端的 `bridge.ts` 还在发它），
/// 两个都收一下，免得界面的兼容层没改完时命令直接报错。
fn require_device_id(device_id: Option<String>, id: Option<String>) -> Result<String, BridgeError> {
    device_id
        .or(id)
        .map(|device_id| device_id.trim().to_string())
        .filter(|device_id| !device_id.is_empty())
        .ok_or_else(|| BridgeError::Api("缺少设备 ID（device_id）".to_string()))
}

/// 造「登录」请求。
///
/// **为什么绕 JSON**（和 CLI 的 `login_request` 一个道理）：
/// core 的 `api::Request` 里「登录」与「注册」暂时是**同一个变体**
/// （区分靠 `register` 标志），core 还没加这个字段。
/// 这里按 JSON 造：core 加上字段之后这里就能用上；
/// 守护进程读不到 `register` 就按「登录」处理（**不会**误建账号）。
fn login_request(
    username: String,
    password: String,
    device_name: String,
    server: Option<String>,
    network_id: Option<String>,
    register: bool,
) -> Result<Request, BridgeError> {
    let mut params = account_params(username, password, device_name, server, network_id);
    params.insert("register".to_string(), Value::Bool(register));
    request_from("login", Value::Object(params))
}

/// 造「注册」请求。
///
/// 两种形状都试（core 的变体还在定型，守护进程那边随时会改）：
///
/// 1. **独立的方法 `register`**（`{"method":"register","params":{..}}`）——
///    core 有了 `Request::Register` 变体时走这条；
/// 2. **登录方法 + `register` 标志**（core 的 `Request::Login` 带这个字段时）——
///    这是 CLI 现在用的形状。
///
/// 第 2 种**必须验证标志没被 serde 丢掉**：core 不认识的字段会被**默默丢掉**，
/// 丢掉的话这个请求就是「登录」——注册会变成登录（用户的账号根本没建）。
fn register_request(
    username: String,
    password: String,
    device_name: String,
    server: Option<String>,
    network_id: Option<String>,
) -> Result<Request, BridgeError> {
    let params = account_params(username, password, device_name, server, network_id);

    // 形状 1：独立的方法 `register`。
    if let Ok(request) = request_from("register", Value::Object(params.clone())) {
        return Ok(request);
    }

    // 形状 2：登录方法 + `register` 标志。
    let mut flagged = params;
    flagged.insert("register".to_string(), Value::Bool(true));
    let request = request_from("login", Value::Object(flagged))?;
    if !keeps_flag(&request, "register") {
        return Err(BridgeError::Api(
            "守护进程还不支持「注册」：core 的 api::Request 既没有 `Register` 变体，`Login` 也没有 `register` 字段"
                .to_string(),
        ));
    }
    Ok(request)
}

/// 造「改名」请求。
///
/// 设备 ID 的键名有两种可能（`device_id` 是契约，`id` 是旧键）——
/// 两个都试，哪个能被 core 反序列化就用哪个。
fn rename_device_request(device_id: String, name: String) -> Result<Request, BridgeError> {
    for key in ["device_id", "id"] {
        let mut params = serde_json::Map::new();
        params.insert(key.to_string(), Value::String(device_id.clone()));
        params.insert("name".to_string(), Value::String(name.clone()));
        if let Ok(request) = request_from("rename_device", Value::Object(params)) {
            return Ok(request);
        }
    }
    Err(BridgeError::Api(
        "守护进程的本地 API 还不能改名：core 的 api::Request 没有 `RenameDevice` 变体".to_string(),
    ))
}

/// 造「移除设备」请求（键名同上）。
fn remove_device_request(device_id: String) -> Result<Request, BridgeError> {
    for key in ["device_id", "id"] {
        let mut params = serde_json::Map::new();
        params.insert(key.to_string(), Value::String(device_id.clone()));
        if let Ok(request) = request_from("remove_device", Value::Object(params)) {
            return Ok(request);
        }
    }
    Err(BridgeError::Api(
        "守护进程的本地 API 还不能移除设备：core 的 api::Request 没有 `RemoveDevice` 变体"
            .to_string(),
    ))
}

/// 登录 / 注册的参数（两个方法一样）。
fn account_params(
    username: String,
    password: String,
    device_name: String,
    server: Option<String>,
    network_id: Option<String>,
) -> serde_json::Map<String, Value> {
    let mut params = serde_json::Map::new();
    params.insert("username".to_string(), Value::String(username));
    params.insert("password".to_string(), Value::String(password));
    params.insert("device_name".to_string(), Value::String(device_name));
    params.insert(
        "server".to_string(),
        server.map(Value::String).unwrap_or(Value::Null),
    );
    // 进哪个共享网络（`None` / 空串 = 账号自己的房间）。
    //
    // 前端「不选网络」时会把 `network_id` 传成空串：这里先归一化掉，
    // 别把空串当成网络 id 发给守护进程（那会变成「没有这个共享网络（）」）。
    params.insert(
        "network_id".to_string(),
        network_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    params
}

/// 按「方法名 + 参数」造一个请求。
///
/// 线上跑的形状**永远由 core 决定**（core 序列化出来的才是发出去的那一份），
/// 所以这里只是「把 JSON 变成 core 的 `Request`」——
/// core 还不认识这个方法时直接报错（而不是发一个守护进程看不懂的东西）。
fn request_from(method: &str, params: Value) -> Result<Request, BridgeError> {
    serde_json::from_value(serde_json::json!({ "method": method, "params": params })).map_err(
        |err| BridgeError::Api(format!("守护进程的本地 API 不认识 `{method}` 请求：{err}")),
    )
}

/// 请求里某个布尔标志**有没有真的带上**。
///
/// serde 反序列化时会把**不认识的字段默默丢掉**——
/// 所以「造出来了」不等于「标志送到了」。
fn keeps_flag(request: &Request, flag: &str) -> bool {
    serde_json::to_value(request)
        .ok()
        .and_then(|value| value.pointer(&format!("/params/{flag}")).cloned())
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// 注册之后确认一下：守护进程真的**注册**了，而不是把请求当成了「登录」。
///
/// 守护进程会在响应里回 `"registered": true/false`；
/// 没有这个字段就当「注册成功」（不猜）。
fn ensure_registered(value: &Value) -> Result<(), BridgeError> {
    match value.get("registered").and_then(Value::as_bool) {
        Some(false) => Err(BridgeError::Api(
            "守护进程把「注册」当成了「登录」——账号**没有**被创建".to_string(),
        )),
        _ => Ok(()),
    }
}

/// 从守护进程的响应里取出账号信息。
///
/// * `{"account": {...}, "devices": [...]}` → 取 `account`（没登录时是 `null`）；
/// * 直接就是账号对象（带 `account_id`）→ 取它；
/// * 认不出来 → `None`（调用方再退回 `Status.account`）。
fn account_from_response(value: Value) -> Option<AccountInfo> {
    let object = value.as_object()?;
    if let Some(account) = object.get("account") {
        return serde_json::from_value(account.clone()).ok();
    }
    if object.contains_key("account_id") {
        return serde_json::from_value(value).ok();
    }
    None
}

/// 加入网络。
///
/// 别名的整理（去空白、截到 32 个字符）**由守护进程做**
/// （`api::config::clamp_alias`），这一层不再实现第二套规则。
#[tauri::command]
pub async fn join(
    app: AppHandle,
    state: State<'_, AppState>,
    server: String,
    room: String,
    alias: String,
) -> Result<(), BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    state::call_with_timeout(client.call(Request::Join {
        server,
        room,
        alias,
    }))
    .await?;
    Ok(())
}

/// 离开网络。
#[tauri::command]
pub async fn leave(app: AppHandle, state: State<'_, AppState>) -> Result<(), BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    state::call_with_timeout(client.call(Request::Leave)).await?;
    Ok(())
}

/// 改本机别名。
///
/// 同样交给守护进程整理（它内部会 `clamp_alias`）——
/// 界面侧不再截断一次，免得两套规则打架。
#[tauri::command]
pub async fn set_alias(
    app: AppHandle,
    state: State<'_, AppState>,
    alias: String,
) -> Result<(), BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    state::call_with_timeout(client.call(Request::SetAlias { alias })).await?;
    Ok(())
}

/// 拉起守护进程。
///
/// 走「最高权限的计划任务」：非提权的进程也能运行它，而且**不弹 UAC**
/// （计划任务由安装包以管理员权限创建）。
#[tauri::command]
pub async fn start_daemon(app: AppHandle, state: State<'_, AppState>) -> Result<(), BridgeError> {
    // 守护进程可能刚被换掉（令牌也是新的），先把旧连接丢掉。
    state.disconnect().await;
    let client = daemon::ensure_running(&app).await?;
    state::adopt(&app, client).await?;
    Ok(())
}

/// 确保入站 UDP 被防火墙放行（必要时提权）。
///
/// **转发给守护进程**（它才是提权身份的那个）：
/// 服务跑在 LocalSystem 下，可以直接加防火墙规则；
///  开发模式下守护进程没提权，会弹一次 UAC。
#[tauri::command]
pub async fn ensure_firewall(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<FirewallInfo, BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let value = state::call_with_timeout(client.call(Request::EnsureFirewall)).await?;
    serde_json::from_value(value)
        .map_err(|err| BridgeError::Api(format!("守护进程回的防火墙状态不对：{err}")))
}

/// 跑一遍诊断（逐项给结论）。
///
/// **转发给守护进程**：诊断要看的网卡、路由、防火墙都在提权的那一侧，
/// 桌面端自己只看得到一部分。
#[tauri::command]
pub async fn doctor(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<DoctorReport, BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let value = state::call_with_timeout(client.call(Request::Doctor)).await?;
    serde_json::from_value(value)
        .map_err(|err| BridgeError::Api(format!("守护进程回的诊断报告不对：{err}")))
}

/// 测速：量到某个对端的链路有多快。
///
/// **转发给守护进程**：测速要跑在链路的 QUIC 连接上。
#[tauri::command]
pub async fn speed_test(
    app: AppHandle,
    state: State<'_, AppState>,
    peer: String,
    bytes: Option<u64>,
) -> Result<SpeedTestResult, BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let value = state::call_with_timeout(client.call(Request::SpeedTest { peer, bytes })).await?;
    serde_json::from_value(value)
        .map_err(|err| BridgeError::Api(format!("守护进程回的测速结果不对：{err}")))
}

/// 列出我加入的共享网络。
///
/// **转发给守护进程**：网络成员关系存在账号服务器那侧。
#[tauri::command]
pub async fn networks(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<AccountNetwork>, BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let value = state::call_with_timeout(client.call(Request::Networks)).await?;
    serde_json::from_value(value)
        .map_err(|err| BridgeError::Api(format!("守护进程回的网络列表不对：{err}")))
}

/// 创建一个共享网络。
#[tauri::command]
pub async fn create_network(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
) -> Result<AccountNetwork, BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let value = state::call_with_timeout(client.call(Request::CreateNetwork { name })).await?;
    serde_json::from_value(value)
        .map_err(|err| BridgeError::Api(format!("守护进程回的网络信息不对：{err}")))
}

/// 用加入口令加入一个共享网络。
#[tauri::command]
pub async fn join_network(
    app: AppHandle,
    state: State<'_, AppState>,
    join_key: String,
) -> Result<AccountNetwork, BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let value = state::call_with_timeout(client.call(Request::JoinNetwork { join_key })).await?;
    serde_json::from_value(value)
        .map_err(|err| BridgeError::Api(format!("守护进程回的网络信息不对：{err}")))
}

/// 退出一个共享网络（创建者则是解散）。
#[tauri::command]
pub async fn leave_network(
    app: AppHandle,
    state: State<'_, AppState>,
    network_id: String,
) -> Result<(), BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    state::call_with_timeout(client.call(Request::LeaveNetwork { network_id })).await?;
    Ok(())
}

/// 切换到另一个共享网络（**不用密码**）。
#[tauri::command]
pub async fn switch_network(
    app: AppHandle,
    state: State<'_, AppState>,
    network_id: String,
) -> Result<(), BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    state::call_with_timeout(client.call(Request::SwitchNetwork { network_id })).await?;
    Ok(())
}

/// **切回账号自己的房间**（退出共享网络，回到「同账号设备都在这里」那张网）。
#[tauri::command]
pub async fn switch_to_personal_room(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    state::call_with_timeout(client.call(Request::SwitchToPersonalRoom)).await?;
    Ok(())
}

/// 导出一个支持包（zip）：体检报告 + 设备 + 状态 + 配置 + 日志。
///
/// **转发给守护进程**：数据与日志都在提权的那一侧。
/// 包里**已脱敏**（没有凭据、令牌、口令）。
#[tauri::command]
pub async fn support_bundle(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<SupportBundle, BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let value = state::call_with_timeout(client.call(Request::SupportBundle { out: None })).await?;
    serde_json::from_value(value)
        .map_err(|err| BridgeError::Api(format!("守护进程回的支持包信息不对：{err}")))
}

// ------------------------------------------------------------------ //
// 端口转发（全部转发给守护进程）
// ------------------------------------------------------------------ //

/// 列出所有端口转发规则。
///
/// 守护进程的转发表在**它的内存里** —— 守护进程重启 / 退出登录后会清空。
#[tauri::command]
pub async fn list_forwards(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<Forward>, BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let value = state::call_with_timeout(client.call(Request::ForwardList)).await?;
    forwards_from_response(value)
}

/// 加一条端口转发。
///
/// `listen` / `target` 必须是 `ip:port`（Rust 的 `SocketAddr` 不接受主机名），
/// 解析不了就直接报错，不发请求。
#[tauri::command]
pub async fn add_forward(
    app: AppHandle,
    state: State<'_, AppState>,
    listen: String,
    peer: String,
    target: String,
) -> Result<(), BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let peer = peer.trim().to_string();
    if peer.is_empty() {
        return Err(BridgeError::Api("缺少目标设备（peer）".to_string()));
    }
    let request = Request::Forward {
        listen: parse_addr(&listen, "监听地址")?,
        peer,
        target: parse_addr(&target, "目标地址")?,
    };
    state::call_with_timeout(client.call(request)).await?;
    Ok(())
}

/// 删一条端口转发（按本地监听地址）。
#[tauri::command]
pub async fn remove_forward(
    app: AppHandle,
    state: State<'_, AppState>,
    listen: String,
) -> Result<(), BridgeError> {
    let guard = state.client_guard(&app).await?;
    let client = guard.as_ref().expect("刚连上的客户端一定在");
    let request = Request::ForwardRemove {
        listen: parse_addr(&listen, "监听地址")?,
    };
    state::call_with_timeout(client.call(request)).await?;
    Ok(())
}

/// 解析 `ip:port`。
fn parse_addr(text: &str, label: &str) -> Result<SocketAddr, BridgeError> {
    let addr: SocketAddr = text
        .trim()
        .parse()
        .map_err(|err| BridgeError::Api(format!("{label}格式不对（要 ip:端口）：{err}")))?;
    // **端口 0 也要拦**：那意思是「让系统随机挑一个」，
    // 而守护进程把**请求的**地址存进转发表 —— 用户根本不知道连哪个端口，
    // 这种规则建了也连不上。
    if addr.port() == 0 {
        return Err(BridgeError::Api(format!("{label}的端口要在 1-65535 之间")));
    }
    Ok(addr)
}

/// 从守护进程的响应里取出转发规则。
///
/// 守护进程回的是 `{"forwards": [...]}`；直接回数组也认。
fn forwards_from_response(value: Value) -> Result<Vec<Forward>, BridgeError> {
    let list = match value.get("forwards") {
        Some(found) => found.clone(),
        None => value,
    };
    serde_json::from_value(list)
        .map_err(|err| BridgeError::Api(format!("守护进程回的转发规则读不懂：{err}")))
}

// ------------------------------------------------------------------ //
// 串流远程桌面
// ------------------------------------------------------------------ //

/// 查本机的串流状态（能不能被控）。
#[tauri::command]
pub async fn remote_desktop_status(
    desktop: State<'_, crate::desktop_state::DesktopState>,
) -> Result<RemoteStatus, BridgeError> {
    Ok(RemoteStatus {
        host: desktop.host_registered(),
    })
}

/// 本机的串流状态。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RemoteStatus {
    /// 本机有没有登记成被控宿主。
    pub host: bool,
}

/// 开一个串流远程桌面会话（看别台机器）。
///
/// **自己连守护进程**（不复用界面命令那条连接）——
/// 串流的握手与输入不能把命令面冻住。
#[tauri::command]
pub async fn remote_desktop_open(
    app: AppHandle,
    desktop: State<'_, crate::desktop_state::DesktopState>,
    input: RemoteOpenInput,
    on_frame: Channel<InvokeResponseBody>,
) -> Result<RemoteSession, BridgeError> {
    let client = crate::desktop_state::connect_desktop_client()
        .await
        .map_err(|err| BridgeError::Api(err.to_string()))?;
    let crate::desktop_view::Opened {
        viewer,
        frame_port,
        frame_token,
        negotiated,
    } = crate::desktop_view::Viewer::open(
        client,
        crate::desktop_view::OpenOptions {
            peer: input.peer,
            // **默认不限制分辨率**：由被控端按码率选档（1080p / 1440p）。
            max_w: input.max_w.unwrap_or(0),
            max_h: input.max_h.unwrap_or(0),
            max_fps: input.max_fps.unwrap_or(30),
            // **0 = 被控端按尺寸与帧率算码率**：给固定 8 Mbps 会把 1440p
            // 窗口夹回 1080p（`encode_size_cap`），握手后还得再改一次。
            bitrate_kbps: input.bitrate_kbps.unwrap_or(0),
            controls: input.controls.unwrap_or(true),
            monitor: input.monitor,
            // **默认要硬编码**（被控端没有就回落软编，`encoder` 里说明实际用的）。
            prefer_hw: input.prefer_hw.unwrap_or(true),
            scale_mode: input.scale_mode.clone().unwrap_or_default(),
            viewer_w: input.viewer_w.unwrap_or(0),
            viewer_h: input.viewer_h.unwrap_or(0),
        },
    )
    .await
    .map_err(|err| BridgeError::Api(err.to_string()))?;
    let session_id = viewer.session_id().to_string();
    // 帧泵：把帧从帧端口推到界面。
    // **viewer 拆开用**：帧泵只借用它的连接，命令还要用它发输入。
    let pump_viewer = viewer.clone();
    let pump = {
        let app = app.clone();
        let pump_app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(err) = pump_viewer
                .pump_frames(pump_app, frame_port, frame_token, on_frame)
                .await
            {
                tracing::debug!("帧泵结束：{err}");
            }
        })
    };
    desktop
        .insert(crate::desktop_state::Session { viewer, pump })
        .await;
    Ok(RemoteSession {
        session_id,
        w: negotiated.w,
        h: negotiated.h,
        fps: negotiated.fps,
        monitors: negotiated.monitors,
        bitrate_kbps: negotiated.bitrate_kbps,
        encoder: negotiated.encoder,
        max_fps: negotiated.max_fps,
    })
}

/// 开会话的参数（前端 → 后端）。
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct RemoteOpenInput {
    /// 对端节点 ID。
    pub peer: String,
    /// 想要的最大宽度。
    #[serde(default)]
    pub max_w: Option<u32>,
    /// 想要的最大高度。
    #[serde(default)]
    pub max_h: Option<u32>,
    /// 想要的最大帧率。
    #[serde(default)]
    pub max_fps: Option<u32>,
    /// 想要的码率（千比特每秒）。
    #[serde(default)]
    pub bitrate_kbps: Option<u32>,
    /// 要不要发送输入事件。
    #[serde(default)]
    pub controls: Option<bool>,
    /// 看哪块显示器（`None` = 被控端的主显示器）。
    #[serde(default)]
    pub monitor: Option<u32>,
    /// 要不要硬编码（`None` = 要；被控端没有就回落软编）。
    #[serde(default)]
    pub prefer_hw: Option<bool>,
    /// 分辨率策略：`follow_viewer` / `follow_host` / `custom`。
    #[serde(default)]
    pub scale_mode: Option<String>,
    /// 主控端视频内容区的像素宽（`follow_viewer` 时用）。
    #[serde(default)]
    pub viewer_w: Option<u32>,
    /// 主控端视频内容区的像素高（`follow_viewer` 时用）。
    #[serde(default)]
    pub viewer_h: Option<u32>,
}

/// 一个串流会话的标识与握手结果。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RemoteSession {
    /// 会话 ID。
    pub session_id: String,
    /// 实际宽度。
    pub w: u32,
    /// 实际高度。
    pub h: u32,
    /// 实际帧率。
    pub fps: u32,
    /// 被控端的显示器列表。
    pub monitors: Vec<meshlink_core::desktop::negotiate::MonitorInfo>,
    /// 实际码率（千比特每秒）—— 工具栏要显示「实际生效值」。
    pub bitrate_kbps: u32,
    /// 实际用的编码器（`openh264` / `hw-mft:<厂商>`）。
    pub encoder: String,
    /// 被控端支持的最高帧率（超出的档位要置灰）。
    pub max_fps: u32,
}

/// 送一批输入事件给被控端。
#[tauri::command]
pub async fn remote_desktop_input(
    desktop: State<'_, crate::desktop_state::DesktopState>,
    session_id: String,
    events: Vec<RemoteInputEvent>,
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

/// 一个输入事件（前端 → 后端）。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RemoteInputEvent {
    /// `move` / `button` / `wheel` / `key` / `text`。
    pub kind: String,
    /// 鼠标横坐标。
    #[serde(default)]
    pub x: u16,
    /// 鼠标纵坐标。
    #[serde(default)]
    pub y: u16,
    /// 按键号。
    #[serde(default)]
    pub button: u8,
    /// 按下还是抬起。
    #[serde(default)]
    pub down: bool,
    /// 滚轮横向位移。
    #[serde(default)]
    pub dx: i16,
    /// 滚轮纵向位移。
    #[serde(default)]
    pub dy: i16,
    /// 语义键码。
    #[serde(default)]
    pub vk: u16,
    /// 物理扫描码。
    #[serde(default)]
    pub scancode: u16,
    /// 文本内容。
    #[serde(default)]
    pub text: String,
}

impl RemoteInputEvent {
    /// 转成协议里的输入事件。
    fn into_frame_event(self) -> meshlink_core::desktop::frame::InputEvent {
        use meshlink_core::desktop::frame::InputKind;
        let kind = match self.kind.as_str() {
            "button" => InputKind::MouseButton,
            "wheel" => InputKind::MouseWheel,
            "key" => InputKind::Key,
            "text" => InputKind::Text,
            _ => InputKind::MouseMove,
        };
        meshlink_core::desktop::frame::InputEvent {
            kind,
            x: self.x,
            y: self.y,
            button: self.button,
            down: self.down,
            dx: self.dx,
            dy: self.dy,
            vk: self.vk,
            scancode: self.scancode,
            text: self.text,
        }
    }
}

/// 请求一个关键帧（画面花屏时用）。
#[tauri::command]
pub async fn remote_desktop_keyframe(
    desktop: State<'_, crate::desktop_state::DesktopState>,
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
/// 守护进程给对端发一帧 `Ping`，对端回 `Pong`；
/// 守护进程算出往返延迟后推给界面（`meshlink://remote-latency`）。
#[tauri::command]
pub async fn remote_desktop_ping(
    desktop: State<'_, crate::desktop_state::DesktopState>,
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
    desktop: State<'_, crate::desktop_state::DesktopState>,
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
    desktop: State<'_, crate::desktop_state::DesktopState>,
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

/// **被控端的本地设置**（用户可控的两个开关）。
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct RemoteHostSettings {
    /// 允许主控端改被控端的显示模式（分辨率 / 刷新率）。
    pub allow_display_mode: bool,
    /// 允许主控端远程解锁（往登录界面输密码）。
    pub allow_unlock: bool,
    /// 隐私屏（被控端一键遮挡画面，真实画面不出网）。
    pub privacy_screen: bool,
    /// 断线后自动锁屏。
    pub disconnect_lock: bool,
}

/// 读被控端的本地设置。
#[tauri::command]
pub fn remote_desktop_host_settings() -> Result<RemoteHostSettings, BridgeError> {
    let settings = crate::desktop_host::settings::Settings::load();
    Ok(RemoteHostSettings {
        allow_display_mode: settings.allow_display_mode,
        allow_unlock: settings.allow_unlock,
        privacy_screen: settings.privacy_screen,
        disconnect_lock: settings.disconnect_lock,
    })
}

/// 改被控端的本地设置。
#[tauri::command]
pub fn remote_desktop_set_host_settings(
    allow_display_mode: Option<bool>,
    allow_unlock: Option<bool>,
    privacy_screen: Option<bool>,
    disconnect_lock: Option<bool>,
) -> Result<RemoteHostSettings, BridgeError> {
    let mut settings = crate::desktop_host::settings::Settings::load();
    if let Some(value) = allow_display_mode {
        settings.allow_display_mode = value;
    }
    if let Some(value) = allow_unlock {
        settings.allow_unlock = value;
    }
    if let Some(value) = privacy_screen {
        settings.privacy_screen = value;
    }
    if let Some(value) = disconnect_lock {
        settings.disconnect_lock = value;
    }
    settings
        .save()
        .map_err(|err| BridgeError::Api(err.to_string()))?;
    Ok(RemoteHostSettings {
        allow_display_mode: settings.allow_display_mode,
        allow_unlock: settings.allow_unlock,
        privacy_screen: settings.privacy_screen,
        disconnect_lock: settings.disconnect_lock,
    })
}

/// 上报接收情况（驱动被控端调码率）。
#[tauri::command]
pub async fn remote_desktop_feedback(
    desktop: State<'_, crate::desktop_state::DesktopState>,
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
    desktop: State<'_, crate::desktop_state::DesktopState>,
    session_id: String,
) -> Result<(), BridgeError> {
    let Some(session) = desktop.remove(&session_id).await else {
        return Ok(());
    };
    session.pump.abort();
    session
        .viewer
        .close()
        .await
        .map_err(|err| BridgeError::Api(err.to_string()))
}

/// 查有没有新版本。
///
/// **不跟守护进程打交道**：更新是应用自己的事（守护进程与桌面端同版本，
/// 但更新的是**界面壳**，所以比的是 `tauri.conf.json` 里的版本号）。
#[tauri::command]
pub async fn check_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<UpdateInfo, BridgeError> {
    crate::updater::check(&app, &state).await
}

/// 下载新版本（后台跑，进度走 `meshlink://update-progress` 事件）。
///
/// 命令**立刻返回** —— 下载不能把界面卡住。
#[tauri::command]
pub async fn download_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), BridgeError> {
    crate::updater::download(&app, &state).await
}

/// 把下载好的安装包装上去（用户在安装器里点下一步）。
///
/// **提权**：Windows 的安装包是 perMachine 打的（清单 `requireAdministrator`），
/// 桌面端自己不提权 → 启动时走 `runas`，系统弹 UAC 同意框（见 [`crate::updater`]）。
/// UAC 要等用户点「是/否」，所以整个启动过程放进 `spawn_blocking`，
/// 不占着异步运行时的工作线程。
///
/// 返回一句给用户看的话（各平台做完的事不一样）。
#[tauri::command]
pub async fn install_update(state: State<'_, AppState>) -> Result<String, BridgeError> {
    let package = crate::updater::downloaded_package(&state)
        .ok_or_else(|| BridgeError::Api("还没下载好更新包".to_string()))?;
    tauri::async_runtime::spawn_blocking(move || crate::updater::install_package(&package))
        .await
        .map_err(|err| BridgeError::Api(format!("启动安装程序失败：{err}")))?
}

/// 开机自启：系统里当前是不是开着（每次读系统，不缓存）。
#[tauri::command]
pub fn autostart_status(app: AppHandle) -> Result<bool, BridgeError> {
    crate::autostart::is_enabled(&app)
}

/// 开机自启：开 / 关。
#[tauri::command]
pub fn autostart_set(app: AppHandle, enabled: bool) -> Result<(), BridgeError> {
    crate::autostart::set_enabled(&app, enabled)
}

/// 本机版本号（界面显示用）。
#[tauri::command]
pub fn app_version(app: AppHandle) -> String {
    crate::updater::app_version(&app)
}

#[cfg(test)]
mod tests {
    //! 契约测试：命令名与参数名要和前端的 `apps/desktop/src/bridge.ts` **逐字一致**。
    //!
    //! 对不上时，界面拿到的就是「命令不存在」或者「参数没收到」——
    //! 那种问题在界面上很难看出是后端少注册了一个命令，所以在这里盯住。

    use super::*;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    /// 账号相关的六个命令（前端 `bridge.ts` 里逐字一致）。
    const ACCOUNT_COMMANDS: [&str; 6] = [
        "login",
        "register",
        "logout",
        "account",
        "rename_device",
        "remove_device",
    ];

    /// 每个命令在 Tauri 里接受的参数键。
    ///
    /// 账号命令用 `rename_all = "snake_case"`：Rust 的 `device_name`
    /// 对应前端的 `device_name`。
    const ACCEPTED_ARGS: &[(&str, &[&str])] = &[
        ("get_status", &[]),
        ("get_devices", &[]),
        (
            "login",
            &[
                "username",
                "password",
                "device_name",
                "server",
                "network_id",
            ],
        ),
        (
            "register",
            &[
                "username",
                "password",
                "device_name",
                "server",
                "network_id",
            ],
        ),
        ("logout", &[]),
        ("account", &[]),
        // `id` 是旧键（前端还在发），两个都收。
        ("rename_device", &["device_id", "id", "name"]),
        ("remove_device", &["device_id", "id"]),
        ("join", &["server", "room", "alias"]),
        ("leave", &[]),
        ("set_alias", &["alias"]),
        ("start_daemon", &[]),
        ("ensure_firewall", &[]),
        ("list_forwards", &[]),
        ("add_forward", &["listen", "peer", "target"]),
        ("remove_forward", &["listen"]),
        // 共享网络。
        ("networks", &[]),
        ("create_network", &["name"]),
        ("join_network", &["join_key"]),
        ("leave_network", &["network_id"]),
        ("switch_network", &["network_id"]),
        ("switch_to_personal_room", &[]),
        // 开机自启。
        ("autostart_status", &[]),
        ("autostart_set", &["enabled"]),
    ];

    /// 桌面端工程目录（`apps/desktop/src-tauri`）。
    fn crate_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    /// 前端的桥接实现（`apps/desktop/src/bridge.ts`）。
    fn bridge_ts_path() -> PathBuf {
        crate_dir().join("..").join("src").join("bridge.ts")
    }

    /// 后端的命令注册（`apps/desktop/src-tauri/src/lib.rs`）。
    fn lib_rs_path() -> PathBuf {
        crate_dir().join("src").join("lib.rs")
    }

    /// 读前端的桥接实现。
    fn bridge_ts() -> String {
        std::fs::read_to_string(bridge_ts_path())
            .unwrap_or_else(|err| panic!("读 {} 失败：{err}", bridge_ts_path().display()))
    }

    /// 读后端的命令注册。
    fn lib_rs() -> String {
        std::fs::read_to_string(lib_rs_path())
            .unwrap_or_else(|err| panic!("读 {} 失败：{err}", lib_rs_path().display()))
    }

    /// 从 `lib.rs` 的 `generate_handler![...]` 里抽出注册的命令名。
    fn registered_commands(source: &str) -> BTreeSet<String> {
        let start = source
            .find("generate_handler![")
            .expect("lib.rs 里要有 generate_handler![]");
        let block = &source[start..];
        let end = block.find(']').expect("generate_handler![] 没有闭合");
        let mut names = BTreeSet::new();
        let mut rest = &block[..end];
        while let Some(pos) = rest.find("commands::") {
            rest = &rest[pos + "commands::".len()..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                names.insert(name);
            }
        }
        names
    }

    /// 从 `bridge.ts` 里抽出前端调用的命令名。
    ///
    /// 形如 `call<Status>('get_status')` / `call<void>('login', accountArgs(input))`。
    fn frontend_commands(source: &str) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        let mut rest = source;
        while let Some(pos) = rest.find("call") {
            rest = &rest[pos + "call".len()..];
            // 跳过泛型参数：`call<Account | null>(...)`。
            let rest = rest.trim_start();
            let rest = match rest.strip_prefix('<') {
                Some(after) => match after.find('>') {
                    Some(end) => &after[end + 1..],
                    None => rest,
                },
                None => rest,
            };
            // 跳过 `(` 与空白，找命令名（单引号包着的）。
            let rest = rest.trim_start();
            let Some(after) = rest.strip_prefix('(') else {
                continue;
            };
            let after = after.trim_start();
            let Some(after) = after.strip_prefix('\'') else {
                continue;
            };
            let Some(end) = after.find('\'') else {
                continue;
            };
            names.insert(after[..end].to_string());
        }
        names
    }

    /// 前端给某个命令传的参数键。
    fn frontend_args(source: &str, command: &str) -> BTreeSet<String> {
        let needle = format!("'{command}'");
        let Some(pos) = source.find(&needle) else {
            return BTreeSet::new();
        };
        let rest = source[pos + needle.len()..].trim_start();
        let Some(rest) = rest.strip_prefix(',') else {
            return BTreeSet::new();
        };
        let rest = rest.trim_start();
        if rest.starts_with('{') {
            return object_literal_keys(rest);
        }
        // `accountArgs(input)`：去那个辅助函数里找对象字面量。
        if rest.starts_with("accountArgs(") {
            return account_args_keys(source);
        }
        BTreeSet::new()
    }

    /// `accountArgs()` 辅助函数里的对象字面量键。
    fn account_args_keys(source: &str) -> BTreeSet<String> {
        let start = source
            .find("function accountArgs")
            .expect("bridge.ts 里有 accountArgs 辅助函数");
        let rest = &source[start..];
        let eq = rest.find("= {").expect("accountArgs 里有对象字面量");
        object_literal_keys(&rest[eq + 1..])
    }

    /// 取一个对象字面量的**顶层**键。
    fn object_literal_keys(text: &str) -> BTreeSet<String> {
        let mut keys = BTreeSet::new();
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() || chars[i] != '{' {
            return keys;
        }
        i += 1;
        loop {
            // 跳过空白、逗号与注释。
            loop {
                while i < chars.len() && (chars[i].is_whitespace() || chars[i] == ',') {
                    i += 1;
                }
                if i + 1 < chars.len() && chars[i] == '/' && chars[i + 1] == '/' {
                    while i < chars.len() && chars[i] != '\n' {
                        i += 1;
                    }
                    continue;
                }
                break;
            }
            if i >= chars.len() || chars[i] == '}' {
                break;
            }
            // 键：引号字符串或者标识符。
            let key = if chars[i] == '"' || chars[i] == '\'' {
                let quote = chars[i];
                i += 1;
                let mut key = String::new();
                while i < chars.len() && chars[i] != quote {
                    key.push(chars[i]);
                    i += 1;
                }
                i += 1;
                key
            } else {
                let mut key = String::new();
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '$')
                {
                    key.push(chars[i]);
                    i += 1;
                }
                key
            };
            if key.is_empty() {
                break;
            }
            // 跳过 ':'。
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            if i < chars.len() && chars[i] == ':' {
                i += 1;
            }
            // 跳过值（到同层的 ',' 或 '}'）。
            let mut depth = 0i32;
            while i < chars.len() {
                let c = chars[i];
                if c == '{' || c == '[' || c == '(' {
                    depth += 1;
                } else if c == '}' || c == ']' || c == ')' {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                } else if c == ',' && depth == 0 {
                    break;
                }
                i += 1;
            }
            keys.insert(key);
        }
        keys
    }

    /// 键名归一化：忽略大小写与下划线（`deviceName` 与 `device_name` 算同一个）。
    fn normalize(key: &str) -> String {
        key.chars()
            .filter(|c| *c != '_')
            .flat_map(char::to_lowercase)
            .collect()
    }

    #[test]
    fn the_six_account_commands_are_registered() {
        let registered = registered_commands(&lib_rs());

        for command in ACCOUNT_COMMANDS {
            assert!(
                registered.contains(command),
                "命令 `{command}` 没注册（已注册：{registered:?}）"
            );
        }
    }

    /// 开机自启的两个命令必须在 `generate_handler!` 里注册。
    #[test]
    fn autostart_commands_are_registered() {
        let registered = registered_commands(&lib_rs());
        for command in ["autostart_status", "autostart_set"] {
            assert!(
                registered.contains(command),
                "命令 `{command}` 没注册（已注册：{registered:?}）"
            );
        }
    }

    #[test]
    fn every_frontend_command_is_registered() {
        let registered = registered_commands(&lib_rs());
        let frontend = frontend_commands(&bridge_ts());

        assert!(
            !frontend.is_empty(),
            "一个命令都没从 bridge.ts 里解析出来 —— 解析器坏了"
        );
        for command in &frontend {
            assert!(
                registered.contains(command),
                "前端在调 `{command}`，后端没注册它（已注册：{registered:?}）"
            );
        }
    }

    #[test]
    fn frontend_arguments_are_accepted_by_the_commands() {
        let source = bridge_ts();

        for (command, accepted) in ACCEPTED_ARGS {
            for key in frontend_args(&source, command) {
                let known = accepted.contains(&key.as_str())
                    || accepted.iter().any(|arg| normalize(arg) == normalize(&key));
                assert!(
                    known,
                    "前端给 `{command}` 传的 `{key}` 后端不认（后端只认 {accepted:?}）"
                );
            }
        }
    }

    #[test]
    fn account_commands_send_the_expected_parameters() {
        // 空服务器 = 不传（守护进程用内置的默认服务器）。
        assert_eq!(normalize_server(None), None);
        assert_eq!(normalize_server(Some("  ".to_string())), None);
        assert_eq!(
            normalize_server(Some(" https://acct.example.com ".to_string())),
            Some("https://acct.example.com".to_string())
        );

        // 设备 ID：契约键 `device_id`，旧键 `id` 也收。
        assert_eq!(
            require_device_id(Some("node.1".to_string()), None).unwrap(),
            "node.1"
        );
        assert_eq!(
            require_device_id(None, Some("node.2".to_string())).unwrap(),
            "node.2"
        );
        // 两个都没有 = 报错（不能瞎猜是哪台设备）。
        assert!(require_device_id(None, None).is_err());
        assert!(require_device_id(Some("  ".to_string()), None).is_err());
    }

    #[test]
    fn rename_and_remove_device_use_the_core_variants() {
        // core 现在有 `RenameDevice` / `RemoveDevice` 变体了
        // （上游 dcbf084 之后），所以这两个请求能直接由 core 序列化出来 ——
        // 界面上的「重命名」「移除设备」靠的就是它。
        let request = rename_device_request("node-1".to_string(), "书房".to_string()).unwrap();
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["method"], "rename_device");
        assert_eq!(value["params"]["id"], "node-1");
        assert_eq!(value["params"]["name"], "书房");

        let request = remove_device_request("node-1".to_string()).unwrap();
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["method"], "remove_device");
        assert_eq!(value["params"]["id"], "node-1");
    }

    #[test]
    fn forward_requests_have_the_expected_wire_shape() {
        // 加规则：`{"method":"forward","params":{listen,peer,target}}`。
        let request = Request::Forward {
            listen: parse_addr("0.0.0.0:3390", "监听地址").unwrap(),
            peer: "node.abc".to_string(),
            target: parse_addr("127.0.0.1:3389", "目标地址").unwrap(),
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["method"], "forward");
        assert_eq!(value["params"]["listen"], "0.0.0.0:3390");
        assert_eq!(value["params"]["peer"], "node.abc");
        assert_eq!(value["params"]["target"], "127.0.0.1:3389");

        // 删规则：`{"method":"forward_remove","params":{listen}}`。
        let request = Request::ForwardRemove {
            listen: parse_addr("0.0.0.0:3390", "监听地址").unwrap(),
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["method"], "forward_remove");
        assert_eq!(value["params"]["listen"], "0.0.0.0:3390");
    }

    #[test]
    fn forward_addresses_must_be_ip_port() {
        // 主机名不行（后端是 `SocketAddr`）。
        assert!(parse_addr("example.com:80", "监听地址").is_err());
        assert!(parse_addr("0.0.0.0", "监听地址").is_err());
        assert!(parse_addr("", "监听地址").is_err());
        // 端口越界不行。
        assert!(parse_addr("0.0.0.0:0", "监听地址").is_err());
        assert!(parse_addr("0.0.0.0:70000", "监听地址").is_err());
        // 合法值能过（前后空白会被去掉）。
        assert_eq!(
            parse_addr(" 0.0.0.0:3390 ", "监听地址").unwrap(),
            "0.0.0.0:3390".parse::<SocketAddr>().unwrap()
        );
    }

    #[test]
    fn forward_rules_are_read_from_the_daemon_response() {
        // 守护进程回 `{"forwards": [...]}`。
        let value = serde_json::json!({
            "forwards": [
                {
                    "listen": "0.0.0.0:3390",
                    "peer": "node.abc",
                    "target": "127.0.0.1:3389",
                    "created": 1700000000
                }
            ]
        });
        let rules = forwards_from_response(value).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].listen, "0.0.0.0:3390");
        assert_eq!(rules[0].peer, "node.abc");
        assert_eq!(rules[0].target, "127.0.0.1:3389");
        assert_eq!(rules[0].created, 1700000000);

        // 直接回数组也认（守护进程改成那样也不炸）。
        let direct = serde_json::json!([
            {
                "listen": "127.0.0.1:9000",
                "peer": "node.def",
                "target": "127.0.0.1:22",
                "created": 1
            }
        ]);
        assert_eq!(forwards_from_response(direct).unwrap().len(), 1);

        // 空列表。
        assert!(
            forwards_from_response(serde_json::json!({ "forwards": [] }))
                .unwrap()
                .is_empty()
        );

        // 认不出来就报错（不要静默当成空列表）。
        assert!(forwards_from_response(serde_json::json!({ "forwards": "???" })).is_err());
    }

    #[test]
    fn account_requests_have_the_expected_wire_shape() {
        // 登录：`{"method":"login","params":{username,password,device_name,server}}`。
        let request = login_request(
            "alice".to_string(),
            "pw".to_string(),
            "客厅 PC".to_string(),
            None,
            None,
            false,
        )
        .unwrap();
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["method"], "login");
        assert_eq!(value["params"]["username"], "alice");
        assert_eq!(value["params"]["password"], "pw");
        assert_eq!(value["params"]["device_name"], "客厅 PC");
        assert!(
            value["params"]["server"].is_null(),
            "服务器地址为空 = 不传（守护进程用内置的）：{value}"
        );

        // 服务器地址给了就要带上。
        let request = login_request(
            "alice".to_string(),
            "pw".to_string(),
            "客厅 PC".to_string(),
            Some("https://acct.example.com".to_string()),
            None,
            false,
        )
        .unwrap();
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["params"]["server"], "https://acct.example.com");
    }

    #[test]
    fn the_login_request_carries_the_picked_network() {
        // 「进哪个共享网络」要真的进了请求里 ——
        // 丢了这个字段，登录就会进错组（设备互相看不见）。
        let request = login_request(
            "alice".to_string(),
            "pw".to_string(),
            "客厅 PC".to_string(),
            None,
            Some("net.0123456789abcdef".to_string()),
            false,
        )
        .unwrap();
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["params"]["network_id"], "net.0123456789abcdef");
    }

    #[test]
    fn a_blank_network_id_means_no_network() {
        // 前端「不选网络」发的是空串/空白；它必须变成 `null`（= 账号自己的房间）。
        // 以前原样透传，守护进程会去找一个 id 为空串的网络，
        // 登录直接报「参数不合法：没有这个共享网络（）」。
        for blank in [None, Some(String::new()), Some("   ".to_string())] {
            let request = login_request(
                "alice".to_string(),
                "pw".to_string(),
                "客厅 PC".to_string(),
                None,
                blank.clone(),
                false,
            )
            .unwrap();
            let value = serde_json::to_value(&request).unwrap();
            assert!(
                value["params"]["network_id"].is_null(),
                "{blank:?} 要变成 null：{value}"
            );
        }
    }

    #[test]
    fn register_request_never_becomes_a_plain_login() {
        // 「注册」最怕的事：请求被当成了「登录」（用户的账号根本没建）。
        match register_request(
            "alice".to_string(),
            "pw".to_string(),
            "客厅 PC".to_string(),
            None,
            None,
        ) {
            Ok(request) => {
                let value = serde_json::to_value(&request).unwrap();
                let method = value["method"].as_str().unwrap_or_default();
                let flagged = value
                    .pointer("/params/register")
                    .and_then(|flag| flag.as_bool())
                    == Some(true);
                assert!(
                    method == "register" || flagged,
                    "注册请求不能变成一个不带标志的登录：{value}"
                );
            }
            Err(err) => {
                // core 还没定型时：报一条**看得懂**的错误，而不是偷偷发一个登录。
                assert!(
                    err.message().contains("注册"),
                    "错误要说清是「注册」不支持：{}",
                    err.message()
                );
            }
        }
    }

    #[test]
    fn account_response_is_read_from_the_daemon() {
        // 守护进程现在的形状：`{"account": {...}, "devices": [...]}`。
        let value = serde_json::json!({
            "account": {
                "account_id": "acct.0123456789abcdef",
                "username": "alice",
                "device_id": "node.0123456789abcdef",
                "device_name": "客厅 PC",
            },
            "devices": [],
        });
        let account = account_from_response(value).expect("能取出账号");
        assert_eq!(account.username, "alice");
        assert_eq!(account.device_name, "客厅 PC");

        // 没登录：`{"account": null}` → 没有账号（不是错误）。
        assert!(account_from_response(serde_json::json!({ "account": null })).is_none());

        // 守护进程改成直接回账号对象，也认。
        let bare = serde_json::json!({
            "account_id": "acct.0123456789abcdef",
            "username": "alice",
            "device_id": "node.0123456789abcdef",
            "device_name": "客厅 PC",
        });
        assert_eq!(
            account_from_response(bare).map(|account| account.username),
            Some("alice".to_string())
        );

        // 认不出来 → 交给调用方退回 `Status.account`。
        assert!(account_from_response(serde_json::json!({ "devices": [] })).is_none());
    }
}
