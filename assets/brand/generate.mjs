/**
 * 从 `packages/ui/src/brand.ts` 生成各平台的应用图标源文件。
 *
 * **为什么要脚本**：标识的几何如果写死在好几处（界面里的内联 SVG、
 * 应用图标的 SVG、候选对照表），改一次就得改一遍 —— 漏一处就串色。
 * 这里让它们都从**同一个来源**长出来。
 *
 * ```bash
 * node assets/brand/generate.mjs
 * ```
 *
 * 生成完还要跑 `tauri icon`（见 docs/brand.md）。
 */
import { mkdir, writeFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import {
  BRAND_ANDROID_BACKGROUND,
  BRAND_CANVAS,
  BRAND_CONCEPT,
  BRAND_CONCEPTS,
  BRAND_MARK_GRADIENT,
  BRAND_TILE_GRADIENT,
  BRAND_TILE_SCALE,
  splitShapes,
} from '../../packages/ui/src/brand.ts'

const HERE = dirname(fileURLToPath(import.meta.url))

/** 把一个零件画成 SVG 片段。 */
function shapeSvg(shape) {
  switch (shape.kind) {
    case 'circle':
      return `    <circle cx="${shape.cx}" cy="${shape.cy}" r="${shape.r}" fill="url(#meshlink-fg)" />`
    case 'line':
      return `    <path d="M${shape.x1} ${shape.y1}L${shape.x2} ${shape.y2}" stroke="url(#meshlink-fg)" fill="none" />`
    case 'rect':
      return `    <rect x="${shape.x}" y="${shape.y}" width="${shape.w}" height="${shape.h}" rx="${shape.rx}" stroke="url(#meshlink-fg)" fill="none" />`
  }
}

/** 概念的几何（连线在前、节点在后）。 */
function conceptBody(concept, { fill = 'url(#meshlink-fg)', stroke = 'url(#meshlink-fg)' } = {}) {
  const { lines, nodes } = splitShapes(concept.shapes)
  const body = [...lines, ...nodes]
    .map((shape) => shapeSvg(shape).replaceAll('url(#meshlink-fg)', fill))
    .join('\n')
  const strokeWidth = concept.stroke
  return `  <g stroke="${stroke}" stroke-width="${strokeWidth}" stroke-linecap="round" fill="${fill}">
${body}
  </g>`
}

/** 方形磁贴（应用图标）。 */
function iconSvg(concept) {
  const scale = BRAND_TILE_SCALE * 2
  return `<?xml version="1.0" encoding="UTF-8"?>
<!--
  meshlink 应用图标（方形磁贴）。

  **这份文件是生成的** —— 改标识请改 packages/ui/src/brand.ts，
  然后跑 node assets/brand/generate.mjs。
  不要手改（下次生成会被覆盖）。
-->
<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <defs>
    <linearGradient id="meshlink-bg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0" stop-color="${BRAND_TILE_GRADIENT[0]}" />
      <stop offset="1" stop-color="${BRAND_TILE_GRADIENT[1]}" />
    </linearGradient>
    <linearGradient id="meshlink-fg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0" stop-color="${BRAND_MARK_GRADIENT[0]}" />
      <stop offset="1" stop-color="${BRAND_MARK_GRADIENT[1]}" />
    </linearGradient>
  </defs>

  <rect width="1024" height="1024" rx="224" fill="url(#meshlink-bg)" />

  <g transform="translate(512 512) scale(${scale}) translate(-256 -256)">
${conceptBody(concept)}
  </g>
</svg>
`
}

/** 单色前景（安卓自适应图标的前景层）。 */
function markSvg(concept, color) {
  return `<?xml version="1.0" encoding="UTF-8"?>
<!--
  meshlink 标识（单色，${color === '#ffffff' ? '白色' : '黑色'}）。

  **这份文件是生成的** —— 改标识请改 packages/ui/src/brand.ts，
  然后跑 node assets/brand/generate.mjs。
-->
<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512" viewBox="0 0 512 512">
${conceptBody(concept, { fill: color, stroke: color })}
</svg>
`
}

/** 候选对照表（浏览器打开）。 */
function previewHtml() {
  const kinds = Object.entries(BRAND_CONCEPTS)

  const mark = (concept, size, colors, gid) => `<svg width="${size}" height="${size}" viewBox="0 0 512 512" fill="none">
          <defs><linearGradient id="${gid}" x1="0" y1="0" x2="1" y2="1">
            <stop offset="0" stop-color="${colors[0]}"/><stop offset="1" stop-color="${colors[1]}"/>
          </linearGradient></defs>
          ${conceptBody(concept, { fill: `url(#${gid})`, stroke: `url(#${gid})` })}
        </svg>`

  const tile = (concept, size, gid) => `<svg width="${size}" height="${size}" viewBox="0 0 512 512" fill="none">
          <defs>
            <linearGradient id="${gid}" x1="0" y1="0" x2="1" y2="1">
              <stop offset="0" stop-color="${BRAND_TILE_GRADIENT[0]}"/><stop offset="1" stop-color="${BRAND_TILE_GRADIENT[1]}"/>
            </linearGradient>
            <linearGradient id="${gid}i" x1="0" y1="0" x2="1" y2="1">
              <stop offset="0" stop-color="${BRAND_MARK_GRADIENT[0]}"/><stop offset="1" stop-color="${BRAND_MARK_GRADIENT[1]}"/>
            </linearGradient>
          </defs>
          <rect width="512" height="512" rx="112" fill="url(#${gid})"/>
          <g transform="translate(256 256) scale(${BRAND_TILE_SCALE}) translate(-256 -256)">
            ${conceptBody(concept, { fill: `url(#${gid}i)`, stroke: `url(#${gid}i)` })}
          </g></svg>`

  const sections = kinds
    .map(([key, concept], index) => {
      const n = index + 1
      const markIds = `m${n}`
      const tileIds = `t${n}`
      const glyphs = [16, 24, 32, 48, 96]
        .map((s) => `<div class="cell">${mark(concept, s, ['#2f6fed', '#1d4ed8'], `${markIds}${s}`)}${s}px</div>`)
        .join('')
      const tiles = [32, 64, 128, 192]
        .map((s) => `<div class="cell">${tile(concept, s, `${tileIds}${s}`)}${s}px</div>`)
        .join('')
      const darks = [24, 32, 48]
        .map((s) => `<div class="cell">${mark(concept, s, ['#ffffff', '#dbe7ff'], `w${n}${s}`)}${s}px</div>`)
        .join('')
      const active = key === BRAND_CONCEPT ? ' <b class="tag">在用</b>' : ''
      return `<h2>${concept.label}${active} <span>${concept.note}</span></h2>
      <div class="card"><div class="row">
        <div class="group"><h3>标识（跟随文字颜色）</h3><div class="row">${glyphs}</div></div>
        <div class="group"><h3>应用图标（方形磁贴）</h3><div class="row">${tiles}</div></div>
        <div class="group dark"><h3 style="color:#98a2b3">深色底</h3><div class="row">${darks}</div></div>
      </div></div>`
    })
    .join('\n')

  return `<!doctype html>
<html lang="zh-CN">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>meshlink 品牌候选</title>
    <style>
      :root { --bg:#f4f6fa; --surface:#fff; --border:#e7eaf0; --text:#101828; --muted:#667085; --subtle:#98a2b3; --radius:14px; }
      * { box-sizing: border-box; }
      body { margin:0; padding:32px; background:var(--bg); color:var(--text);
        font-family:"Segoe UI","PingFang SC","Microsoft YaHei",system-ui,sans-serif; }
      h1 { font-size:24px; margin:0 0 4px; }
      .lead { color:var(--muted); font-size:14px; margin:0 0 28px; }
      h2 { font-size:15px; margin:32px 0 8px; display:flex; align-items:baseline; gap:10px; }
      h2 span { font-size:12px; font-weight:400; color:var(--muted); }
      h3 { font-size:13px; margin:0 0 8px; color:var(--muted); font-weight:600; }
      .tag { font-size:11px; color:#2f6fed; background:#e8f0fe; padding:2px 8px; border-radius:999px; }
      .card { background:var(--surface); border-radius:var(--radius); padding:18px;
        box-shadow:0 1px 2px rgba(16,24,40,.04),0 8px 24px rgba(16,24,40,.06); }
      .row { display:flex; align-items:flex-end; gap:18px; flex-wrap:wrap; }
      .cell { text-align:center; font-size:11px; color:var(--subtle); }
      .cell svg { display:block; margin:0 auto 5px; }
      .group { background:var(--surface); border-radius:12px; padding:14px; box-shadow:0 1px 2px rgba(16,24,40,.04); }
      .dark { background:#101828; }
    </style>
  </head>
  <body>
    <h1>meshlink 品牌候选</h1>
    <p class="lead">四个标识概念 · 每个都按实际用到的尺寸排过</p>
${sections}
  </body>
</html>
`
}

/** 写文件。 */
async function write(path, content) {
  const full = join(HERE, path)
  await mkdir(dirname(full), { recursive: true })
  await writeFile(full, content, 'utf8')
  console.log('生成', path)
}

const active = BRAND_CONCEPTS[BRAND_CONCEPT]

/** 浏览器标签页的图标（小尺寸，磁贴底 + 白字图形）。 */
function faviconSvg(concept) {
  const scale = BRAND_TILE_SCALE * 2
  return `<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 512 512">
  <defs>
    <linearGradient id="meshlink-bg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0" stop-color="${BRAND_TILE_GRADIENT[0]}" />
      <stop offset="1" stop-color="${BRAND_TILE_GRADIENT[1]}" />
    </linearGradient>
    <linearGradient id="meshlink-fg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0" stop-color="${BRAND_MARK_GRADIENT[0]}" />
      <stop offset="1" stop-color="${BRAND_MARK_GRADIENT[1]}" />
    </linearGradient>
  </defs>
  <rect width="512" height="512" rx="112" fill="url(#meshlink-bg)" />
  <g transform="translate(256 256) scale(${scale}) translate(-256 -256)">
${conceptBody(concept)}
  </g>
</svg>
`
}

await mkdir(join(HERE), { recursive: true })
await write('meshlink-icon.svg', iconSvg(active))
await write('meshlink-mark.svg', markSvg(active, '#ffffff'))
await write('meshlink-monochrome.svg', markSvg(active, '#000000'))
await write('preview.html', previewHtml())

// 桌面端的标签页图标（跟应用图标同源）。
await write(
  join('..', '..', 'apps', 'desktop', 'public', 'favicon.svg'),
  faviconSvg(active),
)

console.log(`\n在用的概念：${BRAND_CONCEPT}（${active.label}）`)
console.log('安卓自适应图标的背景色：', BRAND_ANDROID_BACKGROUND)
console.log('下一步：跑 tauri icon（见 docs/brand.md）')
