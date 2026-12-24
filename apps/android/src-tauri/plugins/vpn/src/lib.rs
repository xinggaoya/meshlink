//! meshlink 的 VpnService 插件。
//!
//! Rust 侧只是一层薄壳：把四个命令转给 Kotlin 的 `cn.meshlink.vpn.VpnPlugin`，
//! 由它调用系统的 `VpnService` 建 TUN，并把 fd 交回 Rust。
//!
//! 命令（Rust → Kotlin）：
//!
//! | 命令 | 参数 | 返回 | 含义 |
//! |---|---|---|---|
//! | `vpn_prepare` | – | `bool` | 弹系统 VPN 授权框；已授权时直接返回 true |
//! | `vpn_establish` | `addr`, `prefix`, `mtu`, `revoke` | `fd`, `iface` | 建立 TUN，返回 fd 与网卡名 |
//! | `vpn_stop` | – | – | 断开 TUN、停掉前台服务 |
//! | `protect` | `fd` | `bool` | 让 socket 绕开自己的 TUN |
//!
//! 桌面上没有 Kotlin 实现，调用会返回「只在移动端可用」。
//!
//! ## 插件**不向前端暴露任何命令**
//!
//! 前端（WebView）调不到本插件的任何命令：插件的 `invoke_handler` 是空的，
//! 能力文件（`capabilities/default.json`）里也没有 `vpn:*` 权限。
//! `protect(fd)` 能对任意 fd 调用、`vpn_establish` 能建任意地址的 TUN ——
//! 这两个能力绝不能开给 WebView。Rust 侧走 `app.state::<Vpn<R>>()` 直接调插件句柄。
//!
//! ## 线程模型
//!
//! `run_mobile_plugin` 是阻塞的（等 Kotlin 那边 resolve）。
//! Kotlin 的 `@Command` 跑在安卓 UI 线程上，而 UI 线程不会被阻塞
//! （Kotlin 侧把耗时的部分丢给了后台线程），所以 Rust 侧在哪个线程调用都安全；
//! 但仍建议走 [`spawn_blocking`]，别占着异步运行时的工作线程。

use serde::{Deserialize, Serialize};
use tauri::{
    Runtime,
    plugin::{Builder, TauriPlugin},
};

// 桌面端没有 Kotlin 实现，用不到 manage()
#[cfg(mobile)]
use tauri::Manager;

/// Kotlin 插件的包名，必须与 `VpnPlugin.kt` 的 package 一致。
#[cfg(mobile)]
const PLUGIN_IDENTIFIER: &str = "cn.meshlink.vpn";

/// 插件句柄：Rust 侧通过它调用 Kotlin 的 `@Command` 方法。
pub struct Vpn<R: Runtime> {
    #[cfg(mobile)]
    handle: tauri::plugin::PluginHandle<R>,
    #[cfg(not(mobile))]
    _marker: std::marker::PhantomData<fn() -> R>,
}

// 手写 Clone：derive 会额外要求 `R: Clone`，而 Runtime 并不保证。
impl<R: Runtime> Clone for Vpn<R> {
    fn clone(&self) -> Self {
        #[cfg(mobile)]
        {
            Self {
                handle: self.handle.clone(),
            }
        }
        #[cfg(not(mobile))]
        {
            Self {
                _marker: std::marker::PhantomData,
            }
        }
    }
}

/// 空参数：Kotlin 侧 `invoke.parseArgs` 需要一个 JSON 对象，不能是 `null`。
#[derive(Debug, Serialize)]
struct NoArgs {}

#[derive(Debug, Serialize)]
struct EstablishArgs {
    addr: String,
    prefix: u8,
    mtu: u32,
    /// 「系统撤销了 VPN」的回调通道（Tauri `Channel` 序列化后的字符串）。
    ///
    /// 格式是 `"__CHANNEL__:<id>"`：Kotlin 侧（Jackson）认得这个格式，
    /// 会把它变成一个能往 Rust 推消息的 `Channel`。
    /// 通道掉了也不影响建网卡（Rust 侧还有别的兜底信号）。
    #[serde(skip_serializing_if = "Option::is_none")]
    revoke: Option<String>,
}

