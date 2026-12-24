# 前端整体重构 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use subagent-driven-development (recommended) or executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把 `packages/ui` 从「Naive UI 默认表单 + 白卡片网格」重做成移动优先、桌面横向扩展的完整产品界面（设备分组列表 / 设备详情 / 远程协助 / 我的 / 登录），并补齐端口转发这一块已实现但从未露面的后端能力。

**Architecture:** 界面层仍然只有一份代码（`packages/ui`），平台差异全部收敛在 `Bridge` 接口。本次给 `Bridge` 加三件事：平台能力声明 `capabilities`、端口转发的三个方法。桌面端由 Tauri 命令纯转发给守护进程已存在的 NDJSON API；安卓端不做端口转发（`capabilities.portForwarding = false`），远程协助页退到「虚拟 IP 直连」。视觉上关键部分（卡片 / 列表 / 导航 / 头像 / 分组）自己写 CSS，Naive UI 只留表单、弹窗、消息。

**Tech Stack:** Vue 3 `<script setup>` + TypeScript、Pinia、vue-router（hash）、Naive UI（表单/弹窗/消息）、vitest + @vue/test-utils、原生 CSS 变量。

**Spec:** `docs/superpowers/specs/2026-11-24-frontend-redesign-design.md`

> **状态：已完成**（2026-11-24）。12 个任务全部落地，
> `pnpm -r test` 175 个前端测试 + `cargo test --workspace` 全绿。
> 实现过程中与计划的偏差记在规格书 §4.2 / §4.3 / §13：
> 设备列表不摆改名/移除按钮（挪到详情页）、`SectionGroup` 改成不受控、
> `#app` 改成网格（Naive 的包裹元素会打断 `height: 100%`）。

## Global Constraints

- **不动守护进程的组网 / 链路 / 打洞 / 账号逻辑**；Rust 侧只允许新增 Tauri 命令与纯转发。
- **界面文案用简体中文**，且用用户语言：不暴露「守护进程」「入网」这类内部实现。
- **「在线」与「链路」是两件事**，必须分开显示（沿用 `api/device.ts` 的 `linkStateOf` / `linkLabelOf` 规则，不改语义）。
- 移动优先；断点 640px / 1024px。
- 不新增第三方图标库：图标走内联 SVG（`AppIcon.vue`）。
- 不新增 npm 依赖。
- 所有新组件用 `<script setup lang="ts">`。
- 每个任务结束跑 `pnpm --filter @meshlink/ui test`；涉及 Rust 的任务额外跑 `cargo check`。
- 提交信息用中文，动词开头（`feat(ui): …` / `fix(ui): …`）。

## Review Focus

规格书没写、但真实使用中最容易咬人的五个点，各自有测试钉住：

1. **设备列表为空且本机没连上会合服务器** —— 界面必须区分「没入网」和「连不上服务端」，不能都显示成空列表。
2. **链路断了但账号服务器还看得到设备** —— 必须同时显示「在线」和「未连接」，不能只剩「在线」。
3. **本机设备** —— 不跟自己对连，不得显示「连接中」；不得给改名 / 移除入口。
4. **端口转发的监听 / 目标地址不是 `ip:port`** —— 表单就地报错，不发请求。
5. **端口转发规则在守护进程重启后消失** —— 界面上必须写明，不能让用户以为规则还在。

---

## 文件结构

```
packages/ui/src/
├── App.vue                        # 改：providers + AppShell
├── api/
│   ├── avatar.ts                  # 新：设备 ID → 稳定渐变
│   ├── device.ts                  # 改：加分组辅助函数
│   ├── types.ts                   # 改：ForwardInput / BridgeCapabilities
│   └── bridge.ts                  # 改：capabilities + 三个 forward 方法
├── components/
│   ├── AppIcon.vue                # 新
│   ├── AppShell.vue               # 新
│   ├── AppNav.vue                 # 新
│   ├── DeviceAvatar.vue           # 新
│   ├── DeviceStatusTags.vue       # 新
│   ├── DeviceItem.vue             # 新
│   ├── EmptyState.vue             # 新
│   └── SectionGroup.vue           # 新
├── pages/
│   ├── DevicesPage.vue            # 新（取代 NetworkPage.vue）
│   ├── DeviceDetailPage.vue       # 新
│   ├── AssistPage.vue             # 新
│   ├── ProfilePage.vue            # 新
│   └── LoginPage.vue              # 新（取代 SetupPage.vue）
├── router/index.ts                # 改：新路由
├── stores/
│   ├── mesh.ts                    # 改：加派生
│   └── forward.ts                 # 新
└── styles/
    ├── tokens.css                 # 新
    ├── global.css                 # 改：重写
    └── theme.ts                   # 改：重写

apps/desktop/src-tauri/src/commands.rs   # 改：三个 forward 命令
apps/desktop/src-tauri/src/lib.rs        # 改：注册命令
apps/desktop/src/bridge.ts                # 改：实现 forward 方法 + capabilities
apps/desktop/src/styles/global.css        # 改
apps/desktop/src-tauri/tauri.conf.json    # 改：窗口尺寸
apps/android/src/bridge.ts                # 改：capabilities + forward 方法
```

