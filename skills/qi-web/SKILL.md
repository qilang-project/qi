---
name: qi-web
description: Build HTTP servers, web applications and real-time UIs in the Qi (奇语) programming language using the qi-web framework — an Express/Fiber-style router with middleware, route groups, path params ({名} syntax), request/response helpers, redirects, binary-safe file sending and static directories (sendfile), chunked streaming, SSE, sessions/signed cookies, Bearer auth, and a Rust-accelerated hot path. Also covers LiveView-style server-rendered real-time pages (实时块路由带请求, DOM morph patching, structured slot diff, data-click/data-submit/data-change/data-patch bindings, data-hook + data-ignore for third-party JS, 实时异步/实时定时 server-push via per-connection mailboxes, live components, streams, uploads, forms). Use when the user writes Qi web servers, REST APIs, or real-time pages, or asks about 路由, 中间件, handlers, 请求解析, 响应, 发送文件, 静态目录, 会话, 认证, 重定向, LiveView, or 实时页面 in Qi. Requires the qi-lang skill for base language syntax.
metadata:
  author: qilang
  version: "0.3"
---

# qi-web — Qi 语言 Web 框架

用 Qi（奇语）写的 HTTP 框架，风格参考 Express / Go Fiber。热路径用 Rust 加速。

> **先读 `qi-lang` 技能** 掌握基础语法（保留字地雷、`新建` 结构体字面量、FFI 约定等）。本技能只讲 qi-web 的 API。

## 何时使用

- 用户用 Qi 写 HTTP 服务器 / REST API / Web 应用
- 用户问 qi-web 的路由、中间件、请求解析、响应、会话、认证、静态文件
- 用户提到 `导入 Web`、`创建应用`、`运行应用`

## 最小服务器

```qi
包 主程序;

导入 Web::{上下文, 响应, 创建应用, 文本};

函数 处理(上下文值: 上下文) : 响应 {
    返回 文本("ok");
}

函数 入口() {
    创建应用()
        .配置("127.0.0.1", 6790)   // 主机, 端口（用随机高位端口！）
        .获取("/", 处理)
        .运行();
}
```

**handler 签名固定**：`函数(上下文): 响应`。

### 链式调用（推荐写法）

`应用` / `路由组` / `上下文` / `响应` 上的每个公开函数都有一个**同名接收器方法**，方法只是一行转发到自由函数，两种写法完全等价、可以混用：

```qi
应用值 = 获取(应用值, "/", 处理);          // 自由函数：首参是接收者，返回新的 应用，要回写
应用值 = 应用值.获取("/", 处理);           // 方法：同名，少一个参数
创建应用().配置(主机, 端口).获取("/", 处理).运行();   // 链式：一路点下去，不用回写
变量 编号: 字符串 = 上下文值.路径参数("id");          // 上下文 方法
返回 文本("ok").设置响应头("X-A", "1").设置Cookie("sid", 令牌);   // 响应 方法
```

多行续写把 `.方法(...)` 放行首即可。链里可以夹注释行。方法名撞不到保留字（`删除`/`头`/`配置`… 都是普通标识符）。

同名方法按参数个数重载，跟自由函数一样：`实时块路由带请求` 9/10 参、`实时块路由带参数带消息带准入` 9/10 参、`实时语音路由` 5/6 参，多传一个尾参就是长版本。
框架内部件（`处理请求` / `输出响应` / `处理连接` …）没有方法形式，冒烟测试里照旧写 `处理请求(应用值, 请求值)`。

`运行应用` 里空闲的长连接不占线程，处理函数跑在普通线程上：可以直接查数据库、调大模型、睡眠、流式写、开 WebSocket，卡住的处理函数不会拖慢别的请求。（`运行应用_异步` 现在与它完全相同，只为兼容保留。需要带 `网络::服务连接` 的编译器，即 `2026.12.24-4` 之后的版本。）

对外服务把主机配成 `0.0.0.0`：`运行应用` / `运行应用_TLS` 都尊重 `配置` 里的主机。⚠️ 例外：`运行应用_HTTP2` 仍硬编码 127.0.0.1，暂不能对外绑定。

## 路由

| 方法（自由函数同名，多一个首参 `应用`） | HTTP 方法 |
|---|---|
| `.获取(路径, 处理器)` | GET |
| `.提交(路径, 处理器)` | POST |
| `.整体更新(...)` | PUT |
| `.部分更新(...)` | PATCH |
| `.删除(...)` | DELETE |
| `.头(...)` | HEAD |
| `.请求选项(...)` | OPTIONS |
| `.首页(处理器)` | GET `/` 快捷方式 |
| `.WS路由(路径, ws处理器)` | WebSocket 升级 |

**路径参数用花括号 `{名}`**（不是 `:名`！）：`/api/users/{id}`，handler 里 `上下文值.路径参数("id")` 读取。

### 路由组

```qi
变量 组: 路由组 = 创建路由组("/api").组使用中间件(鉴权中间件);   // 组中间件可选
应用值 = 应用值
    .组获取(组, "/users", 列出用户)       // → GET /api/users
    .组获取(组, "/{id}", 用户详情)        // → GET /api/{id}
    .组提交(组, "/users", 创建用户);      // → POST /api/users
// 另有 组整体更新 / 组部分更新 / 组删除 / 组头 / 组请求选项
```

## 请求访问器（在 handler 里用）

```qi
变量 id: 字符串 = 上下文值.路径参数("id");           // /users/{id}
变量 编号: 整数 = 上下文值.路径参数整数("id", 0);     // 带默认值
变量 页: 整数 = 上下文值.查询参数整数("page", 1);    // ?page=2
变量 q: 字符串 = 上下文值.查询参数("q");
变量 头: 字符串 = 上下文值.请求头("Authorization");
变量 主体: 字符串 = 上下文值.请求主体();
变量 方法: 字符串 = 上下文值.请求方法();
变量 路径: 字符串 = 上下文值.请求路径();
变量 字段: 字符串 = 上下文值.表单字段("用户名");      // 表单解析
// 内容协商 / 代理
变量 是JSON: 整数 = 上下文值.内容是("json");
变量 接受类型: 字符串 = 上下文值.优先接受("json,html");
变量 真IP: 字符串 = 上下文值.真实IP();                  // 走 X-Forwarded-For
// 请求内传值（中间件 → handler）：设置本地值 返回新的上下文，要传下去
返回 下一步(上下文值.设置本地值("who", 用户名));
变量 谁: 字符串 = 上下文值.本地值("who");
```

