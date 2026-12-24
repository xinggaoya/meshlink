//! 两个端点二进制共用的命令行参数。

use std::net::SocketAddr;
use std::time::Duration;

use clap::Args;

use crate::error::{Error, Result};
use crate::link::control::Budget;

/// 会合、打洞相关的公共参数。
#[derive(Args, Debug, Clone)]
pub struct CommonArgs {
    /// 会合服务器地址，例如 `203.0.113.10:7000`。
    ///
    /// 可以用逗号写多个（例如 `203.0.113.10:7000,203.0.113.10:7002`）。
    #[arg(long, default_value = "127.0.0.1:7000")]
    pub server: String,

    /// 房间口令：两端填同一个。它不会出现在网络里，
    /// 会合时只用它的 HMAC 派生值（房间号）。
    #[arg(long)]
    pub room: String,

    /// UDP 中继地址，例如 `203.0.113.10:7001`。
    ///
    /// 给了它，连接就**先经中继建起来**（立刻可用），然后在后台把路径换成直连。
    /// 不给就直接连对端候选地址（局域网场景够用）。
    #[arg(long)]
    pub relay: Option<String>,

    /// 本地 UDP 端口，`0` 表示随机。
    #[arg(long, default_value = "0.0.0.0:0")]
    pub bind: String,

    /// 是否在后台尝试把连接从「中继」升级成「直连」。
    ///
    /// 关掉就永远走中继（想对比效果时用）。
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    pub upgrade: bool,

    /// 后台升级的窗口时长（秒）。
    ///
    /// 这段时间里一直尝试打洞，打通就切直连，超时就一直走中继。
    #[arg(long, default_value = "30")]
    pub upgrade_timeout: u64,

    /// 强制本机的 NAT 行为（`stable` / `dependent` / `unknown`）。
    ///
    /// 只用来调试：正常情况按实测结果走。
    /// 注意它改的是**报给对端的采样**，两端必须看到同一个结论，
    /// 否则算出来的打洞方案对不上。
    #[arg(long, value_name = "行为")]
    pub nat_behavior: Option<String>,

    /// STUN 服务器列表（逗号分隔），用来测本机 NAT 的映射行为。
    ///
    /// 填 `-` 表示不用 STUN：这样只能做普通打洞（靠会合服务器给的公网地址）。
    #[arg(long)]
    pub stun: Option<String>,

    /// 池式打洞时，池那一侧开多少条通道。
    ///
    /// 一端是对称 NAT 时才会用到：通道越多，能被「撞上」的概率越高。
    #[arg(long, default_value = "128")]
    pub pool_size: u16,

    /// 池式打洞时，锚点那一侧一轮喷多少个端口。
    #[arg(long, default_value = "1024")]
    pub scan_ports: u16,

    /// Windows 防火墙处理：`auto`（需要时自动放行，默认）/ `on`（总是检查）/ `off`。
    ///
    /// 打洞全靠**入站** UDP 包，而 Windows 防火墙默认拦入站，
    /// 不放行的话就是「能收到服务器的会合报文，却收不到对端的探测包」。
    #[arg(long, default_value = "auto")]
    pub firewall: String,
}

