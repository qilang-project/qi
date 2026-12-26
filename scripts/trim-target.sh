#!/usr/bin/env bash
# 存 CI 缓存之前只留依赖：本仓的 crate 每次都要重编，测试程序每个 100 多 MB。
set -euo pipefail
cd "$(dirname "$0")/.."
rm -rf target/qi-build-cache target/stdlib-test-packages
clean() { [ -d "$1" ] || return 0; shift; cargo clean --release "$@"; }
clean target/release -p qi-compiler
clean qi-runtime/target/release -p qi-runtime --manifest-path qi-runtime/Cargo.toml
clean qi-runtime/target/gui/release -p qi-runtime --manifest-path qi-runtime/Cargo.toml --target-dir qi-runtime/target/gui
