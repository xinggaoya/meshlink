#!/usr/bin/env node
/**
 * 查「个人数据」：私人的 IP、主机名之类的东西有没有漏进仓库。
 *
 * **为什么要查**：真实测试时经常把自己的公网 IP（住宅 / CGNAT）写进文档或日志，
 * 那会暴露「谁的线路、谁在用」。历史提交里的更麻烦 —— 改当前文件没用，
 * 得重写历史（见 `docs/HANDOFF.md` 里的说明）。
 *
 * **查什么由你定**：脚本不内置任何人的 IP（那才叫泄漏）。
 * 把要查的字面量放进下面两种地方之一：
 *
 * 1. 环境变量 `MESHLINK_FORBIDDEN`（逗号分隔），或
 * 2. 仓库根的 `.personal-data.local.json`（**不入 git**，见 `.gitignore`）：
 *
 *    ```json
 *    { "literals": ["203.0.113.66", "my-laptop-name"] }
 *    ```
 *
 * 用法：
 *
 * ```sh
 * node scripts/check-personal-data.mjs            # 查当前跟踪的文件
 * node scripts/check-personal-data.mjs --history  # 连 git 历史一起查
 * ```
 *
 * 退出码：0 = 干净；1 = 查到了（打印文件与行号）；2 = 用法 / 配置有问题。
 */

import { readFileSync, existsSync } from 'node:fs'
import { execFileSync } from 'node:child_process'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

/** 这个脚本所在目录：`scripts`。 */
const here = dirname(fileURLToPath(import.meta.url))
/** 仓库根目录。 */
const repoRoot = resolve(here, '..')

/** 报一行进度。 */
function say(message) {
  process.stdout.write(`[check-personal-data] ${message}\n`)
}

/** 报一行错误。 */
function complain(message) {
  process.stderr.write(`[check-personal-data] ${message}\n`)
}

/** 要查的字面量（空 = 没配置）。 */
function literals() {
  const fromEnv = (process.env.MESHLINK_FORBIDDEN ?? '')
    .split(',')
    .map((item) => item.trim())
    .filter(Boolean)
  const localPath = join(repoRoot, '.personal-data.local.json')
  const fromFile = existsSync(localPath)
    ? (JSON.parse(readFileSync(localPath, 'utf8')).literals ?? [])
    : []
  return [...new Set([...fromEnv, ...fromFile].map((item) => String(item).trim()))].filter(
    (item) => item.length >= 4,
  )
}

/** 跑一条 git 命令（拿不到就当空）。 */
function git(args) {
  try {
    return execFileSync('git', args, {
      cwd: repoRoot,
      encoding: 'utf8',
      maxBuffer: 256 * 1024 * 1024,
      stdio: ['ignore', 'pipe', 'ignore'],
    })
  } catch {
    return ''
  }
}

/** 仓库里跟踪的文件。 */
function trackedFiles() {
  return git(['ls-files', '-z']).split('\0').filter(Boolean)
}

/** 在一段文本里找出所有命中（行号 + 片段）。 */
function hits(text, needle) {
  const out = []
  const lines = text.split('\n')
  lines.forEach((line, index) => {
    if (line.includes(needle)) {
      out.push({ line: index + 1, text: line.trim().slice(0, 120) })
    }
  })
  return out
}

function main() {
  const withHistory = process.argv.includes('--history')
  const needles = literals()
  if (needles.length === 0) {
    say('没配置要查的字面量（设置 MESHLINK_FORBIDDEN 或 .personal-data.local.json）—— 跳过')
    return 0
  }
  say(`查 ${needles.length} 个字面量${withHistory ? '（含 git 历史）' : '（当前文件）'}`)

  let bad = 0

  // 1) 当前跟踪的文件。
  for (const file of trackedFiles()) {
    let text
    try {
      text = readFileSync(join(repoRoot, file), 'utf8')
    } catch {
      continue // 二进制文件读不了就跳过
    }
    for (const needle of needles) {
      for (const hit of hits(text, needle)) {
        complain(`${file}:${hit.line} 命中「${needle}」：${hit.text}`)
        bad += 1
      }
    }
  }

  // 2) git 历史（可选）。
  if (withHistory) {
    const log = git(['log', '-p', '--all'])
    for (const needle of needles) {
      const found = hits(log, needle)
      if (found.length > 0) {
        complain(`git 历史里命中「${needle}」${found.length} 处（行号是补丁里的行号）`)
        bad += found.length
      }
    }
  }

  if (bad > 0) {
    complain(`共 ${bad} 处命中。要清掉的话：当前文件直接改；历史要重写（破坏性操作，见 HANDOFF）`)
    return 1
  }
  say('干净')
  return 0
}

process.exit(main())
