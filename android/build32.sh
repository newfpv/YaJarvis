#!/bin/bash
# 32-bit ARM (armeabi-v7a) build of mic_tee for the Max station.
# audioserver + audio HAL are ELF32, so the effect library must be ELF32 too.
#
# CLANG — clang из NDK: export CLANG=<ndk>/toolchains/llvm/prebuilt/<host>/bin/clang[.exe]
# (Windows-prebuilt через WSL interop или Linux-prebuilt). Если CLANG не задан,
# берётся первый clang из $NDK/toolchains/llvm/prebuilt/*/bin/.
set -eu
cd "$(dirname "$0")"
if [ -z "${CLANG:-}" ] && [ -n "${NDK:-}" ]; then
  for c in "$NDK"/toolchains/llvm/prebuilt/*/bin/clang "$NDK"/toolchains/llvm/prebuilt/*/bin/clang.exe; do
    [ -x "$c" ] && CLANG="$c" && break
  done
fi
: "${CLANG:?export CLANG=<ndk>/toolchains/llvm/prebuilt/<host>/bin/clang[.exe] или задайте NDK}"
"$CLANG" --target=armv7a-linux-androideabi28 \
  -std=gnu11 -O2 -Wall -Wextra -Werror \
  -shared -fPIC -fvisibility=hidden \
  -DMIC_TEE_SOCKET='"/data/user/0/local.yajarvis.max/files/mic.sock"' \
  -DMIC_TEE_RAW_SOCKET='"/data/user/0/local.yajarvis.max/files/raw_mic.sock"' \
  -DMIC_TEE_NEAR_SOCKET='"/tmp/jarvisd/near_mic.sock"' \
  -Wl,-soname,libyandexvqe.so \
  -o libyandexvqe.so.32 \
  mic_tee.c -ldl -lm
echo "BUILD OK"