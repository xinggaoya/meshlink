<script setup lang="ts">
/**
 * 桌面端自定义标题栏（无边框窗口）。
 *
 * 保持拖拽区（`data-tauri-drag-region`）仅加在品牌区与中间空白区，
 * 不包裹右侧窗口控制按钮。
 */
import { onMounted, onUnmounted, ref } from 'vue'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { BrandMark, BRAND_NAME } from '@meshlink/ui'

function currentWindow() {
  try {
    return getCurrentWindow()
  } catch {
    return null
  }
}

const appWindow = currentWindow()
const maximized = ref(false)
let unlisten: (() => void) | null = null

async function syncMaximized(): Promise<void> {
  if (appWindow === null) {
    return
  }
  try {
    maximized.value = await appWindow.isMaximized()
  } catch {
    /* 窗口未就绪时忽略 */
  }
}

onMounted(async () => {
  await syncMaximized()
  if (appWindow !== null) {
    try {
      unlisten = await appWindow.onResized(() => void syncMaximized())
    } catch {
      /* 忽略事件订阅失败 */
    }
  }
})

onUnmounted(() => {
  unlisten?.()
  unlisten = null
})

async function minimize(): Promise<void> {
  await appWindow?.minimize()
}

async function toggleMaximize(): Promise<void> {
  await appWindow?.toggleMaximize()
  await syncMaximized()
}

async function close(): Promise<void> {
  await appWindow?.hide()
}
</script>

<template>
  <header class="ml-titlebar">
    <div class="ml-titlebar__brand" data-tauri-drag-region>
      <BrandMark class="ml-titlebar__logo" :size="18" variant="tile" />
      <span class="ml-titlebar__name">{{ BRAND_NAME }}</span>
    </div>

    <div class="ml-titlebar__drag" data-tauri-drag-region />

    <div class="ml-titlebar__controls">
      <button
        class="ml-titlebar__btn"
        type="button"
        aria-label="最小化"
        @click="minimize"
      >
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
          <rect x="0" y="4.5" width="10" height="1" fill="currentColor" />
        </svg>
      </button>

      <button
        class="ml-titlebar__btn"
        type="button"
        :aria-label="maximized ? '还原' : '最大化'"
        @click="toggleMaximize"
      >
        <svg v-if="maximized" width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
          <rect x="0.5" y="2.5" width="7" height="7" rx="1" fill="none" stroke="currentColor" />
          <path
            d="M2.5 2.5V1.5a1 1 0 0 1 1-1h5a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1h-1"
            fill="none"
            stroke="currentColor"
          />
        </svg>
        <svg v-else width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
          <rect x="0.5" y="0.5" width="9" height="9" rx="1" fill="none" stroke="currentColor" />
        </svg>
      </button>

      <button
        class="ml-titlebar__btn ml-titlebar__btn--close"
        type="button"
        aria-label="关闭"
        @click="close"
      >
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
          <path d="M1 1l8 8M9 1l-8 8" fill="none" stroke="currentColor" stroke-width="1.1" />
        </svg>
      </button>
    </div>
  </header>
</template>

<style scoped>
.ml-titlebar {
  display: flex;
  align-items: stretch;
  height: 36px;
  background: var(--ml-color-surface);
  border-bottom: 1px solid var(--ml-color-border);
  user-select: none;
}

.ml-titlebar__brand {
  display: flex;
  align-items: center;
  gap: var(--ml-space-2);
  padding: 0 var(--ml-space-4);
}

.ml-titlebar__logo {
  border-radius: 5px;
}

.ml-titlebar__name {
  font-size: 12px;
  font-weight: var(--ml-weight-semibold);
  letter-spacing: 0.01em;
  color: var(--ml-color-text);
}

.ml-titlebar__drag {
  flex: 1 1 auto;
  min-width: 0;
}

.ml-titlebar__controls {
  display: flex;
  align-items: stretch;
}

.ml-titlebar__btn {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 46px;
  border: none;
  background: none;
  color: var(--ml-color-text-muted);
  cursor: pointer;
  transition:
    background var(--ml-duration-fast) var(--ml-ease),
    color var(--ml-duration-fast) var(--ml-ease);
}

.ml-titlebar__btn:hover {
  background: var(--ml-color-surface-sunken);
  color: var(--ml-color-text);
}

.ml-titlebar__btn--close:hover {
  background: #c42b1c;
  color: #ffffff;
}
</style>
