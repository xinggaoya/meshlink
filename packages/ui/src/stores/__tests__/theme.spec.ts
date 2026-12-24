import { describe, expect, it, beforeEach } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import {
  readStoredMode,
  systemPrefersDark,
  THEME_STORAGE_KEY,
  useThemeStore,
} from '../theme'

describe('theme store', () => {
  beforeEach(() => {
    window.localStorage.clear()
    document.documentElement.removeAttribute('data-theme')
    setActivePinia(createPinia())
  })

  it('默认跟随系统', () => {
    const theme = useThemeStore()
    expect(theme.mode).toBe('system')
  })

  it('记住上次选的模式', () => {
    window.localStorage.setItem(THEME_STORAGE_KEY, 'dark')
    expect(readStoredMode()).toBe('dark')
  })

  it('存的值不认就当跟随系统', () => {
    window.localStorage.setItem(THEME_STORAGE_KEY, '花里胡哨')
    expect(readStoredMode()).toBe('system')
  })

  it('选深色就在文档上打标记', () => {
    const theme = useThemeStore()
    theme.setMode('dark')
    expect(theme.isDark).toBe(true)
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark')
  })

  it('选浅色就把标记去掉', () => {
    const theme = useThemeStore()
    theme.setMode('dark')
    theme.setMode('light')
    expect(theme.isDark).toBe(false)
    expect(document.documentElement.hasAttribute('data-theme')).toBe(false)
  })

  it('切换在浅色与深色之间来回', () => {
    const theme = useThemeStore()
    theme.toggle()
    expect(theme.isDark).toBe(true)
    theme.toggle()
    expect(theme.isDark).toBe(false)
  })

  it('选择要存下来', () => {
    const theme = useThemeStore()
    theme.setMode('dark')
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe('dark')
  })

  it('系统偏好在环境不支持时按浅色算', () => {
    // 测试环境里 matchMedia 可能不存在 —— 不能因此抛错。
    expect(typeof systemPrefersDark()).toBe('boolean')
  })
})
