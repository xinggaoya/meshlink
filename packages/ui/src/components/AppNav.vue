<script setup lang="ts">
/**
 * 主导航（响应式双形态）。
 *
 * - 移动端（<1024px）：底部固定 Tab 栏，保留核心 3 个高频入口，支持安全区适配。
 * - 桌面端（≥1024px）：左侧工作区导航栏，包含当前网络状态摘要、主导航、
 *   桌面端快捷工具入口（如诊断）、本机节点卡片与主题快速切换。
 *
 * 同一个组件内由 CSS 断点控制展示，不重复路由与无障碍语义。
 */
import { computed, getCurrentInstance } from 'vue'
import { useRoute } from 'vue-router'
import AppIcon from './AppIcon.vue'
import CopyButton from './CopyButton.vue'
import type { IconName } from './icons'
import { useMeshStore } from '../stores/mesh'
import { useNetworkStore } from '../stores/network'
import { useDoctorStore } from '../stores/doctor'
import { useThemeStore } from '../stores/theme'

const route = useRoute()

/** 独立单测仅注入 router 时可能没有 Pinia 或 Bridge，按需读取 store。 */
function tryStores() {
  const instance = getCurrentInstance()
  if (!instance?.appContext.config.globalProperties.$pinia) {
    return null
  }
  try {
    return {
      mesh: useMeshStore(),
      network: useNetworkStore(),
      doctor: useDoctorStore(),
      theme: useThemeStore(),
    }
  } catch {
    return null
  }
}

const stores = tryStores()

/** 主导航项（移动端与桌面端共用）。 */
const PRIMARY_ITEMS: Array<{ to: string; label: string; icon: IconName }> = [
  { to: '/devices', label: '我的设备', icon: 'devices' },
  { to: '/assist', label: '远程协助', icon: 'monitor' },
  { to: '/me', label: '我的', icon: 'user' },
]

function isActive(to: string): boolean {
  return route.path === to || route.path.startsWith(`${to}/`)
}

const activePath = computed(() => {
  if (isActive('/diagnostics') && stores?.doctor.supported) {
    return '/diagnostics'
  }
  const matched = PRIMARY_ITEMS.find((item) => isActive(item.to))
  return matched?.to ?? ''
})

const currentNetworkLabel = computed(() => {
  if (!stores) {
    return '个人网络'
  }
  const id = stores.mesh.status?.network_id
  if (!id) {
    return '个人网络'
  }
  return stores.network.networks.find((item) => item.id === id)?.name ?? '共享网络'
})

const connectionTone = computed<'ok' | 'warn' | 'off'>(() => {
  if (!stores) {
    return 'ok'
  }
  if (stores.mesh.state === 'offline' || stores.mesh.state === 'needs_admin') {
    return 'off'
  }
  if (stores.mesh.serverConnected === false || stores.mesh.conflict || stores.mesh.joinRejected) {
    return 'warn'
  }
  return 'ok'
})

const connectionLabel = computed(() => {
  if (!stores) {
    return '已就绪'
  }
  if (stores.mesh.state === 'loading') {
    return '连接中'
  }
  if (stores.mesh.state === 'offline') {
    return '未连接'
  }
  if (stores.mesh.state === 'needs_admin') {
    return '需要授权'
  }
  if (stores.mesh.serverConnected === false) {
    return '会合重连中'
  }
  return '已接入'
})
</script>

