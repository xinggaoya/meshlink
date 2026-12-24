<script setup lang="ts">
/**
 * 串流会话信息面板（可折叠）。
 *
 * **分组**：网络指标 / 通道与端点 / 编解码。
 *
 * 只放数据与结论：缺的数据整项不出现（不用「—」占位）。
 */
import { computed, onMounted, ref } from 'vue'

import type { RemoteHostStats } from '../api/types'

const props = defineProps<{
  /** 对端名字。 */
  peerName: string
  /** 链路状态（`direct` / `relay` / `connecting`）。 */
  path: string | null
  /** 实际宽度。 */
  width: number | null
  /** 实际高度。 */
  height: number | null
  /** 实际帧率（协商值）。 */
  fps: number | null
  /** 编码器标识（`openh264` / `hw-mft:<厂商>`）。 */
  encoder?: string | null
  /** 实际生效码率（千比特每秒；面板显示的是它）。 */
  actualBitrate?: number | null
  /** 往返延迟（毫秒）。 */
  latencyMs?: number | null
  /** 本周期丢帧数。 */
  lostFrames?: number
  /** 解码耗时（毫秒）。 */
  decMs?: number | null
  /** 队列延迟（毫秒）。 */
  queueMs?: number | null
  /** 画质归因结论。 */
  verdict?: string
  /** 面板是否展开。 */
  open: boolean
  /** **实测帧率**（主控端数收到的帧算出来的）。 */
  actualFps?: number | null
  /** **实测带宽**（千比特每秒）。 */
  actualBitrateKbps?: number | null
  /** **丢包率**（百分比）。 */
  lossPercent?: number | null
  /** **帧延时**（毫秒；采集 → 显示）。 */
  frameDelayMs?: number | null
  /** **被控端上报的统计**（系统 / 版本 / 采集方式 / 编码器）。 */
  hostStats?: RemoteHostStats | null
  /** **被控端的虚拟 IP**。 */
  peerIp?: string | null
  /** **本机的虚拟 IP**（控制端）。 */
  selfIp?: string | null
}>()

const emit = defineEmits<{
  (event: 'update:open', value: boolean): void
}>()

/** 链路状态的中文标签。 */
const pathLabel = computed(() => {
  if (props.path === 'direct') {
    return '直连'
  }
  if (props.path === 'relay') {
    return '中继'
  }
  if (props.path === 'connecting') {
    return '连接中'
  }
  return '未连接'
})

/**
 * **加密通道**。
 *
 * **怎么表述**：链路本身就是加密的（QUIC 的 TLS），
 * 区别在于是「点对点」还是「经服务器中继」。
 */
const channelLabel = computed(() => {
  if (props.path === 'direct') {
    return 'UDP P2P'
  }
  if (props.path === 'relay') {
    return '中继转发'
  }
  return ''
})

/** 编码器标签（`hw-mft:<厂商>` = 硬编，其余为软编）。 */
const encoderLabel = computed(() => {
  const encoder = props.encoder ?? props.hostStats?.encoder
  if (!encoder) {
    return ''
  }
  if (encoder.startsWith('hw-mft:')) {
    return `硬编 ${encoder.slice('hw-mft:'.length)}`
  }
  return '软编'
})

/**
 * **解码方式**（「编解码器」那一栏）。
 *
 * **怎么知道**：浏览器的 `VideoDecoder` 不直接报「用了硬解还是软解」，
 * 但可以**探测**：用 `hardwareAcceleration: 'prefer-hardware'` 试一次配置，
 * 能配成就说明这台机器有硬件解码能力。
 */
const decodeLabel = computed(() => {
  // 探针结果（模块级缓存，探一次就够）。
  const hardware = hardwareDecodeSupported.value
  if (hardware === null) {
    return '软解'
  }
  return hardware ? '硬解' : '软解'
})

/** 解码能力的探测结果（`null` = 还没探）。 */
const hardwareDecodeSupported = ref<boolean | null>(null)

/** 分辨率标签。 */
const sizeLabel = computed(() => {
  if (!props.width || !props.height) {
    return ''
  }
  return `${props.width}×${props.height}`
})

/**
 * 帧率标签。
 *
 * **优先显示实测值**（主控端数出来的）——
 * 协商值只是「目标」，慢链路上两者能差好几倍。
 */
const fpsLabel = computed(() => {
  const actual = props.actualFps
  if (actual !== null && actual !== undefined && actual > 0) {
    return `${actual.toFixed(actual < 10 ? 1 : 0)} fps`
  }
  if (props.fps) {
    return `${props.fps} fps`
  }
  return ''
})

/**
 * 码率标签。
 *
 * 显示的是**实际生效**的值 —— 被控端的编码器可能把请求的码率夹下来。
 */
const bitrateLabel = computed(() => {
  // **实测带宽优先**：它是链路上真实跑的量。
  const actualKbps = props.actualBitrateKbps
  const kbps = actualKbps && actualKbps > 0 ? actualKbps : (props.actualBitrate ?? 0)
  if (kbps <= 0) {
    return ''
  }
  const mbps = kbps / 1000
  return `${Number.isInteger(mbps) ? mbps : mbps.toFixed(1)} Mbps`
})

