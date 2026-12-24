//! `meshlinkd`：meshlink 守护进程。
//!
//! 架构上守护进程是**特权**的那一半：它持有虚拟网卡与链路，
//! 对外只暴露一个**本机** NDJSON API（默认 `127.0.0.1:47832`，首行令牌握手）。
//! 桌面界面与 `meshlink` CLI 都是它的客户端。
//!
//! ```text
//! meshlinkd run --data-dir <目录> --no-tun
//! meshlinkd login --username alice --password …
//! meshlinkd register --username alice --password …
//! ```
//!
//! 启动顺序：
//!
//! 1. 起日志（stdout + `<data_dir>/meshlinkd.log`）；
//! 2. 装 API 令牌（提权目录 + 当前用户的非提权目录）；
//! 3. **读账号凭据**（`account.json`）：有 → **自动登录 + 自动入网**（不用用户再操作）；
//! 4. **后台**把守护进程拉上线（链路层 → 虚拟网卡 → IP 泵 → 主机路由）；
//! 5. 起本地 API（127.0.0.1:47832）。
//!
//! 第 4 步放后台是因为它要**等第一条链路**（没链路就没有可用的路径），
//! 不能把 API 堵住。
//!
//! **账号服务器连不上不影响启动**：凭据在本地，入网靠的是会合服务器；
//! 账号服务器只管「你是谁」。连不上时界面显示「未连接」，守护进程照常跑。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use meshlink_core::api;
use meshlink_daemon::account;
use meshlink_daemon::elevate;
use meshlink_daemon::error::{Error, Result};
use serde_json::Value;

/// 密码环境变量名（命令行里传密码会留在 shell 历史里）。
const PASSWORD_ENV: &str = "MESHLINK_PASSWORD";

/// meshlink 守护进程。
#[derive(Parser, Debug)]
#[command(
    name = "meshlinkd",
    version,
    about = "meshlink 守护进程：持有虚拟网卡与链路，对外暴露本机 NDJSON API"
)]
struct Cli {
    /// 要执行的子命令。
    #[command(subcommand)]
    command: Command,
}

/// 子命令。
#[derive(Subcommand, Debug)]
enum Command {
    /// 启动守护进程。
    Run {
        /// 数据目录（默认按平台规则取：提权是 %ProgramData%\meshlink，
        /// 未提权是 %APPDATA%\meshlink）。
        #[arg(long, value_name = "路径")]
        data_dir: Option<PathBuf>,

        /// 不建虚拟网卡（只跑链路层与本地 API，不建网卡也不起 IP 泵）。
        #[arg(long)]
        no_tun: bool,

        /// **会合服务器**地址（`host:port`）。
        ///
        /// 不给就按账号服务器地址推导（同一个主机 + 固定端口 7000）。
        /// 自建服务器把会合端口改成别的时，用这个参数覆盖。
        #[arg(long, value_name = "地址")]
        server: Option<SocketAddr>,

        /// 中继地址（`host:port`）。**只用它的 IP**：端口是会合服务器
        /// 按「每对节点一个」下发的。不给就用会合服务器的 IP
        /// （中继与会合在同一台机器上的常规部署）。
        #[arg(long, value_name = "地址")]
        relay: Option<SocketAddr>,

        /// 本地 API 的端口。
        #[arg(long, value_name = "端口", default_value_t = api::DEFAULT_PORT)]
        api_port: u16,

        /// Windows 防火墙处理：`auto`（需要时自动放行，默认）/ `on`（总是检查）/ `off`。
        ///
        /// 打洞全靠**入站** UDP 包（对端的探测包是凭空打进来的），
        /// 而 Windows Defender 防火墙默认拦入站 —— 不放行的话就是
        /// 「能收到服务器的会合报文，却收不到对端的探测包」，打洞永远不成功。
        ///
        /// 守护进程本来就跑在提权身份下，所以一般不会弹 UAC。
        #[arg(long, value_name = "策略", default_value = "auto")]
        firewall: String,

        /// 强制本机的 NAT 行为：`auto`（按实测，默认）/ `stable`（锥形）/
        /// `dependent`（对称，走 128 通道池式打洞）/ `unknown`。
        ///
        /// 只用来调试：两端必须看到同一个结论，否则算出来的打洞方案对不上。
        /// 也可以用环境变量 `MESHLINK_NAT_BEHAVIOR` 传（命令行优先）。
        #[arg(long, value_name = "行为")]
        nat_behavior: Option<String>,

        /// 允许把端口转发的监听开在**非回环**地址上。
        ///
        /// **默认不许**：监听在 `0.0.0.0` 上 = 局域网里任何人都能用这台机器
        /// 当跳板（把流量送进组网里的另一台设备）。
        #[arg(long)]
        forward_lan_listen: bool,

        /// 顺带起 Web 控制台（浏览器打开就能用）。
        #[arg(long)]
        web: bool,

        /// Web 控制台的监听地址。
        ///
        /// **默认只监听回环** —— 改成 `0.0.0.0` 等于把本机的控制权开到网络上。
        #[arg(long, value_name = "地址", default_value = "127.0.0.1:47831")]
        web_addr: SocketAddr,

        /// Web 资源目录（默认按约定位置找：exe 目录下的 `web/` 等）。
        #[arg(long, value_name = "目录")]
        web_root: Option<PathBuf>,
    },

