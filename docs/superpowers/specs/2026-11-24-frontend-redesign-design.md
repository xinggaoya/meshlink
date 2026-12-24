# 前端整体重构设计（移动优先 + 桌面扩展）

> 日期：2026-11-24　范围：`packages/ui`（共享界面层）+ 两端 App 的薄适配
> 后端守护进程逻辑**不改**，只在 Tauri 命令层加一层端口转发的透传。

---

## 1. 背景与目标

### 1.1 现状

meshlink 的前端只有一份代码，在 `packages/ui`（Vue 3 + Naive UI + Pinia + vue-router），
`apps/desktop`（Tauri v2 / Windows）与 `apps/android`（Tauri v2 / VpnService）共用，
平台差异全部收敛在各自的 `bridge.ts`。

现在只有两个页面：

| 页面 | 文件 | 内容 |
|---|---|---|
| 登录 / 注册 | `pages/SetupPage.vue` | 表单 + 「自建服务器」折叠区 |
| 设备列表 | `pages/NetworkPage.vue` | 白卡片网格 + 顶部概览 + 账号区 |

视觉上是一套 `--ml-*` CSS 变量 + Naive UI 默认主题：灰底、白卡片、方角、直角栅格。
信息密度低、层级弱、没有移动端的导航结构，也没有设备详情页。

### 1.2 目标

1. **移动端优先重做全部页面**：参考用户提供的设计稿（设备分组列表 + 底部 Tab 栏），
   但不复刻它的视觉细节 —— 按 meshlink 自己的信息结构重新组织。
2. **桌面端按同一套设计语言横向扩展**：宽屏时底部 Tab 栏变成左侧导航栏，
   设备列表从单列变多列，内容区有最大宽度。
3. **补齐产品结构**：设备详情页、账号页、远程协助（端口转发）页。
4. **保留现有后端契约**：不重写守护进程，不改账号协议，不改 IP 隧道与打洞逻辑。

### 1.3 非目标

- 不做深色模式（本轮只做浅色；深色留 token 化后再加）。
- 不做 i18n / 多语言（界面文案仍是简体中文）。
- 不改 Rust 侧的组网、链路、打洞、账号逻辑。
- 不做 MagicDNS、共享网络、账号体系扩展（后端未开工，见 `docs/HANDOFF.md` §2）。

---

## 2. 设计方向

### 2.1 参考稿拆解

参考稿（移动端设备列表）的结构语言：

- **大标题 + 右侧胶囊按钮**（`可控设备` / `全部设备`）
- **可折叠的分组标题**（`在线设备 2` / `离线设备 6`，带箭头）
- **设备行 = 方形圆角图 + 主标题 + 次要说明 + 右箭头**
- **图上叠一个状态角标**（`在线`）
- **底部 Tab 栏**：3 项，图标 + 文字，选中态用主色
- 浅冷灰底、白色圆角卡片、蓝色主色、留白大、字号偏大

### 2.2 本项目的取舍

| 参考稿 | meshlink 的做法 | 原因 |
|---|---|---|
| 缩略图（系统壁纸截图） | **按设备 ID 哈希生成稳定渐变色块 + 通用设备图标** | 后端没有缩略图字段，也不该为此加字段。渐变块由 `id` 决定，跨端一致、稳定、可缓存。 |
| 平台小图标（Windows / Android） | **通用设备图标**（本机 / 对端不区分） | `Device` 结构里没有平台字段。要准确区分需要后端上报，等后端补了再接。 |
| `全部设备` 胶囊按钮 | **筛选按钮**，当前筛选态作为按钮文字（默认「全部设备」） | meshlink 只有一个账号的设备列表，没有第二个列表可跳。做成筛选（在线 / 离线 / 链路）更实用，视觉位置与参考稿一致。 |
| 底部 `远程协助` Tab | **端口转发管理** | 后端已实现 `forward add/list/remove`，只差一层命令透传。远程协助（远程桌面 / SSH）正是端口转发的典型用途。 |

### 2.3 视觉语言

- **底色**：`#F4F6FA`（冷调浅灰，比参考稿的灰更蓝一点点，衬托蓝色主色）
- **卡片 / 行底**：`#FFFFFF`，圆角 14px，无边框，仅极淡阴影
- **主色**：`#2F6FED`（沿用现有 `PRIMARY_COLOR`，与参考稿的蓝一致）
- **正文**：`#101828`；次要文字 `#667085`；极次要 `#98A2B3`
- **语义色**：成功 `#16A34A` / 警告 `#D97706` / 危险 `#DC2626`
- **阴影**：`0 1px 2px rgba(16,24,40,.04), 0 8px 24px rgba(16,24,40,.06)`
- **字号**：页面大标题 28/700；分组标题 15/600；设备名 16/600；正文 14；辅助 13；IP 等数值用等宽字体
- **动效**：150–200ms，`ease-out`；尊重 `prefers-reduced-motion`

