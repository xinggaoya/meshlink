/**
 * 品牌信息与标识几何（唯一来源）。
 *
 * 界面里出现的产品名、说明文案都从这里取 —— 别的地方不要再抄一份，
 * 不然改名字要改好几处。
 *
 * **标识的几何也在这里**：`BrandMark.vue` 读它渲染界面里的标识，
 * `assets/brand/generate.mjs` 读它生成各平台的应用图标。
 * 换标识 = 改 {@link BRAND_CONCEPT} 一处，然后跑生成脚本。
 */

/** 产品名（界面里显示的）。 */
export const BRAND_NAME = 'MeshLink'

/** 一句话说明（登录页、标题栏副标题用）。 */
export const BRAND_TAGLINE = '把设备连成一个网络'

/* ------------------------------------------------------------------ */
/* 标识几何                                                            */
/* ------------------------------------------------------------------ */

/** 标识画布的边长（所有坐标都按这个 512 的画布算）。 */
export const BRAND_CANVAS = 512

/** 图形的一个零件。 */
export type BrandShape =
  /** 实心圆（节点）。 */
  | { kind: 'circle'; cx: number; cy: number; r: number }
  /** 一条连线。 */
  | { kind: 'line'; x1: number; y1: number; x2: number; y2: number }
  /** 圆角矩形（只有描边）。 */
  | { kind: 'rect'; x: number; y: number; w: number; h: number; rx: number }

/** 一个概念的标识。 */
export interface BrandConcept {
  /** 概念的中文名。 */
  label: string
  /** 一句话说明。 */
  note: string
  /** 描边宽度。 */
  stroke: number
  /** 零件（先画线，再画节点）。 */
  shapes: BrandShape[]
}

/**
 * 四个候选概念。
 *
 * 选它的唯一理由：**16px 下还认得出来**。
 * 对照表在 `assets/brand/preview.html`（浏览器打开）。
 */
export const BRAND_CONCEPTS: Record<'hub' | 'ring' | 'tri' | 'lattice', BrandConcept> = {
  hub: {
    label: '中心枢纽',
    note: '一个中心节点连着三台设备',
    stroke: 24,
    shapes: [
      { kind: 'line', x1: 256, y1: 256, x2: 256, y2: 138 },
      { kind: 'line', x1: 256, y1: 256, x2: 148, y2: 332 },
      { kind: 'line', x1: 256, y1: 256, x2: 364, y2: 332 },
      { kind: 'circle', cx: 256, cy: 256, r: 50 },
      { kind: 'circle', cx: 256, cy: 138, r: 36 },
      { kind: 'circle', cx: 148, cy: 332, r: 36 },
      { kind: 'circle', cx: 364, cy: 332, r: 36 },
    ],
  },
  ring: {
    label: '双环互联',
    note: '两个链环扣在一起（link 的字面义）',
    stroke: 34,
    shapes: [
      { kind: 'rect', x: 96, y: 176, w: 220, h: 160, rx: 80 },
      { kind: 'rect', x: 196, y: 176, w: 220, h: 160, rx: 80 },
    ],
  },
  tri: {
    label: '三角网',
    note: '三台设备两两直连（真·mesh）',
    stroke: 24,
    shapes: [
      { kind: 'line', x1: 256, y1: 152, x2: 166, y2: 326 },
      { kind: 'line', x1: 256, y1: 152, x2: 346, y2: 326 },
      { kind: 'line', x1: 166, y1: 326, x2: 346, y2: 326 },
      { kind: 'circle', cx: 256, cy: 152, r: 44 },
      { kind: 'circle', cx: 166, cy: 326, r: 38 },
      { kind: 'circle', cx: 346, cy: 326, r: 38 },
    ],
  },
  lattice: {
    label: '节点阵',
    note: '四个节点全互联（网状）',
    stroke: 22,
    shapes: [
      { kind: 'line', x1: 256, y1: 140, x2: 372, y2: 256 },
      { kind: 'line', x1: 372, y1: 256, x2: 256, y2: 372 },
      { kind: 'line', x1: 256, y1: 372, x2: 140, y2: 256 },
      { kind: 'line', x1: 140, y1: 256, x2: 256, y2: 140 },
      { kind: 'line', x1: 256, y1: 140, x2: 256, y2: 372 },
      { kind: 'line', x1: 140, y1: 256, x2: 372, y2: 256 },
      { kind: 'circle', cx: 256, cy: 140, r: 32 },
      { kind: 'circle', cx: 372, cy: 256, r: 32 },
      { kind: 'circle', cx: 256, cy: 372, r: 32 },
      { kind: 'circle', cx: 140, cy: 256, r: 32 },
    ],
  },
}

/** 概念的名字（`BRAND_CONCEPTS` 的键）。 */
export type BrandConceptName = keyof typeof BRAND_CONCEPTS

/**
 * **当前在用的概念。**
 *
 * 换标识就改这一行，然后跑：
 * ```bash
 * node assets/brand/generate.mjs
 * ```
 * 界面里的标识（`BrandMark.vue`）跟着它走，不用另外改。
 */
export const BRAND_CONCEPT: BrandConceptName = 'hub'

/** 标识在方形磁贴里的缩放（512 画布 → 磁贴中央 66%）。 */
export const BRAND_TILE_SCALE = 0.66

/* ------------------------------------------------------------------ */
/* 配色                                                                */
/* ------------------------------------------------------------------ */

/** 磁贴底色渐变（起 → 止）。 */
export const BRAND_TILE_GRADIENT = ['#3b7bff', '#1b47c4'] as const

/** 磁贴上的图形（起 → 止）。 */
export const BRAND_MARK_GRADIENT = ['#ffffff', '#dbe7ff'] as const

/** 安卓自适应图标的背景色（纯色那一层）。 */
export const BRAND_ANDROID_BACKGROUND = '#1b47c4'

/** 把一个概念拆成「连线」与「节点」两部分（连线要先画，节点压在上面）。 */
export function splitShapes(shapes: BrandShape[]): {
  lines: BrandShape[]
  nodes: BrandShape[]
} {
  return {
    lines: shapes.filter((shape) => shape.kind === 'line' || shape.kind === 'rect'),
    nodes: shapes.filter((shape) => shape.kind === 'circle'),
  }
}