<template>
  <nav class="ml-nav" aria-label="主导航">
    <!-- 桌面端工作区网络概览（移动端隐藏） -->
    <div v-if="stores" class="ml-nav__workspace">
      <div class="ml-nav__ws-row">
        <span class="ml-nav__ws-dot" :class="`ml-nav__ws-dot--${connectionTone}`" aria-hidden="true" />
        <span class="ml-nav__ws-state">{{ connectionLabel }}</span>
        <span v-if="stores.mesh.deviceCount > 0" class="ml-nav__ws-count">
          {{ stores.mesh.onlineDevices.length }}/{{ stores.mesh.deviceCount }}
        </span>
      </div>
      <div class="ml-nav__ws-net" :title="currentNetworkLabel">
        <AppIcon name="layers" :size="14" />
        <span class="ml-nav__ws-net-name">{{ currentNetworkLabel }}</span>
      </div>
    </div>

    <div class="ml-nav__group">
      <router-link
        v-for="item in PRIMARY_ITEMS"
        :key="item.to"
        class="ml-nav__item"
        :class="{ 'ml-nav__item--active': activePath === item.to }"
        :to="item.to"
        :aria-current="activePath === item.to ? 'page' : undefined"
      >
        <span class="ml-nav__icon">
          <AppIcon :name="item.icon" :size="20" />
        </span>
        <span class="ml-nav__label">{{ item.label }}</span>
      </router-link>

      <router-link
        v-if="stores?.doctor.supported"
        class="ml-nav__item ml-nav__item--desktop-only"
        :class="{ 'ml-nav__item--active': activePath === '/diagnostics' }"
        to="/diagnostics"
        :aria-current="activePath === '/diagnostics' ? 'page' : undefined"
      >
        <span class="ml-nav__icon">
          <AppIcon name="activity" :size="20" />
        </span>
        <span class="ml-nav__label">诊断</span>
      </router-link>
    </div>

    <!-- 桌面端底部本机节点信息与主题快速切换 -->
    <div v-if="stores" class="ml-nav__footer">
      <div v-if="stores.mesh.selfAlias || stores.mesh.selfVip" class="ml-nav__self">
        <div class="ml-nav__self-meta">
          <span class="ml-nav__self-name" :title="stores.mesh.selfAlias || '本机'">
            {{ stores.mesh.selfAlias || '本机' }}
          </span>
          <span class="ml-mono ml-nav__self-ip">
            {{ stores.mesh.selfVip ?? '—' }}
          </span>
        </div>
        <CopyButton
          v-if="stores.mesh.selfVip"
          :value="stores.mesh.selfVip"
          aria-label="复制本机虚拟 IP"
        />
      </div>

      <button
        class="ml-nav__theme-btn"
        type="button"
        :aria-label="stores.theme.isDark ? '切换到浅色模式' : '切换到深色模式'"
        @click="stores.theme.toggle()"
      >
        <AppIcon :name="stores.theme.isDark ? 'sun' : 'moon'" :size="16" />
        <span>{{ stores.theme.isDark ? '浅色模式' : '深色模式' }}</span>
      </button>
    </div>
  </nav>
</template>

<style scoped>
.ml-nav {
  grid-area: nav;
  display: flex;
  flex-direction: row;
  align-items: stretch;
  background: var(--ml-color-surface);
  border-top: 1px solid var(--ml-color-border);
  padding-bottom: env(safe-area-inset-bottom);
  z-index: 10;
}

.ml-nav__workspace,
.ml-nav__footer,
.ml-nav__item--desktop-only {
  display: none;
}

.ml-nav__group {
  display: flex;
  flex: 1 1 auto;
  align-items: stretch;
  justify-content: space-around;
  gap: var(--ml-space-1);
  padding: 4px var(--ml-space-2);
}

.ml-nav__item {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 3px;
  flex: 1 1 0;
  min-height: 52px;
  min-width: 64px;
  padding: 4px var(--ml-space-2);
  border-radius: var(--ml-radius-sm);
  color: var(--ml-color-text-muted);
  text-decoration: none;
  transition:
    color var(--ml-duration-fast) var(--ml-ease),
    background var(--ml-duration-fast) var(--ml-ease);
}

.ml-nav__icon {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 36px;
  height: 26px;
  border-radius: var(--ml-radius-pill);
  transition: background var(--ml-duration-fast) var(--ml-ease);
}

.ml-nav__item:hover {
  color: var(--ml-color-text);
}

.ml-nav__item--active {
  color: var(--ml-color-primary-strong);
}

.ml-nav__item--active .ml-nav__icon {
  background: var(--ml-color-primary-soft);
}

.ml-nav__label {
  font-size: 11px;
  font-weight: var(--ml-weight-medium);
  letter-spacing: 0.01em;
}

