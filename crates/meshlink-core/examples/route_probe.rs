//! 路由探针：人工验证「物理网关 / 主机路由 / 路由归属」。
//!
//! 用法：
//!
//! ```text
//! # 看物理网关和某个地址的路由归属
//! cargo run --example route_probe -- 1.1.1.1
//!
//! # 加一条主机路由（需要管理员权限）
//! cargo run --example route_probe -- --add 10.250.0.1 --gw 192.168.1.1
//!
//! # 删掉刚才那条主机路由
//! cargo run --example route_probe -- --del 10.250.0.1
//! ```
//!
//! Windows 上要用「管理员 PowerShell」跑（加/删路由要提权）。
//! `--gw` 不给时用查到的物理网关。
//!
//! 注意：这里**只加 /32 主机路由**，不碰默认路由。

use std::net::{IpAddr, Ipv4Addr};

use meshlink_core::router;

fn main() {
    let mut target: IpAddr = "1.1.1.1".parse().expect("默认地址是合法的");
    let mut add: Option<IpAddr> = None;
    let mut del: Option<IpAddr> = None;
    let mut gw: Option<Ipv4Addr> = None;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                usage();
                return;
            }
            "--add" => {
                add = Some(parse_ip(value_of(&args, i, "--add")));
                i += 1;
            }
            "--del" => {
                del = Some(parse_ip(value_of(&args, i, "--del")));
                i += 1;
            }
            "--gw" => {
                gw = Some(parse_v4(value_of(&args, i, "--gw")));
                i += 1;
            }
            other => match other.parse::<IpAddr>() {
                Ok(ip) => target = ip,
                Err(_) => {
                    eprintln!("看不懂的参数：{other}");
                    usage();
                    std::process::exit(2);
                }
            },
        }
        i += 1;
    }

    println!("目标地址：{target}");

    // 物理网关：忽略虚拟网卡（代理 TUN 抢了默认路由时也不会被骗）。
    let gateway = match router::physical_gateway() {
        Ok(gw) => {
            println!("物理网关：{gw}");
            Some(gw)
        }
        Err(e) => {
            println!("物理网关：查不到（{e}）");
            None
        }
    };

    // 选中路由落在哪块网卡上：用来发现「虚拟网段被别的 VPN 占了」。
    match target {
        IpAddr::V4(v4) => match router::route_owner(v4) {
            Ok(Some(alias)) => {
                let flag = if router::is_virtual_adapter(&alias) {
                    "  ← 虚拟网卡！"
                } else {
                    ""
                };
                println!("选中路由所在网卡：{alias}{flag}");
            }
            Ok(None) => println!("选中路由所在网卡：查不到"),
            Err(e) => println!("选中路由所在网卡：查询失败（{e}）"),
        },
        IpAddr::V6(v6) => println!("选中路由所在网卡：{v6} 是 IPv6，本工具只查 IPv4"),
    }

    if let Some(ip) = add {
        let gw = match gw.or(gateway) {
            Some(gw) => gw,
            None => {
                eprintln!("不知道网关：请用 --gw 指定，或先让物理网关能被查到");
                std::process::exit(1);
            }
        };
        match router::add_host_route(ip, gw) {
            Ok(()) => println!("已加主机路由：{ip}/32 -> {gw}（用 `route print -4` 确认）"),
            Err(e) => {
                eprintln!("加主机路由失败：{e}");
                std::process::exit(1);
            }
        }
    }

    if let Some(ip) = del {
        match router::remove_host_route(ip) {
            Ok(()) => println!("已删主机路由：{ip}/32"),
            Err(e) => {
                eprintln!("删主机路由失败：{e}");
                std::process::exit(1);
            }
        }
    }
}

/// 取 `--xxx` 后面的值。
fn value_of(args: &[String], i: usize, flag: &str) -> String {
    match args.get(i + 1) {
        Some(v) => v.clone(),
        None => {
            eprintln!("{flag} 后面要跟一个值");
            std::process::exit(2);
        }
    }
}

/// 解析一个 IP（IPv4 / IPv6 都收）。
fn parse_ip(raw: String) -> IpAddr {
    match raw.trim().parse::<IpAddr>() {
        Ok(ip) => ip,
        Err(e) => {
            eprintln!("{raw} 不是合法的 IP：{e}");
            std::process::exit(2);
        }
    }
}

/// 解析一个 IPv4。
fn parse_v4(raw: String) -> Ipv4Addr {
    match raw.trim().parse::<Ipv4Addr>() {
        Ok(ip) => ip,
        Err(e) => {
            eprintln!("{raw} 不是合法的 IPv4：{e}");
            std::process::exit(2);
        }
    }
}

fn usage() {
    eprintln!(
        "用法：
  route_probe [目标IP]                 默认 1.1.1.1：打印物理网关与路由归属
  route_probe --add <IP> [--gw <网关>]  加一条 /32 主机路由（需要管理员）
  route_probe --del <IP>                删掉一条主机路由

例：
  route_probe 1.1.1.1
  route_probe --add 10.250.0.1 --gw 192.168.1.1
  route_probe --del 10.250.0.1"
    );
}
