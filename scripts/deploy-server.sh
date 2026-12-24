#!/usr/bin/env bash
# 会合 + 中继服务器的一键部署（Linux）。
#
#   ./scripts/deploy-server.sh [--listen 0.0.0.0:7000,0.0.0.0:7002] \
#       [--relay 0.0.0.0:7001,0.0.0.0:7011,...] [--public 1.2.3.4:7001] \
#       [--public-ip 1.2.3.4] [--data-dir /var/lib/meshlink]
#
# 会合端口开两个（7000 / 7002）：客户端会分别向它们注册，
# 借此测出本机出口 NAT 是不是「对称 NAT」（同一 socket 发往不同目标的端口是否相同），
# 这是判断打洞能不能成的关键依据。
#
# 中继端口组是**固定的 8 个**（7001 + 7011–7017）：房间里节点两两成链路，
# 每个节点的不同链路用不同端口（交换板按中继别名地址路由，共用一个就分不清谁是谁）。
# 8 个端口够 8 台设备满 mesh，防火墙就放行这 8 个 + 2 个会合端口，不用开动态端口段。
#
# 做五件事：装工具链 → 编译 → 安装到 /opt/meshlink-server →
# 写 systemd 单元并启动 → 放行防火墙（逐个端口放行）。
# 需要 root。

set -euo pipefail

LISTEN="${LISTEN:-0.0.0.0:7000,0.0.0.0:7002}"
RELAY="${RELAY:-0.0.0.0:7001,0.0.0.0:7011,0.0.0.0:7012,0.0.0.0:7013,0.0.0.0:7014,0.0.0.0:7015,0.0.0.0:7016,0.0.0.0:7017}"
# 公网地址：命令行 --public/--public-ip 优先，其次环境变量。
# （环境变量名 MESHLINK_PUBLIC* 是为了跟 docker-compose 的 .env 习惯一致。）
PUBLIC="${PUBLIC:-${MESHLINK_PUBLIC:-}}"
PUBLIC_IP="${PUBLIC_IP:-${MESHLINK_PUBLIC_IP:-}}"
DATA_DIR="${DATA_DIR:-/var/lib/meshlink}"
INSTALL_DIR="${INSTALL_DIR:-/opt/meshlink-server}"
SERVICE="meshlink-server"
FIREWALL_SERVICE="meshlink-firewall"
FIREWALL_TIMER="meshlink-firewall.timer"
FIREWALL_SCRIPT="${FIREWALL_SCRIPT:-/usr/local/bin/meshlink-firewall-allow.sh}"

log() { printf '\033[36m[deploy]\033[0m %s\n' "$*"; }
warn() { printf '\033[33m[deploy][警告] %s\033[0m\n' "$*" >&2; }
die() { printf '\033[31m[deploy] %s\033[0m\n' "$*" >&2; exit 1; }

usage() {
  cat <<EOF
用法：$0 [选项]

  --listen     会合监听地址（逗号分隔），默认 $LISTEN
  --relay      中继端口组（逗号分隔），默认 7001 + 7011-7017 共 8 个
  --public     中继对外地址，如 1.2.3.4:7001（端口按 --relay 的顺序补齐）
  --public-ip  本机公网 IP，如 1.2.3.4（不填就从 --public 里取；两个都不填会尝试自动探测）
  --data-dir   虚拟 IP 表的数据目录，默认 $DATA_DIR
  --install-dir 安装目录，默认 $INSTALL_DIR
  --no-firewall   不动防火墙

环境变量：PUBLIC / PUBLIC_IP（等价于 MESHLINK_PUBLIC / MESHLINK_PUBLIC_IP）。

**公网地址不能空**：客户端靠 --public-ip 连会合端口；服务端靠它告诉客户端
「我还有哪些端口」（客户端拿这些端口做 NAT 画像）；--public 是中继对外地址。
三个都没有 → 装出来的服务端客户端连不上。
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --listen|--relay|--public|--public-ip|--data-dir|--install-dir)
      [[ $# -ge 2 ]] || die "参数 $1 缺值"
      case "$1" in
        --listen) LISTEN="$2" ;;
        --relay) RELAY="$2" ;;
        --public) PUBLIC="$2" ;;
        --public-ip) PUBLIC_IP="$2" ;;
        --data-dir) DATA_DIR="$2" ;;
        --install-dir) INSTALL_DIR="$2" ;;
      esac
      shift 2 ;;
    --no-firewall) OPEN_FIREWALL=0; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "未知参数：$1（-h 看用法）" ;;
  esac
done

[[ "$(id -u)" == "0" ]] || die "需要 root 权限"

