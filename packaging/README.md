# 打包与自启（Linux / macOS）

守护进程 `meshlinkd` 是**特权**的那一半（它持有虚拟网卡与链路），
所以它得有个「开机就起来、起来就是特权」的机制：

| 平台 | 机制 | 装在哪 |
|---|---|---|
| Linux | systemd 单元 | `/etc/systemd/system/meshlinkd.service`（脚本 / `service install`）或 `/lib/systemd/system/meshlinkd.service`（deb 包） |
| macOS | LaunchDaemon | `/Library/LaunchDaemons/cn.meshlink.daemon.plist` |

界面（桌面端 / Web 控制台）与 CLI 一律**不提权**：它们只连本机 API
（NDJSON `127.0.0.1:47832`，Web 控制台 HTTP `127.0.0.1:47831`）。

```
packaging/
├── linux/
│   ├── meshlinkd.service     systemd 单元模板（install.sh 会按实际路径改写它）
│   ├── install.sh            安装（提权 + 装二进制 + Web 资源 + 写单元 + 自启 + 登录）
│   └── uninstall.sh          卸载
└── macos/
    ├── cn.meshlink.daemon.plist   LaunchDaemon 模板
    ├── install.sh            安装（osascript 弹管理员密码）
    └── uninstall.sh          卸载
```

**三种入口**：

* **deb 安装包** = 桌面端用户最省事的一条：装包时 `postinst` 建组、装单元、开机自启、写令牌镜像，
  装完桌面端第一次打开就能连上（见下面「deb 安装包」）；
* **脚本** = 完整安装（二进制 + 单元/plist + Web 静态资源 + 登录账号 + 权限组）；
* **`meshlinkd service install`** = 只做服务管理（要 root；二进制默认复制到约定位置，
  `--no-copy` 则不复制）。普通用户用 `meshlink service …`，由守护进程代执行。

单元的模板**只有一份**（就是这个目录里的那两个文件）：Rust 侧用 `include_str!` 引它们，
所以改模板时不用同步改两处。

---

## Linux

### deb 安装包（桌面端用户走这条）

桌面端的 `.deb` 不只是装界面：它把守护进程和 systemd 单元一起装好，
装完**不需要**再手工跑 `install.sh`。

```bash
# 产出：apps/desktop/src-tauri/target/release/bundle/deb/MeshLink_<版本>_amd64.deb
pnpm tauri build --bundles deb

# 装（apt 会处理依赖；dpkg -i 也行，但缺依赖时要自己补）
sudo apt install ./MeshLink_<版本>_amd64.deb
```

包里的关键路径：

| 包内路径 | 干什么 |
|---|---|
| `/usr/bin/meshlink-desktop` | 桌面端本体 |
| `/usr/bin/meshlinkd` | 守护进程（和单元里的 `ExecStart` 对应） |
| `/lib/systemd/system/meshlinkd.service` | systemd 单元（`packaging/linux/meshlinkd.service` 原样装进去） |
| `/usr/lib/MeshLink/resources/` | 桌面端的其它资源（Linux 上不再重复放一份 `meshlinkd`） |

维护者脚本在 `packaging/linux/deb/`，由 `apps/desktop/src-tauri/tauri.linux.conf.json`
的 `bundle.linux.deb.postInstallScript` / `preRemoveScript` / `postRemoveScript` 引用：

* `postinst`：建 `meshlink` 组 → `daemon-reload` + `enable` + `restart` → 等令牌生成后
  跑一次 `meshlinkd mirror`（桌面端在自己的家目录里读令牌）；
* `prerm`：`remove` / `deconfigure` 时 `systemctl disable --now meshlinkd`；
  **`upgrade` 时不动服务**（新文件放好后由 `postinst` 的 `restart` 换过去）；
* `postrm`：`daemon-reload` + `reset-failed`；`purge` 时删 `/var/lib/meshlink` 与 `meshlink` 组。

