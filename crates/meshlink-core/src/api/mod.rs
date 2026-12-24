//! 本地 API（NDJSON）：守护进程与桌面端 / CLI 之间的**唯一通道**。
//!
//! * 传输：本机 TCP，默认 `127.0.0.1:47832`（见 [`DEFAULT_PORT`]）。
//! * 编码：NDJSON —— 每行一个 JSON，以 `\n` 结尾。
//! * 握手：连接建立后**客户端第一行**必须是 `{"token":"..."}`；
//!   守护进程核对通过回 `{"type":"ok","result":{}}`；
//!   令牌不匹配**直接断开**（不回业务错误 —— 连接级的失败没有业务语义）。
//!
//! 握手之后的每一行，要么是 [`Request`]（客户端 → 守护进程），
//! 要么是 [`Response`]（守护进程 → 客户端）：
//!
//! ```text
//! → {"method":"status"}
//! ← {"type":"ok","result":{"joined":true,"room":"客厅","node_id":"node.0f1e...",...}}
//! → {"method":"subscribe"}
//! ← {"type":"ok","result":{"subscribed":true}}
//! ← {"type":"event","result":{"type":"devices","devices":[...]}}
//! ← {"type":"event","result":{"type":"status","status":{...}}}
//! ```
//!
//! **字段名与前端 `packages/ui/src/api/types.ts` 逐字一致**，改一处必须改另一处。
//!
//! 模块分工：
//!
//! ```text
//! mod      类型（Request / Response / Device / Status / TunStatus）与错误类型
//! ndjson   编解码 + 本地服务端 + 客户端
//! paths    数据目录（提权与否决定放哪儿）
//! config   节点 ID / API 令牌 / 组网参数（规则只写一份，三方共用）
//! ```

pub mod account;
pub mod config;
pub mod ndjson;
pub mod paths;
pub mod web;

use std::net::{Ipv4Addr, SocketAddr};

use serde::{Deserialize, Serialize};

/// 本地 API 默认端口（守护进程监听，客户端连它）。
pub const DEFAULT_PORT: u16 = 47832;

/// Web 控制台的默认端口（守护进程监听，浏览器连它）。
///
/// **与本地 API 分开**：本地 API 是 NDJSON over TCP（CLI / 桌面端用），
/// Web 控制台是 HTTP（浏览器用）。两个端口的语义不同，别混。
pub const WEB_DEFAULT_PORT: u16 = 47831;

/// 本地 API 的错误类型。
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// IO 错误（连接断了、文件读写失败）。
    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),

    /// JSON 编解码错误。
    #[error("JSON 错误：{0}")]
    Json(#[from] serde_json::Error),

    /// 协议错误（行不完整、请求格式不认识……）。
    #[error("协议错误：{0}")]
    Protocol(String),

    /// 守护进程把连接关了（多半是令牌不对）。
    #[error("守护进程关闭了连接")]
    Closed,

    /// 令牌不匹配。
    #[error("令牌不匹配，守护进程拒绝了连接")]
    Unauthorized,

    /// 守护进程没在跑。
    #[error("守护进程没有在 {0} 上运行")]
    NotRunning(SocketAddr),

    /// 文件不存在。
    #[error("找不到 {0}")]
    NotFound(String),

    /// 参数不合法（例如别名为空）。
    #[error("参数不合法：{0}")]
    Invalid(String),

    /// 守护进程回了业务错误。
    #[error("守护进程返回错误：{code}（{message}）")]
    Remote {
        /// 错误码（`not_joined` / `needs_admin` / `api` …）。
        code: String,
        /// 错误描述（给人看的）。
        message: String,
    },
}

/// 本模块里的 `Result`。默认错误类型是 [`ApiError`]；
/// 业务接口（例如 [`ndjson::ApiHandler::call`]）可以指定别的错误类型。
pub type Result<T, E = ApiError> = std::result::Result<T, E>;

impl From<ApiError> for crate::error::Error {
    fn from(err: ApiError) -> Self {
        use crate::error::Error;
        match err {
            ApiError::Io(e) => Error::Io(e),
            ApiError::Protocol(m) => Error::Protocol(m),
            ApiError::Json(e) => Error::Protocol(e.to_string()),
            other => Error::Other(other.to_string()),
        }
    }
}

// ------------------------------------------------------------------ //
// 请求
// ------------------------------------------------------------------ //

