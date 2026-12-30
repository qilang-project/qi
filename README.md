<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/qi-lockup-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/qi-lockup-light.svg">
    <img src="assets/brand/qi-lockup-light.svg" alt="Qi 奇语" height="68">
  </picture>
</p>

<p align="center">
  <strong>一门 100% 中文关键字的编译型系统与应用编程语言，基于 LLVM 23 直接编译成本地机器码。</strong>
</p>

<p align="center">
  <a href="https://github.com/qilang-project/qi/actions/workflows/ci.yml"><img src="https://github.com/qilang-project/qi/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/qilang-project/qi/releases/latest"><img src="https://img.shields.io/github/v/release/qilang-project/qi?color=d6442f" alt="Release"></a>
  <img src="https://img.shields.io/badge/LLVM-23-blue" alt="LLVM 23">
  <img src="https://img.shields.io/badge/平台-macOS%20%7C%20Linux%20%7C%20Windows%20%7C%20Wasm-555" alt="Platforms">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MITNC--1.0-d6442f" alt="License: MITNC-1.0"></a>
</p>

<p align="center">
  <strong>简体中文</strong> · <a href="README.en.md">English</a>
</p>

<p align="center">
  <a href="https://qilang.org/">官网 qilang.org</a> ·
  <a href="https://play.qilang.org/">在线体验</a> ·
  <a href="https://qilang.org/docs/">语言文档</a> ·
  <a href="https://qilang.superleo.cn/">国内镜像</a> ·
  <a href="https://github.com/qilang-project/qi/releases/latest">下载最新版本</a>
</p>

---

**奇语（Qi）** 通过 **LLVM 23** 将中文源代码直接编译为本地可执行文件或 **WebAssembly**（`wasm32-wasip1`）。它提供与 C / Go / Rust 同量级的原生性能、M:N 轻量协程与通道、自动引用计数（ARC）、56 个内置标准库模块（含 16 个纯奇语自举模块），以及开箱即用的完整工具链（统一词法器、LSP、格式化、包管理、火焰图剖析、LLDB 中文符号调试与内置 MCP 服务）。

## 快速示例

新建 `你好.qi`：

```qi
包 主程序

函数 工作协程(编号: 整数, 输出通道: 通道<整数>) {
    输出通道 <- 编号 * 10
}

函数 入口() {
    变量 管道 = 新建 通道<整数>(2)
    启动 工作协程(1, 管道)
    启动 工作协程(2, 管道)

    变量 总和 = (<-管道) + (<-管道)
    打印行("你好，奇语！总和 = ${总和}")
}
```

直接运行、测试或编译为独立可执行文件：

```bash
qi run 你好.qi                  # 编译并运行
qi compile 你好.qi -o 你好      # 编译出独立本地二进制
qi check 你好.qi                # 仅执行语法与类型检查
qi test                         # 自动发现并运行 *_测试.qi / *_测.qi 套件
```

## 核心特性

- **LLVM 23 原生与 WebAssembly 编译**：直接生成 LLVM IR，支持 `-O0`～`-O3` 优化、静态链接运行时归档，以及 `--target wasm`（`wasm32-wasip1` + 浏览器 Worker 宿主桥接）。
- **并发与自动内存管理**：内置 M:N 工作窃取协程调度器（`启动`）、强类型通道（`通道<T>`）、`=>` 风格 `选择` 多路复用与超时控制；自动引用计数（ARC）结合 `弱` 引用与静态环检测，配套 `成功`/`失败`/`有`/`没有`、`?`/`??`、`延迟` 与 `尝试 / 捕获 / 最终`。
- **极简一致的中文语言设计**：仅 **29 个硬保留字 + 19 个上下文关键字**；基于统一 Tokenizer（Unicode XID 标识符、精确字节 Span、单遍全角标点归一与可任意嵌套的 `"${...}"`/`￥{...}` 字符串插值）；自然中文主谓宾循环（`遍历 .. 取`、`只要`、`循环`）、块级 `实现`/`为 类型 实现 特性`（唯一接收者 `自身`）、`结构体` 与支持跨包导出的类型别名 `类型 别名 = 原类型`、中文属格 `的` 读写及单层方法调用、闭包上下文参数类型推导、可选分号（ASI）、`|>` 管道、`=>` 箭头体、泛型、代数枚举与 C FFI（`外部`），同时支持简体/繁体与文件级英文模式。
- **56 个内置标准库模块（16 个纯奇语自举）**：自然汉语命名与行业协议动词直呼（如 `HTTP.GET`～`OPTIONS`、数组 `.映射`/`.过滤`/`.归约`），覆盖 HTTP/1.1 & HTTP/2、TLS、WebSocket、gRPC/Protobuf、SQLite/PostgreSQL/MySQL、Redis、JSON/CSV/YAML、JWT、加密、正则、向量与张量运算、大模型/MCP 原语，以及跨平台桌面图形库（`winit` + `softbuffer` + `egui`）。
- **工程级诊断与工具链**：DWARF 中文符号调试（`qi debug --lldb`）、引用环检测 + CPU 火焰图 + 按类型堆分布剖析（`qi doctor --火焰图 --内存详情`）、实时终端监控（`qi top`）、语言服务器（`qi-lsp`）、格式化器（`qifmt`）、C 头文件绑定生成器（`qi-bindgen`）与内置 `qi mcp`。

