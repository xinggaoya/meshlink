<script setup lang="ts">
/**
 * 远程协助：直连地址一键复制与桌面端端口转发规则管理。
 */
import { computed, onMounted, ref } from 'vue'
import { useMessage } from 'naive-ui'
import AppShell from '../components/AppShell.vue'
import AppIcon from '../components/AppIcon.vue'
import CopyButton from '../components/CopyButton.vue'
import DeviceAvatar from '../components/DeviceAvatar.vue'
import DeviceStatusTags from '../components/DeviceStatusTags.vue'
import EmptyState from '../components/EmptyState.vue'
import SectionGroup from '../components/SectionGroup.vue'
import { useMeshStore } from '../stores/mesh'
import { useForwardStore } from '../stores/forward'
import { copyText } from '../api/clipboard'
import { DEFAULT_LISTEN_ADDR, DEFAULT_TARGET_ADDR, parseSocketAddr } from '../api/forward'

const store = useMeshStore()
const forward = useForwardStore()
const message = useMessage()

const PORT_SHORTCUTS = [
  { label: '远程桌面', port: 3389 },
  { label: 'SSH', port: 22 },
  { label: 'VNC', port: 5900 },
]

const creating = ref(false)
const targetPeer = ref<string | null>(null)
const listenAddr = ref(DEFAULT_LISTEN_ADDR)
const targetAddr = ref(DEFAULT_TARGET_ADDR)
const formError = ref<string | null>(null)

const peers = computed(() => store.onlineDevices.filter((device) => !device.is_self))
const allPeers = computed(() => store.devices.filter((device) => !device.is_self))

const peerOptions = computed(() =>
  allPeers.value.map((device) => ({
    label: device.online ? device.alias : `${device.alias}（离线）`,
    value: device.id,
    disabled: !device.online,
  })),
)

function portOf(addr: string): string {
  const index = addr.lastIndexOf(':')
  return index >= 0 ? addr.slice(index + 1) : addr
}

function connectAddr(listen: string): string {
  const host = listen.slice(0, listen.lastIndexOf(':'))
  if (host === '0.0.0.0' || host === '') {
    return `127.0.0.1:${portOf(listen)}`
  }
  return listen
}

function ruleDeviceName(peer: string): string {
  return store.devices.find((device) => device.id === peer)?.alias ?? peer
}

onMounted(() => {
  if (store.state === 'loading') {
    void store.refresh()
  }
  if (forward.supported) {
    void forward.load()
  }
})

async function copy(text: string): Promise<void> {
  const ok = await copyText(text)
  if (ok) {
    message.success(`已复制 ${text}`)
    return
  }
  message.warning(`复制不了，请手动记录 ${text}`)
}

function onCopied(val: string): void {
  message.success(`已复制 ${val}`)
}

function onCopyFailed(val: string): void {
  message.warning(`复制不了，请手动记录 ${val}`)
}

function startCreate(): void {
  creating.value = true
  formError.value = null
  targetPeer.value = peers.value[0]?.id ?? null
  listenAddr.value = DEFAULT_LISTEN_ADDR
  targetAddr.value = DEFAULT_TARGET_ADDR
}

function cancelCreate(): void {
  creating.value = false
  formError.value = null
}

async function create(): Promise<void> {
  formError.value = null
  if (!targetPeer.value) {
    formError.value = '请选择目标设备'
    return
  }
  const listen = parseSocketAddr(listenAddr.value)
  if (!listen.ok) {
    formError.value = listen.error
    return
  }
  const target = parseSocketAddr(targetAddr.value)
  if (!target.ok) {
    formError.value = target.error
    return
  }
  const result = await forward.add({
    peer: targetPeer.value,
    listen: listen.value,
    target: target.value,
  })
  if (!result.ok) {
    formError.value = result.error ?? '新建转发失败'
    return
  }
  message.success('已新建转发')
  cancelCreate()
}

async function removeRule(listen: string): Promise<void> {
  const result = await forward.remove(listen)
  if (!result.ok) {
    message.error(result.error ?? '删除转发失败')
    return
  }
  message.success('已删除转发')
}
</script>

