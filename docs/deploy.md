# 部署

三部分：**服务端**（会合 + 中继 + 虚拟 IP 分配）、**客户端**（桌面端 / 安卓端）、**验收**。

---

## 服务端

### 需要放行的 UDP 端口

| 用途 | 端口 | 能不能少 |
|---|---|---|
| 会合（rendezvous） | `7000`、`7002` | `7002` 是为了让客户端能向两个端口各注册一次，据此判断本机出口 NAT 是锥形还是对称 —— 少一个就退化成「只靠公共 STUN 画像」，国内常常拿不到样本 |
| 中继（relay） | `7001`、`7011`–`7017`（共 8 个） | 这 8 个是**固定端口组**：房间里节点两两成链路，**同一节点的不同链路必须用不同端口**（交换板按中继别名地址路由，共用一个就分不清谁是谁）。8 个端口够 8 台设备满 mesh |

另外要放行**一个 TCP 端口**：**账号 API**（默认 `8443`，HTTPS/TLS）。
设备靠它注册 / 登录、拿设备凭据与设备列表 —— 没有它就进不了组
（会合端口再通也不行，注册会被服务端以「房间里没有这个账号」拒掉）。

端口不够时的退化行为：服务端在分配时「退让」——同一节点的其它链路用过的端口不能重复，
实在不够就**这条链路没有中继兜底**（只能直连）。

云服务商的安全组要放行**同样的端口**（UDP，不是 TCP）。

### Docker 部署（推荐）

```bash
git clone https://github.com/xinggaoya/meshlink.git
cd meshlink
```

改 `docker-compose.yml` 里的两处，换成**你自己的公网 IP**：

```yaml
    command:
      - "--public"
      - "203.0.113.10:7001"      # 中继对外地址
      - "--public-ip"
      - "203.0.113.10"           # 本机公网 IP
```

```bash
docker compose up -d --build              # 构建并启动
docker compose logs -f meshlink-server   # 看日志
docker compose restart meshlink-server   # 改了参数后重启
```

要点：

* **用 host 网络**（`network_mode: host`），不用端口映射：UDP 的回程地址在 NAT 后面很容易被
  Docker 的 DNAT 改写，导致两端看到彼此的地址不对；host 网络直接用宿主机协议栈。
* `--public-ip` 要填**本机公网 IP**：会合端口监听在 `0.0.0.0` 上，客户端要用公网 IP 才能连；
  服务器也靠它告诉客户端「我还有哪些端口」——客户端拿这些端口做 NAT 画像。
* `--public` 的 IP 要和 `--public-ip` 一致：客户端用它连中继；
  填了就把中继 socket 绑在这个地址上，保证转发出去的包源地址一致。

**数据目录与虚拟 IP 持久化**：

```yaml
    volumes:
      - ./data:/var/lib/meshlink
```

虚拟 IP 表在 `/var/lib/meshlink/vip.json`，按 `(房间, 节点 ID)` 记录，**服务器重启后 IP 不变**。
bind mount 的目录属主是**宿主机**说了算：`./data` 要是 root 的，容器里的 `meshlink` 用户写不进去，
表就落不了盘（服务端照常跑，只是 IP 重启后会变，日志里会打出路径 + 原因 + errno）。
修法：在宿主机上把 `./data` 的属主改成容器里 `meshlink` 用户的 uid。

### 更新服务端（一键）

```bash
# 交互式问密码 → 备份账号数据 → 上传源码 → 重建镜像 → 重启 → 自检
python scripts/deploy-server.py --host 203.0.113.10
```

连接信息也可以用环境变量给：`MESHLINK_DEPLOY_HOST`（服务器地址，必填）、
`MESHLINK_DEPLOY_USER`（登录用户，默认 `root`）、`MESHLINK_DEPLOY_PASSWORD`
（口令，不给就交互式输入）、`MESHLINK_DEPLOY_DATA_DIR`（数据目录覆盖）。

**它做了什么**（`scripts/deploy-server.py`）：

1. 备份账号数据与 TLS 到 `<数据目录>/backup/`；
2. **只上传服务端要用的文件**（`Cargo.toml` / `Cargo.lock` / `crates/**` /
   `Dockerfile` / `docker-compose.yml`）—— 镜像的 Dockerfile 只 COPY 这几样，
   传整个仓库既慢又会踩到只读目录；
3. 在服务器上**重建 Docker 镜像**（镜像里用 `rust:1-slim` 编译，
   **不依赖主机上的 Rust 工具链**）并按原参数重启容器；
4. 自检：日志里没有 panic、端口在听、账号 API 正常应答。

> **数据目录在哪儿**（2026-11-26 实测确认）：容器把 `/var/lib/meshlink`
> 挂在 **`/opt/meshlink-server/src/data`**（源码树里）——
> 备份与卷挂载都按这个路径来（`MESHLINK_DEPLOY_DATA_DIR` 可覆盖）。
>
> **协议版本要一起升**：会合协议 v5 之后，服务端会**丢弃** v3/v4 的注册报文
> （日志里刷「收到旧版注册报文」）。升级服务端后**旧客户端必须换新版本**，
> 否则它们会一直连不上。

### systemd 备用路径（不用 Docker）

仓库里有现成的一键脚本（Linux，需要 root）：