> **服务起不来不会让安装失败**：没有 `/dev/net/tun`、容器里没有 systemd 时，
> 脚本只打警告，包仍然装好，用户能看到文件、能排障。
>
> **`/etc` 与 `/lib` 的单元**：deb 的单元在 `/lib`（归 dpkg 管）；
> `packaging/linux/install.sh` / `meshlinkd service install` 写 `/etc`（优先级更高）。
> 所以 `meshlink service uninstall` 不会去删 deb 的包文件 —— 要卸载服务请用
> `apt remove mesh-link` / `apt purge mesh-link`。

**AppImage 没有安装器**：它不会建组、不会写 systemd 单元，也不会把守护进程装到
`/usr/bin`。用 AppImage 之前，先装一次 deb（或者跑 `packaging/linux/install.sh`），
否则桌面端会提示「没找到守护进程服务」。

### 装（管理员一条命令）

```bash
# 有桌面的机器：pkexec 弹一次管理员密码框
./packaging/linux/install.sh --username alice

# 无桌面的机器（NAS）：sudo + --no-prompt
sudo ./packaging/linux/install.sh --no-prompt --username alice

# 账号还没有？注册一个
sudo ./packaging/linux/install.sh --username alice --register
```

脚本做六件事：

1. 装 `meshlinkd`（守护进程）与 `meshlink`（CLI）到 `/usr/bin`；
2. 装 Web 控制台的静态资源到 `/usr/share/meshlink/web`（找不到 `apps/web/dist` 就跳过）；
3. **建 `meshlink` 组**（普通用户组）—— **必须在写单元之前建**：
   单元里的 `Group=meshlink` 要求组存在，否则 systemd 直接起不来
   （`Failed to determine group credentials`）；
4. 写 systemd 单元到 `/etc/systemd/system/meshlinkd.service`（装了 Web 资源就带 `--web`）；
5. `systemctl daemon-reload` + `enable --now` + **`restart`**（改了单元参数必须 restart 才生效）；
6. 等守护进程把 API 令牌写进 `/var/lib/meshlink/api-token`，
   `meshlink login --username …` 登录账号（由守护进程把凭据存进 `/var/lib/meshlink/account.json`），
   再把发起安装的普通用户加进 `meshlink` 组
   （这样普通用户跑 `meshlink devices` 不用 sudo）。

> **没有「房间口令」了**：账号体系下设备靠账号进组，凭据存在守护进程的数据目录里，
> **不在 systemd 单元里** —— 所以换账号不用改单元。

### 普通用户为什么能读到令牌（组权限 + 令牌镜像）

桌面端与 CLI 是**普通用户**跑的，它们要读令牌才能连上守护进程的本地 API。
客户端找令牌的顺序是「提权目录 → **自己家目录**里的非提权目录」——
所以要有两套机制：

**① 令牌镜像（桌面端走这条）**：守护进程找出本机**交互式会话**的用户
（Linux：`loginctl` 里 `Class=user` 且 `State=active` 的会话；
macOS：`/dev/console` 的属主），
把令牌写进他们的数据目录（`~/.local/share/meshlink/api-token`，
`0600`、属主是那个用户）。
会话列表变了（有人登录/退出）就刷新 —— 所以**装完就能用，重启后登录也能用**。

> 写进别人的家目录要 `CAP_DAC_OVERRIDE`，而 systemd 里的守护进程
> **没有这个能力**（单元把能力集砍到只剩 `CAP_NET_ADMIN`）→
> 它用 `systemd-run` 起一个**全权的临时单元**跑 `meshlinkd mirror` 来写。

**② 组权限（无桌面 / SSH 的机器走这条）**：

* 单元里的 `Group=meshlink` → **systemd** 拿它把状态目录 chown 成 `root:meshlink`
  （守护进程自己**没有 CAP_CHOWN**，摆不了属主）；
* 守护进程启动时自己 `chmod`（`crates/meshlink-daemon/src/access.rs`）：
  目录 `0750`、令牌/日志/配置 `0640` —— 组可读、其它人不可读。

