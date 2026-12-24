#!/usr/bin/env bash
#
# meshlink 守护进程（Linux / systemd）安装脚本。
#
#   # 有桌面的机器：pkexec 弹一次管理员密码框
#   ./packaging/linux/install.sh --username alice
#
#   # 无桌面的机器（NAS）：sudo + --no-prompt
#   #   （--no-prompt 的意思是「脚本自己不提问」，sudo 那次密码还是要输；
#   #    没装 polkit 代理的机器 pkexec 会失败，必须走 sudo）
#   sudo ./packaging/linux/install.sh --no-prompt \
#       --username alice
#
# 装完：
#   systemctl status meshlinkd
#   journalctl -u meshlinkd -f
#   meshlink --data-dir /var/lib/meshlink devices      # meshlink 组的成员不用 sudo
#
# 卸载：packaging/linux/uninstall.sh
#
set -euo pipefail

# ------------------------------------------------------------------ #
# 常量
# ------------------------------------------------------------------ #

readonly SERVICE="meshlinkd"
readonly UNIT_NAME="${SERVICE}.service"
readonly UNIT_PATH="/etc/systemd/system/${UNIT_NAME}"
readonly BIN_DIR="/usr/bin"
readonly DATA_DIR_DEFAULT="/var/lib/meshlink"
readonly ACCESS_GROUP="meshlink"
readonly API_ADDR="127.0.0.1:47832"
# Web 控制台的静态资源装这儿（守护进程按「exe 目录的 ../share/meshlink/web」找）。
readonly WEB_DIR="/usr/share/meshlink/web"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly SCRIPT_DIR
SCRIPT_PATH="${SCRIPT_DIR}/$(basename "${BASH_SOURCE[0]}")"
readonly SCRIPT_PATH
REPO_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"
readonly REPO_DIR
readonly UNIT_SRC="${SCRIPT_DIR}/${UNIT_NAME}"

# 原始参数（提权重入时要原样传回去）。
ORIG_ARGS=("$@")

# ------------------------------------------------------------------ #
# 变量
# ------------------------------------------------------------------ #

USERNAME=""
PASSWORD=""
REGISTER=0
DEVICE_NAME=""
DATA_DIR="${DATA_DIR_DEFAULT}"
BIN_SRC=""
BUILD=0
NO_PROMPT=0
NO_LOGIN=0
ACCESS_GROUP_ENABLED=1
# meshlink 组建出来没有（1 = 建出来了，单元里能写 Group=）。
ACCESS_GROUP_READY=0
WEB=1
WEB_SRC=""
# Web 资源装成功没有（装了才给单元加 --web）。
WEB_INSTALLED=0
ELEVATE="auto"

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

  --username <用户名>     登录用的账号（不给就交互问）
  --password <口令>       账号口令（不给就交互问；命令行里写会留在 shell 历史里）
  --register              账号不存在时**注册**一个（默认只登录）
  --device-name <名字>    本机在账号里的名字（默认按主机名自动取）
  --data-dir <目录>       数据目录，默认 ${DATA_DIR_DEFAULT}
  --bin-dir <目录>        预编译二进制所在目录（默认找仓库的 target/release）
  --web-dir <目录>        Web 控制台的静态资源（默认找 apps/web/dist）
  --build                 找不到二进制时现场 cargo 编译（需要 Rust 工具链）
  --no-prompt             不交互：没给账号就跳过登录，不报错
  --no-login              明确不登录（只把服务装好并自启）
  --no-web                不装 Web 控制台（只装守护进程）
  --no-access-group       不建 meshlink 组（普通用户用 CLI 就得 sudo）
  --elevate <方式>        提权方式：auto（默认）/ sudo / pkexec / none
  -h, --help              显示这个帮助

例子（NAS，无桌面）：
  sudo $0 --no-prompt --username alice

装完用浏览器打开 Web 控制台：
  meshlink --data-dir ${DATA_DIR_DEFAULT} web url
