#!/usr/bin/env python
"""一键部署最新服务端到远程服务器（输入密码即可）。

用法：

    python scripts/deploy-server.py --host 203.0.113.10   # 上传 + 重新构建 + 重启 + 自检
    python scripts/deploy-server.py --host 203.0.113.10 --skip-upload
    python scripts/deploy-server.py --host 203.0.113.10 --dry-run
    # 服务器地址也可用环境变量 MESHLINK_DEPLOY_HOST（登录用户 MESHLINK_DEPLOY_USER，默认 root）

做六件事：

1. **备份账号数据**（`account.json` / TLS）—— 服务端升级要是读不了旧数据，
   设备就得全部重新登录；先备份一份，回滚时能用；
2. **上传源码**（跳过 `target/` / `.git/` 等大目录）到 `/opt/meshlink-server/src`；
3. **服务器上重新构建**（它上面有 Rust 工具链与 Docker，比本地交叉编译省事）；
   服务器的 Rust 太旧时用 `--binary <本地已编译的 Linux 二进制>` 跳过这一步；
4. **重启服务**（Docker 优先，没有就用 systemd）；
5. **自检**：看日志里有没有致命错误、端口有没有起来；
6. **提示后续动作**：服务端升级若改了账号协议，客户端要重新登录一次。

密码：默认**交互式输入**（不落盘、不进仓库）；也可用环境变量
`MESHLINK_DEPLOY_PASSWORD` 走无人值守。
"""
from __future__ import annotations

import argparse
import getpass
import os
import posixpath
import sys
import time

try:
    import paramiko
except ImportError:  # pragma: no cover - 环境问题
    print("需要 paramiko：pip install paramiko", file=sys.stderr)
    sys.exit(2)

HOST = os.environ.get("MESHLINK_DEPLOY_HOST", "")
USER = os.environ.get("MESHLINK_DEPLOY_USER", "root")
REMOTE_ROOT = "/opt/meshlink-server"
REMOTE_SRC = f"{REMOTE_ROOT}/src"
# **数据目录**：容器把它挂在**源码树里**（`src/data`）——
# 这是按 docker-compose 部署时确认的（`docker inspect` 看到的 bind mount）。
# 备份、卷挂载都按这个来；换布局就用 MESHLINK_DEPLOY_DATA_DIR 覆盖。
DATA_DIR = os.environ.get("MESHLINK_DEPLOY_DATA_DIR", f"{REMOTE_SRC}/data")
SERVICE = "meshlink-server"
CONTAINER = "meshlink-server"

LOCAL_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# 不上传的目录与文件（大的、跟服务端无关的、本地的）。
SKIP_DIRS = {
    "target", "node_modules", ".git", ".idea", ".vscode", "dist",
    ".learnings", "apps/desktop/src-tauri/target", "apps/android/src-tauri/target",
}
SKIP_FILES = {"remote.py", "upload.py", "deploy-server.py"}


def log(msg: str) -> None:
    print(f"[deploy] {msg}", flush=True)


def warn(msg: str) -> None:
    print(f"[deploy][警告] {msg}", file=sys.stderr, flush=True)


def die(msg: str) -> int:
    print(f"[deploy] {msg}", file=sys.stderr, flush=True)
    return 1


