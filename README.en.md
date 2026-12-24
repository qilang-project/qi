<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/qi-lockup-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/qi-lockup-light.svg">
    <img src="assets/brand/qi-lockup-light.svg" alt="Qi (奇语)" height="68">
  </picture>
</p>

<p align="center">
  <strong>A compiled systems &amp; application programming language with 100% Chinese keywords, powered by LLVM 23.</strong>
</p>

<p align="center">
  <a href="https://github.com/qilang-project/qi/actions/workflows/ci.yml"><img src="https://github.com/qilang-project/qi/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/qilang-project/qi/releases/latest"><img src="https://img.shields.io/github/v/release/qilang-project/qi?color=d6442f" alt="Release"></a>
  <img src="https://img.shields.io/badge/LLVM-23-blue" alt="LLVM 23">
  <img src="https://img.shields.io/badge/targets-macOS%20%7C%20Linux%20%7C%20Windows%20%7C%20Wasm-555" alt="Targets">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MITNC--1.0-d6442f" alt="License: MITNC-1.0"></a>
</p>

<p align="center">
  <a href="README.md">简体中文</a> · <strong>English</strong>
</p>

<p align="center">
  <a href="https://qilang.org/">Website</a> ·
  <a href="https://play.qilang.org/">Playground</a> ·
  <a href="https://qilang.org/docs/">Documentation</a> ·
  <a href="https://qilang.superleo.cn/">China Mirror</a> ·
  <a href="https://github.com/qilang-project/qi/releases/latest">Downloads</a>
</p>

---

**Qi (奇语)** compiles Chinese source code directly to native machine code via **LLVM 23** and to **WebAssembly** (`wasm32-wasip1`). It combines native performance with Go-style coroutines and channels, automatic reference counting (ARC), a 45-module standard library, and an integrated toolchain (LSP, formatter, package manager, profiler, LLDB debugger, and MCP server).

## Quick Example

Create `你好.qi`:

```qi
包 主程序

函数 工人(编号: 整数, 结果: 通道<整数>) {
    结果 <- 编号 * 10
}

函数 入口() {
    变量 管道 = 通道<整数>(2)
    启动 工人(1, 管道)
    启动 工人(2, 管道)

    变量 总和 = (<-管道) + (<-管道)
    打印行("你好，奇语！总和 = ${总和}")
}
```

Run, test, or compile to a standalone native binary:

```bash
qi run 你好.qi                  # Compile and run
qi compile 你好.qi -o 你好      # Emit standalone native binary
qi check 你好.qi                # Syntax and type check only
qi test                         # Discover and run *_测试.qi / *_测.qi suites
```

## Highlights

- **Native & WebAssembly Codegen**: Direct LLVM 23 IR lowering with `-O0`..`-O3` optimization passes, static runtime linking, and `--target wasm` (`wasm32-wasip1` + browser Worker host bridge).
- **Concurrency & Memory Safety**: M:N work-stealing coroutine scheduler (`启动`), typed buffered/unbuffered channels (`通道<T>`), `选择` with timeouts, ARC memory management, and `尝试 / 捕获 / 最终` structured error handling.
- **Chinese-First Language Ergonomics**: Simplified/Traditional Chinese keywords (plus optional file-level English mode), full-width Chinese IME punctuation support (`【】（）“”；，。`), optional semicolons (ASI), pipes (`|>`), arrow lambdas (`=>`), generics, traits, algebraic enums, and C FFI (`外部`).
- **45 Built-in Standard Library Modules**: HTTP/1.1 & HTTP/2, TLS, WebSocket, gRPC/Protobuf, SQLite/PostgreSQL/MySQL, Redis, JSON/CSV/YAML, JWT, crypto, regex, vector & tensor ops, LLM/MCP primitives, and cross-platform desktop GUI (`winit` + `softbuffer` + `egui`).
- **Production Diagnostics & Tooling**: DWARF debug info (`qi debug --lldb`), static reference-cycle detection + CPU flamegraphs + heap profiling (`qi doctor --火焰图 --内存详情`), live runtime telemetry (`qi top`), language server (`qi-lsp`), formatter (`qifmt`), C header binding generator (`qi-bindgen`), and built-in `qi mcp`.

## Installation

**macOS (Homebrew):**

```bash
brew install qilang-project/qi/qi
```

