# 对端（Linux）一键升级

给**另一台 Linux 机器**上的 meshlink 守护进程升级用：换新二进制 + 换新 Web 控制台前端 + 让服务顺带起控制台。

## 为什么需要它

串流四期改了协议与能力位。**对端跑旧构建就开不了串流会话**（握手会被对端直接拆掉，
报「对方在握手时直接断开连接」），所以跨机实测前必须先把对端升到新构建。

守护进程版本决定协议，**界面层是单独一份**（Web 控制台的前端）—— 只换二进制的话，
对端跑起来还是旧界面（没有光标通道与新设置面板）。

## 用法

```bash
tar xzf peer-upgrade.zip && cd peer-upgrade && sudo bash upgrade-peer.sh
```

脚本做七件事：停服务（先留一份旧二进制）→ 换二进制 → 放新的 Web 控制台 →
给 systemd 加一段 override 让服务顺带起控制台 → 重启 → 自检 → 打印带令牌的地址。
**新版本起不来会自动退回旧二进制**，不会把对端弄成半残（对端只能人工上机，出错没人救得了）。
可重复跑。

Web 控制台绑在**虚拟网段的 IP**（`100.66.0.x`）上：只有组网里的设备够得着，
这台机器的局域网/公网上不暴露。找不到虚拟 IP 时才退回 `0.0.0.0`，脚本会明说
「那时局域网里也能访问，令牌就是钥匙」。

## 怎么重新打包

Linux 守护进程在 Windows 上交叉编译（三个坑见 `docs/HANDOFF.md` §5.2·四）：

```powershell
$env:PATH = 'C:\Program Files\Git\bin;' + $env:PATH
$env:CC_x86_64_unknown_linux_gnu = '<repo>\target\zig-cc2.cmd'
$env:AR_x86_64_unknown_linux_gnu = '<repo>\target\zig-ar.cmd'
$env:CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER = '<repo>\target\zig-cc2.cmd'
cargo build --release --target x86_64-unknown-linux-gnu -p meshlink-daemon
pnpm build:web
Compress-Archive -Path target\peer-upgrade -DestinationPath target\peer-upgrade.zip -Force
```

`target/peer-upgrade/` 里放四个东西：

```text
peer-upgrade/meshlinkd-linux-x86_64   # 交叉编译出来的守护进程
peer-upgrade/web-dist/                 # pnpm build:web 的产物
peer-upgrade/upgrade-peer.sh           # 本目录里的脚本
peer-upgrade/README-对端升级.md        # 给机器上那位看的说明
```

**zip 里要有 `peer-upgrade/` 这一层** —— 说明里的 `cd peer-upgrade` 才成立。

## 脚本的三个要点

- **绑地址**：先找虚拟网段的 IP（`ip -4 -o addr show` 里 `100.66.` 开头的），绑它；
  找不到才退回 `0.0.0.0` 并给出提示。
- **回退**：换二进制前留一份 `.bak`；新版本起不来就退回旧二进制并打日志。
- **自检**：版本 / 服务状态 / 47831 监听 / 虚拟 IP / 日志尾部；最后打印带令牌的地址。
