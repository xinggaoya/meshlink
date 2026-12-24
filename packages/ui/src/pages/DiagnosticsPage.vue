<script setup lang="ts">
/**
 * 诊断：逐项体检与支持包导出（只读检查，不修改系统配置）。
 */
import { computed, onMounted, ref } from 'vue'
import { useMessage } from 'naive-ui'
import AppShell from '../components/AppShell.vue'
import CopyButton from '../components/CopyButton.vue'
import EmptyState from '../components/EmptyState.vue'
import { useDoctorStore } from '../stores/doctor'
import type { DoctorCheck, DoctorStatus } from '../api/types'

const doctor = useDoctorStore()
const message = useMessage()

const bundlePath = ref<string | null>(null)
const exporting = ref(false)

const STATUS_LABELS: Record<DoctorStatus, string> = {
  ok: '正常',
  warn: '警告',
  fail: '失败',
  skip: '跳过',
}

const STATUS_TYPES: Record<DoctorStatus, 'success' | 'warning' | 'error' | 'default'> = {
  ok: 'success',
  warn: 'warning',
  fail: 'error',
  skip: 'default',
}

const summary = computed(() => {
  const counts = doctor.counts
  const parts: string[] = []
  if (counts.ok > 0) {
    parts.push(`${counts.ok} 项正常`)
  }
  if (counts.warn > 0) {
    parts.push(`${counts.warn} 项警告`)
  }
  if (counts.fail > 0) {
    parts.push(`${counts.fail} 项失败`)
  }
  if (counts.skip > 0) {
    parts.push(`${counts.skip} 项跳过`)
  }
  return parts.join(' · ')
})

const needsAttention = computed(
  () => doctor.counts.fail > 0 || doctor.counts.warn > 0,
)

const ordered = computed(() => {
  const weight: Record<DoctorStatus, number> = { fail: 0, warn: 1, ok: 2, skip: 3 }
  return [...doctor.checks].sort((a, b) => weight[a.status] - weight[b.status])
})

onMounted(() => {
  void doctor.run()
})

async function refresh(): Promise<void> {
  const result = await doctor.run()
  if (!result.ok) {
    message.error(result.error ?? '诊断失败')
  }
}

async function exportBundle(): Promise<void> {
  exporting.value = true
  const result = await doctor.exportBundle()
  exporting.value = false
  if (!result.ok) {
    message.error(result.error ?? '导出失败')
    return
  }
  bundlePath.value = result.path ?? null
  message.success('支持包已导出')
}

function statusLabel(check: DoctorCheck): string {
  return STATUS_LABELS[check.status]
}

function statusType(check: DoctorCheck): 'success' | 'warning' | 'error' | 'default' {
  return STATUS_TYPES[check.status]
}

function onCopied(val: string): void {
  message.success(`已复制 ${val}`)
}
</script>

