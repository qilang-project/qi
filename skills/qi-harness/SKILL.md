---
name: qi-harness
description: Build production LLM agents in the Qi (奇语) programming language using qi-harness v0.6+ — observable, retryable, cancellable, panic-isolated, and evaluable agent framework. Supports OpenAI/Anthropic/Gemini native protocols, Anthropic dual-breakpoint prompt caching with split static/dynamic system prompts (`配置动态系统提示`/`配置时间感知`), hierarchical cancellation tokens (`设置取消令牌`/`标准库.取消`), tool crash isolation (`tool_panic`), production guardrails (`启用生产护栏`: micro-compaction, output spill-to-disk, stuck detection, graceful max-step summary), L1-L3 autonomy & approval audit, concurrent subagent fan-out, streaming cancel & in-flight steer, acceptance sensors, multi-model failover routing, graph checkpoints/HITL, vector/graph RAG, MCP client/server, and OTLP tracing. Requires the qi-lang skill for base syntax.
metadata:
  author: qilang
  version: "0.7"
---

# qi-harness — Qi 语言 LLM Agent 框架

基于 Martin Fowler "harness engineering" 思路：把 LLM 调用包在**可观测 + 可重试 + 可评估**的外壳里。底层是 `标准库.大模型`（OpenAI 兼容协议），harness 层提供 agent loop、自动工具派发、追踪、重试。

> **先读 `qi-lang` 技能**。本技能只讲 qi-harness 的 API。

## 何时使用

- 用户用 Qi 写 LLM 应用 / 聊天机器人 / 工具调用 agent / RAG 管线 / 多智能体系统
- 用户问 qi-harness 的会话、对话、流式、工具调用、MCP 客户端、结构化输出、预算、handoff、向量记忆/检索、关系记忆（图记忆）、图控制流/断点续跑/HITL、评估、护栏、追踪
- 用户提到 `导入 Harness`、`大模型(...)`、`创建代理`、`连接MCP_stdio`、`创建图`、`创建团队`

## 配置与会话

一行 builder 配置任何 OpenAI 兼容端点（DeepSeek、OpenAI、本地 …）：

```qi
导入 Harness::{ 模型配置, 大模型, 配置系统提示, 配置动态系统提示, 配置时间感知, 配置超时, 开启会话, 关闭会话Harness }

// 原生协议快捷构建：Anthropic模型(端点, 密钥, 模型) 默认开启双断点提示缓存；Gemini模型(...) 走原生 generateContent
变量 配置 = 大模型("https://api.deepseek.com", 密钥, "deepseek-chat")
    |> 配置系统提示("你是简洁的中文助手。")
    |> 配置动态系统提示("当前任务上下文...")   // 与静态前缀分离，不破坏 Prompt Caching
    |> 配置时间感知("UTC+8")                  // 自动写入动态系统提示块
    |> 配置超时(60)
// 可选：配置温度("0.7")、配置最大令牌(8192)、配置提示缓存(1)、关闭推理
变量 会话 = 开启会话(配置)   // >0 成功
延迟 关闭会话Harness(会话)   // 注意是 关闭会话Harness，不是 关闭会话
// 也支持流式链式 Builder（Harness.链式，与自由函数 / |> 管道完全等价）：
//   变量 会话 = 大模型(端点, 密钥, 模型).系统提示("...").时间感知("UTC+8").超时(60).开启会话()
//   变量 回复 = 创建代理("助手", 会话).最大步数设(15).启用生产护栏().启用只读缓存().添加工具(工具项).运行("...")
// 运行期也可动态更新：设置会话动态系统提示(会话, 新动态)、设置会话取消令牌(会话, 令牌)
```

> ⚠️ API 密钥从环境变量读，**不要硬编码**：`变量 密钥 = 系统.获取环境变量("QI_LLM_KEY");`

## 代理（Agent）

```qi
导入 Harness::{ 创建代理, 简单问, 带图问, 流式问, 添加工具, 运行, 关闭代理 };

变量 代理值: 代理 = 创建代理("助手", 会话);

// 非流式调用默认最多尝试 3 次（首次调用计入）；可用 设置重试策略 覆盖。

// 1. 一次性问答（无工具）
变量 回复: 字符串 = 简单问(代理值, "用一句话介绍 qi 语言");

// 1b. 带图问答（多模态，无工具）—— 图像URL 支持 https:// 与 data:...;base64,
//     与 简单问 同一外壳：重试/预算/真实用量/持久会话都生效（需视觉模型）。
//     带图消息进会话历史，之后同一代理的 简单问/运行 可以继续追问这张图。
变量 看图: 字符串 = 带图问(代理值, "这张图什么颜色？", "https://example.com/图.png");

// 2. 流式问答 —— 块回调签名固定 函数(字符串): 整数
函数 打印片段(片段: 字符串) : 整数 { IO.打印(片段); 返回 1; }
变量 完整: 字符串 = 流式问(代理值, "解释 LLVM", 打印片段);

关闭代理(代理值);
```

`流式问` / `流式运行` 中，块回调返回 `0` 会立即中止流并保留已产出文本；`流式运行` 已对齐非流式 `运行`，支持并发工具批派发、上下文压缩、权限审批、输出溢出、卡死检测、运行中引导（`注入引导`）与取消令牌。

### v0.6 生产级特性速查

