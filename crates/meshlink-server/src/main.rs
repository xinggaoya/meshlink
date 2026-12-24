//! 会合 + 中继服务器的命令行入口。
//!
//! 逻辑都在库里（`meshlink_server`），这里只做参数解析和启动。
//!
//! 用法：
//!
//! ```text
//! meshlink-server --listen 0.0.0.0:7000 --relay 0.0.0.0:7001
//! ```
//!
//! 异地组网（虚拟 IP + 中继端口组）的用法：
//!
//! ```text
//! meshlink-server --listen 0.0.0.0:7000,0.0.0.0:7002 \
//!     --relay 0.0.0.0:7001,0.0.0.0:7011,0.0.0.0:7012,0.0.0.0:7013,0.0.0.0:7014,0.0.0.0:7015,0.0.0.0:7016,0.0.0.0:7017 \
//!     --public 1.2.3.4:7001 --public-ip 1.2.3.4 --data-dir /var/lib/meshlink
//! ```
//!
//! 账号体系的用法（**分组单位是账号，不是房间口令**）：
//!
//! ```text
//! meshlink-server --data-dir /var/lib/meshlink --api-listen 0.0.0.0:8443
//! ```
//!
//! 账号 API 是 **TLS** 的（设备凭据与会话令牌是长期密钥，不能明文过公网），
//! 与会合/中继的 UDP 端口分开。

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use meshlink_server::account::AccountStore;
use meshlink_server::server::{Config, Server, SharedAccounts};
use meshlink_server::vip;
use tokio::sync::Mutex;

/// 默认的中继端口组：7001 + 7011–7017（8 个）。
///
/// 8 个端口够 8 台设备满 mesh：房间里节点两两成链路，
/// 每个节点的不同链路用不同端口（交换板按中继别名地址路由）。
const DEFAULT_RELAY: &str = "0.0.0.0:7001,0.0.0.0:7011,0.0.0.0:7012,0.0.0.0:7013,0.0.0.0:7014,0.0.0.0:7015,0.0.0.0:7016,0.0.0.0:7017";

/// 账号存储的文件名（放在 `--data-dir` 下面）。
pub const ACCOUNT_FILE: &str = "account.json";

#[derive(Parser, Debug)]
#[command(name = "meshlink-server", about = "P2P 直连的会合 + 中继服务器")]
struct Args {
    /// 会合监听地址，逗号分隔可开多个端口（房间共享，某个端口被运营商拦了就换一个）。
    #[arg(long, default_value = "0.0.0.0:7000")]
    listen: String,

    /// UDP 中继监听地址，逗号分隔的一组 = 中继端口组（打洞失败时的兜底）。
    #[arg(long, default_value = DEFAULT_RELAY)]
    relay: String,

    /// 中继对外地址，形如 `1.2.3.4:7001`。客户端要用它连中继；
    /// 填了就把中继 socket 绑在这个地址上，保证转发出去的包源地址一致。
    /// 只填一个 IP 时，端口按 `--relay` 的顺序补齐。
    #[arg(long)]
    public: Option<String>,

    /// 本机的公网 IP，形如 `1.2.3.4`。
    ///
    /// 会合端口监听在 `0.0.0.0` 上，客户端要用公网 IP 才能连上；
    /// 服务器也要用它来告诉客户端「我还有哪些端口」——
    /// 客户端拿这些端口做 NAT 画像（判断是锥形还是对称 NAT）。
    #[arg(long)]
    public_ip: Option<String>,

    /// 数据目录（下面放 `vip.json` 与 `account.json`）。不填就不持久化。
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// 虚拟 IP 的网段。
    #[arg(long, default_value = "100.66.0.0/16")]
    cidr: String,

    /// 账号 API 的监听地址（TLS，与会合/中继的 UDP 端口分开）。
    #[arg(long, default_value = "0.0.0.0:8443")]
    api_listen: String,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args = Args::parse();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    runtime.block_on(async move {
        let cfg = build_config(&args).await?;
        let server = Server::start(cfg).await?;
        tracing::info!(
            "会合 {:?}，中继 {:?}，虚拟 IP 网段 {}",
            server.rendezvous,
            server.relay_ports,
            args.cidr
        );
        if let Some(api) = server.api_addr {
            tracing::info!("账号 API {api}（TLS）");
        }
        for handle in server.handles {
            let _ = handle.await;
        }
        Ok::<_, anyhow::Error>(())
    })
}

/// 把命令行参数整理成 [`Config`]。
///
/// 账号存储在**这里**创建一次，会合侧与账号 API 用的是**同一个实例**
/// （`Arc<Mutex<AccountStore>>`）：注册时能查账号、能更新 `last_seen`。
async fn build_config(args: &Args) -> anyhow::Result<Config> {
    let listen = parse_addrs(&args.listen, "--listen")?;
    let relay = parse_addrs(&args.relay, "--relay")?;
    let public = match &args.public {
        Some(p) => parse_addrs(p, "--public")?,
        None => Vec::new(),
    };
    // 公网 IP：显式给的优先；没给就从 --public 的第一个地址里抠出来。
    let public_ip: Option<IpAddr> = args
        .public_ip
        .clone()
        .or_else(|| public.first().map(|a| a.ip().to_string()))
        .and_then(|ip| ip.parse::<IpAddr>().ok());
    let cidr = vip::parse_cidr(&args.cidr)?;
    let api_listen = parse_addrs(&args.api_listen, "--api-listen")?
        .into_iter()
        .next();

    // 账号存储：`--data-dir/account.json`（没给 `--data-dir` 就落在当前目录）。
    let account_path = args
        .data_dir
        .as_ref()
        .map(|d| d.join(ACCOUNT_FILE))
        .unwrap_or_else(|| PathBuf::from(ACCOUNT_FILE));
    let store = Arc::new(Mutex::new(AccountStore::load(&account_path)?));
    let accounts = SharedAccounts::new(store.clone());

    Ok(Config {
        listen,
        relay,
        public,
        public_ip,
        cidr,
        data_dir: args.data_dir.clone(),
        account_source: Some(Arc::new(accounts)),
        account_store: Some(store),
        api_listen,
    })
}

/// 解析逗号分隔的地址列表。
fn parse_addrs(raw: &str, what: &str) -> anyhow::Result<Vec<SocketAddr>> {
    raw.split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<SocketAddr>()
                .map_err(|e| anyhow::anyhow!("{what} 不是合法地址（{s}）：{e}"))
        })
        .collect()
}
