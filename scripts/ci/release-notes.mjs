#!/usr/bin/env node
/**
 * 生成更新说明（markdown）：两个版本之间的提交标题。
 *
 * 用法：
 *   node scripts/ci/release-notes.mjs <ref> [上一个版本号]
 *
 * 例：
 *   node scripts/ci/release-notes.mjs v0.2.0
 *
 * 「上一个版本号」不给时自己找（离 `ref` 最近的那个 tag）。
 * 找不到上一个（第一次发版）时，列出全部提交。
 *
 * ## 为什么用提交标题
 *
 * 更新说明是给用户看的「这次改了什么」。项目的提交信息用 Conventional Commits，
 * 标题本身就是一句话说明 —— 直接列出来比让模型再总结一遍准。
 */
import { execFileSync } from 'node:child_process'

const args = process.argv.slice(2)
const ref = args[0]
let previous = args[1]

if (!ref) {
  console.error('用法：node scripts/ci/release-notes.mjs <ref> [上一个版本号]')
  process.exit(2)
}

/** 跑 git；失败时返回空串（不致命）。 */
function git(...gitArgs) {
  try {
    return execFileSync('git', gitArgs, {
      encoding: 'utf8',
      // git 的报错（找不到 tag 之类）走 stderr —— 那一路要吞掉，
      // 不然会把「fatal:」印到更新说明里。
      stdio: ['ignore', 'pipe', 'ignore'],
    }).trim()
  } catch {
    return ''
  }
}

if (!previous) {
  // 离 ref 最近的那个 tag（不含 ref 自己）。
  // **仓库里一个 tag 都还没有时**（第一次发版）这一句会失败 —— 那就不筛，
  // 把所有提交都列出来。
  previous = git('describe', '--tags', '--abbrev=0', `${ref}^`) || ''
}

// ref 不存在（比如本地还没打 tag）时退回 HEAD。
const target = git('rev-parse', '--verify', `${ref}^{commit}`) ? ref : 'HEAD'
const range = previous ? `${previous}..${target}` : target
// **第一次发版**（仓库里一个 tag 都没有）会列出**全部**提交 ——
// 几百条没人看得完。截���最近的一批。
// **「限条数」不能传空串**（2026-12-02 修）：
// 空串会被 git 当成一个**空的 revision** ⇒ `fatal: ambiguous argument` ⇒
// 报错被下面的 catch 吞掉 ⇒ 返回空串 ⇒ **更新说明变成
//「这个版本没有提交」**。
//
// **表现**：第一次发版（没有上一个 tag ⇒ limit = '-40'）是好的，
// **从第二次发版起（limit = ''）就全是空的** —— v0.1.1 之后的每一版都中招。
const limit = previous ? '' : '-40'
const logArgs = ['log', '--no-merges', '--pretty=format:%s']
if (limit) {
  logArgs.push(limit)
}
logArgs.push(range)
const subjects = git(...logArgs)

if (!subjects) {
  console.log(`* 这个版本没有提交（${range}）。`)
  process.exit(0)
}

const lines = subjects.split('\n').filter((line) => line.trim())
console.log(lines.map((line) => `* ${line}`).join('\n'))
