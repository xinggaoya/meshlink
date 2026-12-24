#!/usr/bin/env bash
#
# 在 CI 里打安卓 APK（arm64 + armv7，常见手机的两套 ABI）。
#
# 用法：bash scripts/ci/build-android.sh [版本号]
#
# ## 为什么用 `pnpm tauri android build`
#
# 就是用它。这条命令会做三件事：
#
# 1. 生成 `gen/android` 里那些**不入库**的文件（`tauri.settings.gradle`、
#    `app/tauri.build.gradle.kts`、`app/tauri.properties`、
#    `app/src/main/assets/tauri.conf.json`）——
#    `tauri.settings.gradle` 里存着本机的绝对路径，CI 上必须重新生成；
# 2. 把 Rust 交叉编译到安卓的 target，并把 `.so` 放进 `jniLibs`；
# 3. 调 gradle 打包。
#
# 手工做这三步（`scripts/build-android.ps1` 的「手工模式」）在 Windows 上是
# 因为符号链接要管理员权限；Linux 上没有那个问题。
#
# ## 环境
#
# GitHub 的 Ubuntu runner 自带 Android SDK 与 NDK（`ANDROID_HOME` 已经指好），
# JDK 也在（但 `JAVA_HOME` 不一定指到它）。所以 NDK 与 JDK 要自己找。
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

version="${1:-}"

fail() {
  echo "::error::$1"
  exit 1
}

# ── ANDROID_HOME ────────────────────────────────────────────────
if [[ -z "${ANDROID_HOME:-}" ]]; then
  for candidate in "${ANDROID_SDK_ROOT:-}" "${ANDROID_NDK_ROOT:-}" \
    "$HOME/Android/Sdk" "$HOME/Library/Android/sdk" /usr/local/lib/android/sdk; do
    if [[ -n "$candidate" && -d "$candidate" ]]; then
      export ANDROID_HOME="$candidate"
      break
    fi
  done
fi
[[ -n "${ANDROID_HOME:-}" ]] || fail "找不到 Android SDK（ANDROID_HOME 没设，常见位置也没有）。"
export ANDROID_SDK_ROOT="$ANDROID_HOME"

# ── NDK_HOME ───────────────────────────────────────────────────
# 取已装版本里**最高**的那个（不是随便挑一个 —— NDK 版本不同，链接行为不同）。
if [[ -z "${NDK_HOME:-}" || ! -d "${NDK_HOME:-}" ]]; then
  ndk=""
  for dir in "$ANDROID_HOME"/ndk/*/; do
    [[ -d "$dir" ]] || continue
    if [[ -z "$ndk" ]]; then
      ndk="$dir"
      continue
    fi
    newest="$(printf '%s\n%s\n' "$(basename "$ndk")" "$(basename "$dir")" | sort -V | tail -1)"
    if [[ "$newest" == "$(basename "$dir")" ]]; then
      ndk="$dir"
    fi
  done
  [[ -n "$ndk" ]] || fail "$ANDROID_HOME/ndk 下没有 NDK。装一个：sdkmanager --install 'ndk/27.2.12479018'"
  export NDK_HOME="$ndk"
fi

# ── JAVA_HOME ──────────────────────────────────────────────────
if [[ -z "${JAVA_HOME:-}" || ! -x "${JAVA_HOME:-}/bin/javac" ]]; then
  for candidate in "${JAVA_HOME_17_X64:-}" "${JAVA_HOME_11_X64:-}" \
    /usr/lib/jvm/java-17-openjdk-amd64 /usr/lib/jvm/java-21-openjdk-amd64; do
    if [[ -n "$candidate" && -x "$candidate/bin/javac" ]]; then
      export JAVA_HOME="$candidate"
      break
    fi
  done
fi
[[ -x "${JAVA_HOME:-}/bin/javac" ]] || fail "找不到 JDK（装一个：sudo apt-get install -y openjdk-17-jdk）"

echo "==> ANDROID_HOME = $ANDROID_HOME"
echo "==> NDK_HOME    = $NDK_HOME"
echo "==> JAVA_HOME   = $JAVA_HOME"

# ── Rust 的安卓 target ─────────────────────────────────────────
rustup target add aarch64-linux-android armv7-linux-androideabi

# ── 调试证书 ───────────────────────────────────────────────────
# 没配正式证书时用调试证书：**不签名的 APK 装不上**。
# 代价是「调试证书签的包装不上正式签名的包」—— 换正式证书时用户得先卸载。
debug_keystore="$HOME/.android/debug.keystore"
if [[ ! -f "$debug_keystore" ]]; then
  mkdir -p "$HOME/.android"
  "$JAVA_HOME/bin/keytool" -genkeypair -v \
    -keystore "$debug_keystore" -storepass android -keypass android \
    -alias androiddebugkey -keyalg RSA -keysize 2048 -validity 10000 \
    -dname 'CN=Android Debug,O=Android,C=US' >/dev/null 2>&1
  echo "==> 生成了调试证书 $debug_keystore"
fi

# ── 打 APK ─────────────────────────────────────────────────────
cd "$repo_root/apps/android"
pnpm tauri android build --ci --apk --target aarch64 armv7

# ── 产物 ───────────────────────────────────────────────────────
apk_root="$repo_root/apps/android/src-tauri/gen/android/app/build/outputs/apk"
if [[ ! -d "$apk_root" ]]; then
  fail "没找到 APK 输出目录：$apk_root"
fi
apk="$(find "$apk_root" -name '*.apk' -path '*release*' | head -1)"
[[ -n "$apk" ]] || fail "在 $apk_root 下没找到 release 的 APK。"
echo "==> 产物：$apk"
