import type { Bridge } from '../../bridge'
import type {
  Account,
  AccountInput,
  AccountNetwork,
  Device,
  DoctorReport,
  SpeedTestResult,
  SupportBundle,
  FirewallInfo,
  Forward,
  ForwardInput,
  RemoteDesktopOpenInput,
  RemoteDesktopSession,
  RemoteDesktopSetDisplayInput,
  RemoteDisplayMode,
  RemoteFeedback,
  RemoteInputEvent,
  Status,
  UpdateInfo,
  UpdateProgress,
} from '../../api/types'

/** 账号信息样本。 */
export const sampleAccount: Account = {
  account_id: 'acct-1',
  username: 'alice',
  device_id: 'node-1',
  device_name: '本机',
}

/** 没登录时的状态样本。 */
export const loggedOutStatus: Status = {
  logged_in: false,
  account: null,
  node_id: 'node-1',
  alias: '本机',
  vip: null,
  public: null,
  tun: null,
  conflict: null,
  network_id: null,
  version: '0.1.0',
}

/** 已登录的状态样本。 */
export const loggedInStatus: Status = {
  ...loggedOutStatus,
  logged_in: true,
  account: sampleAccount,
  vip: '100.66.0.1',
  public: '203.0.113.10:41234',
  tun: { iface: 'meshlink0', addr: '100.66.0.1', mtu: 1380 },
}

/** 共享网络样本。 */
export const sampleNetwork: AccountNetwork = {
  id: 'net.0123456789abcdef',
  name: '家里',
  role: 'owner',
  member_count: 2,
  device_count: 3,
  join_key: 'join-key-1',
  room_key: 'room-key-1',
  room_id: 'room-id-1',
}

/** 设备样本。 */
export const sampleDevice: Device = {
  id: 'peer-1',
  alias: '笔记本',
  vip: '100.66.0.2',
  online: true,
  path: 'direct',
  is_self: false,
}

/** 离线设备样本（账号里有，但链路层没有它）。 */
export const offlineDevice: Device = {
  id: 'peer-2',
  alias: '台式机',
  vip: null,
  online: false,
  path: null,
  is_self: false,
}