删除：`packages/ui/src/pages/NetworkPage.vue`、`pages/SetupPage.vue`、`components/DeviceCard.vue`
及其测试。

---

### Task 1: 设计系统 —— token 与主题

**Files:**
- Create: `packages/ui/src/styles/tokens.css`
- Modify: `packages/ui/src/styles/global.css`、`packages/ui/src/styles/theme.ts`

**Interfaces:**
- Produces: CSS 变量 `--ml-color-*` / `--ml-radius-*` / `--ml-space-*` / `--ml-shadow-*` / `--ml-size-*` / `--ml-layout-*`（清单见规格书 §5.1）。

- [x] **Step 1: 写 `tokens.css`**，把规格书 §5.1 的每一组 token 落成 CSS 变量；`--ml-color-bg: #f4f6fa`、`--ml-color-primary: #2f6fed`、`--ml-radius-md: 14px`、`--ml-space-4: 16px`、`--ml-size-title: 28px`、`--ml-layout-rail: 220px`、`--ml-layout-content-max: 1080px`。
- [x] **Step 2: `global.css` 重写**：只留 reset（`* { box-sizing }`、body 字体与底色、标题 margin 归零）与**通用原子类**（`.ml-card` / `.ml-section` / `.ml-label` / `.ml-empty`）；引入 `tokens.css`；`body` 用 `overflow: hidden`（页面自己滚）。
- [x] **Step 3: `theme.ts` 重写**：`PRIMARY_COLOR = '#2f6fed'`，`themeOverrides` 的圆角改 14px、输入框高度 44px、字号 14px；`Card.borderRadius = '14px'`；不启用深色模式。
- [x] **Step 4: 验证**：`pnpm --filter @meshlink/ui build` 通过（此时页面还引用旧 class，应仍能编译）。
- [x] **Step 5: 提交**：`git commit -m "feat(ui): 重建设计系统的 token 与主题"`.

### Task 2: 图标与设备头像

**Files:**
- Create: `packages/ui/src/components/AppIcon.vue`、`packages/ui/src/api/avatar.ts`
- Test: `packages/ui/src/api/__tests__/avatar.spec.ts`、`packages/ui/src/components/__tests__/AppIcon.spec.ts`

**Interfaces:**
- Produces:
  - `AppIcon.vue`：`props: { name: IconName; size?: number }`，渲染 24×24 内联 SVG，`aria-hidden="true"`。
  - `api/avatar.ts`：`avatarGradient(id: string): { from: string; to: string }` —— 同一 `id` 永远同一组颜色，不同 `id` 分布在不同色相；`avatarInitials(alias: string): string` —— 取别名首字（中文取首字，英文取首字母大写，最多 2 个字符）。

- [x] **Step 1: 写 `avatar.spec.ts`**：同一 id 两次调用结果相同；不同 id 的 `from` 色相不同；`avatarInitials('笔记本') === '笔'`、`avatarInitials('PC-01') === 'P'`。
- [x] **Step 2: 跑测试**：`pnpm --filter @meshlink/ui test -- avatar` → FAIL（模块不存在）。
- [x] **Step 3: 实现 `api/avatar.ts`**：用 id 的字符和做哈希，映射到 8 个色相 × 2 个明度档，配色必须满足「白字在渐变上可读」（亮度下限 0.45）。
- [x] **Step 4: 写 `AppIcon.spec.ts`**：传 `name="devices"` 能渲染出 `<svg>`；传未知 name 抛错或渲染空（选渲染空并 `console.warn`）。
- [x] **Step 5: 实现 `AppIcon.vue`**：一个 `Record<IconName, string>` 存 path data，`<svg :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round">`；图标集合见规格书 §5.3。
- [x] **Step 6: 跑测试** → PASS。
- [x] **Step 7: 提交**：`git commit -m "feat(ui): 加内联 SVG 图标与设备渐变头像"`.