/// 请求（客户端 → 守护进程）。
///
/// JSON 形状与前端 `types.ts` 的 `ApiRequest` 逐字一致：
///
/// ```text
/// {"method":"status"}
/// {"method":"join","params":{"server":"1.2.3.4:7000","room":"客厅","alias":"客厅 PC"}}
/// {"method":"leave"}
/// {"method":"devices"}
/// {"method":"set_alias","params":{"alias":"书房"}}
/// {"method":"forward","params":{"listen":"0.0.0.0:9000","peer":"node.abcd","target":"127.0.0.1:3389"}}
/// {"method":"forward_list"}
/// {"method":"forward_remove","params":{"listen":"0.0.0.0:9000"}}
/// {"method":"subscribe"}
/// ```
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Request {
    /// 查守护进程状态（返回 [`Status`]）。
    Status,

    /// 加入网络。
    Join {
        /// 会合服务器地址（`host:port`）。
        server: String,
        /// 房间口令。
        room: String,
        /// 本机别名（守护进程会按 [`config::clamp_alias`] 的规则整理）。
        alias: String,
    },

    /// 离开网络。
    Leave,

    /// 查设备列表（返回 `Vec<Device>`）。
    ///
    /// **语义不变**：账号体系下，「有哪些设备」以**账号设备列表**为准
    /// （`GET /api/devices`），链路信息（直连 / 中继 / 虚拟 IP）由本地链路层给，
    /// 两者由守护进程合并。
    Devices,

    /// 登录账号（**自助注册 / 登录即绑定设备**）。
    ///
    /// 守护进程拿它去调 [`account::AccountClient`]：
    /// `GET /api/salt` → 算 `proof` → `POST /api/login`（或 `/api/register`），
    /// 然后把凭据写进 `<数据目录>/account.json`。
    Login {
        /// 用户名。
        username: String,
        /// 口令（**不上网**：只有 `proof` 上网）。
        password: String,
        /// 本机设备名（默认用本机别名）。
        device_name: String,
        /// 账号服务器地址（`https://host:port`）；`None` = 用默认服务器。
        server: Option<String>,
        /// 进哪个**共享网络**（`None` / 空串 = 账号自己的房间；共享网络要显式点名）。
        #[serde(default)]
        network_id: Option<String>,
    },

    /// 注册账号（**自助注册**：服务端建账号，登录即绑定本机设备）。
    ///
    /// 与 [`Request::Login`] 的区别只有一个：服务端**建**账号 vs **用**已有账号。
    Register {
        /// 用户名。
        username: String,
        /// 口令（**不上网**：上网的是 `derived` 与 `proof`）。
        password: String,
        /// 本机设备名（默认用本机别名）。
        device_name: String,
        /// 账号服务器地址（`https://host:port`）；`None` = 用默认服务器。
        server: Option<String>,
        /// 进哪个**共享网络**（`None` / 空串 = 账号自己的房间；共享网络要显式点名）。
        #[serde(default)]
        network_id: Option<String>,
    },

    /// 注销（令牌作废 + 删掉本地凭据）。
    Logout,

    /// 查账号信息（返回 [`AccountInfo`]）。
    Account,

    /// 改本机别名。
    SetAlias {
        /// 新别名。
        alias: String,
    },

    /// 改账号里**某台设备**的名字。
    RenameDevice {
        /// 设备 id（`node.…`）。
        id: String,
        /// 新名字。
        name: String,
    },

    /// 把账号里的**某台设备**移除（它的凭据立即作废）。
    RemoveDevice {
        /// 设备 id（`node.…`）。
        id: String,
    },

    /// 加一条端口转发。
    Forward {
        /// 本地监听地址。
        listen: SocketAddr,
        /// 对端节点 ID。
        peer: String,
        /// 对端目标地址。
        target: SocketAddr,
    },

    /// 列出所有端口转发（返回 `Vec<Forward>`）。
    ForwardList,

    /// 删一条端口转发（按监听地址）。
    ForwardRemove {
        /// 本地监听地址。
        listen: SocketAddr,
    },

    /// 查入站隧道的目标许可策略（返回 `{"policy": "loopback"}`）。
    ///
    /// **这是本机的安全设置**：房间里的对端能开隧道让本机去连目标地址，
    /// 默认只允许回环（见 [`crate::tunnel::TargetPolicy`]）。
    ForwardPolicy,

    /// 改入站隧道的目标许可策略。
    SetForwardPolicy {
        /// 策略写法：`loopback`（默认）/ `all` / `allow:10.0.0.0/8`。
        policy: String,
    },

    /// 订阅事件推送（之后守护进程会主动推 [`Response::Event`]）。
    Subscribe,

    /// 查防火墙入站放行的状态（**只查不改**）。
    FirewallStatus,

    /// 确保入站 UDP 被放行（必要时提权，会弹 UAC）。
    EnsureFirewall,

    /// 跑一遍诊断（返回 [`DoctorReport`]）。
    Doctor,

    /// 打一个支持包（zip）：体检报告 + 设备 + 状态 + 配置 + 日志。
    ///
    /// `out` 给了就写那儿（目录 → 放进去；文件 → 直接写那儿），
    /// 不给就写到 `<数据目录>/support/` 下。**包里已脱敏**。
    SupportBundle {
        /// 输出路径（目录或文件都行）。
        out: Option<String>,
    },

    /// 测速：量到某个对端的链路有多快。
    ///
    /// 返回 [`SpeedTestResult`]。
    SpeedTest {
        /// 对端节点 ID。
        peer: String,
        /// 发多少字节测（不给就用默认值）。
        bytes: Option<u64>,
    },

    /// 列出我加入的**共享网络**。
    Networks,
    /// 创建一个共享网络。
    CreateNetwork {
        /// 网络名。
        name: String,
    },
    /// 用**加入口令**加入一个共享网络。
    JoinNetwork {
        /// 加入口令。
        join_key: String,
    },
    /// 退出（或解散）一个共享网络。
    LeaveNetwork {
        /// 网络 ID。
        network_id: String,
    },
    /// 切换到另一个共享网络（**不用密码**：设备凭据已经存着了）。
    SwitchNetwork {
        /// 网络 ID。
        network_id: String,
    },
    /// **切回账号自己的房间**（退出共享网络，回到「同账号设备都在这里」那张网）。
    ///
    /// 共享网络是给「多个人一起用」准备的额外空间；
    /// 账号自己的房间是**默认**（登录就在这里），随时能切回来。
    SwitchToPersonalRoom,

    /// 把 mesh 里的**名字**解析成虚拟 IP。
    ///
    /// 返回 `{ name, ip }`（`ip` 解析不到时是 `null`）。
    Resolve {
        /// 要解析的名字（别名 / 节点 ID，带不带 `.meshlink` 都行）。
        name: String,
    },

    /// 服务管理（装 / 启 / 停 / 状态）。
    ///
    /// **特权在守护进程这边**：CLI 只转发，systemd / launchd / SCM 的实际操作
    /// 由守护进程以特权身份执行（守护进程跑在 root / SYSTEM 身份下，
    /// 普通用户自己跑不起 systemd）。
    Service {
        /// 要做的动作。
        action: ServiceAction,
        /// 装服务时：把守护进程二进制复制到平台约定的安装目录。
        ///
        /// 不给（`false`）时服务直接指向当前这个可执行文件 ——
        /// 开发模式用这个（别把 debug 二进制拷进 `/usr/bin`）。
        #[serde(default)]
        copy: bool,
    },

    /// **登记桌面被控宿主**（桌面端在用户会话里跑，能抓屏）。
    ///
    /// 只有本机的桌面端能调（令牌边界与 NDJSON API 相同）；
    /// **Web 控制台会显式拒绝这个方法**（浏览器没有桌面宿主）。
    DesktopHostRegister {
        /// 宿主的能力（编码器、显示器数量、采集方式）。
        caps: DesktopHostCaps,
        /// 桌面端自己的可执行文件路径 —— 宿主**非正常消失**（崩溃）时守护进程据此把它拉起来。
        ///
        /// 只有与守护进程装在一起的那份（安装包里的）才会被拉起，见
        /// `meshlink-daemon` 的 `desktop::relaunch`。
        #[serde(default)]
        exe_path: Option<String>,
    },

    /// **桌面端主动退出**前调一次：告诉守护进程「这次是我自己走的」，
    /// 守护进程就不要再把它拉起来了（崩溃才拉）。
    DesktopHostUnregister,

    /// **开一个串流远程桌面会话**（主控端 → 对端）。
    ///
    /// **立即返回**（不等握手）：握手结果通过 `ApiEvent::Desktop` 推。
    DesktopSessionOpen {
        /// 对端节点 ID。
        peer: String,
        /// 想要的最大宽度（0 = 不限制）。
        #[serde(default)]
        max_w: u32,
        /// 想要的最大高度（0 = 不限制）。
        #[serde(default)]
        max_h: u32,
        /// 想要的最大帧率（0 = 默认 30）。
        #[serde(default)]
        max_fps: u32,
        /// 想要的码率（千比特每秒；0 = 被控端按尺寸算）。
        #[serde(default)]
        bitrate_kbps: u32,
        /// 要不要发送输入事件。
        #[serde(default)]
        controls: bool,
        /// 选中的显示器序号。
        #[serde(default)]
        monitor: Option<u32>,
        /// **主控端的能力位**（`desktop::frame::caps`）。
        ///
        /// 被控端据此决定能不能给它发新帧类型（`SetDisplay` 等）。
        #[serde(default)]
        caps: u32,
        /// 想要硬编码（被控端没有就回落软编，`HelloAck.encoder` 里说明实际用的）。
        #[serde(default)]
        prefer_hw: bool,
        /// 分辨率策略：`follow_viewer` / `follow_host` / `custom`。
        #[serde(default)]
        scale_mode: String,
        /// 主控端**视频内容区**的像素宽（`follow_viewer` 时用）。
        #[serde(default)]
        viewer_w: u32,
        /// 主控端**视频内容区**的像素高（`follow_viewer` 时用）。
        #[serde(default)]
        viewer_h: u32,
    },

    /// **送一批输入事件**给被控端。
    DesktopSessionInput {
        /// 会话 ID。
        session_id: String,
        /// 事件列表（一次不超过 64 条）。
        events: Vec<DesktopInputEvent>,
    },

    /// **请求一个关键帧**（画面花屏 / 解码出错时）。
    DesktopSessionKeyframe {
        /// 会话 ID。
        session_id: String,
    },

    /// **上报接收情况**（驱动被控端调码率）。
    DesktopSessionFeedback {
        /// 会话 ID。
        session_id: String,
        /// 累计收到的帧数。
        recv_frames: u32,
        /// 累计丢掉的帧数。
        lost_frames: u32,
        /// 本周期解码一帧的耗时（毫秒）。
        dec_ms: u32,
        /// 本周期解码队列的延迟（毫秒）。
        queue_ms: u32,
        /// 往返延迟（微秒；0 = 没测到）。
        ///
        /// **可选** —— 老客户端不发这个字段，按 0 处理。
        #[serde(default)]
        rtt_us: u32,
        /// 往返延迟的抖动（微秒；0 = 没测到）。
        #[serde(default)]
        jitter_us: u32,
    },

    /// **改会话的分辨率 / 帧率 / 码率**（会话中切换，不重建会话）。
    DesktopSessionDisplay {
        /// 会话 ID。
        session_id: String,
        /// 分辨率策略：`follow_viewer` / `follow_host` / `custom`。
        scale_mode: String,
        /// 目标宽度（`custom` 时用）。
        w: u32,
        /// 目标高度（`custom` 时用）。
        h: u32,
        /// 目标帧率。
        fps: u32,
        /// 目标码率（千比特每秒；0 = 自动算）。
        bitrate_kbps: u32,
    },

    /// **改被控端显示器的真实显示模式**（或恢复原状）。
    DesktopSessionDisplayMode {
        /// 会话 ID。
        session_id: String,
        /// 目标宽度（`restore` 时忽略）。
        w: u32,
        /// 目标高度（`restore` 时忽略）。
        h: u32,
        /// 目标刷新率（`restore` 时忽略）。
        fps: u32,
        /// 只恢复原状。
        #[serde(default)]
        restore: bool,
    },

    /// **关掉一个会话**。
    DesktopSessionClose {
        /// 会话 ID。
        session_id: String,
    },

    /// **发起一次延迟探测**（Ping / Pong）。
    ///
    /// 守护进程给对端发一帧 `Ping`，对端回 `Pong`；守护进程算出往返延迟
    /// （毫秒）后推给界面（会话视图 + 延迟事件）。
    ///
    /// **能力位门控**：对端没声明 `LATENCY_PROBE` 时直接报错 ——
    /// 老对端收到不认识的帧类型会**直接拆掉会话**。
    DesktopSessionPing {
        /// 会话 ID。
        session_id: String,
    },

    /// **查本机的串流状态**（能不能被控、有几个会话）。
    DesktopStatus,
}