EOF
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
	--data-dir)
		[[ $# -ge 2 ]] || die "--data-dir 缺值"
		DATA_DIR="$2"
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
	--elevate)
		[[ $# -ge 2 ]] || die "--elevate 缺值"
		ELEVATE="$2"
		shift 2
		;;
	-h | --help)
		usage
		exit 0
		;;
	*) die "未知参数：$1（-h 看用法）" ;;
	esac
done

# ------------------------------------------------------------------ #
# 提权
# ------------------------------------------------------------------ #

# 发起这次安装的普通用户（提权之后才知道是谁）。
orig_user() {
	if [[ -n "${SUDO_USER:-}" ]]; then
		printf '%s\n' "${SUDO_USER}"
	elif [[ -n "${MESHLINK_ORIG_USER:-}" ]]; then
		printf '%s\n' "${MESHLINK_ORIG_USER}"
	else
		id -un
	fi
}

# 用另一种方式把自己重跑一遍（提权）。
reexec_as_root() {
	local runner="$1"
	log "需要管理员权限，用 ${runner} 重新执行"
	case "$runner" in
	sudo)
		exec sudo "${SCRIPT_PATH}" "${ORIG_ARGS[@]}"
		;;
	pkexec)
		# pkexec 会把环境清干净，原来的用户名得显式带过去。
		exec pkexec env "MESHLINK_ORIG_USER=$(orig_user)" "${SCRIPT_PATH}" "${ORIG_ARGS[@]}"
		;;
	*)
		die "不会用的提权方式：${runner}"
		;;
	esac
}

elevate_if_needed() {
	if [[ "$(id -u)" == "0" ]]; then
		return 0
	fi
	case "${ELEVATE}" in
	none)
		die "需要 root：加 sudo 跑，或者用 --elevate sudo / --elevate pkexec"
		;;
	sudo | pkexec)
		reexec_as_root "${ELEVATE}"
		;;
	auto)
		# 有图形会话就用 pkexec（弹 polkit 密码框），没有就用 sudo
		# （无桌面的 NAS 上没有 polkit 代理，pkexec 会直接失败）。
		if command -v pkexec >/dev/null 2>&1 &&
			[[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
			reexec_as_root pkexec
		fi
		if command -v sudo >/dev/null 2>&1; then
			reexec_as_root sudo
		fi
		die "这台机器上既没有 pkexec 也没有 sudo：请用 root 跑这个脚本"
		;;
	*)
		die "--elevate 只认 auto / sudo / pkexec / none"
		;;
	esac
}

elevate_if_needed

INSTALL_USER="$(orig_user)"
readonly INSTALL_USER

# ------------------------------------------------------------------ #
# 二进制
# ------------------------------------------------------------------ #

# 找一个装着 meshlinkd 的目录。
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

# 现场编译（NAS 上一般不这么做：交叉编译好拷过去更省事）。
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
# systemd 单元
# ------------------------------------------------------------------ #

# 按实际路径改单元里的 ExecStart / StateDirectory / Group。
render_unit() {
	local state_line
	local group_line
	local exec_start="${BIN_DIR}/meshlinkd run --data-dir ${DATA_DIR}"
	if [[ "${WEB_INSTALLED}" == "1" ]]; then
		exec_start="${exec_start} --web"
	fi
	if [[ "${ACCESS_GROUP_READY}" == "1" ]]; then
		group_line="$(grep '^Group=' "${UNIT_SRC}" || true)"
	else
		# 没建 meshlink 组 → 单元里不能写 Group=（组不存在 systemd 会起不来）。
		group_line="# Group=meshlink（没建 ${ACCESS_GROUP} 组，用这一行单元起不来）"
	fi
	if [[ "${DATA_DIR}" == "${DATA_DIR_DEFAULT}" ]]; then
		state_line="$(grep '^StateDirectory=' "${UNIT_SRC}" || true)"
	else
		# 数据目录不是 /var/lib/meshlink 的话 StateDirectory 用不上（它只认 /var/lib/<名字>），
		# 目录由脚本自己建。
		state_line="# StateDirectory=meshlink（数据目录改成了 ${DATA_DIR}，不用 systemd 建）"
	fi
	sed -e "s|^ExecStart=.*|ExecStart=${exec_start}|" \
		-e "s|^StateDirectory=.*|${state_line}|" \
		-e "s|^Group=.*|${group_line}|" \
		"${UNIT_SRC}"
}

