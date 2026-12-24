//! `meshlink`：meshlinkd 守护进程的命令行客户端。
//!
//! 架构是「特权守护进程 `meshlinkd` + 非特权客户端」：守护进程持有虚拟网卡与链路，
//! 对外只暴露一个本机 NDJSON API（默认 `127.0.0.1:47832`，首行握手带令牌）。
//! 这个 CLI 就是那个 API 的客户端 —— 它**不持有网卡、不打洞、不开监听端口**，
//! 所有动作都转给守护进程执行。
//!
//! ```text
//! meshlink login --username alice
//! meshlink register --username alice
//! meshlink logout
//! meshlink account
//! meshlink devices
//! ```
//!
//! **账号是新的分组单位**：没有「房间口令」了 —— 同一个账号的设备在一个组里。
//!
//! 令牌默认从数据目录下的 `api-token` 读（没有就生成一份），
//! 数据目录按平台规则取：Windows 未提权是 `%APPDATA%\meshlink`，
//! Linux 是 `~/.local/share/meshlink`，macOS 是 `~/Library/Application Support/meshlink`。

mod client;
mod password;
mod render;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use meshlink_core::api::account::AccountNetwork;
use meshlink_core::api::{self, Request, Status};
use serde_json::Value;

use client::{CliError, Daemon};
use password::PASSWORD_ENV;
use render::Table;

/// meshlink 客户端：管理 meshlinkd 守护进程。
///
/// 守护进程持有虚拟网卡与链路，对外只暴露本机 NDJSON API；
/// 这个 CLI 只是那个 API 的客户端，自己不持有网卡、不打洞。
#[derive(Parser, Debug)]
#[command(name = "meshlink", version)]
struct Cli {
    /// 守护进程的本机 API 地址。
    #[arg(
        long,
        global = true,
        value_name = "地址",
        default_value = "127.0.0.1:47832",
        value_parser = parse_addr
    )]
    socket: SocketAddr,

    /// 令牌文件（默认读数据目录下的 api-token）。
    #[arg(long, global = true, value_name = "路径")]
    token_file: Option<PathBuf>,

    /// Web 控制台的地址（默认与守护进程一致：127.0.0.1:47831）。
    #[arg(
        long,
        global = true,
        value_name = "地址",
        default_value = "127.0.0.1:47831"
    )]
    web_addr: SocketAddr,

    /// 数据目录（默认按平台规则取：Windows 未提权是 %APPDATA%\meshlink）。
    #[arg(long, global = true, value_name = "路径")]
    data_dir: Option<PathBuf>,

    /// 要执行的子命令。
    #[command(subcommand)]
    command: Command,
}

/// 子命令。
#[derive(Subcommand, Debug)]
enum Command {
    /// 登录账号（这台设备会绑定到这个账号上）。
    Login {
        /// 用户名。
        #[arg(long, value_name = "用户名")]
        username: String,

        /// 密码。
        ///
        /// **不给就从环境变量 `MESHLINK_PASSWORD` 读，都没有就交互式输入**
        /// （命令行里写密码会留在 shell 历史里）。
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
    },

    /// 注册账号（服务端建账号；用户名 + 密码就行）。
    Register {
        /// 用户名。
        #[arg(long, value_name = "用户名")]
        username: String,

        /// 密码（不给就从环境变量 `MESHLINK_PASSWORD` 读，都没有就交互式输入）。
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
    },

    /// 注销账号（令牌作废 + 清本地凭据 + 停链路层）。
    Logout,

    /// 查看当前账号与它的设备。
    Account {
        /// 以 JSON 输出（给脚本用）。
        #[arg(long)]
        json: bool,
    },

    /// 离开网络（**账号留着**，只是不在这张网里了）。
    Leave,

    /// 查看守护进程状态。
    Status {
        /// 以 JSON 输出（给脚本用）。
        #[arg(long)]
        json: bool,
    },

    /// 列出账号里的设备（在线状态由本地链路层给）。
    Devices {
        /// 以 JSON 输出（给脚本用）。
        #[arg(long)]
        json: bool,
    },

    /// 管理端口转发。
    Forward {
        /// 转发子命令。
        #[command(subcommand)]
        command: ForwardCommand,
    },

    /// 查 / 改**入站隧道**的目标许可策略。
    ///
    /// 同一网络里的对端能开隧道让本机去连目标地址。默认只允许回环
    /// （`127.0.0.1`、`::1`）—— 这是本机的安全设置。
    ForwardPolicy {
        /// 策略子命令（不给就是查）。
        #[command(subcommand)]
        command: Option<PolicyCommand>,
    },

    /// 打印数据目录里的日志文件路径。
    Logs,

    /// 跑一遍诊断：逐项给结论（账号 / 网卡 / 路由 / 防火墙 / 链路）。
    ///
    /// **只读不改**：不改路由、不改防火墙、不建网卡。
    Doctor {
        /// 以 JSON 输出（给脚本用）。
        #[arg(long)]
        json: bool,
    },