impl CommonArgs {
    /// 会合服务器地址（可能有多个）。
    pub fn server_addrs(&self) -> Result<Vec<SocketAddr>> {
        let list: Vec<SocketAddr> = self
            .server
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| parse_addr(s, "--server"))
            .collect::<Result<Vec<_>>>()?;
        if list.is_empty() {
            return Err(Error::Other("--server 至少要一个地址".to_string()));
        }
        Ok(list)
    }

    /// 中继地址（没给就是 `None`）。
    pub fn relay_addr(&self) -> Result<Option<SocketAddr>> {
        match self.relay.as_deref() {
            None | Some("") => Ok(None),
            Some(raw) => Ok(Some(parse_addr(raw, "--relay")?)),
        }
    }

    /// 本地绑定地址。
    pub fn bind_addr(&self) -> Result<SocketAddr> {
        parse_addr(&self.bind, "--bind")
    }

    /// 会合房间号：口令的 HMAC 派生值，服务器只看得到它。
    pub fn room_id(&self) -> String {
        crate::auth::room_id(self.room.as_bytes())
    }

    /// 后台升级的窗口时长。
    pub fn upgrade_window(&self) -> Duration {
        Duration::from_secs(self.upgrade_timeout)
    }

    /// STUN 服务器列表。
    ///
    /// 每项是 `host:port`（`host` 可以是域名，端口没写按 3478）。
    /// 域名由采样器自己解析。
    pub fn stun_servers(&self) -> Result<Vec<String>> {
        match self.stun.as_deref() {
            None => Ok(crate::stun::DEFAULT_SERVERS
                .iter()
                .map(|s| s.to_string())
                .collect()),
            Some("-") | Some("") => Ok(Vec::new()),
            Some(raw) => raw
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let endpoint = crate::link::sampler::parse_endpoint(s).ok_or_else(|| {
                        Error::Other(format!(
                            "--stun 的地址不对：{s}（要 host:port，host 可以是域名）"
                        ))
                    })?;
                    Ok(match endpoint {
                        crate::link::sampler::Endpoint::Addr(addr) => addr.to_string(),
                        crate::link::sampler::Endpoint::Host { host, port } => {
                            format!("{host}:{port}")
                        }
                    })
                })
                .collect(),
        }
    }

    /// 强制指定的 NAT 行为（调试用）。
    pub fn nat_behavior(&self) -> Result<Option<crate::stun::MappingBehavior>> {
        let Some(raw) = self.nat_behavior.as_deref() else {
            return Ok(None);
        };
        let behavior = match raw.trim().to_ascii_lowercase().as_str() {
            "stable" | "cone" => crate::stun::MappingBehavior::Stable,
            "dependent" | "symmetric" => crate::stun::MappingBehavior::Dependent,
            "unknown" => crate::stun::MappingBehavior::Unknown,
            other => {
                return Err(Error::Other(format!(
                    "--nat-behavior 取值不对：{other}（可用 stable / dependent / unknown）"
                )))
            }
        };
        Ok(Some(behavior))
    }

    /// 打洞预算。
    ///
    /// 越界的值夹回合法范围（不报错）。
    pub fn budget(&self) -> Budget {
        let mut budget = Budget::DEFAULT;
        budget.pool_size = self.pool_size;
        budget.target_port_count = self.scan_ports;
        budget.clamped()
    }

    /// 防火墙策略。
    pub fn firewall_mode(&self) -> Result<crate::firewall::FirewallMode> {
        crate::firewall::FirewallMode::parse(&self.firewall).ok_or_else(|| {
            Error::Other(format!(
                "--firewall 只能是 auto / on / off，收到 {:?}",
                self.firewall
            ))
        })
    }
}

/// 解析地址，失败时给出可读的提示。
pub fn parse_addr(raw: &str, what: &str) -> Result<SocketAddr> {
    raw.trim()
        .parse::<SocketAddr>()
        .map_err(|e| Error::Other(format!("{what} 不是合法的地址（{raw}）：{e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(stun: Option<&str>) -> CommonArgs {
        CommonArgs {
            server: "127.0.0.1:7000".into(),
            room: "room".into(),
            relay: None,
            bind: "0.0.0.0:0".into(),
            upgrade: true,
            upgrade_timeout: 30,
            nat_behavior: None,
            stun: stun.map(str::to_string),
            pool_size: 128,
            scan_ports: 1024,
            firewall: "auto".into(),
        }
    }

    #[test]
    fn stun_参数接受域名_也接受字面地址() {
        // 默认：公共 STUN 列表原样传下去（域名由采样器自己解析）
        let default = args(None).stun_servers().expect("默认列表");
        assert_eq!(
            default,
            crate::stun::DEFAULT_SERVERS
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
        // "-"：不用 STUN
        assert!(args(Some("-")).stun_servers().expect("空列表").is_empty());
        // 域名与字面地址混着给：域名补上默认端口
        let mixed = args(Some("a.com,2.2.2.2:3478"))
            .stun_servers()
            .expect("混合列表");
        assert_eq!(
            mixed,
            vec!["a.com:3478".to_string(), "2.2.2.2:3478".to_string()]
        );
        // 端口不合法 → 报错
        assert!(args(Some("a.com:99999")).stun_servers().is_err());
    }
}
