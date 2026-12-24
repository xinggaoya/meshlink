/**
 * 共享网络的状态。
 *
 * 一个网络可以有多个人加入，各人的设备在同一张网里互相可见。
 * 平台支不支持由 {@link Bridge.capabilities} 与桥接方法有没有说了算 ——
 * 安卓端没有守护进程，也就没有网络管理（见 `apps/android/src/bridge.ts`）。
 */
import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import { errorMessageOf, type AccountNetwork } from '../api/types'
import { resolveBridge } from './mesh'
import type { ActionResult } from './mesh'

const useNetworkStoreBase = defineStore('network', () => {
  const bridge = resolveBridge()

  /** 我加入的共享网络。 */
  const networks = ref<AccountNetwork[]>([])
  /** 正在读 / 写。 */
  const busy = ref(false)
  /** 最近一次失败的原因。 */
  const error = ref<string | null>(null)
  /** 当前所在的网络（null = 还没进任何网络）。 */
  const currentId = ref<string | null>(null)

  /** 当前平台支不支持共享网络。 */
  const supported = computed(() => typeof bridge.networks === 'function')

  /** 当前所在的网络。 */
  const current = computed(
    () => networks.value.find((network) => network.id === currentId.value) ?? null,
  )

  /** 读一次网络列表。 */
  async function load(): Promise<ActionResult> {
    if (!supported.value) {
      return { ok: false, error: '当前平台不支持共享网络' }
    }
    busy.value = true
    try {
      networks.value = await bridge.networks!()
      error.value = null
      busy.value = false
      return { ok: true }
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      busy.value = false
      return { ok: false, error: error.value ?? '读取网络列表失败' }
    }
  }

  /** 创建一个共享网络，成功后刷新列表。 */
  async function create(name: string): Promise<ActionResult> {
    if (!supported.value) {
      return { ok: false, error: '当前平台不支持共享网络' }
    }
    busy.value = true
    try {
      const network = await bridge.createNetwork!(name)
      error.value = null
      busy.value = false
      await load()
      currentId.value = network.id
      return { ok: true }
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      busy.value = false
      return { ok: false, error: error.value ?? '创建网络失败' }
    }
  }

  /** 用加入口令加入一个共享网络，成功后刷新列表。 */
  async function join(joinKey: string): Promise<ActionResult> {
    if (!supported.value) {
      return { ok: false, error: '当前平台不支持共享网络' }
    }
    busy.value = true
    try {
      const network = await bridge.joinNetwork!(joinKey)
      error.value = null
      busy.value = false
      await load()
      currentId.value = network.id
      return { ok: true }
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      busy.value = false
      return { ok: false, error: error.value ?? '加入网络失败' }
    }
  }

  /** 退出一个共享网络，成功后刷新列表。 */
  async function leave(networkId: string): Promise<ActionResult> {
    if (!supported.value) {
      return { ok: false, error: '当前平台不支持共享网络' }
    }
    busy.value = true
    try {
      await bridge.leaveNetwork!(networkId)
      error.value = null
      busy.value = false
      await load()
      if (currentId.value === networkId) {
        currentId.value = null
      }
      return { ok: true }
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      busy.value = false
      return { ok: false, error: error.value ?? '退出网络失败' }
    }
  }

  /** 切换到另一个共享网络（**不用密码**）。 */
  async function switchTo(networkId: string): Promise<ActionResult> {
    if (!supported.value || typeof bridge.switchNetwork !== 'function') {
      return { ok: false, error: '当前平台不支持切换网络' }
    }
    busy.value = true
    try {
      await bridge.switchNetwork(networkId)
      error.value = null
      busy.value = false
      currentId.value = networkId
      return { ok: true }
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      busy.value = false
      return { ok: false, error: error.value ?? '切换网络失败' }
    }
  }

  /**
   * **切回账号自己的房间**（退出共享网络，回到「同账号设备都在这里」那张网）。
   *
   * 账号自己的房间是**默认**（登录就在这里）；共享网络是给
   * 「多个人一起用」准备的额外空间。
   */
  async function switchToPersonal(): Promise<ActionResult> {
    if (!supported.value || typeof bridge.switchToPersonalRoom !== 'function') {
      return { ok: false, error: '当前平台不支持切换网络' }
    }
    busy.value = true
    try {
      await bridge.switchToPersonalRoom()
      error.value = null
      busy.value = false
      currentId.value = null
      return { ok: true }
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      busy.value = false
      return { ok: false, error: error.value ?? '切换网络失败' }
    }
  }

  return {
    networks,
    busy,
    error,
    currentId,
    current,
    supported,
    load,
    create,
    join,
    leave,
    switchTo,
    switchToPersonal,
  }
})

/** 共享网络状态（`useNetworkStore`）。 */
export const useNetworkStore = useNetworkStoreBase

/** 共享网络状态的类型。 */
export type NetworkStore = ReturnType<typeof useNetworkStoreBase>