/// 服务管理动作（装 / 启 / 停 / 状态）。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServiceAction {
    /// 装服务（并启动）。
    Install,
    /// 卸服务。
    Uninstall,
    /// 启动。
    Start,
    /// 停止。
    Stop,
    /// 重启（升级后换二进制用）。
    Restart,
    /// 查状态。
    Status,
}

/// 服务状态（回给客户端）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ServiceStatus {
    /// `running` / `stopped` / `not_installed` / `unknown`。
    pub state: String,
    /// 这个平台支不支持服务托管（Windows / Linux / macOS 为真）。
    pub supported: bool,
    /// 一句给人看的说明。
    pub message: String,
}

/// 测速的结果。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SpeedTestResult {
    /// 对端节点 ID。
    pub peer: String,
    /// 实际发出的字节数。
    pub bytes: u64,
    /// 花了多久（毫秒）。
    pub elapsed_ms: u64,
    /// 吞吐（Mbps，十进制）。
    pub mbps: f64,
    /// 走的是哪条路径（直连 / 中继）。
    pub path: Option<String>,
}

// ------------------------------------------------------------------ //
// 串流远程桌面
// ------------------------------------------------------------------ //

/// 被控宿主的编码能力（桌面端登记时报给守护进程）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct DesktopHostCaps {
    /// 编码器标识（本期 `openh264`）。
    pub encoder: String,
    /// 显示器数量。
    pub monitors: u32,
    /// 采集方式（`dxgi` / `xshm` / `pipewire` / `screencapturekit`）。
    pub capture: String,
    /// 桌面端自己所在的**会话 ID**（`ProcessIdToSessionId`）。
    ///
    /// 安全桌面 helper 必须起在这个会话里 —— **不能用
    /// `WTSGetActiveConsoleSessionId()`**：快速用户切换时两者不是同一个。
    #[serde(default)]
    pub session_id: u32,
    /// **能力位**（`desktop::frame::caps`）。
    ///
    /// `0` = 一期对端 —— 主控端不能发新帧类型给它。
    #[serde(default)]
    pub caps: u32,
}

