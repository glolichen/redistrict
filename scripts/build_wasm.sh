#!/bin/bash
# Build the search core as a WebAssembly module at web/redistrict.wasm.
#
# Needs the wasm32-unknown-unknown standard library for your compiler:
#   Arch:   sudo pacman -S rust-wasm
#   rustup: rustup target add wasm32-unknown-unknown
# If it lives somewhere else, point WASM_SYSROOT at a directory holding
# lib/rustlib/wasm32-unknown-unknown.
set -euo pipefail
cd "$(dirname "$0")/.."

flags="${RUSTFLAGS:-}"
if [ -n "${WASM_SYSROOT:-}" ]; then
    flags="$flags --sysroot $WASM_SYSROOT"
fi

RUSTFLAGS="$flags" cargo rustc --lib --release \
    --target wasm32-unknown-unknown --no-default-features \
    --crate-type cdylib -- -C opt-level=3 -C strip=symbols

mkdir -p web
cp target/wasm32-unknown-unknown/release/redistrict.wasm web/redistrict.wasm
echo "wrote web/redistrict.wasm ($(du -h web/redistrict.wasm | cut -f1))"
