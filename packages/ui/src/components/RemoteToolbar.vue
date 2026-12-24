<script setup lang="ts">
/**
 * 串流查看器的悬浮工具栏。
 *
 * **只放高频操作**：返回、对方名字、链路状态、刷新画面、全屏、断开。
 * 低频设置项（分辨率、帧率、画质、显示器）都在悬浮设置面板里 ——
 * 工具栏塞太满会挤掉状态信息，也不好在窄屏上排布。
 *
 * **文案克制**：只放标签、数据与标准占位符，不加解释性备注。
 */
import { computed } from 'vue'

const props = defineProps<{
  /** 对端名字。 */
  peerName: string
  /** 链路状态（`direct` / `relay` / `connecting`）。 */
  path: string | null
  /** 实际分辨率宽。 */
  width: number | null
  /** 实际分辨率高。 */
  height: number | null
  /** 实际帧率。 */
  fps: number | null
  /** 正在断开。 */
  closing?: boolean
}>()

const emit = defineEmits<{
  (event: 'close'): void
  (event: 'keyframe'): void
  (event: 'fullscreen'): void
}>()

/** 链路状态的中文标签。 */
const pathLabel = computed(() => {
  if (props.path === 'direct') {
    return '直连'
  }
  if (props.path === 'relay') {
    return '中继'
  }
  if (props.path === 'connecting') {
    return '连接中'
  }
  return '未连接'
})

/** 分辨率的标签。 */
const sizeLabel = computed(() => {
  if (!props.width || !props.height) {
    return '—'
  }
  return `${props.width}×${props.height}`
})
</script>

<template>
  <div class="ml-toolbar">
    <div class="ml-toolbar__group">
      <button class="ml-toolbar__back" type="button" @click="emit('close')">返回</button>
      <span class="ml-toolbar__peer">{{ peerName }}</span>
    </div>

    <div class="ml-toolbar__group ml-toolbar__stats">
      <span class="ml-toolbar__stat">{{ pathLabel }}</span>
      <span class="ml-toolbar__stat">{{ sizeLabel }}</span>
      <span v-if="fps" class="ml-toolbar__stat">{{ fps }} fps</span>
    </div>

    <div class="ml-toolbar__group">
      <button class="ml-toolbar__action" type="button" @click="emit('keyframe')">
        刷新画面
      </button>
      <button class="ml-toolbar__action" type="button" @click="emit('fullscreen')">
        全屏
      </button>
      <button
        class="ml-toolbar__action ml-toolbar__action--danger"
        type="button"
        :disabled="closing"
        @click="emit('close')"
      >
        断开
      </button>
    </div>
  </div>
</template>

<style scoped>
.ml-toolbar {
  position: absolute;
  top: var(--ml-space-3);
  left: var(--ml-space-3);
  right: var(--ml-space-3);
  z-index: 2;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-3);
  padding: var(--ml-space-2) var(--ml-space-3);
  border-radius: var(--ml-radius-md);
  background: var(--ml-color-surface);
  border: 1px solid var(--ml-color-border);
  box-shadow: var(--ml-shadow-card);
  transition: opacity var(--ml-duration-base) var(--ml-ease);
}

/* 全屏时鼠标静止后淡出（移回顶部即恢复）。 */
.ml-toolbar--hidden {
  opacity: 0;
  pointer-events: none;
}

.ml-toolbar__group {
  display: flex;
  align-items: center;
  gap: var(--ml-space-3);
  min-width: 0;
}

.ml-toolbar__peer {
  font-size: var(--ml-size-item);
  font-weight: 600;
  color: var(--ml-color-text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ml-toolbar__stats {
  flex: 0 1 auto;
}

.ml-toolbar__stat {
  font-family: var(--ml-font-mono);
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
}

.ml-toolbar__back,
.ml-toolbar__action {
  border: 1px solid var(--ml-color-border);
  background: var(--ml-color-surface);
  color: var(--ml-color-text);
  border-radius: var(--ml-radius-sm);
  padding: var(--ml-space-1) var(--ml-space-3);
  font-size: var(--ml-size-body);
  cursor: pointer;
  transition: background var(--ml-duration-fast) var(--ml-ease), border-color var(--ml-duration-fast) var(--ml-ease);
}

.ml-toolbar__back:hover,
.ml-toolbar__action:hover:not(:disabled) {
  background: var(--ml-color-surface-elevated);
  border-color: var(--ml-color-border-strong);
}

.ml-toolbar__action:disabled {
  opacity: 0.5;
  cursor: default;
}

.ml-toolbar__action--danger {
  color: var(--ml-color-danger);
}

@media (max-width: 1023px) {
  .ml-toolbar {
    flex-wrap: wrap;
  }

  .ml-toolbar__stats {
    order: 3;
    width: 100%;
  }
}
</style>
