<script setup lang="ts">
/**
 * 页面外壳：顶部标题栏 + 可选子栏 + 滚动内容区 + 主导航。
 *
 * - 移动端（<1024px）：顶部导航栏（含安全区避让）+ 内容区 + 底部 Tab 栏
 * - 桌面端（≥1024px）：左侧工作区导航栏 + 顶部工作台栏 + 居中限宽内容区
 */
import { computed } from 'vue'
import { useRouter } from 'vue-router'
import AppIcon from './AppIcon.vue'
import AppNav from './AppNav.vue'

const scrollTrigger = computed(() => {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return 'none'
  }
  return window.matchMedia('(hover: hover) and (pointer: fine)').matches ? 'hover' : 'none'
})

const props = withDefaults(
  defineProps<{
    /** 主标题。 */
    title: string
    /** 副标题（可选）。 */
    subtitle?: string
    /** 是否显示主导航（登录页不显示）。 */
    nav?: boolean
    /** 返回目标路由（不传则不显示返回按钮）。 */
    backTo?: string
    /** 是否紧凑无头模式（如登录页展示态）。 */
    headless?: boolean
  }>(),
  { subtitle: '', nav: true, backTo: '', headless: false },
)

const router = useRouter()

function goBack(): void {
  void router.push(props.backTo || '/devices')
}
</script>

<template>
  <div class="ml-shell" :class="{ 'ml-shell--no-nav': !nav }">
    <header v-if="!headless" class="ml-shell__header">
      <button
        v-if="backTo"
        class="ml-shell__back"
        type="button"
        aria-label="返回"
        @click="goBack"
      >
        <AppIcon name="arrow-left" :size="18" />
      </button>

      <div class="ml-shell__titles">
        <h1 class="ml-shell__title">{{ title }}</h1>
        <p v-if="subtitle" class="ml-shell__subtitle">{{ subtitle }}</p>
      </div>

      <div v-if="$slots.action" class="ml-shell__action">
        <slot name="action" />
      </div>
    </header>

    <main class="ml-shell__body">
      <n-scrollbar class="ml-shell__scroll" :trigger="scrollTrigger">
        <div class="ml-shell__content" :class="{ 'ml-shell__content--headless': headless }">
          <slot />
        </div>
      </n-scrollbar>
    </main>

    <AppNav v-if="nav" />
  </div>
</template>

<style scoped>
.ml-shell {
  display: grid;
  grid-template-areas:
    'header'
    'body'
    'nav';
  grid-template-columns: minmax(0, 1fr);
  grid-template-rows: auto minmax(0, 1fr) auto;
  height: 100%;
  min-width: 0;
  background: var(--ml-color-bg);
}

.ml-shell--no-nav {
  grid-template-areas:
    'header'
    'body';
  grid-template-rows: auto minmax(0, 1fr);
}

.ml-shell__header {
  grid-area: header;
  display: flex;
  align-items: center;
  gap: var(--ml-space-3);
  min-width: 0;
  min-height: var(--ml-layout-header);
  padding: calc(env(safe-area-inset-top) + var(--ml-space-3)) var(--ml-layout-gutter)
    var(--ml-space-3);
  background: var(--ml-color-bg);
}

.ml-shell__back {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 34px;
  height: 34px;
  border: 1px solid var(--ml-color-border);
  border-radius: var(--ml-radius-sm);
  background: var(--ml-color-surface);
  color: var(--ml-color-text);
  cursor: pointer;
  flex-shrink: 0;
  transition:
    background var(--ml-duration-fast) var(--ml-ease),
    border-color var(--ml-duration-fast) var(--ml-ease);
}

.ml-shell__back::after {
  content: '';
  position: absolute;
  inset: -5px;
}

.ml-shell__back:hover {
  background: var(--ml-color-surface-sunken);
  border-color: var(--ml-color-border-strong);
}

.ml-shell__titles {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
  flex: 1 1 auto;
}

.ml-shell__title {
  font-size: var(--ml-size-title);
  font-weight: var(--ml-weight-bold);
  letter-spacing: -0.02em;
  line-height: 1.25;
  color: var(--ml-color-text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ml-shell__subtitle {
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ml-shell__action {
  margin-left: auto;
  display: flex;
  align-items: center;
  gap: var(--ml-space-2);
  flex-shrink: 0;
}

.ml-shell__body {
  grid-area: body;
  min-width: 0;
  min-height: 0;
  overflow: hidden;
}

.ml-shell__scroll {
  height: 100%;
}

.ml-shell__content {
  padding: var(--ml-space-1) var(--ml-layout-gutter) var(--ml-space-6);
}

.ml-shell__content--headless {
  padding-top: calc(env(safe-area-inset-top) + var(--ml-space-4));
}

@media (min-width: 1024px) {
  .ml-shell {
    grid-template-areas:
      'nav header'
      'nav body';
    grid-template-columns: var(--ml-layout-rail) minmax(0, 1fr);
    grid-template-rows: auto minmax(0, 1fr);
  }

  .ml-shell--no-nav {
    grid-template-areas:
      'header'
      'body';
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: auto minmax(0, 1fr);
  }

  .ml-shell__header {
    background: var(--ml-color-surface);
    border-bottom: 1px solid var(--ml-color-border);
    padding: var(--ml-space-4) var(--ml-space-6);
  }

  .ml-shell__content {
    padding: var(--ml-space-6) var(--ml-space-6) var(--ml-space-8);
    max-width: var(--ml-layout-content-max);
    margin: 0 auto;
  }

  .ml-shell__content--headless {
    min-height: 100%;
    display: flex;
    flex-direction: column;
    justify-content: center;
  }
}
</style>
