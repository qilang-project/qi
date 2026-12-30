# Qi → WebAssembly

```bash
qi --target wasm run 程序.qi                           # 编译并运行（wasmtime 或 Node 22+）
qi --target wasm test 测试目录                          # 在 Wasm 中运行纯 Qi 测试套件
qi --target wasm compile 程序.qi -o 程序.wasm           # 编译为独立 WASI Command 模块
qi --target wasm compile --lib dynamic 库.qi -o 库.wasm  # 编译为 WASI Reactor 库 + .d.ts 类型声明
wasmtime run 程序.wasm
```

一步到位：编译器启用现代 WebAssembly 3.0 特性（`SIMD128`、`bulk-memory`、`multivalue`、`reference-types`、标准 `exception-handling` `try_table`/`exnref`），出 wasm32 目标文件后直接调 `wasm-ld` 链接 `wasi-libc` 与 `libqi_runtime_wasm.a`（带 `--gc-sections`）。产物可在 Wasmtime、Node 22+、Deno、Cloudflare Workers 与现代浏览器中直接运行。

## 要装什么

| 东西 | 从哪来 | 用途 |
|---|---|---|
| wasm-ld | `rustup target add wasm32-wasip1`（自带 rust-lld）；或 `brew install lld` / `apt install lld` | 链接 |
| wasi sysroot | 同上 rustup 目标（`crt1-command.o` / `crt1-reactor.o` + `libc.a`）；或 `apt install wasi-libc` | libc |
| wasm 运行时归档 | **发布包与本地构建自带**（`lib/qi/libqi_runtime_wasm.a`，`scripts/同步本地构建.sh` 自动同步） | qi 运行时 |
| wasmtime / Node 22+ | `brew install wasmtime` 或 `node` | 命令行运行与测试 |

可通过环境变量覆写路径：`QI_WASM_LD` / `QI_WASM_SYSROOT` / `QI_WASM_RUNTIME_LIB` / `QI_WASM_RUNNER`。

## 本目录

```
构建.sh        重建 wasm 运行时 → 编译 → wasmtime 跑 → 提示浏览器版
试炼.qi 你好.qi 两个演示程序
index.html    浏览器里跑同一个 .wasm（支持主线程与 Web Worker 两种模式）
wasi-shim.js  浏览器 WASI Preview 1 + MemFS 虚拟文件系统 + 非阻塞睡眠 + qi_host HTTP 桥接 + loadQiWasmLib
qi-worker.js  浏览器 Web Worker 运行器（供 HTTP / 大模型 同步请求与 Atomics.wait 睡眠使用）
试_http.mjs   Node 端到端 HTTP + HTTP流 原生/WASM 对拍脚本
试_llm.mjs    Node 端到端 大模型（对话/工具/SSE流/可靠流V2/嵌入）原生/WASM 对拍脚本
```

浏览器侧用法：

```js
import { runQiWasm, runQiWasmInWorker, loadQiWasmLib } from './wasi-shim.js';

// 1) 运行独立程序（可预置 MemFS 虚拟文件）
const code = await runQiWasm(wasmBytes, text => out.textContent += text, {
  files: { '/config.toml': 'name = "qi"\n' },
});

// 2) 在 Worker 中运行 HTTP / 大模型程序
const llmCode = await runQiWasmInWorker('智能体.wasm', text => out.textContent += text, {
  env: { QI_LLM_ENDPOINT: 'https://api.openai.com/v1', QI_LLM_KEY: 'sk-...' },
});

// 3) 加载 `qi --target wasm compile --lib` 导出的库模块（WASI Reactor）
const lib = await loadQiWasmLib(libWasmBytes);
const sum = lib.exports.qi_add(10n, 32n);
const greeting = lib.callStringFn('qi_greet', '奇语');
```

## 支持能力边界

**完整支持**：
- **完整语言核心**：三语语法、结构体、枚举、泛型、模式匹配、闭包、方法链、ARC、活检安全弱引用（`弱` 字段 / `闭包 [弱 x]`）、可增长数组、字符串插值、**完整 `尝试 / 捕获 / 最终 / 抛出`（含嵌套尝试、数组越界、除零、悬垂弱引用异常捕获）**
- **53 个原生复用标准库模块**：字符串、JSON、CSV、YAML、TOML/INI 配置（`标准库.配置`）、Protobuf 动态编解码（`标准库.Protobuf`）、Web 路由与 HTTP 编解码（`标准库.Web运行时`）、命令行参数解析（`标准库.命令行`）、裸内存原语（`标准库.内存`）、进程内存统计（`标准库.进程统计`，报告实时 Wasm 线性内存字节数）、JWT、定时（Cron）、日志、测试断言、环境变量、列表、哈希表/字典、字节切片、数学、时间、正则、加密（含 Argon2id 口令哈希与恒定时间比对）、随机、压缩、向量、向量索引、张量、词法索引、反射、multipart、取消令牌、邮箱、路径、WASI 文件与目录读写（`wasmtime`/`Node` 挂载 `.` 与 `/tmp`，浏览器由 `wasi-shim.js` MemFS 提供）
- **HTTP 与大模型**：`标准库.HTTP`、`标准库.HTTP流`、`标准库.大模型` 经 `qi_host` 桥接在 Worker / Node 中与原生逐字节一致
- **库导出与测试**：`qi --target wasm compile --lib` 输出 WASI Reactor `.wasm` + `.d.ts`；`qi --target wasm test` 直接在 Wasm 中跑测试套件

**语义退化**：
- `启动`（goroutine）在单线程 `wasm32-wasip1` 上就地同步执行；`未来<T>` 一创建即完成。
- 浏览器主线程若禁用 `SharedArrayBuffer`，`poll_oneoff` 睡眠退化为忙等（Worker 中自动走 `Atomics.wait` 非阻塞睡眠）。

**不支持**（链接期报 `undefined symbol`）：
- 原生服务端监听（TCP / WebSocket / TLS 服务端、gRPC 监听）、SQLite/Postgres/MySQL、Redis、原生桌面 GUI、子进程、POSIX 信号。
- 编译器自身未编译到 Wasm（浏览器在线编译仍需服务端）。

## 验证方式

- `qi/tests/wasm/断言.sh`：核心语法、异常处理、弱引用与生态标准库原生/Wasm 逐字节对拍
- `qi/tests/wasm/http断言.sh` & `qi/tests/wasm/llm断言.sh`：HTTP + 流式 + 大模型端到端对拍
- `qi/tests/wasm/运行断言.sh`：`qi --target wasm run` 双运行器（`wasmtime` + `Node`）回归
- `qi/tests/wasm/库导出断言.sh`：`qi --target wasm compile --lib` Reactor 导出 + `.d.ts` + Node 调用验证
- `qi/tests/wasm/浏览器MemFS断言.sh`：`wasi-shim.js` 内存虚拟文件系统端到端验证