/// 主控端送来的一个输入事件（wire 格式）。
/// **与协议里的二进制格式不是同一个类型**：那个在
/// [`crate::desktop::frame::InputEvent`]，这里走的是 JSON
/// （本地 API 是 JSON 通道，转成二进制由客户端做）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct DesktopInputEvent {
    /// `move` / `button` / `wheel` / `key` / `text`。
    pub kind: String,
    /// 鼠标横坐标（以被控屏幕分辨率为准）。
    pub x: u16,
    /// 鼠标纵坐标。
    pub y: u16,
    /// 按键号（0=左 1=中 2=右 3=滚轮上 4=滚轮下）。
    pub button: u8,
    /// 按下还是抬起。
    pub down: bool,
    /// 滚轮横向位移。
    pub dx: i16,
    /// 滚轮纵向位移。
    pub dy: i16,
    /// 语义键码（权威）。
    pub vk: u16,
    /// 物理扫描码（给 Windows 原生注入用）。
    pub scancode: u16,
    /// 文本内容。
    pub text: String,
}

/// 接收端上报的反馈（wire 格式）。
///
/// `recv_frames` / `lost_frames` 是**累计值**（接收端自己算增量）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct DesktopSessionFeedback {
    /// 会话 ID。
    pub session_id: String,
    /// 累计收到的帧数。
    pub recv_frames: u32,
    /// 累计丢掉的帧数。
    pub lost_frames: u32,
    /// 本周期解码一帧的耗时（毫秒）。
    pub dec_ms: u32,
    /// 本周期解码队列的延迟（毫秒）。
    pub queue_ms: u32,
    /// 往返延迟（微秒；0 = 没测到）。
    #[serde(default)]
    pub rtt_us: u32,
    /// 往返延迟的抖动（微秒；0 = 没测到）。
    #[serde(default)]
    pub jitter_us: u32,
}

/// 一个串流会话的对外视图（推给前端）。
///
/// **不能派生 `Eq`**：里面有 `rtt_ms: Option<f32>`，而 `f32` 不满足全序
/// （`NaN != NaN`）。连带 `DesktopStatusView` / `ApiEvent` / `EventSnapshot`
/// 也都去掉了 `Eq`（它们装着这个结构体）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct DesktopSessionView {
    /// 会话 ID（本机生成）。
    pub session_id: String,
    /// 对端节点 ID。
    pub peer: String,
    /// `host`（被控）/ `viewer`（主控）。
    pub role: String,
    /// `connecting` / `open` / `closed`。
    pub state: String,
    /// 结束原因（`closed` 时有）。
    pub reason: Option<String>,
    /// 实际宽度。
    pub w: Option<u32>,
    /// 实际高度。
    pub h: Option<u32>,
    /// 实际帧率。
    pub fps: Option<u32>,
    /// 被控端的显示器列表（握手时拿到）。
    #[serde(default)]
    pub monitors: Vec<crate::desktop::negotiate::MonitorInfo>,
    /// **往返延迟**（毫秒）；还没测出来时是 `null`。
    ///
    /// 测法是 Ping / Pong：主控端发一帧 `Ping`，对端回 `Pong`，
    /// 守护进程用两者的时刻差算出往返时间。
    ///
    /// **为什么用 `f32`**：毫秒级的小数（`12.3`）比整数更有参考价值
    /// （阶段 C 的自适应画质要按它分档）。
    #[serde(default)]
    pub rtt_ms: Option<f32>,
    /// **被控端上报的运行统计**（会话信息面板）。
    ///
    /// **只有对方声明了 `HOST_STATS` 能力位才有值** ——
    /// 否则老对端一个字节都不会多发。
    #[serde(default)]
    pub host_stats: Option<DesktopHostStats>,
    /// **实测帧率**（主控端数自己收到的帧算出来的）。
    ///
    /// 与协商的 `fps`（目标值）不同：这一栏反映**实际**跑到多少。
    #[serde(default)]
    pub fps_actual: Option<f32>,
    /// **实测带宽**（千比特每秒；主控端数自己收到的字节算出来的）。
    #[serde(default)]
    pub bitrate_kbps_actual: Option<f32>,
    /// **丢包率**（百分比，0~100）。
    ///
    /// **怎么算的**：视频帧带序号（被控端每编出一帧就 +1），
    /// 主控端发现序号不连续 ⇒ 中间那些帧没到 ⇒ 丢包。
    ///
    /// **为什么不用「解码器丢掉的帧」**：那是**主控端自己**解码不过来，
    /// 与链路无关 —— 两者混在一起会把「解码器吃力」误报成「网络丢包」。
    #[serde(default)]
    pub loss_percent: Option<f32>,
    /// **帧延时**（毫秒）：采集 → 显示的端到端延迟。
    ///
    /// **怎么算的**：视频帧带采集时间戳（被控端时钟），
    /// 而 Ping / Pong 会带回被控端的时刻 ⇒ 可以估出**两端时钟偏移**
    /// （NTP 那套：`偏移 ≈ t2 - (t1 + t4) / 2`）⇒
    /// 把采集时刻换算到主控端时钟，再与收到帧的时刻相减。
    ///
    /// 这是会话信息面板上的「帧延时」那一栏。
    #[serde(default)]
    pub frame_delay_ms: Option<f32>,
}

/// 被控端上报的运行统计（会话信息面板）。
///
/// **与协议层的 [`crate::desktop::frame::HostStats`] 一一对应**，
/// 区别只是这里用 JSON（本地 API 是 JSON 通道）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct DesktopHostStats {
    /// 被控端的操作系统（如「Windows 11 64-bit」）。
    pub os: String,
    /// 被控端桌面端的版本。
    pub version: String,
    /// 采集方式（`DXGI` / `GDI` / …）。
    pub capture: String,
    /// 实际使用的编码器（如 `hw-mft:intel` / `openh264`）。
    pub encoder: String,
    /// 视频编码格式（本期只有 `H.264`）。
    pub codec: String,
    /// 编码分辨率的宽。
    pub width: u32,
    /// 编码分辨率的高。
    pub height: u32,
    /// 目标帧率。
    pub fps: u32,
    /// 实际码率（千比特每秒）。
    pub bitrate_kbps: u32,
    /// 被控端累计写出去的帧数。
    pub frames_sent: u64,
    /// 被控端累计写出去的字节数。
    pub bytes_sent: u64,
    /// 被控端累计丢掉的帧数。
    pub frames_dropped: u64,
    /// 抓屏耗时（毫秒）。
    pub capture_ms: f32,
    /// 色彩转换耗时（毫秒）。
    pub convert_ms: f32,
    /// 编码耗时（毫秒）。
    pub encode_ms: f32,
}