---

## 3. 信息架构与路由

```
/            → redirect → /devices
/devices                 我的设备（首页，设备分组列表）
/devices/:id             设备详情
/assist                  远程协助（端口转发）
/me                      我的（账号、网络状态、设置）
/login                   登录 / 注册（未登录时唯一可达页面）
```

- 路由守卫保持现有语义：没账号（`logged_out`）一律停在 `/login`；其余页面需要账号。
- 底部 Tab / 左侧导航栏是**三个入口**，登录页不在其中。
- 设备详情页通过设备 `id` 定位；找不到时回到设备列表并提示。

### 3.1 页面与组件

| 文件 | 职责 |
|---|---|
| `components/AppShell.vue` | 外壳：顶部栏 + 内容区 + 导航栏（移动端在下、桌面端在左） |
| `components/AppNav.vue` | 三个导航项；同一份数据，两种布局由 CSS 断点切换 |
| `components/AppIcon.vue` | 内联 SVG 图标（不引第三方图标库） |
| `components/DeviceAvatar.vue` | 渐变头像 + 在线角标 + 通用图标 |
| `components/DeviceItem.vue` | 设备条目（移动端=行，桌面端=卡片，CSS 切换） |
| `components/DeviceStatusTags.vue` | 在线 / 链路状态标签（在线与链路是两件事，分开展示） |
| `components/SectionGroup.vue` | 可折叠分组（标题 + 计数 + 箭头） |
| `components/EmptyState.vue` | 空状态（图标 + 标题 + 说明 + 可选操作） |
| `pages/DevicesPage.vue` | 设备列表（取代 `NetworkPage.vue`） |
| `pages/DeviceDetailPage.vue` | 设备详情 |
| `pages/AssistPage.vue` | 远程协助 / 端口转发 |
| `pages/ProfilePage.vue` | 我的 |
| `pages/LoginPage.vue` | 登录 / 注册（取代 `SetupPage.vue`） |

旧文件 `pages/NetworkPage.vue` / `pages/SetupPage.vue` / `components/DeviceCard.vue` 删除。

---

## 4. 页面设计

### 4.1 设备列表（`/devices`）

```
┌─────────────────────────────┐
│ 可控设备          [全部设备 ▾]│   ← 大标题 + 胶囊筛选按钮
├─────────────────────────────┤
│ ⌄ 在线设备 2                 │   ← 可折叠分组
│ ┌─────────────────────────┐ │
│ │ [渐变块] 笔记本      ›  │ │   ← 头像 + 名称 + 副标题 + 箭头
│ │          100.66.0.2     │ │
│ └─────────────────────────┘ │
│ ┌─────────────────────────┐ │
│ │ [渐变块] 台式机      ›  │ │
│ │          100.66.0.3     │ │
│ └─────────────────────────┘ │
│                             │
│ ⌄ 离线设备 6                 │
│ ┌─────────────────────────┐ │
│ │ [灰块]   客厅电视    ›  │ │
│ └─────────────────────────┘ │
├─────────────────────────────┤
│  我的设备   远程协助   我的   │   ← 底部 Tab（桌面端变左侧栏）
└─────────────────────────────┘
```

- **筛选**：胶囊按钮点击后弹出菜单（全部设备 / 仅在线 / 仅离线 / 直连 / 中继）。
  当前筛选写在按钮文字上。筛选只影响**列表内容**，分组结构不变。
- **分组**：在线 / 离线两组，标题带计数，可折叠（折叠状态存本地，`sessionStorage`）。
- **设备行**：左侧 56px 渐变头像（在线时右上角绿色圆点），中间主标题 + 副标题
  （虚拟 IP · 链路状态），右侧箭头。整行可点 → 设备详情。
- **链路状态**：`直连`（绿）/ `中继`（蓝）/ `连接中`（橙）/ `未连接`（灰）。
  **「在线」与「链路」是两件事**，分开显示（沿用现有 `api/device.ts` 的规则）。
