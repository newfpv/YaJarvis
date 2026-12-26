#!/bin/bash
set -eu
source "$(dirname "$0")/env.sh"
(cd .. && VITE_ANDROID=1 npm run build:panel)
cargo build --manifest-path ../jarvis/Cargo.toml --locked --target aarch64-linux-android --release -p jarvis