/** 假 Bridge 的可配置项。 */
export interface FakeBridgeOptions {
  getStatus?: () => Promise<Status>
  getDevices?: () => Promise<Device[]>
  login?: (input: AccountInput) => Promise<void>
  register?: (input: AccountInput) => Promise<void>
  logout?: () => Promise<void>
  account?: () => Promise<Account | null>
  renameDevice?: (id: string, name: string) => Promise<void>
  removeDevice?: (id: string) => Promise<void>
  setAlias?: (alias: string) => Promise<void>
  startDaemon?: () => Promise<void>
  ensureFirewall?: () => Promise<FirewallInfo>
  listForwards?: () => Promise<Forward[]>
  addForward?: (input: ForwardInput) => Promise<void>
  removeForward?: (listen: string) => Promise<void>
  doctor?: () => Promise<DoctorReport>
  exportSupportBundle?: () => Promise<SupportBundle>
  speedTest?: (peer: string, bytes?: number) => Promise<SpeedTestResult>
  networks?: () => Promise<AccountNetwork[]>
  createNetwork?: (name: string) => Promise<AccountNetwork>
  joinNetwork?: (joinKey: string) => Promise<AccountNetwork>
  leaveNetwork?: (networkId: string) => Promise<void>
  switchNetwork?: (networkId: string) => Promise<void>
  switchToPersonalRoom?: () => Promise<void>
  /** 平台能力（默认支持端口转发）。 */
  portForwarding?: boolean
  /** 平台能力（默认支持诊断）。 */
  diagnostics?: boolean
  /** 平台能力（默认支持导出支持包）。 */
  supportBundle?: boolean
  /** 平台能力（串流远程桌面；默认 `both`）。 */
  remoteDesktop?: 'view' | 'host' | 'both'
  /** 平台能力（自动更新；默认支持）。 */
  autoUpdate?: boolean
  /** 平台能力（开机自启；默认不支持 —— 只有桌面端有）。 */
  autostart?: boolean
  /** 开机自启：读系统里的状态。 */
  autostartStatus?: () => Promise<boolean>
  /** 开机自启：开 / 关。 */
  setAutostart?: (enabled: boolean) => Promise<void>
  /** 串流：开会话的结果。 */
  remoteDesktopOpen?: (
    input: RemoteDesktopOpenInput,
    onFrame?: (bytes: Uint8Array) => void,
  ) => Promise<RemoteDesktopSession>
  /** 输入状态订阅的钩子（测试里用它触发「对方锁屏」）。 */
  onRemoteInput?: (cb: (blocked: boolean) => void) => Promise<() => void>
  /** 安全桌面状态订阅的钩子（测试里用它触发「登录界面」）。 */
  onRemoteState?: (cb: (state: number) => void) => Promise<() => void>
  /** 隐私屏状态订阅的钩子（测试里用它触发「对方开了隐私屏」）。 */
  onRemotePrivacy?: (cb: (enabled: boolean) => void) => Promise<() => void>
  /** 「会话被对方结束」订阅的钩子（测试里用它触发自动重连）。 */
  onRemoteClosed?: (cb: (reason: string) => void) => Promise<() => void>
  /** 串流：送输入事件。 */
  remoteDesktopInput?: (
    sessionId: string,
    events: RemoteInputEvent[],
  ) => Promise<void>
  /** 串流：请求关键帧。 */
  remoteDesktopKeyframe?: (sessionId: string) => Promise<void>
  remoteDesktopSetDisplay?: (
    sessionId: string,
    input: RemoteDesktopSetDisplayInput,
  ) => Promise<void>
  remoteDesktopSetDisplayMode?: (
    sessionId: string,
    mode: { w: number; h: number; fps: number; restore: boolean },
  ) => Promise<void>
  /** 串流：上报反馈。 */
  remoteDesktopFeedback?: (
    sessionId: string,
    feedback: RemoteFeedback,
  ) => Promise<void>
  /** 串流：关会话。 */
  remoteDesktopClose?: (sessionId: string) => Promise<void>
  /** 自动更新：查版本。 */
  checkUpdate?: () => Promise<UpdateInfo>
  /** 自动更新：下载。 */
  downloadUpdate?: () => Promise<void>
  /** 自动更新：装。 */
  installUpdate?: () => Promise<string>
  /** 自动更新：订阅进度。 */
  onUpdateProgress?: (cb: (progress: UpdateProgress) => void) => Promise<() => void>
  /** 自动更新：订阅「发现了新版本」。 */
  onUpdateAvailable?: (cb: (info: UpdateInfo) => void) => Promise<() => void>
}

/** 假 Bridge 记录下来的调用。 */
export interface FakeBridgeCalls {
  login: AccountInput[]
  register: AccountInput[]
  logout: number
  account: number
  renameDevice: Array<{ id: string; name: string }>
  removeDevice: string[]
  setAlias: string[]
  startDaemon: number
  ensureFirewall: number
  listForwards: number
  addForward: ForwardInput[]
  removeForward: string[]
  doctor: number
  supportBundle: number
  speedTest: number
  networks: number
  createNetwork: string[]
  joinNetwork: string[]
  leaveNetwork: string[]
  switchNetwork: string[]
  switchToPersonalRoom: number
  remoteDesktopStatus: number
  remoteDesktopOpen: RemoteDesktopOpenInput[]
  remoteDesktopInput: Array<{ sessionId: string; events: RemoteInputEvent[] }>
  remoteDesktopKeyframe: string[]
  remoteDesktopSetDisplay: { sessionId: string; input: RemoteDesktopSetDisplayInput }[]
  remoteDesktopSetDisplayMode: {
    sessionId: string
    mode: { w: number; h: number; fps: number; restore: boolean }
  }[]
  remoteDesktopFeedback: string[]
  remoteDesktopClose: string[]
  checkUpdate: number
  downloadUpdate: number
  installUpdate: number
  autostartStatus: number
  setAutostart: boolean[]
}

