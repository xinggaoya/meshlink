#!/usr/bin/env bash
#
# meshlink 守护进程（Linux / systemd）卸载脚本。
#
#   sudo ./packaging/linux/uninstall.sh            # 保留数据目录（节点 ID、房间配置还在）
#   sudo ./packaging/linux/uninstall.sh --purge    # 连数据目录一起删（= 彻底重来）
#
# 做的事：
#   systemctl disable --now meshlinkd   （停服务 + 取消开机自启）
#   删 /etc/systemd/system/meshlinkd.service（以及 drop-in 目录）
#   systemctl daemon-reload
#   删 /usr/bin/meshlinkd 与 /usr/bin/meshlink
#   --purge 时再删 /var/lib/meshlink
#
set -euo pipefail

readonly SERVICE="meshlinkd"
readonly UNIT_PATH="/etc/systemd/system/${SERVICE}.service"
readonly DROPIN_DIR="/etc/systemd/system/${SERVICE}.service.d"
# Web 控制台的静态资源（装的时候放在这儿）。
readonly WEB_DIR="/usr/share/meshlink/web"
readonly BIN_DIR="/usr/bin"
readonly DATA_DIR_DEFAULT="/var/lib/meshlink"
readonly ACCESS_GROUP="meshlink"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly SCRIPT_DIR
SCRIPT_PATH="${SCRIPT_DIR}/$(basename "${BASH_SOURCE[0]}")"
readonly SCRIPT_PATH

ORIG_ARGS=("$@")

DATA_DIR="${DATA_DIR_DEFAULT}"
PURGE=0
KEEP_GROUP=0

log() { printf '\033[36m[meshlink]\033[0m %s\n' "$*"; }
warn() { printf '\033[33m[meshlink]\033[0m %s\n' "$*" >&2; }
die() {
	printf '\033[31m[meshlink] %s\033[0m\n' "$*" >&2
	exit 1
}

usage() {
	cat <<EOF
用法：$(basename "$0") [选项]

  --data-dir <目录>   数据目录，默认 ${DATA_DIR_DEFAULT}
  --purge             连数据目录一起删
  --keep-group        不删 ${ACCESS_GROUP} 组
  -h, --help          显示这个帮助
EOF
}

while [[ $# -gt 0 ]]; do
	case "$1" in
	--data-dir)
		[[ $# -ge 2 ]] || die "--data-dir 缺值"
		DATA_DIR="$2"
		shift 2
		;;
	--purge)
		PURGE=1
		shift
		;;
	--keep-group)
		KEEP_GROUP=1
		shift
		;;
	-h | --help)
		usage
		exit 0
		;;
	*) die "未知参数：$1（-h 看用法）" ;;
	esac
done

# 提权（非 root 就用 sudo 重跑；无桌面的机器上 sudo 总是在）。
if [[ "$(id -u)" != "0" ]]; then
	if command -v sudo >/dev/null 2>&1; then
		log "需要管理员权限，用 sudo 重新执行"
		exec sudo "${SCRIPT_PATH}" "${ORIG_ARGS[@]}"
	fi
	die "需要 root 权限"
fi

log "停服务并取消开机自启"
systemctl disable --now "${SERVICE}" 2>/dev/null || true

if [[ -f "${UNIT_PATH}" ]]; then
	log "删单元 ${UNIT_PATH}"
	rm -f "${UNIT_PATH}"
fi
if [[ -d "${DROPIN_DIR}" ]]; then
	log "删 drop-in 目录 ${DROPIN_DIR}"
	rm -rf "${DROPIN_DIR}"
fi

log "systemctl daemon-reload"
systemctl daemon-reload
# 之前反复起失败留下的「failed」状态也清掉，免得 systemctl status 一直报错。
systemctl reset-failed "${SERVICE}" 2>/dev/null || true

for bin in "${BIN_DIR}/meshlinkd" "${BIN_DIR}/meshlink"; do
	if [[ -f "${bin}" ]]; then
		log "删 ${bin}"
		rm -f "${bin}"
	fi
done

# 交互式用户家目录里的**令牌镜像**（守护进程写的那份）。
# 它是凭据 —— 服务没了它就没用了，得清掉。
#
# **只删内容与服务端那一份相同的** —— 免得误删用户自己跑的
# 「便携 / 开发模式」守护进程写的令牌。
remove_user_mirrors() {
	local service_token="${DATA_DIR}/api-token"
	local home
	local token
	local uid
	[[ -f "${service_token}" ]] || return 0
	while read -r uid home; do
		[[ -n "${home}" ]] || continue
		token="${home}/.local/share/meshlink/api-token"
		if [[ -f "${token}" ]] && cmp -s "${token}" "${service_token}"; then
			log "删令牌镜像 ${token}"
			rm -f "${token}"
		fi
	done < <(getent passwd | awk -F: '$3 >= 1000 && $3 < 65534 {print $3 " " $6}')
}
remove_user_mirrors

# Web 控制台的静态资源（不是数据目录，卸载就该删）。
if [[ -d "${WEB_DIR}" ]]; then
	log "删 ${WEB_DIR}"
	rm -rf "${WEB_DIR}"
fi

if [[ "${PURGE}" == "1" ]]; then
	if [[ -d "${DATA_DIR}" ]]; then
		log "删数据目录 ${DATA_DIR}"
		rm -rf "${DATA_DIR}"
	fi
else
	log "保留数据目录 ${DATA_DIR}（要一起删就加 --purge）"
fi

if [[ "${KEEP_GROUP}" != "1" ]]; then
	if getent group "${ACCESS_GROUP}" >/dev/null 2>&1; then
		log "删 ${ACCESS_GROUP} 组"
		groupdel "${ACCESS_GROUP}" 2>/dev/null || delgroup "${ACCESS_GROUP}" 2>/dev/null || true
	fi
fi

log "卸载完了。"
