/**
 * 安卓端（Tauri）桥接实现。
 *
 * 与界面层的契约一一对应（Rust 侧：apps/android/src-tauri/src/commands.rs）：
 * - 命令：get_status / get_devices / login / register / logout / account /
 *         rename_device / remove_device / set_alias / start_daemon
 * - 事件：meshlink://devices（Vec<Device>）、meshlink://status（Status）
 * - 错误：统一归一化为 { kind, message }
 *
 * 与桌面端**只有一处**语义差别：安卓没有守护进程，
 * `start_daemon` = 申请系统 VPN 授权 + 起内嵌的链路层与 IP 泵
 * （这一步在 Rust 侧做，前端不用管；用户拒绝授权时后端回 `needs_admin`）。
 *
 * 平台差异只允许出现在这个文件与 `src-tauri/**` 里。
 */
import { invoke } from '@tauri-apps/api/core'
import { Channel } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import {
  base64ToBytes,
  toBridgeError,
  type Account,
  type AccountInput,
  type AccountNetwork,
  type Bridge,
  type Device,
  type FirewallInfo,
  type Forward,
  type ForwardInput,
  type RemoteDesktopOpenInput,
  type RemoteDesktopSetDisplayInput,
  type RemoteDesktopSession,
  type RemoteDisplayMode,
  type RemoteFeedback,
  type RemoteInputEvent,
  type Status,
  type UpdateInfo,
  type UpdateProgress,
} from '@meshlink/ui'

/** 调用一个 Tauri 命令并归一化错误。 */
async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(command, args)
  } catch (error) {
    throw toBridgeError(error)
  }
}

/**
 * 账号入参的字段名。
 *
 * Tauri v2 默认把前端的 camelCase 键映射到 Rust 的 snake_case 参数，
 * 这里两种写法都带上：Rust 侧用哪种命名约定都能收到参数
 * （多余的键会被忽略）。
 */
function accountArgs(input: AccountInput): Record<string, unknown> {
  return {
    username: input.username,
    password: input.password,
    device_name: input.device_name ?? '',
    deviceName: input.device_name ?? '',
    // 留空 = 用内置服务器（地址的唯一来源是 @meshlink/ui 的 DEFAULT_ACCOUNT_SERVER）。
    server: input.server ?? '',
    // 进哪个共享网络（不传 = 账号自己的房间；共享网络在「我的」里**显式**切换）。
    //
    // **不要发空串**：空串会被当成「一个 id 为空的网络」。
    network_id: input.network_id || null,
    networkId: input.network_id || null,
  }
}

/**
 * 「会话被对方结束」事件可能在界面注册监听之前就到了（帧泵在命令返回前就开跑）。
 * 先缓存一条，订阅时补发。
 */
let pendingRemoteClosed: string | undefined
const remoteClosedHandlers = new Set<(reason: string) => void>()
void Promise.resolve(
  listen<{ reason: string }>('meshlink://remote-closed', (event) => {
    const reason = event.payload.reason
    if (remoteClosedHandlers.size === 0) {
      pendingRemoteClosed = reason
      return
    }
    for (const handler of remoteClosedHandlers) {
      handler(reason)
    }
  }),
).catch(() => undefined)