- **本机**：头像加一个「本机」角标；详情页展示本机信息，无改名 / 移除入口。
- **异常态**（保持现有语义，不合并）：
  - `conflict` → 顶部警示条
  - `server_connected === false` → 「未连接到会合服务器，正在重试」
  - `join_rejected` → 直接显示拒绝原因（提示重新登录）
  - `firewall.allowed === false` → 「入站 UDP 未放行，设备间只能走中继」+ 授权按钮
  - `offline` / `needs_admin` → 整页结果态 + 重试按钮（文案用用户语言，不暴露内部实现）

### 4.2 设备详情（`/devices/:id`）

- 顶部：大头像 + 设备名 + 「本机」标记 + 在线 / 链路标签。
- 信息区（键值行）：虚拟 IP、节点 ID、链路状态、在线状态。
- 本机额外：公网映射地址、虚拟网卡（网卡名 / 地址 / MTU）。
- 操作区：改名（行内输入）、移除（二次确认）。本机不提供。

> **实现时的调整**：设备列表页**不摆**改名 / 移除按钮 —— 参考稿的设备行是
> 「图片 + 名称 + 箭头」，每行下面挂一排按钮会把列表弄得很难看。
> 整行进详情页，改名与移除都在详情页做。

### 4.3 远程协助（`/assist`）

远程协助 = **连到账号里的另一台设备**。两段内容：

**（一）直连地址（所有平台都有）**

meshlink 的核心用法就是「每台设备一个固定虚拟 IP」：从本机可以直接连对端的
`100.66.x.x`。所以这一段列出在线对端的虚拟 IP，配上远程桌面 / SSH / VNC 的常用端口，
一键复制出 `100.66.0.2:3389` 这种地址，粘到远程桌面客户端里就能连。

```
┌─────────────────────────────┐
│ 远程协助                     │
├─────────────────────────────┤
│ 直连地址                     │
│ ┌─────────────────────────┐ │
│ │ [渐变块] 笔记本         │ │
│ │ 100.66.0.2              │ │
│ │ 远程桌面 3389  SSH 22   │ │
│ │              [复制]     │ │
│ └─────────────────────────┘ │
├─────────────────────────────┤
│ 端口转发          [+ 新建]   │  ← 仅桌面端
└─────────────────────────────┘
```

- 端口快捷项：远程桌面 `3389`、SSH `22`、VNC `5900`（点一下就复制 `虚拟IP:端口`）。
- 离线设备不列（连不上）。
- 复制走 `navigator.clipboard`，失败时降级为选中文本并提示。

**（二）端口转发（仅桌面端）**

把**本机**的一个 TCP 端口，经 P2P 链路搬到**对端那台机器**上的目标地址
（把对端的服务暴露给网外 / 局域网的其他机器）。

```
┌─────────────────────────────┐
│ 端口转发              [+ 新建]│
│ ┌─────────────────────────┐ │
│ │ 0.0.0.0:3390  →  笔记本 │ │
│ │ 连接 127.0.0.1:3390     │ │
│ │ 目标 127.0.0.1:3389     │ │
│ └─────────────────────────┘ │
└─────────────────────────────┘
```

- **列表**：每条规则 = 监听地址 → 目标设备（用 `peer` 节点 ID 映射成设备别名）→ 目标地址；
  额外显示**连接地址**（`127.0.0.1:<端口>`，即用户该往哪儿填），带复制；右侧删除。
- **监听默认** `0.0.0.0:3390`（局域网内别的机器也能连），目标默认 `127.0.0.1:3389`。
- **目标设备下拉**：列出全部对端，**离线的置灰并标「离线」**（守护进程允许先建规则、
  等对端连上来；但用户得知道哪条现在不通）。
- **约束**：`listen` / `target` 必须是 `ip:port`（Rust 侧是 `SocketAddr`）。
  表单提交前校验，格式错就地提示，不发请求。
  **端口 0 也要拦**：那意思是「让系统随机挑一个」，而守护进程把**请求的**地址
  存进转发表 —— 用户根本不知道连哪个端口，这种规则建了也连不上。
  前端（`api/forward.ts`）与 Rust（`commands.rs` 的 `parse_addr`）两边都拦。
- **规则存在守护进程内存里**，守护进程重启 / 退出登录后会清空 —— 界面上明确写出来。
- **平台不支持时**：安卓端不显示这一段（详见 §7.3）。

### 4.4 我的（`/me`）

- 账号卡：账号名、设备名、本机虚拟 IP、节点 ID。
- 网络状态卡：本机到会合服务器的状态、防火墙入站放行状态（未放行时给「授权放行」按钮）。
- 操作：退出登录、切换账号。
- 关于：版本号。

