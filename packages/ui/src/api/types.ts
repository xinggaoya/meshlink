/**
 * 与后端（meshlink-core 本地 NDJSON API / Tauri 命令）保持一致的类型定义。
 *
 * 字段名即 JSON 字段名，改动必须与 Rust 侧同步：
 * - crates/meshlink-core/src/api/mod.rs（Device / Status / TunStatus）
 * - apps/desktop/src-tauri/src/commands.rs（Tauri 命令与事件）
 */

/** 设备（`Device`）。 */
export interface Device {
  /** 节点 ID。 */
  id: string
  /** 别名。 */
  alias: string
  /** 虚拟 IP（100.66.0.0/16）。 */
  vip: string | null
  /** 是否在线。 */
  online: boolean
  /** 链路路径：`direct` / `relay` / `connecting`，无链路时为 null。 */
  path: string | null
  /** 直连走的是哪一族的地址：`ipv4` / `ipv6`；只有直连才有。 */
  path_family?: string | null
  /** 是否为本机。 */
  is_self: boolean
  /** 往返延迟（毫秒）；没有样本时为 null。 */
  rtt_ms?: number | null
  /** 这条链路上累计发出的字节数。 */
  tx_bytes?: number
  /** 这条链路上累计收到的字节数。 */
  rx_bytes?: number
}

/** TUN 网卡状态（`TunStatus`）。 */
export interface TunStatus {
  /** 网卡名。 */
  iface: string
  /** 网卡地址。 */
  addr: string
  /** MTU。 */
  mtu: number
}

/**
 * 防火墙入站放行的状态（`FirewallInfo`）。
 *
 * **为什么要给界面看**：入站 UDP 被拦的话，症状是「打不通直连、只能走中继」
 * （延迟高），光看设备列表完全看不出来。
 */
export interface FirewallInfo {
  /** 策略：`auto` / `on` / `off`。 */
  mode: string
  /** 这一轮有没有真的去放行。 */
  configured: boolean
  /** 系统里现在真的有入站 UDP 放行规则吗（`null` = 还没查）。 */
  allowed: boolean | null
  /** 失败时的说明。 */
  error: string | null
  /** 平台相关的说明。 */
  note: string | null
}

/**
 * 账号（`Account`）。
 *
 * 账号是新的分组单位：账号下的设备互相可见，设备列表按账号呈现。
 */
export interface Account {
  /** 账号 ID。 */
  account_id: string
  /** 账号名。 */
  username: string
  /** 本机设备 ID。 */
  device_id: string
  /** 本机设备名。 */
  device_name: string
}

/**
 * 共享网络（`AccountNetwork`）。
 *
 * 一个网络可以有多个人加入，各人的设备在同一张网里互相可见。
 */
export interface AccountNetwork {
  /** 网络 ID（`net.` 开头）。 */
  id: string
  /** 网络名。 */
  name: string
  /** 我的角色：`owner`（创建者）或 `member`（成员）。 */
  role: string
  /** 成员数（人）。 */
  member_count: number
  /** 设备数（台）。 */
  device_count: number
  /** 加入口令（**所有成员都能看到** —— 靠口令进网络，不是靠权限）。 */
  join_key: string
  /** 房间密钥（派生组号用；别外传）。 */
  room_key: string
  /** 组号（派生出来的房间号）。 */
  room_id: string
}