class Remote:
    """一台服务器（密码登录）。"""

    def __init__(self, host: str, user: str, password: str) -> None:
        self.ssh = paramiko.SSHClient()
        self.ssh.set_missing_host_key_policy(paramiko.AutoAddPolicy())
        self.ssh.connect(
            host, username=user, password=password,
            timeout=20, banner_timeout=20, auth_timeout=20,
        )

    def run(self, cmd: str, timeout: int = 900) -> tuple[int, str, str]:
        """执行一条命令，返回 (退出码, 标准输出, 标准错误)。"""
        _stdin, stdout, stderr = self.ssh.exec_command(cmd, timeout=timeout)
        out = stdout.read().decode("utf-8", "replace")
        err = stderr.read().decode("utf-8", "replace")
        return stdout.channel.recv_exit_status(), out, err

    def run_ok(self, cmd: str, timeout: int = 900) -> str:
        code, out, err = self.run(cmd, timeout)
        if code != 0:
            raise RuntimeError(f"命令失败（{code}）：{cmd}\n{err or out}")
        return out

    def upload_tree(self, remote_root: str) -> int:
        """把**服务端要用的文件**传上去。

        只传 `Cargo.toml` / `Cargo.lock` / `crates/**` + Dockerfile / compose / .env：
        Dockerfile 只 COPY 这几样，其余（apps/ docs/ scripts/ 前端产物）传上去纯属浪费，
        还会踩到远端只读目录（`data/` 是活着的账号数据，**绝不能碰**）。

        单个文件失败不中断（记下来最后报）—— 一个文件传不上去不该让整次部署失败。
        """
        sftp = self.ssh.open_sftp()
        count = 0
        failed: list[tuple[str, str]] = []
        made: set[str] = set()

        def ensure_dir(path: str) -> None:
            if not path or path == "/" or path in made:
                return
            parent = posixpath.dirname(path)
            if parent != path:
                ensure_dir(parent)
            try:
                sftp.mkdir(path)
            except OSError:
                pass
            made.add(path)

        try:
            for rel in self.server_files():
                local = os.path.join(LOCAL_ROOT, rel.replace("/", os.sep))
                remote = posixpath.join(remote_root, rel)
                ensure_dir(posixpath.dirname(remote))
                try:
                    sftp.put(local, remote)
                    count += 1
                except OSError as exc:
                    failed.append((rel, str(exc)))
        finally:
            sftp.close()
        if failed:
            for rel, err in failed[:10]:
                warn(f"这个文件没传上去：{rel}（{err}）")
        return count

    @staticmethod
    def server_files() -> list[str]:
        """服务端部署真正需要的文件（相对仓库根）。"""
        out = [
            name for name in ("Cargo.toml", "Cargo.lock", "Dockerfile", "docker-compose.yml")
            if os.path.exists(os.path.join(LOCAL_ROOT, name))
        ]
        crates = os.path.join(LOCAL_ROOT, "crates")
        for dirpath, dirnames, filenames in os.walk(crates):
            dirnames[:] = [d for d in dirnames if d != "target"]
            rel = os.path.relpath(dirpath, LOCAL_ROOT).replace("\\", "/")
            for name in filenames:
                out.append(posixpath.join(rel, name))
        return out

    def upload_file(self, local_path: str, remote_path: str) -> None:
        """上传单个文件。"""
        sftp = self.ssh.open_sftp()
        try:
            sftp.put(local_path, remote_path)
        finally:
            sftp.close()

    def close(self) -> None:
        self.ssh.close()


def check_disk_space(remote: Remote) -> bool:
    """**部署前**查磁盘（不够就别开始了）。

    磁盘满了的时候，部署会在**中途**失败，而且往往失败在最不该失败的地方
    （备份账号数据时：`cp: No space left on device`）——
    看着像脚本坏了，其实是盘满了（2026-11-27 线上就是这个情况：
    磁盘 100%，备份写不进去）。

    **提前说清楚**比部署到一半失败有用得多。
    """
    code, out, _ = remote.run("df -h / | tail -1", timeout=60)
    line = out.strip().splitlines()[-1] if out.strip() else ""
    if not line:
        return True
    parts = line.split()
    # df -h / 的最后一列是挂载点，倒数第二列是可用百分比。
    try:
        used_pct = int(parts[-2].rstrip("%"))
    except (ValueError, IndexError):
        return True
    if used_pct >= 95:
        warn(f"磁盘只剩 {100 - used_pct}% 空间（{line.strip()}）—— 部署很可能中途失败")
        warn("  先腾空间：docker builder prune -af；再看看是不是容器日志没上限")
        return False
    if used_pct >= 85:
        warn(f"磁盘已用 {used_pct}%（{line.strip()}）—— 够用，但不宽裕")
    else:
        log(f"磁盘：{line.strip()}")
    return True