## 安装

**macOS（Homebrew）：**

```bash
brew install qilang-project/qi/qi
```

**macOS / Linux（一键脚本）：**

```bash
curl -fsSL https://raw.githubusercontent.com/qilang-project/qi/main/scripts/install.sh | bash
```

**Windows：**

```powershell
winget install qilang.qi
```

macOS（arm64）、Linux（x64 / arm64）与 Windows（x64）预编译归档均发布在 [GitHub Releases](https://github.com/qilang-project/qi/releases/latest)。

### 安装 AI 编程助手技能

```bash
# Claude Code 插件市场
/plugin marketplace add qilang-project/qi-skills
/plugin install qilang@qilang

# Codex 或其他本地 Agent 工具
git clone https://github.com/qilang-project/qi-skills.git && ./qi-skills/skills/install.sh
```

## 常用命令行速查

| 命令 | 中文别名 | 用途 |
| --- | --- | --- |
| `qi run <文件>` | `qi 运行` | 编译并直接运行奇语程序（支持 `--target wasm`，需 wasmtime 或 Node 18+） |
| `qi compile <文件> -o <产物>` | `qi 编译` | 编译本地可执行文件（支持 `--target wasm`） |
| `qi check <文件>` | `qi 检查` | 词法、语法与静态类型检查 |
| `qi test [路径]` | `qi 测试` | 运行 `*_测试.qi` / `*_测.qi` / `*_集成测.qi` 测试套件 |
| `qi pkg <子命令>` | `qi 包` | 管理注册中心与 Git 依赖（`qi.toml` / `qi.lock`） |
| `qi bindgen <头文件>` | `qi 绑定` | 从 C 头文件自动生成 `外部` FFI 声明 |
| `qi doctor <文件>` | `qi 诊断` | 静态环检测、CPU 火焰图（`--火焰图`）与堆剖析（`--内存详情`） |
| `qi debug --lldb <文件>` | `qi 调试` | 带 DWARF 调试信息编译并拉起 LLDB 断点调试 |
| `qi top --地址 <url>` | — | 终端实时监控 CPU%、RSS、堆分布与协程数 |
| `qi trace <文件>` | `qi 追踪` | CPU、内存与函数调用时间线 |
| `qi dap` | `qi 调试适配器` | 编辑器调试适配器（DAP） |
| `qi mcp` | — | 启动内置 stdio MCP 服务器供 AI 助手直连 |

## 性能基准

微基准墙钟时间中位数（毫秒，含进程启动，越小越好）：

| 基准项 | **奇语** | C `-O2` | Rust `-O` | Go | Java | Node.js | Python |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 递归斐波那契 `fib(35)` | **31** | 30 | 31 | 34 | 66 | 122 | 833 |
| 素数筛（2000 万） | **191** | 201 | 190 | 186 | 228 | 239 | 3988 |
| 曼德博 1000×1000 | **57** | 51 | 61 | 62 | 103 | 97 | 6144 |
| 字符串插值（300 万次） | **47** | 189 | 150 | 91 | 91 | 70 | 534 |
| 字符串追加（1000 万次） | **80** | 12 | 13 | 42 | 92 | 375 | 750 |
| 映射·过滤·归约（1000 个元素 × 2 万轮） | **23** | — | 12 | 67 | 84 | 165 | 1872 |
| 哈希表（100 万键） | **194** | — | 394 | 337 | 242 | 650 | 679 |
| 矩阵乘 512² × 4 | **89** | 88 | — | — | — | — | — |

并发与网络基准（对比 Go）：

| 场景 | **奇语** | Go |
| --- | ---: | ---: |
| 通道传递 200 万条消息 | **44 ms** | 67 ms |
| 最小 HTTP 服务（`qi-web` 对比 `net/http`，100 并发） | **6.5 万请求/秒**（P99 3.6 ms） | 6.6 万请求/秒（P99 3.5 ms） |
| 最小 HTTP 服务（`qi-web` 异步模式，无阻塞处理函数） | **7.0 万请求/秒**（P99 2.8 ms） | — |
| 多核 CPU 密集协程（1 线程 → 8 线程） | **104 ms → 31 ms**（3.4× 加速） | — |

> **测试环境**：Apple M1（8 核 / 16 GB）；微基准 2026-12-30，奇语 `3bb7c60` 默认优化级别；并发与网络 2026-12-23，奇语 v2026.12.22-2，Clang 23.1.7、rustc 1.100.1、Go 1.26.1、Node 24.23.0、Python 3.15.2。全部基准源码与原始结果位于 [`benchmarks/`](benchmarks/)；注意字符串与哈希表差距部分源于库实现差异（如 Rust 默认防碰撞哈希；Rust、Java、Python 的映射·过滤是惰性的），且同机压测存在 CPU 争抢。

## 仓库目录结构

本仓库是奇语工具链的统一主仓：

| 路径 | 语言 | 说明 |
| --- | --- | --- |
| [`src/`](src/) | Rust | 编译器前端、类型检查、LLVM 23 代码生成、CLI 与内置 MCP 服务 |
| [`stdlib/`](stdlib/) | Qi | 纯奇语编写的标准库模块（经 `build.rs` 嵌入编译器） |
| [`qi-runtime/`](qi-runtime/) | Rust | 独立运行时归档（原生、GUI 与 `wasm32-wasip1`） |
| [`qi-gui/`](qi-gui/) | Rust | 跨平台桌面界面库（`winit` + `softbuffer` + `egui` + 音视频） |
| [`qi-lsp/`](qi-lsp/) | Rust | 语言服务器（补全、定义跳转、诊断、重命名、格式化） |
| [`qi-tools/`](qi-tools/) | Rust | 开发工具集（`qifmt`、`qicheck`、`qidoc`、`qi-bindgen`、`qiprof`） |
| [`qi-vscode/`](qi-vscode/) | TypeScript | VS Code / Cursor 插件（语法高亮、代码片段、LSP、LLDB 调试） |
| [`qi-installer/`](qi-installer/) | Shell / WiX | Homebrew、Winget、macOS `.pkg` 与 Windows `.msi` 打包配方 |
| [`qi-tree-sitter/`](qi-tree-sitter/) | JS | Tree-sitter 语法定义与高亮查询 |
| [`examples/`](examples/) | Qi | 分类可运行示例（索引见 [`examples/README.md`](examples/README.md)） |
| [`benchmarks/`](benchmarks/) | Qi / C / Rust / Go | 跨语言微基准源码与原始 JSON 结果 |
| [`tests/`](tests/) | Rust / Qi / Shell | 单测、codegen 回归、DWARF、FFI、GUI、Wasm 与差分模糊测试 |

## 生态项目

上层框架与库全部用纯奇语编写，作为独立仓库发布在 [`qilang-project`](https://github.com/qilang-project)：

| 仓库 | 说明 |
| --- | --- |
| [qi-web](https://github.com/qilang-project/qi-web) | Web 应用框架（路由、中间件、SSE、WebSocket、LiveView、HTTP/2） |
| [qi-cli](https://github.com/qilang-project/qi-cli) | 命令行应用框架（多级命令树、持久标志、生命周期钩子） |
| [qi-harness](https://github.com/qilang-project/qi-harness) | LLM Agent 工程框架（工具循环、持久化图工作流、MCP、追踪与评估） |
| [qi-grpc](https://github.com/qilang-project/qi-grpc) | 原生 gRPC 服务端与客户端（HTTP/2 + Protobuf + TLS + 反射，与 Go/Java 互通） |
| [qi-kv](https://github.com/qilang-project/qi-kv) | 基于 Bitcask 模型的单文件嵌入式键值存储引擎（附 CLI 与 HTTP 服务） |
| [qi-graph](https://github.com/qilang-project/qi-graph) | 单文件嵌入式属性图、类 Cypher 查询、图特征算法与 RDFS 本体推理库 |
| [qi-test](https://github.com/qilang-project/qi-test) | 单元测试框架与进程内 HTTP / SSE / OpenAI Mock 服务 |
| [qi-pkg](https://github.com/qilang-project/qi-pkg) | 纯奇语包管理客户端 `qipkg`（对接 `pkg.qilang.org`） |

## 从源码构建

**前置依赖**：Rust 1.95+、LLVM 23 与 Clang。

```bash
git clone https://github.com/qilang-project/qi.git
cd qi

# macOS 安装 LLVM 23（Makefile 会自动识别 Cellar 路径）
brew install llvm@23

# 1. 编译独立运行时归档
make runtime

# 2. 编译编译器（产物位于 target/release/qi）
make build

# 3. 运行单元测试（完整回归请执行 make ci）
make test
```

编译整个 Rust 工具链工作区（`qi`、`qi-gui`、`qi-lsp`、`qi-tools`）：

```bash
cargo build --workspace --release
```

## 文档

- [文档总览](docs/README.md)
- [奇语之旅（12 课入门）](docs/奇语之旅.md)
- [语法参考](docs/语法参考.md)
- [包管理指南](docs/包管理指南.md)
- [调试与性能诊断](docs/调试与性能诊断.md)
- [部署与 CI/CD](docs/部署与CICD.md)

## 品牌资产

品牌 Logo、文件图标与吉祥物 **小奇（Xiao Qi）** 的完整矢量与位图资源位于 [`assets/brand/`](assets/brand/)。

## 代码签名策略

官方发行版的构建来源、签名验证与安全反馈见 [代码签名策略（CODE_SIGNING.md）](CODE_SIGNING.md)。

## 许可证

本项目采用 [MITNC-1.0 (MIT + NO CLAUDE License)](LICENSE) 协议。
