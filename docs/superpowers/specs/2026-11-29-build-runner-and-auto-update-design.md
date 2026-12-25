# 公开构建仓库 + 跨平台自动更新 —— 设计

> **已废弃（2026-12-25）**：源码仓库已公开，构建与发版 workflow 已迁回主仓库 `.github/workflows/`，`xinggaoya/meshlink-build` 已删除；本文保留为历史设计记录。

日期：2026-11-29

## 1. 目标

两件事：

1. **把编译产物挪到公开仓库出**。meshlink 是私有仓库，GitHub 托管的 runner 对私有仓库消耗免费分钟（额度小），对公开仓库免费。所以另开一个**只装 workflow、不装源码**的公开仓库 `xinggaoya/meshlink-build`：它用只读令牌检出私有源码、编译、把二进制发成自己的 Release。源码一行都不进公开仓库。
2. **给桌面端 / 安卓端加自动更新**。用户在「我的」页能看到有新版本、下载完点一下就能装。不做严格签名：更新包是**普通安装包**（Windows NSIS / macOS dmg / Linux deb / Android APK），下载完由用户点「安装」，系统安装器接管。

## 2. 现状

| 东西 | 现在在哪 | 问题 |
|---|---|---|
| 质量门 CI | 私有仓库 `.github/workflows/ci.yml` | 私有仓库跑 Actions 要花分钟，三平台矩阵很贵 |
| 发版 | 私有仓库 `.github/workflows/release.yml` | 同上；安卓 APK 干脆不在这儿构建（CI 没 NDK），只留占位 |
| 安装包 | 本地 `pnpm tauri build` | 手工 |
| 版本号 | 散在 6 处（根 Cargo.toml、两个 src-tauri/Cargo.toml、三个 package.json） | `scripts/check-version.ps1` 盯着 |

参照物是同账号下的 `coda-build`：公开、无源码、workflow 用只读令牌检出私有仓库、产物发到公开仓库的 Release。

## 3. 方案

### 3.1 公开仓库 `xinggaoya/meshlink-build`

只有三个文件：

```
.github/workflows/ci.yml            质量门（从私有仓库检出源码后跑）
.github/workflows/build-release.yml 多平台编译 + 发版
README.md                          这个仓库是「构建」，不是「源码」
```

**触发**：`workflow_dispatch`（GitHub UI 手动跑）+ `repository_dispatch`（本地脚本发过来）+ `schedule`（cron 兜底）。

私有仓库里**不再留任何 workflow** —— 分钟一点不花。代价是 push 之后不会自动跑门禁，所以给本地脚本 `scripts/ci.ps1`（一键把当前 ref 的门禁发到公开仓库跑）。

**cron 的去重**：cron 每 3 小时跑一次，同一个提交不必跑两遍。用 Actions cache 当账本 —— key 是 `ci-verified-<私有仓库的 commit sha>`，命中就跳过。cache 不可变，重复 save 是空操作；被逐出（7 天没碰）最多是多跑一次，无害。

**checkout 私有源码**：`actions/checkout` 带 `repository: xinggaoya/meshlink` + `token: ${{ secrets.MESHLINK_SOURCE_TOKEN }}` + `persist-credentials: false`。**只读**令牌：公开仓库的日志是公开的，写权限的令牌一旦泄漏就等于公开仓库的写权限。

> 现在先放用户自己的 `gh` 令牌（`repo` 权限）。**发布前应换成 fine-grained PAT**：只对 `xinggaoya/meshlink` 授 `Contents: Read`。

### 3.2 编译矩阵

| 产物 | Runner | 怎么打 |
|---|---|---|
| Windows NSIS `.exe` | `windows-latest` | `cargo build --release -p meshlink-daemon` → `scripts/fetch-wintun.ps1` → `pnpm build` → `pnpm tauri build` |
| macOS `.dmg` + `.app` | `macos-latest` | 同上（不用 WinTun；utun 是系统自带的） |
| Linux `.deb` + `.AppImage` | `ubuntu-24.04` | 同上（要 `libwebkit2gtk-4.1-dev` 等） |
| Android `.apk`（arm64 + armv7） | `ubuntu-24.04` | 新增 `scripts/ci/build-android.sh`（Linux 版「手工模式」） |

安卓在 CI 里能编：GitHub 的 Ubuntu runner 镜像**自带 Android SDK 与 NDK**。做法照 `scripts/build-android.ps1` 的「手工模式」：`cargo build --target <triple>` → 把 `.so` 复制进 `gen/android/app/src/main/jniLibs/<abi>/` → `gradlew assembleUniversalRelease -x rustBuild*`（排除 tauri 的 rust 任务）。签名用调试证书（CI 里 `keytool` 现生成一个）—— 用户明确说了调试签名即可。

三个平台**各在各的 runner 上打**（Tauri 的打包器要本机工具链：macOS 的 codesign、Linux 的 linuxdeploy，交叉打不出来）。

### 3.3 发版流程

```
本地                                        公开仓库
────                                        ────────
scripts/publish-release.ps1
  ├─ check-version.ps1 核对 6 处版本号
  ├─ git tag v0.2.0 && git push origin v0.2.0
  └─ gh workflow run build-release.yml ───▶  ci 三平台 + 桌面三平台 + 安卓
        （等 run 结束）                          └─ 合并成一份 Release
                                                    ├─ 安装包（.exe/.dmg/.deb/.AppImage/.apk）
                                                    ├─ manifest.json  ← 版本清单
                                                    └─ SHA256SUMS
```

**产物清单 `manifest.json`**（Release 里的一个资产，固定文件名）：