    /// 登录账号（写凭据 + 让正在跑的守护进程入网）。
    ///
    /// **为什么要有这个口子**：守护进程跑在 root / SYSTEM 身份下，
    /// 普通用户的 CLI 读不到它的数据目录（令牌能镜像过去，但凭据目录不对），
    /// 所以「登录」必须有一个能在守护进程身份下执行的口子。
    Login {
        /// 数据目录（默认按平台规则取，与 `run` 一致）。
        #[arg(long, value_name = "路径")]
        data_dir: Option<PathBuf>,

        /// 用户名。
        #[arg(long, value_name = "用户名")]
        username: String,

        /// 密码。
        ///
        /// **不给就从环境变量 `MESHLINK_PASSWORD` 读**（命令行里写密码
        /// 会留在 shell 历史里）。
        #[arg(long, value_name = "密码")]
        password: Option<String>,

        /// 本机设备名（账号里的设备列表里显示的名字）。
        #[arg(long, value_name = "设备名")]
        device_name: Option<String>,

        /// 账号服务器地址（`https://host:port`）。
        ///
        /// 不填就用默认地址（本机开发服务器 `https://127.0.0.1:8443`）；
        /// 使用自建服务器时填自己的地址。
        #[arg(long, value_name = "地址")]
        server: Option<String>,

        /// 进哪个**共享网络**（`net.` 开头）。
        ///
        /// 不填 = 账号自己的房间（共享网络是登录后显式切换的）。
        #[arg(long, value_name = "网络 ID")]
        network: Option<String>,

        /// 守护进程本地 API 的端口（用来通知它入网）。
        #[arg(long, value_name = "端口", default_value_t = api::DEFAULT_PORT)]
        api_port: u16,
    },

    /// 注册账号（建账号 + 写凭据 + 让正在跑的守护进程入网）。
    Register {
        /// 数据目录（默认按平台规则取，与 `run` 一致）。
        #[arg(long, value_name = "路径")]
        data_dir: Option<PathBuf>,

        /// 用户名。
        #[arg(long, value_name = "用户名")]
        username: String,

        /// 密码（不给就从环境变量 `MESHLINK_PASSWORD` 读）。
        #[arg(long, value_name = "密码")]
        password: Option<String>,

        /// 本机设备名（账号里的设备列表里显示的名字）。
        #[arg(long, value_name = "设备名")]
        device_name: Option<String>,

        /// 账号服务器地址（`https://host:port`）。
        #[arg(long, value_name = "地址")]
        server: Option<String>,

        /// 进哪个**共享网络**（`net.` 开头）。
        #[arg(long, value_name = "网络 ID")]
        network: Option<String>,

        /// 守护进程本地 API 的端口（用来通知它入网）。
        #[arg(long, value_name = "端口", default_value_t = api::DEFAULT_PORT)]
        api_port: u16,
    },

