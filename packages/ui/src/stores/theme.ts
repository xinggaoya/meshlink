/**
 * 主题（浅色 / 深色 / 跟随系统）。
 *
 * **为什么不用 `prefers-color-scheme` 自动切**：用户要能**自己选**。
 * 「跟随系统」只是三个选项之一。
 *
 * 选择记在 `localStorage`（`meshlink.theme`），下次打开还是这个。
 * 生效方式：在 `<html>` 上打 `data-theme="dark"` —— CSS 变量据此切换
 * （见 `styles/tokens.css`），Naive UI 的主题则由 `App.vue` 绑定。
 */
import { computed, ref, watch } from 'vue'
import { defineStore } from 'pinia'

/** 主题模式。 */
export type ThemeMode = 'light' | 'dark' | 'system'

/** 存储键。 */
export const THEME_STORAGE_KEY = 'meshlink.theme'

/** 读之前保存的主题（读不到就按「跟随系统」）。 */
export function readStoredMode(): ThemeMode {
  try {
    const raw = window.localStorage.getItem(THEME_STORAGE_KEY)
    if (raw === 'light' || raw === 'dark' || raw === 'system') {
      return raw
    }
  } catch {
    // 隐私模式下 localStorage 可能不可用 —— 不影响使用。
  }
  return 'system'
}

/** 系统当前是不是深色。 */
export function systemPrefersDark(): boolean {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-color-scheme: dark)').matches
  )
}

const useThemeStoreBase = defineStore('theme', () => {
  /** 用户选的模式。 */
  const mode = ref<ThemeMode>(readStoredMode())

  /** 系统当前是不是深色（跟随系统时用）。 */
  const systemDark = ref(systemPrefersDark())

  /** 实际生效的是不是深色。 */
  const isDark = computed(() =>
    mode.value === 'system' ? systemDark.value : mode.value === 'dark',
  )

  /** 把当前模式写到 `<html>` 上（CSS 变量据此切换）。 */
  function applyToDocument(): void {
    if (typeof document === 'undefined') {
      return
    }
    const root = document.documentElement
    if (isDark.value) {
      root.setAttribute('data-theme', 'dark')
    } else {
      root.removeAttribute('data-theme')
    }
  }

  /** 改模式（**立刻**记住并生效，别等下一帧 —— 那一帧会闪一下浅色）。 */
  function setMode(next: ThemeMode): void {
    mode.value = next
    try {
      window.localStorage.setItem(THEME_STORAGE_KEY, next)
    } catch {
      // 存不下就算了（不影响本次会话）。
    }
    applyToDocument()
  }

  /** 在浅色与深色之间切换（跟随系统 → 先按当前实际值切）。 */
  function toggle(): void {
    setMode(isDark.value ? 'light' : 'dark')
  }

  // 跟随系统时，系统变了也要跟着变。
  watch(systemDark, () => {
    if (mode.value === 'system') {
      applyToDocument()
    }
  })

  // 启动时先落到文档上（避免第一帧是浅色再跳深色）。
  applyToDocument()

  return {
    mode,
    isDark,
    setMode,
    toggle,
  }
})

/** 取 store。 */
export function useThemeStore() {
  return useThemeStoreBase()
}

/** store 实例类型。 */
export type ThemeStore = ReturnType<typeof useThemeStore>
