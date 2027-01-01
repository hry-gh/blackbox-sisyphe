#!/usr/bin/env bash
# Builds the viewer to WebAssembly and puts it with its JavaScript glue in
# web/pkg/, where web/index.html and web/worker.js load it. Serve web/ with
# tools/replay-viewer/serve.py. Needs wasm-bindgen-cli at the same version as
# the wasm-bindgen crate in Cargo.lock. Arguments go to cargo build
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# a RUSTFLAGS set in the shell replaces .cargo/config.toml's, SIMD included
unset RUSTFLAGS
cd "$SCRIPT_DIR"
cargo build --release --target wasm32-unknown-unknown "$@"
wasm-bindgen --target web --no-typescript --out-dir web/pkg \
	target/wasm32-unknown-unknown/release/replay-native.wasm