#[derive(Debug, Serialize)]
struct ProtectArgs {
    fd: i32,
}

#[derive(Debug, Deserialize)]
struct PrepareResponse {
    prepared: bool,
}

#[derive(Debug, Deserialize)]
struct EstablishResponse {
    fd: i32,
    /// 虚拟网卡的接口名（安卓上 `tun0` / `tun1`…；查不到就是 `None`）。
    #[serde(default)]
    iface: Option<String>,
}

/// Kotlin 侧回的设备名。
#[derive(Debug, Deserialize)]
struct DeviceNameResponse {
    /// 本机的真实设备名（空串 = 取不到）。
    #[serde(default)]
    name: String,
}

/// Kotlin 侧回的本机局域网地址。
#[derive(Debug, Deserialize)]
struct LocalAddressesResponse {
    /// 本机的局域网 IPv4 地址（空数组 = 取不到）。
    #[serde(default)]
    addresses: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ProtectResponse {
    ok: bool,
}

impl<R: Runtime> Vpn<R> {
    /// 调 Kotlin 的 `@Command` 方法，阻塞到对方 resolve。
    #[cfg(mobile)]
    fn call<T: serde::de::DeserializeOwned>(
        &self,
        command: &str,
        payload: serde_json::Value,
    ) -> Result<T, String> {
        self.handle
            .run_mobile_plugin(command, payload)
            .map_err(|e| e.to_string())
    }

    #[cfg(not(mobile))]
    fn call<T: serde::de::DeserializeOwned>(
        &self,
        _command: &str,
        _payload: serde_json::Value,
    ) -> Result<T, String> {
        Err("VpnService 插件只在移动端可用".to_string())
    }

    /// 弹系统 VPN 授权框。已经授权过时不会弹，直接返回 true。
    pub fn prepare_blocking(&self) -> Result<bool, String> {
        let payload = serde_json::to_value(NoArgs {}).map_err(|e| e.to_string())?;
        let resp: PrepareResponse = self.call("vpn_prepare", payload)?;
        Ok(resp.prepared)
    }

    /// 建立 TUN，返回 `(fd, 网卡名)`（Rust 侧交给 tun-rs）。
    ///
    /// * `revoke`：「系统撤销了 VPN」的回调通道（Tauri `Channel` 序列化后的字符串）。
    pub fn establish_blocking(
        &self,
        addr: &str,
        prefix: u8,
        mtu: u32,
        revoke: Option<String>,
    ) -> Result<(i32, Option<String>), String> {
        let payload = serde_json::to_value(EstablishArgs {
            addr: addr.to_string(),
            prefix,
            mtu,
            revoke,
        })
        .map_err(|e| e.to_string())?;
        let resp: EstablishResponse = self.call("vpn_establish", payload)?;
        Ok((resp.fd, resp.iface))
    }

    /// 断开 TUN、停掉前台服务。
    pub fn stop_blocking(&self) -> Result<(), String> {
        let payload = serde_json::to_value(NoArgs {}).map_err(|e| e.to_string())?;
        let _: () = self.call("vpn_stop", payload)?;
        Ok(())
    }

    /// 让 socket 绕开自己的 TUN（meshlink 自己的 UDP socket 必须调）。
    pub fn protect_blocking(&self, fd: i32) -> Result<bool, String> {
        let payload = serde_json::to_value(ProtectArgs { fd }).map_err(|e| e.to_string())?;
        let resp: ProtectResponse = self.call("protect", payload)?;
        Ok(resp.ok)
    }

    /// 本机的**真实设备名**（用户认得出来的那个）。
    ///
    /// 安卓上 `hostname()` 是空的 → 没有这个的话设备名会退化成节点 ID
    /// （设备列表里显示「node.a3f94208…」这种没人认得的串）。
    pub fn device_name_blocking(&self) -> Result<String, String> {
        let payload = serde_json::to_value(NoArgs {}).map_err(|e| e.to_string())?;
        let resp: DeviceNameResponse = self.call("device_name", payload)?;
        Ok(resp.name)
    }