    /// 把 mesh 里的名字解析成虚拟 IP（别名或节点 ID）。
    Resolve {
        /// 要解析的名字，例如 `书房机` 或 `书房机.meshlink`。
        #[arg(value_name = "名字")]
        name: String,
    },

    /// 测速：量到某个对端的链路有多快。
    SpeedTest {
        /// 对端节点 ID，例如 `node.0123456789abcdef`。
        #[arg(value_name = "对端节点")]
        peer: String,

        /// 测多少兆字节（默认 8）。
        #[arg(long, value_name = "兆字节")]
        size: Option<u64>,
    },

    /// 列出我加入的**共享网络**。
    Networks,

    /// 创建一个共享网络（别人拿加入口令就能进来）。
    NetworkCreate {
        /// 网络名，例如「家里」。
        #[arg(value_name = "名字")]
        name: String,
    },

    /// 用**加入口令**加入一个共享网络。
    NetworkJoin {
        /// 加入口令（网络创建者给的那串）。
        #[arg(value_name = "加入口令")]
        join_key: String,
    },

    /// 退出一个共享网络（创建者则是解散）。
    NetworkLeave {
        /// 网络 ID（`net.` 开头）。
        #[arg(value_name = "网络 ID")]
        network_id: String,
    },

    /// 切换到另一个共享网络（**不用密码**）。
    NetworkSwitch {
        /// 网络 ID（`net.` 开头）。
        #[arg(value_name = "网络 ID")]
        network_id: String,
    },

    /// 导出一个支持包（zip）：体检报告 + 设备 + 状态 + 配置 + 日志。
    ///
    /// 排查问题时把它发给别人就行 —— **包里已脱敏**（没有凭据、令牌、口令）。
    SupportBundle {
        /// 输出路径（目录或文件都行）。不给就写到数据目录的 `support/` 下。
        #[arg(long, value_name = "路径")]
        out: Option<String>,
    },

    /// 管理守护进程服务（装 / 启 / 停 / 状态）。
    ///
    /// **由守护进程代执行**：CLI 只是把请求转给本机 API，
    /// systemd / launchd / SCM 的实际操作在守护进程（特权身份）里做。
    /// 所以普通用户也能用 —— 前提是守护进程已经装好了。
    Service {
        /// 动作。
        #[command(subcommand)]
        command: ServiceCommand,
    },

    /// Web 控制台（浏览器打开就能用）。
    Web {
        /// 动作。
        #[command(subcommand)]
        command: WebCommand,
    },
}

/// 端口转发子命令。
#[derive(Subcommand, Debug)]
enum ForwardCommand {
    /// 添加一条端口转发。
    Add {
        /// 本地监听地址，例如 `0.0.0.0:9000`。
        #[arg(value_name = "监听地址", value_parser = parse_addr)]
        listen: SocketAddr,

        /// 对端节点 ID，例如 `node.0123456789abcdef`。
        #[arg(value_name = "对端节点")]
        peer: String,

        /// 对端目标地址，例如 `127.0.0.1:3389`。
        #[arg(value_name = "目标地址", value_parser = parse_addr)]
        target: SocketAddr,
    },

    /// 列出所有端口转发。
    List,

    /// 删除一条端口转发（按监听地址）。
    Remove {
        /// 本地监听地址，例如 `0.0.0.0:9000`。
        #[arg(value_name = "监听地址", value_parser = parse_addr)]
        listen: SocketAddr,
    },
}

/// 入站隧道策略子命令。
#[derive(Subcommand, Debug)]
enum PolicyCommand {
    /// 查当前策略。
    Show,

    /// 改策略。
    Set {
        /// 策略写法：`loopback`（只允许回环，默认）/ `all`（全允许）/ `allow:10.0.0.0/8`。
        #[arg(value_name = "策略")]
        policy: String,
    },
}

/// `meshlink service <动作>` 的动作。
#[derive(Subcommand, Debug)]
enum ServiceCommand {
    /// 装服务（并启动）。需要 root / 管理员。
    Install {
        /// 不复制二进制：服务直接指向当前这个可执行文件。
        #[arg(long)]
        no_copy: bool,
    },
    /// 卸服务。
    Uninstall,
    /// 启动服务。
    Start,
    /// 停止服务。
    Stop,
    /// 重启服务（升级后换二进制用）。
    Restart,
    /// 查服务状态。
    Status {
        /// 以 JSON 输出（给脚本用）。
        #[arg(long)]
        json: bool,
    },
}

/// `meshlink web <动作>` 的动作。
#[derive(Subcommand, Debug)]
enum WebCommand {
    /// 打印 Web 控制台的地址（带令牌）。
    Url {
        /// 用系统默认浏览器打开。
        #[arg(long)]
        open: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("错误：起运行时失败：{err}");
            return ExitCode::FAILURE;
        }
    };

    match runtime.block_on(run(&cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("错误：{err}");
            ExitCode::FAILURE
        }
    }
}