<template>
  <AppShell title="远程协助">
    <div
      class="ml-assist"
      :class="{ 'ml-assist--split': forward.supported }"
    >
      <!-- 直连地址 -->
      <div class="ml-assist__col">
        <SectionGroup title="直连地址" :count="peers.length">
          <EmptyState
            v-if="peers.length === 0"
            icon="monitor"
            title="没有可连接的对端"
            description="等别的设备上线后就能在这里看到它"
          />

          <article v-for="device in peers" :key="device.id" class="ml-card ml-assist__peer">
            <div class="ml-assist__peer-head">
              <DeviceAvatar :device="device" />
              <div class="ml-assist__peer-body">
                <p class="ml-assist__peer-name">{{ device.alias }}</p>
                <p class="ml-mono ml-assist__peer-ip">{{ device.vip ?? '—' }}</p>
                <DeviceStatusTags :device="device" />
              </div>
              <CopyButton
                v-if="device.vip"
                :value="device.vip"
                :aria-label="`复制 ${device.alias} 的虚拟 IP`"
                @copied="onCopied"
                @failed="onCopyFailed"
              />
            </div>

            <div class="ml-assist__ports">
              <button
                v-for="item in PORT_SHORTCUTS"
                :key="item.port"
                class="ml-assist__port"
                type="button"
                :disabled="device.vip === null"
                @click="copy(`${device.vip}:${item.port}`)"
              >
                <span>{{ item.label }}</span>
                <span class="ml-mono ml-assist__port-num">{{ item.port }}</span>
              </button>
            </div>
          </article>
        </SectionGroup>
      </div>

      <!-- 端口转发（仅桌面端） -->
      <div v-if="forward.supported" class="ml-assist__col">
        <SectionGroup title="端口转发" :count="forward.rules.length">
          <template #action>
            <n-button size="small" type="primary" @click="creating ? cancelCreate() : startCreate()">
              {{ creating ? '取消' : '新建' }}
            </n-button>
          </template>

          <div v-if="creating" class="ml-card ml-panel">
            <n-form label-placement="top">
              <n-form-item label="目标设备">
                <n-select
                  v-model:value="targetPeer"
                  :options="peerOptions"
                  placeholder="选择设备"
                />
              </n-form-item>

              <div class="ml-assist__form-row">
                <n-form-item label="本地监听地址">
                  <n-input v-model:value="listenAddr" :placeholder="DEFAULT_LISTEN_ADDR" />
                </n-form-item>

                <n-form-item label="对端目标地址">
                  <n-input v-model:value="targetAddr" :placeholder="DEFAULT_TARGET_ADDR" />
                </n-form-item>
              </div>

              <n-alert v-if="formError" type="error" :bordered="false" class="ml-alert">
                {{ formError }}
              </n-alert>

              <n-button type="primary" block :loading="forward.busy" @click="create">
                创建
              </n-button>
            </n-form>
          </div>

          <EmptyState
            v-if="forward.rules.length === 0 && !creating && !forward.busy"
            icon="link"
            title="还没有转发规则"
            description="把本机的端口搬到另一台设备上"
          />

          <div v-if="forward.busy && forward.rules.length === 0" class="ml-state">
            <n-spin size="large" />
          </div>

          <article
            v-for="rule in forward.rules"
            :key="rule.listen"
            class="ml-card ml-assist__rule"
          >
            <div class="ml-assist__rule-main">
              <div class="ml-assist__rule-route">
                <span class="ml-mono ml-assist__rule-listen">{{ rule.listen }}</span>
                <AppIcon class="ml-assist__rule-sep" name="chevron-right" :size="14" />
                <span class="ml-assist__rule-peer">{{ ruleDeviceName(rule.peer) }}</span>
              </div>
              <p class="ml-mono ml-assist__rule-target">目标 {{ rule.target }}</p>
              <div class="ml-assist__rule-foot">
                <span class="ml-label ml-mono">连接地址 {{ connectAddr(rule.listen) }}</span>
                <CopyButton
                  :value="connectAddr(rule.listen)"
                  aria-label="复制连接地址"
                  @copied="onCopied"
                  @failed="onCopyFailed"
                />
              </div>
            </div>

            <button
              class="ml-assist__rule-remove"
              type="button"
              aria-label="删除转发"
              @click="removeRule(rule.listen)"
            >
              <AppIcon name="trash" :size="17" />
            </button>
          </article>

          <p class="ml-label ml-assist__note">规则保存在守护进程内存中，重启后失效</p>
        </SectionGroup>
      </div>
    </div>
  </AppShell>
