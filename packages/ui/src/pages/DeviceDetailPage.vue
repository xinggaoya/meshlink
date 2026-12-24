<script setup lang="ts">
/**
 * 设备详情页：节点概览、快捷复制、链路性能诊断与设备管理。
 */
import { computed, onMounted, ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useMessage } from 'naive-ui'
import AppShell from '../components/AppShell.vue'
import CopyButton from '../components/CopyButton.vue'
import DeviceAvatar from '../components/DeviceAvatar.vue'
import DeviceStatusTags from '../components/DeviceStatusTags.vue'
import EmptyState from '../components/EmptyState.vue'
import { useMeshStore, resolveBridge } from '../stores/mesh'
import { errorMessageOf } from '../api/types'
import { formatBytes, linkLabelOf, pathFamilyLabel, rttLabelOf } from '../api/device'

const store = useMeshStore()
const bridge = resolveBridge()
const route = useRoute()
const router = useRouter()
const message = useMessage()

const renaming = ref(false)
const speedTesting = ref(false)
const speedResult = ref<string | null>(null)
const nameDraft = ref('')
const confirming = ref(false)

const device = computed(() => store.deviceById(String(route.params.id ?? '')))
const title = computed(() => device.value?.alias || '设备详情')

const linkText = computed(() => {
  const current = device.value
  if (!current) {
    return ''
  }
  const label = linkLabelOf(current)
  const family = pathFamilyLabel(current)
  return family ? `${label}（${family}）` : label
})

const rttText = computed(() => {
  const current = device.value
  return current ? rttLabelOf(current) : null
})

const trafficText = computed(() => {
  const current = device.value
  if (!current || current.is_self) {
    return null
  }
  const rx = current.rx_bytes ?? 0
  const tx = current.tx_bytes ?? 0
  if (rx === 0 && tx === 0) {
    return null
  }
  return `↓ ${formatBytes(rx)} · ↑ ${formatBytes(tx)}`
})

onMounted(() => {
  if (store.state === 'loading') {
    void store.refresh()
  }
})

function onCopied(val: string): void {
  message.success(`已复制 ${val}`)
}

async function rename(): Promise<void> {
  const target = device.value
  if (target === null) {
    return
  }
  const name = nameDraft.value.trim()
  if (name === '') {
    return
  }
  renaming.value = false
  nameDraft.value = ''
  const result = target.is_self
    ? await store.setAlias(name)
    : await store.renameDevice(target.id, name)
  if (!result.ok) {
    message.error(result.error ?? '重命名失败')
    return
  }
  message.success('已改名')
}

async function remove(): Promise<void> {
  const target = device.value
  if (target === null) {
    return
  }
  confirming.value = false
  const result = await store.removeDevice(target.id)
  if (!result.ok) {
    message.error(result.error ?? '移除失败')
    return
  }
  message.success('已移除')
  void router.push('/devices')
}

/** 平台支不支持串流远程桌面（看得到别人的画面）。 */
const remoteSupported = computed(
  () =>
    bridge.capabilities?.remoteDesktop === 'view' ||
    bridge.capabilities?.remoteDesktop === 'both',
)

/** 打开远程桌面查看器。 */
function openRemote(): void {
  const id = device.value?.id
  if (!id) {
    return
  }
  void router.push(`/devices/${id}/remote`)
}

async function speedTest(): Promise<void> {
  const target = device.value
  if (!target || target.is_self) {
    return
  }
  speedTesting.value = true
  try {
    const result = await bridge.speedTest?.(target.id)
    if (!result) {
      message.error('当前平台不支持测速')
      return
    }
    const path = result.path === 'direct' ? '直连' : result.path === 'relay' ? '中继' : ''
    speedResult.value = `${result.mbps.toFixed(1)} Mbps${path ? ` · ${path}` : ''}`
  } catch (cause) {
    message.error(errorMessageOf(cause) ?? '测速失败')
  } finally {
    speedTesting.value = false
  }
}

function startRename(): void {
  nameDraft.value = device.value?.alias ?? ''
  confirming.value = false
  renaming.value = true
}
</script>

