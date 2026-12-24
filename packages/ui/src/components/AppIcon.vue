<script setup lang="ts">
/**
 * 内联 SVG 图标。
 *
 * **为什么不引图标库**：需要的图标不到 30 个，自己画一套反而更小、
 * 不用管 tree-shaking，也不用给三个 App 分别装依赖。
 *
 * 图标是**装饰性**的，一律 `aria-hidden`；纯图标按钮自己带 `aria-label`。
 */
import { computed } from 'vue'
import { ICON_PATHS, type IconName } from './icons'

const props = withDefaults(
  defineProps<{
    /** 图标名。 */
    name: IconName
    /** 边长（像素）。 */
    size?: number
  }>(),
  { size: 20 },
)

/**
 * 实际要画的 path。
 *
 * 认不出的图标名画空并提醒一声 —— 不报错（免得整个页面挂掉），
 * 但也不能一声不响（那是拼错了名字）。
 */
const paths = computed(() => {
  const found = ICON_PATHS[props.name]
  if (found === undefined) {
    console.warn(`[AppIcon] 不认得的图标名：${String(props.name)}`)
    return []
  }
  return found
})
</script>

<template>
  <svg
    class="ml-icon"
    :width="size"
    :height="size"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    stroke-width="1.6"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
    focusable="false"
  >
    <path v-for="(d, index) in paths" :key="index" :d="d" />
  </svg>
</template>

<style scoped>
.ml-icon {
  display: block;
  flex: 0 0 auto;
}
</style>