/** 守护进程状态（`Status`）。 */
export interface Status {
  /** 是否已登录账号（没登录过时是 `false`）。 */
  logged_in: boolean
  /** 当前账号，没登录时是 `null`。 */
  account: Account | null
  /** 本机节点 ID。 */
  node_id: string
  /** 本机别名。 */
  alias: string
  /** 本机虚拟 IP。 */
  vip: string | null
  /** 公网映射地址。 */
  public: string | null
  /** TUN 网卡状态。 */
  tun: TunStatus | null
  /** 冲突描述（如虚拟网段被占用）。 */
  conflict: string | null
  /** 当前所在的共享网络（`net.` 开头）；没有就是账号自己的房间。 */
  network_id: string | null
  /**
   * 组网出错的描述。
   *
   * 守护进程组网失败时会**额外**塞这个字段（见
   * `crates/meshlink-daemon/src/app.rs`），平时不在响应里 —— 所以是可选的。
   */
  error?: string | null
  /** 守护进程版本。 */
  version: string
  /**
   * 防火墙入站放行的状态（没查过就是 `null`）。
   *
   * `allowed === false` 表示对端发来的探测包会被系统防火墙拦掉 →
   * 打不通直连（只能走中继，延迟高）。
   */
  firewall?: FirewallInfo | null
  /**
   * 入网被会合服务器拒绝的原因（没被拒过就是 `null`）。
   *
   * 最常见的是「房间密钥过期」（账号在服务器上被重建过）：
   * 客户端会一直重试但进不去房间，界面只显示「离线」——
   * 有这个字段就能直接提示「重新登录」。
   */
  join_rejected?: string | null
  /**
   * 本机**连上会合服务器了吗**。
   *
   * `null` = 还没入网（无从判断）；`false` = 入网了但连不上服务端
   * （网络断了、服务器不可达、房间密钥被拒）。
   */
  server_connected?: boolean | null
}

/**
 * 一条端口转发规则（`ForwardInfo`）。
 *
 * `listen` / `target` 在 Rust 侧是 `SocketAddr`，**必须是 `ip:port`**。
 */
export interface Forward {
  /** 本地监听地址（`ip:port`）。 */
  listen: string
  /** 对端节点 ID。 */
  peer: string
  /** 对端那台机器上的目标地址（`ip:port`）。 */
  target: string
  /** 建立时间（Unix 秒）。 */
  created: number
}

/**
 * 新建端口转发的入参。
 *
 * `listen` / `target` 在 Rust 侧是 `SocketAddr`，**必须是 `ip:port`**
 * （`"0.0.0.0:9000"`、`"127.0.0.1:3389"`），主机名不行。
 */
export interface ForwardInput {
  /** 本地监听地址（`ip:port`）。 */
  listen: string
  /** 对端节点 ID（设备列表里的 `Device.id`）。 */
  peer: string
  /** 对端那台机器上的目标地址（`ip:port`）。 */
  target: string
}

/**
 * 平台能力声明。
 *
 * **为什么要显式声明**：端口转发需要监听端口、跑转发器 ——
 * 桌面端有守护进程能做，安卓端没有。不声明的话界面只能靠「请求报错」
 * 才知道不支持，用户看到的是一句看不懂的报错。
 */
export interface BridgeCapabilities {
  /** 当前平台是否支持端口转发。 */
  portForwarding: boolean
  /** 当前平台是否支持诊断（逐项体检）。 */
  diagnostics?: boolean
  /** 当前平台是否支持导出支持包。 */
  supportBundle?: boolean
  /**
   * 当前平台是否支持串流远程桌面。
   *
   * * `view` —— 只能看（安卓 / Web 控制台）；
   * * `host` —— 只能被看；
   * * `both` —— 两者都行（桌面端）。
   *
   * **缺省 = 不支持**（界面据此隐藏入口）。
   */
  remoteDesktop?: 'view' | 'host' | 'both'
  /**
   * 当前平台是否支持自动更新。
   *
   * **缺省 = 不支持**（界面据此隐藏入口）—— Web 控制台就是不支持
   * （浏览器自己管更新，网页里的东西没法替用户装新版本）。
   */
  autoUpdate?: boolean
  /**
   * 当前平台是否支持开机自启。
   *
   * **缺省 = 不支持**（界面据此隐藏入口）—— 安卓与 Web 控制台都没有。
   */
  autostart?: boolean
}

/**
 * 更新信息（与 Rust 侧 `meshlink_core::updater::UpdateInfo` 逐字对应）。
 */
export interface UpdateInfo {
  /** 新版本号；`null` = 已是最新。 */
  version: string | null
  /** 更新说明。 */
  notes: string
  /** 安装包的文件名；`null` = 没有可用的包。 */
  file: string | null
  /** 安装包的大小（字节）。 */
  size: number
  /** 安装包是不是已经下载好（可以装了）。 */
  ready: boolean
}

