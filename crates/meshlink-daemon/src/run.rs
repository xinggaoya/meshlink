//! 守护进程的启动流程（库部分）。
//!
//! **为什么要单独成模块**：`meshlinkd` 有两种跑法 ——
//!
//! * 直接跑（`meshlinkd run`）：开发、调试、手工使用；
//! * **作为 Windows 服务跑**（`meshlinkd service run`）：开机自启、由 SCM 托管。
//!
//! 两条路要跑的是**同一套**逻辑（数据目录、令牌、防火墙、组网、本地 API），
//! 所以这段逻辑放在库里，二进制和服务入口都调它。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

use meshlink_core::api;
use meshlink_core::api::FirewallInfo;
use meshlink_core::firewall::FirewallMode;
use meshlink_core::stun::MappingBehavior;

use crate::app::App;
use crate::error::{Error, Result};
use crate::{access, account, elevate, logging, online, token};
// 令牌镜像只在 unix 上跑（Windows 靠 ACL）；导入也跟着门禁，否则 Windows 上未使用。
#[cfg(unix)]
use crate::mirror;

/// `run` 子命令的启动参数（打包传，别把函数写成九个参数）。
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// 数据目录（默认按平台规则取：提权是 %ProgramData%\meshlink，
    /// 未提权是 %APPDATA%\meshlink）。
    pub data_dir: Option<PathBuf>,
    /// 不建虚拟网卡（只跑链路层与本地 API，不建网卡也不起 IP 泵）。
    pub no_tun: bool,
    /// **会合服务器**地址（`host:port`）。
    ///
    /// 不给就按账号服务器地址推导（同一个主机 + 固定端口 7000）——
    /// 自建服务器把会合端口改成别的时，用这个参数覆盖。
    pub server: Option<SocketAddr>,
    /// 中继地址（`host:port`）。**只用它的 IP**：端口是会合服务器
    /// 按「每对节点一个」下发的。
    pub relay: Option<SocketAddr>,
    /// 本地 API 的端口。
    pub api_port: u16,
    /// 防火墙策略（`auto` / `on` / `off`）。
    pub firewall: String,
    /// NAT 行为覆盖（`full-cone` / `restricted` / `port-restricted` / `symmetric`）。
    pub nat_behavior: Option<String>,
    /// 允许把端口转发的监听开在**非回环**地址上。
    ///
    /// **默认否**：监听在 `0.0.0.0` 上 = 局域网里任何人都能用这台机器当跳板。
    /// 这是**运维级别的决定**（启动参数），故意**不在本地 API 里** ——
    /// 否则拿到本地 API 令牌的程序也能自己开。
    pub forward_lan_listen: bool,
    /// 顺带起 Web 控制台（浏览器打开就能用）。
    pub web: bool,
    /// Web 控制台的监听地址（**默认只监听回环**）。
    pub web_addr: SocketAddr,
    /// Web 资源目录（不给就按约定位置找）。
    pub web_root: Option<PathBuf>,
}

impl Default for RunOptions {
    /// 默认值：常规守护进程（不起 Web 控制台）。
    fn default() -> Self {
        Self {
            data_dir: None,
            no_tun: false,
            server: None,
            relay: None,
            api_port: api::DEFAULT_PORT,
            firewall: "auto".to_string(),
            nat_behavior: None,
            forward_lan_listen: false,
            web: false,
            web_addr: SocketAddr::from(([127, 0, 0, 1], api::WEB_DEFAULT_PORT)),
            web_root: None,
        }
    }
}

