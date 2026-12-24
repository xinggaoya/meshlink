# meshlink-server 的容器化构建。
#
# 多阶段构建：编译阶段用完整的 Rust 镜像，运行阶段只留一个静态链接的二进制。
# 运行时用 host 网络（见 docker-compose.yml），UDP 端口直接监听在宿主机上。

# ---------- 构建阶段 ----------
FROM rust:1-slim-bookworm AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config build-essential \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src

# 先只拷清单，依赖层能复用缓存
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --release -p meshlink-server \
    && strip target/release/meshlink-server

# ---------- 运行阶段 ----------
FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --no-create-home --shell /usr/sbin/nologin meshlink

COPY --from=builder /src/target/release/meshlink-server /usr/local/bin/meshlink-server

# 虚拟 IP 表的目录（--data-dir）：先建好并给运行用户，
# 这样用 named volume 时 Docker 会把属主带过去。
RUN mkdir -p /var/lib/meshlink && chown meshlink:meshlink /var/lib/meshlink

USER meshlink
# 会合 7000/7002，中继端口组 7001 + 7011-7017
EXPOSE 7000/udp 7001/udp 7002/udp 7011-7017/udp 8443/tcp

# 启动命令。
#
# **ENTRYPOINT + exec 形式的 CMD**（不是 shell 形式）：
# shell 形式（`CMD /usr/local/bin/meshlink-server --listen …`）在 compose 覆盖 command 时
# 会把整个 CMD 换成裸参数 → 容器去 exec "--listen" → `executable file not found`。
#
# `${MESHLINK_PUBLIC_IP}` 无法在 exec 形式的 CMD 里展开（Docker 不做变量替换），
# 所以**公网地址那两个参数交给 compose 传**（compose 读 .env 里的同名变量）；
# 裸 `docker run` 时要自己把 `--public` / `--public-ip` 一起给上。
ENTRYPOINT ["/usr/local/bin/meshlink-server"]
CMD ["--listen", "0.0.0.0:7000,0.0.0.0:7002",      "--relay", "0.0.0.0:7001,0.0.0.0:7011,0.0.0.0:7012,0.0.0.0:7013,0.0.0.0:7014,0.0.0.0:7015,0.0.0.0:7016,0.0.0.0:7017",      "--data-dir", "/var/lib/meshlink",      "--api-listen", "0.0.0.0:8443"]
