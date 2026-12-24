#!/usr/bin/env node
/**
 * 把**打包要用的二进制**准备好并复制到 `src-tauri/resources/`。
 *
 * 桌面端的安装包要带守护进程本体，Windows 还要带 TUN 网卡驱动：
 *
 * | 文件 | 来源 | 干什么 |
 * | --- | --- | --- |
 * | `meshlinkd.exe` / `meshlinkd` | **本脚本现编**（`cargo build --release -p meshlink-daemon`） | 守护进程本体（特权都在它身上） |
 * | `wintun.dll`  | 仓库根目录的 `target/release/` | **仅 Windows**：TUN 网卡驱动 |
 * | `wintun-LICENSE.txt` | 仓库根目录的 `target/release/` | **仅 Windows**：**官方许可**，分发 DLL 必须随附（缺了就违法） |
 *
 * `meshlinkd` 的二进制不进 git，打包前跑一次这个脚本就行。
 *
 * ## 守护进程由本脚本现编（2026-12-01 改）
 *
 * **以前**：这个脚本只负责**拷贝** `target/release/` 里已有的二进制。
 * 于是「忘了先 `cargo build --release`」就会打出一个**带着旧守护进程**的安装包 ——
 * 而它**不报错**：前端调的是新接口，旧守护进程回「不认识这个方法」，
 * 报错长得像「后端没实现」，极难往「打包时用了旧二进制」上想。
 * （真机踩过：串流会话报 `unknown variant `desktop_session_open``。）
 *
 * **现在**：脚本自己跑 `cargo build --release -p meshlink-daemon`，编完再拷。
 * 「打包时用了旧服务端」这件事从**可能发生**变成**不可能发生**。
 *
 * **增量**：cargo 自己知道什么变了，源码没动时这一步几乎不花时间
 * （CI 里也是这个顺序，见 `xinggaoya/meshlink-build` 的 ci.yml）。
 *
 * **按平台要不同的东西**：Windows 要三个文件；macOS / Linux 只要守护进程
 * （那边的虚拟网卡是系统自带的 utun / TUN，**不需要 WinTun**）。
 *
 * **缺文件 = 直接失败**（非零退出码）：安装包里少了守护进程的话，
 * 开机自启的服务照样能创建成功（`sc create` 不检查文件在不在），
 * 登录后服务启动失败 —— **开机自启静默失效**，用户看不到任何提示。
 * 所以宁可在这里停下来。
 *
 * **`wintun-LICENSE.txt` 也是硬要求**：WinTun 的预编译二进制是单独授权的，
 * 分发时**必须随附官方许可原文**。少了它，这个安装包就不能发出去。
 *
 * 用法：
 *
 * ```sh
 * # 守护进程本脚本会自己编，不用手动准备
 * pwsh scripts/fetch-wintun.ps1                # 仅 Windows：产出 wintun.dll
 *
 * # 复制到打包目录（pnpm build 会自动跑这一步）
 * node apps/desktop/scripts/prepare-resources.mjs
 * ```
 *
 * 环境变量：
 *
 * * `MESHLINK_TARGET_DIR` —— 覆盖二进制来源目录（默认 `<仓库根>/target/release`）。
 *   **设了它就跳过自动构建**（调用方自己准备好了二进制时用），
 *   但**仍然校验新鲜度** —— 外部的二进制也不许比源码旧。
 * * `MESHLINK_TARGET_TRIPLE` —— 覆盖目标平台（默认按当前操作系统判断）。
 * * `MESHLINK_SKIP_DAEMON_BUILD=1` —— **完全放行**：不构建、不校验，只拷贝。
 *   「我自己的二进制我负责」时才用。
 *
 * 退出码非 0 表示**没准备好**：这时 `pnpm build`（以及 `pnpm tauri build`）会失败。
 */

import { spawnSync } from 'node:child_process'
import { copyFile, mkdir, stat } from 'node:fs/promises'
import { existsSync, readdirSync, statSync } from 'node:fs'
import { dirname, join, relative, resolve, sep } from 'node:path'
import { fileURLToPath } from 'node:url'

/** 这个脚本所在目录：`apps/desktop/scripts`。 */
const here = dirname(fileURLToPath(import.meta.url))
/** 仓库根目录。 */
const repoRoot = resolve(here, '..', '..', '..')
/** 二进制的来源目录。 */
const srcDir = process.env.MESHLINK_TARGET_DIR
  ? resolve(process.env.MESHLINK_TARGET_DIR)
  : join(repoRoot, 'target', 'release')