/// 跑一个子命令。
async fn run(cli: &Cli) -> Result<(), CliError> {
    match &cli.command {
        Command::Login {
            username,
            password,
            device_name,
            server,
        } => {
            cmd_login(
                cli,
                username,
                password.as_deref(),
                device_name.as_deref(),
                server.as_deref(),
                false,
            )
            .await
        }
        Command::Register {
            username,
            password,
            device_name,
            server,
        } => {
            cmd_login(
                cli,
                username,
                password.as_deref(),
                device_name.as_deref(),
                server.as_deref(),
                true,
            )
            .await
        }
        Command::Logout => cmd_logout(cli).await,
        Command::Account { json } => cmd_account(cli, *json).await,
        Command::Leave => cmd_leave(cli).await,
        Command::Status { json } => cmd_status(cli, *json).await,
        Command::Devices { json } => cmd_devices(cli, *json).await,
        Command::Forward { command } => cmd_forward(cli, command).await,
        Command::ForwardPolicy { command } => cmd_forward_policy(cli, command.as_ref()).await,
        Command::Logs => cmd_logs(cli),
        Command::Doctor { json } => cmd_doctor(cli, *json).await,
        Command::Resolve { name } => cmd_resolve(cli, name).await,
        Command::SpeedTest { peer, size } => cmd_speed_test(cli, peer, *size).await,
        Command::Networks => cmd_networks(cli).await,
        Command::NetworkCreate { name } => cmd_network_create(cli, name).await,
        Command::NetworkJoin { join_key } => cmd_network_join(cli, join_key).await,
        Command::NetworkLeave { network_id } => cmd_network_leave(cli, network_id).await,
        Command::NetworkSwitch { network_id } => cmd_network_switch(cli, network_id).await,
        Command::SupportBundle { out } => cmd_support_bundle(cli, out.as_deref()).await,
        Command::Service { command } => cmd_service(cli, command).await,
        Command::Web { command } => cmd_web(cli, command).await,
    }
}

// ------------------------------------------------------------------ //
// 子命令实现
// ------------------------------------------------------------------ //

/// 登录 / 注册。
///
/// **登录与注册是分开的两个动作**：用户明确说「注册」才建账号，
/// 不能靠「本地有没有凭据」去猜。
async fn cmd_login(
    cli: &Cli,
    username: &str,
    password_flag: Option<&str>,
    device_name: Option<&str>,
    server: Option<&str>,
    register: bool,
) -> Result<(), CliError> {
    if username.trim().is_empty() {
        return Err(CliError::Other("用户名不能为空".to_string()));
    }
    // 密码：命令行 → 环境变量 → 交互式输入。
    let env = std::env::var(PASSWORD_ENV).ok();
    let source = password::source_of(password_flag, env.as_deref());
    let password = password::resolve(password_flag, env.as_deref()).map_err(CliError::Other)?;
    if source == password::PasswordSource::Env {
        eprintln!("（密码来自环境变量 {PASSWORD_ENV}）");
    }
    if server.is_some_and(|server| !server.trim().is_empty()) {
        // 地址合法性交给守护进程报（它的规则只有一份）。
    }

    let client = daemon(cli)?.connect().await?;
    // **登录与注册是两个不同的请求**（core 的 `Request::Login` / `Request::Register`）——
    // 早期版本靠 params 里一个 `register` 标志区分，但那个标志在反序列化时会被丢掉，
    // 结果「注册」永远被当成「登录」（新账号报「账号或密码不对」）。
    let request = if register {
        Request::Register {
            network_id: None,
            username: username.to_string(),
            password,
            device_name: device_name.map(str::to_string).unwrap_or_default(),
            server: server.map(str::to_string),
        }
    } else {
        Request::Login {
            network_id: None,
            username: username.to_string(),
            password,
            device_name: device_name.map(str::to_string).unwrap_or_default(),
            server: server.map(str::to_string),
        }
    };
    let result = client
        .call(request)
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;

    // 守护进程回「这回到底是登录还是注册」——
    // 守护进程要是不支持注册（老版本），这里明确告诉用户，别让他以为账号建好了。
    let registered = result.get("registered").and_then(Value::as_bool);
    if register && registered != Some(true) {
        return Err(CliError::Other(
            "这个守护进程还不支持「注册」（core 的 Request::Login 还没有 register 字段）——\
             你的请求被当成「登录」处理了，账号**没有**被创建"
                .to_string(),
        ));
    }

    let action = if register { "注册" } else { "登录" };
    println!("已{action}账号");
    if let Some(name) = result
        .get("account")
        .and_then(|account| account.get("username"))
        .and_then(Value::as_str)
    {
        println!("  用户名  {name}");
    }
    if let Some(id) = result
        .get("account")
        .and_then(|account| account.get("device_id"))
        .and_then(Value::as_str)
    {
        println!("  设备 ID  {id}");
    }
    if let Some(name) = result
        .get("account")
        .and_then(|account| account.get("device_name"))
        .and_then(Value::as_str)
    {
        println!("  设备名   {name}");
    }
    Ok(())
}

