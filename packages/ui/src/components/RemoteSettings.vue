<script setup lang="ts">
/**
 * 串流远程桌面的悬浮设置按钮与浮层面板。
 *
 * **承载低频设置项**（显示器、分辨率策略、显示适配、远端档位、帧率、画质、
 * 被控端显示模式、隐私模式状态）；高频操作（返回 / 全屏 / 断开）在顶部栏。
 *
 * **文案克制**：只放标签、数据与标准交互占位符。
 */
import { computed, ref } from 'vue'

import { SCALE_PRESETS, type FitMode, type RemoteScale } from '../api/scale'
import type { MonitorInfo, RemoteDisplayMode } from '../api/types'

const props = defineProps<{
  /** 远端分辨率策略（`host` / `viewer` / `preset`）。 */
  scaleMode: RemoteScale
  /** 本地显示适配。 */
  fitMode: FitMode
  /** 远端预设档位索引。 */
  presetIndex: number
  /** 目标帧率。 */
  targetFps: number
  /** 可用的最高帧率（超过它的帧率档位置灰）。 */
  maxFps?: number | null
  /** 码率档位（千比特每秒；`0` = 自动）。 */
  bitrate: number | null
  /** 被控端的显示器列表。 */
  monitors: MonitorInfo[]
  /** 当前选中的显示器（`null` = 主屏）。 */
  monitor: number | null
  /** 被控端支持的显示模式（为空 = 不显示这一段）。 */
  displayModes: RemoteDisplayMode[]
  /** 被控端开了隐私模式。 */
  privacy: boolean
}>()

const emit = defineEmits<{
  (event: 'swap-scale'): void
  (event: 'update:scale-mode', mode: RemoteScale): void
  (event: 'update:fit-mode', mode: FitMode): void
  (event: 'update:preset-index', index: number): void
  (event: 'update:fps', fps: number): void
  (event: 'update:bitrate', kbps: number): void
  (event: 'switch-monitor', id: number | null): void
  (event: 'set-display-mode', mode: { w: number; h: number; fps: number }): void
  (event: 'restore-display-mode'): void
}>()

/** 面板是否展开。 */
const open = ref(false)

/** 帧率档位。 */
const fpsOptions = [15, 30, 60]

/** 码率档位（千比特每秒；`0` = 自动）。 */
const bitrateOptions = [
  { value: 0, label: '自动' },
  { value: 2000, label: '2 Mbps' },
  { value: 4000, label: '4 Mbps' },
  { value: 8000, label: '8 Mbps' },
  { value: 12000, label: '12 Mbps' },
  { value: 20000, label: '20 Mbps' },
]

/** 显示适配档位。 */
const fitOptions: Array<{ value: FitMode; label: string }> = [
  { value: 'fit', label: '完整显示' },
  { value: 'fill', label: '铺满' },
  { value: 'actual', label: '1:1' },
  { value: 0.5, label: '50%' },
  { value: 0.75, label: '75%' },
  { value: 1, label: '100%' },
  { value: 1.5, label: '150%' },
]

/** 显示器选项（`-1` = 主屏）。 */
const monitorOptions = computed(() => {
  const list = props.monitors ?? []
  if (list.length <= 1) {
    return []
  }
  return [
    { value: -1, label: '主显示器' },
    ...list.map((item) => ({
      value: item.id,
      label: `显示器 ${item.id + 1}（${item.w}×${item.h}）`,
    })),
  ]
})

/** 互换按钮上显示的目标策略。 */
const swapTargetLabel = computed(() =>
  props.scaleMode === 'host' ? '跟随主控' : '跟随被控端',
)

/** 被控端有没有开放显示模式。 */
const hasDisplayModes = computed(() => (props.displayModes ?? []).length > 0)

/** 当前远端档位的尺寸。 */
const activePresetSize = computed(() => {
  const preset = SCALE_PRESETS[props.presetIndex]
  return preset ? `${preset.w}×${preset.h}` : '—'
})