/// 跑守护进程（`run` 子命令 / Windows 服务入口共用）。
pub async fn run_daemon(opts: RunOptions) -> Result<()> {
    let RunOptions {
        data_dir,
        no_tun,
        server,
        relay,
        api_port,
        firewall,
        nat_behavior,
        forward_lan_listen,
        web,
        web_addr,
        web_root,
    } = opts;

    // 数据目录：提权与否决定默认放哪儿（显式指定了就是它）。
    let elevated = elevate::is_elevated();
    let dir = api::paths::data_dir(elevated, data_dir.as_deref());

    // 日志：stdout + <data_dir>/meshlinkd.log（按大小轮转，保留 3 份）。
    logging::init(&dir)?;

    // 令牌：主目录一份 + 当前用户的非提权目录一份（客户端读后者）。
    let user_dir = api::paths::data_dir(false, None);
    let installed = token::install(&dir, &user_dir, data_dir.is_none())?;

    // 数据目录的组权限（普通用户要读令牌才能连上本地 API）。
    //
    // **必须在 token::install 之后** —— 令牌文件是那一步才建的。
    // **每次启动都要摆**：systemd 的 `StateDirectory=` 会在每次启动时
    // 把状态目录 chown 回 root:root（把组权限抹掉）——
    // 详见 `access` 模块的说明。
    if let Err(err) = access::ensure_group_readable(&dir) {
        tracing::warn!(
            "摆数据目录 {} 的组权限失败（普通用户可能连不上守护进程）：{err}",
            dir.display()
        );
    }

    // 令牌镜像：写进**交互式用户**的家目录（客户端在自己家目录里找令牌）。
    //
    // 守护进程跑在 systemd / launchd 里（root），`$HOME` 是 root 的家目录 ——
    // 不镜像的话，桌面端永远找不到令牌（详见 `mirror` 模块的说明）。
    //
    // **用户是登录之后才有的**：所以后台定期刷新
    // （会话列表变了就刷，另外每十分钟兜底刷一次）。
    //
    // **只有 unix 有这套机制**（Windows 那边靠 ACL，见 `token.rs`）。
    #[cfg(unix)]
    {
        tokio::spawn(async move {
            let mut last: Vec<u32> = Vec::new();
            let mut ticks: u32 = 0;
            loop {
                let now = mirror::interactive_user_uids();
                // 会话列表变了 = 有人登录/退出了 → 刷一次。
                // 每十分钟也刷一次（兜底：上一次写失败、令牌被换掉等）。
                if now != last || ticks % 10 == 0 {
                    mirror::refresh_user_mirrors();
                    last = now;
                }
                ticks = ticks.wrapping_add(1);
                tokio::time::sleep(Duration::from_secs(mirror::REFRESH_INTERVAL_SECS)).await;
            }
        });
    }

    // 上次残留的主机路由（上次进程被强杀 / Windows 服务被停掉时没清干净）：
    // 启动时先回收掉。
    online::cleanup_stale_routes(&dir);

    let app = App::new(dir.clone(), no_tun)?;
    // 中继地址（只用 IP）。
    app.set_relay(relay);
    // 会合地址的覆盖（不给就按账号服务器推导）。
    app.set_rendezvous_override(server);
    // 转发监听能不能开在非回环地址上：
    // **特权守护进程默认不许**（要开得显式给启动参数），
    // 普通用户自己跑的守护进程没有特权，开了也只是它自己的权限 ——
    // 那种情况放行，但会打一条醒目的日志。
    app.set_forward_lan_listen(!elevated || forward_lan_listen);
    if forward_lan_listen {
        tracing::warn!("已允许把转发监听开在非回环地址上（--forward-lan-listen）");
    }

    // NAT 行为覆盖（`--nat-behavior` 优先，其次环境变量 `MESHLINK_NAT_BEHAVIOR`）。
    let nat = resolve_nat_behavior(nat_behavior.as_deref())?;
    if let Some(behavior) = nat {
        tracing::info!("强制 NAT 行为：{}", behavior.label());
    }
    app.set_nat_behavior(nat);

    // 防火墙：放行**入站 UDP**。
    //
    // 打洞全靠入站 UDP 包（对端的探测包是凭空打进来的，
    // 不属于任何出站流量的回包）—— 不放行的话，对端一个探测包都收不到，
    // 打洞永远不成功，链路永远停在中继。
    //
    // **放后台做**：查系统的真实规则要拉起 PowerShell，不能把守护进程启动堵住。
    // 结果会写进日志，并反映到 `Status`（见 [`App::set_firewall_status`]）。
    let firewall_mode = parse_firewall_mode(&firewall)?;
    if !elevated {
        tracing::warn!(
            "这个进程没提权：配置入站放行可能要弹一次 UAC（守护进程正常是提权身份跑的）"
        );
    }
    {
        let app = app.clone();
        tokio::spawn(async move {
            setup_firewall(app, firewall_mode, elevated).await;
        });
    }

    // 组网：后台起。
    //
    // 它要等第一条链路（没链路就没有可用的路径），
    // 所以不能把本地 API 堵住。
    let online = app.clone();
    tokio::spawn(async move {
        match online.ensure_online().await {
            Ok(()) => tracing::info!("组网已就绪"),
            Err(Error::NotJoined) => {
                tracing::info!("还没登录账号（用 meshlink login 登录，或 meshlinkd login）")
            }
            Err(err) => {
                // 明确报错并退出：守护进程的价值是「插上电，虚拟 IP 就能用」，
                // 起不来就别占着端口装样子。
                tracing::error!("组网失败：{err}");
                eprintln!("错误：组网失败：{err}");
                std::process::exit(1);
            }
        }
    });

    // 账号：定期用令牌刷新设备列表（**自动登录**的一部分）。
    //
    // 账号服务器连不上**不是致命的**：设备列表退回链路层的成员表，
    // 守护进程照常跑（界面显示「未连接」）。
    {
        let app = app.clone();
        tokio::spawn(async move {
            app.refresh_account_loop().await;
        });
    }

    // 本地 API。
    let addr = SocketAddr::from(([127, 0, 0, 1], api_port));
    let token_path = api::paths::api_token_path(&dir);
    println!("meshlinkd {}", env!("CARGO_PKG_VERSION"));
    println!("  数据目录  {}", dir.display());
    // **打印链路层真正在用的那个 ID**（登录之后 = 账号里的设备 ID）。
    // 打印本机 `node-id` 文件里的那个会误导人：
    // 那个是「还没登录时的本机 ID」，把别的设备要填的 ID 填成它就是连不上。
    println!("  节点 ID   {}", app.effective_node_id());
    println!("  本地 API  {addr}");
    println!("  令牌文件  {}", token_path.display());
    if let Some(mirror) = &installed.mirror_dir {
        let note = if installed.mirror_skipped {
            "（那儿已经有另一份令牌，没覆盖）"
        } else {
            "（令牌已同步）"
        };
        println!(
            "  用户目录  {}{note}",
            api::paths::api_token_path(mirror).display()
        );
    }
    println!();
    tracing::info!("本地 API 监听在 {addr}");

    // Web 控制台（可选）：浏览器打开就能用。
    //
    // **与本地 API 同一个进程**：界面层要的就是守护进程里的那份状态，
    // 分成两个进程就得再写一遍代理。
    if web {
        let web_app = app.clone();
        let web_token = installed.token.clone();
        let web_opts = crate::web::WebOptions {
            addr: web_addr,
            root: web_root.clone(),
        };
        tokio::spawn(async move {
            if let Err(err) = crate::web::serve(web_app, web_token, web_opts).await {
                tracing::error!("Web 控制台起不来：{err}");
            }
        });
        println!("  Web 控制台  http://{web_addr}（带令牌的地址用 `meshlink web url` 取）");
        if !crate::web::is_loopback(web_addr) {
            // 规格明写：改到非回环要**明写**「这等于把控制权开到网络上」。
            tracing::warn!(
                "Web 控制台监听的不是回环地址 —— 这等于把本机的控制权开到网络上，                 只在可信网络里这么做"
            );
            eprintln!(
                "警告：Web 控制台监听在 {web_addr}（不是回环）——                  这等于把本机的控制权开到网络上，只在可信网络里这么做"
            );
        }
    }

    let handler: Arc<dyn api::ApiHandler> = app.clone();
    tokio::select! {
        result = api::serve(addr, &installed.token, handler) => {
            result?;
        }
        _ = wait_for_shutdown_signal() => {
            tracing::info!("收到退出信号，正在收摊");
        }
        _ = crate::shutdown::wait_for_shutdown() => {
            // Windows 服务被 SCM 停掉时走这条（服务控制回调 → 请求退出）。
            tracing::info!("收到退出请求，正在收摊");
        }
    }

    // 收摊：停链路层（向会合服务器发 `/U3` 注销）、删主机路由、删网段路由、
    // 停泵、关网卡。
    app.shutdown().await;
    // 告诉看门狗「收完了，可以退出」。
    crate::shutdown::mark_shutdown_completed();
    Ok(())
}

