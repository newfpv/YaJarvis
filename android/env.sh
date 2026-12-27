#!/bin/bash
set -eu
cd "$(dirname "${BASH_SOURCE[0]}")"
sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}
if [[ -z "$sdk" && -n "$(command -v adb)" ]]; then
  sdk=$(cd "$(dirname "$(command -v adb)")/.." && pwd)
fi
if [[ -z "$sdk" || ! -d "$sdk/platforms/android-36" ]]; then
  echo "Set ANDROID_HOME to an Android SDK with platform 36." >&2
  exit 1
fi
ndk=${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-$sdk/ndk/28.2.13676358}}
export ANDROID_NDK_HOME=$ndk ANDROID_NDK_ROOT=$ndk ANDROID_ABI=arm64-v8a ANDROID_PLATFORM=android-26
compilers=("$ndk"/toolchains/llvm/prebuilt/*/bin/aarch64-linux-android26-clang)
if [[ ${#compilers[@]} -ne 1 || ! -x "${compilers[0]}" ]]; then
  echo "Set ANDROID_NDK_HOME to the NDK for your build host." >&2
  exit 1
fi
bin=$(dirname "${compilers[0]}")
export PATH="${JAVA_HOME:+$JAVA_HOME/bin:}$sdk/build-tools/36.0.0:$sdk/platform-tools:$PATH"
if [ -x build/tools/cargo/bin/cargo ]; then
  export CARGO_HOME=$PWD/build/tools/cargo RUSTUP_HOME=$PWD/build/tools/rustup
  export PATH="$CARGO_HOME/bin:$PATH"
fi
export PATH="$sdk/cmake/3.22.1/bin:$PATH"
export CC_aarch64_linux_android=$bin/aarch64-linux-android26-clang
export CXX_aarch64_linux_android=$bin/aarch64-linux-android26-clang++
export AR_aarch64_linux_android=$bin/llvm-ar
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$CC_aarch64_linux_android
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS='-C link-arg=-Wl,-z,max-page-size=16384'
export CMAKE_TOOLCHAIN_FILE_aarch64_linux_android=$ndk/build/cmake/android.toolchain.cmake
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_RELEASE_OPT_LEVEL=1
export CARGO_TARGET_DIR=$PWD/build/rust JARVIS_UI=$PWD/build/panel
export JARVIS_VERSION=${VERSION:-dev}
export JARVIS_VERSION=${JARVIS_VERSION#v}-android
