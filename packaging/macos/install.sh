#!/usr/bin/env bash
#
# meshlink 守护进程（macOS / LaunchDaemon）安装脚本。
#
#   ./packaging/macos/install.sh --username alice
#
# 管理员密码：**v1 每次安装都要输一次**（osascript 弹窗）。
#   免 root 的正路是「Developer ID 签名 + NetworkExtension（用户态 utun）」，
#   那需要付费的开发者账号与苹果审核，本轮不做 —— 见 platform-report.md。
#   已经用 sudo 跑这个脚本的话就不用再输密码（已经是 root 了）。
#
# 装完：
#   sudo launchctl print system/cn.meshlink.daemon | head -20
#   tail -f "/Library/Logs/meshlink/meshlinkd.out.log"
#   /usr/local/bin/meshlink --data-dir "/Library/Application Support/meshlink" devices
#
# 卸载：packaging/macos/uninstall.sh
#
set -euo pipefail

# ------------------------------------------------------------------ #
# 常量
# ------------------------------------------------------------------ #

readonly LABEL="cn.meshlink.daemon"
readonly BIN_DIR="/usr/local/bin"
readonly DATA_DIR="/Library/Application Support/meshlink"
readonly LOG_DIR="/Library/Logs/meshlink"
readonly ACCESS_GROUP="meshlink"
# Web 控制台的静态资源装这儿（守护进程按「exe 目录的 ../share/meshlink/web」找）。
readonly WEB_DIR="/usr/local/share/meshlink/web"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly SCRIPT_DIR
PLIST_SRC="${SCRIPT_DIR}/${LABEL}.plist"
readonly PLIST_SRC
REPO_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"
readonly REPO_DIR

# ------------------------------------------------------------------ #
# 变量
# ------------------------------------------------------------------ #

USERNAME=""
PASSWORD=""
REGISTER=0
DEVICE_NAME=""
BIN_SRC=""
BUILD=0
NO_PROMPT=0
NO_LOGIN=0
ACCESS_GROUP_ENABLED=1
WEB=1
WEB_SRC=""
# Web 资源装成功没有（装了才给 plist 加 --web）。
WEB_INSTALLED=0

# ------------------------------------------------------------------ #
# 小工具
# ------------------------------------------------------------------ #

log() { printf '\033[36m[meshlink]\033[0m %s\n' "$*"; }
warn() { printf '\033[33m[meshlink]\033[0m %s\n' "$*" >&2; }
die() {
	printf '\033[31m[meshlink] %s\033[0m\n' "$*" >&2
	exit 1
}

usage() {
	cat <<EOF
用法：$(basename "$0") [选项]

  --username <用户名>    登录用的账号（不给就交互问）
  --password <口令>      账号口令（不给就交互问；命令行里写会留在 shell 历史里）
  --register             账号不存在时**注册**一个（默认只登录）
  --device-name <名字>   本机在账号里的名字（默认按主机名自动取）
  --bin-dir <目录>        预编译二进制所在目录（默认找仓库的 target/release）
  --web-dir <目录>        Web 控制台的静态资源（默认找 apps/web/dist）
  --build                 找不到二进制时现场 cargo 编译（需要 Rust 工具链）
  --no-prompt             不交互：没给账号就跳过登录，不报错
  --no-login              明确不登录（只把服务装好并自启）
  --no-web                不装 Web 控制台（只装守护进程）
  --no-access-group       不建 meshlink 组（普通用户用 CLI 就得 sudo）
  -h, --help              显示这个帮助

注意：macOS 上每次安装都要输一次管理员密码（v1 的取舍，免 root 要 Developer ID + NetworkExtension）。
EOF
}

# 把一段文本转义成能塞进 AppleScript 字符串字面量的形式。
#
# AppleScript 的字符串里：反斜杠要写成两个（\\）、双引号要写成 \"、
# 换行不能留裸的（要写成 \n）。少转义一个，osascript 就报
# "Expected end of string but got identifier"。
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

# ------------------------------------------------------------------ #
# 参数
# ------------------------------------------------------------------ #

