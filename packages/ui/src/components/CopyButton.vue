<script setup lang="ts">
/**
 * 一键复制按钮（图标或紧凑胶囊），带短暂的成功对勾反馈。
 */
import { onBeforeUnmount, ref } from 'vue'
import AppIcon from './AppIcon.vue'
import { copyText } from '../api/clipboard'

const props = withDefaults(
  defineProps<{
    /** 要复制的文本。 */
    value: string
    /** 可选显示标签（不传则为纯图标按钮）。 */
    label?: string
    /** 无障碍名称。 */
    ariaLabel?: string
    /** 是否禁用。 */
    disabled?: boolean
    /** 图标尺寸。 */
    iconSize?: number
  }>(),
  { label: '', ariaLabel: '复制', disabled: false, iconSize: 15 },
)

const emit = defineEmits<{
  (event: 'copied', value: string): void
  (event: 'failed', value: string): void
}>()

const copied = ref(false)
let timer: ReturnType<typeof setTimeout> | null = null

onBeforeUnmount(() => {
  if (timer !== null) {
    clearTimeout(timer)
    timer = null
  }
})

async function handleCopy(): Promise<void> {
  if (props.disabled || !props.value) {
    return
  }
  const ok = await copyText(props.value)
  if (!ok) {
    emit('failed', props.value)
    return
  }
  copied.value = true
  emit('copied', props.value)
  if (timer !== null) {
    clearTimeout(timer)
  }
  timer = setTimeout(() => {
    copied.value = false
    timer = null
  }, 1500)
}
</script>

<template>
  <button
    class="ml-copy-btn"
    :class="{
      'ml-copy-btn--pill': Boolean(label),
      'ml-copy-btn--copied': copied,
    }"
    type="button"
    :disabled="disabled || !value"
    :aria-label="ariaLabel"
    @click.stop="handleCopy"
  >
    <AppIcon :name="copied ? 'check' : 'copy'" :size="iconSize" />
    <span v-if="label" class="ml-copy-btn__label">{{ copied ? '已复制' : label }}</span>
  </button>
</template>

<style scoped>
.ml-copy-btn {
  position: relative;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: var(--ml-space-1);
  width: 32px;
  height: 32px;
  padding: 0;
  border: 1px solid transparent;
  border-radius: var(--ml-radius-sm);
  background: var(--ml-color-surface-sunken);
  color: var(--ml-color-text-muted);
  font-family: inherit;
  font-size: var(--ml-size-caption);
  font-weight: var(--ml-weight-medium);
  cursor: pointer;
  transition:
    background var(--ml-duration-fast) var(--ml-ease),
    border-color var(--ml-duration-fast) var(--ml-ease),
    color var(--ml-duration-fast) var(--ml-ease);
}

/* 扩大触摸命中区至 44px。 */
.ml-copy-btn::after {
  content: '';
  position: absolute;
  inset: -6px;
}

.ml-copy-btn--pill {
  width: auto;
  height: 30px;
  padding: 0 var(--ml-space-2);
  border-color: var(--ml-color-border);
  background: var(--ml-color-surface);
}

.ml-copy-btn:hover:not(:disabled) {
  background: var(--ml-color-border);
  color: var(--ml-color-text);
}

.ml-copy-btn--pill:hover:not(:disabled) {
  background: var(--ml-color-surface-elevated);
  border-color: var(--ml-color-border-strong);
}

.ml-copy-btn--copied {
  background: var(--ml-color-success-soft);
  border-color: var(--ml-color-success);
  color: var(--ml-color-success);
}

.ml-copy-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.ml-copy-btn__label {
  white-space: nowrap;
}
</style>
