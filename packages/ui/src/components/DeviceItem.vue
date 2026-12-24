<script setup lang="ts">
/**
 * 设备条目（响应式双形态）。
 *
 * - 移动端（<1024px）：紧凑水平行，点击进入详情，右侧附带快捷复制 IP 与箭头。
 * - 桌面端（≥1024px）：精致网格卡片，顶部为头像 + 设备名 + 快捷复制，中部为等宽地址，
 *   底部为在线/链路/延迟状态徽章。
 */
import { computed } from 'vue'
import AppIcon from './AppIcon.vue'
import CopyButton from './CopyButton.vue'
import DeviceAvatar from './DeviceAvatar.vue'
import DeviceStatusTags from './DeviceStatusTags.vue'
import { formatBytes } from '../api/device'
import type { Device } from '../api/types'

const props = withDefaults(
  defineProps<{
    /** 设备。 */
    device: Device
    /** 主标题是否切换为虚拟 IP。 */
    showIp?: boolean
  }>(),
  { showIp: false },
)

const emit = defineEmits<{
  (event: 'select'): void
  (event: 'copied', value: string): void
}>()

const primary = computed(() => {
  if (props.showIp) {
    return props.device.vip ?? '—'
  }
  return props.device.alias || '—'
})

const secondary = computed(() => {
  if (props.showIp) {
    return props.device.alias || '—'
  }
  return props.device.vip ?? '—'
})

const trafficSummary = computed(() => {
  if (props.device.is_self) {
    return null
  }
  const rx = props.device.rx_bytes ?? 0
  const tx = props.device.tx_bytes ?? 0
  if (rx === 0 && tx === 0) {
    return null
  }
  return `↓ ${formatBytes(rx)} · ↑ ${formatBytes(tx)}`
})
</script>

<template>
  <article
    class="ml-device"
    :class="{ 'ml-device--offline': !device.online }"
  >
    <button class="ml-device__main" type="button" @click="emit('select')">
      <DeviceAvatar class="ml-device__avatar" :device="device" />

      <span class="ml-device__content">
        <span class="ml-device__heading">
          <span
            class="ml-device__title"
            :class="{ 'ml-mono': showIp }"
            :title="primary"
          >
            {{ primary }}
          </span>
          <span
            class="ml-device__sub"
            :class="{ 'ml-mono': !showIp }"
            :title="secondary"
          >
            {{ secondary }}
          </span>
        </span>

        <span class="ml-device__footer">
          <DeviceStatusTags :device="device" />
          <span v-if="trafficSummary" class="ml-device__traffic ml-mono">
            {{ trafficSummary }}
          </span>
        </span>
      </span>

      <AppIcon class="ml-device__chevron" name="chevron-right" :size="16" />
    </button>

    <div v-if="device.vip" class="ml-device__quick">
      <CopyButton
        :value="device.vip"
        :aria-label="`复制 ${device.alias} 的虚拟 IP`"
        @copied="(val) => emit('copied', val)"
      />
    </div>
  </article>
</template>

<style scoped>
.ml-device {
  position: relative;
  display: flex;
  align-items: center;
  background: var(--ml-color-surface);
  border: 1px solid var(--ml-color-border);
  border-radius: var(--ml-radius-md);
  box-shadow: var(--ml-shadow-card);
  transition:
    border-color var(--ml-duration-fast) var(--ml-ease),
    background var(--ml-duration-fast) var(--ml-ease);
}

.ml-device:hover {
  border-color: var(--ml-color-border-strong);
  background: var(--ml-color-surface-elevated);
}

.ml-device--offline {
  background: var(--ml-color-surface);
}

.ml-device__main {
  display: flex;
  align-items: center;
  gap: var(--ml-space-3);
  width: 100%;
  min-width: 0;
  padding: var(--ml-space-3) var(--ml-space-3) var(--ml-space-3) var(--ml-space-4);
  border: none;
  border-radius: var(--ml-radius-md);
  background: none;
  color: inherit;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
}

.ml-device__content {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  flex: 1 1 auto;
}

.ml-device__heading {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.ml-device__title {
  font-size: var(--ml-size-item);
  font-weight: var(--ml-weight-semibold);
  color: var(--ml-color-text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ml-device__sub {
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ml-device__footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-2);
  flex-wrap: wrap;
}

.ml-device__traffic {
  font-size: 11px;
  color: var(--ml-color-text-subtle);
}

.ml-device__chevron {
  color: var(--ml-color-text-subtle);
  flex-shrink: 0;
}

.ml-device__quick {
  display: flex;
  align-items: center;
  padding-right: var(--ml-space-3);
  flex-shrink: 0;
}

@media (min-width: 1024px) {
  .ml-device {
    align-items: stretch;
  }

  .ml-device__main {
    flex-direction: column;
    align-items: stretch;
    gap: var(--ml-space-3);
    padding: var(--ml-space-4);
  }

  .ml-device__avatar {
    width: 44px;
    height: 44px;
  }

  .ml-device__heading {
    padding-right: 40px;
  }

  .ml-device__footer {
    padding-top: var(--ml-space-2);
    border-top: 1px solid var(--ml-color-border);
  }

  .ml-device__chevron {
    display: none;
  }

  .ml-device__quick {
    position: absolute;
    top: var(--ml-space-4);
    right: var(--ml-space-4);
    padding-right: 0;
  }
}
</style>