/// 本机的串流状态（`DesktopStatus` 的返回）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct DesktopStatusView {
    /// 本机有没有被控宿主（桌面端开着）。
    pub host: bool,
    /// 宿主的能力（没宿主时是 `null`）。
    pub host_caps: Option<DesktopHostCaps>,
    /// 当前的会话列表。
    pub sessions: Vec<DesktopSessionView>,
}

// ------------------------------------------------------------------ //
// 诊断
// ------------------------------------------------------------------ //

/// 支持包（zip）的导出结果。
///
/// 与界面层的 `SupportBundle` 逐字对应（`packages/ui/src/api/types.ts`）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SupportBundle {
    /// 写出来的文件路径。
    pub path: String,
    /// 包里的文件清单（相对路径）。
    pub files: Vec<String>,
}

/// 一项诊断的结论。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DoctorStatus {
    /// 正常。
    Ok,
    /// 能用，但有隐患（例：入站 UDP 没放行，只能走中继）。
    Warn,
    /// 有问题，要处理。
    Fail,
    /// 这一项没法查（平台不支持 / 环境不具备）。
    Skip,
}

/// 一项诊断结果。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct DoctorCheck {
    /// 检查项的名字（如「虚拟网卡」）。
    pub name: String,
    /// 结论。
    pub status: DoctorStatus,
    /// 说明（给人看的，一句话说清现状）。
    pub detail: String,
    /// 建议动作（没有就空）。
    #[serde(default)]
    pub hint: Option<String>,
}

/// 诊断报告。
///
/// **一次跑完、逐项给结论**：用户问「为什么连不通」时，
/// 与其让人猜，不如给一份带建议的报告。
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct DoctorReport {
    /// 各项检查（按检查顺序）。
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    /// 记一项检查。
    pub fn push(&mut self, name: &str, status: DoctorStatus, detail: impl Into<String>) {
        self.checks.push(DoctorCheck {
            name: name.to_string(),
            status,
            detail: detail.into(),
            hint: None,
        });
    }

    /// 记一项检查，**带建议**。
    pub fn push_with_hint(
        &mut self,
        name: &str,
        status: DoctorStatus,
        detail: impl Into<String>,
        hint: impl Into<String>,
    ) {
        self.checks.push(DoctorCheck {
            name: name.to_string(),
            status,
            detail: detail.into(),
            hint: Some(hint.into()),
        });
    }

    /// 有没有「失败」项。
    pub fn has_failure(&self) -> bool {
        self.checks
            .iter()
            .any(|check| check.status == DoctorStatus::Fail)
    }
}

// ------------------------------------------------------------------ //
// 事件
// ------------------------------------------------------------------ //

/// 事件（守护进程 → 客户端）。
///
/// JSON 形状与前端 `types.ts` 的 `ApiEvent` 逐字一致：
///
/// ```text
/// {"type":"devices","devices":[...]}
/// {"type":"status","status":{...}}
/// ```
///
/// 注意这里**不能**直接用 `#[serde(tag = "type")]` 的内部标记：
/// `Devices(Vec<Device>)` 是「装着序列的 newtype 变体」，serde 的内部标记不支持它；
/// 而且 [`Response::Event`] 也用内部标记的话，外层的 `"type":"event"`
/// 会被内层的 `"type":"devices"` 顶掉。所以这里手写序列化。
// `Status` 带了账号信息后比 `Vec<Device>` 大不少（clippy 的 large_enum_variant）。
// **不能 box**：这两个类型的 JSON 形状与前端 `types.ts` 逐字对齐，
// Rust 侧的形状也要跟着保持（守护进程/desktop 端按变体匹配）。
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum ApiEvent {
    /// 设备列表变了。
    Devices(Vec<Device>),
    /// 守护进程状态变了。
    Status(Status),
    /// 串流会话列表变了。
    ///
    /// **推的是整份列表**（与设备列表 / 状态一个口径）——
    /// `watch` 通道只留最新一份，边缘事件会被覆盖掉。
    Desktop(Vec<DesktopSessionView>),
    /// **串流会话的往返延迟变了**（毫秒）。
    ///
    /// 线格式：`{"type":"desktop_latency","session_id":"...","rtt_ms":12.3}`。
    ///
    /// **为什么单独一个变体**：延迟是**边沿事件**（每次探测报一次），
    /// 而 `Desktop` 是**状态**（推最新的一份就够）。两者口径不同，
    /// 混在一起会让订阅方分不清「这次是列表变了」还是「这次只是延迟变了」。
    DesktopLatency {
        /// 会话 ID。
        session_id: String,
        /// 往返延迟（毫秒）。
        rtt_ms: f32,
    },
}