### Task 3: Bridge 契约扩展（能力声明 + 端口转发）

**Files:**
- Modify: `packages/ui/src/bridge.ts`、`packages/ui/src/api/types.ts`
- Test: `packages/ui/src/api/__tests__/forward.spec.ts`

**Interfaces:**
- Produces:
  - `api/types.ts`：`export interface ForwardInput { listen: string; peer: string; target: string }`；`export interface BridgeCapabilities { portForwarding: boolean }`。
  - `bridge.ts`：`Bridge.capabilities?: BridgeCapabilities`；`listForwards(): Promise<Forward[]>`；`addForward(input: ForwardInput): Promise<void>`；`removeForward(listen: string): Promise<void>`。

- [x] **Step 1: 写 `forward.spec.ts`**：导出一个纯函数 `parseSocketAddr(text: string): { ok: true; value: string } | { ok: false; error: string }`，规则：`host:port`，host 允许 IPv4 / `0.0.0.0` / `127.0.0.1`，port 1–65535；空串 → 「地址不能为空」；缺冒号 → 「格式应为 ip:端口」；端口非法 → 「端口需要在 1-65535 之间」。
- [x] **Step 2: 跑测试** → FAIL。
- [x] **Step 3: 实现 `parseSocketAddr`**（放 `api/forward.ts`，从 `api/types.ts` 导出），并把 `ForwardInput` / `BridgeCapabilities` 加进 `api/types.ts`。
- [x] **Step 4: 扩展 `bridge.ts` 接口**，同步更新 `packages/ui/src/index.ts` 的导出（`ForwardInput`、`BridgeCapabilities`、`parseSocketAddr`）。
- [x] **Step 5: 跑测试** → PASS。
- [x] **Step 6: 提交**：`git commit -m "feat(ui): 扩展桥接契约（能力声明 + 端口转发）"`.

### Task 4: 桌面端 / 安卓端桥接实现 + Rust 命令

**Files:**
- Modify: `apps/desktop/src/bridge.ts`、`apps/android/src/bridge.ts`、`apps/desktop/src-tauri/src/commands.rs`、`apps/desktop/src-tauri/src/lib.rs`
- Test: `packages/ui/src/stores/__tests__/fakeBridge.ts`（补方法）

**Interfaces:**
- Consumes: Task 3 的 `ForwardInput` / `BridgeCapabilities`。
- Produces: 桌面端 Tauri 命令 `list_forwards` / `add_forward(listen, peer, target)` / `remove_forward(listen)`。

- [x] **Step 1: 桌面端 `commands.rs` 加三个命令**：`list_forwards` → 调 `Request::ForwardList`，把 `{"forwards":[...]}` 解成 `Vec<ForwardInfo>`；`add_forward` → `Request::Forward { listen, peer, target }`，监听与目标用 `SocketAddr::from_str` 解析，失败回 `BridgeError::Api`；`remove_forward` → `Request::ForwardRemove { listen }`。
- [x] **Step 2: `lib.rs` 注册三个命令**。
- [x] **Step 3: 桌面端 `bridge.ts`**：实现三个方法（`invoke('list_forwards')` 等）+ `capabilities: { portForwarding: true }`。
- [x] **Step 4: 安卓端 `bridge.ts`**：`capabilities: { portForwarding: false }`；三个 forward 方法抛 `toBridgeError({ kind: 'api', message: '当前平台不支持端口转发' })`。
- [x] **Step 5: `fakeBridge.ts` 补齐**：默认 `listForwards` 返回 `[]`，`addForward` / `removeForward` 记录调用；`capabilities: { portForwarding: true }`。
- [x] **Step 6: 验证**：`cargo check --manifest-path apps/desktop/src-tauri/Cargo.toml --all-targets` 通过；`pnpm --filter @meshlink/ui test` 通过（fakeBridge 改了签名，测试可能需要跟着改）。
- [x] **Step 7: 提交**：`git commit -m "feat(desktop): 暴露端口转发的 Tauri 命令"`.