    /// **安全桌面 helper**（内部用）。
    ///
    /// 守护进程用 SYSTEM 身份起这个子命令，helper 落在用户会话的
    /// `Winlogon` 安全桌面（锁屏画面 / 登录界面 / UAC 同意框）。
    ///
    /// **不给人手动跑** —— 缺参数或被手工调用会连不上管道直接退出。
    #[cfg(windows)]
    SecureDesktopHelper {
        /// 命名管道名。
        #[arg(long, value_name = "管道名")]
        pipe: String,
        /// 挑战码（helper 要回显它，管道端据此验身份）。
        #[arg(long, value_name = "十六进制")]
        challenge: String,
        /// 会话 ID（helper 要落在那个会话里）。
        #[arg(long, value_name = "ID")]
        session: u32,
    },

    /// 服务：把守护进程托管给系统（Windows SCM / Linux systemd / macOS LaunchDaemon）。
    Service {
        /// 要做的事。
        #[command(subcommand)]
        action: ServiceAction,
    },

    /// 写令牌镜像：把令牌写进本机**交互式用户**的数据目录
    /// （桌面端 / CLI 在自己家目录里找令牌）。
    ///
    /// **要 root**：写进别人的家目录需要 `CAP_DAC_OVERRIDE`。
    /// systemd 里跑着的守护进程没有这个能力 →
    /// 它会用 `systemd-run` 起一个全权的临时单元跑这个子命令。
    Mirror {
        /// 数据目录（默认按平台规则取，与 `run` 一致）。
        #[arg(long, value_name = "路径")]
        data_dir: Option<PathBuf>,
    },

    /// 注销账号（令牌作废 + 清凭据 + 停链路层）。
    Logout {
        /// 数据目录（默认按平台规则取，与 `run` 一致）。
        #[arg(long, value_name = "路径")]
        data_dir: Option<PathBuf>,

        /// 守护进程本地 API 的端口（用来通知它停下来）。
        #[arg(long, value_name = "端口", default_value_t = api::DEFAULT_PORT)]
        api_port: u16,
    },
}

/// `meshlinkd service <动作>` 的动作。
#[derive(clap::Subcommand, Debug, Clone, Copy)]
enum ServiceAction {
    /// 装服务（管理员）+ 立刻启动；已存在则停 → 删 → 按当前路径重建。
    Install {
        /// 允许把端口转发的监听开在非回环地址上（写进服务的启动参数）。
        ///
        /// **默认否**：这是**运维级别的决定** —— 服务以 SYSTEM 身份跑，
        /// 监听在 `0.0.0.0` 上等于让局域网里的人用这台机器当跳板。
        #[arg(long)]
        forward_lan_listen: bool,

        /// 不复制二进制：服务直接指向当前这个可执行文件。
        ///
        /// **默认会复制**到平台约定的安装目录
        /// （Linux `/usr/bin/meshlinkd`、macOS `/usr/local/bin/meshlinkd`）。
        /// Windows 上忽略这个开关（那边的二进制由安装包放置）。
        #[arg(long)]
        no_copy: bool,
    },
    /// 停服务 + 删服务。
    Uninstall,
    /// 启动服务。
    Start,
    /// 停止服务。
    Stop,
    /// 重启服务。
    Restart,
    /// 看服务状态。
    Status,
    /// 服务入口（由 SCM 拉起，不要手工跑）。
    Run {
        /// 允许把端口转发的监听开在非回环地址上。
        ///
        /// **由 `service install --forward-lan-listen` 写进服务的启动参数**，
        /// 不要手工加。
        #[arg(long)]
        forward_lan_listen: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    // **安全桌面 helper 要在起 tokio runtime 之前分派** ——
    // 它是纯同步的（一个阻塞线程 + Win32 管道），挂在 runtime 里会占住 worker。
    #[cfg(windows)]
    if let Command::SecureDesktopHelper {
        pipe,
        challenge,
        session,
    } = &cli.command
    {
        init_helper_logging();
        tracing::info!("安全桌面 helper 启动（会话 {session}，管道 {pipe}）");
        return match meshlink_daemon::desktop::secure::run_helper(pipe, challenge, *session) {
            Ok(()) => {
                tracing::info!("安全桌面 helper 正常退出（会话 {session}）");
                ExitCode::SUCCESS
            }
            Err(err) => {
                tracing::error!("安全桌面 helper 异常退出（会话 {session}）：{err}");
                eprintln!("错误：安全桌面 helper 失败：{err}");
                ExitCode::FAILURE
            }
        };
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("错误：起运行时失败：{err}");
            return ExitCode::FAILURE;
        }
    };