### 4.5 登录 / 注册（`/login`）

- 品牌区（logo + 名称 + 一句话说明）+ 登录 / 注册分段控件。
- 字段：账号、密码、设备名（可选，留空自动命名）。
- 「自建服务器」折叠在表单下方（默认内置服务器）。
- 主按钮在底部固定（移动端），提交中显示 loading；错误就地显示在表单顶部。

---

## 5. 设计系统

### 5.1 Token（`styles/tokens.css`）

按「语义分组」重写，不再用 `--ml-space-1..6` 这种零散命名：

```
--ml-color-bg / surface / surface-sunken / border / border-strong
--ml-color-text / text-muted / text-subtle / text-inverse
--ml-color-primary / primary-hover / primary-press / primary-soft
--ml-color-success / warning / danger / info  (+ 各自的 -soft 背景)
--ml-radius-sm 10 / md 14 / lg 18 / pill 999
--ml-space-1 4 / 2 8 / 3 12 / 4 16 / 5 20 / 6 24 / 8 32
--ml-shadow-card / shadow-float / shadow-nav
--ml-font-sans / --ml-font-mono
--ml-size-title 28 / section 15 / item 16 / body 14 / caption 13
--ml-layout-tabbar 56 / rail 220 / content-max 1080
```

### 5.2 Naive UI 主题（`styles/theme.ts`）

覆盖值全部引用上面的 token（Naive 需要具体颜色，给 `var(...)` 字符串即可），
统一圆角到 14px、字号 14px、输入框高度 44px。深色模式不启用（`theme` 不传 darkTheme）。

### 5.3 图标（`components/AppIcon.vue`）

内联 SVG，24×24 网格、1.6px 描边、`currentColor`。需要的图标：

`devices` `monitor` `user` `chevron-right` `chevron-down` `chevron-up` `plus`
`trash` `edit` `check` `close` `shield` `logout` `swap` `refresh` `filter`
`link` `globe` `alert` `info` `arrow-left` `search` `copy` `power`

不引入 `@vicons/*` 或 `lucide-vue-next`：少一个依赖，包体更小，且图标数量可控。
图标是装饰性的，一律 `aria-hidden="true"`；纯图标按钮必须带 `aria-label`。

### 5.4 可访问性与交互底线

- 正文对比度 ≥ 4.5:1，次要文字 ≥ 4.5:1（灰底上的 `#667085` 约 4.9:1，通过）。
- 可点击目标 ≥ 44×44px（图标按钮给 40px 视觉 + 44px 命中区）。
- 键盘可达：Tab 顺序与视觉顺序一致，焦点环可见（`outline: 2px solid var(--ml-color-primary)`）。
- 分组折叠用 `aria-expanded`；折叠标题是 `<button>`。
- 所有异步操作有 loading 态；错误用 Naive 的 `useMessage` + 表单内就地提示。
- `prefers-reduced-motion: reduce` 时关闭过渡。

---

## 6. 响应式

移动优先，断点取参考图与常用值：

| 断点 | 布局 |
|---|---|
| < 640px | 单列设备列表；底部 Tab 栏；内容左右留白 16px；顶部栏高 56px |
| 640–1023px | 单列列表，卡片更宽；底部 Tab 栏 |
| ≥ 1024px | **左侧导航栏**（220px，图标 + 文字竖排）；内容区最大宽 1080px 居中；设备列表变**两列卡片**；顶部栏变成标题栏 |

导航栏用**同一个 `<nav>` 元素**在两种布局间切换（移动端 `position: fixed` 贴底，
桌面端进入 grid 的左侧列），避免两份 DOM 与两份无障碍标签。

---

## 7. 端口转发的契约扩展

后端守护进程的 NDJSON API **已经支持** `forward` / `forward_list` / `forward_remove`
（`crates/meshlink-daemon/src/app.rs`），缺的是 Tauri 命令层与前端桥接。

### 7.1 前端桥接（`packages/ui/src/bridge.ts`）

```ts
/** 列出所有端口转发规则。 */
listForwards(): Promise<Forward[]>
/** 加一条端口转发。 */
addForward(input: ForwardInput): Promise<void>
/** 删一条端口转发（按本地监听地址）。 */
removeForward(listen: string): Promise<void>
```

`Forward` / `ForwardInput` 类型已在 `api/types.ts` 里（`Forward` 已存在，补充 `ForwardInput`）。

