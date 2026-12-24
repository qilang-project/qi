# 奇语标准库（Standard Library）

奇语标准库采用**两层架构**：底层系统调用、加密、网络协议、数据库驱动与高性能容器由 Rust 原生实现并编译为静态运行时归档；上层协议封装与纯算法模块用纯奇语自举编写，并在编译期通过 [`build.rs`](../build.rs) 直接嵌入编译器二进制。

```text
qi/
├── stdlib/                      # 纯奇语自举层（16 个模块，编译期 include_str! 嵌入）
│   ├── 大模型.qi                 # OpenAI / Anthropic 对话、流式、工具调用与嵌入封装
│   ├── 时间.qi                   # 日期时间日历运算、加减月年与本地墙钟转换
│   ├── 事件流.qi                 # SSE (Server-Sent Events) 逐帧解析与封装
│   ├── 路径.qi                   # 路径词法拼接、文件名、父目录与扩展名
│   ├── CSV.qi                   # RFC 4180 CSV 解析、生成与文件读写
│   ├── JWT.qi                   # HS256 / HS384 / HS512 签发、验签与无验签解码
│   ├── 日志.qi                   # 分级结构化日志（文本 / JSON 双格式 + 文件轮转）
│   ├── 定时.qi                   # 标准 5 段 Cron 表达式解析、匹配与下次触发计算
│   ├── 多段表单.qi               # multipart/form-data 二进制安全解析
│   ├── 配置.qi                   # INI 配置文件读写（TOML 读写回落至 Rust FFI）
│   ├── 测试.qi                   # 内置基础断言与测试输出
│   ├── MCP服务器.qi              # JSON-RPC 2.0 派发、工具/资源/提示管理、stdio/HTTP 与 P2 通知
│   ├── 货币.qi                   # 带币种的金额，不同币种相加会报错
│   ├── 数据库.qi                 # 数据库类型化接口（插入拿行号、出错拿原因）
│   └── MCP客户端.qi              # JSON-RPC 响应解包、自动分页与高层 MCP 协议（底层传输回落 Rust）
├── qi-runtime/src/
│   ├── stdlib/                  # 原生标准库模块（数据、并发、加密、数据库、GUI、AI 等）
│   └── io/                      # 原生 I/O 与网络协议（TCP/UDP、HTTP/1.1、HTTP/2、TLS、WS、gRPC）
└── src/codegen/module_registry.rs  # 编译器标准库符号注册表
```

> 使用时通过 `导入 标准库.<模块名>`（如 `导入 标准库.JSON 作为 J`）即可直接调用，无需在 `qi.toml` 声明外部依赖。
> 开发期可通过 `QI_STDLIB_QI=stdlib` 热覆盖内置源码，或通过 `QI_STDLIB_FFI=<模块名>` 切回 Rust FFI 做对拍。

---

## 完整模块导航（共 56 个内置模块）

### 1. 纯奇语自举模块（`stdlib/`，16 个）

| 模块 | 源码 | 说明 |
| --- | --- | --- |
| `大模型`（高层） | [`stdlib/大模型.qi`](大模型.qi) | 大模型对话、流式输出、工具调用与嵌入封装（底层传输见 `qi-runtime/src/stdlib/llm_ffi.rs`） |
| `时间`（高层） | [`stdlib/时间.qi`](时间.qi) | 公历日历算术、加减月年与本地墙钟换算（时钟与格式化见 `qi-runtime/src/stdlib/datetime.rs`） |
| `事件流` | [`stdlib/事件流.qi`](事件流.qi) | SSE（Server-Sent Events）逐帧解析与构造 |
| `路径`（词法） | [`stdlib/路径.qi`](路径.qi) | 路径拼接、文件名、父目录与扩展名（文件系统查询回落 `qi-runtime/src/stdlib/path_ffi.rs`） |
| `CSV` | [`stdlib/CSV.qi`](CSV.qi) | RFC 4180 CSV 解析、二维/对象数组 JSON 互转与文件读写 |
| `JWT` | [`stdlib/JWT.qi`](JWT.qi) | HS256 / HS384 / HS512 签发、常量时间验签（含 `exp`/`nbf`）与无验签解码 |
| `日志` | [`stdlib/日志.qi`](日志.qi) | 分级结构化日志（文本 / JSON 双格式、带字段与按文件大小自动轮转） |
| `定时` | [`stdlib/定时.qi`](定时.qi) | 标准 5 段 Cron 表达式校验、匹配、下次触发计算与解析详情 |
| `多段表单` | [`stdlib/多段表单.qi`](多段表单.qi) | `multipart/form-data` 二进制安全表单与文件上传解析 |
| `配置`（INI） | [`stdlib/配置.qi`](配置.qi) | INI 配置文件读写（TOML 读写回落 `qi-runtime/src/stdlib/config_ffi.rs`） |
| `测试` | [`stdlib/测试.qi`](测试.qi) | 内置基础测试断言与结果输出 |
| `文件` | [`stdlib/文件.qi`](文件.qi) | 返回 `结果` / `选项` 的文件读写 |
| `货币` | [`stdlib/货币.qi`](货币.qi) | 带币种的金额：同币种精确加减，不同币种必须先 `换算`，否则抛出错误 |
| `数据库`（类型化） | [`stdlib/数据库.qi`](数据库.qi) | `插入` / `更新` / `查行` / `写入` 与参数拼接（连接、事务与驱动见 `database_ffi.rs`） |
| `MCP服务器` | [`stdlib/MCP服务器.qi`](MCP服务器.qi) | 完整 MCP 服务端（工具/资源/提示管理、JSON-RPC 2.0 派发、stdio/Streamable HTTP、P2 通知） |
| `MCP客户端`（高层） | [`stdlib/MCP客户端.qi`](MCP客户端.qi) | JSON-RPC 解包、游标自动分页与高层 MCP 协议（底层 stdio/HTTPS 传输回落 `mcp_client_ffi.rs`） |