/**
 * 下载进度（与 Rust 侧 `meshlink_core::updater::UpdateProgress` 逐字对应）。
 */
export interface UpdateProgress {
  /** 已下载的字节数。 */
  downloaded: number
  /** 总字节数（`0` = 服务器没说）。 */
  total: number
  /** 百分比（0-100）。 */
  percent: number
  /** 是不是已经下完（并且校验通过）。 */
  done: boolean
}

/**
 * 测速结果（与 Rust 侧 `api::SpeedTestResult` 逐字对应）。
 */
export interface SpeedTestResult {
  /** 对端节点 ID。 */
  peer: string
  /** 实际发出的字节数。 */
  bytes: number
  /** 花了多久（毫秒）。 */
  elapsed_ms: number
  /** 吞吐（Mbps，十进制）。 */
  mbps: number
  /** 走的哪条路径（`direct` / `relay`）。 */
  path: string | null
}

/**
 * 支持包（zip）的导出结果。
 */
export interface SupportBundle {
  /** 写出来的文件路径。 */
  path: string
  /** 包里的文件清单。 */
  files: string[]
}

/**
 * 一项诊断的结论（与 Rust 侧 `api::DoctorStatus` 逐字对应）。
 */
export type DoctorStatus = 'ok' | 'warn' | 'fail' | 'skip'

/** 一项诊断结果（与 Rust 侧 `api::DoctorCheck` 逐字对应）。 */
export interface DoctorCheck {
  /** 检查项的名字。 */
  name: string
  /** 结论。 */
  status: DoctorStatus
  /** 说明（现状）。 */
  detail: string
  /** 建议动作（没有就 null）。 */
  hint?: string | null
}

/** 诊断报告（与 Rust 侧 `api::DoctorReport` 逐字对应）。 */
export interface DoctorReport {
  /** 各项检查。 */
  checks: DoctorCheck[]
}

/**
 * 登录 / 注册的入参（`AccountInput`）。
 *
 * 字段名与本地 API 契约逐字一致：
 * `{"method":"login","params":{"username":"…","password":"…","device_name":"…","server":"…"}}`
 */
export interface AccountInput {
  /** 账号名。 */
  username: string
  /** 密码（只往内存里放，不落盘、不回显）。 */
  password: string
  /** 本机设备名；留空由后端取本机名。 */
  device_name?: string
  /**
   * 账号服务器地址（`https://host:port`）。
   *
   * 留空 = 内置服务器（见 `api/defaults.ts` 的 `DEFAULT_ACCOUNT_SERVER`）。
   */
  server?: string
  /**
   * 进哪个共享网络（`net.` 开头）。
   *
   * 留空 = 账号自己的房间（默认）；共享网络是登录后在「我的」里**显式**切换的。
   */
  network_id?: string
}

/* ------------------------------------------------------------------ */
/* 本地 NDJSON API 契约                                                */
/* ------------------------------------------------------------------ */

/** 请求（`Request`）。 */
export type ApiRequest =
  | { method: 'status' }
  /** 登录（成功即入网）。 */
  | { method: 'login'; params: AccountInput }
  /** 注册（自助注册，成功即入网）。 */
  | { method: 'register'; params: AccountInput }
  /** 退出登录。 */
  | { method: 'logout' }
  /** 查当前账号。 */
  | { method: 'account' }
  | { method: 'leave' }
  | { method: 'devices' }
  | { method: 'set_alias'; params: { alias: string } }
  /**
   * 加一条端口转发。
   *
   * `listen` / `target` 在 Rust 侧是 `SocketAddr` ——
   * **必须是 `ip:port`**（`"0.0.0.0:9000"`、`"127.0.0.1:3389"`），
   * 主机名不行。
   */
  | { method: 'forward'; params: { listen: string; peer: string; target: string } }
  /** 列出所有端口转发（返回 `{ forwards: Forward[] }`）。 */
  | { method: 'forward_list' }
  /** 删一条端口转发（按监听地址，参数同 `forward.listen`）。 */
  | { method: 'forward_remove'; params: { listen: string } }
  | { method: 'subscribe' }
  /** 查防火墙入站放行的状态（只查不改）。 */
  | { method: 'firewall_status' }
  /** 确保入站 UDP 被放行（必要时提权，会弹 UAC）。 */
  | { method: 'ensure_firewall' }
  /** 跑一遍诊断（返回 `{ checks: DoctorCheck[] }`）。 */
  | { method: 'doctor' }
  /** 导出支持包（返回 `{ path: string; files: string[] }`）。 */
  | { method: 'support_bundle' }
  /** 测速（返回 `SpeedTestResult`）。 */
  | { method: 'speed_test'; params: { peer: string; bytes?: number } }