/// 注销账号。
async fn cmd_logout(cli: &Cli) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    client
        .call(Request::Logout)
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;
    println!("已注销账号（本地凭据已清掉，链路层已停）");
    Ok(())
}

/// 查看当前账号与它的设备。
async fn cmd_account(cli: &Cli, json: bool) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    let raw = client
        .call(Request::Account)
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;

    if json {
        println!("{}", to_json(&raw)?);
        return Ok(());
    }

    let account = raw.get("account");
    let username = account
        .and_then(|account| account.get("username"))
        .and_then(Value::as_str);
    match username {
        Some(username) => {
            println!("账号      {username}");
            if let Some(id) = account
                .and_then(|a| a.get("account_id"))
                .and_then(Value::as_str)
            {
                println!("账号 ID   {id}");
            }
            if let Some(id) = account
                .and_then(|a| a.get("device_id"))
                .and_then(Value::as_str)
            {
                println!("设备 ID   {id}");
            }
            if let Some(name) = account
                .and_then(|a| a.get("device_name"))
                .and_then(Value::as_str)
            {
                println!("设备名    {name}");
            }
        }
        None => println!("账号      （还没登录）"),
    }

    // 设备列表（合并后的：账号的全集 + 链路层的在线信息）。
    let devices: Vec<api::Device> = raw
        .get("devices")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|err| CliError::Other(format!("设备列表读不出来：{err}")))?
        .unwrap_or_default();
    println!();
    print_devices(&devices);
    Ok(())
}

/// 离开网络（账号留着）。
async fn cmd_leave(cli: &Cli) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    client
        .call(Request::Leave)
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;
    println!("已离开网络（账号还在，随时可以再入网）");
    Ok(())
}

/// 查看状态。
async fn cmd_status(cli: &Cli, json: bool) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    // 用原始 JSON（守护进程会多带几个字段，例如会合服务器地址），
    // 但类型化的部分还是按 `Status` 读。
    let raw = client
        .call(Request::Status)
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;
    let status: Status =
        serde_json::from_value(raw.clone()).map_err(|err| CliError::Other(err.to_string()))?;

    if json {
        println!("{}", to_json(&raw)?);
        return Ok(());
    }
    print_status(&status, raw.get("server").and_then(Value::as_str));
    Ok(())
}

/// 列出设备。
async fn cmd_devices(cli: &Cli, json: bool) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    let devices = client
        .devices()
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;

    if json {
        println!("{}", to_json(&devices)?);
        return Ok(());
    }
    print_devices(&devices);
    Ok(())
}

/// 端口转发。
async fn cmd_forward(cli: &Cli, command: &ForwardCommand) -> Result<(), CliError> {
    let daemon = daemon(cli)?;
    match command {
        ForwardCommand::Add {
            listen,
            peer,
            target,
        } => {
            let client = daemon.connect().await?;
            client
                .call(Request::Forward {
                    listen: *listen,
                    peer: peer.clone(),
                    target: *target,
                })
                .await
                .map_err(|err| CliError::from_api(err, cli.socket))?;
            println!("已添加转发  {listen} → {peer} 的 {target}");
            Ok(())
        }
        ForwardCommand::List => {
            let client = daemon.connect().await?;
            let result = client
                .call(Request::ForwardList)
                .await
                .map_err(|err| CliError::from_api(err, cli.socket))?;
            print_forwards(&result);
            Ok(())
        }
        ForwardCommand::Remove { listen } => {
            let client = daemon.connect().await?;
            let result = client
                .call(Request::ForwardRemove { listen: *listen })
                .await
                .map_err(|err| CliError::from_api(err, cli.socket))?;
            match result.get("removed").and_then(Value::as_bool) {
                Some(false) => println!("没有找到要删除的转发  {listen}"),
                _ => println!("已删除转发  {listen}"),
            }
            Ok(())
        }
    }
}