### 2. 核心类型、容器与数学

| 模块 | 实现位置 | 说明 |
| --- | --- | --- |
| `字符串` | [`qi-runtime/src/stdlib/string_ffi.rs`](../qi-runtime/src/stdlib/string_ffi.rs) | UTF-8 字符串查找、切分、替换、大小写与插值格式化 |
| `字节切片` | [`qi-runtime/src/stdlib/bytes_ffi.rs`](../qi-runtime/src/stdlib/bytes_ffi.rs) | 二进制安全字节缓冲、切片与文件直读 |
| `列表` | [`qi-runtime/src/stdlib/list.rs`](../qi-runtime/src/stdlib/list.rs) | 动态数组与字符串/整数/指针列表句柄 |
| `哈希表` | [`qi-runtime/src/stdlib/hashmap.rs`](../qi-runtime/src/stdlib/hashmap.rs) | 字符串键值哈希表 |
| `数学` | [`qi-runtime/src/stdlib/math_ffi.rs`](../qi-runtime/src/stdlib/math_ffi.rs) | 常用数学函数（热路径降级为 LLVM intrinsic） |
| `随机` | [`qi-runtime/src/stdlib/random_ffi.rs`](../qi-runtime/src/stdlib/random_ffi.rs) | 随机数与 UUID v4 生成 |
| `正则` | [`qi-runtime/src/stdlib/regex_ffi.rs`](../qi-runtime/src/stdlib/regex_ffi.rs) | 正则匹配、捕获与替换 |
| `反射` | [`qi-runtime/src/stdlib/reflect_ffi.rs`](../qi-runtime/src/stdlib/reflect_ffi.rs) | 运行时类型与结构体字段信息 |

### 3. 数据格式、编码与存储

| 模块 | 实现位置 | 说明 |
| --- | --- | --- |
| `JSON` | [`qi-runtime/src/stdlib/json_ffi.rs`](../qi-runtime/src/stdlib/json_ffi.rs) | JSON 编解码、对象/数组构造与路径访问 |
| `YAML` | [`qi-runtime/src/stdlib/yaml_ffi.rs`](../qi-runtime/src/stdlib/yaml_ffi.rs) | YAML 文档解析与序列化 |
| `配置`（TOML） | [`qi-runtime/src/stdlib/config_ffi.rs`](../qi-runtime/src/stdlib/config_ffi.rs) | TOML 配置文件读写（INI 已迁入 [`stdlib/配置.qi`](配置.qi)） |
| `加密` | [`qi-runtime/src/stdlib/crypto_ffi.rs`](../qi-runtime/src/stdlib/crypto_ffi.rs) | MD5、SHA-256/512、HMAC-SHA256/384/512、Base64 |
| `压缩` | [`qi-runtime/src/stdlib/compress_ffi.rs`](../qi-runtime/src/stdlib/compress_ffi.rs) | gzip / deflate 字节与文件压缩解压 |
| `协议` | [`qi-runtime/src/stdlib/protobuf_ffi.rs`](../qi-runtime/src/stdlib/protobuf_ffi.rs) | Protobuf 动态描述符加载与线格式编解码 |
| `数据库` | [`qi-runtime/src/stdlib/database_ffi.rs`](../qi-runtime/src/stdlib/database_ffi.rs) | SQLite / PostgreSQL / MySQL 统一连接与事务接口 |
| `Redis` | [`qi-runtime/src/stdlib/redis_ffi.rs`](../qi-runtime/src/stdlib/redis_ffi.rs) | Redis 客户端（KV、Hash、List、Pub/Sub 等） |