### 7.2 桌面端（`apps/desktop/src-tauri/src/commands.rs`）

三个 `#[tauri::command]`：`list_forwards` / `add_forward` / `remove_forward`，
与 `login` / `rename_device` 一样**纯转发**给守护进程的 NDJSON API。
监听地址与目标地址在 Rust 侧用 `SocketAddr` 解析，解析失败回 `BridgeError::Api`。

### 7.3 安卓端（`apps/android/src-tauri/`）

安卓端**不做端口转发**。原因（已核实）：

- 安卓端没有守护进程，链路层跑在本进程里，没有转发表与监听器；
- 复用 `crates/meshlink-daemon/src/forward.rs` 的 `Forwarder` 需要把整个
  `meshlink-daemon` 拉进 APK（NDJSON 服务端、账号客户端、`clap` 全是无用模块），
  或者把 658 行的 `forward.rs` 搬进 `meshlink-core` 重构错误类型 —— 两者都超出
  「前端重构」的范围；
- 核实过：`meshlink-daemon` 目前**编译不过 Android/Linux/macOS**
  （`service.rs` 里的 `windows_service` 没有 `cfg(target_os = "windows")` 门禁），
  要接就得先改这个 crate。

安卓端的「远程协助」= §4.3 的**直连地址**那一段：列出在线对端的虚拟 IP，
一键复制 `100.66.0.2:3389`。这本来就是 meshlink 的核心用法，不依赖任何新后端能力。

**能力声明**：给 `Bridge` 加一个可选的能力字段，界面据此决定要不要显示端口转发：

```ts
export interface BridgeCapabilities {
  /** 当前平台是否支持端口转发。 */
  portForwarding: boolean
}

export interface Bridge {
  /** 平台能力（缺省视为全不支持）。 */
  capabilities?: BridgeCapabilities
  …
}
```

桌面端 `capabilities: { portForwarding: true }`；安卓端 `{ portForwarding: false }`。
不用新增错误码（`BridgeErrorKind` 是跨 crate 的联合类型，改它要动 core + 两个 Rust 错误枚举），
也不让三个 forward 方法变成可选（接口统一比类型 gymnastics 好）。

---

## 8. 状态管理

- `stores/mesh.ts`：**状态机保持不变**（`loading|offline|needs_admin|logged_out|online`）。
  新增只读派生：`onlineDevices` / `offlineDevices` / `deviceById(id)`。
  现有动作（登录、注册、登出、改名、移除、放行、防火墙）签名不变。
- `stores/forward.ts`（新）：端口转发规则列表 + `load` / `add` / `remove`，
  与账号状态解耦（只有登录后才加载）。

---

## 9. 文件结构

```
packages/ui/src/
├── App.vue                       # providers + AppShell
├── api/
│   ├── alias.ts  defaults.ts  device.ts  types.ts   # types.ts 补 ForwardInput
│   └── avatar.ts                 # 设备 ID → 渐变色（新增）
├── components/
│   ├── AppIcon.vue  AppShell.vue  AppNav.vue
│   ├── DeviceAvatar.vue  DeviceItem.vue  DeviceStatusTags.vue
│   ├── EmptyState.vue  SectionGroup.vue
│   └── __tests__/
├── pages/
│   ├── DevicesPage.vue  DeviceDetailPage.vue
│   ├── AssistPage.vue  ProfilePage.vue  LoginPage.vue
│   └── __tests__/
├── router/index.ts               # 新路由
├── stores/  mesh.ts  forward.ts
└── styles/  tokens.css  global.css  theme.ts
```

删除：`pages/NetworkPage.vue`、`pages/SetupPage.vue`、`components/DeviceCard.vue`。

---

## 10. 测试与验收

**单元测试（vitest，`packages/ui` + `apps/desktop`）**

- `stores/forward.ts`：加载 / 新增 / 删除 / 失败分支。
- `api/avatar.ts`：同一 `id` 永远同一色；不同 `id` 分散在色相空间。
- `api/device.ts`：保留现有规则测试（在线 vs 链路、路径字面量精确匹配）。
- 组件：`DeviceItem`（在线/离线/链路/本机）、`SectionGroup`（折叠 + aria）、
  `DeviceAvatar`（渐变稳定 + 角标）。
