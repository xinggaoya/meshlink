/**
 * 诊断的状态。
 *
 * 诊断 = 逐项体检：账号 / 网卡 / 路由 / 防火墙 / 链路，
 * 每项给结论（正常 / 警告 / 失败 / 跳过）与下一步该做什么。
 *
 * 平台支不支持由 {@link Bridge.capabilities} 说了算 ——
 * 安卓端没有守护进程，判不出结论（见 `apps/android/src/bridge.ts`）。
 */
import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import { errorMessageOf, type DoctorCheck, type DoctorStatus } from '../api/types'
import { resolveBridge } from './mesh'
import type { ActionResult } from './mesh'

const useDoctorStoreBase = defineStore('doctor', () => {
  const bridge = resolveBridge()

  /** 各项检查的结果。 */
  const checks = ref<DoctorCheck[]>([])
  /** 正在跑。 */
  const busy = ref(false)
  /** 最近一次失败的原因。 */
  const error = ref<string | null>(null)

  /** 当前平台支不支持诊断。 */
  const supported = computed(
    () => bridge.capabilities?.diagnostics === true && typeof bridge.doctor === 'function',
  )

  /** 跑一遍诊断。 */
  async function run(): Promise<ActionResult> {
    if (!supported.value) {
      error.value = '当前平台不支持诊断'
      return { ok: false, error: error.value }
    }
    busy.value = true
    try {
      const report = await bridge.doctor?.()
      checks.value = report?.checks ?? []
      error.value = null
      busy.value = false
      return { ok: true }
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      busy.value = false
      return { ok: false, error: error.value ?? '诊断失败' }
    }
  }

  /** 当前平台支不支持导出支持包。 */
  const canExport = computed(
    () =>
      bridge.capabilities?.supportBundle === true &&
      typeof bridge.supportBundle === 'function',
  )

  /** 导出支持包（zip），返回它的路径。 */
  async function exportBundle(): Promise<{ ok: boolean; path?: string; error?: string }> {
    if (!canExport.value) {
      return { ok: false, error: '当前平台不支持导出支持包' }
    }
    try {
      const bundle = await bridge.supportBundle?.()
      error.value = null
      return { ok: true, path: bundle?.path }
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      return { ok: false, error: error.value ?? '导出失败' }
    }
  }

  /** 各结论的条数（给界面做摘要）。 */
  const counts = computed(() => {
    const result: Record<DoctorStatus, number> = { ok: 0, warn: 0, fail: 0, skip: 0 }
    checks.value.forEach((check) => {
      result[check.status] = (result[check.status] ?? 0) + 1
    })
    return result
  })

  /** 有没有失败项。 */
  const hasFailure = computed(() => counts.value.fail > 0)

  return {
    checks,
    busy,
    error,
    supported,
    canExport,
    counts,
    hasFailure,
    run,
    exportBundle,
  }
})

/** 取 store。 */
export function useDoctorStore() {
  return useDoctorStoreBase()
}

/** store 实例类型。 */
export type DoctorStore = ReturnType<typeof useDoctorStore>