> **附加组是登录时定下的**：已经开着的旧会话不在 `meshlink` 组里 →
> 那条路读不到令牌（① 不受影响：镜像写在**家目录**里，与组无关）。

### 依赖

* `/dev/net/tun` 得在：`lsmod | grep tun` 没有就 `sudo modprobe tun`，
  并写进 `/etc/modules-load.d/tun.conf`（免得重启后没了）；
* **入站放行要有防火墙工具**：守护进程会放行入站 UDP（打洞全靠它）——
  依次试 `ufw` / `firewalld` / `iptables`。
  Debian / Ubuntu 默认**没装 `iptables`** → 守护进程日志会报
  「防火墙入站放行失败：No such file or directory」，后果是**打洞永远不通**。
  装上即可：`sudo apt-get install -y iptables`。

二进制从哪来：默认找仓库的 `target/release`；也可以 `--bin-dir <目录>` 指到预编译的目录
（NAS 上一般是在 PC 上交叉编译好拷过去），或者 `--build` 现场编译。

### 无桌面机器（FnOS NAS 这类）手工版

没有 polkit 代理的机器上 `pkexec` 会失败，用 `sudo`；要是连脚本都不方便跑，手工等价物是：

```bash
sudo install -m 0755 meshlinkd /usr/bin/meshlinkd
sudo install -m 0755 meshlink  /usr/bin/meshlink
sudo install -m 0644 packaging/linux/meshlinkd.service /etc/systemd/system/meshlinkd.service
sudo systemctl daemon-reload
sudo systemctl enable --now meshlinkd
sudo systemctl restart meshlinkd          # 改了单元参数一定要 restart
sudo meshlink --data-dir /var/lib/meshlink login --username alice
```

带 Web 控制台的话，再把前端产物装上（守护进程按这个路径找）：

```bash
sudo mkdir -p /usr/share/meshlink/web
sudo cp -r apps/web/dist/. /usr/share/meshlink/web/
# 并在单元的 ExecStart 末尾加 --web
```

`/dev/net/tun` 得在：`lsmod | grep tun` 没有就 `sudo modprobe tun`，
并写进 `/etc/modules-load.d/tun.conf`（免得重启后没了）。

### 卸

```bash
sudo ./packaging/linux/uninstall.sh            # 保留 /var/lib/meshlink
sudo ./packaging/linux/uninstall.sh --purge    # 连数据目录一起删
```

= `systemctl disable --now meshlinkd` → 删单元 → `daemon-reload` →
删 `/usr/bin/meshlinkd` 与 `/usr/bin/meshlink` →（`--purge`）删 `/var/lib/meshlink`。

---

## macOS

### 装（管理员一条命令）

```bash
./packaging/macos/install.sh --username alice
```

**会弹一次管理员密码框** —— 这是 v1 明确接受的取舍：

* macOS 上建 utun socket、改路由都要 root；
* 免 root 的正路是「Developer ID 签名 + NetworkExtension（用户态 utun）」，
  那需要付费的开发者账号与苹果审核，本轮不做；
* 已经用 `sudo` 跑脚本的话就不用再输密码。

脚本做六件事：

1. 装 `meshlinkd` 与 `meshlink` 到 `/usr/local/bin`（顺手去掉 Gatekeeper 的 quarantine 属性）；
2. 装 Web 控制台的静态资源到 `/usr/local/share/meshlink/web`（找不到 `apps/web/dist` 就跳过）；
3. 写 LaunchDaemon 到 `/Library/LaunchDaemons/cn.meshlink.daemon.plist`（属主 root:wheel、权限 0644）；
4. 建日志目录 `/Library/Logs/meshlink`（launchd **不会**替我们建）；
5. `launchctl bootout`（旧的）→ `bootstrap system` → `enable` → `kickstart -k`；
6. 等令牌写进 `/Library/Application Support/meshlink/api-token`，再 `meshlink login --username …` 登录账号。

