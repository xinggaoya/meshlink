#!/usr/bin/env node
/**
 * 收集打包产物：把 Tauri 打出来的安装包收进一个目录，并说明每个文件是哪个平台的。
 *
 * 用法：
 *   node scripts/ci/collect-artifacts.mjs <平台键> <搜索根目录> <输出目录> [版本号]
 *
 * 例：
 *   node scripts/ci/collect-artifacts.mjs windows-x86_64 apps/desktop/src-tauri/target out 0.2.0
 *
 * ## 为什么要有这个脚本
 *
 * Tauri 打出来的东西**名字不统一**（`MeshLink_0.1.0_x64-setup.exe`、
 * `meshlink_0.1.0_amd64.deb`……），而版本清单里要按「平台键」索引它们。
 * 这个脚本做两件事：
 *
 * 1. 把找到的文件**改成统一的名字**（`meshlink_<版本>_<后缀>.<扩展名>`）；
 * 2. 写一份 `index.json`，说明每个文件对应哪个平台键。
 *
 * 发布 job 读各平台的 `index.json` 就能拼出版本清单 —— **不用猜文件名**。
 */
import { createHash } from 'node:crypto'
import { cp, mkdir, readdir, readFile, writeFile } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import path from 'node:path'

/** 平台键 → 该平台要收的扩展名（第一个是「主」安装包，其余是补充）。 */
const PLATFORM_FILES = {
  'windows-x86_64': ['.exe'],
  'macos-aarch64': ['.dmg'],
  'linux-x86_64': ['.deb', '.AppImage'],
  'android-universal': ['.apk'],
}

/**
 * 平台键 → 产物是不是在 Tauri 的 `bundle` 目录里。
 *
 * 桌面端的产物在 `target/<triple>/release/bundle/**` 里，而 `target/` 下面还有
 * 一堆中间产物（可执行文件、增量编译缓存……）—— 只认 `bundle` 里的。
 * 安卓的 APK 不走 Tauri 的 bundle（在 gradle 的 outputs/apk 下），全认。
 */
const PLATFORM_IN_BUNDLE = {
  'windows-x86_64': true,
  'macos-aarch64': true,
  'linux-x86_64': true,
  'android-universal': false,
}

/** 平台键 → 文件名后缀。 */
const PLATFORM_SUFFIX = {
  'windows-x86_64': 'x64-setup',
  'macos-aarch64': 'aarch64',
  'linux-x86_64': 'amd64',
  'android-universal': 'android',
}

const args = process.argv.slice(2)
const [platform, searchRoot, outDir, version] = args

if (!platform || !searchRoot || !outDir) {
  console.error(
    '用法：node scripts/ci/collect-artifacts.mjs <平台键> <搜索根目录> <输出目录> [版本号]',
  )
  process.exit(2)
}

if (!PLATFORM_FILES[platform]) {
  console.error(`不认识的平台键：${platform}`)
  console.error(`认识的是：${Object.keys(PLATFORM_FILES).join('、')}`)
  process.exit(2)
}

/** 递归列出目录下的文件。 */
async function walk(dir) {
  const out = []
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) {
      out.push(...(await walk(full)))
    } else if (entry.isFile()) {
      out.push(full)
    }
  }
  return out
}

/**
 * 找这个平台要的文件（按扩展名，一个扩展名一个）。
 *
 * **release 优先**：gradle 的 outputs/apk 下同时有 debug 与 release 的包，
 * 要的是 release 那个（debug 的几百 MB，而且不是发出去的东西）。
 */
function pick(files, platform) {
  const wanted = PLATFORM_FILES[platform]
  // release 的排前面；其余按原序（readdir 的顺序稳定）。
  const sorted = [
    ...files.filter((file) => file.split(path.sep).includes('release')),
    ...files.filter((file) => !file.split(path.sep).includes('release')),
  ]
  const picked = []
  for (const ext of wanted) {
    // 扩展名比对要忽略大小写（`.AppImage` 与 `.appimage`）。
    const hit = sorted.find((file) => path.extname(file).toLowerCase() === ext.toLowerCase())
    if (hit) {
      picked.push(hit)
    }
  }
  return picked
}

if (!existsSync(searchRoot)) {
  console.error(`找不到搜索根目录：${searchRoot}`)
  process.exit(1)
}

const all = await walk(searchRoot)
// 桌面端只要 bundle 目录里的东西（target 下面还有一堆中间产物）；
// 安卓的 APK 不在 bundle 下，全认。
const candidates = PLATFORM_IN_BUNDLE[platform]
  ? all.filter((file) => file.split(path.sep).includes('bundle'))
  : all
const picked = pick(candidates, platform)

if (picked.length === 0) {
  console.error(`在 ${searchRoot} 下没找到 ${platform} 的安装包。`)
  console.error(
    `看到的候选文件：\n${candidates.map((f) => `  ${f}`).join('\n') || '  （没有）'}`,
  )
  process.exit(1)
}

await mkdir(outDir, { recursive: true })

const index = []
for (const file of picked) {
  const ext = path.extname(file)
  const suffix = PLATFORM_SUFFIX[platform]
  // AppImage 的大写扩展名要保住（`.AppImage` 不是 `.appimage`）。
  const extOut = ext === '.AppImage' ? '.AppImage' : ext.toLowerCase()
  const name = version
    ? `meshlink_${version}_${suffix}${extOut}`
    : `${suffix}${extOut}`
  const dest = path.join(outDir, name)
  await cp(file, dest)

  const bytes = await readFile(dest)
  index.push({
    key: platform,
    file: name,
    sha256: createHash('sha256').update(bytes).digest('hex'),
    size: bytes.length,
  })
  console.log(`==> ${platform}: ${path.basename(file)} → ${name}`)
}

// **文件名带平台键**（`index-<平台键>.json`）——
// 发布 job 把各平台的产物合到**同一个目录**，都叫 `index.json` 的话
// 后一个会把前一个盖掉，manifest 里就只剩一个平台的资产。
const indexName = `index-${platform}.json`
await writeFile(
  path.join(outDir, indexName),
  `${JSON.stringify(index, null, 2)}\n`,
  'utf8',
)
console.log(`==> 写了 ${path.join(outDir, indexName)}`)
