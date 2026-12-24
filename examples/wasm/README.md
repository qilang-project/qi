# Qi → WebAssembly

```bash
qi --target wasm run 程序.qi                    # 编译并运行（wasmtime 或 Node 18+）

qi --target wasm compile 程序.qi -o 程序.wasm   # 只编译
wasmtime run 程序.wasm
```

一步到位：编译器出 wasm32 目标文件，再自己调 wasm-ld 链上 wasi libc 和 wasm 版运行时。
产物是标准的 **wasm32-wasip1** 模块，wasmtime / wasmer / 浏览器（配一个 WASI shim）都能跑。

## 要装什么

| 东西 | 从哪来 | 用途 |
|---|---|---|
| wasm-ld | `rustup target add wasm32-wasip1`（自带 rust-lld）；或 `brew install lld` / `apt install lld` | 链接 |
| wasi sysroot | 同上 rustup 目标（crt1-command.o + libc.a）；或 `apt install wasi-libc` | libc |
| wasm 运行时归档 | **发布包自带**（`lib/qi/libqi_runtime_wasm.a`，2026.09.06-1 起）；源码构建：`cd qi-runtime/wasm && cargo build --release --target wasm32-wasip1` | qi 运行时 |
| wasmtime | `brew install wasmtime` | 命令行里跑 |

编译器按上面的顺序自己找，找不到就报中文提示。也能用环境变量钉死：
`QI_WASM_LD` / `QI_WASM_SYSROOT` / `QI_WASM_RUNTIME_LIB`。

`-o 程序.o`（或不给 `-o`）只出目标文件、不链接，给想自己链的人用。

## 本目录

```
构建.sh        重建 wasm 运行时 → 编译 → wasmtime 跑 → 提示浏览器版
试炼.qi 你好.qi 两个演示程序
index.html    浏览器里跑同一个 .wasm（支持主线程与 Web Worker 两种模式）
wasi-shim.js  浏览器最小 WASI + qi_host HTTP 桥接（含 env / args / fd_write / 时钟 / 随机 / runQiWasmInWorker）
qi-worker.js  浏览器 Web Worker 运行器（供 HTTP / 大模型 同步请求使用，不卡主线程）
试_http.mjs   Node 端到端 HTTP + HTTP流 原生/WASM 对拍脚本
试_llm.mjs    Node 端到端 大模型（对话/工具/SSE流/可靠流V2/嵌入）原生/WASM 对拍脚本
```

```bash
./构建.sh                              # 试炼.qi → 试炼.wasm，wasmtime 跑
python3 -m http.server 43510           # 然后开 http://localhost:43510/index.html
```

浏览器侧只要这一句（纯计算用 `runQiWasm`，涉及 HTTP / 大模型用 `runQiWasmInWorker`）：

```js
import { runQiWasm, runQiWasmInWorker } from './wasi-shim.js';
const code = await runQiWasm(await (await fetch('程序.wasm')).arrayBuffer(), text => out.textContent += text);

// 带环境变量在 Worker 中运行 HTTP / 大模型程序
const llmCode = await runQiWasmInWorker('智能体.wasm', text => out.textContent += text, {
  env: { QI_LLM_ENDPOINT: 'https://api.openai.com/v1', QI_LLM_KEY: 'sk-...' },
});
```

## 运行时是怎么来的

`qi-runtime/wasm` 这个 crate 自己几乎没有代码：字符串 / JSON / 列表 / 哈希表 / 字节切片 /
数学 / 时间 / 闭包 / 反射 / 正则 / 加密 / 压缩 / 向量 / 词法索引，全部用 `#[path]` 把主运行时
`qi-runtime/src/stdlib/*.rs` **原样编进来**。在 wasm 里跑的就是原生那份代码，行为逐字节一致，
改一处两边都改。只有跟宿主强相关的几件是手写的：打印、分配、goroutine、Future、异常。

为什么不直接给 qi-runtime 加个 feature：它的非可选依赖里有 rusqlite（bundled sqlite）和
reqwest → rustls → aws-lc-sys 两棵原生 C 库树，build script 在 wasm32 上直接失败，跟
feature 开关无关。