存在性检查：`.存在路径参数` / `.存在查询参数` / `.存在请求头` / `.存在表单字段`（返回 0/1）。自由函数形式 `路径参数(上下文值, "id")` 同样可用。

## 响应助手

```qi
返回 文本("纯文本");
返回 HTML("<h1>你好</h1>");
返回 JSON("{\"ok\":true}");
返回 重定向("/登录");                            // 302 + Location
返回 发送文件("./public/index.html");           // 按扩展名自动 MIME（28 种）
返回 下载文件("./report.pdf", "报告.pdf");        // Content-Disposition: attachment
返回 文本("ok").设置响应头("X-Custom", "值");   // 响应 方法可连写
返回 JSON(正文).设置Cookie("sid", 令牌).设置签名Cookie("u", 名, 密钥);
```

✅ **二进制是安全的**（2026-08 起）：`发送文件` / `下载文件` / 静态中间件都不再走 UTF-8 字符串管道 ——
它们只在响应头里放一个 `X-Qi-Sendfile` 标记，真实字节由 Rust 层 `std::fs::read` 直发，
并透传 `Range` 头做 206 部分响应。实测 4104 字节 PNG 取回 md5 与原文件一致。
**图片/字体/PDF/zip 直接发，不要再 base64 内联**（旧文档那条已作废）。

## 静态目录

```qi
应用值 = 应用值.静态目录("/static", "./public");   // (URL前缀, 目录)
```

注册静态文件中间件。任意类型都能发（含二进制），带 MIME 推断 + `Cache-Control` + `Range`。
JS / CSS / JSON / HTML 每次凭 ETag 确认（没变回 304），图片与字体缓存一年，换内容要换文件名。

相对路径按进程的当前目录算，启动时就转成绝对路径。文件名可以有中文、空格和加号。

## chunked 流式（双向支持）

- **请求侧**：自动识别 `Transfer-Encoding: chunked` 并去分块，业务无感。
- **响应侧**（字节精确，可发二进制）：`流开始(客户端句柄, 状态码, 状态文本, 内容类型)` → 多次 `流发送块(句柄, 字节句柄)` / `流发送文本块(句柄, 文本)` → `流结束(句柄)`，处理函数最后返回状态码为 0 的 `响应`（表示已经自己写完）。见 `examples/实时/流式响应.qi`。

## SSE 事件流（事件流.qi）

在 chunked 流式之上的 Server-Sent Events（依赖 `ctx.客户端句柄`；HTTP/2 不支持）。

```qi
上下文值.SSE开始()                          // 写 text/event-stream 头，返回 <0 失败
上下文值.SSE发送("message", 数据)           // event+data 帧；数据内换行自动拆多条 data:
上下文值.SSE发送数据(数据)                  // 无事件名（默认 message）
上下文值.SSE发送带ID(事件ID, 事件名, 数据)   // 带 id: 行
上下文值.SSE注释("keepalive")              // ": ..." 注释行，可作心跳
上下文值.SSE结束()                          // chunked 终止块，之后框架关连接
返回 SSE完成响应();                        // 状态码 0 = handler 已自行写完
```

EventSource 断连会自动重连重放——一次性流发 `done` 之类结束事件让前端 `es.close()`。LLM 流式聊天示例 `examples/实时/llm_聊天_SSE.qi`（qi-harness `流式问` 的块回调里直接 `SSE发送`）。

## 实时页面（实时页面.qi，LiveView 式）

服务端状态 + WS 事件上行 + **结构化槽位 diff / DOM morph 局部 patch** 下行（焦点/光标/滚动天然保住）。HTTP/2 不支持。

**默认一律优先用 `HTML { ... }` 结构化模板（返回 `HTML块`）配 `实时块路由_*`** —— 自动按上下文防 XSS 转义、支持结构化槽位 diff（改一个数字只发几十字节），**不要再手拼 `片段 = 片段 + "<div>..."` 字符串**。

```qi
导入 Web::{HTML块, 实时块路由_无鉴权, 实时指令, 指令_标题};

// 三个用户函数：状态是 标准库.JSON 对象句柄
函数 初始状态() : 整数                                  // J.创建对象() 建每连接状态
函数 渲染(状态: 整数) : HTML块                           // 状态 → HTML { ... } 结构化模板
函数 处理事件(状态: 整数, 事件名: 字符串, 载荷JSON: 字符串) : 整数  // 返回新/同状态句柄

应用值 = 应用值.实时块路由_无鉴权("/", 初始状态, 渲染, 处理事件);   // GET / + WS /ws，不校验登录态
实时指令(状态, 指令_标题("…"));                          // 渲染帧之后下发；另有 指令_跳转/滚动/事件/提示
// 字符串版 实时路由_无鉴权 / 实时路由带准入 仅作向后兼容保留，新代码不用
```

### 原生 `HTML { ... }` 模板语法

```qi
函数 渲染(状态: 整数) : HTML块 {
    变量 计数: 整数 = J.获取整数(状态, "计数");
    变量 项表: 数组<条目> = 查条目();
    返回 HTML {
        <div class="qi-card">
            <h1>计数：{整数转字符串(计数)}</h1>          // {表达式} 自动 HTML 转义
            <span 如果={计数 > 0} class="qi-badge">运行中</span>  // 条件节点：如果={布尔/整数条件}
            <button disabled={计数 == 0} data-click="减一">-1</button>  // 布尔属性：真输出/假省略
            <ul class="qi-list">
                <li 对于={项 在 项表} 键={项.id} class="qi-item">   // 循环 + 稳定 data-key
                    <span>{项.标题}</span>
                    <button class="danger" data-click="删" data-value-id={整数转字符串(项.id)}>删除</button>
                </li>
            </ul>
        </div>
    };
}
```

- 嵌套组件/片段直接 `{子块}` 或 `{块数组}`；受信任的原始脚本/片段可用 `块加原文(创建片段(), 文本)`。
- `href`/`src` 里的动态值自动校验协议（拒绝 `javascript:`），无需手工 `转义HTML`。完整语法测试见 `examples/页面/HTML模板语法.qi`。

### 页面样式与 `<head>` 规范（不要把 `<style>` 拼进 `渲染()`！）