    match runtime.block_on(run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("错误：{err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn init_helper_logging() {
    let dir = api::paths::data_dir(true, None);
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("meshlink-helper.log");
    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .try_init();
    }
}

/// 跑守护进程。
async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Run {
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
        } => {
            meshlink_daemon::run::run_daemon(meshlink_daemon::run::RunOptions {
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
            })
            .await
        }
        Command::Login {
            data_dir,
            username,
            password,
            device_name,
            server,
            network,
            api_port,
        } => {
            login_account(
                data_dir,
                account::LoginMode::Login,
                username,
                password,
                device_name,
                server,
                network,
                api_port,
            )
            .await
        }
        Command::Register {
            data_dir,
            username,
            password,
            device_name,
            server,
            network,
            api_port,
        } => {
            login_account(
                data_dir,
                account::LoginMode::Register,
                username,
                password,
                device_name,
                server,
                network,
                api_port,
            )
            .await
        }
        Command::Service { action } => run_service_command(action),
        Command::Mirror { data_dir } => run_mirror_command(data_dir),
        Command::Logout { data_dir, api_port } => logout_account(data_dir, api_port).await,
        // **helper 已在 `main()` 里分派过了**（不能起 tokio runtime）。
        #[cfg(windows)]
        Command::SecureDesktopHelper { .. } => {
            unreachable!("安全桌面 helper 在 main() 里就分派了")
        }
    }
}

/// `meshlinkd mirror`：把令牌写进本机交互式用户的数据目录。
///
/// **要 root**（写进别人的家目录）。
/// systemd 里跑着的守护进程自己没这个权限 → 它用 `systemd-run`
/// 起一个全权的临时单元跑这个子命令（见 `mirror` 模块）。
fn run_mirror_command(data_dir: Option<PathBuf>) -> Result<()> {
    use meshlink_daemon::mirror;

    let dir = api::paths::data_dir(elevate::is_elevated(), data_dir.as_deref());
    let token = api::config::api_token(&dir)?;
    let written = mirror::ensure_user_mirrors(&token);
    let targets = mirror::mirror_targets();
    if targets.is_empty() {
        println!("本机没有交互式用户（登录了桌面会话的）：不用写镜像。");
    } else {
        println!(
            "令牌镜像已写给 {} 个交互式用户（这次写了 {} 份）。",
            targets.len(),
            written
        );
        for target in targets {
            println!("  {} → {}", target.uid, target.data_dir.display());
        }
    }
    Ok(())
}

/// `meshlinkd service <动作>`。
fn run_service_command(action: ServiceAction) -> Result<()> {
    use meshlink_daemon::service;
    match action {
        ServiceAction::Install {
            forward_lan_listen,
            no_copy,
        } => {
            service::install(None, forward_lan_listen, !no_copy)?;
            println!("服务 {} 已安装并启动。", service::SERVICE_NAME);
            if forward_lan_listen {
                println!("  （已允许把转发监听开在非回环地址上）");
            }
        }
        ServiceAction::Uninstall => {
            service::uninstall()?;
            println!("服务 {} 已卸载。", service::SERVICE_NAME);
        }
        ServiceAction::Start => {
            service::start()?;
            println!("服务 {} 已启动。", service::SERVICE_NAME);
        }
        ServiceAction::Stop => {
            service::stop()?;
            println!("服务 {} 已停止。", service::SERVICE_NAME);
        }
        ServiceAction::Restart => {
            service::restart()?;
            println!("服务 {} 已重启。", service::SERVICE_NAME);
        }
        ServiceAction::Status => {
            let state = service::status()?;
            println!("服务 {}：{}", service::SERVICE_NAME, state.label());
        }
        ServiceAction::Run { forward_lan_listen } => {
            // 服务入口：SCM 拉起时才走这里。
            service::run_as_service(forward_lan_listen)?;
        }
    }
    Ok(())
}