### 卸

```bash
./packaging/macos/uninstall.sh            # 保留 /Library/Application Support/meshlink
./packaging/macos/uninstall.sh --purge    # 连数据目录与日志目录一起删
```

= `launchctl bootout system/cn.meshlink.daemon` → `launchctl disable system/cn.meshlink.daemon` →
删 plist → 删 `/usr/local/bin/meshlinkd` 与 `/usr/local/bin/meshlink` →（`--purge`）删数据目录与日志目录。

---

## Web 控制台

守护进程可以顺带起一个**浏览器界面**（无桌面的机器也有界面用）：

```bash
# 手动跑（开发时）
meshlinkd run --web --web-root apps/web/dist

# 装成服务之后（用这里的 install.sh 装的单元里已经带了 --web）
meshlink --data-dir /var/lib/meshlink web url
# → http://127.0.0.1:47831/?token=…
```

| 项 | 值 |
| --- | --- |
| 监听地址 | `127.0.0.1:47831`（**默认只监听回环**） |
| 令牌 | 跟本地 API 同一枚（`api-token`） |
| 静态资源 | `/usr/share/meshlink/web`（macOS：`/usr/local/share/meshlink/web`） |
| 找不到资源时 | 守护进程照常跑，只是没有界面（`journalctl` 里会说找不到） |

**令牌在 URL 里**：浏览器的 `EventSource` 不能带自定义头，事件流只能走查询参数。
地址栏里的令牌取完就被前端抹掉了（存在 sessionStorage 里）。
**别在共享机器上开着它** —— 令牌 = 本机的控制权。

---

## 平台差异速查

| 项 | Linux | macOS |
|---|---|---|
| 自启机制 | systemd | LaunchDaemon |
| 提权 | `pkexec` / `sudo` | `osascript … with administrator privileges`（每次输密码） |
| 二进制位置 | `/usr/bin/meshlinkd` | `/usr/local/bin/meshlinkd` |
| 数据目录（特权） | `/var/lib/meshlink` | `/Library/Application Support/meshlink` |
| 数据目录（普通用户） | `~/.local/share/meshlink` | `~/Library/Application Support/meshlink` |
| 虚拟网卡 | `/dev/net/tun`，名字 `meshlink`（内核实际给的以 `iface` 为准） | utun socket，名字由系统分配（`utun0`、`utun1`…） |
| 路由命令 | `ip route add/del/show/get` | `route -n add -host/-net`、`route -n get` |
| 查默认网关 | `ip route show default` | `route -n get default`（+ `netstat -rn` 兜底） |
| 防火墙放行 | **已做**：ufw / firewalld / iptables（按「协议 + 来源」） | **已做**：应用程序防火墙 ALF（`socketfilterfw`，按程序） |
| 本地 API | `127.0.0.1:47832` | `127.0.0.1:47832` |
| Web 控制台 | `127.0.0.1:47831`（静态资源 `/usr/share/meshlink/web`） | 同左（`/usr/local/share/meshlink/web`） |
| 服务管理 | `systemctl` | `launchctl` |
| 日志 | `journalctl -u meshlinkd` + `/var/lib/meshlink/meshlinkd.log` | `/Library/Logs/meshlink/meshlinkd.out.log` + `<data-dir>/meshlinkd.log` |

**入站放行三平台都做了**（2026-11-26 / 27）：Windows 按程序（Defender），
Linux 探测 ufw / firewalld / iptables，macOS 用 ALF；都是「查 → 加 → 再查」的闭环
（`crates/meshlink-core/src/firewall/`）。打洞靠**入站 UDP**，不放行就只能走中继。

**macOS 剩下的那部分**：发往**本机协议栈**的虚拟网段流量（文件共享、远程桌面）
ALF 管不着（本程序**不碰 `pf.conf`**），要在「系统设置 → 网络 → 防火墙」里开对应服务。
