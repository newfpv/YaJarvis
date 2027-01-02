#!/usr/bin/env bash
# Run after npm ci with Node Playwright and its Chromium available.
# CHROMIUM_PATH may point to a local Chromium executable instead.
set -euo pipefail
cd "$(dirname "$0")/.."
node -e 'require("playwright")'
npm run build:panel
node --test --test-isolation=none 'jarvisd/ui/src/**/*.test.js' 'jarvisd/ui/src/**/*.test.mjs'
node jarvisd/ui/tests/playback.cjs
cargo test --locked --manifest-path jarvis/Cargo.toml -p jarvis -- --test-threads=6
cargo test --locked --manifest-path jarvis/Cargo.toml -p jarvis panel_playback_browser -- --ignored --nocapture