/// 登录 / 注册（`meshlinkd login` / `meshlinkd register` 子命令）。
///
/// **为什么要有这个口子**：守护进程跑在 root / SYSTEM 身份下，
/// 普通用户的 CLI 读不到它的数据目录（令牌能镜像过去，但凭据目录不对），
/// 所以「登录」必须有一个能在守护进程身份下执行的口子。
///
/// 流程：
///
/// 1. 密码：命令行 → 环境变量 `MESHLINK_PASSWORD`（都没有就报错 ——
///    提权的终端里问密码不方便，交互式输入走 `meshlink login`）；
/// 2. 守护进程在跑 → 交给它做（它会存凭据 + 起链路层 + 自动入网）；
/// 3. 守护进程没在跑 → 自己登录，把凭据写进数据目录（下次启动自动入网）。
#[allow(clippy::too_many_arguments)]
async fn login_account(
    data_dir: Option<PathBuf>,
    mode: account::LoginMode,
    username: String,
    password: Option<String>,
    device_name: Option<String>,
    server: Option<String>,
    network: Option<String>,
    api_port: u16,
) -> Result<()> {
    let elevated = elevate::is_elevated();
    let dir = api::paths::data_dir(elevated, data_dir.as_deref());
    std::fs::create_dir_all(&dir)?;

    let password = resolve_password(password)?;
    let server = account::resolve_server(server.as_deref()).map_err(Error::Other)?;
    let request = account::LoginRequest {
        username,
        password,
        device_name: device_name.unwrap_or_default(),
        server: Some(server.clone()),
        mode,
        network_id: network,
    };

    // 守护进程在跑 → 交给它做（它会起链路层、自动入网）。
    let addr = SocketAddr::from(([127, 0, 0, 1], api_port));
    let token = api::config::api_token(&dir)?;
    match api::Client::connect(addr, &token).await {
        Ok(client) => {
            // **按动作造对应的请求变体**：`api::Request::Register` 与
            // `api::Request::Login` 是两个独立的变体（core 里早有了）。
            //
            // 以前这里造的是「login + register 标志」的 JSON —— 但 core 的
            // `Request::Login` **没有** `register` 字段，serde 会把不认识的
            // 字段**默默丢掉** → 守护进程收到的是纯登录 → 「注册」变成了
            // 「登录」（用户的账号根本没建，界面还一脸莫名）。
            let login_request = match mode {
                account::LoginMode::Register => api::Request::Register {
                    network_id: request.network_id.clone(),
                    username: request.username,
                    password: request.password,
                    device_name: request.device_name,
                    server: request.server,
                },
                account::LoginMode::Login => api::Request::Login {
                    network_id: request.network_id.clone(),
                    username: request.username,
                    password: request.password,
                    device_name: request.device_name,
                    server: request.server,
                },
            };
            let result = client.call(login_request).await;
            return match result {
                Ok(value) => {
                    // 守护进程如实回报「这回是登录还是注册」——
                    // core 的 `Request::Login` 还没加 `register` 字段时，
                    // 「注册」会被当成「登录」（这里明确告诉用户，账号没建）。
                    let registered = value.get("registered").and_then(Value::as_bool);
                    if mode == account::LoginMode::Register && registered != Some(true) {
                        return Err(Error::Other(
                            "守护进程还不支持「注册」（core 的 Request::Login 还没有 register 字段）——\
                             你的请求被当成「登录」处理了，账号**没有**被创建"
                                .to_string(),
                        ));
                    }
                    println!(
                        "已{}账号",
                        if mode == account::LoginMode::Register {
                            "注册"
                        } else {
                            "登录"
                        }
                    );
                    if let Some(name) = value
                        .get("account")
                        .and_then(|account| account.get("username"))
                        .and_then(Value::as_str)
                    {
                        println!("  用户名  {name}");
                    }
                    println!("已通知守护进程（{addr}）入网");
                    Ok(())
                }
                Err(err) => Err(Error::Other(format!("登录失败：{err}"))),
            };
        }
        Err(err) => {
            tracing::info!("守护进程没在 {addr} 上跑（{err}）：自己登录，凭据写进数据目录");
        }
    }

    // 守护进程没在跑 → 自己登录，把凭据写进数据目录（下次启动自动入网）。
    let node_id = api::config::node_id(&dir)?;
    let service = account::CoreAccountService::connect(&server, &dir)
        .await
        .map_err(account::account_error)?;
    let stored = account::login_and_store(&service, &dir, &server, &request, &node_id)
        .await
        .map_err(account::account_error)?;

    println!(
        "已{}账号「{}」",
        if mode == account::LoginMode::Register {
            "注册"
        } else {
            "登录"
        },
        stored.username
    );
    println!("  账号 ID  {}", stored.account_id);
    println!("  设备 ID  {}", stored.device.id);
    println!("  设备名   {}", stored.device.name);
    println!("  凭据文件 {}", account::account_file_path(&dir).display());
    println!("  账号服务器 {server}");
    println!("守护进程下次启动时会自动入网");
    Ok(())
}

