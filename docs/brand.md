# 品牌：标识、名称与各平台标题

> 改名字 / 改标识前先看这里 —— 别的地方都从这份文档取，别各抄一份。

## 标识

**概念：中心枢纽。** 一个中心节点连着三台设备 —— 就是 meshlink 的核心用法
（每台设备一个固定虚拟 IP，设备两两可达）。

选它的唯一理由：**16px 下还认得出来**。另外三个候选（双环、三角、节点阵）
在小尺寸都会糊成一团 —— 对照表在 `assets/brand/preview.html`（用浏览器打开）。

```
        ●
        │
   ●────┼────●
        │
```

几何（512 画布）：

| 元素 | 坐标 | 半径 |
|---|---|---|
| 中心节点 | (256, 256) | 50 |
| 上节点 | (256, 138) | 36 |
| 左下节点 | (148, 332) | 36 |
| 右下节点 | (364, 332) | 36 |
| 连线 | 中心 → 三个节点 | 描边 24，圆头 |

### 三份源文件（几何相同）

| 文件 | 用途 |
|---|---|
| `assets/brand/meshlink-icon.svg` | 方形磁贴（蓝底白字）—— **所有平台图标的源** |
| `assets/brand/meshlink-mark.svg` | 单色白字 —— 安卓自适应图标的前景层 |
| `assets/brand/meshlink-monochrome.svg` | 单色黑字 —— 安卓 13+ 的主题图标层 |
| `packages/ui/src/components/BrandMark.vue` | 界面里用的内联 SVG（`glyph` / `tile` 两种形态） |

### 配色

| 用途 | 值 |
|---|---|
| 主色（磁贴渐变起） | `#3b7bff` |
| 主色（磁贴渐变止 / 安卓背景色） | `#1b47c4` |
| 界面主色（token `--ml-color-primary`） | `#2f6fed` |
| 主色的**文字变体**（token `--ml-color-primary-strong`，浅底上的文字用它） | `#2a63d8` |
| 磁贴上的图形 | `#ffffff` → `#dbe7ff` |

### 重新生成图标

```bash
# 桌面端（Windows / macOS / Linux 通用图标）
pnpm --filter meshlink-desktop exec tauri icon ../../assets/brand/meshlink-icon.svg

# 安卓端（自适应图标：纯色背景 + 前景图形 + 单色层）
pnpm --filter meshlink-android exec tauri icon ../../assets/brand/icon-manifest.json
```

`tauri icon` 会顺手生成 `icons/ios/` 与 `icons/android/` 两个目录 ——
本项目不发 iOS / 桌面端也不带安卓，**生成完记得删掉**。

安卓那边还要手工确认两处：

- `gen/android/app/src/main/res/values/ic_launcher_background.xml` —— 背景色
  （`tauri icon` 按清单里的 `bg_color` 生成）；
- `gen/android/app/src/main/res/drawable/ic_launcher_background.xml` 与
  `drawable/ic_launcher_foreground.xml` —— 矢量版（自适应图标用的是
  `@mipmap` 的 PNG 与 `@color`，这两个矢量是给别的场合留的）。

## 名称与标题

| 平台 | 出现在哪 | 值 | 在哪配 |
|---|---|---|---|
| 界面里 | 登录页、标题栏 | `MeshLink` | `packages/ui/src/brand.ts` 的 `BRAND_NAME` |
| 一句话说明 | 登录页 | `把设备连成一个网络` | 同上，`BRAND_TAGLINE` |
| 桌面窗口 | 任务栏 / 窗口标题 | `MeshLink` | `apps/desktop/src-tauri/tauri.conf.json` 的 `windows[].title` |
| 桌面安装包 | 开始菜单 / 卸载列表 | `MeshLink` | 同上，`productName` |
| 桌面托盘 | 悬停提示 | `MeshLink — 在线 · 100.66.0.2` | `apps/desktop/src-tauri/src/tray.rs` 的 `tooltip_for` |
| 安卓应用 | 图标下方 | `MeshLink` | `apps/android/src-tauri/gen/android/app/src/main/res/values/strings.xml` |
| 浏览器标签 | 开发时的标签页 | `MeshLink` | 两端各自的 `index.html` |

**产品名只有一个来源**：`packages/ui/src/brand.ts`。界面里不要写死字符串。

> `productName` 决定 exe 名与安装目录（`MeshLink.exe`、`C:\Program Files\MeshLink`）。
> 守护进程仍是 `meshlinkd.exe`（在 `resources/` 里），NSIS 钩子用的是
> `$INSTDIR`，改名不影响它们。

## 桌面端自定义标题栏

窗口没有系统装饰（`tauri.conf.json` 里 `decorations: false`），
标题栏由前端自己画：`apps/desktop/src/components/TitleBar.vue`。

```
┌────────────────────────────────────────────────┐
│ [标识] MeshLink                    ─  □  ✕      │
├────────────────────────────────────────────────┤
```

- 左边是标识 + 产品名，中间是**拖拽区**，右边是窗口按钮；
- `data-tauri-drag-region` 只加在**独立的两个元素**上（品牌区与空白区），
  **不加在按钮的祖先上** —— 否则点按钮会变成拖窗口；
- 关闭按钮悬停变 Windows 11 的红（`#c42b1c`）；
- **「关闭」是隐藏到托盘**（直接调 `hide()`），不是退出 ——
  退出走托盘菜单的「退出」。

### 权限文件（不改就点不动）

窗口按钮与拖拽区都要**权限**。Tauri v2 的 `core:window:default` **只给了只读的查询**
（`is-maximized` 之类），**不含** `minimize` / `toggle-maximize` / `close` / `hide` /
`start-dragging` —— 不显式加的话，按钮点了没反应、窗口也拖不动，而且**不报错**。

`apps/desktop/src-tauri/capabilities/default.json` 里必须有：

```json
"core:window:allow-minimize",
"core:window:allow-toggle-maximize",
"core:window:allow-close",
"core:window:allow-hide",
"core:window:allow-show",
"core:window:allow-start-dragging"
```

> 权限是**编译进二进制**的：改了 `capabilities/` 要重新编译才生效。

### 窗口尺寸

| 项 | 值 | 为什么 |
|---|---|---|
| 默认 | 1120 × 720 | 左侧栏 220 + 两列设备卡片刚好 |
| 最小 | 1024 × 640 | **不能更小** —— 1024 是布局断点，再窄就变成移动端的底部 Tab 栏了（桌面窗口长那样很怪） |

### 标题栏组件由**桌面端自己提供**

它要用 Tauri 的窗口 API，那些 API 只有具体平台才有：
`createApp(bridge, { titleBar: TitleBar })`。
界面层只负责把它渲染在内容区上面
（`packages/ui/src/App.vue` 的 `.ml-app` 网格：第一行标题栏，第二行内容）。
安卓端不传这个参数，第一行就是空的。

## 滚动条

内容区用 Naive UI 的 `n-scrollbar`（`packages/ui/src/components/AppShell.vue`），
不用系统自带的 —— Windows 那个又宽又灰，很难看。

- 触摸设备上 `trigger="none"`（那里本来就没地方放它）；
- Naive 的 `n-scrollbar` 底层仍是**原生滚动**（`overflow: scroll` + 隐藏原生条），
  所以触摸的惯性与穿透行为都不受影响。