impl Serialize for ApiEvent {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        // **字段个数按变体给**（只是给序列化器一个提示，但别写错）。
        let mut map = match self {
            ApiEvent::Devices(_) | ApiEvent::Status(_) | ApiEvent::Desktop(_) => {
                serializer.serialize_map(Some(2))?
            }
            ApiEvent::DesktopLatency { .. } => serializer.serialize_map(Some(3))?,
        };
        match self {
            ApiEvent::Devices(devices) => {
                map.serialize_entry("type", "devices")?;
                map.serialize_entry("devices", devices)?;
            }
            ApiEvent::Status(status) => {
                map.serialize_entry("type", "status")?;
                map.serialize_entry("status", status)?;
            }
            ApiEvent::Desktop(sessions) => {
                map.serialize_entry("type", "desktop")?;
                map.serialize_entry("sessions", sessions)?;
            }
            ApiEvent::DesktopLatency { session_id, rtt_ms } => {
                map.serialize_entry("type", "desktop_latency")?;
                map.serialize_entry("session_id", session_id)?;
                map.serialize_entry("rtt_ms", rtt_ms)?;
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for ApiEvent {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        /// 与 [`ApiEvent`] 等价的内部标记形式（只用于反序列化）。
        #[allow(clippy::large_enum_variant)]
        #[derive(Deserialize)]
        #[serde(tag = "type")]
        enum Repr {
            #[serde(rename = "devices")]
            Devices {
                /// 设备列表。
                devices: Vec<Device>,
            },
            #[serde(rename = "status")]
            Status {
                /// 守护进程状态。
                status: Status,
            },
            #[serde(rename = "desktop")]
            Desktop {
                /// 串流会话列表。
                sessions: Vec<DesktopSessionView>,
            },
            #[serde(rename = "desktop_latency")]
            DesktopLatency {
                /// 会话 ID。
                session_id: String,
                /// 往返延迟（毫秒）。
                rtt_ms: f32,
            },
        }

        Ok(match Repr::deserialize(deserializer)? {
            Repr::Devices { devices } => ApiEvent::Devices(devices),
            Repr::Status { status } => ApiEvent::Status(status),
            Repr::Desktop { sessions } => ApiEvent::Desktop(sessions),
            Repr::DesktopLatency { session_id, rtt_ms } => {
                ApiEvent::DesktopLatency { session_id, rtt_ms }
            }
        })
    }
}

/// 事件快照：设备列表 + 状态（各自带版本号）。
///
/// **为什么要做成「一份快照」而不是两个事件槽**：
/// 守护进程原来用一个 `watch` 通道推事件，而 `watch` 只保留**最新一条**。
/// 设备列表与状态是紧挨着发布的 —— 后者会把前者覆盖掉，
/// 订阅方常常只收到状态，设备列表从此不再更新。
///
/// 那个 bug 的表现是：界面上的设备**一直显示离线**，但实际上链路是通的
/// （能 ping 通虚拟 IP）。真机日志实测：订阅近 3 分钟只收到 7 条状态事件、
/// 0 条设备列表事件。
///
/// 现在一次发布的是**一份快照**（两样都在里面），订阅方按版本号判断
/// 哪一样变了，再拆成「设备列表事件」「状态事件」推出去 ——
/// 一次发布最多推两条，谁都不会丢。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EventSnapshot {
    /// 设备列表（最新的一份）。
    pub devices: Vec<Device>,
    /// 设备列表的版本号（变了才推设备列表事件；`0` = 还没发布过）。
    pub devices_version: u64,
    /// 守护进程状态（最新的一份）。
    pub status: Status,
    /// 状态的版本号（变了才推状态事件；`0` = 还没发布过）。
    pub status_version: u64,
    /// 串流会话列表（最新的一份）。
    pub sessions: Vec<DesktopSessionView>,
    /// 会话列表的版本号（变了才推桌面事件；`0` = 还没发布过）。
    pub desktop_version: u64,
    /// **最近一次测到的往返延迟**（会话 ID + 毫秒）。
    ///
    /// **为什么单独一个槽**：会话列表是**状态**（推最新的一份就够），
    /// 延迟是**边沿事件**（每次探测报一次）。混在一起的话，
    /// 订阅方只能靠比对数字才知道「延迟变了」。
    ///
    /// **为什么一直带着**：事件快照只有一个槽位（`watch` 只留最新一份）——
    /// 样本要是在发布的那一刻才带上，下一次发布就会把它顶掉，订阅方可能
    /// 根本没看到。订阅方按**值**去重（同一个值不重复推）。
    pub latency: Option<LatencySample>,
}

/// 一次延迟探测的结果。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LatencySample {
    /// 会话 ID。
    pub session_id: String,
    /// 往返延迟（毫秒）。
    pub rtt_ms: f32,
}

// ------------------------------------------------------------------ //
// 工具
// ------------------------------------------------------------------ //

/// **标准 base64** 编码（字母表 `A–Z a–z 0–9 + /`，**带 `=` 填充**）。
///
/// **为什么放在这里**：桌面端 / 安卓端要把光标图案的 RGBA 像素塞进 JSON
/// （32×32 的光标是 4 KB 原始像素，序列化成 JSON 数组会有几万个数字），
/// 所以要 base64。那两个工程不引第三方依赖，而本 crate 已经依赖
/// `base64` crate（会合协议用它编别名），所以在这里编好给它们用。
///
/// **注意**：会合协议用的是 **base64url（无填充）**，与这里的**标准 base64**
/// 不是一回事 —— 前端 `atob` 只能解标准 base64。
pub fn base64_encode(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(data)
}

// ------------------------------------------------------------------ //
// 响应
// ------------------------------------------------------------------ //

/// 响应（守护进程 → 客户端）。
///
/// JSON 形状与前端 `types.ts` 的 `ApiResponse` 逐字一致：
///
/// ```text
/// {"type":"ok","result":{...}}
/// {"type":"err","code":"not_joined","message":"还没有加入网络"}
/// {"type":"event","result":{"type":"devices","devices":[...]}}
/// ```
// 同 [`ApiEvent`]：JSON 形状不能改，就不 box。
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum Response {
    /// 成功。`result` 是业务结果（对象或数组）。
    Ok {
        /// 业务结果。
        result: serde_json::Value,
    },
    /// 失败。
    Err {
        /// 错误码。
        code: String,
        /// 错误描述。
        message: String,
    },
    /// 事件推送。
    Event(ApiEvent),
}