def detect_mode(remote: Remote) -> str:
    """线上是 Docker 还是 systemd。"""
    code, out, _ = remote.run(
        f"docker ps -a --format '{{{{.Names}}}}' 2>/dev/null | grep -x {CONTAINER} || true"
    )
    if CONTAINER in out:
        return "docker"
    code, out, _ = remote.run(f"systemctl list-unit-files {SERVICE}.service 2>/dev/null || true")
    if f"{SERVICE}.service" in out:
        return "systemd"
    return "unknown"


def backup_data(remote: Remote) -> None:
    """备份账号数据与 TLS（回滚要用）。"""
    stamp = time.strftime("%Y%m%d-%H%M%S")
    # **每个文件的父目录都要先建**：`tls/cert.pem` 的父目录是 `backup/tls/`，
    # 不会自动出现（以前这里直接 cp → "No such file or directory" → 整次部署失败）。
    cmd = (
        f"set -e; mkdir -p {DATA_DIR}/backup; "
        f"for f in account.json tls/cert.pem tls/key.pem; do "
        f'if [ -f "{DATA_DIR}/$f" ]; then '
        f'mkdir -p "{DATA_DIR}/backup/$(dirname "$f")"; '
        f'cp -p "{DATA_DIR}/$f" "{DATA_DIR}/backup/$f.{stamp}"; '
        f"fi; "
        f"done; ls -1 {DATA_DIR}/backup 2>/dev/null | tail -5"
    )
    out = remote.run_ok(cmd, timeout=120)
    log(f"账号数据已备份到 {DATA_DIR}/backup/（{stamp}）")
    for line in out.strip().splitlines():
        if line.strip():
            log(f"  {line.strip()}")