/// 账号相关的默认服务器地址（服务模式与普通模式共用）。
pub fn default_account_server() -> String {
    account::DEFAULT_ACCOUNT_API.to_string()
}

/// 等一个退出信号。
///
/// * SIGINT（Ctrl+C）与 **SIGTERM**（`systemctl stop meshlinkd`）都走同一套清理：
///   删主机路由、删网段路由、停泵、关网卡。
/// * Windows 上没有 SIGTERM：Ctrl+C 是 `CTRL_C_EVENT`；
///   服务被 SCM 停掉走的是 `TerminateProcess`（拦不住），
///   这种情况下靠「启动时回收残留路由」补上。
async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};

        let mut terminate = match signal(SignalKind::terminate()) {
            Ok(stream) => stream,
            Err(err) => {
                tracing::warn!("装不上 SIGTERM 处理器：{err}");
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// 解析 `--firewall`（取值与 core 的 `CommonArgs::firewall_mode()` 一致）。
fn parse_firewall_mode(raw: &str) -> Result<FirewallMode> {
    FirewallMode::parse(raw.trim().to_ascii_lowercase().as_str()).ok_or_else(|| {
        Error::Other(format!(
            "--firewall 只能是 auto / on / off，收到 {:?}",
            raw.trim()
        ))
    })
}

/// 解析 NAT 行为：命令行优先，其次环境变量 `MESHLINK_NAT_BEHAVIOR`。
///
/// 都没给 → `None`（按实测自动判断，这是默认行为）。
fn resolve_nat_behavior(flag: Option<&str>) -> Result<Option<MappingBehavior>> {
    let raw = match flag {
        Some(raw) => Some(raw.to_string()),
        None => std::env::var("MESHLINK_NAT_BEHAVIOR").ok(),
    };
    let Some(raw) = raw else {
        return Ok(None);
    };
    let behavior = crate::app::parse_nat_behavior(&raw)?;
    if behavior.is_some() {
        tracing::info!(
            "NAT 行为来自{}：{}",
            if flag.is_some() {
                "命令行"
            } else {
                "环境变量 MESHLINK_NAT_BEHAVIOR"
            },
            raw.trim()
        );
    }
    Ok(behavior)
}

/// 放行入站 UDP，并把结果整理成能报给用户看的状态。
///
/// **三个平台都做**：Windows 用 Defender（按程序），Linux 用
/// ufw / firewalld / iptables，macOS 用 ALF（`socketfilterfw`）——
/// 平台差异全在 core 的 `firewall` 模块里，这里只管调用与汇报。
///
/// **失败不静默**：入站被拦的症状很隐蔽（“双方都发了几千个探测包，
/// 收到对端探测 0 次”），失败要说清楚，并反映到 `Status` 里。
///
/// `elevated` = 当前是不是提权跑的：
///
/// * **提权**（Windows 服务 / root 守护进程）→ 直接加规则，
///   **不弹 UAC**（服务跑在会话 0，根本没有桌面可以弹）；
/// * **未提权** → 先试直接加，不行再弹一次 UAC（**等结果**）。
///
/// 在后台跑：查系统的真实规则要拉起外部命令，不能把守护进程启动堵住。
async fn setup_firewall(app: Arc<App>, mode: FirewallMode, elevated: bool) {
    let error = meshlink_core::firewall::ensure_inbound_udp(mode, elevated).err();
    // 再查一次系统的**真实**规则（回答「到底放行了没有」）。
    // core 的闭环已经是「查 → 加 → 再查」，这里是对外的最终答案。
    let allowed = meshlink_core::firewall::inbound_allowed();
    let supported = meshlink_core::firewall::supported();
    let configured = supported && mode != FirewallMode::Off && error.is_none();
    match &error {
        Some(err) => tracing::error!("防火墙入站放行失败：{err}"),
        None if configured => {
            tracing::info!("防火墙：已按策略 {} 放行入站 UDP", mode.as_str())
        }
        None => tracing::info!("防火墙：策略 {}（不碰防火墙）", mode.as_str()),
    }
    // 自动放行做得到的平台，也可能还有「自动做不了的那部分」
    // （macOS：发往本机协议栈的虚拟网段流量）。
    let note = if supported {
        meshlink_core::firewall::platform_note()
    } else {
        Some(meshlink_core::firewall::manual_hint())
    };
    app.set_firewall_status(FirewallInfo {
        mode: mode.as_str().to_string(),
        configured,
        allowed,
        error,
        note,
    });
    match allowed {
        Some(true) => tracing::info!("防火墙：入站 UDP 确实已放行"),
        Some(false) => tracing::error!(
            "防火墙：入站 UDP **没有**放行 —— 对端发来的探测包会被拦掉，打洞不会成功。"
        ),
        None => tracing::warn!("防火墙：查不到入站放行状态"),
    }
}