### 4. 网络、Web 与 RPC

| 模块 | 实现位置 | 说明 |
| --- | --- | --- |
| `网络` | [`qi-runtime/src/io/network_ffi.rs`](../qi-runtime/src/io/network_ffi.rs) | TCP / UDP 同步与异步 Socket、监听与连接池 |
| `TLS` | [`qi-runtime/src/io/tls_ffi.rs`](../qi-runtime/src/io/tls_ffi.rs) | 基于 `rustls` 的 TLS 服务端与客户端 |
| `HTTP` | [`qi-runtime/src/io/http_ffi.rs`](../qi-runtime/src/io/http_ffi.rs) | HTTP 客户端请求、流式下载与文件下载 |
| `HTTP2` | [`qi-runtime/src/io/h2_ffi.rs`](../qi-runtime/src/io/h2_ffi.rs) | HTTP/2 over TLS 服务器（ALPN 自动协商与回退） |
| `WebSocket` | [`qi-runtime/src/io/websocket_ffi.rs`](../qi-runtime/src/io/websocket_ffi.rs) | WebSocket 握手升级与帧收发 |
| `Web运行时` | [`qi-runtime/src/stdlib/web_ffi.rs`](../qi-runtime/src/stdlib/web_ffi.rs) | `qi-web` 路由匹配、请求解析与 `sendfile` 热路径加速 |
| `gRPC` | [`qi-runtime/src/io/grpc_ffi.rs`](../qi-runtime/src/io/grpc_ffi.rs) | gRPC HTTP/2 服务端、客户端（`grpc_client_ffi.rs`）与反射 |

### 5. 系统、I/O、并发与进程

| 模块 | 实现位置 | 说明 |
| --- | --- | --- |
| `输入输出` | [`qi-runtime/src/io/io_ffi.rs`](../qi-runtime/src/io/io_ffi.rs) | 标准输入输出、文件读写与目录操作 |
| `路径`（FS） | [`qi-runtime/src/stdlib/path_ffi.rs`](../qi-runtime/src/stdlib/path_ffi.rs) | `绝对路径` / `存在` / `是目录` / `是文件`（纯词法运算已迁入 [`stdlib/路径.qi`](路径.qi)） |
| `操作系统` | [`qi-runtime/src/stdlib/os_ffi.rs`](../qi-runtime/src/stdlib/os_ffi.rs) | 操作系统信息、文件系统与系统调用封装 |
| `环境` | [`qi-runtime/src/stdlib/env_ffi.rs`](../qi-runtime/src/stdlib/env_ffi.rs) | 环境变量读写、工作目录与用户主目录（纯 OS 系统调用） |
| `命令行` | [`qi-runtime/src/stdlib/cli_ffi.rs`](../qi-runtime/src/stdlib/cli_ffi.rs) | 基于 `clap` 的命令行参数与子命令解析 |
| `进程` | [`qi-runtime/src/stdlib/process_ffi.rs`](../qi-runtime/src/stdlib/process_ffi.rs) | 进程 PID、退出码与命令行参数 |
| `子进程` | [`qi-runtime/src/stdlib/subprocess_ffi.rs`](../qi-runtime/src/stdlib/subprocess_ffi.rs) | 外部命令执行、管道、超时与输出捕获 |
| `信号` | [`qi-runtime/src/stdlib/signal_ffi.rs`](../qi-runtime/src/stdlib/signal_ffi.rs) | `SIGINT` / `SIGTERM` 优雅停机与唤醒通知 |
| `进程统计` | [`qi-runtime/src/stdlib/process_stats_ffi.rs`](../qi-runtime/src/stdlib/process_stats_ffi.rs) | 进程 CPU%、RSS 内存、协程数与实时剖析数据 |
| `内存` | [`qi-runtime/src/stdlib/mem_ffi.rs`](../qi-runtime/src/stdlib/mem_ffi.rs) | 底层内存分配与指针辅助 |
| `同步` | [`qi-runtime/src/stdlib/sync_ffi.rs`](../qi-runtime/src/stdlib/sync_ffi.rs) | 互斥锁、原子整数与协程异常通道 |
| `任务存储` | [`qi-runtime/src/stdlib/task_local_ffi.rs`](../qi-runtime/src/stdlib/task_local_ffi.rs) | 每个任务一份的键值；子任务继承副本，互不回写 |
| `取消` | [`qi-runtime/src/stdlib/cancel_ffi.rs`](../qi-runtime/src/stdlib/cancel_ffi.rs) | 树形取消令牌与超时传播（Rust `llm_ffi` 线程直接轮询句柄） |
| `邮箱` | [`qi-runtime/src/stdlib/mailbox_ffi.rs`](../qi-runtime/src/stdlib/mailbox_ffi.rs) | 并发消息队列 / Actor 邮箱原语 |
| `插件` | [`qi-runtime/src/stdlib/plugin_ffi.rs`](../qi-runtime/src/stdlib/plugin_ffi.rs) | 动态库（`.so` / `.dylib` / `.dll`）热加载 |