/** 推送事件（`ApiEvent`）。 */
export type ApiEvent =
  | { type: 'devices'; devices: Device[] }
  | { type: 'status'; status: Status }
  | { type: 'desktop'; sessions: DesktopSession[] }

/** 响应（`Response`）。 */
export type ApiResponse =
  | { type: 'ok'; result: unknown }
  | { type: 'err'; code: string; message: string }
  | { type: 'event'; result: ApiEvent }

/* ------------------------------------------------------------------ */
/* 错误                                                                */
/* ------------------------------------------------------------------ */

/** 错误种类，与 Rust 侧 `BridgeError` 的 `kind` 对齐。 */
export type BridgeErrorKind = 'daemon_down' | 'needs_admin' | 'not_joined' | 'api'

/** 跨进程边界传递的错误载荷。 */
export interface BridgeError {
  kind: BridgeErrorKind
  message?: string
}

/** 判断一个值是否为后端返回的错误载荷。 */
export function isBridgeError(value: unknown): value is BridgeError {
  return (
    typeof value === 'object' &&
    value !== null &&
    typeof (value as { kind?: unknown }).kind === 'string'
  )
}

/** 取错误种类，未知错误按 `daemon_down` 处理。 */
export function errorKindOf(value: unknown): BridgeErrorKind {
  if (isBridgeError(value)) {
    return value.kind
  }
  if (typeof value === 'object' && value !== null) {
    const code = (value as { code?: unknown }).code
    if (typeof code === 'string') {
      switch (code) {
        case 'needs_admin':
          return 'needs_admin'
        case 'not_joined':
          return 'not_joined'
        case 'daemon_down':
          return 'daemon_down'
        case 'api':
          return 'api'
        default:
          return 'api'
      }
    }
  }
  return 'daemon_down'
}

/** 取错误描述，用于界面提示。 */
export function errorMessageOf(value: unknown): string | undefined {
  if (typeof value === 'string') {
    return value
  }
  if (typeof value === 'object' && value !== null) {
    const message = (value as { message?: unknown }).message
    if (typeof message === 'string') {
      return message
    }
  }
  return undefined
}

/** 把平台抛出的错误归一化为 {@link BridgeError}。 */
export function toBridgeError(value: unknown): BridgeError {
  const kind = errorKindOf(value)
  const message = errorMessageOf(value)
  return message === undefined ? { kind } : { kind, message }
}

/* ------------------------------------------------------------------ */
/* 串流远程桌面                                                        */
/* ------------------------------------------------------------------ */

/**
 * 一个串流会话（与 Rust 侧 `api::DesktopSessionView` 逐字对应）。
 */
export interface DesktopSession {
  /** 会话 ID。 */
  session_id: string
  /** 对端节点 ID。 */
  peer: string
  /** `host`（被控）/ `viewer`（主控）。 */
  role: 'host' | 'viewer'
  /** `connecting` / `open` / `closed`。 */
  state: 'connecting' | 'open' | 'closed'
  /** 结束原因（`closed` 时有）。 */
  reason?: string | null
  /** 实际宽度。 */
  w?: number | null
  /** 实际高度。 */
  h?: number | null
  /** 实际帧率。 */
  fps?: number | null
  /** **往返延迟**（毫秒）。 */
  rtt_ms?: number | null
  /** **被控端上报的运行统计**（会话信息面板）。 */
  host_stats?: RemoteHostStats | null
  /** **实测帧率**（主控端数收到的帧算出来的）。 */
  fps_actual?: number | null
  /** **实测带宽**（千比特每秒）。 */
  bitrate_kbps_actual?: number | null
  /** **丢包率**（百分比）。 */
  loss_percent?: number | null
  /** **帧延时**（毫秒；采集 → 显示）。 */
  frame_delay_ms?: number | null
}