/** 把 `1920x1080@60` 解析成显示模式。 */
function parseDisplayMode(raw: string): { w: number; h: number; fps: number } {
  const [size, fps] = raw.split('@')
  const [w, h] = (size ?? '').split('x')
  return { w: Number(w), h: Number(h), fps: Number(fps) }
}

/** 切换显示器。 */
function onMonitorChange(event: Event): void {
  const raw = Number((event.target as HTMLSelectElement).value)
  emit('switch-monitor', raw < 0 ? null : raw)
}

/** 切换显示适配。 */
function onFitChange(event: Event): void {
  const raw = (event.target as HTMLSelectElement).value
  const option = fitOptions.find((item) => String(item.value) === raw)
  if (option) {
    emit('update:fit-mode', option.value)
  }
}

/** 切换目标帧率。 */
function onFpsChange(event: Event): void {
  emit('update:fps', Number((event.target as HTMLSelectElement).value))
}

/** 切换码率档位。 */
function onBitrateChange(event: Event): void {
  emit('update:bitrate', Number((event.target as HTMLSelectElement).value))
}

/** 切换被控端显示模式。 */
function onDisplayModeChange(event: Event): void {
  const raw = (event.target as HTMLSelectElement).value
  if (!raw) {
    return
  }
  emit('set-display-mode', parseDisplayMode(raw))
}
</script>