@media (min-width: 1024px) {
  .ml-nav {
    flex-direction: column;
    justify-content: flex-start;
    gap: var(--ml-space-4);
    padding: var(--ml-space-4) var(--ml-space-3);
    border-top: none;
    border-right: 1px solid var(--ml-color-border);
  }

  .ml-nav__workspace {
    display: flex;
    flex-direction: column;
    gap: var(--ml-space-2);
    padding: var(--ml-space-3);
    border-radius: var(--ml-radius-sm);
    background: var(--ml-color-surface-sunken);
    border: 1px solid var(--ml-color-border);
  }

  .ml-nav__ws-row {
    display: flex;
    align-items: center;
    gap: var(--ml-space-2);
    font-size: var(--ml-size-caption);
  }

  .ml-nav__ws-dot {
    width: 8px;
    height: 8px;
    border-radius: var(--ml-radius-pill);
    flex-shrink: 0;
  }

  .ml-nav__ws-dot--ok {
    background: var(--ml-color-success);
  }

  .ml-nav__ws-dot--warn {
    background: var(--ml-color-warning);
  }

  .ml-nav__ws-dot--off {
    background: var(--ml-color-danger);
  }

  .ml-nav__ws-state {
    font-weight: var(--ml-weight-semibold);
    color: var(--ml-color-text);
  }

  .ml-nav__ws-count {
    margin-left: auto;
    font-family: var(--ml-font-mono);
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    color: var(--ml-color-text-muted);
  }

  .ml-nav__ws-net {
    display: flex;
    align-items: center;
    gap: var(--ml-space-2);
    color: var(--ml-color-text-muted);
    font-size: var(--ml-size-caption);
  }

  .ml-nav__ws-net-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .ml-nav__group {
    flex-direction: column;
    justify-content: flex-start;
    gap: var(--ml-space-1);
    padding: 0;
  }

  .ml-nav__item {
    flex: 0 0 auto;
    flex-direction: row;
    justify-content: flex-start;
    gap: var(--ml-space-3);
    min-height: 40px;
    padding: 0 var(--ml-space-3);
  }

  .ml-nav__item:hover {
    background: var(--ml-color-surface-sunken);
  }

  .ml-nav__item--active {
    background: var(--ml-color-primary-soft);
  }

  .ml-nav__item--active:hover {
    background: var(--ml-color-primary-soft);
  }

  .ml-nav__icon {
    width: auto;
    height: auto;
    background: none;
  }

  .ml-nav__item--active .ml-nav__icon {
    background: none;
  }

  .ml-nav__label {
    font-size: var(--ml-size-body);
  }

  .ml-nav__item--desktop-only {
    display: flex;
  }

  .ml-nav__footer {
    margin-top: auto;
    display: flex;
    flex-direction: column;
    gap: var(--ml-space-2);
    padding-top: var(--ml-space-3);
    border-top: 1px solid var(--ml-color-border);
  }

  .ml-nav__self {
    display: flex;
    align-items: center;
    gap: var(--ml-space-2);
    padding: var(--ml-space-2) var(--ml-space-3);
    border-radius: var(--ml-radius-sm);
    background: var(--ml-color-surface-sunken);
    border: 1px solid var(--ml-color-border);
  }

  .ml-nav__self-meta {
    display: flex;
    flex-direction: column;
    gap: 1px;
    min-width: 0;
    flex: 1 1 auto;
  }

  .ml-nav__self-name {
    font-size: var(--ml-size-caption);
    font-weight: var(--ml-weight-semibold);
    color: var(--ml-color-text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .ml-nav__self-ip {
    font-size: 11px;
    color: var(--ml-color-text-muted);
  }

  .ml-nav__theme-btn {
    display: flex;
    align-items: center;
    gap: var(--ml-space-2);
    width: 100%;
    height: 36px;
    padding: 0 var(--ml-space-3);
    border: 1px solid transparent;
    border-radius: var(--ml-radius-sm);
    background: transparent;
    color: var(--ml-color-text-muted);
    font-family: inherit;
    font-size: var(--ml-size-caption);
    font-weight: var(--ml-weight-medium);
    cursor: pointer;
    transition:
      background var(--ml-duration-fast) var(--ml-ease),
      color var(--ml-duration-fast) var(--ml-ease);
  }

  .ml-nav__theme-btn:hover {
    background: var(--ml-color-surface-sunken);
    color: var(--ml-color-text);
  }
}
</style>