<template>
  <AppShell title="诊断" back-to="/me">
    <template #action>
      <n-button
        v-if="doctor.canExport"
        size="small"
        secondary
        :loading="exporting"
        @click="exportBundle"
      >
        导出支持包
      </n-button>
      <n-button size="small" type="primary" :loading="doctor.busy" @click="refresh">
        重新检查
      </n-button>
    </template>

    <div class="ml-diag">
      <section class="ml-card ml-panel">
        <div class="ml-diag__head">
          <div class="ml-diag__summary">
            <p class="ml-diag__title">体检结果</p>
            <p class="ml-label">{{ summary || '还没有结果' }}</p>
          </div>
          <div v-if="doctor.checks.length > 0" class="ml-diag__counters">
            <span class="ml-diag__counter ml-diag__counter--ok">正常 {{ doctor.counts.ok }}</span>
            <span class="ml-diag__counter ml-diag__counter--warn">警告 {{ doctor.counts.warn }}</span>
            <span class="ml-diag__counter ml-diag__counter--fail">失败 {{ doctor.counts.fail }}</span>
          </div>
        </div>

        <n-alert v-if="bundlePath" type="success" :bordered="false" class="ml-alert">
          <div class="ml-diag__bundle">
            <span>支持包已导出：<span class="ml-mono">{{ bundlePath }}</span></span>
            <CopyButton
              :value="bundlePath"
              aria-label="复制支持包路径"
              @copied="onCopied"
            />
          </div>
        </n-alert>

        <n-alert
          v-if="doctor.hasFailure"
          type="error"
          :bordered="false"
          class="ml-alert"
        >
          有项目没通过，照着下面的建议处理后再检查一次
        </n-alert>
        <n-alert
          v-else-if="needsAttention"
          type="warning"
          :bordered="false"
          class="ml-alert"
        >
          没有致命问题，但有几项值得留意
        </n-alert>

        <n-alert v-if="doctor.error" type="error" :bordered="false" class="ml-alert">
          {{ doctor.error }}
        </n-alert>
      </section>

      <div v-if="doctor.busy && doctor.checks.length === 0" class="ml-state">
        <n-spin size="large" />
      </div>

      <EmptyState
        v-else-if="doctor.checks.length === 0"
        icon="alert"
        title="还没有诊断结果"
        description="点「重新检查」跑一次"
      />

      <ul v-else class="ml-diag__list">
        <li
          v-for="check in ordered"
          :key="check.name"
          class="ml-card ml-diag__item"
          :class="`ml-diag__item--${check.status}`"
        >
          <div class="ml-diag__item-head">
            <span class="ml-diag__name">{{ check.name }}</span>
            <n-tag size="small" :bordered="false" :type="statusType(check)">
              {{ statusLabel(check) }}
            </n-tag>
          </div>
          <p class="ml-diag__detail">{{ check.detail }}</p>
          <p v-if="check.hint" class="ml-diag__hint">{{ check.hint }}</p>
        </li>
      </ul>
    </div>
  </AppShell>
</template>

<style scoped>
.ml-diag {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-4);
}

.ml-panel {
  padding: var(--ml-space-5);
}

.ml-diag__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-3);
  flex-wrap: wrap;
}

.ml-diag__summary {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.ml-diag__title {
  font-size: var(--ml-size-item);
  font-weight: var(--ml-weight-semibold);
  color: var(--ml-color-text);
}

.ml-diag__counters {
  display: flex;
  align-items: center;
  gap: var(--ml-space-2);
  flex-wrap: wrap;
}

.ml-diag__counter {
  display: inline-flex;
  align-items: center;
  height: 24px;
  padding: 0 10px;
  border-radius: var(--ml-radius-xs);
  font-size: 12px;
  font-weight: var(--ml-weight-medium);
  font-variant-numeric: tabular-nums;
}

.ml-diag__counter--ok {
  background: var(--ml-color-success-soft);
  color: var(--ml-color-success);
}

.ml-diag__counter--warn {
  background: var(--ml-color-warning-soft);
  color: var(--ml-color-warning);
}

.ml-diag__counter--fail {
  background: var(--ml-color-danger-soft);
  color: var(--ml-color-danger);
}

.ml-alert {
  margin-top: var(--ml-space-3);
}

.ml-diag__bundle {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-2);
  word-break: break-all;
}

.ml-diag__list {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-3);
  margin: 0;
  padding: 0;
  list-style: none;
}

.ml-diag__item {
  display: flex;
  flex-direction: column;
  gap: var(--ml-space-2);
  padding: var(--ml-space-4) var(--ml-space-5);
  border-left-width: 3px;
}

.ml-diag__item--ok {
  border-left-color: var(--ml-color-success);
}

.ml-diag__item--warn {
  border-left-color: var(--ml-color-warning);
}

.ml-diag__item--fail {
  border-left-color: var(--ml-color-danger);
}

.ml-diag__item--skip {
  border-left-color: var(--ml-color-border-strong);
}

.ml-diag__item-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-2);
}

.ml-diag__name {
  font-size: var(--ml-size-body);
  font-weight: var(--ml-weight-semibold);
  color: var(--ml-color-text);
}

.ml-diag__detail {
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text-muted);
}

.ml-diag__hint {
  padding: var(--ml-space-2) var(--ml-space-3);
  border-radius: var(--ml-radius-xs);
  background: var(--ml-color-surface-sunken);
  font-size: var(--ml-size-caption);
  color: var(--ml-color-text);
}
</style>
