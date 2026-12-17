#!/bin/sh
set -eu

DIR="$(cd "$(dirname "$0")" && pwd)"

find_ndk_clang() {
    if [ -n "${NDK_CLANG:-}" ] && [ -x "$NDK_CLANG" ]; then
        echo "$NDK_CLANG"
        return 0
    fi
    ndk="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
    if [ -n "$ndk" ]; then
        for host in darwin-x86_64 darwin-arm64 linux-x86_64; do
            cand="$ndk/toolchains/llvm/prebuilt/$host/bin/aarch64-linux-android28-clang"
            if [ -x "$cand" ]; then
                echo "$cand"
                return 0
            fi
        done
    fi
    if command -v aarch64-linux-android28-clang >/dev/null 2>&1; then
        command -v aarch64-linux-android28-clang
        return 0
    fi
    return 1
}

NDK_CLANG="$(find_ndk_clang || true)"
if [ -z "$NDK_CLANG" ] || [ ! -x "$NDK_CLANG" ]; then
    echo "Android NDK clang not found. Set NDK_CLANG or ANDROID_NDK_HOME / ANDROID_NDK_ROOT." >&2
    exit 1
fi

"$NDK_CLANG" -O2 -Wall -Wextra -Wl,-z,max-page-size=4096 \
    -o "$DIR/vqe-bridge-arm64" "$DIR/vqe_bridge.c"

"$NDK_CLANG" -O2 -Wall -Wextra -Wl,-z,max-page-size=4096 \
    -o "$DIR/jarvis-vqe-android-arm64" "$DIR/jarvis_vqe_android.c" -ldl -lm

"$NDK_CLANG" -O2 -Wall -Wextra -Wl,-z,max-page-size=4096 \
    -o "$DIR/aaudio-sink-arm64" "$DIR/aaudio_sink.c" -ldl

echo "Built $DIR/vqe-bridge-arm64, $DIR/jarvis-vqe-android-arm64, and $DIR/aaudio-sink-arm64"