- **严禁把 `<style>...</style>` 放进 `渲染()` 里**：既难读，又会在每次 WS 事件/定时滴答时整段重发。
- **轻页面直接用内置浅色样式**：`qi-web` 壳已内置浅色主题与常用类——`.qi-bar` `.qi-card` `.qi-row` `.qi-grid` `.qi-badge` `.qi-muted` `.qi-empty` `.qi-item` `.qi-track`/`.qi-fill` `.qi-pre`，按钮变体 `.ghost` `.quiet` `.danger` `.icon` `.block`，还可用 `主题("--qi-accent:#2563eb;--qi-width:680px")` 覆盖 CSS 变量。
- **自定义样式放独立 `static/app.css` + `头部函数` 挂 `<link>`**（只出在首屏 `<head>`，WS 帧零 CSS 负载）：

```qi
导入 标准库.操作系统 作为 系统;
导入 Web::{应用, 上下文, HTML块, 创建应用, 实时块路由带请求, 主题};

函数 订阅载荷(上下文值: 上下文) : 字符串 { 返回 "{}"; }
函数 准入(载荷JSON: 字符串) : 字符串 { 返回 "guest"; }
函数 初始状态(身份: 字符串, 载荷JSON: 字符串) : 整数 { ... }
函数 处理参数(状态: 整数, 路径: 字符串, 查询JSON: 字符串) : 整数 { 返回 状态; }
函数 处理消息(状态: 整数, 消息名: 字符串, 载荷JSON: 字符串) : 整数 { 返回 状态; }

// 头部函数只跑在首屏 GET（必须自带 <title>，它会替换默认标题）
函数 页面头部(状态: 整数) : 字符串 {
    返回 `<title>我的应用</title>
<link rel="stylesheet" href="/static/app.css">`;
}

函数 入口() {
    创建应用()
        .配置("127.0.0.1", 43827)
        .静态目录("/static", 系统.当前目录() + "/static")
        .实时块路由带请求("/", 订阅载荷, 准入, 初始状态,
            渲染, 处理事件, 处理参数, 处理消息, 页面头部)
        .运行();
}
```

**真实应用几乎都用 `实时块路由带请求`**（把结构化 diff + 准入 + URL 参数 + 服务端消息 + 自定义 `<head>` 合成一条；9 参省略 `头部函数`，10 参带 `头部函数`）。WS 路径是路由路径 + `/ws`。

### 客户端绑定速查

| 属性 | 触发 |
|---|---|
| `data-click="事件名"` | 点击；`data-value-*` 自动并进载荷（`data-value-card-id` → `cardId`） |
| `data-submit="事件名"` | 表单提交，整张表的 FormData 进载荷；提交后表单会 reset |
| `data-change="事件名"` | 表单任一字段变化，**整张表**上行，默认防抖 200ms |
| `data-input` / `data-keyup` | 单个输入框；`data-debounce` / `data-key-filter` |
| `data-patch="?a=1"` | 轻路由，走 `处理参数`，不重建连接 |
| `data-hook="名"` | 交给 JS 接管：`window.qiHooks.名 = {mounted, updated, destroyed}` |
| `data-ignore` | **属性照常同步，子树不进** —— 第三方 JS 拥有这片 DOM 时用它 |
| `data-js-click` / `data-js-keep` | 纯客户端动作 / class 与 style 归客户端管 |

`data-hook` + `data-ignore` 是接第三方渲染库（图表、编辑器、地图）的标准配方：
服务端只翻一个 `data-rev` 属性，hook 的 `updated` 就被叫到，子树始终归那个库。
数据别放 hook 内部（被 ignore 挡住拿不到新值），放旁边一个隐藏 div 里。

**HTML 属性名一律英文**（中文属性名对 CSS 选择器和 devtools 不友好）；事件名本身随意，中文没问题：
`data-click` / `data-input`（+`data-debounce`）/ `data-keyup`（+`data-key-filter`、`data-clear-on-key`）/ `data-submit` / `data-confirm`；
事件参数 `data-value-*`（**写 kebab**：`data-value-card-id` → 载荷键 `cardId`；写成 `data-value-cardId` 会被浏览器小写化而**静默失效**）；
`data-key` morph 对齐键（必须是跟着数据走的稳定 id，用循环下标等于没 key）；`data-ignore` 跳过子树。
断线指数退避重连（0.5s→8s），`<body>` 带 `qi-offline`，触发元素等待回帧期间带 `qi-loading`。示例 `examples/实时/实时_计数器.qi`。

## 实时消息（实时消息.qi，服务端主动推）

对标 `handle_info` + `Process.send_after` + `start_async`。用它的判据：**没人点也要动**（时钟/倒计时/进度）或**慢活儿**（问 AI 三秒，页面要先出「思考中…」）。多一个 `消息处理函数`，签名与 `事件处理函数` 一致。

```qi
应用值 = 应用值.实时块路由带消息("/clock", 初始状态, 渲染, 处理事件, 处理消息);
// 另有 实时块路由带请求（含自定义 <head>/静态样式）、实时WS路由带消息（页面外壳自己写）

实时定时(状态, 1000, "滴答", "{}")             // 延迟投给自己；周期要**显式续拍**
实时自投(状态, "下一步", "{}")                  // 立刻投给自己（把一件事拆成几拍）
实时异步(状态, "回答", 闭包(): 字符串 { … })     // 后台跑，返回值当载荷投回来；调用后立刻返回
异步错误(载荷JSON)                              // 任务抛异常时投的是错误信封，用它判
```

- `__上线__` 是保留消息名：连接建好、首帧发完后框架自动投一条 —— **开定时器 / 起后台任务要在这里**（`初始状态函数` 里还没有邮箱）。
- `实时异步` 的闭包在另一个协程里跑，**不要碰状态句柄**；要用的值先在外面取出来捕获进去。
- 邮箱随连接生灭，句柄单调递增永不复用 → 迟到的定时器安静丢弃，不会打进新连接。
- 代价：这类连接每 100ms 醒一次查邮箱（不带消息的路由仍是纯阻塞）。
- 跨连接推送不走这里，用 `实时广播.qi` 的 `频道广播`。示例 `examples/实时/实时_时钟与异步.qi`。

## 上传（上传.qi，进度 / 校验 / 取消）

判据：要进度条、要能取消、要在传之前就知道大小/类型不对。文件跟着**已有的 WS** 走，切块送、边收边落盘，进度条就是状态 → HTML。

```qi
允许上传(状态, 上传设置("照片", "image/*", 4000000, 3, "上传目录"));   // mount 时
HTML { <div data-upload-drop="照片">{上传输入(状态,"照片","选照片")}{上传进度(状态,"照片")}</div>
       <button data-click="保存" 如果={上传空闲(状态,"照片")}>保存</button> }
如果 (上传处理(状态, 事件名, 载荷JSON) == 1) { 返回 状态; }   // 事件处理开头
上传完成表(状态, "照片")   // [{id,name,size,done,err,path}]
清空上传(状态, "照片")     // 只清条目，**不删文件**
```

