#!/bin/bash
set -eu
source "$(dirname "$0")/env.sh"
target=aarch64-linux-android
dir=$CARGO_TARGET_DIR/$target/release
cargo build --locked --manifest-path ../jarvis/Cargo.toml -p jarvis-dsp --target "$target" --release
paths=()
for path in "$CARGO_TARGET_DIR"/release/build/*/*/out "$CARGO_TARGET_DIR"/release/deps "$dir"/deps "$dir"/build/*/*/out; do
  if [[ -d "$path" ]]; then paths+=(-L "dependency=$path"); fi
done
rustc --edition 2021 --target "$target" --crate-type staticlib -O -C panic=abort \
  --extern jarvis_dsp="$dir/libjarvis_dsp.rlib" "${paths[@]}" native/echo.rs -o "$dir/libecho.a"
"$CC_aarch64_linux_android" -O2 -shared -fPIC -Wl,-z,max-page-size=16384,--exclude-libs,ALL,--gc-sections,-z,defs \
  native/echo.c "$dir/libecho.a" -ldl -lm -llog -o "$1/libmusicecho.so"
