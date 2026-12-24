#!/usr/bin/env node
/**
 * 生成版本清单（`manifest.json`）：客户端的自动更新读它。
 *
 * 用法：
 *   node scripts/ci/make-manifest.mjs --version 0.2.0 --repo xinggaoya/meshlink-build \
 *     --tag v0.2.0 --assets .artifacts/assets --out .artifacts/manifest.json \
 *     [--notes-file notes.md]
 *
 * ## 清单长什么样
 *
 * ```json
 * {
 *   "version": "0.2.0",
 *   "notes": "……",
 *   "published_at": "2026-11-29T12:00:00Z",
 *   "assets": {
 *     "windows-x86_64": { "file": "…", "url": "…", "sha256": "…", "size": 123 },
 *     "linux-x86_64":  { "file": "…", "url": "…", "sha256": "…", "size": 123 }
 *   }
 * }
 * ```
 *
 * 客户端只读**一个固定地址**：
 * `https://github.com/<repo>/releases/latest/download/manifest.json`
 * —— 不用 GitHub API（有限流），不用鉴权（公开仓库的 Release 资产匿名可下）。
 *
 * ## 平台键
 *
 * 键是「平台-架构」，跟客户端的 `updater::asset_key_for` 一一对应：
 * `windows-x86_64` / `macos-aarch64` / `linux-x86_64` / `android-universal`。
 * 一个键一个安装包；Linux 的 `.AppImage` 用另一个键（`linux-x86_64-appimage`），
 * 因为一个键只能指向一个文件。
 */
import { createHash } from 'node:crypto'
import { mkdir, readdir, readFile, writeFile } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import path from 'node:path'

function parseArgs(argv) {
  const out = {}
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    if (!arg.startsWith('--')) {
      continue
    }
    const key = arg.slice(2)
    const next = argv[i + 1]
    if (next && !next.startsWith('--')) {
      out[key] = next
      i += 1
    } else {
      out[key] = true
    }
  }
  return out
}

const args = parseArgs(process.argv.slice(2))

const version = args.version
const repo = args.repo
const tag = args.tag
const assetsDir = args.assets
const outFile = args.out

if (!version || !repo || !tag || !assetsDir || !outFile) {
  console.error(
    '用法：node scripts/ci/make-manifest.mjs --version <v> --repo <owner/name> --tag <tag> ' +
      '--assets <目录> --out <文件> [--notes-file <文件>]',
  )
  process.exit(2)
}

if (!existsSync(assetsDir)) {
  console.error(`找不到产物目录：${assetsDir}`)
  process.exit(1)
}

/** 各平台的 `index-<平台键>.json`（由 collect-artifacts.mjs 写）。 */
const indexFiles = (await readdir(assetsDir)).filter((name) =>
  name.startsWith('index-') && name.endsWith('.json'),
)
if (indexFiles.length === 0) {
  console.error(`${assetsDir} 下没有 index.json —— 产物没收集好。`)
  process.exit(1)
}

const assets = {}
for (const name of indexFiles) {
  const entries = JSON.parse(await readFile(path.join(assetsDir, name), 'utf8'))
  for (const entry of entries) {
    const file = path.join(assetsDir, entry.file)
    const bytes = await readFile(file)
    const sha256 = createHash('sha256').update(bytes).digest('hex')
    const key = entry.key
    // 同一个键来两个文件（Linux 的 deb 与 AppImage）：第二个换键。
    const finalKey = assets[key] ? `${key}-${path.extname(entry.file).slice(1).toLowerCase()}` : key
    assets[finalKey] = {
      file: entry.file,
      url: `https://github.com/${repo}/releases/download/${tag}/${entry.file}`,
      sha256,
      size: bytes.length,
    }
    console.log(`==> ${finalKey}: ${entry.file}（${(bytes.length / 1024 / 1024).toFixed(1)} MB）`)
  }
}

const manifest = {
  version,
  notes: '',
  published_at: new Date().toISOString(),
  assets,
}

if (args['notes-file'] && existsSync(args['notes-file'])) {
  manifest.notes = (await readFile(args['notes-file'], 'utf8')).trim()
}

await mkdir(path.dirname(outFile), { recursive: true })
await writeFile(outFile, `${JSON.stringify(manifest, null, 2)}\n`, 'utf8')
console.log(`==> 写了 ${outFile}`)