**安全要点**：服务端独立校验（客户端那道只是体验）；大小按**实际收到的字节**算（size 能谎报）；文件名清洗掉 `..`/分隔符，落盘名是「时间戳_编号_清洗名」，上传方决定不了写到哪；accept 的文件名和 MIME 都可伪造，只挡「选错文件」。

**传输**：WS 文本帧 + base64（多 1/3），复用已鉴权连接。几十 MB 以上建议另开直传端点。示例 `examples/实时/实时_上传.qi`。

## 表单（表单.qi，校验 / 错误 / 保留输入）

判据：任何有校验的表单。省掉的是「值还回去 + 错误挂对字段 + 校验逐条抄」三件重复劳动。

```qi
表 = 校验必填(表, "name", "请填名字");   表 = 校验最短(表, "pass", 6, "至少 6 位");
表 = 校验相等(表, "pass", "pass2", "两次不一样");   // 错误挂在**第二个**字段
表 = 校验匹配(表, "mail", 正则, "格式不对");        // 空值不报，交给必填
表 = 校验整数范围(表, "age", 1, 120, "超范围");
HTML { <form data-change="校验" data-submit="注册">{文本字段(表,"name","名字")}…</form> }
存表单(状态, 校验(动过(表单载入(取表单(状态), 载荷JSON))));   // 事件处理里就这一行
如果 (表单有错(表) == 0) { …提交… }
```

渲染：`文本/密码/邮箱/数字/多行字段(表, 字段, 标签)`（标签+输入框+错误一次给齐）、`错误块(表,字段)`。
校验按**字符数**不是字节数；每字段只留第一条错。

**两个必须知道的**：① 错误只在 `动过(表)` 之后才**渲染**（一进页面糊一脸红字很讨厌），但 `表单有错` 一直准。② 错误在 `表单载入` 时**清空**——错误是从值推出来的，不整套重算的话用户改对了红字还挂着。示例 `examples/实时/实时_表单校验.qi`。

## 轻路由（实时参数.qi，live_patch / handle_params）

判据：标签页、筛选、翻页、详情面板 —— 要改 URL（收藏/分享/后退键）但不该重建连接。

```qi
应用值 = 应用值.实时块路由带参数("/board", 初始状态, 渲染, 处理事件, 处理参数);
函数 处理参数(状态: 整数, 路径: 字符串, 查询JSON: 字符串) : 整数 { … }   // 对标 handle_params
取查询(查询JSON, "tab")   取查询整数(查询JSON, "page", 1)                // 值一律是字符串
HTML { <a data-patch="?tab=x" href="?tab=x">x</a> }                    // href 一起写（右键新开/无 JS）
实时指令(状态, 指令_跳转参数("?tab=x"))                                 // 服务端主动改 URL
```

`参数处理函数` 的触发点：首屏 GET（**服务端按真实 URL 直出，不会先渲默认值再跳**）、WS 连上报一次、点 data-patch、前进后退、服务端 push。

**边界**：live_patch 不是 live_navigate —— 目标必须还是这个页面。换页面用 `指令_跳转`。路径可变（路由写 `/board/:id`）。示例 `examples/实时/实时_轻路由.qi`。

## 客户端动作（客户端动作.qi，JS commands）

判据：纯视觉交互（展开折叠、闪一下、聚焦），服务端不需要知道。写进属性，客户端当场跑，0 往返。

```qi
变量 链: 动作 = 切类(新动作(), "#详情", "open");
链 = 聚焦(链, "#搜索框");
HTML { <button data-js-click={动作值(链)}>展开</button>
       <div id="详情" data-js-keep>…</div> }
```

操作：`切换显隐/显示/隐藏(动作,选择器)`、`加类/去类/切类(动作,选择器,类名)`、`闪一下(动作,选择器,类名,毫秒)`、`设属性/删属性`、`聚焦/滚动到`、`派发事件(动作,选择器,事件名,载荷JSON)`；`动作值(动作)` 出属性值。**选择器留空 = 触发的那个元素**。同元素再写 `data-click` 就客户端服务端各做各的。服务端下发用 `实时指令(状态, 指令_动作(链))`。

**⚠ 必须知道**：这些改的是 DOM，morph 会把 class/style 同步回服务端版本 —— 展开的菜单下一帧就合上（哪怕那帧跟它无关）。要存活就在元素上写 `data-js-keep`（morph 不再管它的 class/style，代价是服务端也改不动）。示例 `examples/实时/实时_客户端动作.qi`。

## 实时组件（实时组件.qi，LiveComponent）

判据：页面的 `事件处理函数` 变成几十分支的 if 链、各部件状态键平铺在一起时。**「只重渲子树」不用组件也已经成立**（结构化 diff 自动做到），组件补的是**状态隔离 + 事件路由**。

```qi
函数 计数器() : 实时组件 { 返回 创建组件("counter", 初始, 渲染, 处理); }  // id 用 ASCII
HTML { <div>{渲染组件(状态, 计数器())}</div> }        // 模板里插；自动套 <div data-target=id>
如果 (组件事件(状态, 计数器(), 事件名, 载荷) == 1) { 返回 状态; }  // 处理事件开头先问
组件状态(状态, 计数器())                              // 页面可**读**组件状态，别写
```

客户端上行时往上找最近的 `[data-target]` 放进载荷保留键 `__target__` → 页面和组件用**同名事件也不会串**。组件状态存在页面状态的 `__组件__<id>` 键下，按需建、随连接释放。同一份代码可开多个实例（不同 id），点其中一个另一个零字节。

## 实时流（实时流.qi，Streams）

判据：只增不改、能到几千条的列表（聊天/日志/通知）。服务端**不留列表**，只发增删；一条消息就发那一条，跟已有多少条无关。

```qi
// 容器必须 data-ignore，否则下次整页重渲会把流进去的项全抹掉
HTML { <ul id="msgs" data-ignore></ul> }
流追加(状态, "msgs", 键, HTML{ <li data-key={键}>…</li> })   // 键已存在=原地替换（即「更新某条」）
流前插(状态, "msgs", 键, 块)     流删除(状态, "msgs", 键)     流清空(状态, "msgs")
```

