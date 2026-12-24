/**
 * Web 控制台的桥接实现（HTTP + SSE）。
 *
 * 与界面层的契约一一对应（Rust 侧：`crates/meshlink-core/src/api/web.rs`）：
 * - 调用：`POST /api`，body 是 `ApiRequest`，回的是 `ApiResponse`；
 * - 事件：`GET /api/events`（SSE），推 `ApiEvent`。
 *
 * 界面层（@meshlink/ui）只认 {@link Bridge} 接口，不感知平台。
 *
 * **令牌**：与本地 API 同一枚。正常从地址栏的 `?token=` 取（`meshlink web url`
 * 给的就是那种地址），取完存进 sessionStorage 并把地址栏里的令牌抹掉。
 * 请求一律带 `X-Meshlink-Token` 头；**事件流例外** —— 浏览器的
 * `EventSource` 不能设自定义头，只能把令牌放在查询参数里。
 */
import type {
  Account,
  AccountInput,
  AccountNetwork,
  Bridge,
  DesktopStatus,
  Device,
  DoctorReport,
  FirewallInfo,
  Forward,
  ForwardInput,
  RemoteCursorShape,
  RemoteCursorState,
  RemoteDesktopOpenInput,
  RemoteDesktopSetDisplayInput,
  RemoteDesktopSession,
  RemoteDisplayMode,
  RemoteFeedback,
  RemoteInputEvent,
  SpeedTestResult,
  Status,
  SupportBundle,
} from '@meshlink/ui'

/** 令牌在 sessionStorage 里的键。 */
export const TOKEN_KEY = 'meshlink.web.token'

/** 控制台的默认地址（守护进程的 Web 控制台端口）。 */
export const DEFAULT_BASE_URL = 'http://127.0.0.1:47831'

/**
 * Web 控制台作为**主控端**的能力位（与 Rust 侧 `desktop::frame::caps` 一一对应）。
 *
 * **不声明的话被控端不会发新帧类型** —— 界面就拿不到锁屏状态、
 * 实际生效的显示参数、显示模式列表与隐私屏提示。
 */
const WEB_VIEWER_CAPS =
  // SECURE_DESKTOP
  0x01 |
  // SET_DISPLAY
  0x02 |
  // DISPLAY_MODE
  0x04 |
  // PRIVACY_SCREEN
  0x08 |
  // CURSOR_CHANNEL
  0x10 |
  // LATENCY_PROBE
  0x20

/** 创建 Web 桥接时的可选项。 */
export interface WebBridgeOptions {
  /** 控制台地址（默认 {@link DEFAULT_BASE_URL}）。 */
  baseUrl?: string
  /** 令牌（不给就从地址栏 / sessionStorage 里取）。 */
  token?: string
}

/** 请求体（与 Rust 侧的 `api::Request` 同结构）。 */
interface ApiRequestBody {
  method: string
  params?: Record<string, unknown>
}

/** 去掉地址末尾的斜杠（拼路径时好看）。 */
function normalizeBaseUrl(raw: string): string {
  return raw.replace(/\/+$/, '')
}

/**
 * 默认的控制台地址：**用页面自己的来源**。
 *
 * **为什么不是写死 47831**：守护进程可以用 `--web-addr` 换端口
 * （`meshlinkd run --web --web-addr 127.0.0.1:47841`）。
 * 界面是从哪个端口加载的，接口就该走哪个端口 —— 写死端口的话，
 * 换端口启动的 Web 控制台整个界面都是「连不上控制台」。
 */
function defaultBaseUrl(): string {
  if (typeof window !== 'undefined' && window.location?.origin) {
    return window.location.origin
  }
  return DEFAULT_BASE_URL
}

/** 从地址栏里取令牌（`?token=…`），并把它从地址栏里抹掉。 */
function tokenFromUrl(): string | undefined {
  if (typeof window === 'undefined') return undefined
  const params = new URLSearchParams(window.location.search)
  const token = params.get('token')
  if (!token) return undefined
  params.delete('token')
  const query = params.toString()
  const next = `${window.location.pathname}${query ? `?${query}` : ''}${window.location.hash}`
  window.history.replaceState(null, '', next)
  return token
}

/** 从 sessionStorage 里取令牌。 */
function storedToken(): string | undefined {
  if (typeof window === 'undefined') return undefined
  try {
    return window.sessionStorage.getItem(TOKEN_KEY) ?? undefined
  } catch {
    // 隐私模式下 sessionStorage 可能不让用。
    return undefined
  }
}