# ------------------------------------------------------------------ #
# Web 控制台的静态资源
# ------------------------------------------------------------------ #

# 找 Web 控制台的静态资源目录（里面有 index.html）。
find_web_dir() {
	local dir
	for dir in "${WEB_SRC:-}" "${REPO_DIR}/apps/web/dist"; do
		[[ -n "${dir}" ]] || continue
		if [[ -f "${dir}/index.html" ]]; then
			printf '%s\n' "${dir}"
			return 0
		fi
	done
	return 1
}

# 把 Web 控制台的静态资源装到 ${WEB_DIR}。
#
# **守护进程按「exe 目录的 ../share/meshlink/web」找** ——
# 二进制在 /usr/bin/meshlinkd，所以就是 /usr/share/meshlink/web。
install_web_resources() {
	if [[ "${WEB}" != "1" ]]; then
		log "按要求不装 Web 控制台（--no-web）"
		return 0
	fi
	local src
	if ! src="$(find_web_dir)"; then
		warn "找不到 Web 控制台的静态资源（找过：${WEB_SRC:-未指定}、${REPO_DIR}/apps/web/dist）"
		warn "先跑 pnpm --filter @meshlink/web build，或者用 --web-dir 指一个目录"
		return 0
	fi
	log "装 Web 控制台的静态资源到 ${WEB_DIR}"
	mkdir -p "${WEB_DIR}"
	# 旧版本先清掉（文件名带哈希，留着会越攒越多）。
	find "${WEB_DIR}" -mindepth 1 -maxdepth 1 -exec rm -rf {} +
	cp -r "${src}/." "${WEB_DIR}/"
	WEB_INSTALLED=1
}

install_unit() {
	[[ -f "${UNIT_SRC}" ]] || die "找不到单元模板 ${UNIT_SRC}"
	local tmp
	tmp="$(mktemp)"
	render_unit >"${tmp}"
	log "写 systemd 单元 ${UNIT_PATH}"
	mkdir -p "$(dirname "${UNIT_PATH}")"
	install -m 0644 "${tmp}" "${UNIT_PATH}"
	rm -f "${tmp}"
}

install_binaries() {
	log "安装二进制到 ${BIN_DIR}"
	mkdir -p "${BIN_DIR}"
	install -m 0755 "${SRC_DIR}/meshlinkd" "${BIN_DIR}/meshlinkd"
	if [[ -x "${SRC_DIR}/meshlink" ]]; then
		install -m 0755 "${SRC_DIR}/meshlink" "${BIN_DIR}/meshlink"
	else
		warn "目录里没有 meshlink（CLI），装好之后自己跑一次 meshlink login --username ..."
	fi
}

# ------------------------------------------------------------------ #
# 起服务
# ------------------------------------------------------------------ #

start_service() {
	log "systemctl daemon-reload"
	systemctl daemon-reload
	log "systemctl enable --now ${SERVICE}（开机自启 + 现在就起）"
	systemctl enable --now "${SERVICE}"
	# restart：单元刚写过（第一次装、或者改了参数），光 start 不带新参数，
	# 老进程还在跑老配置。--now 带的 start 用的是**刚写进去**的单元，
	# 但服务之前就在跑的话 start 是 no-op，所以这里显式 restart。
	log "systemctl restart ${SERVICE}（让新单元参数生效）"
	systemctl restart "${SERVICE}"
}

# 守护进程把令牌写进数据目录之后才算起好了。
wait_for_token() {
	local _
	for _ in $(seq 1 40); do
		if [[ -s "${DATA_DIR}/api-token" ]]; then
			return 0
		fi
		sleep 0.5
	done
	return 1
}

