//! `meshlinkd` 的库部分：守护进程的状态、配置、令牌、日志与本地 API。
//!
//! 二进制（`src/main.rs`）只是薄薄一层：解析命令行 → 起日志 → 装令牌 →
//! 起 [`app::App`] → 起本地 API。逻辑都在库里，这样集成测试能直接用。
//!
//! 模块分工：
//!
//! ```text
//! access   数据目录的「普通用户可读」权限（unix 的 meshlink 组）
//! app      守护进程状态 + 本地 API 的处理器（ApiHandler 实现）
//! account  账号：默认账号服务器地址、凭据存取、账号客户端封装、设备列表合并
//! doctor   诊断：把「为什么连不通」变成逐项有结论的报告（只读不改）
//! dns      本机 DNS 应答器：把 mesh 里的名字解析到虚拟 IP
//! support  支持包：把排查要用的东西打成一包 zip（已脱敏）
//! online   「上线」：链路层 → 虚拟网卡 → IP 泵 → 主机路由（接线在这里）
//! forward  端口转发：本地监听 ⇄ QUIC 隧道流 ⇄ 对端的目标服务
//! routing  主机路由的集合计算与网卡 MTU 的取值规则（纯函数）
//! route_cmd 删虚拟网段路由（core 的 router 目前只有「加」）
//! token    令牌的两目录方案（提权目录 + 当前用户的非提权目录）
//! run      守护进程的启动流程（`run` 子命令与 Windows 服务入口共用）
//! service  服务托管：装 / 卸 / 启 / 停 / 重启 / 状态（Windows SCM / systemd / launchd）
//! web      Web 控制台：内置的浏览器界面（静态资源 + /api + 事件流）
//! shutdown 进程级「请退出」信号（服务控制回调用它触发正常收摊）
//! logging  日志（stdout + <data_dir>/meshlinkd.log，按大小轮转）
//! elevate  判断当前进程是不是提权跑的
//! error    错误类型（带业务错误码）
//! ```

pub mod access;
pub mod account;
pub mod app;
pub mod desktop;
pub mod dns;
pub mod doctor;
pub mod elevate;
pub mod error;
pub mod forward;
pub mod logging;
pub mod mirror;
pub mod online;
pub mod route_cmd;
pub mod routing;
pub mod run;
pub mod service;
pub mod shutdown;
pub mod support;
pub mod token;
pub mod web;
