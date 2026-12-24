/**
 * 组网状态机。
 *
 * 状态：loading | offline | needs_admin | logged_out | online
 * - loading     首次拉取中
 * - offline     守护进程不可达（后端错误码 daemon_down）
 * - needs_admin 需要管理员权限（后端错误码 needs_admin）
 * - logged_out  没有账号（没登录过或已退出）→ 显示登录页
 * - online      已登录账号，设备列表可用
 *
 * 桥接实现（{@link Bridge}）来自 `createApp(bridge)` 的注入，不含任何平台专有 API。
 */
import { computed, hasInjectionContext, inject, onScopeDispose, ref } from 'vue'
import { defineStore } from 'pinia'
import { bridgeKey, type Bridge } from '../bridge'
import { clampAlias } from '../api/alias'
import { sortDevices } from '../api/device'
import {
  errorKindOf,
  errorMessageOf,
  type Account,
  type AccountInput,
  type Device,
  type FirewallInfo,
  type Status,
} from '../api/types'

/** 组网状态。 */
export type MeshState = 'loading' | 'offline' | 'needs_admin' | 'logged_out' | 'online'

/** 动作结果。 */
export interface ActionResult {
  ok: boolean
  error?: string
  /** 成功时的一句提示（各平台做完的事不一样，界面原样显示）。 */
  hint?: string
}

/** 应用级桥接实现（由 `createApp` 安装）。 */
let installedBridge: Bridge | null = null

/** 显式覆盖的桥接实现（测试或脚本里手动指定）。 */
let overrideBridge: Bridge | null = null

/** 安装应用级桥接实现（`createApp` 调用）。 */
export function installBridge(bridge: Bridge): void {
  installedBridge = bridge
}

/** 覆盖当前生效的桥接实现，传 null 表示恢复默认。 */
export function setBridgeOverride(bridge: Bridge | null): void {
  overrideBridge = bridge
}

/**
 * 解析当前生效的桥接实现。
 *
 * 优先级：显式入参 → 手动覆盖 → 组件注入（`bridgeKey`）→ 应用级安装。
 *
 * 别的 store（端口转发）也用它，保证整个应用用的是同一个桥接实现。
 */
export function resolveBridge(explicit?: Bridge): Bridge {
  if (explicit) {
    return explicit
  }
  if (overrideBridge) {
    return overrideBridge
  }
  if (hasInjectionContext()) {
    const injected = inject(bridgeKey, null)
    if (injected) {
      return injected
    }
  }
  if (installedBridge) {
    return installedBridge
  }
  throw new Error('@meshlink/ui: 缺少桥接实现，请先调用 createApp(bridge)')
}

/** 归一化账号入参：账号名 / 设备名 / 服务器地址去空白，密码原样传。 */
function normalizeAccountInput(input: AccountInput): AccountInput {
  return {
    username: input.username.trim(),
    password: input.password,
    // 空串 = 由后端取本机名（见 AccountInput.device_name）。
    device_name: (input.device_name ?? '').trim(),
    // 空串 = 后端回落内置服务器（见 api/defaults.ts）。
    server: (input.server ?? '').trim(),
  }
}