/// 入站隧道的目标许可策略。
///
/// **这是本机的安全设置**：同一网络里的对端能开隧道让本机去连目标地址，
/// 默认只允许回环（`127.0.0.1`、`::1`）。
async fn cmd_forward_policy(cli: &Cli, command: Option<&PolicyCommand>) -> Result<(), CliError> {
    let daemon = daemon(cli)?;
    let client = daemon.connect().await?;
    match command {
        None | Some(PolicyCommand::Show) => {
            let result = client
                .call(Request::ForwardPolicy)
                .await
                .map_err(|err| CliError::from_api(err, cli.socket))?;
            let policy = result
                .get("policy")
                .and_then(Value::as_str)
                .unwrap_or("loopback");
            println!("入站隧道策略  {policy}");
            if policy == "loopback" {
                println!("  （只允许回环：对端不能借隧道访问本机的内网）");
            }
            Ok(())
        }
        Some(PolicyCommand::Set { policy }) => {
            let result = client
                .call(Request::SetForwardPolicy {
                    policy: policy.clone(),
                })
                .await
                .map_err(|err| CliError::from_api(err, cli.socket))?;
            let applied = result
                .get("policy")
                .and_then(Value::as_str)
                .unwrap_or(policy.as_str());
            println!("入站隧道策略已改成  {applied}");
            Ok(())
        }
    }
}

/// 打印日志文件路径（纯本地，不用连守护进程）。
fn cmd_logs(cli: &Cli) -> Result<(), CliError> {
    let dir = cli.data_dir();
    println!("数据目录  {}", dir.display());

    let mut logs: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("meshlinkd.log") {
                logs.push(entry.path());
            }
        }
    }
    logs.sort();

    if logs.is_empty() {
        let expected = dir.join("meshlinkd.log");
        println!("日志文件  {}（还没有生成）", expected.display());
    } else {
        for path in logs {
            println!("日志文件  {}", path.display());
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ //
// 输出
// ------------------------------------------------------------------ //

/// 诊断：逐项打结论。
///
/// **每项一行**：结论标记 + 项目 + 说明；有问题的那几项再补一句
/// 「下一步该做什么」。
async fn cmd_doctor(cli: &Cli, json: bool) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    let raw = client
        .call(api::Request::Doctor)
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;
    let report: api::DoctorReport =
        serde_json::from_value(raw.clone()).map_err(|err| CliError::Other(err.to_string()))?;

    if json {
        println!("{}", to_json(&raw)?);
        return Ok(());
    }

    let width = report
        .checks
        .iter()
        .map(|check| render::display_width(&check.name))
        .max()
        .unwrap_or(0);
    for check in &report.checks {
        println!(
            "{}  {}  {}",
            doctor_mark(check.status),
            render::pad_right(&check.name, width),
            check.detail
        );
        if let Some(hint) = check.hint.as_ref() {
            println!("{}  → {hint}", " ".repeat(4 + width));
        }
    }
    if report.has_failure() {
        println!("\n有需要处理的问题（见上面带 ✗ 的项）。");
    }
    Ok(())
}

async fn cmd_networks(cli: &Cli) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    let raw = client
        .call(api::Request::Networks)
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;
    let networks: Vec<AccountNetwork> =
        serde_json::from_value(raw).map_err(|err| CliError::Other(err.to_string()))?;
    if networks.is_empty() {
        println!("还没加入任何共享网络。");
        return Ok(());
    }
    for network in networks {
        println!(
            "{}  {}（{} 人 / {} 台设备）",
            network.id, network.name, network.member_count, network.device_count
        );
        if network.role == "owner" {
            println!("  加入口令：{}", network.join_key);
        }
    }
    Ok(())
}

/// 创建一个共享网络。
async fn cmd_network_create(cli: &Cli, name: &str) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    let raw = client
        .call(api::Request::CreateNetwork {
            name: name.to_string(),
        })
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;
    let network: AccountNetwork =
        serde_json::from_value(raw).map_err(|err| CliError::Other(err.to_string()))?;
    println!("已创建网络 {}（{}）", network.id, network.name);
    println!("  加入口令：{}", network.join_key);
    Ok(())
}

/// 用加入口令加入一个共享网络。
async fn cmd_network_join(cli: &Cli, join_key: &str) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    let raw = client
        .call(api::Request::JoinNetwork {
            join_key: join_key.to_string(),
        })
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;
    let network: AccountNetwork =
        serde_json::from_value(raw).map_err(|err| CliError::Other(err.to_string()))?;
    println!("已加入网络 {}（{}）", network.id, network.name);
    Ok(())
}

/// 退出一个共享网络。
async fn cmd_network_leave(cli: &Cli, network_id: &str) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    client
        .call(api::Request::LeaveNetwork {
            network_id: network_id.to_string(),
        })
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;
    println!("已退出网络 {network_id}。");
    Ok(())
}

/// 把名字解析成虚拟 IP。
async fn cmd_resolve(cli: &Cli, name: &str) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    let raw = client
        .call(api::Request::Resolve {
            name: name.to_string(),
        })
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;
    match raw.get("ip").and_then(|v| v.as_str()) {
        Some(ip) => println!("{ip}"),
        None => println!("解析不到「{name}」"),
    }
    Ok(())
}

/// 切换到另一个共享网络。
async fn cmd_network_switch(cli: &Cli, network_id: &str) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    client
        .call(api::Request::SwitchNetwork {
            network_id: network_id.to_string(),
        })
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;
    println!("已切换到网络 {network_id}。");
    Ok(())
}