**macOS / Linux (shell installer):**

```bash
curl -fsSL https://raw.githubusercontent.com/qilang-project/qi/main/scripts/install.sh | bash
```

**Windows:**

```powershell
winget install qilang.qi
```

Prebuilt archives for macOS (arm64), Linux (x64 / arm64), and Windows (x64) are published on [GitHub Releases](https://github.com/qilang-project/qi/releases/latest).

### AI Coding Assistant Skills

```bash
# Claude Code plugin marketplace
/plugin marketplace add qilang-project/qi
/plugin install qilang@qilang

# Codex / local skill directories
./skills/install.sh
```

## CLI Reference

| Command | Alias | Purpose |
| --- | --- | --- |
| `qi run <file>` | `qi 运行` | Compile and execute a Qi program (supports `--target wasm`; needs wasmtime or Node 18+) |
| `qi compile <file> -o <out>` | `qi 编译` | Build a native executable (or `--target wasm`) |
| `qi check <file>` | `qi 检查` | Run lexer, parser, and static type checker |
| `qi test [path]` | `qi 测试` | Run `*_测试.qi` / `*_测.qi` / `*_集成测.qi` suites |
| `qi pkg <subcmd>` | `qi 包` | Manage registry and Git dependencies (`qi.toml` / `qi.lock`) |
| `qi bindgen <header>` | `qi 绑定` | Generate Qi `外部` FFI bindings from C headers |
| `qi doctor <file>` | `qi 诊断` | Cycle check, CPU flamegraph (`--火焰图`), heap breakdown (`--内存详情`) |
| `qi debug --lldb <file>` | `qi 调试` | Build with DWARF symbols and launch LLDB |
| `qi top --地址 <url>` | — | Live terminal monitor for CPU, RSS, heap, and coroutines |
| `qi mcp` | — | Start built-in Model Context Protocol server over stdio |

## Benchmarks

Median wall-clock time in milliseconds (including process startup; lower is better) on microbenchmarks against C, Rust, Go, Java, Node.js, and Python:

| Benchmark | **Qi** | C `-O2` | Rust `-O` | Go | Java | Node.js | Python |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Recursive Fibonacci `fib(35)` | **31** | 30 | 31 | 34 | 64 | 123 | 827 |
| Prime Sieve (20M) | **201** | 215 | 195 | 189 | 227 | 241 | 4003 |
| Mandelbrot 1000×1000 | **57** | 50 | 60 | 61 | 102 | 98 | 5541 |
| String Concat (3M ops) | **51** | 192 | 154 | 93 | 95 | 74 | 559 |
| HashMap (1M keys) | **202** | — | 392 | 334 | 221 | 607 | 673 |
| Matrix Multiply 512² × 4 | **88** | 88 | — | — | — | — | — |

Concurrency and HTTP comparison against Go:

| Workload | **Qi** | Go |
| --- | ---: | ---: |
| Channel throughput (2M messages) | **44 ms** | 67 ms |
| Minimal HTTP server (`qi-web` vs `net/http`, 100 concurrency) | **65k req/s** (P99 3.6 ms) | 66k req/s (P99 3.5 ms) |
| Minimal HTTP server (`qi-web` async mode, non-blocking handlers) | **70k req/s** (P99 2.8 ms) | — |
| Multi-core CPU coroutines (1 → 8 worker threads) | **104 ms → 31 ms** (3.4×) | — |

> **Test Environment**: 2026-12-23, Apple M1 (8-core / 16 GB), Qi v2026.12.22-2 default optimization, Clang 23.1.7, rustc 1.100.1, Go 1.26.1, Node 24.23.0, Python 3.15.2. Microbenchmarks are reproducible from [`benchmarks/`](benchmarks/); note that string/map differences partly reflect library implementations (e.g. Rust's SipHash DoS protection) and co-located `hey` load generation.

## Repository Layout

This repository is the unified monorepo for the entire Qi toolchain:

| Path | Language | Description |
| --- | --- | --- |
| [`src/`](src/) | Rust | Compiler frontend, type checker, LLVM 23 codegen, CLI & MCP server |
| [`stdlib/`](stdlib/) | Qi | Built-in standard library modules written in Qi (embedded via `build.rs`) |
| [`qi-runtime/`](qi-runtime/) | Rust | Standalone runtime archives (native, GUI, and `wasm32-wasip1`) |
| [`qi-gui/`](qi-gui/) | Rust | Cross-platform desktop GUI backend (`winit` + `softbuffer` + `egui` + audio/video) |
| [`qi-lsp/`](qi-lsp/) | Rust | Language Server Protocol implementation (completion, go-to-definition, diagnostics, rename) |
| [`qi-tools/`](qi-tools/) | Rust | Developer CLI utilities (`qifmt`, `qicheck`, `qidoc`, `qi-bindgen`, `qiprof`) |
| [`qi-vscode/`](qi-vscode/) | TypeScript | VS Code / Cursor extension (syntax highlighting, snippets, LSP, LLDB debug) |
| [`qi-installer/`](qi-installer/) | Shell / WiX | Packaging recipes for Homebrew, Winget, macOS `.pkg`, and Windows `.msi` |
| [`qi-tree-sitter/`](qi-tree-sitter/) | JS | Tree-sitter grammar and highlight queries |
| [`skills/`](skills/) | Markdown | AI assistant skills (`.claude-plugin` & `.codex-plugin`) |
| [`examples/`](examples/) | Qi | Categorized runnable examples ([`examples/README.md`](examples/README.md)) |
| [`benchmarks/`](benchmarks/) | Qi / C / Rust / Go | Cross-language microbenchmarks and raw JSON results |
| [`tests/`](tests/) | Rust / Qi / Shell | Compiler unit tests, codegen regression, DWARF, FFI, GUI, Wasm, and differential fuzzing |

## Ecosystem

Higher-level frameworks and libraries are written in pure Qi and maintained in independent repositories under [`qilang-project`](https://github.com/qilang-project):

| Repository | Description |
| --- | --- |
| [qi-web](https://github.com/qilang-project/qi-web) | Web framework (routing, middleware, SSE, WebSocket, LiveView, HTTP/2) |
| [qi-cli](https://github.com/qilang-project/qi-cli) | Command-line application framework (command trees, persistent flags, hooks) |
| [qi-harness](https://github.com/qilang-project/qi-harness) | LLM Agent engineering framework (tool loops, graph workflows, MCP, tracing, evals) |
| [qi-grpc](https://github.com/qilang-project/qi-grpc) | Native gRPC server & client (HTTP/2 + Protobuf + TLS + reflection, Go/Java interop) |
| [qi-kv](https://github.com/qilang-project/qi-kv) | Single-file Bitcask embedded key-value store (with CLI & HTTP server) |
| [qi-graph](https://github.com/qilang-project/qi-graph) | Single-file property graph, Cypher-like query DSL, graph features & RDFS reasoning |
| [qi-test](https://github.com/qilang-project/qi-test) | Unit testing library with in-process HTTP / SSE / OpenAI mock server |
| [qi-pkg](https://github.com/qilang-project/qi-pkg) | Pure-Qi package manager client (`qipkg`) for `pkg.qilang.org` |

## Building from Source

**Prerequisites:** Rust 1.95+, LLVM 23, and Clang.

```bash
git clone https://github.com/qilang-project/qi.git
cd qi

# macOS: install LLVM 23 (Makefile auto-detects Cellar path)
brew install llvm@23

# 1. Build the standalone runtime archive
make runtime

# 2. Build the compiler (target/release/qi)
make build

# 3. Run unit tests (or `make ci` for the full regression suite)
make test
```

To build the entire Rust workspace (`qi`, `qi-gui`, `qi-lsp`, `qi-tools`):

```bash
cargo build --workspace --release
```

## Documentation

- [Documentation Index](docs/README.md)
- [Tour of Qi (12 Lessons)](docs/奇语之旅.md)
- [Language Reference](docs/语法参考.md)
- [Package Management](docs/包管理指南.md)
- [Debugging & Profiling](docs/调试与性能诊断.md)
- [Deployment & CI/CD](docs/部署与CICD.md)

## Brand Assets

Brand logos, icons, and mascot assets (**Xiao Qi / 小奇**) are available in [`assets/brand/`](assets/brand/).

## Code Signing Policy

See [Code Signing Policy (`CODE_SIGNING.md`)](CODE_SIGNING.md) for official release provenance, verification steps, and security reporting.

## License

Licensed under [MITNC-1.0 (MIT + NO CLAUDE License)](LICENSE).