/** 把令牌记进 sessionStorage（下次打开就不用再带地址栏里的令牌了）。 */
function rememberToken(token: string): void {
  if (typeof window === 'undefined') return
  try {
    window.sessionStorage.setItem(TOKEN_KEY, token)
  } catch {
    // 存不进去也不影响这一次会话。
  }
}

/** Web 控制台的桥接实现（HTTP 调用 + SSE 事件）。 */
export function createWebBridge(options: WebBridgeOptions = {}): Bridge {
  const baseUrl = normalizeBaseUrl(options.baseUrl ?? defaultBaseUrl())
  // **URL 上的令牌优先于 sessionStorage 里那份** ——
  // 用户刚用 `meshlink web url` 取到的新令牌一定比旧的有效
  // （守护进程重装 / 令牌轮换之后，sessionStorage 里那份已经作废了；
  // 要是 sessionStorage 优先，「重新取一次地址」这条自救提示就废了）。
  const fromUrl = tokenFromUrl()
  let token = options.token ?? fromUrl ?? storedToken()
  if (token) rememberToken(token)

  /** 调一次接口。 */
  async function call<T>(request: ApiRequestBody): Promise<T> {
    let response: Response
    try {
      response = await fetch(`${baseUrl}/api`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          ...(token ? { 'X-Meshlink-Token': token } : {}),

        },
        body: JSON.stringify(request),
      })
    } catch (cause) {
      // 连不上 = 守护进程没在跑（或地址不对）。
      throw {
        kind: 'daemon_down',
        message: `连不上控制台（${baseUrl}）：${(cause as Error)?.message ?? cause}`,
      }
    }

    if (response.status === 401) {
      throw {
        kind: 'daemon_down',
        message: '令牌不对或已过期：重新用 `meshlink web url` 取一次地址',
      }
    }

    // **守护进程回的不是 JSON**（比如 422 的反序列化错误）——
    // 直接 `response.json()` 会抛「Unexpected token」，界面上是天书。
    if (!response.ok) {
      const text = await response.text().catch(() => '')
      throw {
        kind: 'api',
        message: text.slice(0, 200) || `守护进程回了 ${response.status}`,
      }
    }

    const payload = (await response.json()) as
      | { type: 'ok'; result: unknown }
      | { type: 'err'; code: string; message: string }

    if (payload.type === 'err') {
      throw { code: payload.code, message: payload.message }
    }
    return payload.result as T
  }

  /** 订阅事件流（SSE）。 */
  function subscribe(
    onEvent: (event: { type: 'devices'; devices: Device[] } | { type: 'status'; status: Status }) => void,
  ): () => void {
    const url = `${baseUrl}/api/events${token ? `?token=${encodeURIComponent(token)}` : ''}`
    const source = new EventSource(url)
    source.onmessage = (message) => {
      try {
        const payload = JSON.parse(message.data) as {
          type: string
          result?:
            | { type: 'devices'; devices: Device[] }
            | { type: 'status'; status: Status }
            | { type: 'desktop_latency'; session_id: string; rtt_ms: number }
        }
        if (payload.type !== 'event' || !payload.result) {
          return
        }
        if (payload.result.type === 'desktop_latency') {
          latencyHandler?.(payload.result.rtt_ms)
          return
        }
        onEvent(payload.result)
      } catch {
        // 收到半截消息就当没收到（EventSource 会继续推后面的）。
      }
    }
    return () => source.close()
  }

  // 会话结束（收到 `End` 帧 / 帧流断了）时通知界面；由 `onRemoteClosed` 登记。
  let closedHandler: ((reason: string) => void) | undefined
  /** 订阅之前就到的那条结束原因（订阅时补发）。 */
  let pendingCloseReason: string | undefined
  /** 通知界面会话结束（没人订阅时先缓存）。 */
  function notifyClosed(reason: string): void {
    if (closedHandler) {
      closedHandler(reason)
    } else {
      pendingCloseReason = reason
    }
  }
  /** 被控端的安全桌面状态（锁屏 / 登录界面 / UAC）。 */
  let stateHandler: ((state: number) => void) | undefined
  /** 被控端的输入状态（`true` = 输入被系统拦了：锁屏 / UAC 提权窗口）。 */
  let inputHandler: ((blocked: boolean) => void) | undefined
  /**
   * 最近一次收到的输入状态。
   *
   * **为什么要存一份**：帧流比订阅早到（帧泵在 `remoteDesktopOpen` 里就开跑了），
   * 界面订阅可能晚一步 —— 记着最后一次的值，订阅时补发。
   */
  let lastInputBlocked: boolean | undefined
  /**
   * 输入状态变了就通知界面。
   *
   * **不要每个心跳都回调**：心跳每秒好几条，全推给界面会把横幅刷爆。
   */
  function notifyInput(blocked: boolean): void {
    if (lastInputBlocked === blocked) {
      return
    }
    lastInputBlocked = blocked
    inputHandler?.(blocked)
  }
  /** 远端光标状态（光标独立通道）。 */
  let cursorHandler: ((state: RemoteCursorState) => void) | undefined
  /** 远端光标形状（形状变了才发一次）。 */
  let cursorShapeHandler: ((shape: RemoteCursorShape) => void) | undefined
  /** 往返延迟（毫秒）。 */
  let latencyHandler: ((rttMs: number) => void) | undefined
  /** 被控端的隐私模式状态（`true` = 真实画面不出网）。 */
  let privacyHandler: ((enabled: boolean) => void) | undefined
  /**
   * 最近一次收到的隐私状态。
   *
   * **帧流比订阅早到**：帧流在 `remoteDesktopOpen` 里就开跑了，界面订阅
   * 可能晚一步。记着最后一次的值，订阅时补发 —— 漏了就不知道对方开了隐私屏。
   */
  let lastPrivacyState: boolean | undefined
  /** 被控端回报的实际生效显示参数。 */
  let displayHandler:
    | ((info: { w: number; h: number; fps: number; bitrate_kbps: number; encoder: string }) => void)
    | undefined
  /** 被控端支持的显示模式列表。 */
  let displayModesHandler: ((modes: RemoteDisplayMode[]) => void) | undefined
  /** 当前帧流的停止函数（关会话时要停掉，否则 HTTP 流会一直挂着）。 */
  let stopFrames: (() => void) | undefined

  /**
   * 拉一个会话的帧流。
   *
   * 端点是 `GET /api/desktop/{id}/frames`（HTTP 分块流）——
   * 流里是**帧协议**（`[u32 len][u8 type][payload]`），
   * 这里解出**视频负载**（`[u64 pts][u8 flags][码流]`）再交给界面。
   */
  async function readFrames(
    sessionId: string,
    onFrame: (bytes: Uint8Array) => void,
    onInput?: (blocked: boolean) => void,
  ): Promise<() => void> {
    const url = `${baseUrl}/api/desktop/${encodeURIComponent(sessionId)}/frames`
    const response = await fetch(url, {
      headers: token ? { 'X-Meshlink-Token': token } : {},
    })
    if (!response.ok || !response.body) {
      throw {
        kind: 'daemon_down',
        message: `拉帧流失败（${response.status}）`,
      }
    }
    const reader = response.body.getReader()
    // **跨块的分帧**：一个帧可能横跨多个网络块。
    let pending = new Uint8Array(0)
    let stopped = false
    const pump = (async () => {
      while (!stopped) {
        const { done, value } = await reader.read()
        if (done) {
          // 流断了（没收到 `End`）：告诉界面，它会据此重连而不是停在最后一帧上。
          notifyClosed('disconnected')
          break
        }
        // 拼上上一块的尾巴。
        const merged = new Uint8Array(pending.length + value.length)
        merged.set(pending, 0)
        merged.set(value, pending.length)
        pending = merged
        // **能解出帧就解**。
        let offset = 0
        while (pending.length - offset >= 4) {
          const view = new DataView(
            pending.buffer,
            pending.byteOffset + offset,
            pending.byteLength - offset,
          )
          const length = view.getUint32(0, false)
          if (length === 0 || length > 16 * 1024 * 1024) {
            // 帧长不对 —— 后面都是坏的，停。
            offset = pending.length
            break
          }
          if (pending.length - offset < 4 + length) {
            // 还没收全，等下一块。
            break
          }
          const kind = pending[offset + 4]
          const payload = pending.slice(offset + 5, offset + 4 + length)
          if (kind === 0x03) {
            // 视频帧（`0x03`）。
            onFrame(payload)
          } else if (kind === 0x08 && payload.length >= 9) {
            // 心跳（`0x08`）：第 9 字节是输入状态（1 = 被系统拦了）。
            // **同一个状态不重复通知** —— 心跳很密，全推给界面会刷爆横幅。
            const blocked = payload[8] === 1
            notifyInput(blocked)
            onInput?.(blocked)
          } else if (kind === 0x09 && payload.length >= 1) {
            // 安全桌面状态（`0x09`）。
            stateHandler?.(payload[0] ?? 0)
          } else if (kind === 0x0e && payload.length >= 1) {
            // 隐私模式（`0x0E`）：负载 1 字节，0 = 关 / 1 = 开。
            const enabled = (payload[0] ?? 0) === 1
            lastPrivacyState = enabled
            privacyHandler?.(enabled)
          } else if (kind === 0x0b) {
            // 实际生效的显示参数（JSON）。
            try {
              const info = JSON.parse(new TextDecoder().decode(payload)) as {
                w?: number
                h?: number
                fps?: number
                bitrate_kbps?: number
                encoder?: string
              }
              displayHandler?.({
                w: info.w ?? 0,
                h: info.h ?? 0,
                fps: info.fps ?? 0,
                bitrate_kbps: info.bitrate_kbps ?? 0,
                encoder: info.encoder ?? '',
              })
            } catch {
              // 解不开就当没收到（下一次反馈/心跳会补）。
            }
          } else if (kind === 0x0c) {
            // 显示模式列表（JSON）。
            try {
              const modes = JSON.parse(new TextDecoder().decode(payload)) as RemoteDisplayMode[]
              displayModesHandler?.(modes)
            } catch {
              // 解不开就忽略。
            }
          } else if (kind === 0x0f && payload.length >= 6) {
            // 光标状态（`0x0F`）：`[u16 x][u16 y][u8 shape_id][u8 flags]`。
            const view = new DataView(
              payload.buffer,
              payload.byteOffset,
              payload.byteLength,
            )
            cursorHandler?.({
              x: view.getUint16(0, false),
              y: view.getUint16(2, false),
              shapeId: payload[4] ?? 0,
              visible: ((payload[5] ?? 0) & 0x01) !== 0,
            })
          } else if (kind === 0x10 && payload.length >= 5) {
            // 光标形状（`0x10`）：5 字节头 + RGBA 像素。
            cursorShapeHandler?.({
              shapeId: payload[0] ?? 0,
              width: payload[1] ?? 0,
              height: payload[2] ?? 0,
              hotX: (payload[3] ?? 0) << 24 >> 24,
              hotY: (payload[4] ?? 0) << 24 >> 24,
              rgba: payload.slice(5),
            })
          } else if (kind === 0x07) {
            // 结束帧（`0x07`）：负载是 JSON `{ reason }`。
            let reason = 'ended'
            try {
              reason = String(JSON.parse(new TextDecoder().decode(payload)).reason ?? 'ended')
            } catch {
              // 负载不是 JSON：按普通结束处理。
            }
            notifyClosed(reason)
            offset = pending.length
            break
          }
          offset += 4 + length
        }
        pending = pending.slice(offset)
      }
    })()
    void pump
    return () => {
      stopped = true
      void reader.cancel().catch(() => undefined)
    }
  }

  return {
    // Web 控制台连的是真守护进程：这些能力都有。
    capabilities: {
      portForwarding: true,
      diagnostics: true,
      supportBundle: true,
      // Web 控制台**只能看**（守护进程在 Session 0，抓不到屏，做不了被控）。
      remoteDesktop: 'view',
      // 网页里的东西没法替用户装新版本 —— 不做自动更新。
      autoUpdate: false,
    },

    getStatus: () => call<Status>({ method: 'status' }),
    getDevices: () => call<Device[]>({ method: 'devices' }),
    login: (input: AccountInput) =>
      call<void>({ method: 'login', params: accountParams(input) }),
    register: (input: AccountInput) =>
      call<void>({ method: 'register', params: accountParams(input) }),
    logout: () => call<void>({ method: 'logout' }),
    account: () => call<Account | null>({ method: 'account' }),
    renameDevice: (id: string, name: string) =>
      call<void>({ method: 'rename_device', params: { id, name } }),
    removeDevice: (id: string) =>
      call<void>({ method: 'remove_device', params: { id } }),
    setAlias: (alias: string) => call<void>({ method: 'set_alias', params: { alias } }),
    // Web 控制台本身就跑在守护进程里 —— 守护进程没起来的话，
    // 连这个页面都打不开，所以「拉起守护进程」在这里没有意义。
    startDaemon: async () => {
      throw {
        kind: 'daemon_down',
        message: '守护进程没在跑：Web 控制台是它提供的，先把守护进程（或服务）起起来',
      }
    },
    listForwards: () =>
      call<{ forwards: Forward[] }>({ method: 'forward_list' }).then((r) => r.forwards ?? []),
    addForward: (input: ForwardInput) =>
      call<void>({
        method: 'forward',
        params: { listen: input.listen, peer: input.peer, target: input.target },
      }),
    removeForward: (listen: string) =>
      call<void>({ method: 'forward_remove', params: { listen } }),
    ensureFirewall: () => call<FirewallInfo>({ method: 'ensure_firewall' }),
    doctor: () => call<DoctorReport>({ method: 'doctor' }),
    supportBundle: () => call<SupportBundle>({ method: 'support_bundle' }),
    speedTest: (peer: string, bytes?: number) =>
      call<SpeedTestResult>({ method: 'speed_test', params: { peer, bytes } }),
    networks: () => call<AccountNetwork[]>({ method: 'networks' }),
    createNetwork: (name: string) =>
      call<AccountNetwork>({ method: 'create_network', params: { name } }),
    joinNetwork: (joinKey: string) =>
      call<AccountNetwork>({ method: 'join_network', params: { join_key: joinKey } }),
    leaveNetwork: (networkId: string) =>
      call<void>({ method: 'leave_network', params: { network_id: networkId } }),
    switchNetwork: (networkId: string) =>
      call<void>({ method: 'switch_network', params: { network_id: networkId } }),
    switchToPersonalRoom: () => call<void>({ method: 'switch_to_personal_room' }),

    // ── 串流远程桌面（只做主控）──────────────────────────────────
    remoteDesktopStatus: () =>
      call<DesktopStatus>({ method: 'desktop_status' }),
    remoteDesktopOpen: async (
      input: RemoteDesktopOpenInput,
      onFrame?: (bytes: Uint8Array) => void,
      onInput?: (blocked: boolean) => void,
    ): Promise<RemoteDesktopSession> => {
      // 新会话开始：上一轮缓存的结束原因作废。
      pendingCloseReason = undefined
      // 新会话：输入状态从头算（上一轮的「被拦了」不能算数）。
      lastInputBlocked = undefined
      const session = await call<RemoteDesktopSession>({
        method: 'desktop_session_open',
        params: {
          peer: input.peer,
          // **必需字段要给默认值**：守护进程的 `DesktopSessionOpen`
          // 虽然已经 `#[serde(default)]`，但显式给出来更稳定。
          max_w: input.max_w ?? 0,
          max_h: input.max_h ?? 0,
          max_fps: input.max_fps ?? 30,
          bitrate_kbps: input.bitrate_kbps ?? 0,
          controls: input.controls ?? true,
          monitor: input.monitor ?? null,
          prefer_hw: input.prefer_hw ?? true,
          scale_mode: input.scale_mode ?? 'follow_viewer',
          viewer_w: input.viewer_w ?? 0,
          viewer_h: input.viewer_h ?? 0,
          // **能力位**：不声明的话被控端不会发 `SecureState` /
          // `SetDisplayAck` / `DisplayModeList` / `PrivacyState` ——
          // 界面就拿不到锁屏状态与隐私屏提示。
          caps: WEB_VIEWER_CAPS,
        },
      })
      if (onFrame) {
        stopFrames = await readFrames(session.session_id, onFrame, onInput)
      }
      return session
    },
    remoteDesktopInput: (sessionId: string, events: RemoteInputEvent[]) =>
      call<void>({
        method: 'desktop_session_input',
        params: { session_id: sessionId, events },
      }),
    remoteDesktopKeyframe: (sessionId: string) =>
      call<void>({
        method: 'desktop_session_keyframe',
        params: { session_id: sessionId },
      }),
    remoteDesktopSetDisplayMode: (
      sessionId: string,
      mode: { w: number; h: number; fps: number; restore: boolean },
    ) =>
      call<void>({
        method: 'desktop_session_display_mode',
        params: {
          session_id: sessionId,
          w: mode.w,
          h: mode.h,
          fps: mode.fps,
          restore: mode.restore,
        },
      }),
    remoteDesktopSetDisplay: (sessionId: string, input: RemoteDesktopSetDisplayInput) =>
      call<void>({
        method: 'desktop_session_display',
        params: {
          session_id: sessionId,
          scale_mode: input.scale_mode,
          w: input.w,
          h: input.h,
          fps: input.fps,
          bitrate_kbps: input.bitrate_kbps,
        },
      }),
    remoteDesktopFeedback: (sessionId: string, feedback: RemoteFeedback) =>
      call<void>({
        method: 'desktop_session_feedback',
        params: {
          session_id: sessionId,
          recv_frames: feedback.recv_frames,
          lost_frames: feedback.lost_frames,
          dec_ms: feedback.dec_ms,
          queue_ms: feedback.queue_ms,
        },
      }),
    onRemoteClosed: async (cb) => {
      closedHandler = cb
      // 订阅之前就到的那条结束原因补发一次。
      if (pendingCloseReason !== undefined) {
        const reason = pendingCloseReason
        pendingCloseReason = undefined
        cb(reason)
      }
      return () => {
        if (closedHandler === cb) {
          closedHandler = undefined
        }
      }
    },
    onRemoteState: async (cb) => {
      stateHandler = cb
      return () => {
        if (stateHandler === cb) {
          stateHandler = undefined
        }
      }
    },
    /**
     * 订阅被控端的输入状态（`true` = 输入被系统拦了：锁屏 / UAC 提权窗口）。
     *
     * **跟桌面端一个语义**：桌面端走 Tauri 事件，Web 端只有一条帧流 ——
     * 状态就在心跳帧（`0x08`）里，帧读到就更新。
     */
    onRemoteInput: async (cb) => {
      inputHandler = cb
      // 订阅之前到的输入状态补发一次。
      if (lastInputBlocked !== undefined) {
        cb(lastInputBlocked)
      }
      return () => {
        if (inputHandler === cb) {
          inputHandler = undefined
        }
      }
    },
    onRemotePrivacy: async (cb) => {
      privacyHandler = cb
      // 订阅之前到的隐私状态补发一次。
      if (lastPrivacyState !== undefined) {
        cb(lastPrivacyState)
      }
      return () => {
        if (privacyHandler === cb) {
          privacyHandler = undefined
        }
      }
    },
    onRemoteCursor: async (cb) => {
      cursorHandler = cb
      return () => {
        if (cursorHandler === cb) {
          cursorHandler = undefined
        }
      }
    },
    onRemoteCursorShape: async (cb) => {
      cursorShapeHandler = cb
      return () => {
        if (cursorShapeHandler === cb) {
          cursorShapeHandler = undefined
        }
      }
    },
    onRemoteLatency: async (cb) => {
      latencyHandler = cb
      return () => {
        if (latencyHandler === cb) {
          latencyHandler = undefined
        }
      }
    },
    remoteDesktopPing: (sessionId: string) =>
      call<void>({
        method: 'desktop_session_ping',
        params: { session_id: sessionId },
      }),
    onRemoteDisplay: async (cb) => {
      displayHandler = cb
      return () => {
        if (displayHandler === cb) {
          displayHandler = undefined
        }
      }
    },
    onRemoteDisplayModes: async (cb) => {
      displayModesHandler = cb
      return () => {
        if (displayModesHandler === cb) {
          displayModesHandler = undefined
        }
      }
    },
    remoteDesktopClose: (sessionId: string) => {
      // 先把 HTTP 帧流停掉，再关会话（否则流会一直挂着）。
      stopFrames?.()
      stopFrames = undefined
      pendingCloseReason = undefined
      return call<void>({
        method: 'desktop_session_close',
        params: { session_id: sessionId },
      })
    },
    onDevices: async (cb) =>
      subscribe((event) => {
        if (event.type === 'devices') cb(event.devices)
      }),
    onStatus: async (cb) =>
      subscribe((event) => {
        if (event.type === 'status') cb(event.status)
      }),
  }
}

/**
 * 账号入参的字段名。
 *
 * **不发空串的 network_id**：空串会被当成「一个 id 为空的网络」——
 * 以前登录就这样直接失败过。
 */
function accountParams(input: AccountInput): Record<string, unknown> {
  return {
    username: input.username,
    password: input.password,
    device_name: input.device_name ?? '',
    // 留空 = 用内置服务器。
    server: input.server ?? '',
    network_id: input.network_id || null,
  }
}