### Task 5: store —— mesh 派生 + forward store

**Files:**
- Modify: `packages/ui/src/stores/mesh.ts`
- Create: `packages/ui/src/stores/forward.ts`
- Test: `packages/ui/src/stores/__tests__/forward.spec.ts`

**Interfaces:**
- Produces:
  - `mesh.ts` 新增只读派生：`onlineDevices: Device[]`（`online === true`）、`offlineDevices: Device[]`（`online === false`）、`deviceById(id: string): Device | null`。
  - `forward.ts`：`useForwardStore()`，返回 `{ rules: Ref<Forward[]>; loading: Ref<boolean>; error: Ref<string|null>; supported: ComputedRef<boolean>; load(): Promise<void>; add(input: ForwardInput): Promise<ActionResult>; remove(listen: string): Promise<ActionResult> }`。`supported` 来自 `bridge.capabilities?.portForwarding === true`。

- [x] **Step 1: 写 `forward.spec.ts`**：`load()` 拉到规则；`add()` 成功调桥接并刷新列表；`add()` 失败时 `error` 有值、列表不变；`remove()` 成功后列表少一条；`supported` 在 `capabilities.portForwarding = false` 时为 false。
- [x] **Step 2: 跑测试** → FAIL。
- [x] **Step 3: 实现 `stores/forward.ts`**（`ActionResult` 复用 `stores/mesh.ts` 已导出的类型）。
- [x] **Step 4: `mesh.ts` 加三个派生**（不改状态机与现有动作）。
- [x] **Step 5: 跑测试** → PASS。
- [x] **Step 6: 提交**：`git commit -m "feat(ui): 端口转发 store 与设备分组派生"`.

### Task 6: 应用外壳与导航

**Files:**
- Create: `packages/ui/src/components/AppShell.vue`、`AppNav.vue`、`EmptyState.vue`、`SectionGroup.vue`
- Test: `packages/ui/src/components/__tests__/AppNav.spec.ts`、`SectionGroup.spec.ts`

**Interfaces:**
- Produces:
  - `AppShell.vue`：`props: { title: string }`，`slots: { action?: () => unknown; default: () => unknown }`；内部渲染 `<AppNav />` 与内容区。
  - `AppNav.vue`：无 props；读 `useRoute()` 判断激活项；三个项固定：`/devices` 我的设备、`/assist` 远程协助、`/me` 我的。
  - `SectionGroup.vue`：`props: { title: string; count: number; defaultOpen?: boolean }`，`slots: { default }`；折叠时给标题按钮加 `aria-expanded`。
  - `EmptyState.vue`：`props: { title: string; description?: string; icon?: IconName }`，`slots: { action? }`。

- [x] **Step 1: 写 `AppNav.spec.ts`**：三项都在；当前路由 `/assist` 时 `/assist` 项带 `aria-current="page"`。
- [x] **Step 2: 写 `SectionGroup.spec.ts`**：默认展开时内容可见；点标题后内容隐藏、按钮 `aria-expanded="false"`；计数渲染在标题里。
- [x] **Step 3: 跑测试** → FAIL。
- [x] **Step 4: 实现四个组件**。
- [x] **Step 5: 跑测试** → PASS。
- [x] **Step 6: 提交**：`git commit -m "feat(ui): 应用外壳、导航与通用容器组件"`.

### Task 7: 设备域组件

**Files:**
- Create: `packages/ui/src/components/DeviceAvatar.vue`、`DeviceStatusTags.vue`、`DeviceItem.vue`
- Test: `packages/ui/src/components/__tests__/DeviceItem.spec.ts`、`DeviceAvatar.spec.ts`

**Interfaces:**
- Produces:
  - `DeviceAvatar.vue`：`props: { device: Device }`；渐变底 + `avatarInitials` 首字 + 在线时右上角绿点 + 本机时「本机」角标。
  - `DeviceStatusTags.vue`：`props: { device: Device }`；「在线 / 离线」与「直连 / 中继 / 连接中 / 未连接」两组标签，本机不显示链路标签。
  - `DeviceItem.vue`：`props: { device: Device; manage?: boolean }`，`emits: { (e: 'select'): void; (e: 'rename', name: string): void; (e: 'remove'): void }`；移动端是行、≥1024px 变卡片（同一组件内 CSS 切换）。