- **一键生产护栏**：`代理值 = 启用生产护栏(代理值)`（自动开启工具输出 UTF-8 安全截断落盘 `配置工具输出上限`/`配置工具溢出目录`、卡死检测 `配置卡死检测`、超步数关工具总结 `配置超步数收尾` 与旧工具输出微压缩 `折叠旧工具输出`）。
- **只读工具去重缓存（Memoization）**：`配置只读工具缓存(代理值, 1)` / 链式 `.启用只读缓存()` 缓存风险为 0 的只读工具同参结果（并发与串行批均生效，命中发 `tool_cache_hit`），一旦执行任何写工具（风险 > 0）或 `清空只读工具缓存(代理值)` / `关闭代理` 自动清空防脏读。
- **Prompt Caching 命中率可观测**：`记用量` 自动发 `prompt_cache` 事件，`llm_end` 载荷携带 `cache_read`/`cache_write`/`cache_hit_rate`，同步汇总进 `预算`（`已用缓存读令牌`/`预算缓存命中率`/`预算报告`）与 `报告`（`报告总缓存读`/`文本报告`/`报告JSON`）；代理支持 `.缓存用量()` / `.缓存命中率()`。
- **动态热切换工具 & 注解工具一键注册**：`清空代理工具(代理值)` / `.清空工具()` 同步清空注册表与底层会话工具；`添加注解工具(代理, 名, 工具描述(fn), 工具模式(fn), 工具风险(fn), 处理)`（及快捷 `.添加只读工具` / `.添加写工具`）自动联动 `@工具/@描述/@只读/@需审批` 元数据与串行门控。
- **预算硬熔断全路径联动 & 多候选采样 / pass@k**：`附加预算` 同步底层 `大模型.设置预算`，现同时覆盖非流式与 `流式问`/`流式运行`；新增 `多候选问` / `自洽投票问`（Majority Vote）及 `评估.评估多候选` / `评估.运行套件PassAtK`。
- **链式 Builder API**：`模型配置` 与 `代理` 全面支持方法链式调用，自由函数 API 零改动。
- **流式生命周期事件对齐**：`流式运行` / `流式问` 现与非流式 `运行` 一致，发出 `llm_start` / `llm_end`（含用量与缓存命中率）/`tool_start` / `tool_end` / `retry` 事件。
- **工具崩溃隔离**：`派发` 已用 `尝试/捕获` 包裹前钩子、处理器与后钩子；工具内发生下标越界、除零或 `抛出` 时不会崩溃宿主代理，自动返回 `{"error":"tool_panic",...}` 回喂模型自愈。
- **结构化取消令牌**（`运行取消是否支持() == 1`）：`导入 Harness.运行配置::{创建运行取消令牌, 创建超时运行取消令牌, 创建子运行取消令牌, 触发运行取消, 运行是否已取消, 运行取消原因, 释放运行取消令牌, 配置运行取消令牌};` 配合 `设置取消令牌(代理值, 令牌)` 在 LLM 请求前、流式读取中、工具轮间隙实时中止运行并传播到子令牌。
- **三态权限门与分级自治**：`设置自治等级(代理值, 1|2|3)`（L1 只读 / L2 需审批 / L3 全自动）、`标注工具风险(代理值, 名, 0|1|2)`（可直接配合语言注解 `工具风险(函数)`）、`设置审批回调`、`审批审计JSON()`。
- **工具化并发子代理**：`注册子代理工具(主代理, "名", "描述", 子配置, 最大步数)`，主代理同轮调用多个子代理自动并发扇出。
- **运行中引导（Steer）、验收门与多模型故障转移**：`注入引导(代理值, 新指令)`；`设置验收器(代理值, 回调, 最大轮次)`（内置 `验收非空`/`验收合法JSON`/`验收文件存在`/`验收含关键字`/`验收命令成功`）；`创建模型池()` + `添加候选模型` + `路由对话`。

跨会话 token/成本预算可以附加到代理。成功的非流式请求会自动累计真实 usage，达到上限后
下一次调用在请求 provider 前返回 `[harness] budget_exceeded`：

```qi
导入 Harness::{附加预算};
导入 Harness.预算::{创建预算, 预算报告};

变量 预算 = 创建预算(100000, 0);
代理值 = 附加预算(代理值, 预算);
变量 回复 = 简单问(代理值, "分析这份资料");
IO.打印行(预算报告(预算));
```

> 自动预算现已同步覆盖非流式、`流式问`、`流式运行` 与 `多候选问`，并自动联动底层 `大模型.设置预算`；流式连接失败按策略退避重试（开始吐字后不再重放）。

## 工具调用（自动派发循环）

工具处理函数签名固定：`函数(参数JSON: 字符串): 字符串`。

```qi
导入 Harness::{ 工具, 创建代理, 添加工具, 运行, 关闭代理 };

函数 天气查询(参数JSON: 字符串) : 字符串 {
    返回 "{\"temp\":18,\"condition\":\"晴\"}";
}

函数 入口() {
    // ... 开启会话 ...
    变量 代理值: 代理 = 创建代理("天气助手", 会话);

    变量 天气工具: 工具 = 新建 工具 {
        名字: "天气查询",
        描述: "查询城市天气。",
        参数schema: "{\"type\":\"object\",\"properties\":{\"city\":{\"type\":\"string\"}}}",
        处理: 天气查询,
    };
    代理值 = 添加工具(代理值, 天气工具);

    // 运行：自动 detect tool_calls → 派发 → 回写结果 → 继续，直到模型给最终文本
    变量 回复: 字符串 = 运行(代理值, "北京天气怎样？");
    IO.打印行(回复);
    关闭代理(代理值);
}
```

