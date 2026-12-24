#!/bin/sh
#
# 用 zig 当 C 编译器，交叉检查 Linux / macOS 的目标（在本机 Windows 上就能编）。
#
#   # Linux
#   CC_x86_64_unknown_linux_gnu="sh scripts/zig-cc.sh x86_64-linux-gnu" \
#   AR_x86_64_unknown_linux_gnu="zig ar" \
#   CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="sh scripts/zig-cc.sh x86_64-linux-gnu" \
#     cargo check --target x86_64-unknown-linux-gnu --workspace
#
#   # macOS
#   CC_x86_64_apple_darwin="sh scripts/zig-cc.sh x86_64-macos-none" \
#   AR_x86_64_apple_darwin="zig ar" \
#   CARGO_TARGET_X86_64_APPLE_DARWIN_LINKER="sh scripts/zig-cc.sh x86_64-macos-none" \
#     cargo check --target x86_64-apple-darwin --workspace
#
# **为什么要这一层**：cc-rs 给编译器传的是 **Rust 三元组**
# （`--target=x86_64-unknown-linux-gnu`），zig 不认（它要 `x86_64-linux-gnu`）；
# 它还会传 `-march=x86-64`，zig 也不认（要 `-mcpu=x86_64`）。
# 这个脚本就做这两处改写，其余参数原样透传。
#
# 注意：**这只证明「代码能编」**，不等于真机验证 ——
# systemd / launchd 的运行时行为还得在真机上跑。
set -e

if [ $# -lt 1 ]; then
	echo "用法：$0 <zig 目标> [编译器参数...]" >&2
	echo "例：$0 x86_64-linux-gnu -O0 -c foo.c -o foo.o" >&2
	exit 2
fi

target=$1
shift

args=""
have_target=0
for a in "$@"; do
	case "$a" in
	# cc-rs 传的 Rust 三元组 → zig 认的目标写法。
	--target=*)
		a="--target=${target}"
		have_target=1
		;;
	# zig 不认 -march；`-march=x86-64` 对应 zig 的 `-mcpu=x86_64`
	#（注意 zig 用下划线，不是连字符）。其它 -march 值直接丢掉 ——
	# 目标已经由 --target 定下了 CPU 架构。
	-march=x86-64)
		a="-mcpu=x86_64"
		;;
	-march=*)
		continue
		;;
	esac
	args="$args '$a'"
done
# `cargo check` 不链接，但 build script 会编 C —— 没给 target 时补上。
if [ "$have_target" = "0" ]; then
	args="--target=${target} $args"
fi

eval "exec zig cc $args"