/**
 * 被控端上报的运行统计（与 Rust 侧 `api::DesktopHostStats` 逐字对应）。
 */
export interface RemoteHostStats {
  /** 被控端的操作系统。 */
  os: string
  /** 被控端桌面端的版本。 */
  version: string
  /** 采集方式（`DXGI` / `GDI`）。 */
  capture: string
  /** 实际使用的编码器。 */
  encoder: string
  /** 视频编码格式。 */
  codec: string
  /** 编码宽度。 */
  width: number
  /** 编码高度。 */
  height: number
  /** 目标帧率。 */
  fps: number
  /** 实际码率（千比特每秒）。 */
  bitrate_kbps: number
  /** 累计写出去的帧数。 */
  frames_sent: number
  /** 累计写出去的字节数。 */
  bytes_sent: number
  /** 累计丢掉的帧数。 */
  frames_dropped: number
  /** 抓屏耗时（毫秒）。 */
  capture_ms: number
  /** 色彩转换耗时（毫秒）。 */
  convert_ms: number
  /** 编码耗时（毫秒）。 */
  encode_ms: number
}

/**
 * 被控宿主的能力（与 Rust 侧 `api::DesktopHostCaps` 逐字对应）。
 */
export interface DesktopHostCaps {
  /** 编码器标识。 */
  encoder: string
  /** 显示器数量。 */
  monitors: number
  /** 采集方式。 */
  capture: string
}

/**
 * 本机的串流状态（与 Rust 侧 `api::DesktopStatusView` 逐字对应）。
 */
export interface DesktopStatus {
  /** 本机有没有被控宿主。 */
  host: boolean
  /** 宿主的能力。 */
  host_caps?: DesktopHostCaps | null
  /** 当前的会话列表。 */
  sessions: DesktopSession[]
}

/** 开会话的参数。 */
export interface RemoteDesktopOpenInput {
  /** 对端节点 ID。 */
  peer: string
  /** 想要的最大宽度。 */
  max_w?: number
  /** 想要的最大高度。 */
  max_h?: number
  /** 想要的最大帧率。 */
  max_fps?: number
  /** 想要的码率（千比特每秒）。 */
  bitrate_kbps?: number
  /** 要不要发送输入事件。 */
  controls?: boolean
  /** 看哪块显示器（`null` = 被控端的主显示器）。 */
  monitor?: number | null
  /** 要不要硬编码（被控端没有就回落软编）。 */
  prefer_hw?: boolean
  /** 分辨率策略：`follow_viewer` / `follow_host` / `custom`。 */
  scale_mode?: string
  /** 主控端视频内容区的像素宽（`follow_viewer` 时用）。 */
  viewer_w?: number
  /** 主控端视频内容区的像素高（`follow_viewer` 时用）。 */
  viewer_h?: number
}

/** 改分辨率 / 帧率 / 码率的参数。 */
export interface RemoteDesktopSetDisplayInput {
  /** 分辨率策略：`follow_viewer` / `follow_host` / `custom`。 */
  scale_mode: string
  /** 目标宽度（`custom` 时用）。 */
  w: number
  /** 目标高度（`custom` 时用）。 */
  h: number
  /** 目标帧率。 */
  fps: number
  /** 目标码率（千比特每秒；0 = 自动算）。 */
  bitrate_kbps: number
}

/** 被控端的本地设置（用户可控的开关）。 */
export interface RemoteHostSettings {
  /** 允许主控端改被控端的显示模式（分辨率 / 刷新率）。 */
  allow_display_mode: boolean
  /** 允许主控端远程解锁（往登录界面输密码）。 */
  allow_unlock: boolean
  /** 隐私屏：开启后真实画面一个字节都不出网。 */
  privacy_screen: boolean
  /** 断线后自动锁屏。 */
  disconnect_lock: boolean
}

