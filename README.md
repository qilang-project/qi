# 奇语（Qi）

一门全中文关键字的编译型编程语言。你用中文写代码，它通过 LLVM 23 直接编译成本地可执行文件——不依赖虚拟机，也不用装解释器，编译完就能直接跑。

[官网 qilang.org](https://qilang.org/) · [国内镜像](https://qilang.superleo.cn/) · [语言文档](https://qilang.org/docs/) · [下载最新版本](https://github.com/qilang-project/qi/releases/latest)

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
包 主程序;

函数 入口() {
    变量 名字 = "世界";
    打印行("你好，${名字}！");
}
```

运行或编译成可执行文件：

```bash
qi run 你好.qi              # 编译并运行（也可写 qi 运行 你好.qi）
qi build 你好.qi -o 你好    # 编译出独立可执行文件
qi check 你好.qi            # 只检查语法
```

### 看看长什么样

```qi
包 主程序;

函数 工人(编号: 整数, 结果: 通道<整数>) {
    结果 <- 编号 * 10;
}

函数 入口() {
    变量 通道1 = 通道<整数>(2);
    启动 工人(1, 通道1);
    启动 工人(2, 通道1);

    变量 总和 = (<-通道1) + (<-通道1);
    打印行("总和 = ${总和}");
}
```

支持中英文标点混用（`;` / `；`、`:` / `：` 等）。完整语法见 [语言完整指南](docs/Qi语言完整指南.md) 和 [基础语法规范](docs/基础语法规范.md)。

## 特点

- **全中文表达**：关键字、类型、标准库接口都是中文，读代码像读说明。
- **原生速度**：基于 LLVM 23 生成机器码，计算性能与 C / Go / Rust 同量级，支持交叉编译到 Linux、Windows 与 WebAssembly（`--target wasm`）。
- **省心的并发与内存**：内置类似 Go 的轻量协程（`启动`）与通道（`通道<T>`），自动引用计数回收内存，带 `尝试/捕获/最终` 异常机制。
- **开箱即用的标准库**：内置 39 个模块，涵盖 HTTP、JSON、SQLite/PostgreSQL/MySQL、Redis、WebSocket、加密、正则、大模型调用、MCP、桌面 GUI 等。
- **友好的报错**：编译出错时直接标出中文源码的行列位置和修改建议。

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

[MIT](LICENSE)
