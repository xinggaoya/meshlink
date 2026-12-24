/**
 * 设计 token 的守门测试。
 *
 * **为什么要有这个**：token 改名时，引用它的地方散在各处（CSS、Vue 的 `<style>`、
 * 各 App 的补充样式），漏改一处不会报错 —— 只会让那个值静默失效
 * （`var(--没定义的名字)` 在计算值阶段就是无效值，元素变透明）。
 * 这个测试把「引用」与「定义」对一遍，漏改立刻红。
 */
import { describe, expect, it } from 'vitest'
import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs'
import { join } from 'node:path'

/**
 * 界面层包根（`packages/ui`）。
 *
 * **为什么向上找**：vitest 跑在 jsdom 环境里，`import.meta.url` 不是 `file:` URL，
 * 用不了 `fileURLToPath`；而 `process.cwd()` 取决于命令在哪跑的。
 * 所以从当前目录往上找第一个有 `src/styles/tokens.css` 的目录。
 */
function findUiRoot(): string {
  let dir = process.cwd()
  for (let i = 0; i < 6; i += 1) {
    if (existsSync(join(dir, 'src', 'styles', 'tokens.css'))) {
      return dir
    }
    const parent = join(dir, '..')
    if (parent === dir) {
      break
    }
    dir = parent
  }
  throw new Error('找不到 packages/ui（找不到 src/styles/tokens.css）')
}

/** 界面层包根。 */
const UI_ROOT = findUiRoot()
/** 界面层源码目录。 */
const UI_SRC = join(UI_ROOT, 'src')
/** 仓库根（要从这里找两个 App 的源码）。 */
const REPO_ROOT = join(UI_ROOT, '..', '..')

/** 要扫的目录。 */
const SCAN_DIRS = [
  UI_SRC,
  join(REPO_ROOT, 'apps', 'desktop', 'src'),
  join(REPO_ROOT, 'apps', 'android', 'src'),
]

/** 收集目录下的所有文件（跳过 node_modules / dist）。 */
function collectFiles(dir: string): string[] {
  const out: string[] = []
  for (const entry of readdirSync(dir)) {
    if (entry === 'node_modules' || entry === 'dist' || entry.startsWith('.')) {
      continue
    }
    const full = join(dir, entry)
    if (statSync(full).isDirectory()) {
      out.push(...collectFiles(full))
    } else if (['.css', '.vue'].includes(full.slice(full.lastIndexOf('.')))) {
      out.push(full)
    }
  }
  return out
}

/** 源码里引用到的所有 `--ml-*` 变量名。 */
function referencedTokens(): Map<string, string[]> {
  const used = new Map<string, string[]>()
  for (const dir of SCAN_DIRS) {
    for (const file of collectFiles(dir)) {
      const text = readFileSync(file, 'utf8')
      for (const match of text.matchAll(/var\(\s*(--ml-[a-z0-9-]+)/g)) {
        const name = match[1]!
        const list = used.get(name) ?? []
        list.push(file)
        used.set(name, list)
      }
    }
  }
  return used
}

/** tokens.css 里定义了的变量名。 */
function declaredTokens(): Set<string> {
  const text = readFileSync(join(UI_SRC, 'styles', 'tokens.css'), 'utf8')
  return new Set(Array.from(text.matchAll(/(--ml-[a-z0-9-]+)\s*:/g)).map((m) => m[1]!))
}

describe('设计 token', () => {
  it('tokens.css 至少定义了一批变量', () => {
    expect(declaredTokens().size).toBeGreaterThan(20)
  })

  it('源码里引用的每个 --ml-* 变量都有定义', () => {
    const declared = declaredTokens()
    const missing: string[] = []

    for (const [name, files] of referencedTokens()) {
      if (!declared.has(name)) {
        missing.push(`${name}（用在 ${files.map((f) => f.split(/[\\/]/).slice(-3).join('/')).join('、')}）`)
      }
    }

    expect(
      missing,
      `这些 CSS 变量没在 tokens.css 里定义 —— var() 会静默失效：\n${missing.join('\n')}`,
    ).toEqual([])
  })
})