/** 被控端显示器支持的一个显示模式。 */
export interface RemoteDisplayMode {
  /** 宽度（像素）。 */
  w: number
  /** 高度（像素）。 */
  h: number
  /** 刷新率（Hz）。 */
  fps: number
}

/** 主控端送出的一个输入事件。 */
export interface RemoteInputEvent {
  /** `move` / `button` / `wheel` / `key` / `text`。 */
  kind: 'move' | 'button' | 'wheel' | 'key' | 'text'
  /** 鼠标横坐标（以被控屏幕分辨率为准）。 */
  x?: number
  /** 鼠标纵坐标。 */
  y?: number
  /** 按键号（0=左 1=中 2=右）。 */
  button?: number
  /** 按下还是抬起。 */
  down?: boolean
  /** 滚轮横向位移。 */
  dx?: number
  /** 滚轮纵向位移。 */
  dy?: number
  /** 语义键码（与 core 的 `desktop::keys` 一致）。 */
  vk?: number
  /** 物理扫描码。 */
  scancode?: number
  /** 文本内容。 */
  text?: string
}

/** 远端分辨率策略：`host` 跟被控端 / `viewer` 跟主控端 / `preset` 用固定档位。 */
export type RemoteScale = 'host' | 'viewer' | 'preset'

/** 本地显示适配：number = 缩放百分比（1.5 = 150%）。 */
export type FitMode = 'fit' | 'fill' | 'actual' | number

/**
 * 远端光标状态（被控端 → 主控端）。
 *
 * 坐标是**被控端屏幕像素**（相对被采集的那块显示器的左上角）。
 */
export interface RemoteCursorState {
  /** 光标位置 X（被控端屏幕像素）。 */
  x: number
  /** 光标位置 Y。 */
  y: number
  /** 形状编号（0 = 隐藏）。 */
  shapeId: number
  /** 光标是否可见。 */
  visible: boolean
}

/**
 * 远端光标形状（被控端 → 主控端）。
 *
 * 像素是**远端光标的原样位图** —— 主控端拿它一比一还原远端的箭头 / 手型 / 文本选择。
 */
export interface RemoteCursorShape {
  /** 形状编号（与光标状态里的对应）。 */
  shapeId: number
  /** 图案宽（被控端屏幕像素）。 */
  width: number
  /** 图案高。 */
  height: number
  /** 热点 X（图案内的像素坐标）。 */
  hotX: number
  /** 热点 Y。 */
  hotY: number
  /** RGBA 像素，行优先。 */
  rgba: Uint8Array
}

/** 接收端的反馈（驱动发送端调码率）。 */
export interface RemoteFeedback {
  /** 累计收到的帧数。 */
  recv_frames: number
  /** 累计丢掉的帧数。 */
  lost_frames: number
  /** 本周期解码一帧的耗时（毫秒）。 */
  dec_ms: number
  /** 本周期解码队列的延迟（毫秒）。 */
  queue_ms: number
  /** 往返延迟（微秒；0 = 没测到）。 */
  rtt_us?: number
  /** 往返延迟的抖动（微秒；0 = 没测到）。 */
  jitter_us?: number
}

/** 开会话的结果。 */
export interface RemoteDesktopSession {
  /** 会话 ID。 */
  session_id: string
  /** 实际宽度。 */
  w?: number
  /** 实际高度。 */
  h?: number
  /** 实际帧率。 */
  fps?: number
  /** 被控端的显示器列表。 */
  monitors?: MonitorInfo[]
  /** 实际码率（千比特每秒）。 */
  bitrate_kbps?: number
  /** 实际用的编码器（`openh264` / `hw-mft:<厂商>`）。 */
  encoder?: string
  /** 被控端支持的最高帧率。 */
  max_fps?: number
}

/** 一个显示器的位置与大小（与 Rust 侧 `negotiate::MonitorInfo` 逐字对应）。 */
export interface MonitorInfo {
  id: number
  x: number
  y: number
  w: number
  h: number
}