键就是项的 `data-key`，必须是稳定 id。**列表项内部字段会随状态变**（每项有勾选框）就别用流，用 `对于={}` + 结构化 diff（那条路改一个字段只发一个槽位）。示例 `examples/实时/实时_组件与流.qi`。

### 实时 JSON 轨（接口 live 化）

把 LiveView 的渲染函数换成**投影函数**（状态 → JSON 文本），下行改成 RFC 6902 JSON Patch，
给 SPA / 小程序 / 原生 App 用；状态模型、事件处理、准入、指令、邮箱与 HTML 轨同一套，
一份状态可以同时挂 `实时路由` 和 `实时JSON路由`。

```qi
应用值 = 应用值.实时JSON路由_无鉴权("/api/counter", 初始状态, 投影, 处理事件);
// 带准入 / 只挂 WS / 带邮箱：实时JSON路由带准入 · 实时JSONWS路由带准入 · 实时JSON路由带消息 · 实时JSONWS路由带消息
// 参数位置与 实时路由_* 一一对应，只把 渲染函数 换成 投影函数（必须显式传；要整个状态用 投影_整个状态）
实时JSON设置对齐键("id");   // 可选：数组元素按 id 对齐，中间删一项只发一条 remove（会产出 move）
```

线协议：首帧 `{"json":…}`，之后 `{"jsonpatch":[…]}`（无差异不发），`{"commands":[…]}` / `{"denied":…}` 与 HTML 轨相同；
上行帧格式不变。`GET 路径` 返回一次性快照。

客户端（`实时JSON运行时脚本()` 内嵌，或 `assets/qiui-json.js`）：

```js
var live = window.qiLiveJson({ ws: '/api/counter/ws', hb: 30000,
  onState(state) {}, onPatch(ops, state) {}, onCommands(cmds) {}, onDenied(reason) {} });
live.push('加一', {});
window.qiLiveJsonSSE({ url: '/sse', onState, onPatch });   // 只下行
```

SSE 只下行：频道能挂 SSE 订阅者，`频道广播 / 频道指令 / 频道广播JSON / 频道广播JSON补丁` 同时写 WS 与 SSE
（`event: html / commands / json / patch`）。handler 里 `SSE开始 → SSE发送(…, "json", 全量) → 频道SSE保持(频道, topic, 上下文值, 15000)`；
上行走普通 POST，自己改共享状态再 `频道广播JSON补丁(频道, topic, 旧JSON, 新JSON)`。

差分原语可单独用：`JSON差分(旧, 新)` / `JSON差分按键(旧, 新, "id")` / `JSON应用补丁(原文, 补丁)` / `JSON相等`。
示例：`examples/实时/实时JSON_计数器.qi`。

## RPC（RPC.qi，Connect 协议 JSON 一元）

Connect 协议 unary + JSON codec（connect-go/connect-es/buf curl 可直连）；**非 protobuf 线格式**，流式 RPC 属后续。服务名/方法名用 ASCII。

```qi
// 处理函数：收请求 JSON 串，回响应 JSON 串
函数 说你好(上下文值: 上下文, 请求JSON: 字符串) : 字符串
应用值 = 应用值.注册RPC("greet.GreeterService", "SayHello", 说你好);
// → POST /greet.GreeterService/SayHello (Content-Type: application/json)
返回 RPC错误("invalid_argument", "说明");   // → 400 + {"code":…,"message":…}
```

错误码映射（Connect 规范子集）：invalid_argument/failed_precondition/out_of_range→400、unauthenticated→401、permission_denied→403、not_found→404、deadline_exceeded→408、already_exists/aborted→409、resource_exhausted→429、unimplemented→501、unavailable→503、其余→500。`application/proto` 请求回 415。示例 `examples/协议/rpc_问候.qi`。

## 标准 gRPC（gRPC.qi，HTTP/2 + Protobuf）

`gRPC.qi` 在同一进程里另开一个端口提供标准 gRPC，业务函数收发 JSON，框架按 `.proto` 编解码：

```qi
应用值 = 应用值.配置gRPC(43929, "协议/账户.proto")
    .gRPC拦截(鉴权)
    .gRPC方法("bank.Account/Balance", 查余额)        // 函数(请求JSON): 字符串
    .gRPC流式方法("bank.Account/Watch", 看余额);     // 函数(请求JSON, 推送): 整数

// 每个方法执行前先过这里，一元和流式都一样；元数据JSON 是请求头，键一律小写
函数 鉴权(方法全名: 字符串, 请求JSON: 字符串, 元数据JSON: 字符串) : 字符串 {
    变量 头: 整数 = J.解码(元数据JSON);
    变量 凭证: 字符串 = J.获取字符串(头, "authorization");
    J.删除(头);
    如果 (令牌有效(凭证) == 0) { 返回 RPC错误("unauthenticated", "请先登录"); }
    返回 请求JSON;   // 可以改写，例如写入验证过的用户 id
}
```

- 一元方法 `返回 RPC错误(码, 消息)`、流式方法 `抛出 RPC错误(码, 消息)`，客户端都收到对应的 gRPC 状态码；抛出其他内容是 `INTERNAL`。
- `gRPC拦截` 只管 gRPC 端口；`双协议` 注册的 HTTP 路由用普通中间件鉴权。
- `配置gRPCTLS(证书, 私钥)` 启用 TLS；`关闭gRPC反射()` 关闭服务端反射。

## 启动命令行（命令行.qi，端口 / 配置文件 / 子命令）

每个设置声明一次，命令行、环境变量、配置文件、`.env`、默认值、`--help` 和报错都有了。
不要再手写 `获取环境变量("PORT")` 或循环扫 `进程.参数()`。

```qi
函数 开服(参: 启动参数): 整数 {
    运行应用(创建应用().配置(参.取文本("主机"), 参.取整数("端口")))
    返回 0
}

函数 入口() {
    系统.退出程序(创建启动器("我的应用", "一句话说明")
        .默认地址("127.0.0.1", 8080)              // 主机（HOST）和 端口（PORT）自带
        .配置文件("app.toml", "APP_CONFIG")       // --配置 / -c，TOML 或 .ini
        .路径选项("库", "db,d", "APP_DB", "storage.db_path", "app.db", "数据库路径")
        .开关选项("热重载", "live-reload", "", "server.live_reload", 真, "自动刷新")
        .仅配置项("密钥", "APP_KEY", "llm.api_key", "")   // 不收命令行，不进帮助
        .命令("导出", "export", "<文件>", "导出数据", 处理导出)
        .运行(开服))                              // 没写命令就走它
}
```

