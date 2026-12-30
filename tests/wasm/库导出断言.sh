#!/usr/bin/env bash
# Wasm Reactor 库模式回归：`qi --target wasm compile --lib` 导出 Qi 函数 + .d.ts，
# 用浏览器同款 examples/wasm/wasi-shim.js 的 loadQiWasmLib 在 Node 中直接调用验证。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
QI_DIR="$(cd "$HERE/../.." && pwd)"
QI="${1:-$QI_DIR/target/release/qi}"
export QI_WASM_RUNTIME_LIB="${QI_WASM_RUNTIME_LIB:-$QI_DIR/qi-runtime/wasm/target/wasm32-wasip1/release/libqi_runtime_wasm.a}"

if ! command -v node >/dev/null 2>&1; then echo "wasm 库导出: 跳过（没有 node）"; exit 0; fi
if ! rustup target list --installed 2>/dev/null | grep -q '^wasm32-wasip1$'; then echo "wasm 库导出: 跳过（没有 wasm32-wasip1 目标）"; exit 0; fi
if [ ! -f "$QI_WASM_RUNTIME_LIB" ]; then echo "wasm 库导出: 跳过（没有 $QI_WASM_RUNTIME_LIB）"; exit 0; fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

cat > "$TMP/mathlib.qi" << 'EOF'
包 数学库;

导出 "qi_add" 函数 加法(甲: 整数, 乙: 整数): 整数 {
    返回 甲 + 乙;
}

导出 "qi_scale" 函数 缩放(值: 浮点数, 倍数: 浮点数): 浮点数 {
    返回 值 * 倍数;
}

导出 "qi_greet" 函数 问候(名字: 字符串): 字符串 {
    返回 "你好，" + 名字 + "！(来自Wasm库)";
}

导出 "qi_safe_div" 函数 安全除(甲: 整数, 乙: 整数): 整数 {
    尝试 {
        返回 甲 / 乙;
    } 捕获 错 {
        返回 -1;
    }
}
EOF

"$QI" --target wasm compile --lib dynamic "$TMP/mathlib.qi" -o "$TMP/mathlib.wasm"

[ -f "$TMP/mathlib.wasm" ] || { echo "FAIL: 缺少 mathlib.wasm" >&2; exit 1; }
[ -f "$TMP/mathlib.d.ts" ] || { echo "FAIL: 缺少 mathlib.d.ts" >&2; exit 1; }
grep -q '"qi_add": (arg0: bigint, arg1: bigint) => bigint;' "$TMP/mathlib.d.ts"
grep -q '"qi_greet": (arg0: number) => number;' "$TMP/mathlib.d.ts"

SHIM="$QI_DIR/examples/wasm/wasi-shim.js"
node --input-type=module - "$TMP/mathlib.wasm" "$SHIM" << 'EOF'
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';

const [wasmPath, shimPath] = process.argv.slice(2);
const { loadQiWasmLib } = await import(shimPath);
const lib = await loadQiWasmLib(readFileSync(wasmPath));

assert.equal(lib.exports.qi_add(19n, 23n), 42n);
assert.equal(lib.exports.qi_scale(2.5, 4.0), 10.0);
assert.equal(lib.callStringFn('qi_greet', '奇语'), '你好，奇语！(来自Wasm库)');
assert.equal(lib.exports.qi_safe_div(20n, 4n), 5n);
assert.equal(lib.exports.qi_safe_div(20n, 0n), -1n);
console.log('PASS Wasm Reactor 库导出 + .d.ts + 字符串/异常跨边界调用');
EOF