<template>
  <div class="ml-settings">
    <div v-if="open" class="ml-settings__panel">
      <div class="ml-settings__title">显示设置</div>

      <label v-if="monitorOptions.length > 0" class="ml-settings__row">
        <span class="ml-settings__label">显示器</span>
        <select
          class="ml-settings__select ml-settings__monitor"
          aria-label="显示器"
          :value="monitor ?? -1"
          @change="onMonitorChange"
        >
          <option v-for="option in monitorOptions" :key="option.value" :value="option.value">
            {{ option.label }}
          </option>
        </select>
      </label>

      <div class="ml-settings__row">
        <span class="ml-settings__label">分辨率</span>
        <button class="ml-settings__swap" type="button" @click="emit('swap-scale')">
          <span class="ml-settings__swap-icon" aria-hidden="true">⇄</span>
          {{ swapTargetLabel }}
        </button>
      </div>

      <label class="ml-settings__row">
        <span class="ml-settings__label">显示适配</span>
        <select
          class="ml-settings__select ml-settings__fit"
          aria-label="显示适配"
          :value="String(fitMode)"
          @change="onFitChange"
        >
          <option
            v-for="option in fitOptions"
            :key="String(option.value)"
            :value="String(option.value)"
          >
            {{ option.label }}
          </option>
        </select>
      </label>

      <div class="ml-settings__row ml-settings__row--block">
        <div class="ml-settings__row-head">
          <span class="ml-settings__label">远端档位</span>
          <span class="ml-settings__value">{{ activePresetSize }}</span>
        </div>
        <div class="ml-settings__presets">
          <button
            v-for="(preset, index) in SCALE_PRESETS"
            :key="preset.label"
            class="ml-settings__preset"
            :class="{ 'ml-settings__preset--active': index === presetIndex }"
            type="button"
            :aria-pressed="index === presetIndex"
            @click="emit('update:preset-index', index)"
          >
            {{ preset.label }}
          </button>
        </div>
      </div>

      <label class="ml-settings__row">
        <span class="ml-settings__label">帧率</span>
        <select
          class="ml-settings__select ml-settings__fps"
          aria-label="帧率"
          :value="String(targetFps)"
          @change="onFpsChange"
        >
          <option
            v-for="option in fpsOptions"
            :key="option"
            :value="String(option)"
            :disabled="maxFps !== null && maxFps !== undefined && option > maxFps"
          >
            {{ option }} fps
          </option>
        </select>
      </label>

      <label class="ml-settings__row">
        <span class="ml-settings__label">画质</span>
        <select
          class="ml-settings__select ml-settings__bitrate"
          aria-label="画质"
          :value="String(bitrate ?? 0)"
          @change="onBitrateChange"
        >
          <option
            v-for="option in bitrateOptions"
            :key="option.value"
            :value="String(option.value)"
          >
            {{ option.label }}
          </option>
        </select>
      </label>

      <div v-if="hasDisplayModes" class="ml-settings__section ml-settings__display-modes">
        <label class="ml-settings__row">
          <span class="ml-settings__label">显示模式</span>
          <select
            class="ml-settings__select ml-settings__display-mode"
            aria-label="显示模式"
            value=""
            @change="onDisplayModeChange"
          >
            <option value="">选择</option>
            <option
              v-for="mode in displayModes"
              :key="`${mode.w}x${mode.h}@${mode.fps}`"
              :value="`${mode.w}x${mode.h}@${mode.fps}`"
            >
              {{ mode.w }}×{{ mode.h }} @ {{ mode.fps }}
            </option>
          </select>
        </label>
        <button class="ml-settings__action" type="button" @click="emit('restore-display-mode')">
          恢复显示
        </button>
      </div>

      <div class="ml-settings__row">
        <span class="ml-settings__label">隐私模式</span>
        <span class="ml-settings__value">{{ privacy ? '开启' : '关闭' }}</span>
      </div>
    </div>

    <button
      class="ml-settings__fab"
      type="button"
      aria-label="显示设置"
      :aria-expanded="open"
      @click="open = !open"
    >
      <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
        <path
          d="M12 15.5a3.5 3.5 0 1 0 0-7 3.5 3.5 0 0 0 0 7Zm8.94-2.5a8.5 8.5 0 0 0-.12-1.32l2.06-1.6a.5.5 0 0 0 .12-.62l-1.95-3.37a.5.5 0 0 0-.6-.22l-2.42.97a7.4 7.4 0 0 0-2.28-1.32l-.36-2.57a.5.5 0 0 0-.5-.42h-3.9a.5.5 0 0 0-.49.42l-.37 2.57a7.4 7.4 0 0 0-2.28 1.32l-2.42-.97a.5.5 0 0 0-.6.22L2.02 9.46a.5.5 0 0 0 .12.62l2.06 1.6a8.6 8.6 0 0 0 0 2.64l-2.06 1.6a.5.5 0 0 0-.12.62l1.95 3.37a.5.5 0 0 0 .6.22l2.42-.97c.69.57 1.46 1.03 2.28 1.32l.37 2.57a.5.5 0 0 0 .49.42h3.9a.5.5 0 0 0 .5-.42l.36-2.57a7.4 7.4 0 0 0 2.28-1.32l2.42.97a.5.5 0 0 0 .6-.22l1.95-3.37a.5.5 0 0 0-.12-.62l-2.06-1.6c.08-.43.12-.87.12-1.32Z"
          fill="currentColor"
        />
      </svg>
    </button>
  </div>
</template>

<style scoped>
.ml-settings {
  position: absolute;
  right: var(--ml-space-3);
  bottom: var(--ml-space-3);
  z-index: 3;
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: var(--ml-space-2);
}

.ml-settings__panel {
  width: min(320px, calc(100vw - var(--ml-space-6)));
  max-height: 60vh;
  overflow-y: auto;
  padding: var(--ml-space-3);
  border-radius: var(--ml-radius-md);
  background: var(--ml-color-surface);
  border: 1px solid var(--ml-color-border);
  box-shadow: var(--ml-shadow-float);
}

@media (min-width: 1024px) {
  .ml-settings__panel {
    width: 340px;
  }
}

.ml-settings__title {
  font-size: var(--ml-size-caption);
  font-weight: var(--ml-weight-semibold);
  color: var(--ml-color-text-muted);
  margin-bottom: var(--ml-space-2);
}

.ml-settings__row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-2);
  margin-bottom: var(--ml-space-2);
}

