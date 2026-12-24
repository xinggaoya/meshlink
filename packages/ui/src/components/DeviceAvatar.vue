<script setup lang="ts">
/**
 * 设备头像：按设备 ID 生成稳定渐变，内置在线指示点与本机角标。
 */
import { computed } from 'vue'
import { avatarGradient, avatarInitials } from '../api/avatar'
import type { Device } from '../api/types'

const props = defineProps<{
  /** 设备。 */
  device: Device
}>()

const background = computed(() => {
  const gradient = avatarGradient(props.device.id)
  return `background: linear-gradient(135deg, ${gradient.from}, ${gradient.to})`
})

const initials = computed(() => avatarInitials(props.device.alias))
</script>

<template>
  <span
    class="ml-avatar"
    :class="{ 'ml-avatar--offline': !device.online }"
    :style="background"
  >
    <span class="ml-avatar__text" aria-hidden="true">{{ initials }}</span>
    <span v-if="device.online" class="ml-avatar__dot" aria-hidden="true" />
    <span v-if="device.is_self" class="ml-avatar__self">本机</span>
  </span>
</template>

<style scoped>
.ml-avatar {
  position: relative;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 44px;
  height: 44px;
  flex: 0 0 auto;
  border-radius: var(--ml-radius-sm);
  color: #ffffff;
  font-size: 14px;
  font-weight: var(--ml-weight-semibold);
  letter-spacing: 0.02em;
  user-select: none;
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.22);
}

.ml-avatar--offline {
  filter: saturate(0.45) opacity(0.8);
}

.ml-avatar__text {
  line-height: 1;
}

.ml-avatar__dot {
  position: absolute;
  top: -3px;
  right: -3px;
  width: 11px;
  height: 11px;
  border-radius: var(--ml-radius-pill);
  background: var(--ml-color-success);
  box-shadow: 0 0 0 2px var(--ml-color-surface);
}

.ml-avatar__self {
  position: absolute;
  bottom: -6px;
  left: 50%;
  transform: translateX(-50%);
  padding: 0 6px;
  border-radius: var(--ml-radius-pill);
  background: var(--ml-color-primary);
  color: var(--ml-color-text-inverse);
  font-size: 10px;
  font-weight: var(--ml-weight-semibold);
  line-height: 16px;
  white-space: nowrap;
  box-shadow: 0 0 0 1.5px var(--ml-color-surface);
}
</style>