/** 打包资源目录：`apps/desktop/src-tauri/resources`。 */
const destDir = join(repoRoot, 'apps', 'desktop', 'src-tauri', 'resources')

/**
 * 目标平台（`win32` / `darwin` / `linux`）。
 *
 * 默认按**当前操作系统**判断 —— CI 里每个 matrix 项都在自己的机器上构建，
 * 所以这样就对。`MESHLINK_TARGET_TRIPLE` 只是给「交叉打包」用的后门。
 */
const targetTriple = process.env.MESHLINK_TARGET_TRIPLE ?? ''
const platform = targetTriple.includes('windows')
  ? 'win32'
  : targetTriple.includes('darwin')
    ? 'darwin'
    : targetTriple.includes('linux')
      ? 'linux'
      : process.platform

/**
 * 要复制的文件（按平台）。
 *
 * Windows 还要 WinTun 驱动与它的官方许可；macOS / Linux 用系统自带的
 * 虚拟网卡，只要守护进程本体。
 */
const FILES =
  platform === 'win32'
    ? ['meshlinkd.exe', 'wintun.dll', 'wintun-LICENSE.txt']
    : ['meshlinkd']

/** 报一行进度。 */
function say(message) {
  process.stdout.write(`[prepare-resources] ${message}\n`)
}

/** 报一行错误。 */
function complain(message) {
  process.stderr.write(`[prepare-resources] ${message}\n`)
}

/** 文件在不在。 */
async function exists(path) {
  try {
    await stat(path)
    return true
  } catch {
    return false
  }
}

/** 缺文件时怎么补救（错误提示里要写清楚）。 */
function howToFix(missing) {
  const steps = []
  if (missing.includes('meshlinkd.exe') || missing.includes('meshlinkd')) {
    steps.push('cargo build --release -p meshlink-daemon   # 产出 target/release/meshlinkd(.exe)')
    steps.push('（若设了 CARGO_TARGET_DIR / MESHLINK_TARGET_DIR，产物不在 target/release）')
  }
  if (missing.includes('wintun.dll')) {
    steps.push('pwsh scripts/fetch-wintun.ps1                # 产出 target/release/wintun.dll')
  }
  if (missing.includes('wintun-LICENSE.txt')) {
    steps.push('pwsh scripts/fetch-wintun.ps1                # 官方许可（分发 DLL 必须随附）')
  }
  return steps.join('\n')
}

/**
 * 守护进程的可执行文件名（按平台）。
 *
 * **Windows 上是 `.exe`** —— 少了后缀就找不到文件。
 */
const daemonName = platform === 'win32' ? 'meshlinkd.exe' : 'meshlinkd'

/**
 * 编译守护进程（release）。
 *
 * **为什么在这里编**：以前这个脚本只拷贝 `target/release/` 里已有的二进制，
 * 于是「忘了先 cargo build」会打出一个带着旧守护进程的安装包 ——
 * 而且**不报错**（前端调新接口，旧守护进程回「不认识这个方法」），
 * 报错长得像「后端没实现」，极难往「打包时用了旧二进制」上想。
 *
 * **cargo 自己知道什么变了**：源码没动时这一步几乎不花时间（增量编译）。
 * CI 里也是这个顺序（先 cargo build --release，再 pnpm build），
 * 所以这里再编一次是**幂等**的 —— 不会把 CI 拖慢。
 */
function buildDaemon() {
  say('编译守护进程（cargo build --release -p meshlink-daemon）…')
  const result = spawnSync(
    'cargo',
    ['build', '--release', '-p', 'meshlink-daemon'],
    { cwd: repoRoot, stdio: 'inherit' },
  )
  if (result.error) {
    complain(`调 cargo 失败：${result.error.message}`)
    complain('装个 Rust 工具链（https://rustup.rs）再来打包。')
    process.exit(1)
  }
  if (result.status !== 0) {
    complain(`cargo build 失败（退出码 ${result.status}）`)
    process.exit(1)
  }
}

/**
 * 源码里最新的那个文件是什么时候改的（毫秒时间戳）。
 *
 * **只扫会被编进守护进程的那些**：crates/ 下的 `.rs` 与 Cargo.toml，
 * 加上根目录的 Cargo.toml / Cargo.lock。
 *
 * **为什么要扫**：cargo 的增量判断基于它自己的指纹，
 * 但我们要在**拷贝之后**确认「打进去的二进制确实是新的」——
 * 指纹对得上不等于二进制比源码新（比如换了分支、时间戳乱了）。
 */