impl Serialize for Response {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(3))?;
        match self {
            Response::Ok { result } => {
                map.serialize_entry("type", "ok")?;
                map.serialize_entry("result", result)?;
            }
            Response::Err { code, message } => {
                map.serialize_entry("type", "err")?;
                map.serialize_entry("code", code)?;
                map.serialize_entry("message", message)?;
            }
            Response::Event(event) => {
                map.serialize_entry("type", "event")?;
                map.serialize_entry("result", event)?;
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Response {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        /// 与 [`Response`] 等价的内部标记形式（只用于反序列化）。
        #[allow(clippy::large_enum_variant)]
        #[derive(Deserialize)]
        #[serde(tag = "type")]
        enum Repr {
            #[serde(rename = "ok")]
            Ok {
                /// 业务结果。
                result: serde_json::Value,
            },
            #[serde(rename = "err")]
            Err {
                /// 错误码。
                code: String,
                /// 错误描述。
                message: String,
            },
            #[serde(rename = "event")]
            Event {
                /// 事件内容。
                result: ApiEvent,
            },
        }

        Ok(match Repr::deserialize(deserializer)? {
            Repr::Ok { result } => Response::Ok { result },
            Repr::Err { code, message } => Response::Err { code, message },
            Repr::Event { result } => Response::Event(result),
        })
    }
}

// ------------------------------------------------------------------ //
// 业务载荷
// ------------------------------------------------------------------ //

/// 设备（组网中的一台机器）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// 节点 ID（`node.<16 hex>`）。
    pub id: String,
    /// 别名。
    pub alias: String,
    /// 虚拟 IP（`100.66.0.0/16`），没有就是 `null`。
    pub vip: Option<Ipv4Addr>,
    /// 是否在线。
    pub online: bool,
    /// 链路路径：`direct` / `relay` / `connecting`，没有链路时是 `null`。
    pub path: Option<String>,
    /// 直连走的是哪一族的地址：`ipv4` / `ipv6`，**只有直连才有**。
    ///
    /// 中继路径没有「地址族」这回事（走的是中继服务器，跟两族都无关），
    /// 所以不是直连时是 `null`。
    #[serde(default)]
    pub path_family: Option<String>,
    /// 是否是本机。
    pub is_self: bool,
    /// 往返延迟（毫秒）；没有样本时是 `null`。
    ///
    /// **这是链路的延迟**（QUIC 估的平滑 RTT），不是对端应用的延迟 ——
    /// 它反映「路径好不好」，不反映「对端的服务忙不忙」。
    #[serde(default)]
    pub rtt_ms: Option<u64>,
    /// 这条链路上累计发出的字节数。
    #[serde(default)]
    pub tx_bytes: u64,
    /// 这条链路上累计收到的字节数。
    #[serde(default)]
    pub rx_bytes: u64,
}

/// TUN 网卡状态。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TunStatus {
    /// 网卡名。
    pub iface: String,
    /// 网卡地址。
    pub addr: Ipv4Addr,
    /// MTU。
    pub mtu: usize,
}

/// 防火墙入站放行的状态（给界面看的）。
///
/// **为什么要报出来**：入站 UDP 被拦的话症状很隐蔽
/// （「双方都发了几千个探测包，收到对端探测 0 次」，打不通直连、只能走中继）。
/// 状态里明明白白写着「没放行」，用户一眼就知道该干什么。
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct FirewallInfo {
    /// 策略：`auto` / `on` / `off`。
    pub mode: String,
    /// 这一轮有没有真的去放行（`off` 或者非 Windows 就是没有）。
    pub configured: bool,
    /// 系统里现在真的有入站 UDP 放行规则吗（`null` = 还没查）。
    pub allowed: Option<bool>,
    /// 失败时的说明（成功是 `null`）。
    pub error: Option<String>,
    /// 平台相关的说明（例如「非 Windows 平台未配置入站放行」）。
    pub note: Option<String>,
}

/// 守护进程状态。
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// 是否已加入网络。
    pub joined: bool,
    /// 网络名（房间），没加入时是 `null`。
    pub room: Option<String>,
    /// 本机节点 ID。
    pub node_id: String,
    /// 本机别名。
    pub alias: String,
    /// 本机虚拟 IP，`null` 表示没建网卡。
    pub vip: Option<Ipv4Addr>,
    /// 公网映射地址，`null` 表示没打洞。
    pub public: Option<SocketAddr>,
    /// TUN 网卡状态，`null` 表示没建网卡。
    pub tun: Option<TunStatus>,
    /// 冲突描述（例如虚拟网段被别的软件占了），没有就是 `null`。
    pub conflict: Option<String>,
    /// 守护进程版本。
    pub version: String,
    /// 是否已登录账号。
    #[serde(default)]
    pub logged_in: bool,
    /// 账号信息，没登录时是 `null`。
    #[serde(default)]
    pub account: Option<AccountInfo>,
    /// 防火墙入站放行的状态（没查过就是 `null`）。
    ///
    /// **为什么要它在状态里**：入站 UDP 被拦的话，症状是「打不通直连、
    /// 只能走中继」（延迟高），光看界面完全看不出来。
    #[serde(default)]
    pub firewall: Option<FirewallInfo>,
    /// 本机**连上会合服务器了吗**。
    ///
    /// `null` = 还没开始入网（无从判断）；`true`/`false` = 连上了 / 没连上。
    ///
    /// **为什么要它在状态里**：设备列表空着的时候，本机是「没入网」
    /// 还是「入网了但连不上服务端」，光看界面分不出来 ——
    /// 而这两种的处理完全不同（前者去登录，后者查网络/服务器）。
    #[serde(default)]
    pub server_connected: Option<bool>,
    /// **入网被服务器拒绝的原因**（没被拒过就是 `null`）。
    ///
    /// 「这台设备一直离线」最难查的一种：房间密钥过期时客户端会一直重试，
    /// 从不报错 —— 界面上只显示「离线」，没人猜得到要重新登录。
    /// 把原因放进状态里，界面就能直接提示。
    #[serde(default)]
    pub join_rejected: Option<String>,
    /// 当前所在的共享网络（`net.` 开头）；没有就是账号自己的房间。
    #[serde(default)]
    pub network_id: Option<String>,
}

// ------------------------------------------------------------------ //
// 跨进程错误载荷
// ------------------------------------------------------------------ //

/// 错误种类（与前端 `types.ts` 的 `BridgeErrorKind` 对齐）。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BridgeErrorKind {
    /// 守护进程没在跑。
    DaemonDown,
    /// 需要管理员权限。
    NeedsAdmin,
    /// 还没加入网络。
    NotJoined,
    /// 其它 API 错误。
    Api,
}

/// 跨进程边界传递的错误载荷。
///
/// 前端 `types.ts` 的 `BridgeError` 就是这个形状：
/// `{"kind":"daemon_down","message":"..."}`。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BridgeError {
    /// 错误种类。
    pub kind: BridgeErrorKind,
    /// 错误描述（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl BridgeError {
    /// 造一个错误载荷。
    pub fn new(kind: BridgeErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: Some(message.into()),
        }
    }
}

// ------------------------------------------------------------------ //
// 常用入口的再导出
// ------------------------------------------------------------------ //

pub use account::{
    account_path, clear_account, derive_room_id, load_account, save_account, AccountClient,
    AccountDevice, AccountDeviceView, AccountError, AccountFile, AccountInfo, AccountSession,
};
pub use config::{
    api_token, clamp_alias, default_server, find_api_token, find_node_id, node_id, resolve_server,
    Config as NodeConfig, DEFAULT_SERVER,
};
pub use ndjson::{
    encode_line, read_line, read_line_buf, serve, serve_with_listener, ApiHandler, Client,
};
pub use paths::data_dir;