SRC_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$SRC_DIR"

# 把 "0.0.0.0:7001,0.0.0.0:7011" 这种地址列表拆成端口列表（去重、保持顺序）。
ports_of() {
  local list="$1" out=() item
  local -a _items=()
  IFS=',' read -ra _items <<< "$list"
  for item in "${_items[@]}"; do
    item="${item// /}"
    [[ -z "$item" ]] && continue
    out+=("${item##*:}")
  done
  [[ ${#out[@]} -eq 0 ]] && return 0
  printf '%s\n' "${out[@]}"
}

uniq_ports() {
  local -A seen=()
  local p
  for p in "$@"; do
    [[ -z "$p" ]] && continue
    if [[ -z "${seen[$p]:-}" ]]; then
      seen[$p]=1
      printf '%s\n' "$p"
    fi
  done
  return 0
}

mapfile -t LISTEN_PORTS < <(ports_of "$LISTEN")
mapfile -t RELAY_PORTS  < <(ports_of "$RELAY")
mapfile -t ALL_PORTS    < <(uniq_ports "${LISTEN_PORTS[@]}" "${RELAY_PORTS[@]}")

[[ ${#LISTEN_PORTS[@]} -gt 0 ]] || die "--listen 里一个端口都没有"
[[ ${#RELAY_PORTS[@]} -gt 0 ]]  || die "--relay 里一个端口都没有"

# ---- 公网地址：推导 + 缺失告警 -----------------------------------------
#
# 为什么它重要（缺了就是坏的服务端）：
#   * --public-ip 是客户端连会合端口用的地址；
#   * 服务端靠它告诉客户端「我还有哪些端口」—— 客户端拿这些端口做 NAT 画像；
#   * --public 是中继对外地址（客户端用它连中继）。
# 三个都没有 → 客户端拿不到 NAT 画像样本，中继对外地址也不对。
host_of() { printf '%s' "${1%%:*}"; }

# 像不像一个地址？
#
# **为什么要校验**：环境变量 PUBLIC 这个名字在 **Windows** 上是系统变量
# （C:\Users\Public）——从 Windows 上跑 Git Bash / WSL 时它会渗进来，
# 不校验的话会被当成「用户设的公网地址」，装出一个指向 C:\Users\Public 的服务端。
looks_like_addr() {
  local a="$1"
  [[ "$a" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}(:[0-9]+)?$ ]] && return 0
  [[ "$a" =~ ^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?(:[0-9]+)?$ ]] && return 0
  return 1
}

if [[ -n "$PUBLIC" ]] && ! looks_like_addr "$PUBLIC"; then
  warn "环境变量/参数 PUBLIC='${PUBLIC}' 不像是一个地址（Windows 上 PUBLIC 是系统变量 C:\\Users\\Public）—— 忽略它。"
  PUBLIC=""
fi
if [[ -n "$PUBLIC_IP" ]] && ! looks_like_addr "$PUBLIC_IP"; then
  warn "环境变量/参数 PUBLIC_IP='${PUBLIC_IP}' 不像是一个地址 —— 忽略它。"
  PUBLIC_IP=""
fi

detect_public_ip() {
  local ip=""
  if command -v curl >/dev/null 2>&1; then
    ip="$(curl -fsS --max-time 5 https://api.ipify.org 2>/dev/null || true)"
  elif command -v wget >/dev/null 2>&1; then
    ip="$(wget -qO- --timeout=5 https://api.ipify.org 2>/dev/null || true)"
  fi
  printf '%s' "$ip"
}

if [[ -z "$PUBLIC" && -z "$PUBLIC_IP" ]]; then
  detected="$(detect_public_ip)"
  if [[ -n "$detected" ]]; then
    log "自动探测到公网 IP：${detected}"
    PUBLIC_IP="$detected"
  else
    warn "探测不到公网 IP（这台机器可能没有出网，或 api.ipify.org 不通）"
  fi
fi
if [[ -z "$PUBLIC_IP" && -n "$PUBLIC" ]]; then
  PUBLIC_IP="$(host_of "$PUBLIC")"
  log "从 --public 推出 --public-ip = ${PUBLIC_IP}"
fi
if [[ -z "$PUBLIC" && -n "$PUBLIC_IP" ]]; then
  PUBLIC="${PUBLIC_IP}:${RELAY_PORTS[0]}"
  log "从 --public-ip 推出 --public = ${PUBLIC}"
fi
if [[ -z "$PUBLIC" || -z "$PUBLIC_IP" ]]; then
  warn "没有公网地址！装出来的服务端**基本不可用**："
  warn "  * 客户端要用公网 IP 才能连上会合端口（会合端口监听在 0.0.0.0 上）；"
  warn "  * 服务端靠 --public-ip 告诉客户端「我还有哪些端口」—— 没有它，客户端拿不到 NAT 画像样本；"
  warn "  * --public 是中继对外地址—— 没有它，中继对外地址不对。"
  warn "  修法：用 --public-ip <你的公网IP>（或 --public <IP:端口>）重跑一次。"
fi

# ---- 互斥检测：这台机器是不是已经在用 Docker 跑服务端 --------------------
#
# compose 用的是 **host 网络**：容器的 UDP 端口直接绑在宿主机的协议栈上。
# systemd 这套要绑**同样的端口** → 两套并存必然有一边 bind 失败
# （systemd 那边报「地址已在使用」，或者容器那边直接起不来）。
detect_docker_server() {
  command -v docker >/dev/null 2>&1 || return 0
  local names
  names="$(docker ps --filter "name=meshlink-server" --format '{{.Names}}' 2>/dev/null || true)"
  if [[ -z "$names" ]] && [[ -f "${SRC_DIR}/docker-compose.yml" ]]; then
    names="$(docker compose -f "${SRC_DIR}/docker-compose.yml" ps --format '{{.Name}}' 2>/dev/null || true)"
  fi
  printf '%s' "$names" | grep -v '^[[:space:]]*$' || true
}

docker_names="$(detect_docker_server)"
if [[ -n "$docker_names" ]]; then
  die "这台机器上已经有 Docker 版的 meshlink-server 在跑：
$(printf '%s\n' "$docker_names" | sed 's/^/    /')
两套不能并存（compose 用 host 网络，容器已经把这些 UDP 端口绑在宿主机上了：
${ALL_PORTS[*]}），systemd 这套再绑一遍必然 bind 失败。
先停掉容器再装：docker compose down
（或者就继续用 Docker 那套，把本脚本的 systemd 单元删掉：systemctl disable --now ${SERVICE}）。"
fi

# ---- 端口占用检测（除了我们自己） ---------------------------------------
#
# systemd 单元刚装上就要绑这些端口。已经有别的进程占着 → 装上去也起不来。
if command -v ss >/dev/null 2>&1; then
  service_active=0
  if command -v systemctl >/dev/null 2>&1; then
    systemctl is-active --quiet "$SERVICE" 2>/dev/null && service_active=1
  fi
  if [[ "$service_active" -eq 0 ]]; then
    ss_out="$(ss -uln 2>/dev/null || true)"
    busy=""
    for p in "${ALL_PORTS[@]}"; do
      if [[ "$ss_out" == *":${p} "* ]]; then busy="${busy} ${p}"; fi
    done
    if [[ -n "$busy" ]]; then
      die "这些 UDP 端口已经被别的进程占着：${busy}
（${SERVICE} 服务还没跑，所以不是它占的）
先腾出端口，或者用 --listen/--relay 换一组端口。"
    fi
  fi
fi

# 1) 工具链
if ! command -v cargo >/dev/null 2>&1; then
  log "安装 Rust 工具链"
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --profile minimal --default-toolchain stable --no-modify-path
fi
# shellcheck disable=SC1091
source "$HOME/.cargo/env"

if ! command -v cc >/dev/null 2>&1; then
  log "安装 C 编译器"
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y -qq build-essential pkg-config
fi

# 2) 编译
log "编译 meshlink-server"
cargo build --release -p meshlink-server

# 3) 安装
log "安装到 ${INSTALL_DIR}"
install -d "$INSTALL_DIR"
install -m 0755 "target/release/meshlink-server" "${INSTALL_DIR}/meshlink-server"

# 4) 数据目录（服务端自己也会建，这里先建好并给出属主）
log "准备数据目录 ${DATA_DIR}"
install -d -m 0755 "$DATA_DIR"

# 5) systemd 单元
log "写入 systemd 单元 ${SERVICE}.service"
ARGS="--listen ${LISTEN} --relay ${RELAY}"
if [[ -n "$PUBLIC" ]]; then
  ARGS="${ARGS} --public ${PUBLIC}"
fi
if [[ -n "$PUBLIC_IP" ]]; then
  ARGS="${ARGS} --public-ip ${PUBLIC_IP}"
fi
ARGS="${ARGS} --data-dir ${DATA_DIR}"

# 单元里的注释：把公网地址写清楚（以后看 `systemctl cat` 的人一眼就知道该改哪儿）。
if [[ -n "$PUBLIC_IP" ]]; then
  PUBLIC_COMMENT="# 公网地址：${PUBLIC_IP}（客户端靠它连会合端口；服务端靠它告诉客户端「我还有哪些端口」）。"
else
  PUBLIC_COMMENT="# **没写公网地址**：客户端拿不到 NAT 画像样本，中继对外地址也不对。补上 --public-ip <你的公网IP>。"
fi

# StateDirectory 只对 /var/lib/meshlink 有意义（systemd 会建目录并把属主给服务用户）；
# 自定义目录在脚本里已经建好了。
if [[ "$DATA_DIR" == "/var/lib/meshlink" ]]; then
  STATE_DIR_LINE="StateDirectory=meshlink"
else
  STATE_DIR_LINE="# 数据目录 ${DATA_DIR}（不在 /var/lib 下，用不上 StateDirectory）"
fi

cat > "/etc/systemd/system/${SERVICE}.service" <<EOF
[Unit]
Description=meshlink P2P rendezvous + relay server
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
# 会合端口 7000/7002；中继端口组 7001 + 7011-7017（每个节点的不同链路用不同端口）；
# --data-dir 放虚拟 IP 表（vip.json），服务器重启后节点的虚拟 IP 不变。
${PUBLIC_COMMENT}
ExecStart=${INSTALL_DIR}/meshlink-server ${ARGS}
Restart=always
RestartSec=3
LimitNOFILE=65535

${STATE_DIR_LINE}

# 只监听 UDP，不需要特权端口
NoNewPrivileges=true
PrivateTmp=true

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable "$SERVICE"
# restart（不是 start）：单元刚改过（端口组 / --data-dir 变了），
# 光 start 不会让已经在跑的老进程用上新参数。
systemctl restart "$SERVICE"
sleep 1
systemctl --no-pager --lines=5 status "$SERVICE" || true

# 6) 防火墙（1Panel 环境默认 DROP 所有 UDP，必须显式放行）
#
# 1Panel 的 `1PANEL_BASIC` 链是**按端口逐个**放行的：
# 每个 UDP 端口一条 ACCEPT 规则，所以这里把会合端口和中继端口一个一个传下去。
if [[ "${OPEN_FIREWALL:-1}" == "1" ]]; then
  log "放行防火墙 UDP 端口：${ALL_PORTS[*]}"
  if [[ -f scripts/open-firewall.sh ]]; then
    install -m 0755 scripts/open-firewall.sh "$FIREWALL_SCRIPT"
    "$FIREWALL_SCRIPT" "${ALL_PORTS[@]}" || true

    # 防火墙单元也按实际端口重写（1Panel 面板改防火墙时可能冲掉规则，定时补回来）
    cat > "/etc/systemd/system/${FIREWALL_SERVICE}.service" <<EOF
[Unit]
Description=meshlink firewall allow rules (UDP rendezvous + relay)
After=network-online.target 1panel-agent.service
Wants=network-online.target

[Service]
Type=oneshot
# 端口按实际部署改（会合 ${LISTEN_PORTS[*]}，中继 ${RELAY_PORTS[*]}）
ExecStart=${FIREWALL_SCRIPT} ${ALL_PORTS[*]}
RemainAfterExit=yes

[Install]
WantedBy=multi-user.target
EOF
    install -m 0644 scripts/meshlink-firewall.timer "/etc/systemd/system/${FIREWALL_TIMER}"
    systemctl daemon-reload
    systemctl enable --now "$FIREWALL_TIMER" || true
    systemctl enable "$FIREWALL_SERVICE" >/dev/null 2>&1 || true
  else
    log "找不到 scripts/open-firewall.sh，跳过自动放行（记得手动放行 UDP：${ALL_PORTS[*]}）"
  fi
fi

# 7) 自检：端口真的在听吗
# （先把 ss 的输出抓下来再匹配：管道里 grep -q 会提前退出，把 ss 噎成 SIGPIPE，
#   明明在监听也会误报「没在监听」。）
if command -v ss >/dev/null 2>&1; then
  sleep 1
  ss_out="$(ss -uln 2>/dev/null || true)"
  for p in "${ALL_PORTS[@]}"; do
    if [[ "$ss_out" != *":${p} "* ]]; then
      log "警告：UDP ${p} 没在监听（看 systemctl status ${SERVICE} 的日志）"
    fi
  done
fi

log "完成。会合 UDP ${LISTEN}，中继 UDP ${RELAY}"
log "数据目录 ${DATA_DIR}（虚拟 IP 表：${DATA_DIR}/vip.json）"
log "防火墙放行了 UDP：${ALL_PORTS[*]}"
log "云服务商的安全组也要放行同样的端口。"
