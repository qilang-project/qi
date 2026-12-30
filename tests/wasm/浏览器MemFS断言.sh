#!/usr/bin/env bash
# 浏览器 wasi-shim.js MemFS 虚拟文件系统回归：
# 把 07_文件与目录.qi 编译为 .wasm，直接交给 examples/wasm/wasi-shim.js 的 MemFS 运行，
# 校验输出与原生逐字节一致（证明浏览器里无需后端即可使用 标准库.文件）。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
QI_DIR="$(cd "$HERE/../.." && pwd)"
QI="${1:-$QI_DIR/target/release/qi}"
export QI_RUNTIME_LIB="${QI_RUNTIME_LIB:-$QI_DIR/qi-runtime/target/release/libqi_runtime.a}"
export QI_WASM_RUNTIME_LIB="${QI_WASM_RUNTIME_LIB:-$QI_DIR/qi-runtime/wasm/target/wasm32-wasip1/release/libqi_runtime_wasm.a}"

if ! command -v node >/dev/null 2>&1; then echo "wasm MemFS: 跳过（没有 node）"; exit 0; fi
if ! rustup target list --installed 2>/dev/null | grep -q '^wasm32-wasip1$'; then echo "wasm MemFS: 跳过（没有 wasm32-wasip1 目标）"; exit 0; fi
if [ ! -f "$QI_WASM_RUNTIME_LIB" ]; then echo "wasm MemFS: 跳过（没有 $QI_WASM_RUNTIME_LIB）"; exit 0; fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

"$QI" compile "$HERE/07_文件与目录.qi" -o "$TMP/native" >/dev/null
"$QI" --target wasm compile "$HERE/07_文件与目录.qi" -o "$TMP/prog.wasm" >/dev/null

mkdir -p "$TMP/nat_work"
(cd "$TMP/nat_work" && "$TMP/native") > "$TMP/native.out"

SHIM="$QI_DIR/examples/wasm/wasi-shim.js"
node --input-type=module - "$TMP/prog.wasm" "$SHIM" > "$TMP/memfs.out" << 'EOF'
import { readFileSync } from 'node:fs';
const [wasmPath, shimPath] = process.argv.slice(2);
const { runQiWasm } = await import(shimPath);
const code = await runQiWasm(readFileSync(wasmPath), (text, fd) => {
  if (fd === 1) process.stdout.write(text);
  else process.stderr.write(text);
});
if (code !== 0) process.exit(code);
EOF

diff -u "$TMP/native.out" "$TMP/memfs.out"
echo "PASS wasi-shim.js MemFS 与原生 07_文件与目录.qi 输出逐字节一致"
