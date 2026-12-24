<script setup lang="ts">
/**
 * 我的设备（首页工作台）。
 *
 * 顶部状态告警 + 本机与链路概览 + 即时搜索与筛选 + 可折叠在线/离线设备网格。
 */
import { computed, onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import { useMessage } from 'naive-ui'
import AppShell from '../components/AppShell.vue'
import AppIcon from '../components/AppIcon.vue'
import CopyButton from '../components/CopyButton.vue'
import DeviceItem from '../components/DeviceItem.vue'
import EmptyState from '../components/EmptyState.vue'
import SectionGroup from '../components/SectionGroup.vue'
import { useMeshStore } from '../stores/mesh'
import { linkStateOf, sortDevices } from '../api/device'
import type { Device } from '../api/types'

const store = useMeshStore()
const router = useRouter()
const message = useMessage()

/** 设备列表主标题显示别名还是虚拟 IP。 */
const showIp = ref(false)
/** 筛选下拉是否展开。 */
const filterOpen = ref(false)
/** 搜索关键词（匹配设备名、虚拟 IP 或节点 ID）。 */
const query = ref('')

const FILTERS = [
  { key: 'all', label: '全部设备' },
  { key: 'online', label: '仅在线' },
  { key: 'offline', label: '仅离线' },
  { key: 'direct', label: '直连' },
  { key: 'relay', label: '中继' },
] as const

const filter = ref<(typeof FILTERS)[number]['key']>('all')

const filterOptions = FILTERS.map((item) => ({ label: item.label, key: item.key }))

const filterLabel = computed(
  () => FILTERS.find((item) => item.key === filter.value)?.label ?? '全部设备',
)

const normalizedQuery = computed(() => query.value.trim().toLowerCase())

function matchQuery(device: Device): boolean {
  const q = normalizedQuery.value
  if (!q) {
    return true
  }
  return (
    device.alias.toLowerCase().includes(q) ||
    (device.vip ?? '').toLowerCase().includes(q) ||
    device.id.toLowerCase().includes(q)
  )
}

function filterDevices(list: Device[]): Device[] {
  const searched = list.filter(matchQuery)
  switch (filter.value) {
    case 'online':
      return searched.filter((device) => device.online)
    case 'offline':
      return searched.filter((device) => !device.online)
    case 'direct':
      return searched.filter((device) => linkStateOf(device) === 'direct')
    case 'relay':
      return searched.filter((device) => linkStateOf(device) === 'relay')
    default:
      return searched
  }
}

const onlineDevices = computed(() => filterDevices(sortDevices(store.onlineDevices)))
const offlineDevices = computed(() => filterDevices(sortDevices(store.offlineDevices)))

const filtering = computed(() => filter.value !== 'all' || normalizedQuery.value !== '')
const hasNoMatches = computed(
  () => filtering.value && onlineDevices.value.length === 0 && offlineDevices.value.length === 0,
)

const showOnline = computed(() => !filtering.value || onlineDevices.value.length > 0)
const showOffline = computed(() => !filtering.value || offlineDevices.value.length > 0)

/** 链路统计指标。 */
const peerStats = computed(() => {
  let direct = 0
  let relay = 0
  for (const device of store.devices) {
    if (device.is_self) {
      continue
    }
    const state = linkStateOf(device)
    if (state === 'direct') {
      direct += 1
    } else if (state === 'relay') {
      relay += 1
    }
  }
  return { direct, relay }
})

function onFilter(key: string): void {
  filter.value = key as (typeof FILTERS)[number]['key']
  filterOpen.value = false
}

function resetFilters(): void {
  filter.value = 'all'
  query.value = ''
}

onMounted(() => {
  if (store.state === 'loading') {
    void store.refresh()
  }
  void store.loadAccount()
})

async function retry(): Promise<void> {
  await store.retry()
}

async function ensureFirewall(): Promise<void> {
  const result = await store.ensureFirewall()
  if (!result.ok) {
    message.error(result.error ?? '放行失败')
    return
  }
  message.success('已放行入站 UDP')
}

function openDevice(id: string): void {
  void router.push(`/devices/${id}`)
}

function onCopied(val: string): void {
  message.success(`已复制 ${val}`)
}

const GROUP_STORAGE_KEY = 'meshlink:device-groups'

function readGroupState(): { online: boolean; offline: boolean } {
  try {
    const raw = sessionStorage.getItem(GROUP_STORAGE_KEY)
    if (raw === null) {
      return { online: true, offline: true }
    }
    const parsed = JSON.parse(raw) as { online?: unknown; offline?: unknown }
    return { online: parsed.online !== false, offline: parsed.offline !== false }
  } catch {
    return { online: true, offline: true }
  }
}

const groupState = ref(readGroupState())

function saveGroupState(next: { online: boolean; offline: boolean }): void {
  groupState.value = next
  try {
    sessionStorage.setItem(GROUP_STORAGE_KEY, JSON.stringify(next))
  } catch {
    /* 忽略隐私模式或配额限制 */
  }
}
</script>

<template>
  <AppShell title="可控设备">
    <template #action>
      <n-dropdown
        trigger="manual"
        :show="filterOpen"
        :options="filterOptions"
        placement="bottom-end"
        @clickoutside="filterOpen = false"
        @select="onFilter"
      >
        <button
          class="ml-pill"
          type="button"
          :aria-expanded="filterOpen"
          aria-haspopup="listbox"
          @click="filterOpen = !filterOpen"
        >
          <AppIcon name="filter" :size="14" />
          {{ filterLabel }}
          <AppIcon name="chevron-down" :size="14" />
        </button>
      </n-dropdown>

      <button
        class="ml-pill ml-devices__mode-btn"
        type="button"
        :aria-pressed="showIp"
        @click="showIp = !showIp"
      >
        <AppIcon :name="showIp ? 'globe' : 'devices'" :size="14" />
        <span class="ml-devices__mode-label">{{ showIp ? '显示别名' : '显示 IP' }}</span>
      </button>
    </template>

    <!-- 告警栈：掉线时同样可见 -->
    <div
      v-if="
        store.conflict ||
        store.serverConnected === false ||
        store.joinRejected ||
        store.firewallBlocked
      "
      class="ml-alert-stack ml-devices__alerts"
    >
      <n-alert v-if="store.conflict" type="warning" :bordered="false">
        {{ store.conflict }}
      </n-alert>

      <n-alert v-if="store.serverConnected === false" type="warning" :bordered="false">
        未连接到会合服务器，正在重试
      </n-alert>

      <n-alert v-if="store.joinRejected" type="error" :bordered="false">
        {{ store.joinRejected }}
      </n-alert>

      <n-alert v-if="store.firewallBlocked" type="warning" :bordered="false">
        <div class="ml-firewall">
          <span>入站 UDP 未放行，设备间只能走中继（延迟高）</span>
          <n-button size="small" type="primary" :loading="store.busy" @click="ensureFirewall">
            授权放行
          </n-button>
        </div>
      </n-alert>
    </div>

    <div v-if="store.state === 'loading'" class="ml-state">
      <n-spin size="large" />
    </div>

    <div v-else-if="store.state === 'offline'" class="ml-card ml-status-panel">
      <n-result status="error" title="未连接" description="暂时连不上网络，请重试">
        <template #footer>
          <n-button type="primary" :loading="store.busy" @click="retry">重试</n-button>
        </template>
      </n-result>
      <n-alert v-if="store.error" type="warning" :bordered="false" class="ml-status-panel__err">
        {{ store.error }}
      </n-alert>
    </div>

    <div v-else-if="store.state === 'needs_admin'" class="ml-card ml-status-panel">
      <n-result
        status="warning"
        title="需要管理员权限"
        description="请重新安装一次 meshlink（安装包会装好后台服务），然后重试"
      >
        <template #footer>
          <n-button type="primary" :loading="store.busy" @click="retry">重试</n-button>
        </template>
      </n-result>
      <n-alert v-if="store.error" type="warning" :bordered="false" class="ml-status-panel__err">
        {{ store.error }}
      </n-alert>
    </div>

    <div v-else-if="store.isLoggedOut" class="ml-card ml-status-panel">
      <n-result status="info" title="未登录">
        <template #footer>
          <n-button type="primary" @click="router.push('/login')">登录</n-button>
        </template>
      </n-result>
    </div>

    <div v-else class="ml-devices">
      <!-- 指标概览条 -->
      <section class="ml-overview" aria-label="状态概览">
        <div class="ml-card ml-metric ml-metric--self">
          <div class="ml-metric__head">
            <span class="ml-metric__label">本机地址</span>
            <CopyButton
              v-if="store.selfVip"
              :value="store.selfVip"
              aria-label="复制本机虚拟 IP"
              @copied="onCopied"
            />
          </div>
          <p class="ml-metric__value ml-mono">{{ store.selfVip ?? '—' }}</p>
          <p class="ml-metric__sub">{{ store.selfAlias || '—' }}</p>
        </div>

        <div class="ml-card ml-metric">
          <span class="ml-metric__label">在线设备</span>
          <p class="ml-metric__value ml-mono">
            {{ store.onlineDevices.length }}
            <span class="ml-metric__total">/ {{ store.deviceCount }}</span>
          </p>
          <p class="ml-metric__sub">账号设备</p>
        </div>

        <div class="ml-card ml-metric">
          <span class="ml-metric__label">直连链路</span>
          <p class="ml-metric__value ml-mono">{{ peerStats.direct }}</p>
          <p class="ml-metric__sub">中继 {{ peerStats.relay }}</p>
        </div>
      </section>

      <!-- 搜索工具栏 -->
      <div v-if="store.deviceCount > 0" class="ml-devices__toolbar">
        <div class="ml-search">
          <AppIcon class="ml-search__icon" name="search" :size="15" />
          <input
            v-model="query"
            class="ml-search__input"
            type="search"
            placeholder="搜索设备名或虚拟 IP"
            aria-label="搜索设备"
          />
          <button
            v-if="query"
            class="ml-search__clear"
            type="button"
            aria-label="清除搜索"
            @click="query = ''"
          >
            <AppIcon name="close" :size="14" />
          </button>
        </div>
      </div>

      <EmptyState
        v-if="store.deviceCount === 0"
        title="还没有设备"
        description="用同一个账号在别的设备上登录，就会出现在这里"
      />

      <EmptyState
        v-else-if="hasNoMatches"
        icon="search"
        title="没有匹配的设备"
        description="当前筛选条件下没有设备"
      >
        <template #action>
          <n-button size="small" @click="resetFilters">重置筛选</n-button>
        </template>
      </EmptyState>

      <template v-else>
        <SectionGroup
          v-if="showOnline"
          title="在线设备"
          :count="onlineDevices.length"
          :default-open="groupState.online"
          @update:open="(open: boolean) => saveGroupState({ ...groupState, online: open })"
        >
          <DeviceItem
            v-for="device in onlineDevices"
            :key="device.id"
            :device="device"
            :show-ip="showIp"
            @select="openDevice(device.id)"
            @copied="onCopied"
          />
          <p v-if="onlineDevices.length === 0" class="ml-group__none">没有在线的设备</p>
        </SectionGroup>

        <SectionGroup
          v-if="showOffline"
          title="离线设备"
          :count="offlineDevices.length"
          :default-open="groupState.offline"
          @update:open="(open: boolean) => saveGroupState({ ...groupState, offline: open })"
        >
          <DeviceItem
            v-for="device in offlineDevices"
            :key="device.id"
            :device="device"
            :show-ip="showIp"
            @select="openDevice(device.id)"
            @copied="onCopied"
          />
          <p v-if="offlineDevices.length === 0" class="ml-group__none">没有离线的设备</p>
        </SectionGroup>
      </template>
    </div>
  </AppShell>
</template>

<style scoped>
.ml-devices__alerts {
  margin-bottom: var(--ml-space-4);
}

.ml-firewall {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-3);
  flex-wrap: wrap;
}