- 页面：`DevicesPage`（分组、筛选、折叠、空态、异常态）、
  `DeviceDetailPage`（信息展示 + 改名 + 移除）、
  `AssistPage`（规则列表 + 表单校验 + 删除）、
  `ProfilePage`（账号信息 + 防火墙授权 + 退出登录）、
  `LoginPage`（登录 / 注册切换 + 校验 + 提交）。
- 现有测试同步改写（旧的 `.ml-device` 断言不再适用）。

**静态检查**

```bash
pnpm -r test                       # 前端单测
pnpm build                         # 前端构建（vue-tsc + vite）
cargo test --workspace             # Rust 单测
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

**人工验收**

- 375px / 768px / 1280px 三档宽度下走一遍全部页面。
- 键盘 Tab 走一遍首页与远程协助页。
- 深色系统主题下不塌（浅色界面在深色环境下不刺眼）。

---

## 11. 风险与取舍

| 风险 | 处理 |
|---|---|
| 现有测试大面积改写 | 测试跟着界面一起重写；改写期间保持 `pnpm -r test` 可跑 |
| 安卓端 `Forwarder` 接线未实机验证 | **不做**：安卓端只做「直连地址」，端口转发用 `capabilities.portForwarding` 关掉 |
| Naive UI 默认观感与新设计冲突 | 关键视觉（卡片、列表、导航、头像）**自己写 CSS**，Naive 只留表单 / 弹窗 / 消息 |
| 大范围改路由导致深链失效 | 路由是 hash 路由，`/network` → `/devices` 会失效一次；内部无外链依赖，可接受 |
| 桌面端窗口尺寸 | 默认窗口改为 1180×780（桌面布局需要宽度），`tauri.conf.json` 同步 |

---

## 12. 备选方案（已否决）

1. **保留旧页面，只做皮肤翻新**：改动小，但底部导航、详情页、远程协助这些结构性问题解决不了。
2. **引入 Tailwind / UnoCSS**：写起来快，但与现有 Naive UI 体系并存在同一套代码里容易风格分裂，
   且要动构建链。否决。
3. **自研图标库替代内联 SVG**：图标少时内联 SVG 成本最低，且不用管 tree-shaking。否决。
4. **底部 Tab 换成侧边栏（移动端也用抽屉）**：参考稿明确是底部 Tab，且移动端底部栏可单手操作。否决。
5. **远程协助做成「空状态占位」**：用户已选定做端口转发；且后端确实已实现该能力。否决。

---

## 13. 实现时踩到的两件事

记在这里，因为它们不在设计里，但会咬人。

### 13.1 `#app` 里那层包裹元素会把 `height: 100%` 打断

Naive UI 的 provider 会在 `#app` 里插一层 `display: block` 的包裹元素，
它的**高度是 auto**。页面外壳的 `height: 100%` 就断在这儿：
外壳高度变成「按内容算」，页面一长，底部 Tab 栏就被顶到屏幕外。

解法（`styles/global.css`）：

```css
#app {
  display: grid;
  grid-template-rows: minmax(0, 1fr);
  grid-template-columns: minmax(0, 1fr);
}
```

那层包裹元素就成了网格项，被拉伸到满高，`height: 100%` 重新能解析。

### 13.3 CSS 变量改名会静默失效 —— 加一个守门测试

`var(--没定义的名字)` 在计算值阶段就是**无效值**（不是报错），
元素直接变透明 / 变没背景。token 改名时漏改引用处，测试照样全绿。

所以有了 `packages/ui/src/__tests__/tokens.spec.ts`：
它把 `packages/ui` 与两个 App 的源码里所有 `var(--ml-*)` 引用
与 `tokens.css` 里的定义对一遍，漏改立刻红。

它当场抓到了两个：`apps/desktop/src/styles/global.css` 里的 `--ml-bg`
（旧 token，重写后没了 → 桌面端整片画布变白），
以及 `DeviceDetailPage.vue` 里的 `--ml-size-lg`（从没定义过）。

### 13.4 Vue 会把「没传的布尔属性」强转成 `false`

组件里声明 `open?: boolean` 而父级没传时，`props.open` 是 `false` 而不是 `undefined` ——
于是 `props.open ?? 内置状态` 这种写法永远走不到内置状态。

解法：给这类属性显式写 `default: undefined`
（`withDefaults(..., { open: undefined })`），强转就不发生了。

另外：jsdom 里 `getComputedStyle` 对游离元素不准，`display: none` 的元素
`isVisible()` 照样报「可见」—— 测折叠状态要看**元素在不在 DOM 里**
（组件用 `v-if` 而不是 `v-show`），别信 `isVisible()`。