/// 注销（`meshlinkd logout` 子命令）。
///
/// 守护进程在跑 → 通知它（它会停链路层 + 让账号服务器把令牌作废 + 清凭据）；
/// 没在跑 → 直接清本地的凭据文件。
async fn logout_account(data_dir: Option<PathBuf>, api_port: u16) -> Result<()> {
    let elevated = elevate::is_elevated();
    let dir = api::paths::data_dir(elevated, data_dir.as_deref());

    let addr = SocketAddr::from(([127, 0, 0, 1], api_port));
    let token = api::config::api_token(&dir)?;
    match api::Client::connect(addr, &token).await {
        Ok(client) => {
            client
                .call(api::Request::Logout)
                .await
                .map_err(|err| Error::Other(format!("注销失败：{err}")))?;
            println!("已注销账号");
            return Ok(());
        }
        Err(err) => {
            tracing::info!("守护进程没在 {addr} 上跑（{err}）：直接清本地的凭据");
        }
    }

    // 守护进程没在跑：清本地的凭据（令牌在账号服务器上还有效，下次登录会覆盖它）。
    account::clear(&dir).map_err(account::account_error)?;
    println!(
        "已清掉本地的账号凭据  {}",
        account::account_file_path(&dir).display()
    );
    Ok(())
}

/// 密码：命令行 → 环境变量 `MESHLINK_PASSWORD`。
///
/// **命令行里写密码会留在 shell 历史里** —— 所以支持从环境变量读。
fn resolve_password(flag: Option<String>) -> Result<String> {
    let raw = match flag {
        Some(raw) if !raw.trim().is_empty() => raw,
        _ => std::env::var(PASSWORD_ENV).unwrap_or_default(),
    };
    if raw.is_empty() {
        return Err(Error::Other(format!(
            "没给密码：用 --password，或者设环境变量 {PASSWORD_ENV}"
        )));
    }
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    /// 守护进程的子命令：只有 `run` / `login` / `register` / `logout`
    /// （**没有「加入房间」** —— 房间口令那套已经删了）。
    #[test]
    fn the_subcommands_are_run_login_register_logout() {
        let names: Vec<String> = Cli::command()
            .get_subcommands()
            .map(|sub| sub.get_name().to_string())
            .collect();
        for expected in ["run", "login", "register", "logout"] {
            assert!(
                names.iter().any(|name| name == expected),
                "要有 {expected} 子命令：{names:?}"
            );
        }
        assert!(
            !names.iter().any(|name| name == "join"),
            "「加入房间」那个子命令要删掉：{names:?}"
        );
    }

    /// 守护进程的 `--help` 里不该出现「房间」。
    #[test]
    fn the_help_does_not_mention_rooms() {
        let help = Cli::command().render_long_help().to_string();
        assert!(!help.contains("房间"), "help 里不该有「房间」：{help}");
    }

    /// 密码：命令行 → 环境变量。
    #[test]
    fn the_password_falls_back_to_the_environment() {
        // 命令行给了就用命令行的。
        assert_eq!(
            resolve_password(Some("命令行".to_string())).unwrap(),
            "命令行"
        );
        // 环境变量（用一个不会跟别人撞的名字）。
        std::env::set_var(PASSWORD_ENV, "环境里的");
        assert_eq!(resolve_password(None).unwrap(), "环境里的");
        std::env::set_var(PASSWORD_ENV, "");
        assert!(resolve_password(None).is_err(), "都没有就要报错");
        std::env::remove_var(PASSWORD_ENV);
    }
}