/** 假 Bridge：记录调用，可推送事件。 */
export interface FakeBridge extends Bridge {
  calls: FakeBridgeCalls
  emitDevices: (devices: Device[]) => void
  emitStatus: (status: Status) => void
  emitDisplayModes: (modes: RemoteDisplayMode[]) => void
  emitPrivacy: (enabled: boolean) => void
  emitUpdateProgress: (progress: UpdateProgress) => void
  emitUpdateAvailable: (info: UpdateInfo) => void
}

/** 构造假 Bridge（不发真实请求）。 */
export function createFakeBridge(options: FakeBridgeOptions = {}): FakeBridge {
  const calls: FakeBridgeCalls = {
    login: [],
    register: [],
    logout: 0,
    account: 0,
    renameDevice: [],
    removeDevice: [],
    setAlias: [],
    startDaemon: 0,
    ensureFirewall: 0,
    listForwards: 0,
    addForward: [],
    removeForward: [],
    doctor: 0,
    supportBundle: 0,
    speedTest: 0,
    networks: 0,
    createNetwork: [],
    joinNetwork: [],
    leaveNetwork: [],
    switchNetwork: [],
    switchToPersonalRoom: 0,
    remoteDesktopStatus: 0,
    remoteDesktopOpen: [],
    remoteDesktopInput: [],
    remoteDesktopKeyframe: [],
    remoteDesktopSetDisplay: [],
    remoteDesktopSetDisplayMode: [],
    remoteDesktopFeedback: [],
    remoteDesktopClose: [],
    checkUpdate: 0,
    downloadUpdate: 0,
    installUpdate: 0,
    autostartStatus: 0,
    setAutostart: [],
  }
  /** 登录 / 注册成功后，状态就变成「已登录」。 */
  let loggedIn = false
  const deviceHandlers: Array<(devices: Device[]) => void> = []
  const statusHandlers: Array<(status: Status) => void> = []
  const displayModeHandlers: Array<(modes: RemoteDisplayMode[]) => void> = []
  const privacyHandlers: Array<(enabled: boolean) => void> = []
  const updateProgressHandlers: Array<(progress: UpdateProgress) => void> = []
  const updateAvailableHandlers: Array<(info: UpdateInfo) => void> = []

  return {
    calls,
    capabilities: {
      portForwarding: options.portForwarding ?? true,
      diagnostics: options.diagnostics ?? true,
      supportBundle: options.supportBundle ?? true,
      remoteDesktop: options.remoteDesktop ?? 'both',
      autoUpdate: options.autoUpdate ?? true,
      autostart: options.autostart ?? false,
    },
    getStatus:
      options.getStatus ?? (async () => (loggedIn ? loggedInStatus : loggedOutStatus)),
    getDevices: options.getDevices ?? (async () => []),
    login: async (input: AccountInput) => {
      calls.login.push(input)
      if (options.login) {
        await options.login(input)
      }
      loggedIn = true
    },
    register: async (input: AccountInput) => {
      calls.register.push(input)
      if (options.register) {
        await options.register(input)
      }
      loggedIn = true
    },
    logout: async () => {
      calls.logout += 1
      if (options.logout) {
        await options.logout()
      }
      loggedIn = false
    },
    account: async () => {
      calls.account += 1
      if (options.account) {
        return await options.account()
      }
      return loggedIn ? sampleAccount : null
    },
    renameDevice: async (id: string, name: string) => {
      calls.renameDevice.push({ id, name })
      if (options.renameDevice) {
        await options.renameDevice(id, name)
      }
    },
    removeDevice: async (id: string) => {
      calls.removeDevice.push(id)
      if (options.removeDevice) {
        await options.removeDevice(id)
      }
    },
    setAlias: async (alias: string) => {
      calls.setAlias.push(alias)
      if (options.setAlias) {
        await options.setAlias(alias)
      }
    },
    startDaemon: async () => {
      calls.startDaemon += 1
      if (options.startDaemon) {
        await options.startDaemon()
      }
    },
    ensureFirewall: async () => {
      calls.ensureFirewall += 1
      if (options.ensureFirewall) {
        return await options.ensureFirewall()
      }
      return { mode: 'auto', configured: true, allowed: true, error: null, note: null }
    },
    listForwards: async () => {
      calls.listForwards += 1
      if (options.listForwards) {
        return await options.listForwards()
      }
      return []
    },
    addForward: async (input: ForwardInput) => {
      calls.addForward.push(input)
      if (options.addForward) {
        await options.addForward(input)
      }
    },
    removeForward: async (listen: string) => {
      calls.removeForward.push(listen)
      if (options.removeForward) {
        await options.removeForward(listen)
      }
    },
    doctor: async () => {
      calls.doctor += 1
      if (options.doctor) {
        return await options.doctor()
      }
      return { checks: [] }
    },
    speedTest: async (peer: string) => {
      calls.speedTest += 1
      if (options.speedTest) {
        return await options.speedTest(peer)
      }
      return {
        peer,
        bytes: 8 * 1024 * 1024,
        elapsed_ms: 1000,
        mbps: 67.1,
        path: 'direct',
      }
    },
    networks: async () => {
      calls.networks += 1
      if (options.networks) {
        return await options.networks()
      }
      return []
    },
    createNetwork: async (name: string) => {
      calls.createNetwork.push(name)
      if (options.createNetwork) {
        return await options.createNetwork(name)
      }
      return sampleNetwork
    },
    joinNetwork: async (joinKey: string) => {
      calls.joinNetwork.push(joinKey)
      if (options.joinNetwork) {
        return await options.joinNetwork(joinKey)
      }
      return sampleNetwork
    },
    leaveNetwork: async (networkId: string) => {
      calls.leaveNetwork.push(networkId)
      if (options.leaveNetwork) {
        await options.leaveNetwork(networkId)
      }
    },
    switchNetwork: async (networkId: string) => {
      calls.switchNetwork.push(networkId)
      if (options.switchNetwork) {
        await options.switchNetwork(networkId)
      }
    },
    switchToPersonalRoom: async () => {
      calls.switchToPersonalRoom += 1
      if (options.switchToPersonalRoom) {
        await options.switchToPersonalRoom()
      }
    },
    supportBundle: async () => {
      calls.supportBundle += 1
      if (options.exportSupportBundle) {
        return await options.exportSupportBundle()
      }
      return { path: 'C:\temp\meshlink-support.zip', files: ['doctor.json'] }
    },
    remoteDesktopStatus: async () => {
      calls.remoteDesktopStatus += 1
      return { host: false, host_caps: null, sessions: [] }
    },
    remoteDesktopOpen: async (input, onFrame) => {
      calls.remoteDesktopOpen.push(input)
      if (options.remoteDesktopOpen) {
        return await options.remoteDesktopOpen(input, onFrame)
      }
      return { session_id: 'ds.fake', w: 1920, h: 1080, fps: 30 }
    },
    onRemoteInput: async (cb) => {
      if (options.onRemoteInput) {
        return await options.onRemoteInput(cb)
      }
      return () => undefined
    },
    onRemoteState: async (cb) => {
      if (options.onRemoteState) {
        return await options.onRemoteState(cb)
      }
      return () => undefined
    },
    onRemotePrivacy: async (cb) => {
      privacyHandlers.push(cb)
      return () => {
        const index = privacyHandlers.indexOf(cb)
        if (index >= 0) {
          privacyHandlers.splice(index, 1)
        }
      }
    },
    onRemoteClosed: async (cb) => {
      if (options.onRemoteClosed) {
        return await options.onRemoteClosed(cb)
      }
      return () => undefined
    },
    remoteDesktopInput: async (sessionId, events) => {
      calls.remoteDesktopInput.push({ sessionId, events })
      if (options.remoteDesktopInput) {
        await options.remoteDesktopInput(sessionId, events)
      }
    },
    remoteDesktopKeyframe: async (sessionId) => {
      calls.remoteDesktopKeyframe.push(sessionId)
      if (options.remoteDesktopKeyframe) {
        await options.remoteDesktopKeyframe(sessionId)
      }
    },
    remoteDesktopSetDisplay: async (sessionId, input) => {
      calls.remoteDesktopSetDisplay.push({ sessionId, input })
      if (options.remoteDesktopSetDisplay) {
        await options.remoteDesktopSetDisplay(sessionId, input)
      }
    },
    onRemoteDisplayModes: async (cb) => {
      displayModeHandlers.push(cb)
      return () => {
        const index = displayModeHandlers.indexOf(cb)
        if (index >= 0) {
          displayModeHandlers.splice(index, 1)
        }
      }
    },
    remoteDesktopSetDisplayMode: async (sessionId, mode) => {
      calls.remoteDesktopSetDisplayMode.push({ sessionId, mode })
      if (options.remoteDesktopSetDisplayMode) {
        await options.remoteDesktopSetDisplayMode(sessionId, mode)
      }
    },
    remoteDesktopFeedback: async (sessionId, feedback) => {
      calls.remoteDesktopFeedback.push(sessionId)
      if (options.remoteDesktopFeedback) {
        // **把真实的反馈传下去** —— 测试要看的正是它被整成了什么样。
        await options.remoteDesktopFeedback(sessionId, feedback)
      }
    },
    remoteDesktopClose: async (sessionId) => {
      calls.remoteDesktopClose.push(sessionId)
      if (options.remoteDesktopClose) {
        await options.remoteDesktopClose(sessionId)
      }
    },
    onDevices: async (cb) => {
      deviceHandlers.push(cb)
      return () => {
        deviceHandlers.splice(deviceHandlers.indexOf(cb), 1)
      }
    },
    checkUpdate: async () => {
      calls.checkUpdate += 1
      if (options.checkUpdate) {
        return await options.checkUpdate()
      }
      return { version: null, notes: '', file: null, size: 0, ready: false }
    },
    downloadUpdate: async () => {
      calls.downloadUpdate += 1
      if (options.downloadUpdate) {
        await options.downloadUpdate()
      }
    },
    installUpdate: async () => {
      calls.installUpdate += 1
      if (options.installUpdate) {
        await options.installUpdate()
      }
      return '安装程序已启动'
    },
    onUpdateProgress: async (cb) => {
      if (options.onUpdateProgress) {
        return await options.onUpdateProgress(cb)
      }
      updateProgressHandlers.push(cb)
      return () => {
        const index = updateProgressHandlers.indexOf(cb)
        if (index >= 0) {
          updateProgressHandlers.splice(index, 1)
        }
      }
    },
    autostartStatus: async () => {
      calls.autostartStatus += 1
      return await (options.autostartStatus?.() ?? false)
    },
    setAutostart: async (enabled: boolean) => {
      calls.setAutostart.push(enabled)
      if (options.setAutostart) {
        await options.setAutostart(enabled)
      }
    },
    onUpdateAvailable: async (cb) => {
      if (options.onUpdateAvailable) {
        return await options.onUpdateAvailable(cb)
      }
      updateAvailableHandlers.push(cb)
      return () => {
        const index = updateAvailableHandlers.indexOf(cb)
        if (index >= 0) {
          updateAvailableHandlers.splice(index, 1)
        }
      }
    },
    onStatus: async (cb) => {
      statusHandlers.push(cb)
      return () => {
        statusHandlers.splice(statusHandlers.indexOf(cb), 1)
      }
    },
    emitDevices: (devices: Device[]) => {
      deviceHandlers.forEach((handler) => handler(devices))
    },
    emitStatus: (status: Status) => {
      statusHandlers.forEach((handler) => handler(status))
    },
    emitPrivacy: (enabled: boolean) => {
      privacyHandlers.forEach((handler) => handler(enabled))
    },
    emitDisplayModes: (modes: RemoteDisplayMode[]) => {
      displayModeHandlers.forEach((handler) => handler(modes))
    },
    emitUpdateProgress: (progress: UpdateProgress) => {
      updateProgressHandlers.forEach((handler) => handler(progress))
    },
    emitUpdateAvailable: (info: UpdateInfo) => {
      updateAvailableHandlers.forEach((handler) => handler(info))
    },
  }
}

/** 构造后端错误载荷。 */
export function bridgeError(
  kind: 'daemon_down' | 'needs_admin' | 'not_joined' | 'api',
  message?: string,
) {
  return message === undefined ? { kind } : { kind, message }
}