/** 安卓端桥接实现（Tauri 命令 + 事件）。 */
export function createAndroidBridge(): Bridge {
  return {
    // 安卓没有守护进程，也没有转发表与端口监听器 → 不支持端口转发。
    // 界面据此把「远程协助」里的端口转发那一段收起来。
    //
    // 诊断也不支持：诊断要看提权那侧的网卡 / 路由 / 防火墙，
    // 安卓端没有守护进程，判不出结论。
    capabilities: {
      portForwarding: false,
      diagnostics: false,
      // 安卓端**只能看**（不做被控：MediaProjection + 无障碍服务不在本期）。
      remoteDesktop: 'view',
      // 安卓端能下载 APK 并起系统的安装界面。
      autoUpdate: true,
    },
    getStatus: () => call<Status>('get_status'),
    getDevices: () => call<Device[]>('get_devices'),
    login: (input: AccountInput) => call<void>('login', accountArgs(input)),
    register: (input: AccountInput) => call<void>('register', accountArgs(input)),
    logout: () => call<void>('logout'),
    account: () => call<Account | null>('account'),
    renameDevice: (id: string, name: string) => call<void>('rename_device', { id, name }),
    removeDevice: (id: string) => call<void>('remove_device', { id }),
    setAlias: (alias: string) => call<void>('set_alias', { alias }),
    startDaemon: () => call<void>('start_daemon'),
    // 安卓没有「按程序放行入站 UDP」这回事（系统不拦应用的 UDP），
    // 直接回「不适用」。
    ensureFirewall: (): Promise<FirewallInfo> =>
      Promise.resolve({
        mode: 'off',
        configured: false,
        allowed: true,
        error: null,
        note: '安卓不需要放行入站 UDP',
      }),
    // 端口转发：安卓端不支持（能力声明里已经写了 false）。
    // 这里仍然实现成「报错」而不是「空列表」—— 万一界面误调了，
    // 要看得见原因，而不是看到「没有规则」。
    listForwards: (): Promise<Forward[]> =>
      Promise.reject(
        toBridgeError({ kind: 'api', message: '当前平台不支持端口转发' }),
      ),
    addForward: (_input: ForwardInput): Promise<void> =>
      Promise.reject(
        toBridgeError({ kind: 'api', message: '当前平台不支持端口转发' }),
      ),
    removeForward: (_listen: string): Promise<void> =>
      Promise.reject(
        toBridgeError({ kind: 'api', message: '当前平台不支持端口转发' }),
      ),
    onDevices: (cb) => listen<Device[]>('meshlink://devices', (event) => cb(event.payload)),
    onStatus: (cb) => listen<Status>('meshlink://status', (event) => cb(event.payload)),

    // 共享网络：安卓端**支持**（账号 API 是同一套，服务端也是同一套）。
    //
    // 以前安卓端没接这些方法 → 界面把「共享网络」那一段收起来了
    // （`Bridge.capabilities` 没有它）。
    // 现在安卓与桌面的能力**一致**：同账号的设备在「个人房间」，
    // 共享网络是额外的一层。
    networks: () => call<AccountNetwork[]>('networks'),
    createNetwork: (name: string) => call<AccountNetwork>('create_network', { name }),
    joinNetwork: (joinKey: string) =>
      call<AccountNetwork>('join_network', { join_key: joinKey, joinKey }),
    leaveNetwork: (networkId: string) =>
      call<void>('leave_network', { network_id: networkId, networkId }),
    switchNetwork: (networkId: string) =>
      call<void>('switch_network', { network_id: networkId, networkId }),
    switchToPersonalRoom: () => call<void>('switch_to_personal_room'),
    // ── 串流远程桌面（只做主控）──────────────────────────────────
    remoteDesktopOpen: async (
      input: RemoteDesktopOpenInput,
      onFrame?: (bytes: Uint8Array) => void,
      _onInput?: (blocked: boolean) => void,
    ): Promise<RemoteDesktopSession> => {
      // 新一轮会话开始：上一轮缓存的结束原因作废。
      pendingRemoteClosed = undefined
      // **帧用 Channel 收**（二进制数组，不走 JSON）。
      // **帧是二进制数组**（Rust 侧推 `InvokeResponseBody::Raw`）。
      const channel = new Channel<ArrayBuffer>()
      channel.onmessage = (message) => {
        if (message instanceof ArrayBuffer) {
          onFrame?.(new Uint8Array(message))
        }
      }
      return await call<RemoteDesktopSession>('remote_desktop_open', {
        input: {
          peer: input.peer,
          max_w: input.max_w,
          max_h: input.max_h,
          max_fps: input.max_fps,
          bitrate_kbps: input.bitrate_kbps,
          controls: input.controls,
          monitor: input.monitor ?? null,
          prefer_hw: input.prefer_hw,
          scale_mode: input.scale_mode,
          viewer_w: input.viewer_w,
          viewer_h: input.viewer_h,
        },
        onFrame: channel,
      })
    },
    remoteDesktopInput: (sessionId: string, events: RemoteInputEvent[]) =>
      call<void>('remote_desktop_input', { sessionId, events }),
    remoteDesktopKeyframe: (sessionId: string) =>
      call<void>('remote_desktop_keyframe', { sessionId }),
    remoteDesktopSetDisplayMode: (
      sessionId: string,
      mode: { w: number; h: number; fps: number; restore: boolean },
    ) =>
      call<void>('remote_desktop_set_display_mode', {
        sessionId,
        w: mode.w,
        h: mode.h,
        fps: mode.fps,
        restore: mode.restore,
      }),
    remoteDesktopSetDisplay: (sessionId: string, input: RemoteDesktopSetDisplayInput) =>
      call<void>('remote_desktop_set_display', {
        sessionId,
        scaleMode: input.scale_mode,
        w: input.w,
        h: input.h,
        fps: input.fps,
        bitrateKbps: input.bitrate_kbps,
      }),
    remoteDesktopFeedback: (sessionId: string, feedback: RemoteFeedback) =>
      call<void>('remote_desktop_feedback', {
        sessionId,
        recvFrames: feedback.recv_frames,
        lostFrames: feedback.lost_frames,
        decMs: feedback.dec_ms,
        queueMs: feedback.queue_ms,
      }),
    remoteDesktopClose: (sessionId: string) => {
      pendingRemoteClosed = undefined
      return call<void>('remote_desktop_close', { sessionId })
    },
    onRemoteInput: (cb) =>
      listen<boolean>('meshlink://remote-input', (event) => cb(event.payload)),
    onRemoteState: (cb) =>
      listen<number>('meshlink://remote-state', (event) => cb(event.payload)),
    // 隐私模式：被控端开了隐私屏时，真实画面不再出网。
    onRemotePrivacy: (cb) =>
      listen<boolean>('meshlink://remote-privacy', (event) => cb(event.payload)),
    onRemoteDisplay: (cb) =>
      listen<{
        w: number
        h: number
        fps: number
        bitrate_kbps: number
        encoder: string
      }>('meshlink://remote-display', (event) => cb(event.payload)),
    onRemoteDisplayModes: (cb) =>
      listen<RemoteDisplayMode[]>('meshlink://remote-display-modes', (event) =>
        cb(event.payload),
      ),
    // ── 自动更新 ────────────────────────────────────────────────
    checkUpdate: () => call<UpdateInfo>('check_update'),
    downloadUpdate: () => call<void>('download_update'),
    installUpdate: () => call<string>('install_update'),
    onUpdateProgress: (cb) =>
      listen<UpdateProgress>('meshlink://update-progress', (event) => cb(event.payload)),
    onUpdateAvailable: (cb) =>
      listen<UpdateInfo>('meshlink://update-available', (event) => cb(event.payload)),

    // 光标独立通道：远端光标的位置与形状（形状变了才发一次）。
    onRemoteCursor: (cb) =>
      listen<{ x: number; y: number; shape_id: number; visible: boolean }>(
        'meshlink://remote-cursor',
        (event) =>
          cb({
            x: event.payload.x,
            y: event.payload.y,
            shapeId: event.payload.shape_id,
            visible: event.payload.visible,
          }),
      ),
    onRemoteCursorShape: (cb) =>
      listen<{
        shape_id: number
        width: number
        height: number
        hot_x: number
        hot_y: number
        rgba: string
      }>('meshlink://remote-cursor-shape', (event) =>
        cb({
          shapeId: event.payload.shape_id,
          width: event.payload.width,
          height: event.payload.height,
          hotX: event.payload.hot_x,
          hotY: event.payload.hot_y,
          // 形状像素是 base64（原始 RGBA 有几万个字节，JSON 数组扛不住）。
          rgba: base64ToBytes(event.payload.rgba),
        }),
      ),
    onRemoteLatency: (cb) =>
      listen<number>('meshlink://remote-latency', (event) => cb(event.payload)),
    remoteDesktopPing: (sessionId: string) =>
      call<void>('remote_desktop_ping', { sessionId }),
    onRemoteClosed: async (cb) => {
      remoteClosedHandlers.add(cb)
      if (pendingRemoteClosed !== undefined) {
        const reason = pendingRemoteClosed
        pendingRemoteClosed = undefined
        cb(reason)
      }
      return () => {
        remoteClosedHandlers.delete(cb)
      }
    },

  }
}