.ml-status-panel {
  padding: var(--ml-space-6) var(--ml-space-4);
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-4);
}

.ml-status-panel__err {
  max-width: 520px;
  margin: 0 auto;
  width: 100%;
}

.ml-devices {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-5);
}

/* 概览指标条 */
.ml-overview {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: var(--ml-space-3);
}

.ml-metric {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: var(--ml-space-3) var(--ml-space-4);
}

.ml-metric--self {
  grid-column: 1 / -1;
}

.ml-metric__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-2);
}

.ml-metric__label {
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
}

.ml-metric__value {
  font-size: 18px;
  font-weight: var(--ml-weight-bold);
  letter-spacing: -0.02em;
  color: var(--ml-color-text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ml-metric__total {
  font-size: var(--ml-size-caption);
  font-weight: var(--ml-weight-medium);
  color: var(--ml-color-text-subtle);
}

.ml-metric__sub {
  font-size: 11px;
  color: var(--ml-color-text-subtle);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* 搜索栏 */
.ml-devices__toolbar {
  display: flex;
  align-items: center;
  gap: var(--ml-space-3);
}

.ml-search {
  position: relative;
  display: flex;
  align-items: center;
  width: 100%;
  max-width: 360px;
}

.ml-search__icon {
  position: absolute;
  left: 12px;
  color: var(--ml-color-text-subtle);
  pointer-events: none;
}

.ml-search__input {
  width: 100%;
  height: 38px;
  padding: 0 34px 0 36px;
  border: 1px solid var(--ml-color-border);
  border-radius: var(--ml-radius-sm);
  background: var(--ml-color-surface);
  color: var(--ml-color-text);
  font-family: inherit;
  font-size: var(--ml-size-caption);
  transition: border-color var(--ml-duration-fast) var(--ml-ease);
}

.ml-search__input::placeholder {
  color: var(--ml-color-text-subtle);
}

.ml-search__input:focus {
  outline: none;
  border-color: var(--ml-color-primary);
}

.ml-search__clear {
  position: absolute;
  right: 6px;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 26px;
  height: 26px;
  border: none;
  border-radius: var(--ml-radius-xs);
  background: transparent;
  color: var(--ml-color-text-subtle);
  cursor: pointer;
}

.ml-search__clear:hover {
  background: var(--ml-color-surface-sunken);
  color: var(--ml-color-text);
}

.ml-devices__mode-label {
  display: none;
}

.ml-group__none {
  padding: var(--ml-space-3) var(--ml-space-4);
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-subtle);
}

@media (min-width: 640px) {
  .ml-devices__mode-label {
    display: inline;
  }

  .ml-overview {
    grid-template-columns: repeat(3, minmax(0, 1fr));
  }

  .ml-metric--self {
    grid-column: auto;
  }
}

@media (min-width: 1024px) {
  .ml-devices {
    gap: var(--ml-space-6);
  }

  .ml-devices :deep(.ml-group__body) {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(300px, 1fr));
    gap: var(--ml-space-3);
  }

  .ml-group__none {
    grid-column: 1 / -1;
  }
}
</style>
