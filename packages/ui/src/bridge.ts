/**
 * 平台桥接接口。
 *
 * `@meshlink/ui` 只认这个接口：界面层不感知 Tauri、安卓 VpnService 等平台专有 API。
 * - 桌面端实现：apps/desktop/src/bridge.ts（走 Tauri 命令）
 * - 安卓端实现：apps/android/src/bridge.ts（内嵌守护库 + VpnService）
 */
import type { InjectionKey } from 'vue'
import type {
  Account,
  AccountInput,
  AccountNetwork,
  BridgeCapabilities,
  Device,
  DoctorReport,
  FirewallInfo,
  Forward,
  ForwardInput,
  SpeedTestResult,
  DesktopStatus,
  RemoteCursorShape,
  RemoteCursorState,
  RemoteDesktopOpenInput,
  RemoteDesktopSetDisplayInput,
  RemoteDisplayMode,
  RemoteHostSettings,
  RemoteDesktopSession,
  RemoteFeedback,
  RemoteInputEvent,
  Status,
  SupportBundle,
  UpdateInfo,
  UpdateProgress,
} from './api/types'

/** 取消订阅。 */
export type Unlisten = () => void

/** 平台能力接口。 */
export interface Bridge {
  /**
   * 平台能力声明。
   *
   * 缺省视为「什么额外能力都没有」—— 界面据此决定要不要显示端口转发入口。
   */
  capabilities?: BridgeCapabilities
  /** 守护进程状态。 */
  getStatus(): Promise<Status>
  /** 设备列表（账号的设备，含离线的）。 */
  getDevices(): Promise<Device[]>
  /** 登录（成功即入网）。 */
  login(input: AccountInput): Promise<void>
  /** 注册（自助注册，成功即入网）。 */
  register(input: AccountInput): Promise<void>
  /** 退出登录。 */
  logout(): Promise<void>
  /** 当前账号，没登录时返回 null。 */
  account(): Promise<Account | null>
  /** 给账号里的某台设备改名。 */
  renameDevice(id: string, name: string): Promise<void>
  /** 移除账号里的某台设备（该设备的凭据作废）。 */
  removeDevice(id: string): Promise<void>
  /** 设置本机别名。 */
  setAlias(alias: string): Promise<void>
  /** 列出所有端口转发规则。 */
  listForwards(): Promise<Forward[]>
  /** 加一条端口转发（`listen` / `target` 必须是 `ip:port`）。 */
  addForward(input: ForwardInput): Promise<void>
  /** 删一条端口转发（按本地监听地址）。 */
  removeForward(listen: string): Promise<void>
  /** 拉起守护进程。 */
  startDaemon(): Promise<void>
  /**
   * 确保入站 UDP 被防火墙放行（必要时提权）。
   *
   * 不放行的话打不通直连（只能走中继，延迟高）。
   */
  ensureFirewall(): Promise<FirewallInfo>
  /**
   * 跑一遍诊断（逐项体检）。
   *
   * **可选**：平台不支持时（比如安卓没有守护进程）就没有这个方法，
   * 界面据此把「诊断」入口收起来（见 `capabilities.diagnostics`）。
   */
  doctor?(): Promise<DoctorReport>
  /**
   * 导出一个支持包（zip）：体检报告 + 设备 + 状态 + 配置 + 日志。
   *
   * **可选**：平台没有守护进程时就没有这个方法（见 `capabilities.supportBundle`）。
   * 包里**已脱敏**（没有凭据、令牌、口令）。
   */
  supportBundle?(): Promise<SupportBundle>
  /**
   * 测速：量到某个对端的链路有多快。
   *
   * **可选**：平台没有守护进程时就没有这个方法。
   */
  speedTest?(peer: string, bytes?: number): Promise<SpeedTestResult>
  /**
   * 我加入的共享网络。
   *
   * **可选**：平台没有守护进程时就没有这个方法。
   */
  networks?(): Promise<AccountNetwork[]>
  /**
   * 创建一个共享网络。
   *
   * **可选**：平台没有守护进程时就没有这个方法。
   */
  createNetwork?(name: string): Promise<AccountNetwork>
  /**
   * 用加入口令加入一个共享网络。
   *
   * **可选**：平台没有守护进程时就没有这个方法。
   */
  joinNetwork?(joinKey: string): Promise<AccountNetwork>
  /**
   * 退出一个共享网络（创建者则是解散）。
   *
   * **可选**：平台没有守护进程时就没有这个方法。
   */
  leaveNetwork?(networkId: string): Promise<void>
  /**
   * 切换到另一个共享网络（**不用密码**）。
   *
   * **可选**：平台没有守护进程时就没有这个方法。
   */
  switchNetwork?(networkId: string): Promise<void>
  /**
   * **切回账号自己的房间**（退出共享网络，回到「同账号设备都在这里」那张网）。
   *
   * 账号自己的房间是**默认**（登录就在这里）；共享网络是给
   * 「多个人一起用」准备的额外空间，随时能切回来。
   *
   * **可选**：平台没有守护进程时就没有这个方法。
   */
  switchToPersonalRoom?(): Promise<void>
  /**
   * 查本机的串流状态（能不能被控、有几个会话）。
   *
   * **可选**：平台没有串流能力时就没有这个方法
   * （见 `capabilities.remoteDesktop`）。
   */
  remoteDesktopStatus?(): Promise<DesktopStatus>
  /**
   * 开一个串流远程桌面会话（看别台机器）。
   *
   * `onFrame` 收到一帧的字节：
   * `[u64 pts（8 字节，大端）][u8 flags][H.264 码流]`。
   * 界面自己剥头、喂给 WebCodecs。
   *
   * **可选**：同上。
   */
  remoteDesktopOpen?(
    input: RemoteDesktopOpenInput,
    onFrame?: (bytes: Uint8Array) => void,
    onInput?: (blocked: boolean) => void,
  ): Promise<RemoteDesktopSession>
  /**
   * 送一批输入事件给被控端。
   *
   * **可选**：同上。
   */
  remoteDesktopInput?(sessionId: string, events: RemoteInputEvent[]): Promise<void>
  /**
   * 请求一个关键帧（画面花屏时用）。
   *
   * **可选**：同上。
   */
  remoteDesktopKeyframe?(sessionId: string): Promise<void>
  /**
   * **改分辨率 / 帧率 / 码率**（会话中切换，不重建会话）。
   *
   * **可选**：同上。
   */
  remoteDesktopSetDisplay?(
    sessionId: string,
    input: RemoteDesktopSetDisplayInput,
  ): Promise<void>
  /**
   * **改被控端显示器的真实显示模式**（或恢复原状）。
   *
   * **可选**：同上。
   */
  remoteDesktopSetDisplayMode?(
    sessionId: string,
    mode: { w: number; h: number; fps: number; restore: boolean },
  ): Promise<void>
  /**
   * 读被控端的本地设置（允许远程解锁 / 允许改显示模式）。
   *
   * **可选**：同上。
   */
  remoteDesktopHostSettings?(): Promise<RemoteHostSettings>
  /**
   * 改被控端的本地设置。
   *
   * **可选**：同上。
   */
  remoteDesktopSetHostSettings?(
    settings: Partial<RemoteHostSettings>,
  ): Promise<RemoteHostSettings>
  /**
   * 上报接收情况（驱动被控端调码率）。
   *
   * **可选**：同上。
   */
  remoteDesktopFeedback?(sessionId: string, feedback: RemoteFeedback): Promise<void>
  /**
   * 关掉串流会话。
   *
   * **可选**：同上。
   */
  remoteDesktopClose?(sessionId: string): Promise<void>
  /**
   * 订阅被控端的输入状态（`true` = 被系统拦了：对方锁定或有提权窗口，无法操作）。
   *
   * **可选**：Web 端没有这条通道（它读的是 HTTP 帧流，状态在心跳里）。
   */
  onRemoteInput?(cb: (blocked: boolean) => void): Promise<Unlisten>
  /**
   * 订阅被控端的**安全桌面状态**。
   *
   * `0` = 正常桌面，`1` = 锁屏画面（LockApp），`2` = 登录界面（LogonUI），
   * `3` = UAC 提权同意框。
   *
   * **可选**：Web 端从心跳里解（状态在帧流里）。
   */
  onRemoteState?(cb: (state: number) => void): Promise<Unlisten>
  /**
   * 订阅被控端的**隐私模式**状态。
   *
   * `true` = 对方开启了隐私模式（真实画面一个字节都不出网，本端只能看到占位）。
   *
   * **可选**：Web 端从帧流里解（帧类型 `0x0E`）。
   */
  onRemotePrivacy?(cb: (enabled: boolean) => void): Promise<Unlisten>
  /**
   * 被控端回报的**实际生效显示参数**。
   *
   * **可选**：同上。
   */
  onRemoteDisplay?(
    cb: (info: {
      w: number
      h: number
      fps: number
      bitrate_kbps: number
      encoder: string
    }) => void,
  ): Promise<Unlisten>
  /**
   * 被控端支持的**显示模式列表**。
   *
   * **可选**：同上。
   */
  onRemoteDisplayModes?(cb: (modes: RemoteDisplayMode[]) => void): Promise<Unlisten>
  /**
   * 订阅远端光标状态（被控端 → 主控端）。
   *
   * **没有实现 = 对端不支持光标独立通道** —— 界面继续用画面里的光标。
   */
  onRemoteCursor?(cb: (state: RemoteCursorState) => void): Promise<Unlisten>
  /**
   * 订阅远端光标形状（形状变了才发）。
   *
   * **可选**：同上。
   */
  onRemoteCursorShape?(cb: (shape: RemoteCursorShape) => void): Promise<Unlisten>
  /**
   * 订阅往返延迟（毫秒）。
   *
   * **可选**：同上。
   */
  onRemoteLatency?(cb: (rttMs: number) => void): Promise<Unlisten>
  /**
   * 发起一次延迟探测（被控端回一个 pong，守护进程算出往返延迟）。
   *
   * **可选**：同上。
   */
  remoteDesktopPing?(sessionId: string): Promise<void>
  /**
   * 订阅**会话被对方结束 / 帧流断了**。
   *
   * 不是用户自己断的（自己断的走 `remoteDesktopClose`）—— 界面据此自动重连，
   * 而不是停在最后一帧上。
   */
  onRemoteClosed?(cb: (reason: string) => void): Promise<Unlisten>
  /**
   * 查有没有新版本。
   *
   * **可选**：平台不支持时（比如 Web 控制台）就没有这个方法，
   * 界面据此把「更新」入口收起来（见 `capabilities.autoUpdate`）。
   */
  checkUpdate?(): Promise<UpdateInfo>
  /**
   * 下载新版本。
   *
   * **可选**：平台不支持时就没有这个方法。
   * 命令**立刻返回**（下载在后台跑），进度走 {@link Bridge.onUpdateProgress}。
   */
  downloadUpdate?(): Promise<void>
  /**
   * 把下载好的安装包跑起来（用户在安装器里点下一步）。
   *
   * **可选**：平台不支持时就没有这个方法。
   *
   * 返回一句**给用户看的话**（各平台做完的事不一样：
   * 「安装程序已启动」/「已替换安装文件，重开应用后生效」）。
   */
  installUpdate?(): Promise<string>
  /**
   * 系统里当前是不是开着开机自启。
   *
   * **可选**：平台不支持时就没有这个方法（见 `capabilities.autostart`）。
   * 每次都读系统 —— 不缓存，用户在系统里改了要能看出。
   */
  autostartStatus?(): Promise<boolean>
  /**
   * 开 / 关开机自启。
   *
   * **可选**：平台不支持时就没有这个方法。
   */
  setAutostart?(enabled: boolean): Promise<void>
  /** 订阅下载进度，返回取消订阅函数。 */
  onUpdateProgress?(cb: (progress: UpdateProgress) => void): Promise<Unlisten>
  /**
   * 订阅「发现了新版本」的通知（启动后的静默检查命中时推）。
   *
   * **可选**：平台不支持时就没有这个方法。
   */
  onUpdateAvailable?(cb: (info: UpdateInfo) => void): Promise<Unlisten>
  /** 订阅设备列表变化，返回取消订阅函数。 */
  onDevices(cb: (devices: Device[]) => void): Promise<Unlisten>
  /** 订阅守护进程状态变化，返回取消订阅函数。 */
  onStatus(cb: (status: Status) => void): Promise<Unlisten>
}

/** 桥接实现的注入键（由 `createApp` 通过 `app.provide` 注入）。 */
export const bridgeKey: InjectionKey<Bridge> = Symbol('meshlink:bridge')