`运行` 支持 **parallel tool_calls**。本地工具默认并发，MCP 固定串行；一批调用只有在全部已放行且
都是本地并发工具时才整批并发，否则整批串行。结果按原 ToolCall 顺序回写。
`设置最大步数(代理, N)` 防止无限循环（默认 10）。

```qi
导入 Harness.工具::{设置执行模式, 设置工具钩子, 工具成功, 工具错误};
代理值.工具表 = 设置执行模式(代理值.工具表, "天气查询", 1); // 0 并发，1 串行
代理值.工具表 = 设置工具钩子(代理值.工具表, "天气查询", 前钩子, 后钩子);
```

`验证工具调用参数` 支持 UTF-8 安全的 JSON Schema 校验（`type` / `required` / `properties` / `enum` / `items` / `additionalProperties` 含嵌套对象与数组）。`工具成功` / `工具错误` 是可选标准 JSON helper，原始字符串结果不会自动包装。取消、超时与工具 panic 隔离（`tool_panic`）均由 v0.6+ 生产特性提供（见上节）。

## 技能（agentskills.io）

qi-harness 支持 [agentskills.io](https://agentskills.io/specification) 规范的 Skill：`SKILL.md` = YAML frontmatter（`name` / `description` / 可选 `allowed-tools`）+ Markdown 正文，技能目录可带 `scripts/` `references/` `assets/`。

**推荐：`装备技能库`（渐进式披露）** —— 系统提示只放 name + description 清单，正文模型按需取：

```qi
导入 Harness::{ 装备技能库, 技能库清单, 技能库已加载, 应用技能工具白名单 };

代理值 = 装备技能库(代理值, "/Users/x/.agents/skills");   // 支持嵌套子目录递归发现（最多 3 层），保留原系统提示
代理值 = 装备默认技能库(代理值);                          // 自动扫描 ~/.codex/skills、~/.claude/skills、~/.agents/skills 与项目 .claude/.agents/skills
// 扩展字段与规范校验：技能许可证(s) / 技能兼容性(s) / 技能元数据JSON(s) / 技能库元数据JSON(代理, 名) / 校验技能规范(s, 目录名)
// 关闭代理 时自动回收技能槽位（上限 16 并发代理槽位，支持复用），也可显式 释放技能库(代理值)
```

装备后代理多两个本地工具（ASCII 名）：`load_skill {"name"}` 返回正文 + 技能目录内资源文件清单 + allowed-tools 建议，同一技能第二次只回「已加载过」；`read_skill_file {"name","path"}` 只读技能目录内相对路径，拒绝绝对路径 / `~` / `..`，超 256KB 截断并注明。`allowed-tools` 同时支持空格/逗号分隔与 YAML 多行列表（`- Read`）。
`应用技能工具白名单(代理值, 技能名)` 按该技能的 allowed-tools 收窄 `设置工具白名单`（宿主显式调，不自动按轮收窄）。检视：`技能库清单(代理值)` / `技能库已加载(代理值, 名)`。

**老接口（整段正文注入配置，开会话前）**仍可用，行为不变：

```qi
导入 Harness::{ 技能, 加载技能文件, 装备技能, 装备技能目录, 技能目录清单 };

变量 技能值: 技能 = 加载技能文件("技能/海盗腔.md");   // 解析 frontmatter + 正文
配置 = 装备技能(配置, "你是一个助手。", 技能值);          // ⚠️ 必须在 开启会话 之前
配置 = 装备技能目录(配置, "你是助手。", "/Users/x/.agents/skills");   // 整库全部注入
```

API：`解析技能(原始文本)` / `加载技能文件(路径)` / `技能摘要(技能)` / `技能允许的工具(技能)` / `装备技能(配置, 基础提示, 技能)` / `注入技能清单(配置, 基础提示, 清单)` / `装备技能目录` / `技能目录清单`。
`技能` 结构体字段：`名称` / `描述` / `正文` / `允许工具`（逗号分隔）。
frontmatter 只认首个 `---` … `---` 块、按行 `^键:` 精确匹配（description 里出现 `name:` 不会串）、值去成对引号、支持 `description: >` / `|` 折叠多行；没有 frontmatter 的文件名称为空。

## MCP 客户端（连外部 server）

qi-harness **内置 MCP 客户端**（stdio + Streamable HTTP），把外部 MCP server 的工具拉进 agent 工具循环。底层 `标准库.MCP客户端`（Rust `qi_mcpc_*` FFI），Qi 层封装在 `MCP客户端.qi`。

```qi
导入 Harness::{ 连接MCP_stdio, 连接MCP_http, 连接MCP_http带令牌, 连接MCP_http带头, 装备MCP, 装备MCP全部, 关闭MCP };

变量 描述符 = 连接MCP_stdio("npx", "[\"-y\",\"@playwright/mcp@latest\"]");
// 远程 HTTPS MCP（支持 Bearer 令牌与自定义请求头，自动携带 MCP-Protocol-Version: 2025-06-18）
变量 远程 = 连接MCP_http带令牌("https://mcp.example.com/mcp", 令牌);
变量 代理值 = 装备MCP全部(创建代理("助手", 会话), 描述符);   // tools/resources/resourceTemplates/prompts 自动 nextCursor 翻页
变量 回复 = 运行(代理值, "...");
关闭MCP(描述符);
```

**资源 / 资源模板 / 提示也进代理**：`装备MCP全部(代理值, 描述符)` = `装备MCP` + `装备MCP资源`（工具 `mcp_list_resources` / `mcp_list_resource_templates` / `mcp_read_resource {uri}`）+ `装备MCP提示`（每个 prompt 一个工具 `prompt_<name>`，参数 = 它声明的 arguments，调用时 prompts/get 的 messages 拼成文本）。多台 server 工具名带 `_2` 后缀。

出站：`MCP列出工具`/`MCP调用工具`/`MCP列出资源`/`MCP列出资源模板`/`MCP读取资源`/`MCP列出提示`/`MCP获取提示`/`MCP补全`（全部列表接口均自动跟进 `nextCursor` 翻页）。入站（双向，仅 stdio；握手已完整声明 `sampling`、`elicitation`、`roots`）：`设置采样处理`/`设置询问处理`/`设置根目录`/`取通知`。**agent 循环优先用 stdio**（HTTP 会话绑 TCP 连接，LLM 间隙可能超时断开；HTTP host 须 `localhost`）。完整 API + 一致性矩阵见 [MCP.md](https://github.com/qilang-project/qi-harness/blob/main/MCP.md)。

奇语标准库另有 `标准库.MCP服务器`（qi 反向作为 **MCP server**：注册工具/资源/提示、SSE 推送）——见 `qi/示例/标准库/MCP服务器/`。

## 结构化输出

三条路子：① 语言级原语 `询问::<T>`（类型即 schema，见 qi-lang 大模型参考）；② agent 层 `结构化运行(代理值, 提示, 必需字段)`（json_object + 本地合法对象/顶层字段校验 + 纠正循环）；③ `结构化运行严格(代理值, 提示, schema串)`（仅把 strict json_schema 交给 provider，一次调用后原样返回）。严格路径当前没有本地 JSON Schema 验证或纠正循环。`对话.校验JSON对象(JSON文本, 必需字段)` 可单独校验顶层必填。

## 真实 token 用量 与 预算

- 用量来自 runtime 记录的上一次响应 `usage`（非估算）：底层 `大模型.用量(会话)` 返回 JSON；`运行`/`简单问` 内部会 emit `usage` 事件。
- **预算账本**（`Harness.预算`，token+成本双上限）：

```qi
导入 Harness.预算::{ 创建预算, 记入, 超预算, 已用令牌, 令牌余量, 预算报告 };
变量 预算 = 创建预算(5000, 100);       // token上限, 成本上限(分)；0=不限
记入(预算, 会话);                      // 每次调用后把该会话用量累加进账本
如果 (超预算(预算) == 1) { /* 停 */ }
IO.打印行(预算报告(预算));
```

（会话级硬上限用语言原语 `大模型.设置预算`；这里是库级跨会话账本。）

## 多代理（handoff 分诊）

```qi
导入 Harness.多代理::{ 团队, 创建团队, 添加成员, 运行团队 };
变量 团队值: 团队 = 创建团队();
团队值 = 添加成员(团队值, "分诊", 分诊会话);   // 每个成员是一个独立会话（各带系统提示）
团队值 = 添加成员(团队值, "退款", 退款会话);
变量 回复 = 运行团队(团队值, "分诊", "我要申请退款", 3);  // (团队, 起点成员, 提示, 最大交接次数)
```

分诊成员在系统提示里被要求"务必转交"，`运行团队` 解析 handoff 目标并把对话交给对应成员，直到有成员给出终答或达最大交接次数。

## 上下文窗口

`Harness.上下文`：`估算令牌(文本)` / `历史令牌估算(会话)` / `需要压缩(会话, 令牌上限)` / `滑窗裁剪(...)`（保留首尾丢中段）/ `摘要压缩(...)`（用 LLM 把旧轮次压成摘要）。长对话防爆窗。

## 向量记忆 与 RAG 检索

```qi
// 语义记忆（内存精确 top-K；无固定性能承诺，按实际数据量基准测试）
导入 Harness.向量记忆::{ 打开向量库, 语义记住, 语义回忆, 向量记忆条数, 关闭向量库 };

// RAG：加载→分块→双索引→混合召回(向量+词法)→可选 LLM 重排
导入 Harness.文档::{ 加载文本, 分块, HTML转文本 };
导入 Harness.检索::{ 创建检索配置, 索引文档按配置, 检索按配置, 关闭检索配置 };

变量 检索配置 = 创建检索配置(嵌入端点, 嵌入密钥, 嵌入模型);
变量 入数 = 索引文档按配置(检索配置, 库, 库, 全文, 400, 80);
变量 命中表 = 检索按配置(检索配置, 库, 库, 会话, 查询, 6, 3);
关闭检索配置(检索配置);
```

显式配置句柄可隔离不同 embedding 配置；旧 `配置检索`/`索引文档`/`检索` API 使用进程级默认配置，
并发或多租户代码应优先用 `*按配置` API。

agent 也可 `启用记忆(代理值, 库路径)` + `带记忆运行(代理值, 提示, 查询关键词)` 自动把回忆注入上下文，`提炼经验(...)` 把结果沉淀回记忆库。

## 三路记忆：词法 / 语义 / 关系

| 路 | 模块 | 召回依据 | 答什么 |
| --- | --- | --- | --- |
| 词法 | `Harness.记忆` | SQLite `LIKE`，逐词匹配内容 + 关键词 | 关于 X 我记过什么 |
| 语义 | `Harness.向量记忆` | embedding 余弦相似度 | 跟这句话意思相近的 |
| 关系 | `Harness.图记忆` | 属性图邻域 / 最短路径 | 谁用过 X、X 依赖什么、A 和 B 怎么连的 |

三路输出**同一种行格式**（`-【标签】正文`），可以直接拼成一个块注入提示词；没命中一律返回 `""`。

```qi
导入 Harness.图记忆::{ 打开图记忆, 记实体, 关联, 关联带属性, 图回忆,
                      怎么连的, 按关系回忆, 图记忆条数, 图记忆统计, 关闭图记忆 };

变量 库 = 打开图记忆("/tmp/agent关系.kv");
记实体(库, "mcp:fetch", "工具");            // 幂等
关联(库, "研究员", "用过", "mcp:fetch");     // 两端实体不存在会自动建；同端点同关系幂等
关联(库, "mcp:fetch", "能取", "网页");

图回忆(库, "研究员", 5);          // 一跳双向邻域 → -【用过】研究员 → mcp:fetch
图回忆(库, "研究员", 2, 5);       // N 跳（按元数重载）
怎么连的(库, "研究员", "网页");    // -【路径】研究员 → mcp:fetch → 网页
按关系回忆(库, "用过", 5);         // 这个关系下的所有边
关闭图记忆(库);
```

接进代理：`启用图记忆(代理值, 路径)` / `记关联(代理值, 主体, 关系, 客体)` / `代理图记忆库(代理值)`。
之后 `带记忆运行` 把词法块和关系块合并注入同一个 `## 相关记忆与过往经验` 标题块
（事件分别是 `memory_recall` 与 `graph_recall`），两路都可选，都没命中就一个字不加。

名字里的冒号（`mcp:fetch`、`用户:1`）内部转成安全键段（qi-graph 的键靠 `:` 分段），
原名存进节点/边属性 —— 查找过安全名、展示回原名，调用方全程只见原名。

> ⚠ `图记忆` 需要 **qi-graph（包名 `Graph`）+ qi-kv（包名 `KV`）** 在场，
> 所以它**故意不从 `Harness.qi` re-export**（同 `观测台` 之于 qi-web），要显式
> `导入 Harness.图记忆::{...}`。不用这个模块的程序完全不受影响。
> 别跟 `Harness.图` 混：那个是控制流图（节点=函数、边=跳转），这个是数据图（节点=实体、边=关系）。

## 图控制流：断点续跑 + HITL

有向图编排 + 检查点持久化（SQLite），支持人在环路中断/恢复，进程崩溃可续跑：

```qi
导入 Harness.图::{ 图, 创建图, 添加节点, 添加边, 运行图带检查点, 恢复图,
                   是中断, 中断问题, 是完成, 有检查点, 终点 };

变量 g: 图 = 创建图();
g = 添加节点(g, "问", 问处理);          // 节点处理器签名 函数(状态JSON): 状态JSON
g = 添加节点(g, "处理", 处理处理);
g = 添加边(g, "问", "处理");
g = 添加边(g, "处理", 终点());

变量 结果 = 运行图带检查点(g, 库, "任务001", "问", "{}", 50);  // (图,库,运行ID,起点,初始状态,最大步数)
如果 (是中断(结果) == 1) {                       // 节点可发起中断问人工
    // …拿到人工回复后…
    结果 = 恢复图(g, 库, "任务001", 人工回复);  // 从检查点续跑
}
```

`有检查点(库, 运行ID)` 查是否有未完成运行；完成后检查点自动清除。崩溃续跑用 `运行图持久化`/`恢复运行`（见 `examples/图_崩溃续跑.qi`、`examples/图_检查点HITL.qi`，均无需 LLM）。

## 图工作流持久化（`Harness.图工作流`：qi-graph 拓扑 + 动态执行）

将工作流拓扑（节点、处理器名、配置 JSON、条件流转边与优先级、DAG 依赖边）持久化到 `qi-graph`（`.kv`），运行时按图动态执行（依赖 `Graph` + `KV`，与 `Harness.图记忆` 一样需显式导入，可与 `图记忆` 共用同一 `.kv` 文件）：

```qi
导入 Harness.图::{终点, 是完成};
导入 Harness.图工作流::{
    打开工作流图, 关闭工作流图, 保存工作流, 添加工作流节点, 更新工作流节点配置,
    添加流转边, 添加条件流转边, 删除流转边, 添加依赖边,
    检测工作流环, 工作流拓扑序JSON, 工作流拓扑JSON,
    创建工作流注册表, 释放工作流注册表, 注册节点处理器, 注册条件判断,
    构建执行图, 运行图工作流, 运行图工作流带检查点, 恢复图工作流,
    按依赖运行工作流, 查询运行状态JSON, 重置运行状态
};
```

- **状态机动态执行**：`运行图工作流` / `运行图工作流带检查点` / `恢复图工作流` —— 自动注入 `__当前工作流__` / `__当前节点__` / `__节点配置__`，支持条件边按优先级匹配、回环、HITL 中断与热改拓扑
- **DAG 依赖拓扑执行**：`添加依赖边` + `按依赖运行工作流(库, 工作流名, 注册表, 运行ID, 初始状态)` —— Kahn 拓扑序 + 环检测 + 节点完成态持久化在 `qi-graph` 内（同一 `运行ID` 续跑自动跳过已完成节点）
- **互通**：`构建执行图(库, 工作流名, 注册表)` 返回标准 `Harness.图`（见 `examples/图工作流示例.qi` 与 `tests/graph_workflow/图工作流_测试.qi`）

## 普通 Agent 的 SQLite 持久会话

持久会话与图检查点是独立模型。普通对话使用 append-only entry 树和当前 leaf：

```qi
导入 Harness.代理::{代理, 附加会话存储, 恢复持久会话};
导入 Harness.会话存储::{打开会话存储, 关闭会话存储, 设置当前会话叶,
    导出持久会话JSON, 导入持久会话JSON};

变量 库 = 打开会话存储("/tmp/agent-sessions.db");
变量 代理值: 代理 = 附加会话存储(创建代理("助手", 开启会话(配置)), 库, "session-123");
变量 回复 = 运行(代理值, "继续任务");

// 新建 runtime 会话或切换 leaf 后显式恢复。
变量 新代理: 代理 = 附加会话存储(创建代理("助手", 开启会话(配置)), 库, "session-123");
变量 恢复数 = 恢复持久会话(新代理);
变量 导出JSON = 导出持久会话JSON(库, "session-123");
关闭会话存储(库);
```

附加后，非流式调用记录用户（含 带图问 的带图消息，文本与图像 URL 分开存）、provider 原始助手
消息、工具结果、最终消息和错误。恢复只重放当前 root-to-leaf 路径中的消息与工具结果；带图消息
回放时重建多模态 content，图不降级为纯文本。流式调用不自动记录；配置/模型/摘要 entry 不会自动恢复
Agent 配置。`打开内存会话存储()` 使用 SQLite `:memory:`，关闭唯一句柄后数据消失，并非独立内存 backend。
版本 1 导入/导出 API 已可用，但存储不负责认证、租户归属或加密。

`创建代理` 接管 runtime 会话，`关闭代理` 会关闭会话和代理自建的重试资源；`附加会话存储` 不接管
数据库句柄。共享重试资源和 MCP 连接由创建它们的调用方释放或关闭；预算句柄不归 Agent 所有，
当前没有独立释放 API。调用方负责会话存储和其他共享资源的关闭顺序。

## 评估 与 护栏

- `Harness.评估`：`创建套件`/`添加测例`/`运行套件(套件, 代理, 裁判会话)`/`平均分百分`/`保存基线JSON`/`基线门禁(套件, 基线路径, 容差百分)`——CI 里跑回归门禁（配 LLM 磁带 REPLAY 确定性）。判分方式含子串匹配与 LLM 裁判。
- `Harness.护栏`：`检测注入(文本)`（prompt injection）/`脱敏(文本)`（PII）/`校验输出(...)`/`工具参数放行(...)`。

## 生命周期与追踪

非流式 `运行`、`简单问`、`结构化运行` 和 `结构化运行严格` 会发 canonical lifecycle v1：
`agent_start/end`、`turn_start/end`、`llm_start/end`，以及 `运行` 的 `tool_start/end`。
总线是进程内同步订阅，按注册顺序交付，不能捕获回调 panic。事件模块支持显式 bus 句柄，但 Agent
当前固定发到默认 bus，尚不能给单个 Agent 注入自定义 bus。

payload：`llm_end` 带真实用量（`tokens` / `prompt_tokens` / `completion_tokens`），
`tool_start` / `tool_end` 带 `tool` 与 `name`，`error` 带 `source` / `reason`。
其余（`agent_*` / `turn_*`）仍是空对象。

```qi
导入 Harness.事件::{订阅生命周期事件, 清空生命周期订阅者};
导入 Harness.追踪::{安装生命周期追踪适配器};
导入 Harness.报告::{安装生命周期报告适配器, 文本报告};

安装生命周期追踪适配器();
安装生命周期报告适配器("任务");
变量 回复 = 运行(代理值, "完成任务");
IO.打印行(文本报告());
清空生命周期订阅者();
```

trace/report adapters 是 opt-in，避免和 Agent 仍保留的 legacy 直写 trace 重复。旧 trace 开关仍可用：

```qi
导入 Harness.追踪 作为 追踪;
追踪.禁用即时打印();   // 关掉实时打印（例如和流式回调输出混在一起时）
追踪.禁用();           // 完全关闭追踪
```

legacy trace 类型包括 `llm_call` / `llm_response` / `tool_call` / `tool_result` / `error` /
`done` / `stream_start` / `stream_chunk` / `stream_end`。流式 API 当前只走这套 legacy trace，
尚未接入 canonical lifecycle。

## 跨度树 / 看板 / 指标 / OTLP

`Harness.跨度` 订阅生命周期总线，把配对且嵌套的事件还原成调用树 —— 主循环零改动。

```qi
导入 Harness.跨度::{安装跨度采集器, 跨度树JSON, 最近运行JSON};
安装跨度采集器();
运行(代理值, "…");
IO.打印行(跨度树JSON(""));      // "" = 最近一次
```

树 JSON 的键是**英文线上协议**：`spans[]` 每项 `{i,p,t,n,d,o,ms,tok,cost,st}` ——
`p` 是父的 run 内局部下标（`-1` 为根），`o` 是相对运行起点的偏移毫秒，
`st` 0 进行中 / 1 成功 / 2 出错。

实时看板（依赖 qi-web，故意不从 `Harness.qi` re-export）：

```qi
导入 Harness.观测台::{开观测台};
开观测台(47123);    // 后台起；顺带装好采集器和 Prometheus 指标
```

推给 collector：

```qi
导入 Harness.追踪::{设置OTLP, 设置服务名, 导出树到OTLP};
导入 Harness.跨度::{跨度树JSON};
设置OTLP("http://localhost:4318");
导出树到OTLP(跨度树JSON(""));    // 整棵树一次 POST，带 parentSpanId，默认异步
```

注意：`开始跨度` / `结束跨度` 那套手写 span API 仍在，但**代理主循环不调它**，
只有 `报告.qi` 用。要链路图请用 `跨度` 模块，不要自己手写 span。

## 重试

```qi
导入 Harness::{ 默认策略, 重试调用 };
// 重试调用(策略, 代理名, 调用) — 调用是 函数(): 字符串，429/网络抖动指数退避重试
```

每个 `创建代理` 默认创建独立重试资源（熔断 + 令牌桶）。需要跨 Agent 共享 provider 配额时：

```qi
导入 Harness::{共享重试资源};
导入 Harness.重试::{创建重试资源, 配置资源熔断, 配置资源限流};
变量 资源 = 创建重试资源();
配置资源熔断(资源, 5, 30000);
配置资源限流(资源, 10, 20);
代理值 = 共享重试资源(代理值, 资源);
```

旧的 `配置熔断` / `配置限流` API 使用共享资源 `0`。自动重试仍只覆盖非流式 provider 调用。

## Run Context

`Harness.运行上下文` 提供显式句柄：`创建运行上下文`、`进入运行上下文`、`退出运行上下文`、
`取运行ID`、`推进轮次`、`推进步骤`、trace metadata 与 request-scoped 工具键值。非流式 Agent
运行自动建立并清理 context；工具处理器可继续通过 `Harness.工具上下文` 的兼容 API 读取当前值。
句柄状态表和 current-context 栈仍是进程内实现。报告已有独立句柄 API；legacy trace sink 和
兼容无句柄报告 API 仍保留进程级默认状态。

## 最小 CLI 与 HTTP 适配器

CLI 入口是 `cmd/qi-harness.qi`：

```bash
qi run cmd/qi-harness.qi -- check
qi run cmd/qi-harness.qi -- test
qi run cmd/qi-harness.qi -- --db /tmp/sessions.db session list
qi run cmd/qi-harness.qi -- --db /tmp/sessions.db session show session-123
qi run cmd/qi-harness.qi -- --db /tmp/sessions.db session path session-123
qi run cmd/qi-harness.qi -- --db /tmp/sessions.db session export session-123 session.json
qi run cmd/qi-harness.qi -- --db /tmp/sessions.db session import session.json
qi run cmd/qi-harness.qi -- --db /tmp/sessions.db session branch session-123 entry-456
```

它只做 provider 环境诊断、显示 `./run-offline-tests.sh` 命令，以及 SQLite 会话查看、版本 1 导入导出和
移动 current leaf 创建后续分支，不是 Agent runner，也不会恢复后继续调用模型。

`Harness.代理服务` 当前提供 `GET /health`、`POST /chat`、`POST /json`。`/chat` 有服务工具时走
工具循环，无工具时纯问答；`/json` 不装备工具。调用
`配置服务持久会话(SQLite路径, 默认所有者)` 后，请求使用字符串 `会话ID`，服务每次从 SQLite
恢复到新 runtime；未知 ID、owner 不匹配和 owner 映射缺失统一为 404。未配置时保留旧整数 `会话号` 协议。
默认应用层上限为 1 MiB body、256 KiB 提示，检查发生在 Web 已读完整 body 后；`/health` 仅是 liveness，
不检查 provider/SQLite/MCP readiness。owner 只是相等校验，不是身份认证；配置/工具/DB 仍为模块全局状态，
也没有关闭会话、流式事件、跨实例并发协调或实例隔离，不能宣传为生产就绪多租户服务。

## 质量门禁与限制

仓库根运行 `./run-offline-tests.sh`。它保留 suite 的非零退出状态，并覆盖当前接入的 diff whitespace、
语法、离线示例、事件/适配器、工具管道/调度、run context、会话持久化/导入导出/Agent 集成、CLI、
HTTP 持久会话、文件沙箱/报告/检索隔离和 M1 reliability。GitHub Actions 在 Ubuntu 22.04 与 macOS 14
运行同一门禁；真实 provider smoke test 不在离线门禁内。

- 自动 retry/usage/budget/lifecycle/session recording 主要覆盖非流式路径。
- 工具管道无完整 JSON Schema、取消、进度、超时和 panic isolation。
- lifecycle 有显式 bus，但 Agent 固定使用默认 bus；legacy trace sink、默认报告、服务配置和旧检索兼容 API 仍有进程级默认状态。
- 文件沙箱、白名单、护栏不是 OS/container 隔离。

## 底层直连（不用 agent 外壳）

```qi
导入 标准库.大模型 作为 大模型;
变量 会话 = 大模型.创建会话(URL, 模型, 密钥);   // 参数顺序 URL→模型→密钥，无隐式默认
变量 回复 = 大模型.对话(会话, "你好");
```

语言级 LLM 原语（`询问::<T>` 结构化输出、`流式` 一等流、`嵌入`/`相似度`、`工具模式`/`工具适配` 签名即工具、磁带录放）见 **qi-lang** 技能的大模型参考——它们是语言关键字，不需要 harness。

## agent loop 静悄悄停了？先看 max_tokens

**思考型模型的推理 token 花在 `最大令牌` 同一个预算里。** 被推理耗光时 API 返回
`content: null` 且没有 tool_calls，`completion=0`，**不报错**。而 `运行()` 的循环条件是
「上一条消息有工具调用」，于是循环压根不进，`运行()` 返回空串直接结束 ——
表现是「agent 干到一半莫名其妙不干了」。

默认值已从 2048 提到 **8192**，并且遇到这种回复会往错误事件里写一句诊断点名 max_tokens。
建模、长 schema、多轮工具这类活儿还是显式给大：`配置最大令牌(配置, 32000)`。
实测：一个 12 表的建模 agent 在 32000 下仍在最后一轮吃光预算、丢掉了收尾总结
（工具调用全部落库了，只是没写出总结）。

## 工具做成闭包，可以捕获上下文

`工具` 的 `处理` 字段是 `函数(字符串):字符串`，**可以放闭包**（实测捕获正确）：

```qi
函数 造工具(邮箱: 整数) : 工具 {
    返回 新建 工具 { 名字: "取数", 描述: `…`, 参数schema: `{…}`,
        处理: 闭包(参数JSON: 字符串): 字符串 {
            报进度(邮箱, "在取数…");        // ← 捕获了外面的邮箱
            返回 真干活(参数JSON);
        } };
}
```

这是把工具调用**实时**推给某一条连接（qi-web LiveView 的邮箱）的正确做法。
不要用模块级的「当前连接」变量 —— 两个人同时问就会串屏。
生命周期事件总线（`订阅生命周期事件`）是**全局**的、订阅者是裸函数指针捕获不了上下文，
要用它就得在外面再造一张「运行 → 连接」的表，反而更绕。

## 把工具暴露成 MCP server

同一批 `工具` 值，一头接 agent loop，一头接 MCP 的 `tools/list` + `tools/call`：

```qi
导入 Harness.MCP服务::{MCP服务, 创建MCP服务, 服务注册工具, 运行MCP服务, 运行MCP服务_HTTP, 关闭MCP服务};
变量 服务: MCP服务 = 创建MCP服务("我的服务", "0.1.0");
对于 i 在 0 直到 长度(工具集) { 服务 = 服务注册工具(服务, 工具集[i]); }
运行MCP服务(服务);                            // 阻塞：stdio JSON-RPC 2.0，直到 stdin EOF
// 或 Streamable HTTP（MCP 2025-03-26；不依赖 qi-web）：
运行MCP服务_HTTP(服务, "127.0.0.1", 41963);   // 阻塞；POST/DELETE /mcp，application/json，Mcp-Session-Id 会话；GET 405
```

后台跑 HTTP 传输：顶层写 `函数 服务协程(服务: MCP服务, 端口: 整数) { 运行MCP服务_HTTP(服务, "127.0.0.1", 端口); }`
然后 `启动 服务协程(服务, 端口);`（`启动` 不支持内联闭包）。往返示例 `examples/MCP服务HTTP_往返测.qi`。

`MCP服务` **没有**从 `Harness.qi` 再导出（它要额外的 runtime FFI），必须指名道姓
`导入 Harness.MCP服务::{…}`。
进了 `运行MCP服务` 之后 **stdout 只属于协议**，任何 `打印行` 都会打烂帧；
启动期的失败信息可以打（客户端还没收到过合法帧，报的是「服务起不来」）。

## 已知约定

- 关闭会话用 `关闭会话Harness`（`关闭` 这类短名以前被 codegen 劫持，现已修复，但 harness 保留了显式命名）
- 块回调 / 工具处理函数签名固定，别改返回类型
- 跨包导入用 destructure：`导入 Harness::{大模型, 开启会话, 创建代理, ...}`

## 运行与长跑诊断

```bash
QI_LLM_KEY=sk-... qi run examples/deepseek测试.qi
QI_LLM_KEY=sk-... qi run examples/deepseek工具.qi    # 工具调用
QI_LLM_KEY=sk-... qi run examples/deepseek流式.qi    # 流式
QI_CHAT_URL=... QI_CHAT_KEY=... QI_VL_MODEL=... qi run examples/带图问答.qi  # 带图问答

# 长跑 Agent 慢泄漏 / 卡住协程 / 热点诊断：
QI_DEBUG_ADDR=127.0.0.1:46060 QI_MEM_PROF=1 qi run 我的代理.qi
qi top --地址 http://127.0.0.1:46060          # 实时看 CPU%/RSS/按类型堆/协程转储
# 浏览器打开 http://127.0.0.1:46060/debug/qi 点「拍下堆基线」→ 跑几轮对话 →「查看堆增量」定位慢泄漏
qi doctor 我的代理.qi --超时 15 --火焰图 agent.svg --内存详情
```