/// 测速：量到某个对端的链路有多快。
async fn cmd_speed_test(cli: &Cli, peer: &str, size_mb: Option<u64>) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    let bytes = size_mb.map(|mb| mb * 1024 * 1024);
    let raw = client
        .call(api::Request::SpeedTest {
            peer: peer.to_string(),
            bytes,
        })
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;
    let result: api::SpeedTestResult =
        serde_json::from_value(raw).map_err(|err| CliError::Other(err.to_string()))?;
    println!(
        "{}  {:.1} Mbps（{:.1} MiB / {} ms，{}）",
        result.peer,
        result.mbps,
        result.bytes as f64 / (1024.0 * 1024.0),
        result.elapsed_ms,
        result.path.as_deref().unwrap_or("-")
    );
    Ok(())
}

/// 导出一个支持包（zip）。
async fn cmd_support_bundle(cli: &Cli, out: Option<&str>) -> Result<(), CliError> {
    let client = daemon(cli)?.connect().await?;
    let raw = client
        .call(api::Request::SupportBundle {
            out: out.map(str::to_string),
        })
        .await
        .map_err(|err| CliError::from_api(err, cli.socket))?;
    let path = raw
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if path.is_empty() {
        return Err(CliError::Other("守护进程没有返回支持包的路径".into()));
    }
    println!("支持包已导出：{path}");
    Ok(())
}

/// 管服务（装 / 启 / 停 / 状态）。
///
/// **请求转发给守护进程**：特权全在守护进程那边（它跑在 root / SYSTEM 身份下），
/// CLI 自己不动 systemd / launchd / SCM。
async fn cmd_service(cli: &Cli, command: &ServiceCommand) -> Result<(), CliError> {
    let (action, copy, json) = match command {
        ServiceCommand::Install { no_copy } => (api::ServiceAction::Install, !no_copy, false),
        ServiceCommand::Uninstall => (api::ServiceAction::Uninstall, false, false),
        ServiceCommand::Start => (api::ServiceAction::Start, false, false),
        ServiceCommand::Stop => (api::ServiceAction::Stop, false, false),
        ServiceCommand::Restart => (api::ServiceAction::Restart, false, false),
        ServiceCommand::Status { json } => (api::ServiceAction::Status, false, *json),
    };

    let client = daemon(cli)?.connect().await?;
    let raw = client
        .call(api::Request::Service { action, copy })
        .await
        .map_err(|err| match err {
            // **守护进程把自己停掉 / 重启掉** —— 连接会先断，
            // 这不是故障，是预期（见 daemon 的 service::handle 注释）。
            api::ApiError::Closed => CliError::Other(
                "守护进程正在重启自己，连接断开是正常的；几秒后用 `meshlink service status` 确认"
                    .to_string(),
            ),
            other => CliError::from_api(other, cli.socket),
        })?;

    if json {
        println!("{}", to_json(&raw)?);
        return Ok(());
    }
    let message = raw
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("（没有说明）")
        .to_string();
    println!("{message}");
    Ok(())
}

/// Web 控制台：打印带令牌的地址（可选：用系统默认浏览器打开）。
///
/// **令牌跟本地 API 是同一枚** —— 浏览器拿它才能调 Web 接口。
/// 令牌在 URL 里是因为浏览器的 `EventSource` 不能带自定义头
/// （事件流只能走查询参数）。
async fn cmd_web(cli: &Cli, command: &WebCommand) -> Result<(), CliError> {
    let WebCommand::Url { open } = command;
    let token = cli.token()?;
    let url = format!("http://{}/?token={}", cli.web_addr, token.trim());
    println!("{url}");
    // 控制台没起的话，这个地址点开是 connection refused —— 先说清楚。
    if !web_console_is_listening(cli.web_addr).await {
        eprintln!(
            "提示：{} 上没有 Web 控制台（守护进程要用 `--web` 起：             `meshlinkd run --web`，或装服务时带上 `--web`）",
            cli.web_addr
        );
    }
    if *open {
        open_in_browser(&url)?;
    }
    Ok(())
}

/// Web 控制台在不在监听（连一下就知道）。
async fn web_console_is_listening(addr: SocketAddr) -> bool {
    tokio::time::timeout(
        std::time::Duration::from_millis(800),
        tokio::net::TcpStream::connect(addr),
    )
    .await
    .map(|result| result.is_ok())
    .unwrap_or(false)
}

