# CLAUDE.md

Guidance for AI coding agents working in `qilang-project/qi` (the unified Qi language toolchain monorepo).

## Repository Layout

`qi/` is the Cargo workspace root (`qi-compiler`, `qi-gui`, `qi-lsp`, `qi-tools`), with `qi-runtime` and `qi-runtime/wasm` built independently (excluded from the workspace so LLVM is never pulled into user runtime archives):

```text
qi/
├── Cargo.toml             # Workspace root (excludes qi-runtime, qi-runtime/wasm)
├── Makefile               # Unified build / test / runtime / wasm / CI entry
├── src/                   # qi-compiler (unified tokenizer, LALRPOP custom-lexer parser, semantic, inkwell LLVM 23 codegen, CLI, MCP)
├── stdlib/                # Pure-Qi stdlib modules (16 modules, embedded via build.rs include_str!)
├── qi-runtime/            # Static native runtime archive (libqi_runtime.a, + --features gui)
│   └── wasm/              # wasm32-wasip1 runtime archive (reuses ../src/stdlib via #[path])
├── qi-gui/                # Cross-platform desktop GUI (winit + softbuffer + egui + rodio)
├── qi-lsp/                # Language Server Protocol implementation
├── qi-tools/              # qifmt formatter & developer tools
├── qi-vscode/             # VS Code extension (TextMate grammar, icons, snippets, LSP, CodeLLDB)
├── qi-tree-sitter/        # Tree-sitter grammar
├── qi-installer/          # Installers (install.sh, macOS .pkg, Windows .msi/winget, Homebrew formula)
├── docs/                  # Concise user-facing documentation (6 files)
├── examples/              # Categorized examples: tour / basic / stdlib / concurrency / gui / wasm / advanced
├── benchmarks/            # Cross-language benchmarks (kept as benchmarks/, never benches/, so Cargo doesn't pull standalone scripts)
├── scripts/               # 同步本地构建.sh, install.sh, run_examples.sh, etc.
└── tests/                 # Rust integration tests, stdlib/ (qi-test suites), 标准库qi语料/ (FFI parity), codegen回归/, wasm/
```

## Naming, Punctuation & Sync Rules

- **Rust code** (`src/`, `qi-runtime/`, `qi-gui/`, `qi-lsp/`, `qi-tools/`): Use **English** for all new filenames, modules, types, functions, variables, tests, and comments. Progressively refactor legacy Chinese Rust identifiers when touching files.
- **Qi language surface** (`.qi` code, stdlib modules/functions, keywords, user-facing diagnostics): **100% Chinese** following the 6 iron rules of《奇语中文命名规范》below (avoid non-human `们` plurals — use `表` / `组` / `列表` / `清单`).
  1. **修饰语一律前置**：用自然汉语状语/定语前置（`从位置查找`、`带检查点运行`、`按算法签发`、`带请求实时块路由`），禁英式后置定语直译。
  2. **标准动宾语序**：动词在前、宾语在后（`创建应用`、`开始帧`、`开始水平布局`、`开始分组`），禁宾语前置。
  3. **布尔谓词用自然汉语状态**：用自然状态短语或判断词（`已中断`、`已完成`、`播放中`、`为空`、`开头是`、`结尾是`），禁 `是中断`/`开始于` 类翻译腔。
  4. **行业协议与缩写词不硬翻**：`JSON`/`JWT`/`URI`/`HTTP.GET..OPTIONS` 保持行业原名，禁机翻为 `处置`/`修补`/`选项`。
  5. **禁止生造压缩词**：既禁 `加偏`/`落账`/`磁带查`，也禁反常古风单字压缩（如 `成`/`败`，统一用 `成功`/`失败`/`有`/`没有`）。
  6. **高阶多选项 API 优先配置结构体或方法链**：禁排列组合式超长函数名。
