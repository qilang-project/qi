# 奇语（Qi）示例目录

本目录收录奇语从入门到进阶的可运行示例程序，按主题分为 7 个目录：

| 目录 | 内容说明 |
| --- | --- |
| `tour/` | 12 课渐进式入门（《奇语之旅》配套源码：`01_你好奇语.qi` ～ `12_性能剖析与诊断.qi`） |
| `basic/` | 语言核心语法：变量、函数、枚举、泛型、选项与结果、闭包、字符串插值、内存管理、C FFI 与回调 |
| `stdlib/` | 标准库模块用法：HTTP、JSON、加密、正则、数据库、日期时间、压缩、路径、向量、张量、MCP 服务器等 |
| `concurrency/` | 并发与协程：轻量协程（`启动`）、通道（`通道<T>`）、`选择` 超时、原子计数、互斥锁与多核协程回归用例 |
| `gui/` | 桌面图形界面（`标准库.图形化` / egui）：控件、动画、精灵、键盘事件、海龟绘图与待办应用 |
| `wasm/` | WebAssembly 编译目标（`--target wasm`）：浏览器 Worker 运行、WASI shim 以及 HTTP / LLM 宿主对拍 |
| `advanced/` | 进阶专题：大模型原语（流式/并行/工具调用）、多包管理、特性系统、算法、热重载、多线程 FFI 与性能分析 |

## 快速运行

```bash
# 运行单个示例
qi run examples/tour/01_你好奇语.qi
qi run examples/basic/教程_语言核心.qi

# 批量运行全部稳定回归示例
./scripts/run_examples.sh
./scripts/run_examples.sh --quick
```