</template>

<style scoped>
.ml-assist {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: var(--ml-space-6);
}

.ml-assist__col {
  min-width: 0;
}

.ml-assist__peer {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-3);
  padding: var(--ml-space-4);
}

.ml-assist__peer-head {
  display: flex;
  align-items: flex-start;
  gap: var(--ml-space-3);
}

.ml-assist__peer-body {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
  flex: 1 1 auto;
}

.ml-assist__peer-name {
  font-size: var(--ml-size-item);
  font-weight: var(--ml-weight-semibold);
  color: var(--ml-color-text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ml-assist__peer-ip {
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
}

.ml-assist__ports {
  display: flex;
  flex-wrap: wrap;
  gap: var(--ml-space-2);
  padding-top: var(--ml-space-2);
  border-top: 1px solid var(--ml-color-border);
}

.ml-assist__port {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 32px;
  padding: 0 var(--ml-space-3);
  border: 1px solid var(--ml-color-border);
  border-radius: var(--ml-radius-sm);
  background: var(--ml-color-surface-sunken);
  color: var(--ml-color-text);
  font-family: inherit;
  font-size: var(--ml-size-caption);
  font-weight: var(--ml-weight-medium);
  cursor: pointer;
  transition:
    border-color var(--ml-duration-fast) var(--ml-ease),
    background var(--ml-duration-fast) var(--ml-ease),
    color var(--ml-duration-fast) var(--ml-ease);
}

.ml-assist__port::after {
  content: '';
  position: absolute;
  inset: -6px 0;
}

.ml-assist__port:hover:not(:disabled) {
  border-color: var(--ml-color-primary);
  background: var(--ml-color-primary-soft);
  color: var(--ml-color-primary-strong);
}

.ml-assist__port:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.ml-assist__port-num {
  color: var(--ml-color-text-muted);
  font-size: 11px;
}

.ml-assist__port:hover:not(:disabled) .ml-assist__port-num {
  color: var(--ml-color-primary-strong);
}

.ml-panel {
  padding: var(--ml-space-4);
}

.ml-assist__form-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: var(--ml-space-2);
}

.ml-alert {
  margin-bottom: var(--ml-space-3);
}

.ml-assist__rule {
  display: flex;
  align-items: flex-start;
  gap: var(--ml-space-3);
  padding: var(--ml-space-4);
}

.ml-assist__rule-main {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
  flex: 1 1 auto;
}

.ml-assist__rule-route {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.ml-assist__rule-listen {
  font-size: var(--ml-size-body);
  font-weight: var(--ml-weight-semibold);
  color: var(--ml-color-text);
}

.ml-assist__rule-sep {
  color: var(--ml-color-text-subtle);
}

.ml-assist__rule-peer {
  font-size: var(--ml-size-caption);
  font-weight: var(--ml-weight-medium);
  color: var(--ml-color-primary-strong);
}

.ml-assist__rule-target {
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
}

.ml-assist__rule-foot {
  display: flex;
  align-items: center;
  gap: var(--ml-space-2);
  margin-top: 2px;
}

.ml-assist__rule-remove {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 34px;
  height: 34px;
  border: 1px solid transparent;
  border-radius: var(--ml-radius-sm);
  background: none;
  color: var(--ml-color-text-subtle);
  cursor: pointer;
  flex-shrink: 0;
  transition:
    background var(--ml-duration-fast) var(--ml-ease),
    color var(--ml-duration-fast) var(--ml-ease);
}

.ml-assist__rule-remove::after {
  content: '';
  position: absolute;
  inset: -5px;
}

.ml-assist__rule-remove:hover {
  background: var(--ml-color-danger-soft);
  color: var(--ml-color-danger);
}

.ml-assist__note {
  padding: 0 var(--ml-space-1);
}

@media (min-width: 640px) {
  .ml-assist__form-row {
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--ml-space-3);
  }
}

@media (min-width: 1024px) {
  .ml-assist--split {
    grid-template-columns: repeat(2, minmax(0, 1fr));
    align-items: start;
  }
}
</style>
