<script setup lang="ts">
/**
 * 远端光标的叠加层。
 *
 * **不参与解码** —— 只在画面上画一个光标。
 *
 * ## 位置：本地预测 + 远端校正
 *
 * 本地鼠标位置不等网络就画（体感延迟 0），远端状态只做**微调**：
 * 偏差小就地校正，偏差大保持本地预测（硬跳会让光标抽搐）。
 */
import { computed } from 'vue'

import { reconcileCursor, shapeDataUrl } from '../api/cursor'
import type { RemoteCursorShape, RemoteCursorState } from '../api/types'

const props = defineProps<{
  /** 远端光标状态（`null` = 对端用的是「光标烤进画面」，不画叠加层）。 */
  state: RemoteCursorState | null
  /** 本地预测位置（画面像素）。 */
  local: { x: number; y: number } | null
  /** 远端光标形状（还没收到就不画图案）。 */
  shape: RemoteCursorShape | null
  /** 画面宽（像素）。 */
  videoWidth: number
  /** 画面高（像素）。 */
  videoHeight: number
  /** 被控端屏幕宽（像素；用来把远端坐标换算成画面内的位置）。 */
  hostWidth: number
  /** 被控端屏幕高（像素）。 */
  hostHeight: number
}>()

/** 校正时允许的最大偏差（画面像素）。 */
const MAX_DRIFT = 8

/** 远端坐标（被控端屏幕像素）→ 画面像素。 */
const remoteInVideo = computed(() => {
  const state = props.state
  if (!state) {
    return null
  }
  const hostWidth = props.hostWidth
  const hostHeight = props.hostHeight
  if (hostWidth <= 0 || hostHeight <= 0 || props.videoWidth <= 0 || props.videoHeight <= 0) {
    return { x: state.x, y: state.y }
  }
  return {
    x: (state.x * props.videoWidth) / hostWidth,
    y: (state.y * props.videoHeight) / hostHeight,
  }
})

/** 画在哪（画面内的百分比）。 */
const position = computed(() => {
  const remote = remoteInVideo.value
  if (!remote || props.videoWidth <= 0 || props.videoHeight <= 0) {
    return null
  }
  const source = props.local
    ? reconcileCursor(props.local, remote, MAX_DRIFT)
    : { x: remote.x, y: remote.y }
  return {
    left: `${(source.x / props.videoWidth) * 100}%`,
    top: `${(source.y / props.videoHeight) * 100}%`,
  }
})

/** 图案的 data URL。 */
const shapeUrl = computed(() => (props.shape ? shapeDataUrl(props.shape) : ''))

/** 图案的显示尺寸与热点偏移（相对画面）。 */
const shapeStyle = computed(() => {
  const shape = props.shape
  if (!shape || shape.width <= 0 || shape.height <= 0) {
    return {}
  }
  const hostWidth = props.hostWidth > 0 ? props.hostWidth : props.videoWidth
  const hostHeight = props.hostHeight > 0 ? props.hostHeight : props.videoHeight
  return {
    width: `${(shape.width / hostWidth) * 100}%`,
    height: `${(shape.height / hostHeight) * 100}%`,
    // 热点要对准指针尖 —— 图案左上角要往热点方向挪回去。
    transform: `translate(${-((shape.hotX / shape.width) * 100).toFixed(4)}%, ${-((shape.hotY / shape.height) * 100).toFixed(4)}%)`,
  }
})
</script>

<template>
  <img
    v-if="position && shapeUrl"
    class="ml-cursor"
    :src="shapeUrl"
    :style="{ ...position, ...shapeStyle }"
    alt=""
    aria-hidden="true"
  />
</template>

<style scoped>
.ml-cursor {
  position: absolute;
  pointer-events: none;
  transform-origin: top left;
}
</style>