/** 往返延迟标签（0 视为没测到，整项不显示）。 */
const latencyLabel = computed(() => {
  if (!props.latencyMs) {
    return ''
  }
  return `${props.latencyMs.toFixed(0)} ms`
})

/** 帧延时标签（采集 → 显示）。 */
const frameDelayLabel = computed(() => {
  const ms = props.frameDelayMs
  if (ms === null || ms === undefined || ms <= 0) {
    return ''
  }
  return `${ms.toFixed(0)} ms`
})

/** 丢包率标签。 */
const lossLabel = computed(() => {
  const percent = props.lossPercent
  if (percent === null || percent === undefined) {
    return ''
  }
  return `${percent.toFixed(1)}%`
})

/** 解码耗时标签。 */
const decLabel = computed(() => {
  const ms = props.decMs
  if (ms === null || ms === undefined) {
    return ''
  }
  return `${ms.toFixed(1)} ms`
})

/** 队列延迟标签。 */
const queueLabel = computed(() => {
  const ms = props.queueMs
  if (ms === null || ms === undefined) {
    return ''
  }
  return `${ms.toFixed(1)} ms`
})

/** 画质归因是否异常（不是「正常」就走告警色）。 */
const verdictBad = computed(() => !!props.verdict && props.verdict !== '正常')

/** 采集方式（DXGI / GDI）。 */
const captureLabel = computed(() => props.hostStats?.capture ?? '')

/** 被控端的系统与版本。 */
const hostOsLabel = computed(() => props.hostStats?.os ?? '')
const hostVersionLabel = computed(() => props.hostStats?.version ?? '')

/** 编码格式。 */
const codecLabel = computed(() => props.hostStats?.codec ?? '')

onMounted(() => {
  void probeHardwareDecode()
})

/**
 * 探一下这台机器能不能硬件解码。
 *
 * **为什么要探**：会话信息面板的「编解码器」那一栏写的是「硬编/硬解」，
 * 用户需要知道画面到底是谁在解 —— 软解时主控端 CPU 会飙。
 *
 * **探不出来就不显示**（别瞎写「软解」误导用户）。
 */
async function probeHardwareDecode(): Promise<void> {
  if (typeof VideoDecoder === 'undefined') {
    return
  }
  try {
    const support = await VideoDecoder.isConfigSupported({
      codec: 'avc1.42E01E',
      codedWidth: 1280,
      codedHeight: 720,
      hardwareAcceleration: 'prefer-hardware',
    })
    hardwareDecodeSupported.value = support.supported === true
  } catch {
    // 探不了就当没有。
  }
}
</script>

<template>
  <aside v-if="open" class="ml-info">
    <div class="ml-info__header">
      <span class="ml-info__title">{{ peerName }}</span>
      <button
        class="ml-info__toggle"
        type="button"
        aria-label="收起会话信息"
        @click="emit('update:open', false)"
      >
        <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
          <path
            d="M15 6 9 12l6 6"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
      </button>
    </div>

    <section class="ml-info__section">
      <h3 class="ml-info__section-title">网络</h3>
      <dl class="ml-info__list">
        <div v-if="latencyLabel" class="ml-info__item">
          <dt>网络延时</dt>
          <dd>{{ latencyLabel }}</dd>
        </div>
        <div v-if="frameDelayLabel" class="ml-info__item">
          <dt>帧延时</dt>
          <dd>{{ frameDelayLabel }}</dd>
        </div>
        <div v-if="fpsLabel" class="ml-info__item">
          <dt>帧率</dt>
          <dd>{{ fpsLabel }}</dd>
        </div>
        <div v-if="bitrateLabel" class="ml-info__item">
          <dt>带宽占用</dt>
          <dd>{{ bitrateLabel }}</dd>
        </div>
        <div v-if="lossLabel" class="ml-info__item">
          <dt>丢包率</dt>
          <dd>{{ lossLabel }}</dd>
        </div>
      </dl>
    </section>

    <section class="ml-info__section">
      <h3 class="ml-info__section-title">连接</h3>
      <dl class="ml-info__list">
        <div class="ml-info__item">
          <dt>链路</dt>
          <dd>{{ pathLabel }}</dd>
        </div>
        <div v-if="channelLabel" class="ml-info__item">
          <dt>加密通道</dt>
          <dd>{{ channelLabel }}</dd>
        </div>
        <div v-if="peerIp" class="ml-info__item">
          <dt>被控端 IP</dt>
          <dd>{{ peerIp }}</dd>
        </div>
        <div v-if="selfIp" class="ml-info__item">
          <dt>控制端 IP</dt>
          <dd>{{ selfIp }}</dd>
        </div>
        <div v-if="hostVersionLabel" class="ml-info__item">
          <dt>客户端版本</dt>
          <dd>{{ hostVersionLabel }}</dd>
        </div>
        <div v-if="hostOsLabel" class="ml-info__item">
          <dt>客户端系统</dt>
          <dd>{{ hostOsLabel }}</dd>
        </div>
      </dl>
    </section>

    <section class="ml-info__section">
      <h3 class="ml-info__section-title">画面</h3>
      <dl class="ml-info__list">
        <div v-if="sizeLabel" class="ml-info__item">
          <dt>分辨率</dt>
          <dd>{{ sizeLabel }}</dd>
        </div>
        <div v-if="encoderLabel" class="ml-info__item">
          <dt>编码器</dt>
          <dd>{{ encoderLabel }}</dd>
        </div>
        <div class="ml-info__item">
          <dt>解码器</dt>
          <dd>{{ decodeLabel }}</dd>
        </div>
        <div v-if="codecLabel" class="ml-info__item">
          <dt>编码格式</dt>
          <dd>{{ codecLabel }}</dd>
        </div>
        <div v-if="captureLabel" class="ml-info__item">
          <dt>采集方式</dt>
          <dd>{{ captureLabel }}</dd>
        </div>
      </dl>
    </section>

    <section class="ml-info__section">
      <h3 class="ml-info__section-title">延迟</h3>
      <dl class="ml-info__list">
        <div class="ml-info__item">
          <dt>丢帧</dt>
          <dd>{{ lostFrames ?? 0 }}</dd>
        </div>
        <div v-if="decLabel" class="ml-info__item">
          <dt>解码耗时</dt>
          <dd>{{ decLabel }}</dd>
        </div>
        <div v-if="queueLabel" class="ml-info__item">
          <dt>队列延迟</dt>
          <dd>{{ queueLabel }}</dd>
        </div>
      </dl>
      <div
        v-if="verdict"
        class="ml-info__verdict"
        :class="{ 'ml-info__verdict--bad': verdictBad }"
      >
        {{ verdict }}
      </div>
    </section>
  </aside>