## wasm 里能用什么、不能用什么

**能**：
- **完整语言核心**：简体/繁体/纯英文三语语法、结构体、枚举、闭包、方法链、泛型、匹配、ARC、可增长数组、字符串插值
- **纯计算与生态标准库**：字符串、JSON、CSV、YAML、JWT、定时（Cron）、日志、测试断言、环境变量、列表、哈希表/字典、字节切片、数学、时间、正则、加密、随机、压缩、向量、向量索引、张量、词法索引、反射、multipart、取消令牌、邮箱、路径、WASI 文件读写（wasmtime 需 `--dir .` 授权；浏览器 shim 无真实文件系统）
- **HTTP 与流式 HTTP**：`标准库.HTTP`（`获取`/`发送`/`请求`/`获取状态码`/`请求头`/`打开流`/`读取流` 等）通过 `qi_host` 宿主桥接在浏览器 Worker 或 Node 中与原生逐字节一致
- **大模型原语（`标准库.大模型`）**：OpenAI / Anthropic / Gemini 对话、多轮历史、工具调用、SSE 流式对话、可靠流 V2、文本嵌入（`嵌入` / `相似度`）、预算与提示缓存计数，同样通过 `qi_host` HTTP 桥接在 Worker / Node 中与原生行为一致

**不能**（链接期报 `undefined symbol: qi_xxx`，编译器会附提示）：TCP/WebSocket/TLS 服务端监听、SQLite/Postgres/MySQL、Redis、MCP stdio 子进程、gRPC、图形化（GUI）、子进程、操作系统信号。

**语义上退化的**：

- `启动`（goroutine）**就地同步执行**。wasm32-wasip1 没有第二根线程。「启动几个任务再
  等待组.等待」结果一样只是不并行；「启动一个死循环的后台任务」会先把主线程占住。
- `未来<T>` / `等待`：Future 一出生就已完成，`等待` 立刻返回。
- `尝试 / 捕获`：**做不出来**。wasi libc 没有 setjmp/longjmp（要 wasm 异常处理提案 +
  `-mllvm -wasm-enable-sjlj` + libsetjmp，rustup 的 sysroot 里没有）。用到 `尝试` 的程序
  链接期报 `setjmp` 未定义；单独的 `抛出` 是打印消息然后退出码 1。
- 没有 fsync、`进程统计` 那组读到的都是 0（浏览器 shim 现已支持 `env`/`args` 透传给 `标准库.环境`）。

## 验证方式

- `qi/tests/wasm/断言.sh`（12 组核心与生态标准库用例）：支持 `wasmtime` 或 Node 内置 `node:wasi`，原生与 WASM stdout 逐字节一致。
- `qi/tests/wasm/http断言.sh`：本地真实 HTTP 服务器，对拍 `标准库.HTTP` 与流式读取（`打开流`/`读取流`）。
- `qi/tests/wasm/llm断言.sh`：本地模拟 OpenAI 服务器，对拍 `标准库.大模型`（对话/多轮/工具调用/SSE流/可靠流V2/嵌入与相似度/环境变量）。
- `make wasm` 一次性运行以上全部三套回归。

2026-09-05 第一次拿全部示例语料（410 个能编到 wasm 的程序）做原生 vs wasm 差分，抓到两个
真 bug：数组槽位按元素类型做 GEP（x86_64 上指针和 i64 都是 8 字节所以从没暴露，wasm32 上
`数组<字符串>` 第 1 个元素压在长度头的高 32 位上），以及浮点打印少 `.0`。都修了。

## 已知边界

- 单线程；数据集受 wasm 线性内存约束（默认 4GB 上限，wasmtime 可配）
- `尝试/捕获` 不可用（见上）
- 浏览器 shim 的 `poll_oneoff`（睡眠）是忙等，主线程会卡；要长时间跑放 Worker 里
- 编译器本身没有编到 wasm：浏览器里编译任意用户代码仍要服务端（见 qi-playground）