<template>
  <AppShell :title="title" back-to="/devices">
    <div v-if="store.state === 'loading'" class="ml-state">
      <n-spin size="large" />
    </div>

    <EmptyState
      v-else-if="device === null"
      icon="alert"
      title="找不到这台设备"
      description="它可能已经被移出账号了"
    />

    <div v-else class="ml-detail">
      <!-- 顶部节点摘要卡片 -->
      <section class="ml-card ml-detail__hero">
        <div class="ml-detail__identity">
          <DeviceAvatar class="ml-detail__avatar" :device="device" />
          <div class="ml-detail__hero-body">
            <div class="ml-detail__title-row">
              <p class="ml-detail__name">{{ device.alias }}</p>
              <span v-if="device.vip" class="ml-detail__ip ml-mono">{{ device.vip }}</span>
            </div>
            <DeviceStatusTags :device="device" />
          </div>
        </div>

        <div class="ml-detail__controls">
          <div v-if="renaming" class="ml-detail__inline-form">
            <n-input
              v-model:value="nameDraft"
              size="small"
              placeholder="设备名"
              class="ml-detail__input"
              @keyup.enter="rename"
              @keyup.esc="renaming = false"
            />
            <n-button size="small" type="primary" @click="rename">保存</n-button>
            <n-button size="small" quaternary @click="renaming = false">取消</n-button>
          </div>

          <div v-else-if="confirming" class="ml-detail__inline-form">
            <span class="ml-label">确认移除？</span>
            <n-button size="small" type="error" @click="remove">移除</n-button>
            <n-button size="small" quaternary @click="confirming = false">取消</n-button>
          </div>

          <div v-else class="ml-device__actions">
            <n-button size="small" secondary @click="startRename">重命名</n-button>
            <n-button
              v-if="!device.is_self && bridge.speedTest"
              size="small"
              secondary
              :loading="speedTesting"
              @click="speedTest"
            >
              测速
            </n-button>
            <n-button
              v-if="!device.is_self && device.online && remoteSupported"
              size="small"
              secondary
              @click="openRemote"
            >
              远程桌面
            </n-button>
            <n-button
              v-if="!device.is_self"
              size="small"
              quaternary
              type="error"
              @click="confirming = true"
            >
              移除
            </n-button>
          </div>
        </div>
      </section>

      <!-- 信息网格：桌面端双栏，移动端单列 -->
      <div class="ml-detail__grid" :class="{ 'ml-detail__grid--single': device.is_self }">
        <section class="ml-card ml-panel">
          <h2 class="ml-section__title ml-panel__title">节点信息</h2>
          <div class="ml-rows">
            <div class="ml-row">
              <span class="ml-row__label">虚拟 IP</span>
              <span class="ml-row__value ml-row__value--mono">
                {{ device.vip ?? '—' }}
                <CopyButton
                  v-if="device.vip"
                  :value="device.vip"
                  aria-label="复制虚拟 IP"
                  @copied="onCopied"
                />
              </span>
            </div>

            <div class="ml-row">
              <span class="ml-row__label">节点 ID</span>
              <span class="ml-row__value ml-row__value--mono">
                {{ device.id }}
                <CopyButton
                  :value="device.id"
                  aria-label="复制节点 ID"
                  @copied="onCopied"
                />
              </span>
            </div>

            <div v-if="!device.is_self" class="ml-row">
              <span class="ml-row__label">名字</span>
              <span class="ml-row__value ml-row__value--mono">
                {{ device.alias }}.meshlink
                <CopyButton
                  :value="`${device.alias}.meshlink`"
                  aria-label="复制域名"
                  @copied="onCopied"
                />
              </span>
            </div>

            <template v-if="device.is_self">
              <div class="ml-row">
                <span class="ml-row__label">公网映射</span>
                <span class="ml-row__value ml-row__value--mono">
                  {{ store.status?.public ?? '—' }}
                </span>
              </div>
              <div class="ml-row">
                <span class="ml-row__label">虚拟网卡</span>
                <span class="ml-row__value ml-row__value--mono">
                  {{
                    store.status?.tun
                      ? `${store.status.tun.iface} · ${store.status.tun.addr}`
                      : '—'
                  }}
                </span>
              </div>
            </template>
          </div>
        </section>

        <section v-if="!device.is_self" class="ml-card ml-panel">
          <h2 class="ml-section__title ml-panel__title">链路与性能</h2>
          <div class="ml-rows">
            <div class="ml-row">
              <span class="ml-row__label">链路</span>
              <span class="ml-row__value">{{ linkText }}</span>
            </div>

            <div v-if="rttText" class="ml-row">
              <span class="ml-row__label">延迟</span>
              <span class="ml-row__value ml-row__value--mono">{{ rttText }}</span>
            </div>

            <div v-if="trafficText" class="ml-row">
              <span class="ml-row__label">流量</span>
              <span class="ml-row__value ml-row__value--mono">{{ trafficText }}</span>
            </div>

            <div v-if="speedResult" class="ml-row">
              <span class="ml-row__label">测速</span>
              <span class="ml-row__value ml-row__value--mono">{{ speedResult }}</span>
            </div>
          </div>
        </section>
      </div>
    </div>
  </AppShell>
</template>

<style scoped>
.ml-detail {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-4);
}

.ml-detail__hero {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-4);
  padding: var(--ml-space-5);
}

.ml-detail__identity {
  display: flex;
  align-items: center;
  gap: var(--ml-space-4);
  min-width: 0;
}

.ml-detail__avatar {
  width: 56px;
  height: 56px;
  font-size: 18px;
}

.ml-detail__hero-body {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-2);
  min-width: 0;
  flex: 1 1 auto;
}

.ml-detail__title-row {
  display: flex;
  align-items: baseline;
  gap: var(--ml-space-3);
  flex-wrap: wrap;
}

.ml-detail__name {
  font-size: 18px;
  font-weight: var(--ml-weight-bold);
  color: var(--ml-color-text);
  overflow-wrap: anywhere;
}

.ml-detail__ip {
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
}

.ml-detail__controls {
  display: flex;
  align-items: center;
  padding-top: var(--ml-space-3);
  border-top: 1px solid var(--ml-color-border);
}

.ml-device__actions,
.ml-detail__inline-form {
  display: flex;
  align-items: center;
  gap: var(--ml-space-2);
  flex-wrap: wrap;
}

.ml-detail__input {
  width: 200px;
}

.ml-detail__grid {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: var(--ml-space-4);
}

.ml-panel {
  padding: var(--ml-space-5);
}

.ml-panel__title {
  margin-bottom: var(--ml-space-2);
}

@media (min-width: 1024px) {
  .ml-detail__hero {
    flex-direction: row;
    align-items: center;
    justify-content: space-between;
  }

  .ml-detail__controls {
    padding-top: 0;
    border-top: none;
    flex-shrink: 0;
  }

  .ml-detail__grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
    align-items: start;
  }

  .ml-detail__grid--single {
    grid-template-columns: minmax(0, 1fr);
  }
}
</style>