```bash
sudo ./scripts/deploy-server.sh \
    --listen 0.0.0.0:7000,0.0.0.0:7002 \
    --relay 0.0.0.0:7001,0.0.0.0:7011,0.0.0.0:7012,0.0.0.0:7013,0.0.0.0:7014,0.0.0.0:7015,0.0.0.0:7016,0.0.0.0:7017 \
    --public 203.0.113.10:7001 \
    --public-ip 203.0.113.10 \
    --data-dir /var/lib/meshlink
```

它做六件事：装工具链 → 编译 → 安装到 `/opt/meshlink-server` → 写并启用 systemd 单元 →
逐个端口放行防火墙 → 自检端口是不是真的在听。

单元文件模板在 `scripts/meshlink-server.service`：

```ini
[Service]
Type=simple
ExecStart=/opt/meshlink-server/meshlink-server --listen 0.0.0.0:7000,0.0.0.0:7002 --relay 0.0.0.0:7001,0.0.0.0:7011,... --public 203.0.113.10:7001 --public-ip 203.0.113.10 --data-dir /var/lib/meshlink
Restart=always
RestartSec=3
StateDirectory=meshlink
```

手工装的话：

```bash
sudo install -d -m 0755 /opt/meshlink-server /var/lib/meshlink
sudo install -m 0755 target/release/meshlink-server /opt/meshlink-server/
sudo install -m 0644 scripts/meshlink-server.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now meshlink-server
sudo ss -uln | grep -E '7000|7001|7002|701[1-7]'      # 自检端口
```

防火墙（1Panel 环境默认 DROP 所有 UDP，必须显式放行）：

```bash
sudo ./scripts/open-firewall.sh 7000 7001 7002 7011 7012 7013 7014 7015 7016 7017
```

`scripts/open-firewall.sh` 往 `1PANEL_BASIC` 链里逐个端口插 ACCEPT 规则（幂等）；
配套的 `scripts/meshlink-firewall.timer` 会定时补回（1Panel 面板改防火墙时可能冲掉规则）。

---

## 桌面端

### 权限模型

**特权全在守护进程 `meshlinkd` 里，界面永远不提权**（WebView 跑在管理员下是反目标）：

| 谁 | 做什么 | 需要管理员吗 |
|---|---|---|
| 桌面端 | 连 `127.0.0.1:47832` 的本地 API、转发命令、展示事件 | 否 |
| `meshlinkd` | 建虚拟网卡、加路由、放防火墙、打洞开 socket | **是** |

### Windows

**安装**：用 Tauri 的安装包（`pnpm tauri build` 的产物，在 `apps/desktop/src-tauri/target/release/bundle/`）。
安装应当以**管理员权限**运行：安装包会把守护进程装成「**开机自启的 Windows 服务**」——
NSIS 钩子（`apps/desktop/src-tauri/windows/hooks.nsh`）在安装收尾时执行
`sc.exe create meshlinkd binPath= "<安装目录>\resources\meshlinkd.exe run" start= auto ...`。
`tauri.conf.json` 的 `bundle.windows.nsis.installerHooks` 指向那个钩子文件。

> **为什么是服务、不是计划任务**（2026-11-24 真机踩坑）：
> `schtasks /Create /TR "C:\Program Files\...\meshlinkd.exe run"` 会把**带空格的路径拆开**
> （`/TR` 里的引号被吃掉）→ 任务能建成功、永远启动失败，
> 界面只显示「守护进程在 5 秒内没有起来」，看不出真实原因。
> 服务的 ImagePath 由守护进程自己拼并加引号，没有这个问题。
>
> 服务以 **LocalSystem** 身份跑 → 建虚拟网卡、加路由、改防火墙都不需要提权。

> **装之前先确认包里有这两个文件**：`resources\meshlinkd.exe` 与 `resources\wintun.dll`
> （钩子里的服务指向 `$INSTDIR\resources\meshlinkd.exe`；`bundle.resources` 只收 `resources/*`）。
> 打包前跑一次准备脚本把它们复制进去：
>
> ```bash
> pwsh scripts/fetch-wintun.ps1                      # target/release/wintun.dll
> node apps/desktop/scripts/prepare-resources.mjs     # 编译守护进程 + 两个都复制进 src-tauri/resources/
> ```
>
> **守护进程不用手动编**：准备脚本自己会跑 `cargo build --release -p meshlink-daemon`
> （增量，源码没动时几乎不花时间），编完再拷进 `resources/`，
> 并校验二进制不比源码旧 —— **旧了就直接拒绝打包**。
>
> > **为什么必须这样**（2026-12-01 真机踩坑）：以前这个脚本只**拷贝** `target/release/`
> > 里已有的二进制，不检查新鲜度。于是「忘了先 `cargo build --release`」
> > 就会打出一个**带着旧守护进程**的安装包，而且**不报错**：
> > 前端调的是新接口，旧守护进程回「不认识这个方法」，
> > 串流会话报 `unknown variant 'desktop_session_open'` ——
> > 报错长得像「后端没实现」，极难往「打包时用了旧二进制」上想。
>
> **当前状态**：这一步在代码里做完了，但**这条流水线没有验证过真机安装** ——
> 装完能不能开机自启，只能在真机上验（打 tag 出包 → 装 → 重启看服务起没起）。

**开机自启的原理**：把 `meshlinkd` 装成 Windows 服务（`start= auto`），
登录前就起来（服务不依赖用户登录）。

