# `src-tauri/resources/` 里该有什么

打包时 `bundle.resources` 会把**这个目录下的所有文件**装到
`$INSTDIR\resources\`（Windows 安装目录的 `resources` 子目录）。

必须有的两个文件：

| 文件 | 从哪来 | 干什么 |
| --- | --- | --- |
| `meshlinkd.exe` | `cargo build --release -p meshlink-daemon` 的产物 | 守护进程本体（特权都在它身上） |
| `wintun.dll` | `scripts/fetch-wintun.ps1`（或其它来源） | Windows 的 TUN 网卡驱动 |

这两个文件**不是本仓库的源码**，也不该手写进 git —— 它们由构建脚本复制进来：

```sh
node apps/desktop/scripts/prepare-resources.mjs
```

`apps/desktop/package.json` 的 `prebuild` 已经挂上了这一步，
所以 `pnpm build`（也就是 `pnpm tauri build` 的 `beforeBuildCommand`）会自动跑它。

**缺文件时脚本会直接失败**（非零退出码）并提示先跑：

```sh
cargo build --release -p meshlink-daemon
pwsh scripts/fetch-wintun.ps1
```

因为安装包里少了 `meshlinkd.exe` 的话，开机自启的计划任务照样能「创建成功」
（`schtasks` 不检查目标文件在不在），登录后启动失败 —— **开机自启静默失效**。

## 现在这个文件是干什么的

本仓库里还没有 `meshlinkd.exe` / `wintun.dll`（二进制不进 git），
所以放了这个占位说明文件：`bundle.resources` 用的是通配 `resources/*`，
**目录里一个文件都没有的话打包会直接失败**（`GlobPathNotFound`）。
等 `prepare-resources.mjs` 跑过之后，这个占位文件会被一起装进安装目录
（无害，但可以删掉）。
