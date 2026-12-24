#!/usr/bin/env python
"""把项目源码同步到服务器（供 Docker 构建使用）。

连接信息从环境变量读，不写进仓库：

    export MESHLINK_DEPLOY_HOST=203.0.113.10
    export MESHLINK_DEPLOY_USER=root
    export MESHLINK_DEPLOY_PASSWORD=xxx
    python scripts/upload.py
"""
from __future__ import annotations

import os
import posixpath
import sys

import paramiko

HOST = os.environ.get("MESHLINK_DEPLOY_HOST", "")
USER = os.environ.get("MESHLINK_DEPLOY_USER", "root")
PWD = os.environ.get("MESHLINK_DEPLOY_PASSWORD", "")
LOCAL_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
REMOTE_ROOT = "/opt/meshlink-server/src"

SKIP_DIRS = {"target", ".git", ".idea", ".vscode"}
SKIP_FILES = {"remote.py", "upload.py"}


def main() -> int:
    if not HOST:
        print("请先设环境变量 MESHLINK_DEPLOY_HOST（服务器地址）", file=sys.stderr)
        return 2
    ssh = paramiko.SSHClient()
    ssh.set_missing_host_key_policy(paramiko.AutoAddPolicy())
    ssh.connect(HOST, username=USER, password=PWD, timeout=20, banner_timeout=20)

    sftp = ssh.open_sftp()
    uploaded = 0
    for dirpath, dirnames, filenames in os.walk(LOCAL_ROOT):
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS]
        rel = os.path.relpath(dirpath, LOCAL_ROOT).replace("\\", "/")
        remote_dir = REMOTE_ROOT if rel == "." else posixpath.join(REMOTE_ROOT, rel)
        try:
            sftp.mkdir(remote_dir)
        except OSError:
            pass
        for name in filenames:
            if name in SKIP_FILES:
                continue
            local_path = os.path.join(dirpath, name)
            remote_path = posixpath.join(remote_dir, name)
            sftp.put(local_path, remote_path)
            uploaded += 1
    sftp.close()
    ssh.close()
    print(f"已上传 {uploaded} 个文件到 {REMOTE_ROOT}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
