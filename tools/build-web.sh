#!/usr/bin/env bash
# Build the browser receiver into web/pkg (WebAssembly module and its JS glue).
# Needs: rustup target add wasm32-unknown-unknown; cargo install wasm-bindgen-cli --version 0.2.127
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build -p sonolink-web --target wasm32-unknown-unknown --release
wasm-bindgen --target web --no-typescript --out-dir web/pkg \
  target/wasm32-unknown-unknown/release/sonolink_web.wasm
ls -l web/pkg
