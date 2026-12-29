# 奇语（Qi）文档

| 分类 | 文档 | 说明 |
| --- | --- | --- |
| **快速上手** | [奇语之旅（12 课）](奇语之旅.md) | 12 个可直接运行的渐进式教程，涵盖核心语法、并发、JSON 与性能剖析 |
| **语言参考** | [语法参考](语法参考.md) | 29 硬保留字、控制流、闭包推导、结构体与类型别名、块级实现、错误处理与并发异步 |
| **标准库** | [标准库总览](../stdlib/README.md) | 56 个内置模块完整导航（16 个纯奇语自举层 + 原生运行时层） |
| **工程与包** | [包管理指南](包管理指南.md) | `qi 包` / `奇 包`、`qi.toml`、`qi.lock` 与本地多仓 `qi工作区.toml` |
| **调试诊断** | [调试与性能诊断](调试与性能诊断.md) | `qi doctor`、火焰图、按类型堆剖析、`/debug/qi`、`qi top` 与 LLDB |
| **构建部署** | [部署与 CI/CD](部署与CICD.md) | GitHub Actions（`setup-qi`）、极简 Docker 镜像与零 Docker 交叉编译 |

## 常用入口

- **命令行（中英等价）**：`qi run 程序.qi` / `奇 运行 程序.qi` · `qi compile` / `奇 编译` · `qi test` / `奇 测试`
- **示例代码**：[`examples/README.md`](../examples/README.md)
- **在线体验**：[qilang.org/docs](https://qilang.org/docs/) · [play.qilang.org](https://play.qilang.org/)
