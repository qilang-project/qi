# CLAUDE.md

Guidance for AI coding agents working in `qilang-project/qi` (the unified Qi language toolchain monorepo).

## Repository Layout

`qi/` is the Cargo workspace root (`qi-compiler`, `qi-gui`, `qi-lsp`, `qi-tools`), with `qi-runtime` and `qi-runtime/wasm` built independently (excluded from the workspace so LLVM is never pulled into user runtime archives):

```text
qi/
├── Cargo.toml             # Workspace root (excludes qi-runtime, qi-runtime/wasm)
├── Makefile               # Unified build / test / runtime / wasm / CI entry
├── src/                   # qi-compiler (lexer, LALRPOP parser, semantic, inkwell LLVM 23 codegen, CLI, MCP)
├── stdlib/                # Pure-Qi stdlib modules (13 modules, embedded via build.rs include_str!)
├── qi-runtime/            # Static native runtime archive (libqi_runtime.a, + --features gui)
│   └── wasm/              # wasm32-wasip1 runtime archive (reuses ../src/stdlib via #[path])
├── qi-gui/                # Cross-platform desktop GUI (winit + softbuffer + egui + rodio)
├── qi-lsp/                # Language Server Protocol implementation
├── qi-tools/              # qifmt formatter & developer tools
├── qi-vscode/             # VS Code extension (TextMate grammar, icons, snippets, LSP, CodeLLDB)
├── qi-tree-sitter/        # Tree-sitter grammar
├── qi-installer/          # Installers (install.sh, macOS .pkg, Windows .msi/winget, Homebrew formula)
├── skills/                # AI agent skills (qi-lang, qi-web, qi-cli, qi-harness, qi-kv, qi-graph, qi-test)
├── docs/                  # Concise user-facing documentation (6 files)
├── examples/              # Categorized examples: tour / basic / stdlib / concurrency / gui / wasm / advanced
├── benchmarks/            # Cross-language benchmarks (kept as benchmarks/, never benches/, so Cargo doesn't pull standalone scripts)
├── scripts/               # 同步本地构建.sh, install.sh, run_examples.sh, etc.
└── tests/                 # Rust integration tests, stdlib/ (qi-test suites), 标准库qi语料/ (FFI parity), codegen回归/, wasm/
```

## Naming, Punctuation & Sync Rules

- **Rust code** (`src/`, `qi-runtime/`, `qi-gui/`, `qi-lsp/`, `qi-tools/`): Use **English** for all new filenames, modules, types, functions, variables, tests, and comments. Progressively refactor legacy Chinese Rust identifiers when touching files.
- **Qi language surface** (`.qi` code, stdlib modules/functions, keywords, user-facing diagnostics): **100% Chinese** with natural, idiomatic naming (avoid awkward compressed abbreviations or non-human `们` plurals — use `表` / `组` / `列表` / `清单`).
- **Chinese stays in Qi only**: Never use Chinese identifiers in HTML attributes, CSS class/id names, JS/TS variables/functions (including inline `<script>` inside `.qi`), or wire JSON/HTTP protocol keys.
- **Default punctuation**: ASCII `{ } ( ) , : =` (trailing semicolons optional / ASI); full-width Chinese punctuation (`【】｛｝（）「」《》“”；：，。`) is an optional IME convenience.
- **Keep Skills & MCP in sync**: Any language, syntax, builtin, or stdlib API change must update `skills/qi-lang/` and `src/cli/mcp_server.rs` in the same change.
- **Docs policy**: Keep `docs/` strictly user-facing and concise (no internal design specs, handover TODOs, or private infra IPs). Primary README is Chinese (`README.md`), English secondary (`README.en.md`).
- **License**: `MITNC-1.0` (`LICENSE`, `https://github.com/the-shop/mitnc`). Never add `Co-authored-by` trailers.

## Common Commands

```bash
# Build compiler & workspace
cargo build --workspace --release
cargo build --release --bin qi

# Build runtime archives (native / GUI / Wasm)
(cd qi-runtime && cargo build --release)
make runtime-gui
(cd qi-runtime/wasm && cargo build --release --target wasm32-wasip1)

# Sync local build to installed prefix (~/.local/bin/{qi,奇} + ~/.local/lib/qi/libqi_runtime.a)
./scripts/同步本地构建.sh

# Run Qi programs (English or full Chinese CLI — 奇 -> qi symlink)
qi run examples/tour/01_你好奇语.qi
奇 运行 examples/tour/01_你好奇语.qi

# Run pure-Qi stdlib unit tests (uses qi-test via workspace qi工作区.toml)
QI_RUNTIME_LIB="$PWD/qi-runtime/target/release/libqi_runtime.a" ./target/release/qi test tests/stdlib

# Run Rust/Qi byte-for-byte stdlib parity tests
QI_RUNTIME_LIB="$PWD/qi-runtime/target/release/libqi_runtime.a" cargo test --release --test qi_stdlib

# Format & lint
cargo +1.92.0 fmt --all -- --check
(cd qi-runtime && cargo +1.92.0 fmt -- --check)
cargo clippy --workspace
```