```json
{
  "version": "0.2.0",
  "notes": "…",
  "published_at": "2026-11-29T12:00:00Z",
  "assets": {
    "windows-x86_64": { "file": "…", "url": "https://…", "sha256": "…", "size": 12345678 },
    "macos-aarch64":   { "file": "…", "url": "https://…", "sha256": "…", "size": 12345678 },
    "linux-x86_64":    { "file": "…", "url": "https://…", "sha256": "…", "size": 12345678 },
    "android-arm64":   { "file": "…", "url": "https://…", "sha256": "…", "size": 12345678 }
  }
}
```

客户端只读**一个固定 URL**：`https://github.com/xinggaoya/meshlink-build/releases/latest/download/manifest.json`。不用 GitHub API（有限流），也不用鉴权（公开仓库的 Release 资产匿名可下）。

### 3.4 自动更新

**不做 Tauri 官方的 `tauri-plugin-updater`**：它要求 minisign 签名 + 应用内嵌公钥，签名密钥还要单独保管。用户明确说了不做严格签名，所以自己写一个。

**放哪**：

| 层 | 文件 | 干什么 |
|---|---|---|
| 公共库 | `crates/meshlink-core/src/updater.rs` | 清单解析、版本比较、平台选择、下载 + sha256 校验（纯逻辑，两端共用） |
| 桌面端 | `apps/desktop/src-tauri/src/updater.rs` | Tauri 命令 + 各平台的「怎么装」 |
| 安卓端 | `apps/android/src-tauri/src/updater.rs` | Tauri 命令 + 交给 Kotlin 插件起系统安装器 |
| 安卓插件 | `apps/android/src-tauri/plugins/installer/` | 起 `ACTION_VIEW` intent（新增，照 `plugins/vpn` 的样子） |
| 界面层 | `packages/ui/src/stores/update.ts` 等 | 「检查更新 → 下载 → 安装」的状态机与卡片 |

**HTTP 客户端**：core 现在没有 HTTP 客户端（只有 axum 当服务端用）。加 `reqwest`（`default-features = false`，`rustls-tls` + `stream`）—— 用 webpki-roots 捆一份 Mozilla 根证书，Windows / macOS / Linux / Android 一致，不用碰系统证书库，也不用 OpenSSL。

**版本比较**：`0.2.0` 这种三段式，带 `beta` / `rc` 后缀；预发布版**不算**新版本（除非本机就是预发布）。纯函数，放 core，有单测。

**平台键**：`windows-x86_64` / `macos-aarch64` / `linux-x86_64` / `android-arm64`。清单里没有对应平台的资产 → 报「该平台暂无可用更新」，不报错。

**安装**（都是「下载完点一下，用户确认」）：

| 平台 | 动作 |
|---|---|
| Windows | 启动下载下来的 `.exe`（NSIS 安装器），用户在安装器里点下一步 |
| macOS | `open` 那个 `.dmg`，用户把 app 拖进「应用程序」 |
| Linux | `.deb` 交给 `xdg-open`（系统包管理器）；没有就退到 AppImage（加执行权限直接跑） |
| Android | `ACTION_VIEW` + `application/vnd.android.package-archive` 起系统安装器；需要 `REQUEST_INSTALL_PACKAGES` 权限，用户在系统界面点「安装」 |

安卓的 APK 用 `content://` 给（`FileProvider` 已经在 manifest 里了，只是 `file_paths.xml` 要加一条 `files-path`），API 24+ 不能用 `file://`。

**时机**：启动后延迟 30 秒静默查一次；有新版就静默下载；下载完在「我的」页出现「安装」入口。「我的」页另有「检查更新」按钮（手动全流程）。下载中显示进度。

**不做**：断点续传、灰度、静默安装、后台服务常驻检查。

### 3.5 界面层

`packages/ui` 的 `Bridge` 加三个**可选**方法（Web 控制台没有自更新能力 → 不实现，`capabilities.autoUpdate = false`）：

```ts
checkUpdate?(): Promise<UpdateInfo>
downloadUpdate?(): Promise<void>     // 进度走事件
installUpdate?(): Promise<void>
onUpdateProgress?(cb: (p: UpdateProgress) => void): Promise<Unlisten>
```

「我的」页加一张卡片：当前版本、`检查更新` 按钮、有新版时显示版本号 + 下载进度 + `安装` 按钮。

## 4. 不做

- 代码签名 / 公钥分发 / 强校验（用户明确不做）
- Windows 静默替换 exe（要重启、要处理正在运行的进程 —— 走安装器更省事）
- macOS 用 `app.tar.gz` 原地替换 bundle（要处理权限与正在运行的进程）
- 增量更新 / 差分包
- 灰度发布 / 分批推送
- Web 控制台的自更新（浏览器自己管）
- iOS

## 5. 约束

- 公开仓库**不放源码**：只 workflow + README。构建脚本留在私有仓库里（公开仓库的 workflow 检出源码后调它），避免两份脚本漂移。
- 公开仓库的 workflow **不接收 PR**：PR 的代码在公开仓库的日志里跑，还带着读私有源码的令牌 —— 不接受外部贡献。
- 版本清单里的每个文件都带 sha256：下载端会校验。
- 协议常量不动（ALPN、网段、端口）。

## 6. 风险

| 风险 | 处置 |
|---|---|
| 公开仓库的日志会打印私有源码的行（构建失败时） | 接受：公开发布前构建必须是干净的；这也是 coda-build 的既定代价 |
| 用的是用户自己的 `gh` 令牌（`repo` 权限）当只读令牌 | 先这样跑通，**发布前换成 fine-grained 只读 PAT** |
| 安卓 CI 构建依赖 runner 自带的 NDK 版本 | 锁定 NDK 版本号并在 workflow 里显式检查 |
| macOS 未签名 → 首次打开要右键「打开」 | 写进 Release 说明与更新提示 |
