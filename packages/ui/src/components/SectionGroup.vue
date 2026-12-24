<script setup lang="ts">
/**
 * 可折叠分组容器（支持可选右侧操作插槽）。
 */
import { ref } from 'vue'
import AppIcon from './AppIcon.vue'

const props = withDefaults(
  defineProps<{
    /** 分组标题。 */
    title: string
    /** 分组内的数量。 */
    count?: number
    /** 初始是否展开。 */
    defaultOpen?: boolean
  }>(),
  { count: 0, defaultOpen: undefined },
)

const emit = defineEmits<{
  (event: 'update:open', open: boolean): void
}>()

const open = ref(props.defaultOpen ?? true)

function toggle(): void {
  open.value = !open.value
  emit('update:open', open.value)
}
</script>

<template>
  <section class="ml-group">
    <div class="ml-group__header">
      <button
        class="ml-group__toggle"
        type="button"
        :aria-expanded="open"
        @click="toggle"
      >
        <AppIcon
          class="ml-group__arrow"
          :name="open ? 'chevron-down' : 'chevron-right'"
          :size="16"
        />
        <span class="ml-group__title">{{ title }}</span>
        <span class="ml-count">{{ count }}</span>
      </button>

      <div v-if="$slots.action" class="ml-group__action">
        <slot name="action" />
      </div>
    </div>

    <div v-if="open" class="ml-group__body">
      <slot />
    </div>
  </section>
</template>

<style scoped>
.ml-group {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-3);
}

.ml-group__header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-3);
}

.ml-group__toggle {
  display: inline-flex;
  align-items: center;
  gap: var(--ml-space-2);
  min-height: 36px;
  padding: 0 var(--ml-space-1) 0 0;
  border: none;
  background: none;
  color: var(--ml-color-text);
  font-family: inherit;
  font-size: var(--ml-size-section);
  font-weight: var(--ml-weight-semibold);
  text-align: left;
  cursor: pointer;
  flex: 1 1 auto;
}

.ml-group__arrow {
  color: var(--ml-color-text-subtle);
  flex-shrink: 0;
}

.ml-group__action {
  display: flex;
  align-items: center;
  gap: var(--ml-space-2);
  flex-shrink: 0;
}

.ml-group__body {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-2);
}
</style>