const useMeshStoreBase = defineStore('mesh', () => {
  const bridge = resolveBridge()

  const state = ref<MeshState>('loading')
  const status = ref<Status | null>(null)
  const devices = ref<Device[]>([])
  const error = ref<string | null>(null)
  const busy = ref(false)
  /** 退出登录前记下的账号名（只在内存里，用来给登录页预填）。 */
  const lastUsername = ref('')

  const account = computed<Account | null>(() => status.value?.account ?? null)
  const username = computed(() => account.value?.username ?? '')
  const selfVip = computed(() => status.value?.vip ?? null)
  const selfAlias = computed(() => status.value?.alias ?? '')
  const conflict = computed(() => status.value?.conflict ?? null)
  /**
   * 防火墙入站放行的状态。
   *
   * `allowed === false` = 系统防火墙拦着入站 UDP → 打不通直连（只能走中继，延迟高）。
   */
  const firewall = computed<FirewallInfo | null>(() => status.value?.firewall ?? null)
  /** 入站 UDP 是不是**没**放行（界面要提醒用户授权）。 */
  const firewallBlocked = computed(() => firewall.value?.allowed === false)
  /** 入网被服务器拒绝的原因（房间密钥过期等）—— 有就要提示重新登录。 */
  const joinRejected = computed(() => status.value?.join_rejected ?? null)
  /**
   * 本机连上会合服务器了吗（`null` = 还没入网，无从判断）。
   *
   * 和「设备在线」是两件事：这是**本机**到服务端的状态。
   */
  const serverConnected = computed(() => status.value?.server_connected ?? null)
  const sortedDevices = computed(() => sortDevices(devices.value))
  const deviceCount = computed(() => devices.value.length)
  /** 本机的设备 ID（进本机详情页改名用）。 */
  const selfId = computed(() => {
    const self = devices.value.find((device) => device.is_self)
    return self?.id ?? status.value?.account?.device_id ?? ''
  })
  /**
   * 在线设备（账号服务器看得到它们）。
   *
   * **与「链路已建立」是两回事** —— 一个在线但链路断了的设备，
   * 在列表里仍然归到在线分组，但它的链路标签会显示「未连接」。
   */
  const onlineDevices = computed(() => devices.value.filter((device) => device.online))
  /** 离线设备（账号服务器看不到它们）。 */
  const offlineDevices = computed(() => devices.value.filter((device) => !device.online))
  const isOnline = computed(() => state.value === 'online')
  const isLoggedOut = computed(() => state.value === 'logged_out')

  /** 记录失败并落到对应状态。 */
  function fail(cause: unknown): void {
    const kind = errorKindOf(cause)
    error.value = errorMessageOf(cause) ?? null
    switch (kind) {
      case 'needs_admin':
        state.value = 'needs_admin'
        break
      case 'not_joined':
        // 后端还在用旧的 not_joined（= 没入网）；账号体系里它等价于「没账号」。
        devices.value = []
        state.value = 'logged_out'
        break
      default:
        status.value = null
        devices.value = []
        state.value = 'offline'
        break
    }
  }

  /**
   * 账号相关动作的失败：只记下原因，**不改状态**。
   *
   * 登录失败（密码不对、账号已存在等）时人还站在登录页上，
   * 不能把界面切到「未连接」。
   */
  function failAccount(cause: unknown, fallback: string): ActionResult {
    error.value = errorMessageOf(cause) ?? null
    return { ok: false, error: error.value ?? fallback }
  }

  /** 按 ID 找设备（详情页用）。 */
  function deviceById(id: string): Device | null {
    return devices.value.find((device) => device.id === id) ?? null
  }

  /** 应用后端推送的状态。 */
  function applyStatus(next: Status): void {
    status.value = next
    error.value = null
    if (!next.logged_in) {
      devices.value = []
      state.value = 'logged_out'
      return
    }
    state.value = 'online'
  }

  /** 拉取守护进程状态与设备列表。 */
  async function refresh(): Promise<void> {
    if (status.value === null) {
      state.value = 'loading'
    }
    try {
      const next = await bridge.getStatus()
      status.value = next
      error.value = null
      if (!next.logged_in) {
        devices.value = []
        state.value = 'logged_out'
        return
      }
      devices.value = await bridge.getDevices()
      state.value = 'online'
    } catch (cause) {
      fail(cause)
    }
  }

  /** 只刷新设备列表（改名 / 移除之后用）。 */
  async function refreshDevices(): Promise<void> {
    try {
      devices.value = await bridge.getDevices()
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
    }
  }

  /** 拉起守护进程后重新拉取状态。 */
  async function retry(): Promise<void> {
    busy.value = true
    try {
      await bridge.startDaemon()
    } catch (cause) {
      fail(cause)
      busy.value = false
      return
    }
    busy.value = false
    await refresh()
  }

  /** 登录（成功即入网）。 */
  async function login(input: AccountInput): Promise<ActionResult> {
    busy.value = true
    try {
      await bridge.login(normalizeAccountInput(input))
    } catch (cause) {
      busy.value = false
      return failAccount(cause, '登录失败')
    }
    busy.value = false
    await refresh()
    if (state.value !== 'online') {
      return { ok: false, error: error.value ?? '登录后未能入网' }
    }
    lastUsername.value = input.username.trim()
    return { ok: true }
  }

  /** 注册（自助注册，成功即入网）。 */
  async function register(input: AccountInput): Promise<ActionResult> {
    busy.value = true
    try {
      await bridge.register(normalizeAccountInput(input))
    } catch (cause) {
      busy.value = false
      return failAccount(cause, '注册失败')
    }
    busy.value = false
    await refresh()
    if (state.value !== 'online') {
      return { ok: false, error: error.value ?? '注册后未能入网' }
    }
    lastUsername.value = input.username.trim()
    return { ok: true }
  }

  /** 退出登录。 */
  async function logout(): Promise<ActionResult> {
    busy.value = true
    try {
      await bridge.logout()
    } catch (cause) {
      busy.value = false
      return failAccount(cause, '退出登录失败')
    }
    busy.value = false
    lastUsername.value = username.value
    await refresh()
    // 退出成功就落到 logged_out（刷新失败也不例外）：界面回登录页。
    devices.value = []
    state.value = 'logged_out'
    return { ok: true }
  }

  /** 忘掉记住的账号名（退出登录后不再预填）。 */
  function clearLastUsername(): void {
    lastUsername.value = ''
  }

  /** 查当前账号（后端没实现时保留状态里已有的账号信息）。 */
  async function loadAccount(): Promise<ActionResult> {
    try {
      const info = await bridge.account()
      if (info && status.value !== null) {
        status.value = { ...status.value, account: info }
      }
      return { ok: true }
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      return { ok: false, error: error.value ?? '读取账号失败' }
    }
  }

  /** 给账号里的设备改名。 */
  async function renameDevice(id: string, name: string): Promise<ActionResult> {
    const trimmed = name.trim()
    if (trimmed.length === 0) {
      return { ok: false, error: '设备名不能为空' }
    }
    busy.value = true
    try {
      await bridge.renameDevice(id, trimmed)
    } catch (cause) {
      busy.value = false
      return failAccount(cause, '重命名失败')
    }
    busy.value = false
    await refreshDevices()
    return { ok: true }
  }

  /** 移除账号里的设备（该设备的凭据作废）。 */
  async function removeDevice(id: string): Promise<ActionResult> {
    busy.value = true
    try {
      await bridge.removeDevice(id)
    } catch (cause) {
      busy.value = false
      return failAccount(cause, '移除失败')
    }
    busy.value = false
    await refreshDevices()
    return { ok: true }
  }

  /** 设置本机别名（别名规则见 api/alias.ts）。 */
  async function setAlias(raw: string): Promise<ActionResult> {
    const clamped = clampAlias(raw)
    if (!clamped.ok) {
      return { ok: false, error: clamped.error }
    }
    busy.value = true
    try {
      await bridge.setAlias(clamped.value)
    } catch (cause) {
      // 与登录 / 改名 / 移除一样：失败走同一条状态机（记下错误 + 落到对应状态），
      // 别在这里自己写一套。
      fail(cause)
      busy.value = false
      return { ok: false, error: error.value ?? '设置失败' }
    }
    busy.value = false
    if (status.value !== null) {
      status.value = { ...status.value, alias: clamped.value }
    }
    return { ok: true }
  }

  /**
   * 申请放行入站 UDP（防火墙）。
   *
   * 不放行的话打不通直连（只能走中继，延迟高）——
   * 这个症状光看设备列表看不出来，所以界面上给一个入口。
   */
  async function ensureFirewall(): Promise<ActionResult> {
    busy.value = true
    try {
      const info = await bridge.ensureFirewall()
      if (status.value !== null) {
        status.value = { ...status.value, firewall: info }
      }
      error.value = null
      busy.value = false
      if (info.allowed !== true) {
        return { ok: false, error: info.error ?? info.note ?? '放行失败' }
      }
      return { ok: true }
    } catch (cause) {
      busy.value = false
      return failAccount(cause, '申请放行失败')
    }
  }

  /** 订阅后端推送。 */
  const unlisteners: Array<() => void> = []
  void (async () => {
    try {
      unlisteners.push(
        await bridge.onDevices((list) => {
          devices.value = list
        }),
      )
      unlisteners.push(
        await bridge.onStatus((next) => {
          applyStatus(next)
        }),
      )
    } catch {
      /* 事件订阅失败不影响主流程 */
    }
  })()
  onScopeDispose(() => {
    unlisteners.forEach((off) => off())
    unlisteners.length = 0
  })

  return {
    state,
    status,
    devices,
    error,
    busy,
    account,
    username,
    lastUsername,
    selfVip,
    selfAlias,
    selfId,
    conflict,
    firewall,
    firewallBlocked,
    joinRejected,
    serverConnected,
    sortedDevices,
    deviceCount,
    onlineDevices,
    offlineDevices,
    deviceById,
    isOnline,
    isLoggedOut,
    refresh,
    refreshDevices,
    retry,
    ensureFirewall,
    login,
    register,
    logout,
    clearLastUsername,
    loadAccount,
    renameDevice,
    removeDevice,
    setAlias,
  }
})

/**
 * 取 store。可传入桥接实现（测试用假实现覆盖平台实现）。
 */
export function useMeshStore(bridge?: Bridge) {
  if (bridge) {
    setBridgeOverride(bridge)
  }
  return useMeshStoreBase()
}

/** store 实例类型。 */
export type MeshStore = ReturnType<typeof useMeshStore>