# ------------------------------------------------------------------ #
# 登录账号
# ------------------------------------------------------------------ #

# 用 CLI 登录：它把请求发给守护进程的本地 API（${API_ADDR}），
# 由守护进程把凭据写进自己的数据目录。
#
# **为什么不再有「房间口令」**：账号体系下，设备靠账号进组，
# 凭据存在守护进程的数据目录里（不是 systemd 单元里）——
# 所以单元不用带任何组网参数，换账号也不用改单元。
login_via_cli() {
	local action="login"
	if [[ "${REGISTER}" == "1" ]]; then
		action="register"
	fi
	log "${action}：账号 ${USERNAME}"
	local out=""
	local _
	local -a cmd=("${BIN_DIR}/meshlink" "--data-dir" "${DATA_DIR}" "${action}" "--username" "${USERNAME}")
	if [[ -n "${PASSWORD}" ]]; then
		cmd+=("--password" "${PASSWORD}")
	fi
	if [[ -n "${DEVICE_NAME}" ]]; then
		cmd+=("--device-name" "${DEVICE_NAME}")
	fi
	for _ in $(seq 1 15); do
		if out="$("${cmd[@]}" 2>&1)"; then
			printf '%s\n' "${out}"
			return 0
		fi
		sleep 1
	done
	printf '%s\n' "${out}" >&2
	return 1
}

do_login() {
	if [[ "${NO_LOGIN}" == "1" ]]; then
		log "按要求不登录（--no-login）"
		return 0
	fi
	if [[ -z "${USERNAME}" ]]; then
		if [[ "${NO_PROMPT}" == "1" ]]; then
			warn "没给 --username，跳过登录（服务已经装好并自启）"
			warn "之后补上：sudo ${BIN_DIR}/meshlink --data-dir ${DATA_DIR} login --username <用户名>"
			return 0
		fi
		log "没给账号，交互问一下（--no-prompt 可跳过）"
		read -r -p "用户名：" USERNAME
		[[ -n "${USERNAME}" ]] || die "没给用户名"
		if [[ -z "${PASSWORD}" ]]; then
			read -r -s -p "口令：" PASSWORD
			printf '
'
		fi
	fi

	if ! wait_for_token; then
		warn "等不到 ${DATA_DIR}/api-token，守护进程可能没起来（看 journalctl -u ${SERVICE}）"
	fi

	if [[ ! -x "${BIN_DIR}/meshlink" ]]; then
		warn "没装 meshlink CLI，跳过登录（装好之后自己跑一次 meshlink login --username ...）"
		return 0
	fi
	login_via_cli || die "登录失败"
}

# ------------------------------------------------------------------ #
# 普通用户的读权限（meshlink 组）
# ------------------------------------------------------------------ #

# 给本机的**交互式用户**写一份令牌镜像。
#
# **为什么要有**：桌面端 / CLI 找令牌的顺序是「提权目录 → 自己家目录里的
# 非提权目录」。守护进程跑在 systemd 里（root），`$HOME` 是 root 的家目录 ——
# 不写镜像的话，桌面端永远找不到令牌（界面报「找不到本地 API 令牌文件」）。
#
# 这个子命令要 root（写进别人的 `0700` 家目录）——
# 脚本本身是 root 跑的，直接调就行。
refresh_client_mirrors() {
	log "给交互式用户写令牌镜像"
	if "${BIN_DIR}/meshlinkd" mirror; then
		return 0
	fi
	warn "写令牌镜像失败（桌面端可能连不上守护进程）"
	warn "可以手动跑一次：${BIN_DIR}/meshlinkd mirror"
}

