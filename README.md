<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/qi-lockup-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/qi-lockup-light.svg">
    <img src="assets/brand/qi-lockup-light.svg" alt="Qi 奇语" height="64">
  </picture>
</p>

<p align="center">
  <strong>一门全中文关键字的编译型编程语言，基于 LLVM 23 直接编译成本地可执行文件。</strong>
</p>

<p align="center">
  <a href="https://qilang.org/">官网 qilang.org</a> ·
  <a href="https://play.qilang.org/">在线体验</a> ·
  <a href="https://qilang.superleo.cn/">国内镜像</a> ·
  <a href="https://qilang.org/docs/">语言文档</a> ·
  <a href="https://github.com/qilang-project/qi/releases/latest">下载最新版本</a>
</p>

## 安装

**macOS（Homebrew）：**

```bash
brew install qilang-project/qi/qi
```

**macOS / Linux（一键脚本）：**

```bash
curl -fsSL https://raw.githubusercontent.com/qilang-project/qi/main/scripts/install.sh | bash
```

**Windows：** 从 [Releases](https://github.com/qilang-project/qi/releases/latest) 下载预编译包，或使用 `winget install qilang-project.qi`。

## 30 秒上手

新建 `你好.qi`：

```qi
包 主程序

函数 入口() {
    变量 名字 = "世界"
    打印行("你好，${名字}！")
}
```

运行、诊断或编译成可执行文件：

```bash
qi run 你好.qi                              # 编译并运行（别名 qi 运行）
qi compile 你好.qi -o 你好                  # 编译出独立可执行文件（别名 qi 编译）
qi check 你好.qi                            # 语法 + 类型检查（别名 qi 检查）
qi doctor 你好.qi --火焰图 out.svg --内存详情 # 环检测 + CPU 火焰图 + 按类型内存剖析
qi debug --lldb 你好.qi                     # DWARF + 中文 LLDB 断点调试
qi top --地址 http://127.0.0.1:46060        # 终端实时监控 CPU%/RSS/堆分布/协程
```

### 看看长什么样

```qi
包 主程序

函数 工人(编号: 整数, 结果: 通道<整数>) {
    结果 <- 编号 * 10
}

函数 入口() {
    变量 通道1 = 通道<整数>(2)
    启动 工人(1, 通道1)
    启动 工人(2, 通道1)

    变量 总和 = (<-通道1) + (<-通道1)
    打印行("总和 = ${总和}")
}
```

支持可选分号（ASI）、中文属格（`自身的姓名`、`客人的年龄`）、管道 `|>`、`=>` 箭头体、`如果 ... 否则` 值表达式以及中英文标点混用。

- 12 课渐进式入门：[奇语之旅（Tour of Qi）](docs/奇语之旅.md)
- 完整参考：[语言完整指南](docs/Qi语言完整指南.md) · [基础语法规范](docs/基础语法规范.md)
- 运维与工程：[调试与性能诊断指南](docs/调试与性能诊断指南.md) · [CI/CD 与容器部署指南](docs/CICD与容器部署指南.md)

## 特点

- **全中文表达**：关键字、类型、标准库接口都是中文，读代码像读说明。
- **原生速度**：基于 LLVM 23 生成机器码，计算性能与 C / Go / Rust 同量级，支持交叉编译到 Linux、Windows 与 WebAssembly（`--target wasm`）。
- **省心的并发与内存**：内置类似 Go 的轻量协程（`启动`）与通道（`通道<T>`），自动引用计数回收内存，带 `尝试/捕获/最终` 异常机制。
- **开箱即用的标准库**：内置 39 个模块，涵盖 HTTP、JSON、SQLite/PostgreSQL/MySQL、Redis、WebSocket、加密、正则、大模型调用、MCP、桌面 GUI 等。
- **友好的报错与全套诊断工具**：编译报错直指中文行列与修改建议；运行时内置崩溃中文调用栈、`qi doctor --火焰图 --内存详情`、`qi debug --lldb`、`/debug/qi` 实时诊断面板与 `qi top` 终端监控，以及内置 `qi mcp` 供 AI 编程助手直连。

## 性能

在微基准上，奇语的计算性能与 C / Rust / Go 同量级。下表为墙钟时间中位数（毫秒，含进程启动，越小越好）：

| 基准 | **奇语** | C `-O2` | Rust `-O` | Go | Java | Node | Python |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 递归斐波那契 fib(35) | **31** | 30 | 31 | 34 | 64 | 123 | 827 |
| 素数筛 2000 万 | **201** | 215 | 195 | 189 | 227 | 241 | 4003 |
| 曼德博 1000×1000 | **57** | 50 | 60 | 61 | 102 | 98 | 5541 |
| 字符串拼接 300 万次 | **51** | 192 | 154 | 93 | 95 | 74 | 559 |
| 哈希表 100 万键 | **202** | – | 392 | 334 | 221 | 607 | 673 |
| 矩阵乘 512² ×4 | **88** | 88 | – | – | – | – | – |

并发与网络，和 Go 对比：

| 项目 | **奇语** | Go |
| --- | ---: | ---: |
| 通道传递 200 万条消息 | **44 ms** | 67 ms |
| 最小 HTTP 服务吞吐（qi-web 对 `net/http`，100 并发） | **6.5 万请求/秒** | 6.6 万请求/秒 |
| 同上，P99 延迟 | **3.6 ms** | 3.5 ms |
| 同上，qi-web 异步模式 `运行应用_异步`：吞吐 / P99 | **7.0 万请求/秒 / 2.8 ms** | – |
| 哈希表基准的内存峰值 | **134 MB** | 90 MB |

CPU 密集协程从 1 个工作线程的 104 ms 降到 8 个的 31 ms（3.4 倍；M1 为 4 性能核 + 4 能效核）。

> **测试条件**：2026-12-23，Apple M1（8 核 / 16 GB），qi v2026.12.22-2 默认优化级别，clang 23.1.7、rustc 1.100.1、Go 1.26.1、Node 24.23.0、Python 3.15.2。CPU 基准每项 7 次（Python 2 次），通道 3 次；HTTP 三个服务轮流各测 7 次取中位数，链接的是含关闭信号修复的 qi-runtime 本地构建。
>
> **怎么看这些数字**：这是微基准，不代表大型应用的表现。字符串与哈希表的差距部分来自库实现（C 用 `snprintf`，Rust 默认哈希抗碰撞攻击但较慢）；哈希表一项的测量波动约 20%；HTTP 压测工具 `hey` 与服务同机运行，会争抢 CPU，不是吞吐上限，P99 单次波动也大（同步模式 3.1–11.6 ms，Go 3.3–5.1 ms）。异步模式只适合不阻塞的处理函数。

## 生态项目

| 项目 | 做什么 |
| --- | --- |
| [qi-runtime](https://github.com/qilang-project/qi-runtime) | 运行时与 39 个标准库模块的原生实现 |
| [qi-web](https://github.com/qilang-project/qi-web) | Web 框架，支持路由、中间件与 LiveView 实时页面 |
| [qi-gui](https://github.com/qilang-project/qi-gui) | 跨平台桌面界面库（窗口、控件、2D 画布、音视频） |
| [qi-cli](https://github.com/qilang-project/qi-cli) | 命令行应用框架 |
| [qi-harness](https://github.com/qilang-project/qi-harness) | LLM Agent 开发框架 |
| [qi-lsp](https://github.com/qilang-project/qi-lsp) · [qi-vscode](https://github.com/qilang-project/qi-vscode) | 语言服务器与 VS Code 插件 |
| [qi-tools](https://github.com/qilang-project/qi-tools) | 代码格式化（`qifmt`）等开发工具 |
| [qi-lang](https://github.com/qilang-project/qi-lang) | 给 Claude Code / Codex 等 AI 助手用的奇语编程技能 |

更多示例见 [示例/](示例/) 目录，更多子项目见 [qilang-project 主页](https://github.com/qilang-project)。

## 品牌与吉祥物

奇语的品牌标识将中文代码块括号 `【】` 与字母 `Q` 融合为一，吉祥物为小麒麟 **小奇（Xiao Qi）**。完整矢量 Logo、图标与设定表见 [assets/brand/](assets/brand/)。

<p align="center">
  <img src="assets/brand/xiao-qi.jpg" alt="奇语吉祥物：小奇" width="220">
  &nbsp;&nbsp;&nbsp;
  <img src="assets/brand/xiao-qi-sheet.jpg" alt="小奇三视图与贴纸设定表" width="420">
</p>

## 从源码构建

需要 **Rust 1.95+**、**LLVM 23** 和 **Clang**，以及同级目录的 `qi-runtime`：

```bash
git clone https://github.com/qilang-project/qi.git
git clone https://github.com/qilang-project/qi-runtime.git

cd qi
make runtime     # 先编译运行时归档
make build       # 编译编译器（产物在 target/release/qi）
make test        # 运行单元测试
```

- **macOS**：`brew install llvm@23`（`Makefile` 会自动定位本机 LLVM 23 目录）
- **Linux**：参考 [LINUX.md](LINUX.md)

## 许可证

[MITNC-1.0 (MIT + NO CLAUDE License)](LICENSE)