.ml-settings__row:last-child {
  margin-bottom: 0;
}

.ml-settings__row--block {
  flex-direction: column;
  align-items: stretch;
  gap: var(--ml-space-1);
}

.ml-settings__row-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-2);
}

.ml-settings__label {
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
  white-space: nowrap;
}

.ml-settings__value {
  font-size: var(--ml-size-caption);
  font-family: var(--ml-font-mono);
  color: var(--ml-color-text);
}

.ml-settings__select {
  flex: 1;
  min-width: 0;
  max-width: 60%;
  border: 1px solid var(--ml-color-border);
  background: var(--ml-color-surface);
  color: var(--ml-color-text);
  border-radius: var(--ml-radius-sm);
  padding: var(--ml-space-1) var(--ml-space-2);
  font-size: var(--ml-size-caption);
  font-family: var(--ml-font-mono);
}

.ml-settings__select option:disabled {
  color: var(--ml-color-text-subtle);
}

.ml-settings__swap {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: var(--ml-space-1);
  border: 1px solid var(--ml-color-border);
  background: var(--ml-color-surface);
  color: var(--ml-color-text);
  border-radius: var(--ml-radius-sm);
  padding: var(--ml-space-1) var(--ml-space-2);
  font-size: var(--ml-size-caption);
  cursor: pointer;
  transition:
    border-color var(--ml-duration-fast) var(--ml-ease),
    color var(--ml-duration-fast) var(--ml-ease);
}

.ml-settings__swap:hover {
  border-color: var(--ml-color-primary);
  color: var(--ml-color-primary);
}

.ml-settings__swap-icon {
  font-family: var(--ml-font-mono);
}

.ml-settings__presets {
  display: flex;
  flex-wrap: wrap;
  gap: var(--ml-space-1);
}

.ml-settings__preset {
  border: 1px solid var(--ml-color-border);
  background: var(--ml-color-surface);
  color: var(--ml-color-text-muted);
  border-radius: var(--ml-radius-xs);
  padding: var(--ml-space-1) var(--ml-space-2);
  font-size: var(--ml-size-caption);
  cursor: pointer;
  transition:
    border-color var(--ml-duration-fast) var(--ml-ease),
    color var(--ml-duration-fast) var(--ml-ease);
}

.ml-settings__preset--active {
  border-color: var(--ml-color-primary);
  color: var(--ml-color-primary);
  background: var(--ml-color-primary-soft);
}

.ml-settings__section {
  margin-bottom: var(--ml-space-2);
}

.ml-settings__action {
  width: 100%;
  border: 1px solid var(--ml-color-border);
  background: var(--ml-color-surface);
  color: var(--ml-color-text);
  border-radius: var(--ml-radius-sm);
  padding: var(--ml-space-1) var(--ml-space-2);
  font-size: var(--ml-size-caption);
  cursor: pointer;
  transition:
    border-color var(--ml-duration-fast) var(--ml-ease),
    color var(--ml-duration-fast) var(--ml-ease);
}

.ml-settings__action:hover {
  border-color: var(--ml-color-primary);
  color: var(--ml-color-primary);
}

.ml-settings__fab {
  width: 44px;
  height: 44px;
  flex: 0 0 auto;
  display: flex;
  align-items: center;
  justify-content: center;
  border-radius: var(--ml-radius-pill);
  border: 1px solid var(--ml-color-border);
  background: var(--ml-color-surface);
  color: var(--ml-color-text-muted);
  box-shadow: var(--ml-shadow-float);
  cursor: pointer;
  opacity: 0.75;
  transition:
    opacity var(--ml-duration-fast) var(--ml-ease),
    color var(--ml-duration-fast) var(--ml-ease);
}

.ml-settings__fab:hover,
.ml-settings__fab:focus-visible {
  opacity: 1;
  color: var(--ml-color-primary);
}

.ml-settings__fab svg {
  width: 20px;
  height: 20px;
}
</style>
