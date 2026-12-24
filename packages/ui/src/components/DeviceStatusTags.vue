<script setup lang="ts">
/**
 * 设备状态徽章组：严格区分「在线状态」与「本机链路状态」，辅以等宽延迟指标。
 */
import { computed } from 'vue'
import { OFFLINE_LABEL, ONLINE_LABEL, linkLabelOf, linkStateOf, rttLabelOf } from '../api/device'
import type { Device } from '../api/types'

const props = defineProps<{
  /** 设备。 */
  device: Device
}>()

const linkState = computed(() => linkStateOf(props.device))
const linkLabel = computed(() => linkLabelOf(props.device))
const rttLabel = computed(() => rttLabelOf(props.device))

const linkTone = computed(() => {
  switch (linkState.value) {
    case 'direct':
      return 'success'
    case 'relay':
      return 'info'
    case 'connecting':
      return 'warning'
    default:
      return 'neutral'
  }
})
</script>

<template>
  <span class="ml-status">
    <span
      class="ml-badge"
      :class="device.online ? 'ml-badge--success' : 'ml-badge--neutral'"
    >
      <span class="ml-badge__dot" aria-hidden="true" />
      {{ device.online ? ONLINE_LABEL : OFFLINE_LABEL }}
    </span>

    <span
      v-if="!device.is_self"
      class="ml-badge"
      :class="`ml-badge--${linkTone}`"
    >
      {{ linkLabel }}
    </span>

    <span v-if="rttLabel" class="ml-badge ml-badge--rtt">
      {{ rttLabel }}
    </span>
  </span>
</template>

<style scoped>
.ml-status {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.ml-badge {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 22px;
  padding: 0 8px;
  border-radius: var(--ml-radius-xs);
  font-size: 11px;
  font-weight: var(--ml-weight-medium);
  line-height: 1;
  white-space: nowrap;
}

.ml-badge__dot {
  width: 6px;
  height: 6px;
  border-radius: var(--ml-radius-pill);
  background: currentColor;
  flex-shrink: 0;
}

.ml-badge--success {
  background: var(--ml-color-success-soft);
  color: var(--ml-color-success);
}

.ml-badge--info {
  background: var(--ml-color-info-soft);
  color: var(--ml-color-info);
}

.ml-badge--warning {
  background: var(--ml-color-warning-soft);
  color: var(--ml-color-warning);
}

.ml-badge--neutral {
  background: var(--ml-color-surface-sunken);
  color: var(--ml-color-text-muted);
}

.ml-badge--rtt {
  background: var(--ml-color-surface-sunken);
  color: var(--ml-color-text-muted);
  font-family: var(--ml-font-mono);
  font-variant-numeric: tabular-nums;
}
</style>
