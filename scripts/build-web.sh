#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
cargo build --locked --release --lib --target wasm32-unknown-unknown
"${WASM_BINDGEN:-wasm-bindgen}" --target web --out-dir web/pkg \
    "${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/release/arpeggio.wasm"
cp fonts/InterVariable.woff2 web/pkg/InterVariable.woff2