- 参数依次是：名、英文别名（单个字母写成 `-d`）、环境变量、配置文件位置、默认值、说明；多个别名或环境变量用逗号隔开
- 顺序：命令行 > 环境变量 > 配置文件 > `.env` > 默认值；`参.来源("端口")` 看值从哪来
- 取值：`取文本` / `取整数` / `取开关`；命令后面那个参数是 `参.位置`
- `--端口 80`、`--端口=80`、`-p 80` 都行；开关用 `--无热重载` / `--no-live-reload` 关
- **写错就报错退出（退出码 2）**：不认识的选项或命令、不是数字的端口、找不到或格式不对的配置文件
- 测试里用 `.解析(["--端口", "1"])`，问题写在 `.错误`，不打印也不退出

## 指标（指标.qi，Prometheus / OpenTelemetry）

应用已经自带 `/metrics`，**什么都不用写**。指标名按 OTel semconv（点换下划线），Prometheus 直接抓，
OTel Collector 用 prometheus receiver 抓同一个口转 OTLP —— 一份输出喂两边。
进程的内存 / CPU / 线程 / 协程那组也在里面。

```qi
应用值 = 应用值.挂指标于("/_metrics");  // 只在想换路径时才写（老代码里的 挂指标() 照样能用）
```

**业务指标**（计数器 / 量表 / 直方图，带标签）：

```qi
导入 Web.指标::{计数一, 计数加, 量表设, 量表加, 记录耗时,
                指标说明, 注册指标带桶, 类_直方图, 桶组_慢, 标签, 标签二};

指标说明("lessons_generated_total", "出好的课数，按成败分");
计数一("lessons_generated_total", 标签二("kind","lesson","result","ok"));
量表设("job_queue_depth", "", 队列长度(库));
记录耗时("lesson_stage_duration_seconds", 标签("stage","text"), 耗时毫秒);
```

- **`记录耗时` 收毫秒，露出去是秒** —— 收毫秒是因为 `时间.现在毫秒()` 给的
  就是毫秒，让调用点自己除 1000 迟早有人用整数除把 1234ms 变成 1 秒。
- **桶组要选**：默认 `桶组_快`（5ms–10s，HTTP 时延）。LLM / TTS / 出图这类
  几十秒起步的活儿必须 `注册指标带桶(名, 类_直方图(), 桶组_慢())`（1s–30min），
  否则所有桶都是 0、全落进 `+Inf`，那张直方图除了总数什么都没告诉你。
  桶组跟名字一起定死，**要在第一次记录之前调**。
- 标签用 `标签()/标签二()/标签三()` 拼，它负责洗键名和转义值；
  标签值只放**有限取值**的东西（阶段、成败、语言），别放用户输入或 ID。
- 指标名不合法会被洗成合法的（非法字符→下划线）—— 一个坏名字会让**整份
  输出解析失败**，那不是「少一条指标」是「监控全挂」。

**从库里算的东西用收集器**，别在业务代码里定时刷 gauge —— 抓取周期是
Prometheus 那边定的，自己定时要么太勤（白查库）要么太懒（数是陈的）：

```qi
加收集器(闭包() { 量表设("queue_depth", "", 查一下队列(库)); });
```

收集器在**处理 /metrics 的那条线**上同步跑，慢查询会直接变成抓取超时
（Prometheus 默认 10 秒放弃），所以查库要自己带缓存。一个收集器抛异常
只影响它自己，不会让整份输出没了。

出这些：`http_server_request_duration_seconds`（histogram，11 桶）、
`http_server_requests_total`、`http_server_active_requests`、
`qi_web_uptime_seconds`、`qi_web_metric_series`、`qi_web_metric_overflow_total`。
属性：`http_request_method` / `http_route` / `http_response_status_code`。

- **标签用路由模板不用真实路径**（`/learn/{id}`，不是 `/learn/t660778cc`）——
  否则一万个 id 就是一万条时间序列。模板由 `路由.路由模式(处理器索引)` 提供。
- 计数器是**原子**的：并发 300 请求实测一条不丢。
- 系列数封顶 512，撞顶并进 `route="__other__"`，并且 `qi_web_metric_overflow_total`
  会涨 —— 悄悄丢指标比没有指标更坏。
- 没匹配上任何路由的请求记成 `__unmatched__`。

**默认就有，但永远要口令。** `/metrics` 里是整张路由表加流量分布，公网裸挂等于
把系统结构和健康状况一起交出去。没设 `QI_METRICS_TOKEN` 就现造一个临时口令，启动时
连同 curl 命令一起打印（重启会换）；长期抓取请设固定口令。

- 口令对，由框架直接回，**不经过应用的中间件**（登录墙、限流都挡不住抓取），也不占路由
- 没带口令或口令不对，请求照常交给应用 —— 看到的跟没有这个端点时一样
- 不要就设 `QI_METRICS=off`：不开口子，也不统计

```bash
QI_METRICS_TOKEN=$(openssl rand -hex 24) ./你的应用
curl -H "Authorization: Bearer $TOK" http://127.0.0.1:PORT/metrics
QI_METRICS_TOKEN=public ./你的应用      # 内网确实不需要口令，要显式写
```

```yaml
# prometheus.yml
scrape_configs:
  - job_name: qi
    authorization: { credentials_file: /etc/prometheus/qi.token }
    static_configs: [{ targets: ['127.0.0.1:41862'] }]
```

- **只认 `Authorization: Bearer`，不收 `?t=`** —— 查询串会进 access log、
  进反代日志、进浏览器历史，等于把口令抄好几份到处放。
- 自己挂的路径口令不对一律 **404 不是 401** —— 401 等于回答了「这儿确实有个 /metrics」。
- 比对走 `定时安全等于`（逐字节比完再判，不提前返回）。

## 运行统计（运行统计.qi，进程自身 内存 / CPU / 线程 / fd / 协程）

```qi
应用值 = 应用值
    .挂运行统计()            // 同一份数据的 JSON：/stats（挂运行统计于 换路径）
    .运行统计日志(30);       // 可选：每 30 秒往 stderr 打一行 [stats] rss=… cpu=…%
```

出这些：`process_memory_usage_bytes`、`process_memory_peak_bytes`、
`process_cpu_time_seconds_total{state="user"|"system"}`（counter）、`process_thread_count`、
`process_open_file_descriptor_count`（Windows 为句柄数）、`process_uptime_seconds`、
`qi_goroutines`、`qi_coroutines`、`qi_json_handles`（只涨不跌 = 忘了 JSON.删除）、`qi_mailboxes`。

