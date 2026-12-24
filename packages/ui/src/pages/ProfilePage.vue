<script setup lang="ts">
/**
 * 我的：账号资料、网络连接状态、共享网络管理、外观主题与系统操作。
 */
import { computed, onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import { useMessage } from 'naive-ui'
import AppShell from '../components/AppShell.vue'
import AppIcon from '../components/AppIcon.vue'
import CopyButton from '../components/CopyButton.vue'
import EmptyState from '../components/EmptyState.vue'
import { useMeshStore } from '../stores/mesh'
import { useDoctorStore } from '../stores/doctor'
import { useNetworkStore } from '../stores/network'
import { useUpdateStore } from '../stores/update'
import { resolveBridge } from '../stores/mesh'
import { useThemeStore, type ThemeMode } from '../stores/theme'
import { copyText } from '../api/clipboard'
import { errorMessageOf } from '../api/types'
import type { RemoteHostSettings } from '../api/types'

const store = useMeshStore()
const doctor = useDoctorStore()
const network = useNetworkStore()
const update = useUpdateStore()
const theme = useThemeStore()
const router = useRouter()
const message = useMessage()

// **被控端的本地设置**（只有桌面端有 —— Web / 安卓不是被控端）。
const bridge = resolveBridge()
const hostSettings = ref<RemoteHostSettings | null>(null)

/** 这个平台有没有被控端设置（桌面端才有）。 */
const canHost = computed(() => typeof bridge.remoteDesktopHostSettings === 'function')

/** 读被控端设置。 */
async function loadHostSettings(): Promise<void> {
  if (!bridge.remoteDesktopHostSettings) {
    return
  }
  try {
    hostSettings.value = await bridge.remoteDesktopHostSettings()
  } catch {
    // 读不到就不显示这一块。
  }
}

/** 改被控端设置。 */
async function updateHostSettings(patch: Partial<RemoteHostSettings>): Promise<void> {
  if (!bridge.remoteDesktopSetHostSettings) {
    return
  }
  try {
    hostSettings.value = await bridge.remoteDesktopSetHostSettings(patch)
  } catch (err) {
    message.error(err instanceof Error ? err.message : '保存设置失败')
  }
}

// **开机自启**（只有桌面端支持 —— 安卓与 Web 控制台没有这个能力）。
const autostartEnabled = ref(false)
/** 系统里的自启状态读到过没 —— 没读到就不能开开关（显示「关」等于谎报）。 */
const autostartKnown = ref(false)
/** 正在写系统 —— 写的时候不再接新的点击。 */
const autostartBusy = ref(false)

/** 这个平台支不支持开机自启。 */
const canAutostart = computed(() => bridge.capabilities?.autostart === true)

/** 读系统里的自启状态（每次进页面都重读，不缓存）。 */
async function loadAutostart(): Promise<void> {
  if (!canAutostart.value || typeof bridge.autostartStatus !== 'function') {
    return
  }
  try {
    autostartEnabled.value = await bridge.autostartStatus()
    autostartKnown.value = true
  } catch {
    // 读不到就不显示开关（状态未知时显示「关」是骗人）。
  }
}

/** 改自启状态；失败要回滚，不能显示成已经改好了。 */
async function toggleAutostart(next: boolean): Promise<void> {
  if (typeof bridge.setAutostart !== 'function' || autostartBusy.value) {
    return
  }
  const previous = autostartEnabled.value
  autostartBusy.value = true
  autostartEnabled.value = next
  try {
    await bridge.setAutostart(next)
  } catch (err) {
    autostartEnabled.value = previous
    // **后端给的原因要原样显示** —— 桥接层抛的是 `{kind, message}` 普通对象，
    // 不是 Error 实例（`instanceof` 判断会把原因吞掉）。
    message.error(errorMessageOf(err) ?? '设置开机自启失败')
    autostartBusy.value = false
    return
  }
  // 写完**重读一次**系统状态：写成功不等于系统里就是那个状态
  // （auto-launch 先写 Run 值、再写 StartupApproved，第二步失败会返回错，
  //   但第一步已经写进系统了）。
  if (typeof bridge.autostartStatus === 'function') {
    try {
      autostartEnabled.value = await bridge.autostartStatus()
      autostartKnown.value = true
    } catch {
      // 读不到就保留刚写进去的值。
    }
  }
  autostartBusy.value = false
}

const serverLabel = computed(() => {
  if (store.serverConnected === true) {
    return '已连接'
  }
  if (store.serverConnected === false) {
    return '未连接'
  }
  return '未知'
})

const firewallLabel = computed(() => {
  if (store.firewallBlocked) {
    return '未放行'
  }
  if (store.firewall?.allowed === true) {
    return '已放行'
  }
  return '未知'
})

onMounted(() => {
  if (store.state === 'loading') {
    void store.refresh()
  }
  void store.loadAccount()
  if (network.supported) {
    void network.load()
  }
  void loadHostSettings()
  void loadAutostart()
  if (update.supported) {
    // 订阅后端推来的进度与「发现了新版本」通知。
    void update.subscribe()
    // 手动查一次：启动时的静默检查可能已经查过了，这里只是把状态补齐。
    void update.check()
  }
})

const creating = ref(false)
const newName = ref('')
const joining = ref(false)
const joinKey = ref('')

function toggleCreating(): void {
  creating.value = !creating.value
  joining.value = false
}

function toggleJoining(): void {
  joining.value = !joining.value
  creating.value = false
}

const currentNetworkId = computed(() => store.status?.network_id ?? null)

const currentNetworkName = computed(() => {
  const id = currentNetworkId.value
  if (!id) {
    return '个人网络'
  }
  return network.networks.find((item) => item.id === id)?.name ?? '共享网络'
})

const accountInitial = computed(() => {
  const name = store.username.trim()
  return name ? name.slice(0, 1).toUpperCase() : 'M'
})

const THEME_OPTIONS: Array<{ mode: ThemeMode; label: string }> = [
  { mode: 'light', label: '浅色' },
  { mode: 'dark', label: '深色' },
  { mode: 'system', label: '跟随系统' },
]

function onCopied(val: string): void {
  message.success(`已复制 ${val}`)
}

async function ensureFirewall(): Promise<void> {
  const result = await store.ensureFirewall()
  if (!result.ok) {
    message.error(result.error ?? '放行失败')
    return
  }
  message.success('已放行入站 UDP')
}

async function backToPersonal(): Promise<void> {
  const result = await network.switchToPersonal()
  if (!result.ok) {
    message.error(result.error ?? '切换失败')
    return
  }
  message.success('已回到个人网络')
}

async function createNetwork(): Promise<void> {
  const name = newName.value.trim()
  if (!name) {
    message.warning('给网络起个名字')
    return
  }
  const result = await network.create(name)
  if (!result.ok) {
    message.error(result.error ?? '创建失败')
    return
  }
  creating.value = false
  newName.value = ''
  message.success('网络已创建')
}

async function joinNetwork(): Promise<void> {
  const key = joinKey.value.trim()
  if (!key) {
    message.warning('填加入口令')
    return
  }
  const result = await network.join(key)
  if (!result.ok) {
    message.error(result.error ?? '加入失败')
    return
  }
  joining.value = false
  joinKey.value = ''
  message.success('已加入网络')
}

async function leaveNetwork(id: string): Promise<void> {
  const result = await network.leave(id)
  if (!result.ok) {
    message.error(result.error ?? '退出失败')
    return
  }
  message.success('已退出网络')
}

async function switchNetwork(id: string): Promise<void> {
  const result = await network.switchTo(id)
  if (!result.ok) {
    message.error(result.error ?? '切换失败')
    return
  }
  message.success('已切换网络')
}

async function copyJoinKey(key: string): Promise<void> {
  const ok = await copyText(key)
  if (ok) {
    message.success('已复制加入口令')
    return
  }
  message.warning('复制失败，手动选中复制')
}

async function logout(): Promise<void> {
  const result = await store.logout()
  if (!result.ok) {
    message.error(result.error ?? '退出登录失败')
    return
  }
  store.clearLastUsername()
  void router.push('/login')
}

async function switchAccount(): Promise<void> {
  const result = await store.logout()
  if (!result.ok) {
    message.error(result.error ?? '退出登录失败')
    return
  }
  void router.push('/login')
}

async function checkUpdate(): Promise<void> {
  const result = await update.check()
  if (!result.ok) {
    message.error(result.error ?? '检查更新失败')
    return
  }
  if (!update.available) {
    message.success('已是最新版本')
  }
}

async function downloadUpdate(): Promise<void> {
  const result = await update.download()
  if (!result.ok) {
    message.error(result.error ?? '下载更新失败')
  }
}

async function installUpdate(): Promise<void> {
  const result = await update.install()
  if (!result.ok) {
    message.error(result.error ?? '启动安装程序失败')
    return
  }
  message.success(result.hint ?? '安装程序已启动')
}

/** 安装包的大小（人类看得懂的）。 */
const packageSize = computed(() => {
  const bytes = update.size
  if (!bytes) {
    return ''
  }
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`
})
</script>

<template>
  <AppShell title="我的">
    <div class="ml-profile">
      <!-- 顶部账号概览卡 -->
      <section class="ml-card ml-profile__hero">
        <div class="ml-profile__identity">
          <div class="ml-profile__avatar" aria-hidden="true">{{ accountInitial }}</div>
          <div class="ml-profile__id-body">
            <p class="ml-profile__username">{{ store.username || '—' }}</p>
            <div class="ml-profile__chips">
              <span class="ml-profile__chip">{{ currentNetworkName }}</span>
              <span v-if="store.selfVip" class="ml-profile__chip ml-mono">{{ store.selfVip }}</span>
            </div>
          </div>
        </div>

        <div class="ml-profile__actions">
          <n-button v-if="doctor.supported" size="small" secondary @click="router.push('/diagnostics')">
            诊断
          </n-button>
          <n-button size="small" secondary :loading="store.busy" @click="switchAccount">
            切换账号
          </n-button>
          <n-button size="small" quaternary :loading="store.busy" @click="logout">
            退出登录
          </n-button>
        </div>
      </section>

      <!-- 核心信息双栏网格 -->
      <div class="ml-profile__grid">
        <section class="ml-card ml-panel">
          <h2 class="ml-section__title ml-panel__title">账号</h2>
          <div class="ml-rows">
            <div class="ml-row">
              <span class="ml-row__label">账号名</span>
              <span class="ml-row__value">{{ store.username || '—' }}</span>
            </div>
            <div class="ml-row">
              <span class="ml-row__label">设备名</span>
              <span class="ml-row__value">
                <n-button
                  v-if="store.selfId"
                  text
                  type="primary"
                  class="ml-profile__link"
                  @click="router.push(`/devices/${store.selfId}`)"
                >
                  {{ store.selfAlias || '—' }}
                </n-button>
                <template v-else>{{ store.selfAlias || '—' }}</template>
              </span>
            </div>
            <div class="ml-row">
              <span class="ml-row__label">虚拟 IP</span>
              <span class="ml-row__value ml-row__value--mono">
                {{ store.selfVip ?? '—' }}
                <CopyButton
                  v-if="store.selfVip"
                  :value="store.selfVip"
                  aria-label="复制虚拟 IP"
                  @copied="onCopied"
                />
              </span>
            </div>
            <div class="ml-row">
              <span class="ml-row__label">节点 ID</span>
              <span class="ml-row__value ml-row__value--mono">
                {{ store.status?.node_id ?? '—' }}
                <CopyButton
                  v-if="store.status?.node_id"
                  :value="store.status.node_id"
                  aria-label="复制节点 ID"
                  @copied="onCopied"
                />
              </span>
            </div>
            <div class="ml-row">
              <span class="ml-row__label">设备数</span>
              <span class="ml-row__value ml-mono">{{ store.deviceCount }}</span>
            </div>
          </div>
        </section>

        <div class="ml-profile__stack">
          <section class="ml-card ml-panel">
            <h2 class="ml-section__title ml-panel__title">网络</h2>
            <div class="ml-rows">
              <div class="ml-row">
                <span class="ml-row__label">会合服务器</span>
                <span class="ml-row__value">{{ serverLabel }}</span>
              </div>
              <div class="ml-row">
                <span class="ml-row__label">入站 UDP</span>
                <span class="ml-row__value">{{ firewallLabel }}</span>
              </div>
            </div>

            <n-alert v-if="store.firewallBlocked" type="warning" :bordered="false" class="ml-alert">
              <div class="ml-firewall">
                <span>入站 UDP 未放行，设备间只能走中继（延迟高）</span>
                <n-button size="small" type="primary" :loading="store.busy" @click="ensureFirewall">
                  授权放行
                </n-button>
              </div>
            </n-alert>

            <n-alert
              v-if="store.serverConnected === false"
              type="warning"
              :bordered="false"
              class="ml-alert"
            >
              未连接到会合服务器，正在重试
            </n-alert>
          </section>

          <section v-if="update.supported" class="ml-card ml-panel">
            <h2 class="ml-section__title ml-panel__title">更新</h2>
            <div class="ml-rows">
              <div class="ml-row">
                <span class="ml-row__label">当前版本</span>
                <span class="ml-row__value ml-mono">{{ store.status?.version ?? '—' }}</span>
              </div>
              <div v-if="update.available" class="ml-row">
                <span class="ml-row__label">新版本</span>
                <span class="ml-row__value ml-mono">
                  {{ update.version }}
                  <span v-if="packageSize" class="ml-label">· {{ packageSize }}</span>
                </span>
              </div>
            </div>

            <n-progress
              v-if="update.downloading"
              type="line"
              :percentage="update.percent"
              :show-indicator="false"
              class="ml-update__progress"
            />

            <div class="ml-profile__actions ml-update__actions">
              <template v-if="!update.available">
                <n-button size="small" secondary :loading="update.busy" @click="checkUpdate">
                  检查更新
                </n-button>
              </template>
              <template v-else-if="!update.ready">
                <n-button size="small" type="primary" :loading="update.busy" @click="downloadUpdate">
                  下载更新
                </n-button>
                <n-button size="small" quaternary :loading="update.busy" @click="checkUpdate">
                  重新检查
                </n-button>
              </template>
              <template v-else>
                <n-button size="small" type="primary" :loading="update.busy" @click="installUpdate">
                  安装
                </n-button>
                <n-button size="small" quaternary :loading="update.busy" @click="checkUpdate">
                  检查更新
                </n-button>
              </template>
            </div>

            <n-alert v-if="update.error" type="error" :bordered="false" class="ml-alert">
              {{ update.error }}
            </n-alert>
          </section>

          <section v-if="canHost && hostSettings" class="ml-card ml-panel">
            <h2 class="ml-section__title ml-panel__title">串流被控</h2>
            <div class="ml-rows">
              <div class="ml-row">
                <span class="ml-row__label">允许远程解锁</span>
                <n-switch
                  :value="hostSettings.allow_unlock"
                  @update:value="(value: boolean) => updateHostSettings({ allow_unlock: value })"
                />
              </div>
              <div class="ml-row">
                <span class="ml-row__label">允许改显示模式</span>
                <n-switch
                  :value="hostSettings.allow_display_mode"
                  @update:value="(value: boolean) => updateHostSettings({ allow_display_mode: value })"
                />
              </div>
              <div class="ml-row">
                <span class="ml-row__label">隐私屏</span>
                <n-switch
                  :value="hostSettings.privacy_screen"
                  @update:value="(value: boolean) => updateHostSettings({ privacy_screen: value })"
                />
              </div>
              <div class="ml-row">
                <span class="ml-row__label">断线后自动锁屏</span>
                <n-switch
                  :value="hostSettings.disconnect_lock"
                  @update:value="(value: boolean) => updateHostSettings({ disconnect_lock: value })"
                />
              </div>
            </div>
          </section>

          <section v-if="canAutostart" class="ml-card ml-panel">
            <h2 class="ml-section__title ml-panel__title">启动</h2>
            <div class="ml-rows">
              <div class="ml-row">
                <span class="ml-row__label">开机自启</span>
                <n-switch
                  v-if="autostartKnown"
                  class="ml-autostart__switch"
                  :value="autostartEnabled"
                  :disabled="autostartBusy"
                  @update:value="(value: boolean) => toggleAutostart(value)"
                />
                <span v-else class="ml-row__value">未知</span>
              </div>
            </div>
            <p class="ml-label ml-autostart__hint">登录后自动启动，仅驻留托盘</p>
          </section>

          <section class="ml-card ml-panel">
            <h2 class="ml-section__title ml-panel__title">外观</h2>
            <div class="ml-rows">
              <div class="ml-row">
                <span class="ml-row__label">深色模式</span>
                <n-switch :value="theme.isDark" @update:value="theme.toggle" />
              </div>
              <div class="ml-row">
                <span class="ml-row__label">主题方案</span>
                <div class="ml-segmented" role="group" aria-label="主题方案">
                  <button
                    v-for="opt in THEME_OPTIONS"
                    :key="opt.mode"
                    type="button"
                    class="ml-segmented__btn"
                    :class="{ 'ml-segmented__btn--active': theme.mode === opt.mode }"
                    @click="theme.setMode(opt.mode)"
                  >
                    {{ opt.label }}
                  </button>
                </div>
              </div>
            </div>
          </section>
        </div>
      </div>

      <!-- 共享网络 -->
      <section v-if="network.supported" class="ml-card ml-panel">
        <div class="ml-profile__net-head">
          <div>
            <h2 class="ml-section__title">共享网络</h2>
            <p class="ml-label">当前网络 · {{ currentNetworkName }}</p>
          </div>
          <div class="ml-profile__actions">
            <n-button size="small" secondary @click="toggleCreating">
              新建网络
            </n-button>
            <n-button size="small" secondary @click="toggleJoining">
              加入网络
            </n-button>
            <n-button
              v-if="currentNetworkId"
              size="small"
              type="primary"
              :loading="network.busy"
              @click="backToPersonal"
            >
              回到个人网络
            </n-button>
          </div>
        </div>

        <n-form v-if="creating" label-placement="top" class="ml-profile__form">
          <n-form-item label="网络名">
            <n-input v-model:value="newName" placeholder="例如「家里」" />
          </n-form-item>
          <n-button type="primary" :loading="network.busy" @click="createNetwork">
            创建
          </n-button>
        </n-form>

        <n-form v-if="joining" label-placement="top" class="ml-profile__form">
          <n-form-item label="加入口令">
            <n-input v-model:value="joinKey" placeholder="网络创建者给的那串" />
          </n-form-item>
          <n-button type="primary" :loading="network.busy" @click="joinNetwork">
            加入
          </n-button>
        </n-form>

        <n-alert v-if="network.error" type="error" :bordered="false" class="ml-alert">
          {{ network.error }}
        </n-alert>

        <EmptyState
          v-if="network.networks.length === 0 && !creating && !joining"
          class="ml-profile__net-empty"
          icon="layers"
          title="还没有加入共享网络"
          description="新建一个或用口令加入"
        />

        <div v-else-if="network.networks.length > 0" class="ml-profile__net-grid">
          <article
            v-for="item in network.networks"
            :key="item.id"
            class="ml-surface-sunken ml-profile__network"
            :class="{ 'ml-profile__network--current': item.id === currentNetworkId }"
          >
            <div class="ml-profile__network-head">
              <span class="ml-profile__network-name">{{ item.name }}</span>
              <n-tag
                v-if="item.id === currentNetworkId"
                size="small"
                type="success"
                :bordered="false"
              >
                当前
              </n-tag>
              <n-tag v-else-if="item.role === 'owner'" size="small" :bordered="false">
                创建者
              </n-tag>
            </div>

            <div class="ml-profile__network-meta">
              {{ item.member_count }} 人 · {{ item.device_count }} 台设备
            </div>

            <button
              class="ml-profile__network-key"
              type="button"
              @click="copyJoinKey(item.join_key)"
            >
              <AppIcon name="copy" :size="13" />
              <span class="ml-mono">加入口令 {{ item.join_key }}</span>
            </button>

            <div class="ml-profile__actions">
              <n-button
                v-if="item.id !== currentNetworkId"
                size="small"
                type="primary"
                :loading="network.busy"
                @click="switchNetwork(item.id)"
              >
                进入
              </n-button>
              <n-button
                size="small"
                quaternary
                :loading="network.busy"
                @click="leaveNetwork(item.id)"
              >
                退出
              </n-button>
            </div>
          </article>
        </div>
      </section>

      <!-- 版本信息 -->
      <footer class="ml-profile__about">
        <AppIcon name="info" :size="16" />
        <span>meshlink</span>
        <span class="ml-mono ml-profile__version">{{ store.status?.version ?? '—' }}</span>
      </footer>
    </div>
  </AppShell>
</template>

<style scoped>
.ml-profile {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-4);
}

.ml-profile__hero {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-4);
  padding: var(--ml-space-5);
}

.ml-profile__identity {
  display: flex;
  align-items: center;
  gap: var(--ml-space-4);
  min-width: 0;
}

.ml-profile__avatar {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 52px;
  height: 52px;
  border-radius: var(--ml-radius-md);
  background: var(--ml-color-primary);
  color: var(--ml-color-text-inverse);
  font-size: 20px;
  font-weight: var(--ml-weight-bold);
  flex-shrink: 0;
}

.ml-profile__id-body {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
}

.ml-profile__username {
  font-size: 18px;
  font-weight: var(--ml-weight-bold);
  color: var(--ml-color-text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ml-profile__chips {
  display: flex;
  align-items: center;
  gap: var(--ml-space-2);
  flex-wrap: wrap;
}

.ml-profile__chip {
  display: inline-flex;
  align-items: center;
  height: 22px;
  padding: 0 8px;
  border-radius: var(--ml-radius-xs);
  background: var(--ml-color-surface-sunken);
  color: var(--ml-color-text-muted);
  font-size: 11px;
  font-weight: var(--ml-weight-medium);
}

.ml-profile__grid {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: var(--ml-space-4);
}

.ml-profile__stack {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-4);
}

.ml-panel {
  padding: var(--ml-space-5);
}

.ml-panel__title {
  margin-bottom: var(--ml-space-2);
}

.ml-alert {
  margin-top: var(--ml-space-3);
}

.ml-update__progress {
  margin-top: var(--ml-space-3);
}

.ml-update__actions {
  margin-top: var(--ml-space-3);
}

.ml-firewall {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-3);
  flex-wrap: wrap;
}

.ml-profile__actions {
  display: flex;
  align-items: center;
  gap: var(--ml-space-2);
  flex-wrap: wrap;
}

.ml-profile__net-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-3);
  flex-wrap: wrap;
}

.ml-profile__form {
  margin-top: var(--ml-space-4);
  padding: var(--ml-space-4);
  border-radius: var(--ml-radius-sm);
  background: var(--ml-color-surface-sunken);
  border: 1px solid var(--ml-color-border);
}

.ml-profile__net-empty {
  margin-top: var(--ml-space-4);
}

.ml-profile__net-grid {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: var(--ml-space-3);
  margin-top: var(--ml-space-4);
}

.ml-profile__network {
  padding: var(--ml-space-4);
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-2);
}

.ml-profile__network--current {
  border-color: var(--ml-color-primary);
}

.ml-profile__network-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-2);
}

.ml-profile__network-name {
  font-size: var(--ml-size-item);
  font-weight: var(--ml-weight-semibold);
  color: var(--ml-color-text);
}

.ml-profile__network-meta {
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
}

.ml-profile__network-key {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 6px 8px;
  border: 1px solid var(--ml-color-border);
  border-radius: var(--ml-radius-xs);
  background: var(--ml-color-surface);
  color: var(--ml-color-text-muted);
  font-family: inherit;
  font-size: var(--ml-size-caption);
  text-align: left;
  word-break: break-all;
  cursor: pointer;
  transition:
    border-color var(--ml-duration-fast) var(--ml-ease),
    color var(--ml-duration-fast) var(--ml-ease);
}

.ml-profile__network-key:hover {
  border-color: var(--ml-color-primary);
  color: var(--ml-color-primary-strong);
}

.ml-segmented {
  display: inline-flex;
  padding: 2px;
  border-radius: var(--ml-radius-sm);
  background: var(--ml-color-surface-sunken);
  border: 1px solid var(--ml-color-border);
}

.ml-segmented__btn {
  height: 28px;
  padding: 0 10px;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: var(--ml-color-text-muted);
  font-family: inherit;
  font-size: 12px;
  font-weight: var(--ml-weight-medium);
  cursor: pointer;
  transition:
    background var(--ml-duration-fast) var(--ml-ease),
    color var(--ml-duration-fast) var(--ml-ease);
}

.ml-segmented__btn--active {
  background: var(--ml-color-surface);
  color: var(--ml-color-text);
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.08);
}

.ml-autostart__hint {
  margin-top: var(--ml-space-2);
}

.ml-profile__about {
  display: flex;
  align-items: center;
  gap: var(--ml-space-2);
  padding: var(--ml-space-2) var(--ml-space-1);
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-subtle);
}

.ml-profile__version {
  margin-left: auto;
}

.ml-profile__link {
  font-size: var(--ml-size-body);
  padding: 0;
}

@media (min-width: 1024px) {
  .ml-profile__hero {
    flex-direction: row;
    align-items: center;
    justify-content: space-between;
  }

  .ml-profile__grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
    align-items: start;
  }

  .ml-profile__net-grid {
    grid-template-columns: repeat(auto-fill, minmax(280px, 1fr));
  }
}
</style>