/// 用系统默认浏览器打开一个地址。
fn open_in_browser(url: &str) -> Result<(), CliError> {
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = std::process::Command::new("cmd");
        // `start` 的第一个参数是窗口标题 —— 空着，但要占位。
        command.args(["/C", "start", ""]);
        command
    };
    // macOS 与 Linux 不需要额外的参数 —— 直接建命令。
    //
    // **不要写成 `let mut command = { let mut command = …; command };`**：
    // 那样内层的 `mut` 用不上（clippy 的 `unused_mut`），
    // 块又只是把一个 `let` 绑定原样返回（clippy 的 `let_and_return`）——
    // 两个 lint 只在 macOS / Linux 上触发（Windows 那条要传参数，用得上 `mut`），
    // 于是本机（Windows）过、CI 的 macOS / Linux 挂。
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = std::process::Command::new("xdg-open");

    command
        .arg(url)
        .spawn()
        .map_err(|err| CliError::Other(format!("打不开浏览器：{err}")))?;
    Ok(())
}

/// 诊断结论的标记（带颜色不必要，终端里一个符号就够）。
fn doctor_mark(status: api::DoctorStatus) -> &'static str {
    match status {
        api::DoctorStatus::Ok => "✓",
        api::DoctorStatus::Warn => "!",
        api::DoctorStatus::Fail => "✗",
        api::DoctorStatus::Skip => "-",
    }
}

/// 打印状态（一行一项）。
fn print_status(status: &Status, server: Option<&str>) {
    let mut rows: Vec<(&str, String)> = vec![
        (
            "状态",
            if status.joined {
                "已加入网络".to_string()
            } else {
                "未加入网络".to_string()
            },
        ),
        (
            "账号",
            match &status.account {
                Some(account) => format!("{}（{}）", account.username, account.device_name),
                None => "-".to_string(),
            },
        ),
        (
            "登录",
            if status.logged_in {
                "已登录"
            } else {
                "未登录"
            }
            .to_string(),
        ),
        ("节点 ID", status.node_id.clone()),
        ("别名", status.alias.clone()),
        (
            "虚拟 IP",
            status
                .vip
                .map(|vip| vip.to_string())
                .unwrap_or_else(|| "-".to_string()),
        ),
        (
            "公网地址",
            status
                .public
                .map(|addr| addr.to_string())
                .unwrap_or_else(|| "-".to_string()),
        ),
        (
            "虚拟网卡",
            match &status.tun {
                Some(tun) => format!("{}（{}，MTU {}）", tun.iface, tun.addr, tun.mtu),
                None => "-".to_string(),
            },
        ),
        ("会合服务器", server.unwrap_or("-").to_string()),
        ("守护进程版本", status.version.clone()),
    ];
    if let Some(conflict) = &status.conflict {
        rows.push(("冲突", conflict.clone()));
    }

    let width = rows
        .iter()
        .map(|(label, _)| render::display_width(label))
        .max()
        .unwrap_or(0);
    for (label, value) in rows {
        println!("{}  {value}", render::pad_right(label, width));
    }
}

/// 打印设备列表（合并后的）。
fn print_devices(devices: &[api::Device]) {
    if devices.is_empty() {
        println!("（账号里还没有设备）");
        return;
    }
    let mut table = Table::new(&["别名", "虚拟 IP", "在线", "链路"]);
    for device in devices {
        table.push(vec![
            if device.is_self {
                format!("{}（本机）", device.alias)
            } else {
                device.alias.clone()
            },
            device
                .vip
                .map(|vip| vip.to_string())
                .unwrap_or_else(|| "-".to_string()),
            if device.online { "是" } else { "否" }.to_string(),
            path_label(device.path.as_deref()),
        ]);
    }
    print!("{}", table.render());
}

/// 链路路径的中文标签。
fn path_label(path: Option<&str>) -> String {
    match path {
        Some("direct") => "直连".to_string(),
        Some("relay") => "中继".to_string(),
        Some("connecting") => "连接中".to_string(),
        Some(other) => other.to_string(),
        None => "-".to_string(),
    }
}

/// 打印端口转发列表。
fn print_forwards(result: &Value) {
    let items = forward_items(result);
    if items.is_empty() {
        println!("（还没有端口转发）");
        return;
    }

    let mut table = Table::new(&["监听地址", "对端节点", "目标地址"]);
    for item in &items {
        table.push(vec![
            field(item, &["listen", "listen_addr"]).unwrap_or_else(|| "-".to_string()),
            field(item, &["peer", "peer_id", "node_id", "id"]).unwrap_or_else(|| "-".to_string()),
            field(item, &["target", "target_addr"]).unwrap_or_else(|| "-".to_string()),
        ]);
    }
    print!("{}", table.render());
}