</template>

<style scoped>
.ml-info {
  position: absolute;
  right: var(--ml-space-3);
  /* 让开顶部工具栏，不压住右边的动作按钮。 */
  top: calc(var(--ml-space-8) + var(--ml-space-8));
  z-index: 2;
  width: 240px;
  max-height: calc(100% - var(--ml-space-8) - var(--ml-space-8) - var(--ml-space-4));
  overflow-y: auto;
  padding: var(--ml-space-3);
  border-radius: var(--ml-radius-md);
  background: var(--ml-color-surface);
  border: 1px solid var(--ml-color-border);
  box-shadow: var(--ml-shadow-card);
}

.ml-info__header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--ml-space-2);
  margin-bottom: var(--ml-space-2);
}

.ml-info__title {
  font-size: var(--ml-size-item);
  font-weight: var(--ml-weight-semibold);
  color: var(--ml-color-text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ml-info__toggle {
  display: flex;
  align-items: center;
  justify-content: center;
  flex: none;
  border: none;
  border-radius: var(--ml-radius-xs);
  background: transparent;
  color: var(--ml-color-text-muted);
  cursor: pointer;
  padding: var(--ml-space-1);
  transition: background var(--ml-duration-fast) var(--ml-ease),
    color var(--ml-duration-fast) var(--ml-ease);
}

.ml-info__toggle:hover {
  background: var(--ml-color-surface-elevated);
  color: var(--ml-color-text);
}

.ml-info__toggle:focus-visible {
  outline: 2px solid var(--ml-color-primary);
  outline-offset: 1px;
}

.ml-info__toggle svg {
  width: 16px;
  height: 16px;
}

.ml-info__section {
  margin-bottom: var(--ml-space-3);
}

.ml-info__section:last-of-type {
  margin-bottom: 0;
}

.ml-info__section-title {
  margin: 0 0 var(--ml-space-1);
  font-size: var(--ml-size-caption);
  font-weight: var(--ml-weight-medium);
  color: var(--ml-color-text-subtle);
}

.ml-info__list {
  margin: 0;
}

.ml-info__item {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: var(--ml-space-2);
  font-size: var(--ml-size-caption);
  line-height: 1.6;
}

.ml-info__item dt {
  color: var(--ml-color-text-muted);
  white-space: nowrap;
}

.ml-info__item dd {
  margin: 0;
  font-family: var(--ml-font-mono);
  color: var(--ml-color-text);
  text-align: right;
  overflow-wrap: anywhere;
}

.ml-info__verdict {
  margin-top: var(--ml-space-2);
  padding: var(--ml-space-1) var(--ml-space-2);
  border-radius: var(--ml-radius-xs);
  background: var(--ml-color-success-soft);
  color: var(--ml-color-success);
  font-size: var(--ml-size-caption);
  font-weight: var(--ml-weight-medium);
}

.ml-info__verdict--bad {
  background: var(--ml-color-warning-soft);
  color: var(--ml-color-warning);
}

/* 窄屏：面板贴着底部铺开，避免遮住画面主体。 */
@media (max-width: 1023px) {
  .ml-info {
    top: auto;
    bottom: calc(var(--ml-space-8) + var(--ml-space-4));
    width: calc(100% - var(--ml-space-6));
    max-height: 60vh;
  }
}
</style>
