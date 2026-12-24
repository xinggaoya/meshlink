#!/usr/bin/env python
"""在远程服务器上执行命令的小工具（仅用于排查，不参与构建）。

连接信息从环境变量读，不写进仓库：

    export MESHLINK_DEPLOY_HOST=203.0.113.10
    export MESHLINK_DEPLOY_USER=root
    export MESHLINK_DEPLOY_PASSWORD=xxx
    python scripts/remote.py "docker logs meshlink-server | tail"
"""
import os
import sys
import paramiko

HOST = os.environ.get("MESHLINK_DEPLOY_HOST", "")
USER = os.environ.get("MESHLINK_DEPLOY_USER", "root")
PWD = os.environ.get("MESHLINK_DEPLOY_PASSWORD", "")


def run(cmd: str, timeout: int = 60) -> str:
    c = paramiko.SSHClient()
    c.set_missing_host_key_policy(paramiko.AutoAddPolicy())
    c.connect(HOST, username=USER, password=PWD, timeout=15, banner_timeout=15, auth_timeout=15)
    out = []
    for line in cmd.splitlines():
        if not line.strip():
            continue
        _, stdout, stderr = c.exec_command(line, timeout=timeout)
        o = stdout.read().decode("utf-8", "replace")
        e = stderr.read().decode("utf-8", "replace")
        out.append(f"$ {line}\n{o}{e}")
    c.close()
    return "\n".join(out)


if __name__ == "__main__":
    if not HOST:
        print("请先设环境变量 MESHLINK_DEPLOY_HOST（服务器地址）", file=sys.stderr)
        sys.exit(2)
    cmd = sys.stdin.read() if len(sys.argv) < 2 else sys.argv[1]
    print(run(cmd))