#[cfg(test)]
mod tests {
    use super::*;

    /// 服务请求的 JSON 形状（前端 / CLI 都按这个来）。
    #[test]
    fn 服务请求能反序列化() {
        let req: Request = serde_json::from_str(
            r#"{"method":"service","params":{"action":"install","copy":false}}"#,
        )
        .unwrap();
        assert_eq!(
            req,
            Request::Service {
                action: ServiceAction::Install,
                copy: false,
            }
        );
    }

    /// 开关不传时用默认值（老客户端不会带这两个字段）。
    #[test]
    fn 服务请求缺省不改动作() {
        let req: Request =
            serde_json::from_str(r#"{"method":"service","params":{"action":"status"}}"#).unwrap();
        assert_eq!(
            req,
            Request::Service {
                action: ServiceAction::Status,
                copy: false,
            }
        );
    }

    /// 动作名是小写（`install` / `uninstall` / `start` / `stop` / `restart` / `status`）。
    #[test]
    fn 服务动作序列化成小写() {
        let value = serde_json::to_value(Request::Service {
            action: ServiceAction::Start,
            copy: true,
        })
        .unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "method": "service",
                "params": {
                    "action": "start",
                    "copy": true
                }
            })
        );
    }

    /// 状态回给客户端的形状：`state` / `supported` / `message`。
    #[test]
    fn 服务状态的形状固定() {
        let status = ServiceStatus {
            state: "running".to_string(),
            supported: true,
            message: "服务已启动".to_string(),
        };
        let value = serde_json::to_value(status).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "state": "running",
                "supported": true,
                "message": "服务已启动"
            })
        );
    }

    /// 新请求变体的 wire 名要与前端的调用一致。
    #[test]
    fn 桌面请求的线格式() {
        let req = Request::DesktopSessionKeyframe {
            session_id: "s1".into(),
        };
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(json["method"], "desktop_session_keyframe");
        assert_eq!(json["params"]["session_id"], "s1");
    }

    /// 登记宿主的请求形状。
    #[test]
    fn 宿主登记请求的线格式() {
        let req = Request::DesktopHostRegister {
            caps: DesktopHostCaps {
                encoder: "openh264".into(),
                monitors: 2,
                capture: "dxgi".into(),
                session_id: 1,

                caps: 0,
            },
            exe_path: Some(r"C:\Program Files\meshlink\meshlink-desktop.exe".into()),
        };
        let mut json = serde_json::to_value(&req).unwrap();
        assert_eq!(json["method"], "desktop_host_register");
        assert_eq!(json["params"]["caps"]["encoder"], "openh264");
        assert_eq!(json["params"]["caps"]["monitors"], 2);
        assert!(json["params"]["exe_path"].is_string());
        // 老版本桌面端不带路径：解码时补成 `None`（不能因为少了这个字段就拒掉登记）。
        json["params"].as_object_mut().unwrap().remove("exe_path");
        let round: Request = serde_json::from_value(json).unwrap();
        assert!(matches!(
            round,
            Request::DesktopHostRegister { exe_path: None, .. }
        ));
        // 主动退出：没有参数。
        let quit = serde_json::to_value(Request::DesktopHostUnregister).unwrap();
        assert_eq!(quit["method"], "desktop_host_unregister");
    }

    /// 桌面事件要能被前端解析（推的是整份会话列表）。
    #[test]
    fn 桌面事件的线格式() {
        let event = ApiEvent::Desktop(vec![DesktopSessionView {
            session_id: "s1".into(),
            peer: "node.aaaa".into(),
            role: "host".into(),
            state: "closed".into(),
            reason: Some("peer_left".into()),
            w: None,
            h: None,
            fps: None,
            monitors: Vec::new(),
            rtt_ms: None,
            host_stats: None,
            fps_actual: None,
            bitrate_kbps_actual: None,
            loss_percent: None,
            frame_delay_ms: None,
        }]);
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "desktop");
        assert_eq!(json["sessions"][0]["reason"], "peer_left");
        let back: ApiEvent = serde_json::from_value(json).unwrap();
        assert_eq!(back, event);
    }

    /// **延迟事件的线格式**：前端按 `type` 分流。
    #[test]
    fn 延迟事件的线格式() {
        let event = ApiEvent::DesktopLatency {
            session_id: "s1".into(),
            rtt_ms: 12.5,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "desktop_latency");
        assert_eq!(json["session_id"], "s1");
        assert_eq!(json["rtt_ms"], 12.5);
        let back: ApiEvent = serde_json::from_value(json).unwrap();
        assert_eq!(back, event);
    }

    /// 延迟探测请求的 wire 名要与前端的调用一致。
    #[test]
    fn 延迟探测请求的线格式() {
        let req = Request::DesktopSessionPing {
            session_id: "s1".into(),
        };
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(json["method"], "desktop_session_ping");
        assert_eq!(json["params"]["session_id"], "s1");
    }

    /// 会话视图要带上往返延迟（毫秒，可带小数）。
    #[test]
    fn 会话视图带往返延迟() {
        let view = DesktopSessionView {
            session_id: "s1".into(),
            rtt_ms: Some(12.5),
            ..Default::default()
        };
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["rtt_ms"], 12.5);
        // 老版本不带这个字段 → 解码时补成 `None`（不能拒掉整份会话列表）。
        let mut json = json;
        json.as_object_mut().unwrap().remove("rtt_ms");
        let back: DesktopSessionView = serde_json::from_value(json).unwrap();
        assert_eq!(back.rtt_ms, None);
    }

    /// **标准 base64**（带填充）—— 前端用 `atob` 解。
    #[test]
    fn base64_是标准编码() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    /// 输入事件的 wire 形状。
    #[test]
    fn 输入事件的线格式() {
        let req = Request::DesktopSessionInput {
            session_id: "s1".into(),
            events: vec![DesktopInputEvent {
                kind: "key".into(),
                vk: 0x41,
                down: true,
                ..Default::default()
            }],
        };
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(json["method"], "desktop_session_input");
        assert_eq!(json["params"]["events"][0]["kind"], "key");
        assert_eq!(json["params"]["events"][0]["vk"], 0x41);
    }
}