function newestSourceTime(dir = repoRoot) {
  let newest = 0
  const stack = [dir]
  while (stack.length > 0) {
    const current = stack.pop()
    let entries
    try {
      entries = readdirSync(current, { withFileTypes: true })
    } catch {
      continue
    }
    for (const entry of entries) {
      // **不进这些目录**：target/ 是产物、node_modules/ 是前端依赖，
      // .git/ 是版本库 —— 扫它们既慢又没意义。
      if (entry.name === 'target' || entry.name === 'node_modules' || entry.name === '.git') {
        continue
      }
      const full = join(current, entry.name)
      if (entry.isDirectory()) {
        stack.push(full)
        continue
      }
      // **只看 crates/ 下与根清单**：其它目录不参与守护进程的编译。
      const rel = relative(repoRoot, full)
      const inCrates = rel.startsWith(`crates${sep}`)
      const isRootManifest = rel === 'Cargo.toml' || rel === 'Cargo.lock'
      const isRustOrManifest = rel.endsWith('.rs') || rel.endsWith('Cargo.toml')
      if (!inCrates && !isRootManifest) {
        continue
      }
      if (!isRustOrManifest && !isRootManifest) {
        continue
      }
      try {
        const mtime = statSync(full).mtimeMs
        if (mtime > newest) {
          newest = mtime
        }
      } catch {
        // 读不到就当它不存在（下一轮会重来）。
      }
    }
  }
  return newest
}

/**
 * 确认二进制不比源码旧。
 *
 * **为什么要多这一道**：cargo 编译成功 ≠ 产物是新的
 * （比如 `MESHLINK_TARGET_DIR` 指到了别处、或者复用了别的 target 目录）。
 * 这一道把「打进去的是旧服务端」变成**响亮的失败**，而不是运行时的诡异报错。
 */
function assertFresh(binary) {
  let binaryTime
  try {
    binaryTime = statSync(binary).mtimeMs
  } catch {
    return
  }
  const newest = newestSourceTime()
  if (newest > binaryTime) {
    complain('打包用的守护进程比源码旧 —— 拒绝打包。')
    complain(`  二进制：${binary}`)
    complain('  源码比它新：多半是 cargo 没编到这个 target，或二进制来自别的目录。')
    complain('  先跑：cargo build --release -p meshlink-daemon')
    process.exit(1)
  }
}
async function main() {
  say(`来源目录：${srcDir}`)
  say(`目标目录：${destDir}`)
  say(`平台：${platform}（要 ${FILES.join('、')}）`)

  // **先编守护进程**：拷贝之前编，打进去的就是当前源码。
  //
  // **什么时候跳过编译**：
  // * `MESHLINK_TARGET_DIR` —— 调用方自己准备好了二进制（交叉打包等）；
  // * `MESHLINK_SKIP_DAEMON_BUILD=1` —— 明确要求只拷贝不构建。
  //
  // **但「跳过编译」不等于「跳过校验」**：外部拿来的二进制照样要比源码新，
  // 否则照样会打出一个带旧服务端的包 —— 那正是要根治的坑。
  // 真正的「我全负责」开关只有 `MESHLINK_SKIP_DAEMON_BUILD=1`。
  const skipBuild = process.env.MESHLINK_SKIP_DAEMON_BUILD === '1'
  const externalBinaries = process.env.MESHLINK_TARGET_DIR !== undefined
  if (skipBuild || externalBinaries) {
    say('跳过编译守护进程（外部已准备好二进制）')
  } else {
    buildDaemon()
  }

  // 先查齐再复制：缺东西就别动目标目录（免得留下半份资源）。
  const missing = []
  for (const name of FILES) {
    const src = join(srcDir, name)
    if (!existsSync(src) || !(await exists(src))) {
      missing.push(name)
    }
  }

  if (missing.length > 0) {
    complain(`缺少打包需要的文件：${missing.join('、')}`)
    complain(`先跑：\n${howToFix(missing)}`)
    complain('（这些二进制都不进 git，必须先构建/下载再来打包。）')
    // 硬失败：退出码要真的传上去，别让缺文件的安装包溜过去。
    process.exit(1)
  }

  // **拷贝前确认二进制不比源码旧**：cargo 编译成功 ≠ 产物就是新的
  //（指向了别的 target 目录、二进制来自别处，都会踩这个坑）。
  //
  // **只在完全放行时跳过**（`MESHLINK_SKIP_DAEMON_BUILD=1`）—— 那是「我全负责」。
  if (!skipBuild) {
    assertFresh(join(srcDir, daemonName))
  }

  await mkdir(destDir, { recursive: true })
  for (const name of FILES) {
    const src = join(srcDir, name)
    await copyFile(src, join(destDir, name))
    say(`复制 ${name} ✓`)
  }
}

await main()
