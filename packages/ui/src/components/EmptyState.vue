<script setup lang="ts">
/**
 * 空状态占位卡片：图标 + 标题 + 简短事实描述 + 可选动作区。
 */
import AppIcon from './AppIcon.vue'
import type { IconName } from './icons'

withDefaults(
  defineProps<{
    /** 标题。 */
    title: string
    /** 补充说明。 */
    description?: string
    /** 图标名。 */
    icon?: IconName
  }>(),
  { description: '', icon: 'devices' },
)
</script>

<template>
  <div class="ml-empty-state">
    <span class="ml-empty-state__icon">
      <AppIcon :name="icon" :size="24" />
    </span>
    <p class="ml-empty-state__title">{{ title }}</p>
    <p v-if="description" class="ml-empty-state__desc">{{ description }}</p>
    <div v-if="$slots.action" class="ml-empty-state__action">
      <slot name="action" />
    </div>
  </div>
</template>

<style scoped>
.ml-empty-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--ml-space-2);
  padding: var(--ml-space-8) var(--ml-space-5);
  border-radius: var(--ml-radius-md);
  border: 1px dashed var(--ml-color-border-strong);
  background: var(--ml-color-surface);
  text-align: center;
}

.ml-empty-state__icon {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 48px;
  height: 48px;
  border-radius: var(--ml-radius-md);
  background: var(--ml-color-surface-sunken);
  color: var(--ml-color-text-muted);
  margin-bottom: var(--ml-space-1);
}

.ml-empty-state__title {
  font-size: var(--ml-size-item);
  font-weight: var(--ml-weight-semibold);
  color: var(--ml-color-text);
}

.ml-empty-state__desc {
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
  max-width: 36ch;
}

.ml-empty-state__action {
  margin-top: var(--ml-space-2);
}
</style>
