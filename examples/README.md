# 奇语（Qi）示例目录

本目录收录从入门到实战的可运行奇语示例，全部采用当前推荐中文语法，按主题分为 7 类：

| 目录 | 定位 | 代表示例 |
| --- | --- | --- |
| [`tour/`](tour/) | 《奇语之旅》12 课渐进式教程 | `01_你好奇语.qi` ～ `12_性能剖析与诊断.qi` |
| [`basic/`](basic/) | 语言核心专题（10 篇单文件） | `01_你好世界.qi`、`03_函数与闭包.qi`、`06_结构体与方法.qi`、`09_选项结果与异常.qi` |
| [`stdlib/`](stdlib/) | 标准库模块用法（12 篇单文件 + 3 个服务专题） | `JSON与数据格式.qi`、`加密与压缩.qi`、`日期与定时.qi`、`数据库.qi`、`多段表单.qi`、`HTTP/`、`网络/`、`MCP服务器/` |
| [`concurrency/`](concurrency/) | 并发、通道与异步（4 篇单文件） | `01_协程与通道.qi`、`02_选择与超时.qi`、`03_同步与原子计数.qi`、`04_异步与未来.qi` |
| [`gui/`](gui/) | 桌面图形界面（`标准库.图形化` / egui） | 控件、动画、精灵、键盘事件、海龟绘图、待办应用 |
| [`wasm/`](wasm/) | WebAssembly 编译目标（`--target wasm`） | 浏览器 Worker 运行、WASI shim 与宿主对拍 |
| [`advanced/`](advanced/) | 进阶工程专题 | `AI大模型/`、`FFI与导出库/`、`多包工程/`、`热重载/`、`性能分析/`、`算法/` |

## 快速运行

```bash
# 运行单个示例（qi run 与 奇 运行 等价）
qi run examples/tour/01_你好奇语.qi
奇 运行 examples/basic/01_你好世界.qi

# 批量回归运行全部无外部依赖示例
./scripts/run_examples.sh
./scripts/run_examples.sh --quick
```