## Architecture Notes

### Compilation Pipeline
1. **Lexer** (`src/lexer/`): UTF-8 Chinese keywords + ASCII/full-width punctuation + ASI.
2. **Parser** (`src/parser/grammar.lalrpop`): LALRPOP grammar (truth source for keywords; `tests/keyword_table_parity.rs` keeps `src/lexer/keywords.rs` a subset). Logical ops: `且`/`&&`, `或`/`||`, `非`/`!` (`与` was removed).
3. **Semantic & Type Check** (`src/semantic/`): Type inference, trait checking, exhaustiveness, ARC cycle lint (`QI_LINT=strict`).
4. **Codegen** (`src/codegen/inkwell_gen/`): LLVM 23 via `inkwell`. `qi compile` defaults to `-O2`; `qi run` defaults to `-O1`. Non-ASCII symbols are UTF-8 hex-mangled (`_Z_<HEX>`).
5. **Runtime** (`qi-runtime/`): Static archive linked into output executables (zero runtime dependencies).

### Two-Tier Standard Library (54 Built-in Modules)
- **Pure-Qi layer (`stdlib/*.qi`, 13 modules)**: Embedded at compile time via `build.rs` → `src/qi_stdlib.rs` (`大模型`, `时间`, `事件流`, `路径`, `CSV`, `JWT`, `日志`, `定时`, `多段表单`, `配置`, `测试`, `MCP服务器`, `MCP客户端`).
- **Rust native layer (`qi-runtime/src/{stdlib,io}/`)**: Registered in `src/codegen/module_registry.rs`.
- **Per-function dispatch**: Functions present in `stdlib/<M>.qi` override FFI; unimplemented functions in hybrid modules (`时间`, `路径`, `配置`) fall back to FFI automatically.
- **Dev & parity switches**:
  - `QI_STDLIB_QI=/path/to/stdlib` — live-override embedded `.qi` sources without rebuilding the compiler.
  - `QI_STDLIB_FFI=模块1,模块2` — force modules back to Rust FFI for byte-for-byte parity testing (`tests/qi_stdlib.rs`).

### Coroutines & Async (`未来<T>`)
- `QI_CORO` is enabled by default: functions returning `未来<T>` with `等待` compile to LLVM coroutines (`llvm.coro.*`) scheduled on a multi-core M:N executor (`QI_CORO_WORKERS` overrides worker count; `QI_CORO=0` falls back to eager futures).
- Channels (`通道<T>`, `<-`, `选择`/`超时`) use park-wake backpressure in coroutine mode.

### WebAssembly (`wasm32-wasip1`)
```bash
qi --target wasm compile 程序.qi -o 程序.wasm
```
- `qi-runtime/wasm` reuses `qi-runtime/src/stdlib/*.rs` via `#[path]` so pure compute & stdlib match native byte-for-byte.
- Unavailable on Wasm: native sockets/DB/Redis/gRPC/GUI/subprocess/`尝试-捕获` (WASI libc lacks `setjmp`).
- Watch 32-bit pointer & `i32` vs `i64` FFI return widths; `wasm-ld` strictly enforces function signatures.

### C FFI 32-bit Integers (`C整数` / `C无符号整数`)
- Qi `整数` is `i64`, while C `int` is `i32`. Inside `外部 "..." { ... }` blocks, annotate C 32-bit int params/returns with `C整数` or `C无符号整数` so codegen emits `i32` prototypes with proper `sext`/`zext`/`trunc` while callers still receive normal `整数`.

## Release Process

1. Run `../scripts/同步版本.sh YYYY.MM.DD-N` from the parent workspace to align all 9 Cargo/npm manifests (`Cargo.toml` × 6, `package.json` × 2, `package-lock.json`).
2. Refresh lockfiles (`cargo check --workspace` + `qi-runtime` + `qi-runtime/wasm`) and verify zero broken doc links.
3. Commit, push `main`, and push annotated tag `YYYY.MM.DD-N` (`git tag -a ... && git push origin ...`).
4. `.github/workflows/release.yml` automatically builds all 4 targets (`macos-arm64`, `linux-x64`, `linux-arm64`, `windows-x64`, bundling `bin/qi`, `bin/奇`, `lib/qi/*`), publishes the GitHub Release, and updates `qilang-project/homebrew-qi` & `winget-pkgs`.