- [x] **Step 1: 写 `DeviceItem.spec.ts`**：显示别名与虚拟 IP；离线设备显示「离线」且不显示「连接中」；在线但链路断显示「在线」+「未连接」；本机不显示「连接中」；`manage` 时有「重命名」「移除」，本机没有；改名提交抛 `rename`；移除要确认一次才抛 `remove`。
- [x] **Step 2: 写 `DeviceAvatar.spec.ts`**：在线设备渲染绿点；离线不渲染；本机渲染「本机」角标；同一 device 的渐变 class 稳定。
- [x] **Step 3: 跑测试** → FAIL。
- [x] **Step 4: 实现三个组件**。
- [x] **Step 5: 跑测试** → PASS。
- [x] **Step 6: 提交**：`git commit -m "feat(ui): 设备头像、状态标签与设备条目"`.

### Task 8: 页面 —— 设备列表 / 设备详情 / 登录 / 我的

**Files:**
- Create: `packages/ui/src/pages/DevicesPage.vue`、`DeviceDetailPage.vue`、`LoginPage.vue`、`ProfilePage.vue`
- Delete: `packages/ui/src/pages/NetworkPage.vue`、`SetupPage.vue`、`components/DeviceCard.vue`（连同旧测试）

**Interfaces:**
- Consumes: Task 5 的 `onlineDevices` / `offlineDevices` / `deviceById`，Task 6/7 的组件。
- Produces: 路由 `/devices`、`/devices/:id`、`/me`、`/login` 对应的页面组件。

- [x] **Step 1: 写 `DevicesPage.spec.ts`**：在线设备在「在线设备」分组、离线在「离线设备」分组；筛选（全部 / 仅在线 / 仅离线）改变可见设备；空列表显示空状态；`server_connected === false` 显示「未连接到会合服务器」；`firewall.allowed === false` 显示「入站 UDP 未放行」且有「授权放行」按钮；`join_rejected` 显示拒绝原因；`offline` 状态显示「未连接」+「重试」；`needs_admin` 显示「需要管理员权限」；界面文案不含「守护进程未运行」。
- [x] **Step 2: 写 `DeviceDetailPage.spec.ts`**：显示别名、虚拟 IP、节点 ID；本机不显示改名 / 移除；改名调后端；移除二次确认。
- [x] **Step 3: 写 `LoginPage.spec.ts`**：登录 / 注册切换；空账号或空密码时不提交并提示；提交成功跳 `/devices`；失败显示后端原因；密码提交后清空。
- [x] **Step 4: 写 `ProfilePage.spec.ts`**：显示账号名、设备名、虚拟 IP；防火墙未放行时有「授权放行」；「退出登录」调后端并回登录页。
- [x] **Step 5: 跑测试** → FAIL。
- [x] **Step 6: 实现四个页面**（`LoginPage` 保留旧 `SetupPage` 的全部字段与校验规则，只是换成新视觉）。
- [x] **Step 7: 删掉旧页面与旧组件及其测试**。
- [x] **Step 8: 跑测试** → PASS。
- [x] **Step 9: 提交**：`git commit -m "feat(ui): 重做设备列表、设备详情、登录与我的页面"`.

### Task 9: 页面 —— 远程协助

**Files:**
- Create: `packages/ui/src/pages/AssistPage.vue`
- Test: `packages/ui/src/pages/__tests__/AssistPage.spec.ts`

**Interfaces:**
- Consumes: Task 5 的 `useForwardStore`，Task 6 的 `EmptyState`，Task 7 的 `DeviceAvatar`。
- Produces: 路由 `/assist` 的页面组件。

- [x] **Step 1: 写 `AssistPage.spec.ts`**：列出在线对端与其虚拟 IP；复制按钮把 `虚拟IP:3389` 写进剪贴板；离线对端不列；`capabilities.portForwarding = false` 时不显示端口转发区块；为 true 时显示规则列表与「新建」；新建表单目标设备下拉里**离线对端置灰**；监听地址不是 `ip:port` 时就地报错且不调桥接；删除规则调桥接。
- [x] **Step 2: 跑测试** → FAIL。
- [x] **Step 3: 实现 `AssistPage.vue`**：直连地址区块（在线对端 + 端口快捷项 3389/22/5900 + 复制）、端口转发区块（仅 `supported` 时渲染）、新建规则表单（目标设备下拉 / 监听地址默认 `0.0.0.0:3390` / 目标地址默认 `127.0.0.1:3389`）、规则行（监听地址 + 连接地址 `127.0.0.1:<端口>` + 目标设备别名 + 目标地址 + 删除）、以及一行说明「规则保存在守护进程内存中，重启后失效」。
- [x] **Step 4: 跑测试** → PASS。
- [x] **Step 5: 提交**：`git commit -m "feat(ui): 远程协助页（直连地址 + 端口转发）"`.