- **Chinese stays in Qi only**: Never use Chinese identifiers in HTML attributes, CSS class/id names, JS/TS variables/functions (including inline `<script>` inside `.qi`), or wire JSON/HTTP protocol keys.
- **Default punctuation**: ASCII `{ } ( ) , : =` (trailing semicolons optional / ASI); full-width Chinese punctuation (`【】｛｝（）「」《》“”；：，。`) is an optional IME convenience.
- **Keep Skills & MCP in sync**: Any language, syntax, builtin, or stdlib API change must update `src/cli/mcp_server.rs` in the same change, and `skills/qi-lang/` in [qi-skills](https://github.com/qilang-project/qi-skills).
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

# Run pure-Qi stdlib unit tests (needs qi-test at ../packages/qi-test or ../qi-test)
make stdlib

# Run Rust/Qi byte-for-byte stdlib parity tests
QI_RUNTIME_LIB="$PWD/qi-runtime/target/release/libqi_runtime.a" cargo test --release --test qi_stdlib

# Format & lint
cargo +1.92.0 fmt --all -- --check
(cd qi-runtime && cargo +1.92.0 fmt -- --check)
cargo clippy --workspace
```

## Architecture Notes

### Compilation Pipeline (Qi v3)
1. **Unified Tokenizer** (`src/lexer/tokenizer.rs`): Single-pass scanner using `unicode-ident` (full CJK XID), exact UTF-8 byte spans, single-pass full-width punctuation normalization, `否则如果` splitting, and lexer mode stack for arbitrarily nested `"${...}"` / `￥{...}` string interpolation + `` `...` `` raw strings.
2. **Token Filters** (`src/parser/multilingual.rs`, `src/parser/asi.rs`): Pure token-stream Traditional Chinese / English-mode normalization and Automatic Semicolon Insertion (ASI).
3. **Parser** (`src/parser/grammar.lalrpop`): LALRPOP Custom Lexer (`extern { enum Tok }`) with **48 Chinese terminals = 29 hard reserved words + 19 contextual keywords** (`src/parser/reserved.rs`, verified by `tests/keyword_table_parity.rs`). Unique v3 syntax: `遍历 <目标> 取 <绑定>` / `只要` / `循环`, `选择 { ... => ... }`, block-level `实现 T {}` & `为 T 实现 Trait {}` with `自身`, `结构体` vs `类型 别名 = 原类型` (supports cross-package `公开 类型`), `成功`/`失败`/`有`/`没有`, `.` module access (`::` only for destructure imports `导入 M::{...}` and turbofish `::<T>`), closure context parameter type inference, single-layer possessive `的` method calls. Logical ops: `且`/`&&`, `或`/`||`, `非`/`!`.
4. **Semantic & Type Check** (`src/semantic/`): Type inference, trait checking, exhaustiveness, ARC cycle lint (`QI_LINT=strict`).
5. **Codegen** (`src/codegen/inkwell_gen/`): LLVM 23 via `inkwell`. `qi compile` defaults to `-O2`; `qi run` defaults to `-O1`. Non-ASCII symbols are UTF-8 hex-mangled (`_Z_<HEX>`).
6. **Runtime** (`qi-runtime/`): Static archive linked into output executables (zero runtime dependencies).

### Two-Tier Standard Library (56 Built-in Modules)
- **Pure-Qi layer (`stdlib/*.qi`, 16 modules)**: Embedded at compile time via `build.rs` → `src/qi_stdlib.rs` (`大模型`, `时间`, `事件流`, `路径`, `文件`, `CSV`, `JWT`, `日志`, `定时`, `多段表单`, `配置`, `测试`, `货币`, `数据库`, `MCP服务器`, `MCP客户端`).
- **Rust native layer (`qi-runtime/src/{stdlib,io}/`)**: Registered in `src/codegen/module_registry.rs` (internal runtime bridges use `__内部_*` prefix and are hidden from public listings/completion).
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
- `qi-runtime/wasm` reuses `qi-runtime/src/stdlib/*.rs` via `#[path]` so pure compute & stdlib match native byte-for-byte; supports Wasm 3.0 Exception Handling (`尝试-捕获`, `try_table`/`exnref`, needs Wasmtime 47+ / Node 22+ / Chrome 137+ / Firefox 131+ / Safari 18.4+), WASI Reactor library export (`--lib dynamic` + `.d.ts`), and `qi --target wasm test`.
- Unavailable on Wasm: native sockets/DB/Redis/gRPC/GUI/subprocess/OS threads.
- Watch 32-bit pointer & `i32` vs `i64` FFI return widths; `wasm-ld` strictly enforces function signatures.

### C FFI 32-bit Integers (`C整数` / `C无符号整数`)
- Qi `整数` is `i64`, while C `int` is `i32`. Inside `外部 "..." { ... }` blocks, annotate C 32-bit int params/returns with `C整数` or `C无符号整数` so codegen emits `i32` prototypes with proper `sext`/`zext`/`trunc` while callers still receive normal `整数`.

## Release Process

1. Merge to `main` with green CI, then run `make release`. It tags `origin/main` as `YYYY.MM.DD-N` (next free N today) and pushes the tag. No version commit and no release PR.
2. Manifests stay at `0.0.0-dev`; the release workflow writes the tag into them with `scripts/set-version.sh`.
3. If GitHub has no runner for a job, `.github/workflows/release-retry.yml` re-runs it.
4. `.github/workflows/release.yml` automatically builds all 4 targets (`macos-arm64`, `linux-x64`, `linux-arm64`, `windows-x64`, bundling `bin/qi`, `bin/奇`, `lib/qi/*`), publishes the GitHub Release, and updates `qilang-project/homebrew-qi` & `winget-pkgs`.