* 服务名：`meshlinkd`；命令：`meshlinkd.exe service run`（服务的入口子命令）。
* 桌面端需要守护进程时用 `sc.exe start meshlinkd` 叫醒它 ——
  服务以 SYSTEM 身份运行，不需要提权、也不会弹 UAC；
  桌面端的判断逻辑（`apps/desktop/src-tauri/src/daemon.rs`）：
  连不上 API → 查服务在不在 → 在就 `sc start` 并最多等 5 秒；
  不在就按「是不是管理员」返回 `needs_admin` 或 `daemon_down`。
* 手工装（非管理员）的话，服务没装上，要自己跑一次管理员终端里的
  `meshlinkd service install`；装完重新以管理员身份装一次即可。
* 服务相关的命令：`meshlinkd service install|uninstall|start|stop|restart|status`。

**自动更新（Windows）**：桌面端下载完新版安装包后，**用 `runas` 提权启动**它
（`ShellExecuteEx` + `runas`，见 `apps/desktop/src-tauri/src/elevate.rs`），系统会弹 UAC 同意框。

> **为什么必须提权**（2026-12-01 真机踩坑）：
> 安装包按 `bundle.windows.nsis.installMode = "perMachine"` 打，
> Tauri 的 NSIS 模板在 perMachine 下写 `RequestExecutionLevel admin`
> → 安装包清单里是 **`requireAdministrator`**。
> 桌面端是**普通用户进程**（权限模型：界面永远不提权），
> 用 `CreateProcess`（`std::process::Command`）直接启动这种 exe，
> Windows 会返回 `ERROR_ELEVATION_REQUIRED`（**740**，「请求的操作需要提升」）。
>
> 用户在 UAC 上点「否」不算故障，界面回「已取消安装」；
> 安装器起来后，NSIS 会用 Restart Manager 检出**正在运行的桌面端**并提示先关掉它
> （否则 `meshlink-desktop.exe` 被占着，新版本装不进去）。

**自动更新（macOS / Linux）**：各平台的产物形态不一样，`apps/desktop/src-tauri/src/install.rs` 里分开处理。

| 平台 | 产物 | 装法 |
|---|---|---|
| macOS | `.dmg` | `open` 挂载镜像，用户把 app 拖进「应用程序」（Finder 会问要不要退出正在运行的 MeshLink） |
| Linux | `.deb` | 找系统里**真有**的安装器：`gdebi` / `gnome-software` → `xdg-open` → `pkexec apt install` |
| Linux | `.AppImage` | **覆盖当前运行的那个文件**（`$APPIMAGE`），重开应用后生效 |

> **AppImage 不能直接跑下载的那份**（2026-12-01 修）：AppImage 就是应用本体，
> 直接跑等于起了第二个实例，单例插件让它立刻退出 —— 看起来「点了没反应」。
> 正确做法是写同目录的临时文件再 `rename` 覆盖正在跑的那个（原子替换，不会留半个文件）。

