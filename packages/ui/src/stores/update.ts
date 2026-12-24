/**
 * 自动更新的状态。
 *
 * 流程：**查** → （有新版）**下载** → （下完）**安装**。
 *
 * * 查：问后端「有没有新版本」；
 * * 下载：后台跑，进度走事件；
 * * 安装：把下载好的安装包跑起来，**用户在系统安装器里点下一步**。
 *
 * 平台支不支持由 {@link Bridge.capabilities} 与桥接方法有没有说了算 ——
 * Web 控制台不支持（浏览器自己管更新）。
 */
import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import { errorMessageOf, type UpdateInfo, type UpdateProgress } from '../api/types'
import { resolveBridge } from './mesh'
import type { ActionResult } from './mesh'

const useUpdateStoreBase = defineStore('update', () => {
  const bridge = resolveBridge()

  /** 本机版本号。 */
  const currentVersion = ref('')
  /** 新版本号（`null` = 已是最新，或还没查）。 */
  const version = ref<string | null>(null)
  /** 更新说明。 */
  const notes = ref('')
  /** 安装包文件名。 */
  const file = ref<string | null>(null)
  /** 安装包大小（字节）。 */
  const size = ref(0)
  /** 安装包是不是已经下载好（可以装了）。 */
  const ready = ref(false)
  /** 正在查 / 下载。 */
  const busy = ref(false)
  /** 正在下载（与 `busy` 分开：查的时候也是 `busy`，但不该显示进度条）。 */
  const downloading = ref(false)
  /** 下载进度（0-100）。 */
  const percent = ref(0)
  /** 已下载 / 总大小（字节）。 */
  const downloaded = ref(0)
  const total = ref(0)
  /** 最近一次失败的原因。 */
  const error = ref<string | null>(null)

  /** 当前平台支不支持自动更新。 */
  const supported = computed(
    () => typeof bridge.checkUpdate === 'function' && bridge.capabilities?.autoUpdate === true,
  )

  /** 有没有新版本。 */
  const available = computed(() => version.value !== null)

  /** 把后端回的更新信息填进来。 */
  function apply(info: UpdateInfo): void {
    version.value = info.version
    notes.value = info.notes
    file.value = info.file
    size.value = info.size
    ready.value = info.ready
  }

  /** 把进度事件填进来。 */
  function applyProgress(progress: UpdateProgress): void {
    downloaded.value = progress.downloaded
    total.value = progress.total
    percent.value = progress.percent
    if (progress.done) {
      ready.value = true
      busy.value = false
      downloading.value = false
      percent.value = 100
    }
  }

  /** 查一次有没有新版本。 */
  async function check(): Promise<ActionResult> {
    if (!supported.value) {
      return { ok: false, error: '当前平台不支持自动更新' }
    }
    busy.value = true
    try {
      const info = await bridge.checkUpdate!()
      apply(info)
      error.value = null
      busy.value = false
      return { ok: true }
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      busy.value = false
      return { ok: false, error: error.value ?? '检查更新失败' }
    }
  }

  /** 下载新版本（后台跑，进度走事件）。 */
  async function download(): Promise<ActionResult> {
    if (!supported.value) {
      return { ok: false, error: '当前平台不支持自动更新' }
    }
    busy.value = true
    downloading.value = true
    error.value = null
    percent.value = 0
    downloaded.value = 0
    try {
      await bridge.downloadUpdate!()
      return { ok: true }
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      busy.value = false
      downloading.value = false
      return { ok: false, error: error.value ?? '下载更新失败' }
    }
  }

  /** 把下载好的安装包跑起来（用户在系统安装器里点下一步）。 */
  async function install(): Promise<ActionResult> {
    if (!supported.value) {
      return { ok: false, error: '当前平台不支持自动更新' }
    }
    busy.value = true
    try {
      // 后端回一句给用户看的话（各平台做完的事不一样）。
      const hint = await bridge.installUpdate!()
      error.value = null
      busy.value = false
      return { ok: true, hint }
    } catch (cause) {
      error.value = errorMessageOf(cause) ?? null
      busy.value = false
      return { ok: false, error: error.value ?? '启动安装程序失败' }
    }
  }

  /** 订阅后端推来的进度与新版本通知（页面挂载时调一次）。 */
  async function subscribe(): Promise<void> {
    if (!supported.value) {
      return
    }
    if (bridge.onUpdateProgress) {
      await bridge.onUpdateProgress((progress) => applyProgress(progress))
    }
    if (bridge.onUpdateAvailable) {
      await bridge.onUpdateAvailable((info) => apply(info))
    }
  }

  return {
    currentVersion,
    version,
    notes,
    file,
    size,
    ready,
    busy,
    downloading,
    percent,
    downloaded,
    total,
    error,
    supported,
    available,
    check,
    download,
    install,
    subscribe,
    apply,
    applyProgress,
  }
})

/** 自动更新状态机。 */
export const useUpdateStore = useUpdateStoreBase

export type UpdateStore = ReturnType<typeof useUpdateStoreBase>