- /stats 与 /metrics **同一把口令**（QI_METRICS_TOKEN、只认 Bearer、404 不 401、没配就用同一个临时口令）
- /stats 多一个 `cpu_percent`：距上次抓取的 CPU 占比，一位小数，首次 0，多核可超 100。
  是瞬时读数，告警用 /metrics 的 `process_cpu_time_seconds_total` 配 rate()
- /metrics 里 CPU 秒、运行秒截断到整数（注册表量表是整数槽）；要毫秒看 /stats
- 数据来自 `标准库.进程统计`，也可以直接用：`进程统计.常驻内存字节()` / `统计JSON()`

## 中间件

```qi
应用值 = 应用值
    .使用日志()                  // 请求日志
    .使用跨域()                  // CORS
    .限制请求大小(1048576)       // 最大请求体字节数
    // 自定义中间件签名：函数(下一个: 函数(上下文): 响应, 上下文): 响应
    .使用中间件(我的中间件);
// 内置的还有：.使用恢复() .使用请求标识() .使用响应时间() .使用安全头() .使用超时(毫秒)
//   .使用限流(次数, 窗口毫秒) .使用密钥认证(头名, 密钥) .使用基础认证(凭证)
//   .使用跨域开放() .使用跨域配置(...) .使用压缩() .使用缓存(指令) .使用静态缓存(秒)
//   .使用开发中间件() .使用生产中间件() —— 都是 `应用值 = 使用X(应用值, …)` 的方法形式
```

## 会话 / Cookie / 认证

`会话` 模块：
- Cookie：`上下文值.Cookie(名)` 读、`响应值.设置Cookie(名, 值)`、`.设置Cookie完整(...)`（path/max_age/secure/http_only/same_site）、`.删除Cookie(名)`
- **签名 Cookie**（HMAC-SHA256 防篡改）：`响应值.设置签名Cookie(名, 值, 密钥)` / `上下文值.读签名Cookie(名, 密钥)`（校验失败返回 ""）
- 服务端会话存储：`新会话ID()`（UUID）、`设置会话`/`会话标识`/`会话取值`/`会话设值`/`销毁会话`——**内存哈希表实现**，重启即失、多进程不共享

`认证` 模块（只做解析与守卫，不含存储）：
- `上下文值.Bearer令牌()` 取 Authorization Bearer；`.API密钥()` 取 X-API-Key；`.认证标识()` 依次试 Bearer→API key→会话 Cookie
- `需要认证(下一步, 上下文)` 守卫中间件；`未授权(消息)` 401 / `禁止访问(消息)` 403

**生产级会话先例**（Bearer + SQLite，参考 aione 用户系统 `aione-spike/用户系统.qi`）：token 用 `Bearer令牌` 解析，会话存 `标准库.数据库`（SQLite）表（token/用户id/角色/过期），按过期时间清理、禁用用户即时失效，密码 `加密.SHA256哈希(盐 + 密码)`。别依赖内置内存会话存储做生产。

## 端口约定

⚠️ **示例和实际部署都用随机高位端口**（`3076` / `6759` / `43510`），不要用 8080 / 3000 / 8000。把主机/端口提取成变量，不要在多行重复硬编码。

## 运行

```bash
qi run 服务器.qi          # 编译并启动
# 压测
wrk -t4 -c100 -d10s http://127.0.0.1:6790/
```

## QiUI 双模前端框架（零 Node · 单二进制内嵌）

需要富交互 SPA / 控制台但不想引入 Node/Vite/React 工具链时，直接使用 `qi-web` 内置的 **QiUI**（`/_qi/qiui-app.js`，~13 KB gzipped，已编译进 `前端资产.qi`）：

```qi
应用值 = 创建应用()
    .配置("127.0.0.1", 43931)
    .启用前端框架()                      // 内存直发 /_qi/qiui-app.js、/_qi/qiui.css 等，单二进制零磁盘依赖
    .首页(处理器_首页);
```

快速单文件页面可用 `前端应用页(标题, 头部扩展, 主体HTML, 启动脚本)`；外链模式在 HTML 里引入 `<script src="/_qi/qiui-app.js"></script>` 即可。全局暴露 `window.Qi`（别名 `window.qi`），双模共享同一个 Signals 响应式内核：

- **响应式内核**：`Qi.signal` / `Qi.computed` / `Qi.effect` / `Qi.batch` / `Qi.store`（深度 Proxy + `$patch`）
- **模式 A（HTML 声明式指令）**：`q-scope`、`q-text`、`q-html`、`q-show`、`q-if`、`q-for` + `q-key`、`q-model`、`:class`/`:style`/`:attr`、`@event.prevent.stop.enter.debounce.300`、`q-ref`、`q-link`、`q-component`、`q-cloak`；注册作用域用 `Qi.scope('name', ({ onMount }) => ({ ... }))`（支持 `init()` 与 `onMount(state)` 自动绑定响应式代理）
- **模式 B（无构建模板组件 + 标准 Web Components）**：
  - `Qi.component('name', (props) => Qi.html\`...\`)`、`Qi.svg\`...\``、`Qi.each(list, keyFn, renderItem)`、`Qi.unsafeHtml(...)`、`Qi.render(view, el)`
  - `Qi.define('my-tag', (props, { slots, emit, onCleanup }) => Qi.html\`...\`)`：注册 Light DOM 自定义元素（原生继承页面 Tailwind CSS 原子类，支持响应式 `:prop`、默认/具名 `<slot name="...">`、`@event` 与 `disconnectedCallback` 自动销毁）
  - 内置基础组件：`<qi-card>`、`<qi-badge>`、`<qi-modal>`、`<qi-tabs>`、`<qi-theme-toggle>`、`<qi-agent-message>`（可折叠 AI 思考与工具调用过程 + 渐进 Markdown / GFM 表格正文）