### Task 10: 路由与 App 接线

**Files:**
- Modify: `packages/ui/src/router/index.ts`、`packages/ui/src/App.vue`、`packages/ui/src/index.ts`
- Test: `packages/ui/src/__tests__/app.spec.ts`（改）

**Interfaces:**
- Consumes: Task 8/9 的页面组件。
- Produces: 最终路由表 `/`→`/devices`、`/devices`、`/devices/:id`、`/assist`、`/me`、`/login`。

- [x] **Step 1: 改写 `app.spec.ts`**：挂载后未登录停在登录页；登录后停在设备页；`/assist` 与 `/me` 可达。
- [x] **Step 2: 跑测试** → FAIL。
- [x] **Step 3: 改路由**：路径换成新的一套；守卫语义不变（`logged_out` → `/login`，其余放行）；`/` 重定向到 `/devices`。
- [x] **Step 4: 改 `App.vue`**：包一层 `AppShell`（登录页不需要外壳 —— 用「无导航」模式：路由名 `login` 时不渲染 `AppNav`）。
- [x] **Step 5: `index.ts` 补导出**（新 store、新组件、新类型）。
- [x] **Step 6: 跑测试** → PASS。
- [x] **Step 7: 提交**：`git commit -m "feat(ui): 接入新路由与应用外壳"`.

### Task 11: 响应式与桌面端适配

**Files:**
- Modify: `packages/ui/src/styles/global.css`、`apps/desktop/src/styles/global.css`、`apps/desktop/src-tauri/tauri.conf.json`

- [x] **Step 1: 写外壳 CSS**：`.ml-shell` 用 grid，移动端 `grid-template-areas: "main" "nav"`，导航 `position: fixed` 贴底并留 `env(safe-area-inset-bottom)`；≥1024px 改 `"nav main"`，导航变成左侧栏（220px，`position: sticky`）。
- [x] **Step 2: 内容区**：移动端左右留白 16px；≥1024px 内容最大宽 1080px 居中；设备列表 ≥1024px 变两列。
- [x] **Step 3: `DeviceItem.vue` 的行/卡切换 CSS**：≥1024px 头像移到上方、箭头隐藏。
- [x] **Step 4: `apps/desktop/src/styles/global.css`**：窗口底色与内容底色一致（避免闪白）。
- [x] **Step 5: `tauri.conf.json`**：窗口改 `1180 × 780`，`minWidth: 900`、`minHeight: 600`。
- [x] **Step 6: 验证**：`pnpm --filter @meshlink/ui build` 与 `cargo check --manifest-path apps/desktop/src-tauri/Cargo.toml` 通过。
- [x] **Step 7: 提交**：`git commit -m "feat(ui): 响应式布局与桌面端窗口适配"`.

### Task 12: 全量验证与文档同步

**Files:**
- Modify: `docs/HANDOFF.md`（把前端状态改成新的）、`README.md`（若提到界面结构）

- [x] **Step 1: 跑全量前端检查**：`pnpm -r test` 与 `pnpm --filter @meshlink/ui build` 全绿。
- [x] **Step 2: 跑 Rust 检查**：`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check`。
- [x] **Step 3: 人工验收**：375px / 768px / 1280px 三档走一遍全部页面；键盘 Tab 走首页与远程协助页；确认深色系统下界面不刺眼。
- [x] **Step 4: 更新 `docs/HANDOFF.md`**：加一节「前端界面层现状」，写清新页面结构、端口转发在安卓端不支持的原因、以及 `meshlink-daemon` 在非 Windows 平台编译不过这个已知问题（`service.rs` 的 `windows_service` 缺 `cfg` 门禁）。
- [x] **Step 5: 提交**：`git commit -m "docs: 同步前端重构后的现状"`.