/// 从守护进程的返回里取出转发规则数组。
///
/// 守护进程可能直接回一个数组，也可能回 `{"forwards": [...]}` —— 两种都认。
fn forward_items(result: &Value) -> Vec<Value> {
    match result {
        Value::Array(items) => items.clone(),
        Value::Object(map) => ["forwards", "rules", "items", "list"]
            .iter()
            .find_map(|key| map.get(*key).and_then(Value::as_array).cloned())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// 从一条规则里取字段（按候选名依次找）。
fn field(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value.get(*key).map(|found| match found {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
    })
}

/// 序列化成 JSON。
fn to_json<T: serde::Serialize>(value: &T) -> Result<String, CliError> {
    serde_json::to_string_pretty(value).map_err(|err| CliError::Other(format!("序列化失败：{err}")))
}

// ------------------------------------------------------------------ //
// 杂项
// ------------------------------------------------------------------ //

/// 造一个连接（顺带把令牌取出来）。
fn daemon(cli: &Cli) -> Result<Daemon, CliError> {
    Ok(Daemon::new(cli.socket, cli.token()?))
}

impl Cli {
    /// 数据目录（`--data-dir` 优先，否则按平台规则取）。
    fn data_dir(&self) -> PathBuf {
        self.data_dir
            .clone()
            .unwrap_or_else(|| api::paths::data_dir(false, None))
    }

    /// API 令牌（`--token-file` 优先，否则在候选目录里找守护进程写的那份）。
    ///
    /// **找不到就报错，不自己生成**：自己生成一份新令牌 → 拿它去连守护进程
    /// 必然报「令牌不匹配」，而真实原因是「守护进程没在跑 / 令牌在别的目录」。
    /// 这里把「找过哪些目录」一起报出来，用户一眼能看出该去哪儿找。
    fn token(&self) -> Result<String, CliError> {
        if let Some(path) = &self.token_file {
            let text = std::fs::read_to_string(path).map_err(|err| {
                CliError::Other(format!("读不到令牌文件 {}：{err}", path.display()))
            })?;
            let token = text.trim().to_string();
            if token.is_empty() {
                return Err(CliError::Other(format!(
                    "令牌文件是空的：{}",
                    path.display()
                )));
            }
            return Ok(token);
        }

        api::config::find_api_token(self.data_dir.as_deref())
            .map_err(|err| CliError::Other(format!("取令牌失败：{err}")))
    }
}

/// 解析 `host:port`，报错用中文。
fn parse_addr(raw: &str) -> Result<SocketAddr, String> {
    raw.trim()
        .parse::<SocketAddr>()
        .map_err(|_| format!("不是合法的地址（host:port）：{raw}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    /// `--help` 里**不能**有「房间」字样（房间口令那套已经删了）。
    #[test]
    fn the_help_does_not_mention_rooms() {
        let help = Cli::command().render_long_help().to_string();
        assert!(!help.contains("房间"), "help 里不该有「房间」：{help}");
    }

    /// 子命令里要有 `service` 与 `web`。
    #[test]
    fn 有_service_与_web_子命令() {
        let command = Cli::command();
        let names: Vec<String> = command
            .get_subcommands()
            .map(|sub| sub.get_name().to_string())
            .collect();
        assert!(
            names.iter().any(|name| name == "service"),
            "要有 service 子命令：{names:?}"
        );
        assert!(
            names.iter().any(|name| name == "web"),
            "要有 web 子命令：{names:?}"
        );
    }

    /// `service` 的六个动作。
    #[test]
    fn service_有六个动作() {
        let command = Cli::command();
        let service = command
            .get_subcommands()
            .find(|sub| sub.get_name() == "service")
            .expect("要有 service 子命令");
        let names: Vec<String> = service
            .get_subcommands()
            .map(|sub| sub.get_name().to_string())
            .collect();
        for expected in ["install", "uninstall", "start", "stop", "restart", "status"] {
            assert!(
                names.iter().any(|name| name == expected),
                "service 要有 {expected}：{names:?}"
            );
        }
    }

    /// `web` 的动作。
    #[test]
    fn web_有_url_动作() {
        let command = Cli::command();
        let web = command
            .get_subcommands()
            .find(|sub| sub.get_name() == "web")
            .expect("要有 web 子命令");
        let names: Vec<String> = web
            .get_subcommands()
            .map(|sub| sub.get_name().to_string())
            .collect();
        assert!(
            names.iter().any(|name| name == "url"),
            "web 要有 url：{names:?}"
        );
    }

    /// 子命令：登录 / 注册 / 注销 / 账号 / 设备 / 状态。
    #[test]
    fn the_subcommands_are_the_account_ones() {
        let names: Vec<String> = Cli::command()
            .get_subcommands()
            .map(|sub| sub.get_name().to_string())
            .collect();
        for expected in [
            "login", "register", "logout", "account", "devices", "status",
        ] {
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

    /// 每个子命令的 `--help` 里也不能有「房间」。
    #[test]
    fn no_subcommand_mentions_rooms() {
        for sub in Cli::command().get_subcommands() {
            let help = sub.clone().render_long_help().to_string();
            assert!(
                !help.contains("房间"),
                "{} 的 help 里不该有「房间」：{help}",
                sub.get_name()
            );
        }
    }
}