def build_and_restart(remote: Remote, mode: str, binary: str = "") -> None:
    """部署新二进制并重启。

    * **Docker 模式**：镜像在容器里编译（rust:1-slim）→ **主机不需要 Rust 工具链**。
      （以前这里会先在主机上 cargo build 一遍，主机 Rust 太旧就整段失败，
      镜像根本没机会编译。）
    * **systemd 模式**：默认在服务器上编译；`binary` 给了就用**本地预编译的
      Linux 二进制**（服务器工具链太旧时的兜底，也更快）。
    """
    if mode == "docker":
        log("重建 Docker 镜像并重启容器…")
        # 用 compose（有 compose 文件时），否则直接 build + run 保持原参数。
        # **在源码目录里构建**（Dockerfile / compose 都在那儿）。
        code, out, _ = remote.run(f"test -f {REMOTE_SRC}/docker-compose.yml && echo yes || echo no")
        if "yes" in out:
            # **必须先删掉旧容器再 up**（2026-11-27 修）：
            # `docker compose up -d --build` **不会**因为「日志配置变了」去重建容器。
            # compose 只在容器**不存在**或**镜像/配置有实质变化**时才重建；
            # `logging:` 这类改动它不认 —— 于是线上那个容器一直带着
            # 「无上限」的旧 `LogConfig`（`{"Type":"json-file","Config":{}}`），
            # 日志只增不减，**最后把磁盘撑爆**（2026-11-27 线上就是这个状态：
            # 磁盘 100%、meshlink 自己的日志 7.4G）。
            #
            # **光 `compose down` 也不行**：线上那个容器是**手工 `docker run` 建的**
            # （没有 `com.docker.compose.*` 标签），compose **认不出它** ——
            # `down` 会说「No resource found to remove」，
            # `up` 又撞上 `container_name` 冲突直接失败。
            #
            # 所以**直接 `docker rm -f`**（按名字删，不依赖 compose 的账本）
            # 再 `up` → 新容器按 compose 段建出来 → `logging:`（10m × 3）生效。
            #
            # **代价**：容器会被重建（几秒的短暂中断）。
            # 对会合服务器来说没关系（客户端每 500 ms 重连）。
            #
            # `rm` 不删数据：账号库与虚拟 IP 表在 **bind mount**（./data）里，
            # 不在容器层 —— 删容器动不到它们。
            remote.run_ok(
                f"docker rm -f {CONTAINER} >/dev/null 2>&1 || true; "
                f"cd {REMOTE_SRC} && docker compose up -d --build 2>&1 | tail -20",
                timeout=1800,
            )
            # 重建后**确认日志上限真的生效**（没生效就是 compose 段没被读到）。
            code, out, _ = remote.run(
                f"docker inspect {CONTAINER} --format '{{{{json .HostConfig.LogConfig}}}}' 2>/dev/null || true"
            )
            if "max-size" in out:
                log(f"  日志上限已生效：{out.strip()}")
            else:
                warn(f"容器的日志上限没生效（{out.strip()}）—— 日志会一直涨")
        else:
            remote.run_ok(
                f"cd {REMOTE_SRC} && docker build -t meshlink-server:latest . 2>&1 | tail -10",
                timeout=1800,
            )
            remote.run_ok(
                f"docker rm -f {CONTAINER} >/dev/null 2>&1 || true; "
                f"docker run -d --name {CONTAINER} --restart unless-stopped "
                f"--network host -v {DATA_DIR}:/var/lib/meshlink "
                # **日志上限**（没有 compose 时只能在这里给）：
                # json-file 默认**无上限**，日志只增不减 → 撑爆磁盘
                # （2026-11-27 线上就是这个状态：meshlink 自己的日志 7.4G、
                # 磁盘 100%）。50MB × 3 = 最多 150MB。
                f"--log-driver json-file --log-opt max-size=50m --log-opt max-file=3 "
                f"-e MESHLINK_LISTEN=0.0.0.0:7000,0.0.0.0:7002 "
                f"-e MESHLINK_RELAY=0.0.0.0:7001,0.0.0.0:7011,0.0.0.0:7012,0.0.0.0:7013,"
                f"0.0.0.0:7014,0.0.0.0:7015,0.0.0.0:7016,0.0.0.0:7017 "
                f"-e MESHLINK_PUBLIC_IP={HOST} -e MESHLINK_PUBLIC={HOST}:7001 "
                f"-e MESHLINK_DATA_DIR={DATA_DIR} "
                f"meshlink-server:latest",
                timeout=600,
            )
        return

    if binary:
        log(f"用本地已编译的二进制部署：{binary}")
        remote.upload_file(binary, f"{REMOTE_ROOT}/meshlink-server.new")
        log("替换二进制并重启 systemd 服务…")
        remote.run_ok(
            f"set -e; systemctl stop {SERVICE} || true; "
            f"install -m 0755 {REMOTE_ROOT}/meshlink-server.new /opt/meshlink-server/meshlink-server; "
            f"systemctl start {SERVICE}",
            timeout=300,
        )
        return

    log("服务器上编译（release）…")
    # 编译要好几分钟，超时给足。
    remote.run_ok(
        f"cd {REMOTE_SRC} && "
        "export CARGO_TERM_COLOR=never && "
        "cargo build --release -p meshlink-server 2>&1 | tail -20",
        timeout=3600,
    )
    log("替换二进制并重启 systemd 服务…")
    remote.run_ok(
        f"set -e; "
        f"systemctl stop {SERVICE} || true; "
        f"install -m 0755 {REMOTE_SRC}/target/release/meshlink-server "
        f"/opt/meshlink-server/meshlink-server; "
        f"systemctl start {SERVICE}",
        timeout=300,
    )


def self_check(remote: Remote, mode: str) -> bool:
    """自检：日志里没有致命错误、端口在听。"""
    log("自检…")
    if mode == "docker":
        cmd = f"docker logs --tail 40 {CONTAINER} 2>&1"
    else:
        cmd = f"journalctl -u {SERVICE} -n 40 --no-pager 2>&1"
    _, out, _ = remote.run(cmd, timeout=120)
    bad = [ln for ln in out.splitlines() if "panic" in ln or "致命" in ln]
    for line in out.splitlines()[-12:]:
        log(f"  {line.rstrip()}")
    if bad:
        warn("日志里有 panic —— 这次部署可能没成功")
        return False
    # 端口
    for port in (7000, 7001, 8443):
        code, out, _ = remote.run(f"ss -lun 2>/dev/null | grep -c ':{port} ' || true")
        if out.strip().startswith("0"):
            warn(f"端口 {port} 没在监听")
    return True


