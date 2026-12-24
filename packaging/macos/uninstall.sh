#!/usr/bin/env bash
#
# meshlink 守护进程（macOS / LaunchDaemon）卸载脚本。
#
#   ./packaging/macos/uninstall.sh            # 保留数据目录（节点 ID、房间配置还在）
#   ./packaging/macos/uninstall.sh --purge    # 连数据目录一起删（= 彻底重来）
#
# 做的事：
#   launchctl bootout system/cn.meshlink.daemon   （停服务）
#   launchctl disable system/cn.meshlink.daemon   （取消自启）
#   删 /Library/LaunchDaemons/cn.meshlink.daemon.plist
#   删 /usr/local/bin/meshlinkd 与 /usr/local/bin/meshlink
#   --purge 时再删 "/Library/Application Support/meshlink" 与 /Library/Logs/meshlink
#
# 同样要输一次管理员密码（v1 的取舍）。
#
set -euo pipefail

readonly ACCESS_GROUP="meshlink"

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

  --purge       连数据目录与日志目录一起删
  --keep-group  不删 ${ACCESS_GROUP} 组
  -h, --help    显示这个帮助
EOF
}

while [[ $# -gt 0 ]]; do
	case "$1" in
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

[[ "$(uname -s)" == "Darwin" ]] || die "这个脚本只能在 macOS 上跑"

# AppleScript 字符串的转义（反斜杠、双引号、换行）。
apple_escape() {
	printf '%s' "$1" |
		sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' |
		awk '
      BEGIN { first = 1 }
      {
        if (!first) printf "\\n"
        printf "%s", $0
        first = 0
      }
    '
}

WORK_DIR="$(mktemp -d)"
readonly WORK_DIR
cleanup() { rm -rf "${WORK_DIR}"; }
trap cleanup EXIT

PAYLOAD="${WORK_DIR}/payload.sh"
OUT="${WORK_DIR}/payload.out"

cat >"${PAYLOAD}" <<'PAYLOAD'
#!/bin/sh
# 由 packaging/macos/uninstall.sh 生成；以 root 身份执行。
set -e

DIR="$1"
PURGE="$(cat "$DIR/purge")"
KEEP_GROUP="$(cat "$DIR/keep_group")"

LABEL="cn.meshlink.daemon"
BIN_DIR="/usr/local/bin"
DATA_DIR="/Library/Application Support/meshlink"
LOG_DIR="/Library/Logs/meshlink"
WEB_DIR="/usr/local/share/meshlink/web"
PLIST_DST="/Library/LaunchDaemons/cn.meshlink.daemon.plist"
ACCESS_GROUP="meshlink"

echo "[meshlink] 停服务"
/bin/launchctl bootout "system/$LABEL" >/dev/null 2>&1 || true
/bin/launchctl disable "system/$LABEL" >/dev/null 2>&1 || true

if [ -f "$PLIST_DST" ]; then
	echo "[meshlink] 删 $PLIST_DST"
	rm -f "$PLIST_DST"
fi

for bin in "$BIN_DIR/meshlinkd" "$BIN_DIR/meshlink"; do
	if [ -f "$bin" ]; then
		echo "[meshlink] 删 $bin"
		rm -f "$bin"
	fi
done

# Web 控制台的静态资源（不是数据目录，卸载就该删）。
if [ -d "$WEB_DIR" ]; then
	echo "[meshlink] 删 $WEB_DIR"
	rm -rf "$WEB_DIR"
fi

if [ "$PURGE" = "yes" ]; then
	for dir in "$DATA_DIR" "$LOG_DIR"; do
		if [ -d "$dir" ]; then
			echo "[meshlink] 删 $dir"
			rm -rf "$dir"
		fi
	done
else
	echo "[meshlink] 保留数据目录 $DATA_DIR（要一起删就加 --purge）"
fi

if [ "$KEEP_GROUP" != "yes" ]; then
	if /usr/bin/dscl . -read "/Groups/$ACCESS_GROUP" >/dev/null 2>&1; then
		echo "[meshlink] 删 $ACCESS_GROUP 组"
		/usr/bin/dscl . -delete "/Groups/$ACCESS_GROUP" || true
	fi
fi
PAYLOAD
chmod 0700 "${PAYLOAD}"

if [[ "${PURGE}" == "1" ]]; then
	printf 'yes' >"${WORK_DIR}/purge"
else
	printf 'no' >"${WORK_DIR}/purge"
fi
if [[ "${KEEP_GROUP}" == "1" ]]; then
	printf 'yes' >"${WORK_DIR}/keep_group"
else
	printf 'no' >"${WORK_DIR}/keep_group"
fi

cmd="/bin/sh ${PAYLOAD} ${WORK_DIR} > ${OUT} 2>&1"
if [[ "$(id -u)" == "0" ]]; then
	if ! /bin/sh "${PAYLOAD}" "${WORK_DIR}" >"${OUT}" 2>&1; then
		cat "${OUT}" >&2 || true
		die "卸载失败"
	fi
else
	log "弹管理员密码框"
	if ! osascript -e "do shell script \"$(apple_escape "${cmd}")\" with administrator privileges"; then
		cat "${OUT}" >&2 || true
		die "卸载失败"
	fi
fi
cat "${OUT}"

log "卸载完了。"