    /// 本机的**局域网 IPv4 地址**（安卓 11+ 的 SELinux 会拦掉 `if_addrs`）。
    ///
    /// 见 [`local_addresses_blocking`] 的说明。
    pub fn local_addresses_blocking(&self) -> Result<Vec<String>, String> {
        let payload = serde_json::to_value(NoArgs {}).map_err(|e| e.to_string())?;
        let resp: LocalAddressesResponse = self.call("local_addresses", payload)?;
        Ok(resp.addresses)
    }
}

// ---------------------------------------------------------------- 异步封装

/// 在后台线程上调 Kotlin，避免占着异步运行时的工作线程。
async fn blocking<T, F>(f: F) -> Result<T, String>
where
    F: FnOnce() -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}

/// 弹系统 VPN 授权框。已经授权过时不会弹，直接返回 true。
pub async fn prepare_vpn<R: Runtime>(vpn: &Vpn<R>) -> Result<bool, String> {
    let vpn = Vpn::clone(vpn);
    blocking(move || vpn.prepare_blocking()).await
}

/// 建立 TUN，返回 `(fd, 网卡名)`（Rust 侧交给 tun-rs）。
///
/// `revoke` 是「系统撤销了 VPN」的回调通道（Tauri `Channel` 序列化后的字符串）。
pub async fn establish_vpn<R: Runtime>(
    vpn: &Vpn<R>,
    addr: String,
    prefix: u8,
    mtu: u32,
    revoke: Option<String>,
) -> Result<(i32, Option<String>), String> {
    let vpn = Vpn::clone(vpn);
    blocking(move || vpn.establish_blocking(&addr, prefix, mtu, revoke)).await
}

/// 断开 TUN、停掉前台服务。
pub async fn stop_vpn<R: Runtime>(vpn: &Vpn<R>) -> Result<(), String> {
    let vpn = Vpn::clone(vpn);
    blocking(move || vpn.stop_blocking()).await
}

/// 让 socket 绕开自己的 TUN（meshlink 自己的 UDP socket 必须调）。
pub async fn protect_vpn<R: Runtime>(vpn: &Vpn<R>, fd: i32) -> Result<bool, String> {
    let vpn = Vpn::clone(vpn);
    blocking(move || vpn.protect_blocking(fd)).await
}

/// 本机的真实设备名（空串 = 取不到，调用方自己退回节点 ID）。
pub async fn device_name<R: Runtime>(vpn: &Vpn<R>) -> Result<String, String> {
    let vpn = Vpn::clone(vpn);
    blocking(move || vpn.device_name_blocking()).await
}

/// 本机的**局域网 IPv4 地址**（空数组 = 取不到）。
///
/// ## 为什么需要它（2026-11-26 修的真 bug）
///
/// 安卓 11+（Target SDK 35）的 SELinux **拦掉了 `if_addrs` 的 Netlink 调用**：
/// Rust 侧 `if_addrs::get_if_addrs()` 只能拿到 `127.0.0.1`。
/// ⇒ 全部局域网 IPv4 地址丢失 ⇒ **同一个 Wi-Fi 下的两台设备也没法直连**
/// （只能绕公网打洞；两边都在对称 NAT 后面时就是「永远连不上」）。
///
/// Kotlin 侧用 `NetworkInterface` 枚举（`getifaddrs()` 系统调用，普通应用能调），
/// 把真实的局域网地址拿回来，追加到候选里。
pub async fn local_addresses<R: Runtime>(vpn: &Vpn<R>) -> Result<Vec<String>, String> {
    let vpn = Vpn::clone(vpn);
    blocking(move || vpn.local_addresses_blocking()).await
}

// ---------------------------------------------------------------- 初始化

/// 初始化插件。
///
/// **不注册任何 `#[tauri::command]`**：本插件的能力（授权、建网卡、`protect`）
/// 绝不能开给 WebView —— Rust 侧走 `app.state::<Vpn<R>>()` 直接调插件句柄。
/// 桌面上没有 Kotlin 实现，调用会返回「只在移动端可用」。
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("vpn")
        .setup(|app, api| {
            #[cfg(mobile)]
            {
                let handle = api.register_android_plugin(PLUGIN_IDENTIFIER, "VpnPlugin")?;
                app.manage(Vpn { handle });
            }
            #[cfg(not(mobile))]
            {
                let _ = (app, api);
            }
            Ok(())
        })
        .build()
}