**WinTun 驱动**：见本文档末尾的 [WinTun 驱动（Windows）](#wintun-驱动windows)。
`wintun.dll` 要和 `meshlinkd.exe` 放在同一目录（安装包的 `resources\` 下）。

### Linux

* 守护进程用 systemd 跑，需要 root 或 `CAP_NET_ADMIN`（建 `/dev/net/tun`、加路由都要）：
  `AmbientCapabilities=CAP_NET_ADMIN`（或直接 `User=root`），并保证 `/dev/net/tun` 可用。
  **仓库里已经有现成的客户端 systemd 单元**：`packaging/linux/meshlinkd.service`
  （`scripts/meshlink-server.service` 是服务端的）。
  装法：最省事是装桌面端的 `.deb`（`postinst` 自动装 `/usr/bin/meshlinkd`、systemd 单元、
   建组并开机自启，见下面「桌面端的安装包」）；也可以跑 `packaging/linux/install.sh`
   （自动写单元 + enable + join），或者手工装：
  ```bash
  sudo install -m 0644 packaging/linux/meshlinkd.service /etc/systemd/system/meshlinkd.service
  sudo systemctl daemon-reload && sudo systemctl enable --now meshlinkd
  ```
  单元的用法与踩过的坑都写在 `packaging/README.md` 与单元文件的头部注释里。
* 桌面端的会话（图形界面）**不提权**：它只连本机 API。
* 数据目录：提权是 `/var/lib/meshlink`，未提权是 `~/.local/share/meshlink`
  （`crates/meshlink-core/src/api/paths.rs` 里的平台规则）。
* **入站防火墙放行已经做了**（2026-11-26）：core 会自动探测 ufw / firewalld / iptables，
  闭环「查 → 加 → 再查」，加的规则带 `meshlink-*` 注释（好认、好删）。
  探不到任何一种（容器里常见）就跳过，只记一条日志。
* 服务托管已做（systemd）：`meshlinkd service install|uninstall|start|stop|restart|status`
  与 Windows / macOS 语义一致（`crates/meshlink-daemon/src/service/linux.rs`）。

### macOS

* 守护进程做成 **root 的 LaunchDaemon**（`/Library/LaunchDaemons/cn.meshlink.daemon.plist`，
  模板在 `packaging/macos/cn.meshlink.daemon.plist`；装法是 `packaging/macos/install.sh`），
  界面是普通用户的 LaunchAgent 或直接跑。
* macOS 上 TUN 是 `utun`（**系统分配名字**：`utun0`、`utun1`…，自己传的 `name` 只当日志用），
  建 utun socket 需要 root。
* **免 root（NetworkExtension / `utun` 用户态）还没做** —— 现在必须 root。
* 服务托管已做（LaunchDaemon）：`meshlinkd service install|uninstall|start|stop|restart|status`
  与 Linux / Windows 语义一致（`crates/meshlink-daemon/src/service/macos.rs`）。

### Web 控制台（三个平台都有）

守护进程可以顺带起一个**浏览器界面** —— 无桌面的机器（NAS）也有界面用：

```bash
# 开发时：手动起
cargo build --release -p meshlink-daemon
pnpm build:web                       # 产出 apps/web/dist
./target/release/meshlinkd run --web --web-root apps/web/dist

# 装成服务之后：用 packaging/*/install.sh 装的单元里已经带了 --web
#（`meshlinkd service install` 只管服务本身，不会自动加 --web —— 要手工写进 ExecStart）
meshlink --data-dir /var/lib/meshlink web url
# → http://127.0.0.1:47831/?token=…
```

| 项 | 值 |
|---|---|
| 监听地址 | `127.0.0.1:47831`（**默认只监听回环**） |
| 令牌 | 跟本地 API 同一枚（数据目录下的 `api-token`） |
| 静态资源 | Linux `/usr/share/meshlink/web`、macOS `/usr/local/share/meshlink/web` |
| 前端源码 | `apps/web`（与桌面端共用 `@meshlink/ui`） |

* **接口**：`POST /api`（body 是 `api::Request`，回的是 `api::Response`）与
  `GET /api/events`（SSE，事件格式与 NDJSON **逐字一致**）——
  实现见 `crates/meshlink-core/src/api/web.rs`。
* **令牌在 URL 里**：浏览器的 `EventSource` 不能带自定义头，事件流只能走查询参数。
  前端取完就把地址栏里的令牌抹掉（存 sessionStorage）。
  **别在共享机器上开着它** —— 令牌 = 本机的控制权。
* 打包安装时 `packaging/linux/install.sh` / `packaging/macos/install.sh` 会
  自动把 `apps/web/dist` 装到上面那张表里的位置（找不到就跳过，只装守护进程）。

### 桌面端的安装包（三个平台）

| 平台 | 产物 | 打包配置 |
|---|---|---|
| Windows | NSIS 安装包（**装的时候会把守护进程装成开机自启的服务**） | `apps/desktop/src-tauri/tauri.windows.conf.json` |
| macOS | `.dmg` 与 `.app`（**未签名**：首次打开要右键 → 打开；守护进程要另装） | `apps/desktop/src-tauri/tauri.macos.conf.json` |
| Linux | `.deb`（**装的时候会把守护进程装成 systemd 服务**）与 AppImage（**不装服务**，要先有守护进程） | `apps/desktop/src-tauri/tauri.linux.conf.json` |

Tauri v2 会把**平台专属**的配置合并进 `tauri.conf.json`（RFC 7396），
所以三个平台各打各的，不用改主配置。

**Linux 的 deb 现在自带服务安装**（2026-11-30）：`tauri.linux.conf.json` 的
`bundle.linux.deb.files` 把 `resources/meshlinkd` 装到 `/usr/bin/meshlinkd`，
把 `packaging/linux/meshlinkd.service` 装到 `/lib/systemd/system/meshlinkd.service`；
`bundle.linux.deb.postInstallScript` / `preRemoveScript` / `postRemoveScript`
分别引用 `packaging/linux/deb/` 下的维护者脚本。`postinst` 会建 `meshlink` 组、
`daemon-reload` + `enable` + `restart`，并等令牌生成后跑一次 `meshlinkd mirror`。
装完 `systemctl is-enabled meshlinkd` 是 `enabled`、`systemctl is-active meshlinkd`
是 `active`，桌面端第一次打开就能连上。

```bash
sudo apt install ./apps/desktop/src-tauri/target/release/bundle/deb/MeshLink_<版本>_amd64.deb
```

**AppImage 仍然只是「界面 + 便携运行」**：它没有安装器，不会建组、不会写 systemd 单元，
也不会把守护进程装到 `/usr/bin`。用 AppImage 之前先装一次 deb（或跑
`packaging/linux/install.sh`）。macOS 的 dmg 同理，守护进程要按 `packaging/macos/install.sh`
单独装。

**Linux 上构建桌面端要先装系统依赖**（Tauri 的 WebView 用它，CI 的 `desktop-linux` job 也是这么装的）：

```bash
sudo apt-get install -y libwebkit2gtk-4.1-dev libssl-dev librsvg2-dev   patchelf libayatana-appindicator3-dev
pnpm install && pnpm build && pnpm tauri build      # 产出 deb 与 AppImage
```

macOS 的 WebView 是系统自带的，不需要额外依赖：`pnpm install && pnpm build && pnpm tauri build`。

> **桌面端在三个平台都能叫醒守护进程**（2026-11-27）：
> `apps/desktop/src-tauri/src/daemon.rs` 的 `service_exists` / `start_service`
> 现在有 Linux（`systemctl`）与 macOS（`launchctl`）的实现。
> **Linux 的 deb 会替你装好服务**（见上）；AppImage 与 macOS 的包不会，
> 要**先按上面的 systemd / launchd 装好守护进程**，桌面端才连得上。
>
> 打包要带的二进制按平台不同：Windows 要 `meshlinkd.exe` + `wintun.dll` + WinTun 的官方许可；
> macOS / Linux 只要 `meshlinkd`（那边的虚拟网卡是系统自带的 utun / `/dev/net/tun`）。
> Linux 的 `prepare-resources.mjs` 仍然会把它复制到 `src-tauri/resources/` 供 deb 的
> `files` 映射使用，但 `bundle.resources` 被覆盖成空数组 —— **deb 里只保留
> `/usr/bin/meshlinkd` 一份**，不在 `/usr/lib/MeshLink/resources/` 再重复放。
>
> **叫醒服务要权限**：Linux 的 system 单元与 macOS 的 system 域只对 root 开放，
> 桌面端是普通用户进程 —— 起不来时它会提示「需要管理员权限」并给出 `sudo systemctl start …`
> 的命令，而不是静默失败。真要用桌面端点启动就别指望免密，或者把守护进程交给开机自启。
>
> **可执行权限**：deb 的 `files` 映射会保留可执行位（`dpkg-deb -c` 里是 `-rwxr-xr-x`）；
> 手工复制 / AppImage 里跑不起来（`permission denied`）就 `chmod +x` 一下那个 `meshlinkd`。

---

## 安卓

安卓端是独立的 Tauri 工程（`apps/android/`），不进根 Cargo workspace，
和桌面端各自带前端构建与依赖。

### 一次性环境准备

| 东西 | 版本 | 装在哪 | 怎么装 |
|---|---|---|---|
| Android SDK | platform 37 / build-tools 36.0.0 / platform-tools | `%LOCALAPPDATA%\Android\Sdk` | Android Studio 的 SDK Manager |
| cmdline-tools | `commandlinetools-win-16111833_latest.zip` | `%LOCALAPPDATA%\Android\Sdk\cmdline-tools\latest` | 从 <https://dl.google.com/android/repository/> 下 `commandlinetools-win-*_latest.zip` 解压到 `cmdline-tools/latest` |
| NDK | 27.2.12479018（r27c） | `%LOCALAPPDATA%\Android\Sdk\ndk\27.2.12479018` | `sdkmanager --install "ndk/27.2.12479018"` |
| Rust target | `aarch64-linux-android`、`armv7-linux-androideabi`、`x86_64-linux-android` | rustup | `rustup target add aarch64-linux-android x86_64-linux-android armv7-linux-androideabi` |
| JDK | Android Studio 自带 JBR | `C:\Program Files\Android\Android Studio\jbr` | 设 `JAVA_HOME` 指过去 |

环境变量：

```text
ANDROID_HOME     = %LOCALAPPDATA%\Android\Sdk
ANDROID_SDK_ROOT = %LOCALAPPDATA%\Android\Sdk
NDK_HOME         = %LOCALAPPDATA%\Android\Sdk\ndk\27.2.12479018
JAVA_HOME        = C:\Program Files\Android\Android Studio\jbr
```

`scripts/build-android.ps1` 会自动把这几个变量设好并逐项校验，不用手工 export。

变量没设（或指的地方不对）时会自动扫常见安装位置，探测规则在 `scripts/android-env.ps1`：

| 要找的东西 | 探测顺序 |
|---|---|
| Android SDK | `ANDROID_HOME` → `ANDROID_SDK_ROOT` → `%LOCALAPPDATA%\Android\Sdk` → `%USERPROFILE%\Android\Sdk` → `%ProgramFiles%\Android\Sdk` → 各盘根目录下的 `Android\Sdk` → mise / scoop / chocolatey 装的位置 |
| NDK | `NDK_HOME` → `ANDROID_HOME\ndk\<最高版本>` → `ANDROID_HOME\ndk-bundle` → 独立装的 NDK |
| JDK | `JAVA_HOME` → Android Studio 自带 jbr → mise 装的 java → Temurin / Microsoft / Corretto / Zulu 等 → `PATH` 上的 java |

认目录不只看“在不在”，还要看里面有没有标志物（SDK 要有 `platform-tools` / `cmdline-tools` 之类，
NDK 要有 `source.properties`，JDK 要有 `bin\java.exe`），免得把空壳目录当成装好了。
真认不出来时，脚本会报错并列出探过的所有路径。

探测逻辑自带回归测试：

```bash
pwsh scripts/test-android-env.ps1
```

> 注意：新版 cmdline-tools 里 `sdkmanager` 已经被新的 `android` CLI 取代，
> 包名写法从 `ndk;27.2.12479018` 变成了 `ndk/27.2.12479018`。
> 两种写法都能装，只是报错信息不一样。

### 签名

默认就是调试证书（`scripts/build-android.ps1` 生成 / 复用）：
确保 `%USERPROFILE%\.android\debug.keystore` 存在（没有就用 keytool 生成一个），
再写一份 `gen/android/keystore.properties`（已在 .gitignore 里）：

```text
storeFile=C:\\Users\\<用户名>\\.android\\debug.keystore
password=android
keyAlias=androiddebugkey
```

`app/build.gradle.kts` 的 `signingConfigs` 读它；没有这份配置时 release 包是未签名的，装不上。

换成自己的正式证书：放一份自己的 `gen/android/keystore.properties`（`storeFile` / `password` /
`keyAlias` 三行，脚本不会覆盖已有的），或设 `TAURI_ANDROID_KEYSTORE_PATH`、
`TAURI_ANDROID_KEYSTORE_PASSWORD`、`TAURI_ANDROID_KEY_ALIAS` 三个环境变量。

### 构建

```bash
# 一条命令搞定：设环境变量 + 校验 + 打 release APK
# 默认：常见手机 ABI（arm64-v8a + armeabi-v7a），调试证书签名
pwsh scripts/build-android.ps1

# 四个 ABI（含模拟器的 x86_64 / x86）
pwsh scripts/build-android.ps1 -Target all

# 只给模拟器用的 x86_64
pwsh scripts/build-android.ps1 -Target x86_64

# 排障用：debug 包（未优化、带符号，四个 ABI 临时会到 800+ MB）
pwsh scripts/build-android.ps1 -Profile debug -Target all
```

等价的原始命令：

```bash
cd apps/android
pnpm exec tauri android build --apk --target aarch64 armv7
```

产物在 `apps/android/src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release.apk`
（约 30 MB；release profile 带 lto + strip）。

> **没开 Windows「开发者模式」**时，`tauri android build` 最后一步的符号链接会被系统拒绝
> （`Creation symbolic link is not allowed for this system`）。
> `scripts/build-android.ps1` 会自动走「手工模式」（`cargo build` 出 .so → 复制进 `jniLibs` → gradle 打包），
> 产物一样能用。开了开发者模式之后原始命令本身就能通。

### 装到模拟器 / 真机

```bash
adb install -r apps/android/src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release.apk
adb shell am start -n cn.meshlink.android/.MainActivity
adb logcat -s RustStdoutStderr MeshVpnPlugin MeshVpnService
```

本地模拟器（已装好的 AVD）：

```bash
emulator -avd Medium_Phone_API_37.0 -no-snapshot -gpu swiftshader_indirect
adb wait-for-device
# 用完记得关，否则一直占资源
adb emu kill
```

> AVD 的真实名字是 `Medium_Phone_API_37.0`（不是 `Medium_Phone`）。
> Git Bash 里 `HOME` 是 POSIX 路径，emulator 认不出，要设
> `ANDROID_AVD_HOME='C:\Users\<用户>\.android\avd'`。

### 安卓端验证清单

安卓的 VpnService 有几件事必须在真机（或模拟器）上确认：

| # | 检查 | 怎么做 | 期望 |
|---|---|---|---|
| 1 | 授权框会弹 | `adb logcat -s MeshVpnPlugin` | `vpn_prepare: 弹系统授权框` → `vpn_prepare 结果: 已授权` |
| 2 | 前台服务起来了 | `adb logcat -s MeshVpnService` | `前台服务已启动` |
| 3 | TUN 建成了 | 同上 | `TUN 已建立: addr=100.66.0.2/16 mtu=1420 fd=…` |
| 4 | 系统里多了虚拟网卡 | `adb shell ip addr show tun0` | `inet 100.66.0.2/16` |
| 5 | fd 归 Rust 管 | `adb logcat -s RustStdoutStderr` | `[selftest] vpn_establish: 拿到 TUN fd = …` |
| 6 | UDP socket 被 protect 了 | 同上 | `[selftest] protect: 成功 (tun fd=…)` |
| 7 | 没崩溃 | `adb logcat` | 没有 `FATAL EXCEPTION` |
| 8 | **组网通了**（真机或跨设备） | 见下 | 设备列表里能看到对端，链路是「直连」 |

第 8 条**必须在真机或两台设备之间验**：模拟器全在同一 NAT 后面，打洞路径测不出来。

> **当前状态**：VpnService 插件通了（第 1–7 条），**内嵌守护逻辑也做了** ——
> `apps/android/src-tauri/src/state.rs` 里跑着 `link::Manager` + `mesh::Mesh`，
> 用 `TunIo::from_fd` 接管 VpnService 给的 fd，并用自己的 UDP socket 调 `protect()`。
> 所以第 8 条（组网通了）在代码上是通的，但**要在真机 / 两台设备之间验**
> （模拟器全在同一 NAT 后面，测不出打洞路径）。

### VpnService 说明

* 安卓系统只允许一个 VPN；接入前要在界面上明示。
* 授权框由系统的 `VpnService.prepare()` 弹，用户同意后才会建 TUN。
* 拿到 fd 后由 Rust（tun-rs）接管；meshlink 自己的 UDP socket 必须调
  `VpnService.protect(fd)`，否则包会被自己的虚拟网卡绕回来。
* 详见 `apps/android/src-tauri/plugins/vpn/`。

---

## 发版（构建仓库）

本仓库没有 `.github/workflows`；质量门与产物构建都在构建仓库
[`xinggaoya/meshlink-build`](https://github.com/xinggaoya/meshlink-build)：
那边**只有 workflow、没有源码**（直接检出本仓库；公开仓库不需要额外令牌），
构建脚本仍在本仓库的 `scripts/ci/**` 里（检出来之后调它 —— 两份脚本会漂移）。

### 发一个版本

```powershell
# 1. 把版本号改成同一个（散在 6 处：根 Cargo.toml、两个 src-tauri/Cargo.toml、
#    三个 package.json），脚本会核对：
pwsh scripts/check-version.ps1

# 2. 发版：核对版本号 → 打 tag → 让公开仓库出包 → 等结果
pwsh scripts/publish-release.ps1
```

产物（Windows NSIS / macOS dmg / Linux deb + AppImage / 安卓 APK）与版本清单
`manifest.json` 都发在**公开仓库的 Release** 里：
`https://github.com/xinggaoya/meshlink-build/releases/tag/v<版本号>`。

### 跑一遍质量门

```powershell
pwsh scripts/ci.ps1            # 验当前分支
pwsh scripts/ci.ps1 -Ref main  # 验某个 ref
```

### 自动更新

客户端启动后延迟 30 秒**静默**查一次版本（不弹窗），有新版就下载，
下载完在「我的」页给一个「安装」入口 —— **用户在系统安装器里点下一步**。

* 版本清单的固定地址：
  `https://github.com/xinggaoya/meshlink-build/releases/latest/download/manifest.json`
  （公开仓库的资产匿名可下；不用 GitHub API —— 它有限流）。
* 校验只做 **sha256**（清单里写着，下载端核对）；**不做代码签名**、
  **不做静默替换**。
* 平台键与客户端的 `updater::asset_key_for` 一一对应：
  `windows-x86_64` / `macos-aarch64` / `linux-x86_64` / `android-universal`。
* Linux 的 `.AppImage` 用另一个键（`linux-x86_64-appimage`）——
  一个键只能指向一个文件；自动更新走的是 `.deb`。

> **两条要注意的**：① 安卓 APK 用**调试证书**签 —— 装不上正式签名的包，
> 将来换正式证书时用户得先卸载；② ~~构建仓库的检出令牌~~ 已完成：源码仓库公开后
> 构建仓库直接检出，无需令牌（`MESHLINK_SOURCE_TOKEN` 已从构建仓库删除）。

---

## 真机验收清单

两台设备（都装好客户端、**登录同一个账号**、连同一个会合服务器）装完之后，按下面逐条对。

### 1. 看得见什么

```bash
# 在设备 A 上
meshlink status
```

```text
状态          已加入网络
账号          alice（甲）
登录          已登录
节点 ID       node.5321fc085cda8781
别名          甲
虚拟 IP       100.66.0.1
公网地址      203.0.113.55:41234
虚拟网卡      meshlink（100.66.0.1，MTU 1141）
会合服务器    203.0.113.55:7000
守护进程版本  0.1.0
```

```bash
meshlink devices
```

```text
别名        虚拟 IP     在线  链路
──────────  ──────────  ────  ────
甲（本机）  100.66.0.1  是    -
乙          100.66.0.2  是    直连
```

* 「虚拟 IP」两台机器**必须不同**，而且在同一个 `100.66.0.0/16` 网段里。
* 「链路」一栏显示**直连** = 打洞成功，数据不再经过服务器；显示**中继** = 打不通，
  但照样能用（只是流量绕服务器一圈）。
* 两台机器的「节点 ID」不能一样（ID 决定谁是主动方，也决定虚拟 IP）。

### 2. 怎么 ping

```bash
# Windows
ping 100.66.0.2
# Linux / macOS
ping -c 4 100.66.0.2
```

通了应该看到正常的往返时间（直连时一般是几毫秒到几十毫秒；走中继会明显高一截）。

### 3. 怎么用远程桌面

远程桌面走的是**虚拟 IP**（不是端口转发）：

```bash
# Windows
mstsc 100.66.0.2
# Linux
xfreerdp /v:100.66.0.2
```

对端机器上要有远程桌面服务在跑（Windows 专业版默认开；Linux 侧用 xrdp 之类）。

### 4. 常见故障

| 现象 | 多半是 | 怎么查 / 怎么修 |
|---|---|---|
| `ping` 不通，但设备列表里能看到对方 | **ICMP 被防火墙拦了** | Windows 上守护进程会放行 `100.66.0.0/16` 的 ICMP 回显（规则名 `meshlink-icmp`）；手工查：`netsh advfirewall firewall show rule name=meshlink-icmp`。没生效就手工加一条 inbound ICMPv4、remoteip=`100.66.0.0/16` 的允许规则 |
| `ping` 不通，设备列表里**看不到**对方 | 没会合上 / 账号不一致 / 会合端口没放行 | 先跑 `meshlink doctor`（逐项给结论）；确认两边的**账号**与服务端地址一致（同一个账号的设备才在一个组里）；服务端 `ss -uln` 里要有 7000、7002 |
| 打洞一直失败，链路永远是「中继」 | **中继端口没放行** | 服务端要放行 7001 + 7011–7017（UDP）；客户端侧看防火墙有没有拦**入站 UDP**（打洞全靠入站包，不是出站流量的回包） |
| 打洞一直失败，链路永远是「中继」（**Linux / macOS**，FnOS 这类 NAS 尤其常见） | **入站放行没做成**（守护进程**没提权**，或者自动探测不到系统的防火墙） | Linux 上守护进程要 root / `CAP_NET_ADMIN` 才能改 ufw / firewalld / iptables；macOS 上要 root 才能调 `socketfilterfw`。先看 `meshlink doctor` 的「防火墙」一项与 `journalctl -u meshlinkd`；自动放行失败时手工放行**入站 UDP**（nftables / ufw / pf），或先接受「一直走中继」 |
| 打洞一直失败，本机装了 Clash / sing-box 之类 | **代理 TUN 抢了默认路由** | 我们的探测包全从代理出去，对端一个都收不到。守护进程会把会合服务器 / 中继 / 对端公网地址用 `/32` 主机路由钉在物理网关上；日志里搜「加主机路由 … 失败」，报 `The requested operation requires elevation` 就是**没提权** |
| 守护进程起不来，说网卡创建失败 | 没管理员 | Windows 上建虚拟网卡要管理员（服务以 SYSTEM 身份跑，或用管理员终端起）；Linux 要 `CAP_NET_ADMIN` 或 root |
| 界面提示 `needs_admin` | 没装过带服务的安装包 | 以管理员身份装一次（安装包会把守护进程装成开机自启的 Windows 服务），见[桌面端 · Windows](#桌面端) |
| 界面提示「令牌不匹配」 | CLI 与守护进程用的不是同一个数据目录 | 客户端用 `find_api_token` 的顺序找令牌（先提权目录、再用户目录）；便携模式（`--data-dir`）下两边要指定**同一个**目录，或用 `--token-file` |
| 虚拟 IP 变了 | 服务端的 `vip.json` 没落盘 | 检查 `/var/lib/meshlink` 的属主（容器里是 `meshlink` 用户）；日志里会打「读虚拟 IP 表失败 … errno=…」 |

---

## WinTun 驱动（Windows）

Windows 上没有 `/dev/net/tun`，虚拟网卡要靠 **WinTun**
（<https://www.wintun.net/>，源码 <https://git.zx2c4.com/wintun/>）。
meshlink 用 `tun-rs` 这个 crate 调它。

### 怎么取驱动

```powershell
# 下载官方 zip、校验 sha256、把 wintun.dll 放到 target\debug\ 与 target\release\
pwsh scripts/fetch-wintun.ps1

# 然后（管理员）跑自检程序
cargo run --example tun_ping --features tun
```

`wintun.dll` 必须和**可执行文件放在一起**（发行时也是这么打包的）：
`tun-rs` 按路径加载它，`meshlink-core` 的 `TunIo` 会先找 exe 旁边那份，
再找当前工作目录那份。

驱动本身（`wintun.sys`）不用手工装：`WintunCreateAdapter` 会自动装上，
代价是建网卡那一步要**管理员**权限。

### 许可：能不能随本项目的二进制再分发？

**结论：能。** 但有条件，条件都写在下面，发行时必须照做。

WinTun 的**预编译二进制**不是开源许可，是一份单独的
「Prebuilt Binaries License」（在官方 zip 里的 `LICENSE.txt`）。
要点（原文摘录 + 中文说明）：

| 条款 | 原文要点 | 对我们的含义 |
|---|---|---|
| 定义 | "Software" means the precise contents of the "wintun.dll" files that are included in the .zip file that contains this document as downloaded from wintun.net/builds. | 只有**官方 zip 里那个原样的 `wintun.dll`** 才受这份许可罩着 |
| 2 授权 | "WireGuard LLC grants to you a non-exclusive and non-transferable right to use Software for lawful purposes…" | 授权是给使用者（非独占、不可转让）的，不是给我们再授权 |
| 3(a)(b) 禁止改 | "You must not: reverse engineer, decompile, disassemble, extract from, or otherwise modify the Software; modify or create derivative work based upon Software…" | **必须原样分发**。改了（包括改字节、重新签名）就废了，Authenticode 签名也会失效 |
| 3(c) 保留声明 | "remove any proprietary notices, labels, or copyrights from the Software" | 原样分发即满足；另外**随附官方 `LICENSE.txt`** |
| **3(d) 分发** | "resell, redistribute, lease, rent, transfer, sublicense, or otherwise transfer rights of the Software without the prior written consent of WireGuard LLC, **except insofar as the Software is distributed alongside other software that uses the Software only via the Permitted API**" | **关键条款**：可以再分发，但必须是「跟别的软件一起分发」，且那个软件**只通过 Permitted API 用它**（Permitted API = 官方 `wintun.h` 里的接口） |
| 3(e) 不得背书 | "use the name of WireGuard LLC, the WireGuard project, the Wintun project … to endorse or promote products" | 文档里只做**事实性描述**（"我们用 WinTun"），不能写成合作/背书 |
| 4/5 免责 | "THE SOFTWARE IS PROVIDED \"AS IS\" …" | 明确无担保、无责任 |

官方 README 也印证了这一点：
> "Source code is licensed under the GPLv2. **Prebuilt binaries from wintun.net
> are released under a more permissive license suitable for more forms of software
> contained inside of the .zip files distributed there.**"

也就是说：**源码是 GPLv2（我们没用），预编译二进制是另一份更宽松的许可，
专门就是给「塞进别的软件里一起分发」用的。** 本项目是 MIT，
不因为分发 `wintun.dll` 而被传染成 GPL。

我们用的是哪套 API？`tun-rs` 只调 `wintun.h` 里的公开接口：
`WintunCreateAdapter` / `WintunOpenAdapter` / `WintunCloseAdapter` /
`WintunStartSession` / `WintunEndSession` / `WintunGetAdapterLUID` /
`WintunReceivePacket` / `WintunReleaseReceivePacket` /
`WintunAllocateSendPacket` / `WintunSendPacket` / `WintunGetReadWaitEvent` /
`WintunSetLogger` / `WintunGetRunningDriverVersion` / `WintunDeleteDriver`。
全是 Permitted API，**符合 3(d) 的例外条件**。

### 发行时必须做的事

1. 把**原样的**官方 `wintun.dll`（x64 版）放进安装包 / 发布目录的 exe 旁边
   （桌面端是安装包的 `resources\` 目录，和 `meshlinkd.exe` 同级）。
2. **随附官方 `LICENSE.txt`**（`scripts/fetch-wintun.ps1` 把它放到每个 DLL 旁边，
   `apps/desktop/scripts/prepare-resources.mjs` 再把它复制进安装包的
   `resources\` 目录 —— **缺了这个文件，打包会直接失败**）。
3. 不要改这个 DLL 的任何一个字节（包括重新签名）。
4. 文档里只做事实性描述，不要用 WireGuard / Wintun 的名字给本项目背书。

不满足这几条的话，就**不要**把 DLL 打进安装包，改成「首次运行时下载」
（`scripts/fetch-wintun.ps1` 就是干这个的），或者换别的驱动实现。
