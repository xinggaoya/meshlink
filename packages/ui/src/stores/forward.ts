/**
 * 端口转发的状态。
 *
 * 与账号状态解耦：只有登录之后才会去加载规则。
 * 平台支不支持由 {@link Bridge.capabilities} 说了算 ——
 * 安卓端没有守护进程，也就没有转发表与端口监听器（见 `apps/android/src/bridge.ts`）。
 */
import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import { errorMessageOf, type Forward, type ForwardInput } from '../api/types'
import { resolveBridge } from './mesh'
import type { ActionResult } from './mesh'

const useForwardStoreBase = defineStore('forward', () => {
  const bridge = resolveBridge()

  /** 当前的转发规则。 */
  const rules = ref<Forward[]>([])
  /** 正在读 / 写。 */
  const busy = ref(false)
  /** 最近一次失败的原因。 */
  const error = ref<string | null>(null)

  /** 当前平台支不支持端口转发。 */
  const supported = computed(() => bridge.capabilities?.portForwarding === true)

  /** 读一次规则列表。 */
  async function load(): Promise<ActionResult> {
    if (!supported.value) {
      return { ok: false, error: '当前平台不支持端口转发' }
    }
    busy.value = true
    try {
      rules.value = await bridge.listForwards()
      error.value = null
      busy.value = false
      return { ok: true }
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      busy.value = false
      return { ok: false, error: error.value ?? '读取转发规则失败' }
    }
  }

  /** 加一条规则，成功后刷新列表。 */
  async function add(input: ForwardInput): Promise<ActionResult> {
    if (!supported.value) {
      return { ok: false, error: '当前平台不支持端口转发' }
    }
    busy.value = true
    try {
      await bridge.addForward(input)
      error.value = null
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      busy.value = false
      return { ok: false, error: error.value ?? '新建转发失败' }
    }
    busy.value = false
    await load()
    return { ok: true }
  }

  /** 删一条规则（按监听地址），成功后刷新列表。 */
  async function remove(listen: string): Promise<ActionResult> {
    if (!supported.value) {
      return { ok: false, error: '当前平台不支持端口转发' }
    }
    busy.value = true
    try {
      await bridge.removeForward(listen)
      error.value = null
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      busy.value = false
      return { ok: false, error: error.value ?? '删除转发失败' }
    }
    busy.value = false
    await load()
    return { ok: true }
  }

  return {
    rules,
    busy,
    error,
    supported,
    load,
    add,
    remove,
  }
})

/** 取 store。可传入桥接实现（测试用假实现覆盖平台实现）。 */
export function useForwardStore() {
  return useForwardStoreBase()
}

/** store 实例类型。 */
export type ForwardStore = ReturnType<typeof useForwardStore>