# 建 meshlink 组（普通用户组）。
#
# **必须在写单元之前建**：单元里的 `Group=meshlink` 要求组存在，
# 否则 systemd 起不来（`Failed to determine group credentials`）。
#
# 返回 0 = 组可用；返回 1 = 没有组（单元里会把 Group= 那行注释掉）。
ensure_access_group() {
	if [[ "${ACCESS_GROUP_ENABLED}" != "1" ]]; then
		log "按要求不建 ${ACCESS_GROUP} 组（普通用户用 CLI 需要 sudo）"
		return 1
	fi
	if getent group "${ACCESS_GROUP}" >/dev/null 2>&1; then
		return 0
	fi
	groupadd --system "${ACCESS_GROUP}" 2>/dev/null ||
		addgroup --system "${ACCESS_GROUP}" 2>/dev/null ||
		true
	if getent group "${ACCESS_GROUP}" >/dev/null 2>&1; then
		log "建了 ${ACCESS_GROUP} 组"
		return 0
	fi
	warn "建不出 ${ACCESS_GROUP} 组：普通用户用 CLI 需要 sudo ${BIN_DIR}/meshlink ..."
	return 1
}

setup_access_group() {
	if [[ "${ACCESS_GROUP_READY}" != "1" ]]; then
		return 0
	fi

	# 数据目录：组可读、其它人不可读。
	if [[ -d "${DATA_DIR}" ]]; then
		chgrp -R "${ACCESS_GROUP}" "${DATA_DIR}" 2>/dev/null || true
		chmod 0750 "${DATA_DIR}" 2>/dev/null || true
	fi
	# 令牌 / 配置 / 日志：组可读。
	# 注意：令牌 = 本机 meshlink 的控制权，账号凭据也在里面 —— 只给可信账号。
	local f
	for f in "${DATA_DIR}/api-token" "${DATA_DIR}/meshlinkd.log" "${DATA_DIR}/config.json"; do
		if [[ -f "${f}" ]]; then
			chgrp "${ACCESS_GROUP}" "${f}" 2>/dev/null || true
			chmod 0640 "${f}" 2>/dev/null || true
		fi
	done

	if [[ -n "${INSTALL_USER}" && "${INSTALL_USER}" != "root" ]] &&
		id -u "${INSTALL_USER}" >/dev/null 2>&1; then
		if id -nG "${INSTALL_USER}" 2>/dev/null | tr ' ' '\n' | grep -qx "${ACCESS_GROUP}"; then
			log "${INSTALL_USER} 已经在 ${ACCESS_GROUP} 组里"
		else
			usermod -aG "${ACCESS_GROUP}" "${INSTALL_USER}" 2>/dev/null ||
				addgroup "${ACCESS_GROUP}" "${INSTALL_USER}" 2>/dev/null ||
				warn "把 ${INSTALL_USER} 加进 ${ACCESS_GROUP} 组失败"
			log "已经把 ${INSTALL_USER} 加进 ${ACCESS_GROUP} 组（**要重新登录**才生效）"
		fi
	fi
	return 0
}

# ------------------------------------------------------------------ #
# 主流程
# ------------------------------------------------------------------ #

log "开始安装 meshlink（Linux / systemd）"

if [[ ! -c /dev/net/tun ]]; then
	warn "/dev/net/tun 不在：守护进程建不了虚拟网卡"
	warn "先装 tun 模块：modprobe tun（并写进 /etc/modules-load.d/tun.conf 免得重启后没了）"
fi

install_binaries
install_web_resources
# **先建组再写单元**：单元里的 `Group=meshlink` 要求组存在，
# 否则 systemd 直接起不来（`Failed to determine group credentials`）。
if ensure_access_group; then
	ACCESS_GROUP_READY=1
fi
install_unit
start_service
do_login
refresh_client_mirrors
setup_access_group

log "装好了。"
log "  服务      systemctl status ${SERVICE}"
log "  日志      journalctl -u ${SERVICE} -f"
log "  本地 API  ${API_ADDR}（只监听 127.0.0.1）"
log "  数据目录  ${DATA_DIR}"
log "  设备列表  ${BIN_DIR}/meshlink --data-dir ${DATA_DIR} devices"
if [[ "${WEB_INSTALLED}" == "1" ]]; then
	log "  Web 控制台  ${BIN_DIR}/meshlink --data-dir ${DATA_DIR} web url"
fi
log "  卸载      ${SCRIPT_DIR}/uninstall.sh"