### 6. AI、检索、数值计算与图形界面

| 模块 | 实现位置 | 说明 |
| --- | --- | --- |
| `大模型`（底层） | [`qi-runtime/src/stdlib/llm_ffi.rs`](../qi-runtime/src/stdlib/llm_ffi.rs) | 流式 HTTP 传输、磁带录制/回放与 Wasm 宿主桥接 |
| `MCP服务器`（参考 FFI） | [`stdlib/MCP服务器.qi`](MCP服务器.qi) + [`qi-runtime/src/stdlib/mcp_ffi.rs`](../qi-runtime/src/stdlib/mcp_ffi.rs) | Model Context Protocol 服务端（纯奇语主实现，保留 FFI 供 `QI_STDLIB_FFI=MCP服务器` 对拍） |
| `MCP客户端`（底层传输） | [`stdlib/MCP客户端.qi`](MCP客户端.qi) + [`qi-runtime/src/stdlib/mcp_client_ffi.rs`](../qi-runtime/src/stdlib/mcp_client_ffi.rs) | MCP 客户端（高层协议与自动分页已迁纯奇语，stdio/HTTPS 传输与双向回调保留 Rust） |
| `工具控制` | [`qi-runtime/src/stdlib/llm_ffi.rs`](../qi-runtime/src/stdlib/llm_ffi.rs) | Agent 工具并发派发与预算/超时控制 |
| `向量` | [`qi-runtime/src/stdlib/vector_ffi.rs`](../qi-runtime/src/stdlib/vector_ffi.rs) | 浮点向量点积、余弦相似度与归一化 |
| `向量索引` | [`qi-runtime/src/stdlib/vindex_ffi.rs`](../qi-runtime/src/stdlib/vindex_ffi.rs) | 内存近邻向量检索索引 |
| `词法索引` | [`qi-runtime/src/stdlib/lexical_ffi.rs`](../qi-runtime/src/stdlib/lexical_ffi.rs) | 中文分词与 BM25 全文倒排索引 |
| `张量` | [`qi-runtime/src/stdlib/tensor_ffi.rs`](../qi-runtime/src/stdlib/tensor_ffi.rs) | 多维张量与矩阵乘法（`matrixmultiply` 加速） |
| `图形化` | [`qi-runtime/src/stdlib/gui_ffi.rs`](../qi-runtime/src/stdlib/gui_ffi.rs) + [`qi-gui/`](../qi-gui/) | 跨平台桌面窗口、`egui` 控件、2D 画布、精灵与音视频 |

---

## 自举测试与后续路线

- **单元测试（`qi-test`）**：[`tests/stdlib/`](../tests/stdlib/)，通过 `qi test tests/stdlib` 运行（使用 `// @可选依赖 测试` 声明，独立检出无 `qi-test` 时自动跳过）
- **FFI 逐字节对拍**：[`tests/qi_stdlib.rs`](../tests/qi_stdlib.rs)，同一份语料分别跑纯奇语实现与 `QI_STDLIB_FFI=<模块>` 参考实现，断言输出逐字节一致

### 后续演进方向

1. **已完成（纯奇语自举，13 个 `stdlib/*.qi`）**：`大模型`（高层）、`时间`（日历）、`事件流`、`路径`（词法）、`CSV`、`JWT`、`日志`、`定时`、`多段表单`、`配置`（INI）、`测试`、`MCP服务器`、`MCP客户端`（高层协议与分页）
2. **中优先级（拆分高层协议到奇语，底层传输留 Rust）**：`大模型`（继续拆分 `llm_ffi.rs` 非传输逻辑）、`词法索引`、`YAML`
3. **长期保留在 Rust（`qi-runtime`）**：
   - 操作系统与运行时句柄（`输入输出`、`操作系统`、`环境`、`进程`、`子进程`、`信号`、`内存`、`同步`、`任务存储`、`取消`、`插件`）
   - 密码学与压缩（`加密`、`TLS`、`压缩`）
   - 高性能网络与驱动（`网络`、`HTTP`、`HTTP2`、`WebSocket`、`gRPC`、`数据库`、`Redis`、`Web运行时`）
   - 基础容器与 SIMD/GUI 内核（`字符串`、`字节切片`、`列表`、`哈希表`、`正则`、`JSON`、`向量`、`张量`、`图形化`）