while [[ $# -gt 0 ]]; do
	case "$1" in
	--username)
		[[ $# -ge 2 ]] || die "--username 缺值"
		USERNAME="$2"
		shift 2
		;;
	--password)
		[[ $# -ge 2 ]] || die "--password 缺值"
		PASSWORD="$2"
		shift 2
		;;
	--register)
		REGISTER=1
		shift
		;;
	--device-name)
		[[ $# -ge 2 ]] || die "--device-name 缺值"
		DEVICE_NAME="$2"
		shift 2
		;;
	--web-dir)
		[[ $# -ge 2 ]] || die "--web-dir 缺值"
		WEB_SRC="$2"
		shift 2
		;;
	--bin-dir)
		[[ $# -ge 2 ]] || die "--bin-dir 缺值"
		BIN_SRC="$2"
		shift 2
		;;
	--build)
		BUILD=1
		shift
		;;
	--no-prompt)
		NO_PROMPT=1
		shift
		;;
	--no-login)
		NO_LOGIN=1
		shift
		;;
	--no-web)
		WEB=0
		shift
		;;
	--no-access-group)
		ACCESS_GROUP_ENABLED=0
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

# 发起这次安装的普通用户。
orig_user() {
	if [[ -n "${SUDO_USER:-}" ]]; then
		printf '%s\n' "${SUDO_USER}"
	else
		id -un
	fi
}

# ------------------------------------------------------------------ #
# 二进制
# ------------------------------------------------------------------ #

find_bin_dir() {
	local dir
	for dir in "${BIN_SRC:-}" "${REPO_DIR}/target/release" "${REPO_DIR}/target/debug" "${SCRIPT_DIR}"; do
		[[ -n "${dir}" ]] || continue
		if [[ -x "${dir}/meshlinkd" ]]; then
			printf '%s\n' "${dir}"
			return 0
		fi
	done
	return 1
}

build_binaries() {
	if ! command -v cargo >/dev/null 2>&1; then
		die "找不到 meshlinkd 二进制，也没装 cargo（用 --bin-dir 指到预编译的目录）"
	fi
	log "现场编译 meshlinkd 与 meshlink（要几分钟）"
	(
		cd "${REPO_DIR}"
		cargo build --release -p meshlink-daemon -p meshlink-cli
	)
	BIN_SRC="${REPO_DIR}/target/release"
}

resolve_binaries() {
	local src
	if ! src="$(find_bin_dir)"; then
		if [[ "${BUILD}" == "1" ]]; then
			build_binaries
			src="${REPO_DIR}/target/release"
		else
			die "找不到 meshlinkd 二进制：用 --bin-dir 指目录，或加 --build 现场编译"
		fi
	fi
	SRC_DIR="${src}"
	readonly SRC_DIR
	log "用 ${SRC_DIR} 里的二进制"
}

resolve_binaries

# ------------------------------------------------------------------ #
# 组网参数
# ------------------------------------------------------------------ #

if [[ "${NO_LOGIN}" != "1" && -z "${USERNAME}" ]]; then
	if [[ "${NO_PROMPT}" == "1" ]]; then
		warn "没给 --username，跳过登录（服务照样装好并自启）"
	else
		log "没给账号，交互问一下（--no-prompt 可跳过）"
		read -r -p "用户名：" USERNAME
		[[ -n "${USERNAME}" ]] || die "没给用户名"
		if [[ -z "${PASSWORD}" ]]; then
			read -r -s -p "口令：" PASSWORD
			printf '
'
		fi
	fi
fi

# ------------------------------------------------------------------ #
# 特权载荷
# ------------------------------------------------------------------ #

# 生成特权脚本（root 身份跑）。
#
# 传参的方式：**值写进文件**，脚本按固定文件名读。
# 这样房间口令里的空格、引号、中文都不用跟两层转义较劲
# （一层 shell、一层 AppleScript）。
write_payload() {
	local payload="$1"
	cat >"${payload}" <<'PAYLOAD'
#!/bin/sh
# 由 packaging/macos/install.sh 生成；以 root 身份执行。
set -e

DIR="$1"
SRC_DAEMON="$DIR/meshlinkd"
SRC_CLI="$DIR/meshlink"
PLIST_SRC="$DIR/cn.meshlink.daemon.plist"
USERNAME="$(cat "$DIR/username")"
PASSWORD="$(cat "$DIR/password")"
DEVICE_NAME="$(cat "$DIR/device_name")"
REGISTER="$(cat "$DIR/register")"
INSTALL_USER="$(cat "$DIR/user")"
ACCESS_GROUP="$(cat "$DIR/group")"
DO_LOGIN="$(cat "$DIR/do_login")"
DO_GROUP="$(cat "$DIR/do_group")"
WEB_DIR="$(cat "$DIR/web_dir")"
WEB_INSTALLED="$(cat "$DIR/web_installed")"

BIN_DIR="/usr/local/bin"
DATA_DIR="/Library/Application Support/meshlink"
LOG_DIR="/Library/Logs/meshlink"
PLIST_DST="/Library/LaunchDaemons/cn.meshlink.daemon.plist"
LABEL="cn.meshlink.daemon"

echo "[meshlink] 安装二进制到 $BIN_DIR"
mkdir -p "$BIN_DIR"
/usr/bin/install -m 0755 "$SRC_DAEMON" "$BIN_DIR/meshlinkd"
if [ -f "$SRC_CLI" ]; then
	/usr/bin/install -m 0755 "$SRC_CLI" "$BIN_DIR/meshlink"
else
	echo "[meshlink] 警告：没装 meshlink CLI，跳过 join"
fi

# Gatekeeper：从网上下载的二进制会带 quarantine 属性，
# launchd 启动它会报「无法验证开发者」。去掉。
/usr/bin/xattr -d com.apple.quarantine "$BIN_DIR/meshlinkd" 2>/dev/null || true
if [ -f "$BIN_DIR/meshlink" ]; then
	/usr/bin/xattr -d com.apple.quarantine "$BIN_DIR/meshlink" 2>/dev/null || true
fi

echo "[meshlink] 写 LaunchDaemon $PLIST_DST"
mkdir -p "$LOG_DIR"
chmod 0755 "$LOG_DIR"
/usr/bin/install -m 0644 "$PLIST_SRC" "$PLIST_DST"
/usr/sbin/chown root:wheel "$PLIST_DST"
chmod 0644 "$PLIST_DST"

# Web 控制台的静态资源（装了才给 plist 加 --web）。
#
# **守护进程按「exe 目录的 ../share/meshlink/web」找** ——
# 二进制在 /usr/local/bin/meshlinkd，所以就是 /usr/local/share/meshlink/web。
if [ "$WEB_INSTALLED" = "1" ] && [ -d "$DIR/web" ]; then
	echo "[meshlink] 装 Web 控制台的静态资源到 $WEB_DIR"
	mkdir -p "$WEB_DIR"
	find "$WEB_DIR" -mindepth 1 -maxdepth 1 -exec rm -rf {} +
	cp -R "$DIR/web/." "$WEB_DIR/"
	chmod -R a+rX "$WEB_DIR"
	# 给 ProgramArguments 加上 --web（用 awk，BSD sed 的替换里不好写换行）。
	awk '
		!done && /<\/array>/ {
			print "\t\t<string>--web</string>"
			done = 1
		}
		{ print }
	' "$PLIST_DST" >"$PLIST_DST.tmp"
	mv "$PLIST_DST.tmp" "$PLIST_DST"
	chmod 0644 "$PLIST_DST"
fi

echo "[meshlink] 重载 launchd"
# 已经加载过的话 bootstrap 会报 "service already loaded"，先停掉。
/bin/launchctl bootout "system/$LABEL" >/dev/null 2>&1 || true
/bin/launchctl bootstrap system "$PLIST_DST"
/bin/launchctl enable "system/$LABEL"
/bin/launchctl kickstart -k "system/$LABEL"

# 等守护进程把令牌写进数据目录（最多 30 秒）。
i=0
while [ "$i" -lt 60 ]; do
	if [ -s "$DATA_DIR/api-token" ]; then
		break
	fi
	i=$((i + 1))
	sleep 0.5
done

# 登录：CLI 把请求发给守护进程的本地 API，由守护进程把凭据写进自己的数据目录。
if [ "$DO_LOGIN" = "1" ] && [ -n "$USERNAME" ] && [ -x "$BIN_DIR/meshlink" ]; then
	ACTION="login"
	if [ "$REGISTER" = "1" ]; then
		ACTION="register"
	fi
	echo "[meshlink] $ACTION：账号 $USERNAME"
	j=0
	while [ "$j" -lt 15 ]; do
		if [ -n "$PASSWORD" ]; then
			"$BIN_DIR/meshlink" --data-dir "$DATA_DIR" "$ACTION" \
				--username "$USERNAME" --password "$PASSWORD" && break
		else
			"$BIN_DIR/meshlink" --data-dir "$DATA_DIR" "$ACTION" \
				--username "$USERNAME" && break
		fi
		j=$((j + 1))
		sleep 1
	done
else
	echo "[meshlink] 跳过登录"
fi

# meshlink 组：让普通用户能读令牌与日志（用 CLI 不用 sudo）。
# 注意：组成员能读 api-token = 能控制本机 meshlink，也能读到 config.json
# 里的账号凭据 —— 只给可信账号。
if [ "$DO_GROUP" = "1" ] && [ -n "$INSTALL_USER" ] && [ "$INSTALL_USER" != "root" ]; then
	if ! /usr/bin/dscl . -read "/Groups/$ACCESS_GROUP" >/dev/null 2>&1; then
		gid=$(/usr/bin/dscl . -list /Groups | /usr/bin/awk '$2 ~ /^[0-9]+$/ { print $2 }' | /usr/bin/sort -n | /usr/bin/tail -1)
		gid=$((gid + 1))
		/usr/bin/dscl . -create "/Groups/$ACCESS_GROUP" "$ACCESS_GROUP" >/dev/null
		/usr/bin/dscl . -create "/Groups/$ACCESS_GROUP" PrimaryGroupID "$gid"
		/usr/bin/dscl . -create "/Groups/$ACCESS_GROUP" GroupMembership "$ACCESS_GROUP"
	fi
	/usr/sbin/dseditgroup -o edit -a "$INSTALL_USER" -t user "$ACCESS_GROUP" ||
		echo "[meshlink] 警告：把 $INSTALL_USER 加进 $ACCESS_GROUP 组失败"
	if [ -d "$DATA_DIR" ]; then
		/usr/sbin/chgrp -R "$ACCESS_GROUP" "$DATA_DIR" 2>/dev/null || true
		chmod 0750 "$DATA_DIR" 2>/dev/null || true
		chmod 0640 "$DATA_DIR/api-token" 2>/dev/null || true
		chmod 0640 "$DATA_DIR/meshlinkd.log" 2>/dev/null || true
		chmod 0640 "$DATA_DIR/config.json" 2>/dev/null || true
	fi
	echo "[meshlink] $INSTALL_USER 已加入 $ACCESS_GROUP 组（**要重新登录**才生效）"
fi

echo "[meshlink] 当前状态："
/bin/launchctl print "system/$LABEL" 2>&1 | /usr/bin/head -20 || true
PAYLOAD
	chmod 0700 "${payload}"
}

# 跑特权载荷：已经是 root 就直接跑，否则用 osascript 弹管理员密码。
run_privileged() {
	local payload="$1"
	local out="$2"
	local cmd
	# 路径里没有空格（mktemp 出来的），但 apple_escape 兜底处理引号与反斜杠。
	cmd="/bin/sh ${payload} ${WORK_DIR} > ${out} 2>&1"
	if [[ "$(id -u)" == "0" ]]; then
		if ! /bin/sh "${payload}" "${WORK_DIR}" >"${out}" 2>&1; then
			cat "${out}" >&2 || true
			return 1
		fi
	else
		log "弹管理员密码框（v1 的取舍：每次安装都要输一次）"
		if ! osascript -e "do shell script \"$(apple_escape "${cmd}")\" with administrator privileges"; then
			cat "${out}" >&2 || true
			return 1
		fi
	fi
	cat "${out}"
	return 0
}

# ------------------------------------------------------------------ #
# 主流程
# ------------------------------------------------------------------ #

WORK_DIR="$(mktemp -d)"
readonly WORK_DIR
cleanup() { rm -rf "${WORK_DIR}"; }
trap cleanup EXIT

PAYLOAD="${WORK_DIR}/payload.sh"
OUT="${WORK_DIR}/payload.out"

write_payload "${PAYLOAD}"

# 把要装的东西和要传的值都放进工作目录（路径里没有空格，root 读得到）。
cp "${SRC_DIR}/meshlinkd" "${WORK_DIR}/meshlinkd"
if [[ -x "${SRC_DIR}/meshlink" ]]; then
	cp "${SRC_DIR}/meshlink" "${WORK_DIR}/meshlink"
else
	warn "目录里没有 meshlink（CLI），装完自己跑一次 meshlink login --username ..."
fi
cp "${PLIST_SRC}" "${WORK_DIR}/${LABEL}.plist"

# Web 控制台的静态资源（找到就装到 ${WEB_DIR}，没找到就只装守护进程）。
if [[ "${WEB}" == "1" ]]; then
	web_src=""
	for dir in "${WEB_SRC:-}" "${REPO_DIR}/apps/web/dist"; do
		[[ -n "${dir}" ]] || continue
		if [[ -f "${dir}/index.html" ]]; then
			web_src="${dir}"
			break
		fi
	done
	if [[ -n "${web_src}" ]]; then
		log "Web 控制台的静态资源：${web_src}"
		mkdir -p "${WORK_DIR}/web"
		cp -r "${web_src}/." "${WORK_DIR}/web/"
		WEB_INSTALLED=1
	else
		warn "找不到 Web 控制台的静态资源（找过：${WEB_SRC:-未指定}、${REPO_DIR}/apps/web/dist）"
		warn "先跑 pnpm --filter @meshlink/web build，或者用 --web-dir 指一个目录"
	fi
fi
printf '%s' "${USERNAME}" >"${WORK_DIR}/username"
printf '%s' "${PASSWORD}" >"${WORK_DIR}/password"
printf '%s' "${DEVICE_NAME}" >"${WORK_DIR}/device_name"
printf '%s' "${REGISTER}" >"${WORK_DIR}/register"
printf '%s' "$(orig_user)" >"${WORK_DIR}/user"
printf '%s' "${ACCESS_GROUP}" >"${WORK_DIR}/group"
printf '%s' "${WEB_DIR}" >"${WORK_DIR}/web_dir"
printf '%s' "${WEB_INSTALLED}" >"${WORK_DIR}/web_installed"
if [[ "${NO_LOGIN}" == "1" || -z "${USERNAME}" ]]; then
	printf 'no' >"${WORK_DIR}/do_login"
else
	printf 'yes' >"${WORK_DIR}/do_login"
fi
if [[ "${ACCESS_GROUP_ENABLED}" == "1" ]]; then
	printf 'yes' >"${WORK_DIR}/do_group"
else
	printf 'no' >"${WORK_DIR}/do_group"
fi

log "开始安装 meshlink（macOS / LaunchDaemon）"
run_privileged "${PAYLOAD}" "${OUT}" ||
	die "安装失败（上面的输出是特权脚本跑出来的）"

log "装好了。"
log "  服务      sudo launchctl print system/${LABEL} | head -20"
log "  日志      tail -f \"${LOG_DIR}/meshlinkd.out.log\""
log "  数据目录  ${DATA_DIR}"
log "  设备列表  ${BIN_DIR}/meshlink --data-dir \"${DATA_DIR}\" devices"
if [[ "${WEB_INSTALLED}" == "1" ]]; then
	log "  Web 控制台  ${BIN_DIR}/meshlink --data-dir \"${DATA_DIR}\" web url"
fi
log "  卸载      ${SCRIPT_DIR}/uninstall.sh"
