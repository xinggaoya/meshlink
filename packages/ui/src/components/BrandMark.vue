<script setup lang="ts">
/**
 * 品牌标识。
 *
 * 图形是「中心枢纽」：一个中心节点连着三台设备 —— meshlink 的核心用法。
 * 16px 下也认得出来（这是选它的唯一理由）。
 *
 * 两种形态：
 * - `glyph`：跟随文字颜色（标题栏、导航里的单色小图）；
 * - `tile` ：蓝底白字的方形磁贴（应用图标、登录页的标记）。
 *
 * **几何来自 `packages/ui/src/brand.ts`**（唯一来源）——
 * 界面里的标识与应用图标文件（`assets/brand/*.svg`）永远是同一套几何。
 */
import { computed, useId } from 'vue'
import {
  BRAND_CONCEPT,
  BRAND_CONCEPTS,
  BRAND_MARK_GRADIENT,
  BRAND_TILE_GRADIENT,
  BRAND_TILE_SCALE,
  splitShapes,
  type BrandShape,
} from '../brand'

const props = withDefaults(
  defineProps<{
    /** 边长（像素）。 */
    size?: number
    /** 形态：跟随文字颜色，还是蓝底白字磁贴。 */
    variant?: 'glyph' | 'tile'
  }>(),
  { size: 24, variant: 'glyph' },
)

/** 每个实例一个渐变 id（同一页上可能有好几个）。 */
const uid = useId()

/** 当前概念的几何。 */
const concept = computed(() => BRAND_CONCEPTS[BRAND_CONCEPT])

/** 连线（先画）与节点（后画，压在上面）。 */
const parts = computed(() => splitShapes(concept.value.shapes))

/**
 * 前景（图形本身）的渐变 id。
 *
 * **必须带上形态**：同一页上可能同时有一个磁贴和一个单色标识，
 * 共用 id 的话浏览器会拿**第一个**定义，后面的就串色了。
 */
const fgId = computed(() => `${uid}-${props.variant}-fg`)
/** 磁贴背景的渐变 id。 */
const bgId = computed(() => `${uid}-${props.variant}-bg`)

/** 一个零件的 SVG 属性。 */
function shapeAttrs(shape: BrandShape): Record<string, string> {
  switch (shape.kind) {
    case 'circle':
      return { cx: String(shape.cx), cy: String(shape.cy), r: String(shape.r), fill: 'inherit' }
    case 'line':
      return {
        d: `M${shape.x1} ${shape.y1} L${shape.x2} ${shape.y2}`,
        stroke: 'inherit',
        fill: 'none',
      }
    case 'rect':
      return {
        x: String(shape.x),
        y: String(shape.y),
        width: String(shape.w),
        height: String(shape.h),
        rx: String(shape.rx),
        stroke: 'inherit',
        fill: 'none',
      }
  }
}
</script>

<template>
  <svg
    class="ml-brand"
    :width="size"
    :height="size"
    viewBox="0 0 512 512"
    fill="none"
    aria-hidden="true"
    focusable="false"
  >
    <defs>
      <linearGradient v-if="variant === 'tile'" :id="bgId" x1="0" y1="0" x2="1" y2="1">
        <stop offset="0" :stop-color="BRAND_TILE_GRADIENT[0]" />
        <stop offset="1" :stop-color="BRAND_TILE_GRADIENT[1]" />
      </linearGradient>

      <linearGradient :id="fgId" x1="0" y1="0" x2="1" y2="1">
        <template v-if="variant === 'tile'">
          <stop offset="0" :stop-color="BRAND_MARK_GRADIENT[0]" />
          <stop offset="1" :stop-color="BRAND_MARK_GRADIENT[1]" />
        </template>
        <template v-else>
          <!-- 跟随文字颜色：同一个颜色，用透明度做出层次。 -->
          <stop offset="0" stop-color="currentColor" stop-opacity="1" />
          <stop offset="1" stop-color="currentColor" stop-opacity="0.7" />
        </template>
      </linearGradient>
    </defs>

    <rect
      v-if="variant === 'tile'"
      width="512"
      height="512"
      rx="112"
      :fill="`url(#${bgId})`"
    />

    <g
      :transform="variant === 'tile' ? `translate(256 256) scale(${BRAND_TILE_SCALE}) translate(-256 -256)` : undefined"
      :stroke-width="concept.stroke"
      stroke-linecap="round"
    >
      <g :fill="`url(#${fgId})`" :stroke="`url(#${fgId})`">
        <path
          v-for="(shape, index) in parts.lines"
          :key="`l${index}`"
          v-bind="shapeAttrs(shape)"
        />
        <circle
          v-for="(shape, index) in parts.nodes"
          :key="`n${index}`"
          v-bind="shapeAttrs(shape)"
        />
      </g>
    </g>
  </svg>
</template>

<style scoped>
.ml-brand {
  display: block;
  flex: 0 0 auto;
}
</style>