def check_api(remote: Remote) -> bool:
    """自检：账号 API 是否活着、协议是不是新的。

    直接问它要一次盐（新协议里登录要带设备编码，接口形状没变，
    但**服务端版本对不对**只能从它自己的回答里看）。
    """
    log("检查账号 API…")
    code, out, err = remote.run(
        "curl -sk --max-time 8 'https://127.0.0.1:8443/api/salt?username=probe' "
        "2>/dev/null || wget -qO- --timeout=8 "
        "'https://127.0.0.1:8443/api/salt?username=probe' --no-check-certificate 2>/dev/null",
        timeout=60,
    )
    text = (out or err or "").strip()
    if '"salt"' in text and '"nonce"' in text:
        log("  账号 API 正常响应")
        return True
    warn(f"账号 API 没正常响应：{text[:160] or '（无输出）'}")
    return False


def main() -> int:
    parser = argparse.ArgumentParser(description="一键部署最新服务端")
    parser.add_argument("--host", default=HOST, help="服务器地址（也可用 MESHLINK_DEPLOY_HOST）")
    parser.add_argument("--user", default=USER, help="登录用户名（也可用 MESHLINK_DEPLOY_USER）")
    parser.add_argument("--skip-upload", action="store_true", help="不上传源码（只重新构建）")
    parser.add_argument("--dry-run", action="store_true", help="只做本地检查，不连服务器")
    parser.add_argument(
        "--binary",
        default="",
        help="用本地已编译好的 Linux 二进制部署（不在服务器上编译）",
    )
    args = parser.parse_args()

    if not args.host:
        return die("请用 --host 或环境变量 MESHLINK_DEPLOY_HOST 指定服务器地址")

    if args.dry_run:
        log("dry-run：只检查本地，不连服务器")
        log(f"  服务器：{args.user}@{args.host}")
        log(f"  源码目录：{REMOTE_SRC}")
        log(f"  数据目录：{DATA_DIR}")
        if args.binary:
            log(f"  预编译二进制：{args.binary}")
        return 0

    password = os.environ.get("MESHLINK_DEPLOY_PASSWORD", "")
    if not password:
        password = getpass.getpass(f"{args.user}@{args.host} 的密码: ")

    log(f"连接 {args.user}@{args.host} …")
    try:
        remote = Remote(args.host, args.user, password)
    except Exception as exc:  # noqa: BLE001
        return die(f"连不上服务器：{exc}")

    try:
        mode = detect_mode(remote)
        log(f"部署方式：{mode}")
        if mode == "unknown":
            warn("既没找到 Docker 容器，也没找到 systemd 单元 —— 按 systemd 试")

        # **磁盘先查**（2026-11-27 修）：盘满了会在备份数据时炸，
        # 看着像脚本坏了，其实是盘满 —— 提前说清楚。
        if not check_disk_space(remote):
            return die("磁盘空间不够，先腾出空间再部署")

        backup_data(remote)

        if not args.skip_upload:
            log("上传源码…")
            count = remote.upload_tree(REMOTE_SRC)
            log(f"已上传 {count} 个文件到 {REMOTE_SRC}")

        build_and_restart(remote, mode, args.binary)
        ok = self_check(remote, mode)
        api_ok = check_api(remote)

        log("")
        if ok and api_ok:
            log("部署完成，服务端已就绪。")
        else:
            warn("部署完成了，但自检没过 —— 看上面的日志（多半是端口或账号数据的问题）")

        log("")
        log("接下来（**必做**）：各客户端**重新登录一次**。")
        log("  服务端改了设备绑定规则（按设备编码 + 设备 id 认设备，不再按名字）。")
        log("  重新登录时客户端会带上自己的编码与设备 id → 服务端才能把它认回原来那台")
        log("  （设备 id 与虚拟 IP 不变，中继会话键才不变）。")
        log("  · 桌面端：设置页 → 退出登录 → 重新登录")
        log("  · 安卓端：设置页 → 退出账号 → 重新登录")
        log("旧设备条目（名字带编号的那些）在设备列表里点「移除」清掉即可。")
        return 0 if (ok and api_ok) else 1
    except Exception as exc:  # noqa: BLE001
        return die(f"部署失败：{exc}")
    finally:
        remote.close()


if __name__ == "__main__":
    sys.exit(main())