- **AI 代理结构化流协议（SSE + WebSocket）**：
  - 服务端（`Web.代理流`）：`Web::代理SSE流(上下文值, 模型名, 生成器)`、`Web::代理WS路由(应用值, 路径, 处理函数)` 与带 HTTP 握手鉴权的 `Web::代理WS路由带上下文(应用值, 路径, 鉴权函数, 处理函数)`（底层基于 `WS路由带上下文`），统一封装 `meta` / `thought` / `tool_start` / `tool_end` / `delta` / `error` / `done` JSON 帧，可直接接 `Harness::流式运行转JSON帧`
  - **一行托管单页前端 & JSON 快捷收发**：
    - `应用.托管单页应用("./static", "/api,/metrics")`（或 `应用.托管前端目录("./static")`）：一行自动完成 `启用前端框架()` + `/static` 静态目录（相对路径自动转绝对路径 + 弱 ETag / 304）+ `/` 首页与 History 路由回退（`<目录>/index.html`，`Cache-Control: no-cache`），业务层不再手写 `处理器_首页`
    - 请求读取：`上下文.JSON体()`、`上下文.JSON字符串("key")`、`上下文.JSON整数("key")`、`上下文.JSON浮点("key")`、`上下文.JSON布尔("key")`（单字段自动释放 JSON 句柄）；响应返回：`JSON对象响应(根句柄)` / `上下文.返回JSON对象(根句柄)` 自动序列化并释放句柄
  - 前端：`Qi.ai.chatStream({ url, transport: 'auto'|'sse'|'eventsource'|'ws', method, body, toolLabels, onUpdate, onDone, onError })` 统一消费 POST SSE / GET EventSource / WebSocket，返回响应式 `steps` / `tools` / `answer` / `streaming` / `activeTool` / `send()` / `abort()`；搭配 `<qi-agent-message :steps="..." :answer="..." :streaming="..." :tool-labels="...">` 直接呈现可折叠工具药丸与 Markdown 表格正文
- **默认 Light / Dark 双主题**：`qiui.css` 内置 `[data-theme="dark"]` 与系统偏好响应，`Qi.theme`（`mode` / `resolved` / `set('light'|'dark'|'system')` / `toggle()`）自动同步 `<html data-theme>`、`<html class="dark">`（兼容 Tailwind `dark:*`）与 `localStorage`
- **开发期热重载（Live Reload）**：`应用.启用热重载("./static")` 启动纯奇语文件监听并暴露 `/_qi/live-reload`（同时禁用 `/static/*` 与 `/_qi/*` 浏览器旧缓存）；QiUI 前端本地自动接入——CSS 变动无刷新热替换，HTML/JS 变动或二进制重启自动刷新浏览器
- **Tailwind CSS v4 集成**：`qiui.css` 已分层放入 `@layer base` / `@layer components`（任何 Tailwind utility 类可无冲突覆写）；使用 `Tailwind标签()`、`Tailwind主题标签(自定义主题)` 或 `前端应用页带Tailwind(标题, 主题扩展, 主体, 脚本)` 即可零 Node 启用 Tailwind v4 并自动把 `--qi-*` 令牌桥接到 `@theme`（`bg-accent`、`bg-surface`、`text-ink`、`rounded-qi` 等）
- **协议原生层**：
  - `Qi.api` / `Qi.createApi({ onUnauthorized, onError })`：自动带签名 Cookie、解析 `qi-graph` SHACL `400 constraint_violation`、提供响应式 `api.resource()` / `api.action()`
  - `Qi.live('/ws/...')` / `Qi.liveSSE('/sse/...')`：将 `qi-web` 实时 JSON 轨（RFC 6902 JSON Patch）直接封装成响应式 Signal Store
  - `Qi.ai.stream({ url, target })`（渐进 Markdown + Tool Call 进度）与 `Qi.ai.workflow({ runUrl, resumeUrl })`（`qi-harness` HITL 中断/审批恢复状态机）
- **路由与 UI**：`Qi.createRouter({ mode, routes, beforeEach })`、`Qi.toast(msg, kind)`、`Qi.confirm(msg)`、`Qi.createModal()`

### 会话记录、用户偏好、版本检查

**会话记录（AI历史.qi）**：保存每次 AI 运行的完整过程，失败的也保存。`初始化AI历史表(库)` 建好 `ai_history` 和 `ai_sessions`（已有缺 `error` 列的旧表会补列）。

```qi
变量 答: 字符串 = Harness::流式运行转JSON帧(代理值, 提问, 推送);
变量 会话号: 字符串 = Web::保存AI会话(库, 新建 Web.AI会话 {
    用户ID: 用户ID, 类别: "chat", 标签: "", 标题: "", 提问: 提问, 回复: 答, 模型名: 模型名,
    消息JSON: Web::截取本轮消息(大模型.历史JSON(代理值.会话句柄)),   // 关闭代理 之前取
    耗时毫秒: 耗时, 错误: Harness::取流式错误(代理值)
});
```

- `读AI会话JSON(库, 用户ID, 会话号)`：提问、工具参数、工具原始返回、回答、`error`；只能读自己的，找不到返回空串。
- `列AI历史JSON` 每行带 `session_id` 和 `error`；`删除AI历史` 连过程一起删；`保存AI历史` 返回新记录 id。

**用户偏好（用户偏好.qi）**：`初始化用户偏好表(库)` 后 `应用值.启用用户偏好(库, 取用户ID, 取汇率JSON)`，得到 `GET/POST /_qi/prefs`。浏览器端：

```js
await Qi.prefs.load();
Qi.prefs.money(1200, 'USD');                 // 换算成用户选的币种；缺汇率时按原币种显示
await Qi.prefs.save({ currency: 'CNY', color_scheme: 'red_up' });
```

涨跌用 `--qi-rise` / `--qi-fall`（类 `qi-rise` / `qi-fall`），成败用 `--qi-ok` / `--qi-danger`。两套分开，选红涨绿跌时「失败」仍是红色。

**版本检查（版本检查.qi）**：`<html data-qi-version-check>` 打开。网页文件换新时提示刷新；接口 404 且服务器启动后网页文件变过时，提示重启服务器。`托管单页应用` 已自带 `/_qi/version`，其他应用调 `应用值.启用版本检查("./static")`。

**代理流**：浏览器端 `Qi.ai` 的句柄有 `usage`（令牌用量），工具项有 `output`（服务端打开 `配置流事件带工具输出` 时）。不认识的事件类型会忽略，不会混进正文。

**请求之间的隔离**：每个请求开始时 `任务存储.清空()`，中间件可以放心用 `标准库.任务存储` 存当前用户，长连接的下一个请求看不到。

## 已知边界

- handler 必须返回 `响应`，不能返回裸字符串
- 跨包导入用 destructure：`导入 Web::{创建应用, 文本, ...}`，逐个列出要用的符号；方法不用导入，导入了类型（`应用`/`上下文`/`响应`）就能点出来
- 结构体字面量一律 `新建 类型{...}`（括号包裹写法已从语言删除，见 qi-lang 技能）
