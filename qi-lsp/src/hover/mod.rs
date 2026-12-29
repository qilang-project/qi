//! Hover functionality for the Qi Language Server
//!
//! This module provides hover information for Qi source code,
//! showing type information, documentation, and other useful details.

#![allow(dead_code)]

use anyhow::Result;
use log::debug;
use lsp_server::{Connection, Message, Request, Response};
use lsp_types::{Hover, HoverContents, HoverParams, MarkedString, Position};

use crate::document::DocumentManager;

/// Handle hover requests
pub async fn handle_hover(
    connection: &Connection,
    request: Request,
    document_manager: &DocumentManager,
) -> Result<()> {
    debug!("Handling hover request");

    let params: HoverParams = serde_json::from_value(request.params)?;
    let uri = params
        .text_document_position_params
        .text_document
        .uri
        .to_string();
    let position = params.text_document_position_params.position;

    // Try to get hover information
    let hover_info = get_hover_info(&uri, position, document_manager);

    let response = Response {
        id: request.id,
        response_result: Ok(serde_json::to_value(hover_info)?),
    };

    connection.sender.send(Message::Response(response))?;
    debug!("Sent hover response");

    Ok(())
}

/// Get hover information for a position in a document
fn get_hover_info(
    uri: &str,
    position: Position,
    document_manager: &DocumentManager,
) -> Option<Hover> {
    // Get the current word at the cursor position
    let word = get_word_at_position(uri, position, document_manager)?;
    if word.starts_with("__内部_") {
        return None;
    }

    // Qualified stdlib function hover (e.g. `HTTP.GET`, `字符串.从位置查找`, or aliased `网卡.POST`)
    let ast_opt = document_manager.get_document_ast(uri);
    if let Some(stdlib_hover) =
        get_stdlib_member_hover_info(uri, position, &word, ast_opt.as_deref(), document_manager)
    {
        return Some(stdlib_hover);
    }

    // Check if it's a keyword
    if let Some(keyword_info) = get_keyword_hover_info(&word) {
        return Some(keyword_info);
    }

    // Check if it's a type
    if let Some(type_info) = get_type_hover_info(&word) {
        return Some(type_info);
    }

    // 本地声明（函数/变量/类型/结构体/枚举）：文本定位到声明行作为预览。
    if let Some(content) = document_manager.get_document_content(uri) {
        if let Some(hit) = crate::navigation::find_declaration(&content, &word) {
            return Some(Hover {
                contents: HoverContents::Array(vec![
                    MarkedString::LanguageString(lsp_types::LanguageString {
                        language: "qi".to_string(),
                        value: hit.decl_line,
                    }),
                    MarkedString::String(format!("{} `{}`", hit.kind, word)),
                ]),
                range: None,
            });
        }
    }

    // Check if it's in the AST (function, variable, type alias, etc.)
    if let Some(ast) = ast_opt {
        if let Some(symbol_info) = get_symbol_hover_info(&word, &ast, position) {
            return Some(symbol_info);
        }
    }

    None
}

/// Resolve hover info for a qualified stdlib call like `HTTP.GET` or `字符串.从位置查找`.
/// Internal helper symbols (`__内部_*`) are never exposed.
fn get_stdlib_member_hover_info(
    uri: &str,
    position: Position,
    member: &str,
    ast: Option<&qi_compiler::parser::Program>,
    document_manager: &DocumentManager,
) -> Option<Hover> {
    if member.starts_with("__内部_") {
        return None;
    }
    let line = document_manager.get_line_content(uri, position.line as usize)?;
    let chars: Vec<char> = line
        .trim_end_matches('\n')
        .trim_end_matches('\r')
        .chars()
        .collect();
    let mut member_start = (position.character as usize).min(chars.len());
    while member_start > 0 && crate::text::is_identifier_char(chars[member_start - 1]) {
        member_start -= 1;
    }
    let mut dot_pos = member_start;
    while dot_pos > 0 && chars[dot_pos - 1].is_whitespace() {
        dot_pos -= 1;
    }
    if dot_pos == 0 || !matches!(chars[dot_pos - 1], '.' | '。') {
        return None;
    }
    let mut qual_end = dot_pos - 1;
    while qual_end > 0 && chars[qual_end - 1].is_whitespace() {
        qual_end -= 1;
    }
    let mut qual_start = qual_end;
    while qual_start > 0 && crate::text::is_identifier_char(chars[qual_start - 1]) {
        qual_start -= 1;
    }
    if qual_start >= qual_end {
        return None;
    }
    let qualifier: String = chars[qual_start..qual_end].iter().collect();
    let (canonical_mod, module) = crate::text::resolve_stdlib_module(&qualifier, ast)?;
    let func = module.get_function(member)?;
    let params = func
        .param_types
        .iter()
        .enumerate()
        .map(|(i, ty)| format!("参数{}: {}", i + 1, ty))
        .collect::<Vec<_>>()
        .join(", ");
    let sig = format!("函数 {}({}): {}", func.name, params, func.return_type);
    Some(Hover {
        contents: HoverContents::Array(vec![
            MarkedString::String(format!("**标准库函数 `{}.{}`**", canonical_mod, func.name)),
            MarkedString::String(format!("```qi\n{}\n```", sig)),
        ]),
        range: None,
    })
}

/// Get the word at the current cursor position.
///
/// Delegates to the shared CJK-safe helper. The previous implementation mixed
/// character indices with byte slicing and panicked on any cursor inside a
/// CJK identifier (e.g. `变量`).
fn get_word_at_position(
    uri: &str,
    position: Position,
    document_manager: &DocumentManager,
) -> Option<String> {
    crate::text::word_at_position(uri, position, document_manager).map(|(w, _)| w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::DocumentManager;

    fn mgr_with(content: &str) -> (DocumentManager, String) {
        let dm = DocumentManager::new();
        let uri = "file:///t.qi".to_string();
        dm.open_document(&uri, content.to_string());
        (dm, uri)
    }

    #[test]
    fn hover_on_cjk_keyword_returns_info() {
        let (dm, uri) = mgr_with("包 主程序;\n变量 x = 1;\n");
        // Cursor inside 变量 on line 1
        let hover = get_hover_info(
            &uri,
            Position {
                line: 1,
                character: 1,
            },
            &dm,
        );
        assert!(hover.is_some(), "hover on 变量 should match keyword");
    }

    #[test]
    fn hover_on_cjk_no_panic_in_string_literal() {
        // Regression: previous implementation byte-sliced character indices and
        // panicked when the cursor landed inside any CJK identifier or near one.
        let (dm, uri) = mgr_with("变量 名字 = \"小李\";\n");
        for ch_idx in 0..14 {
            let _ = get_hover_info(
                &uri,
                Position {
                    line: 0,
                    character: ch_idx,
                },
                &dm,
            );
        }
    }

    #[test]
    fn hover_returns_none_for_unknown_identifier() {
        let (dm, uri) = mgr_with("函数 计算() {}\n");
        // Inside 计算 — not a keyword, should fall through to AST lookup; AST may or
        // may not return something, but the call must not panic.
        let _ = get_hover_info(
            &uri,
            Position {
                line: 0,
                character: 3,
            },
            &dm,
        );
    }

    #[test]
    fn hover_supports_v3_keywords_constructors_and_rejects_removed_v2() {
        for kw in [
            "遍历", "取", "只要", "循环", "选择", "默认", "类型", "自身", "成功", "失败", "有",
            "没有",
        ] {
            assert!(
                get_keyword_hover_info(kw).is_some(),
                "v3 keyword/ctor `{kw}` should have hover docs"
            );
        }
        for removed in ["对于", "当", "情况", "成", "败", "无"] {
            assert!(
                get_keyword_hover_info(removed).is_none(),
                "removed v2 keyword `{removed}` must not have keyword hover docs"
            );
        }
    }

    #[test]
    fn hover_resolves_v3_stdlib_members_and_hides_internal() {
        let src = "包 主程序\n导入 标准库.HTTP 作为 网卡\n导入 标准库.字符串\n函数 入口() {\n    网卡.GET(\"https://example.com\")\n    字符串.从位置查找(\"abc\", \"b\", 0)\n    字符串.开头是(\"abc\", \"a\")\n    字符串.__内部_私有()\n}\n";
        let (dm, uri) = mgr_with(src);
        let h_get = get_hover_info(
            &uri,
            Position {
                line: 4,
                character: 8,
            },
            &dm,
        );
        assert!(h_get.is_some(), "expected hover on aliased HTTP.GET");

        let h_find = get_hover_info(
            &uri,
            Position {
                line: 5,
                character: 10,
            },
            &dm,
        );
        assert!(h_find.is_some(), "expected hover on 字符串.从位置查找");

        let h_starts = get_hover_info(
            &uri,
            Position {
                line: 6,
                character: 9,
            },
            &dm,
        );
        assert!(h_starts.is_some(), "expected hover on 字符串.开头是");

        let h_internal = get_hover_info(
            &uri,
            Position {
                line: 7,
                character: 10,
            },
            &dm,
        );
        assert!(h_internal.is_none(), "__内部_* symbols must never hover");
    }

    #[test]
    fn hover_resolves_type_alias() {
        let src = "包 主程序\n类型 用户号 = 整数\n函数 入口() {\n    变量 编: 用户号 = 1\n}\n";
        let (dm, uri) = mgr_with(src);
        let h = get_hover_info(
            &uri,
            Position {
                line: 3,
                character: 11,
            },
            &dm,
        );
        assert!(h.is_some(), "expected hover on TypeAliasDecl `用户号`");
    }
}

/// Get hover information for keywords
fn get_keyword_hover_info(keyword: &str) -> Option<Hover> {
    let keyword_docs = std::collections::HashMap::from([
        ("包", ("包声明", "包 主程序\n\n声明当前文件所属的包")),
        ("导入", ("模块导入", "导入 标准库.字符串\n导入 模块::{项1, 项2}\n导入 模块 作为 别名\n\n导入标准库或本地/第三方模块")),
        ("公开", ("公开可见性", "公开 函数 名称() {}\n\n将函数、结构体、枚举、特性、类型别名或导入导出为包外可见")),
        ("导出", ("C ABI 导出", "导出 \"qi_add\" 函数 加(a: 整数, b: 整数): 整数 => a + b\n\n以 C ABI 导出函数供外部语言链接")),
        ("外部", ("外部 C FFI 块", "外部 \"c\" {\n    函数 abs(x: 整数): 整数\n}\n\n声明外部 C 动态/静态库函数")),
        ("函数", ("函数声明", "函数 名称(参数: 类型): 返回类型 {\n    返回 结果\n}\n\n也可在 `实现 类型 { ... }` / `为 类型 实现 特性 { ... }` 块内声明方法")),
        ("异步", ("异步修饰符", "异步 函数 拉取(): 未来<整数> {\n    返回 42\n}\n\n声明异步协程函数，返回 `未来<T>`")),
        ("变量", ("变量声明", "变量 名称: 类型 = 值\n\n声明可变局部变量或全局变量")),
        ("常量", ("常量声明", "常量 名称: 类型 = 值\n\n声明不可变常量")),
        ("如果", ("条件分支", "如果 条件 {\n    // 分支一\n} 否则如果 条件2 {\n    // 分支二\n} 否则 {\n    // 兜底\n}")),
        ("否则", ("否则分支", "否则 { ... }\n\n配合 `如果` 使用的兜底或 `否则如果` 分支")),
        ("只要", ("条件循环", "只要 条件 {\n    // 循环体\n}")),
        ("遍历", ("迭代循环", "遍历 0..10 取 项 {\n    // 半开区间 [0, 10)\n}\n遍历 表 取 (键, 值) {\n    // 解构遍历数组/字典/字符串\n}\n\n支持数组、字典、字符串、流式与区间（`起..止`、`起 直到 止`、`起 到 止`）")),
        ("取", ("遍历循环绑定", "遍历 列表 取 项 { ... }\n遍历 字典 取 (键, 值) { ... }\n\n上下文关键字，在普通位置可自由命名")),
        ("循环", ("无限循环", "循环 {\n    如果 完成 { 跳出 }\n}\n\n配合 `跳出` / `继续` 使用；上下文关键字")),
        ("直到", ("半开区间", "0 直到 列表.长度\n\n半开区间 [起, 止)，不含上界")),
        ("到", ("闭区间", "1 到 10\n\n闭区间 [起, 止]，含上界")),
        ("返回", ("返回语句", "返回 值\n\n从当前函数或协程返回")),
        ("跳出", ("跳出循环", "跳出\n\n立即退出最内层循环")),
        ("继续", ("继续循环", "继续\n\n跳过本轮剩余语句进入下一次循环")),
        ("匹配", ("模式匹配", "变量 结果 = 匹配 值 {\n    1 => \"一\",\n    _ => \"其他\",\n}\n\n既可作语句，也可作表达式返回值")),
        ("选择", ("通道多路选择", "选择 {\n    变量 值 = <-通道1 => {\n        ...\n    }\n    超时(1000) => {\n        ...\n    }\n    默认 => {\n        ...\n    }\n}")),
        ("默认", ("选择默认分支", "选择 {\n    变量 值 = <-通道1 => { ... }\n    默认 => { ... }\n}\n\n上下文关键字")),
        ("结构体", ("结构体声明", "结构体 点 {\n    横: 整数 = 0,\n    纵: 整数 = 0,\n}")),
        ("类型", ("类型别名声明", "类型 用户号 = 整数\n类型 处理器 = 函数(整数): 整数\n\n声明类型别名；上下文关键字")),
        ("枚举", ("枚举声明", "枚举 形状 {\n    圆(浮点数),\n    点,\n}")),
        ("特性", ("特性声明", "特性 可描述 {\n    函数 描述(): 字符串\n}")),
        ("实现", ("实现块", "实现 类型名 {\n    函数 方法(): 整数 => 自身的字段\n}\n为 类型名 实现 特性名 {\n    函数 方法(): 字符串 => ...\n}")),
        ("为", ("中文语序特性实现", "为 客人 实现 可问候 {\n    函数 名字(): 字符串 => 自身的姓名\n}")),
        ("自身", ("当前方法接收者", "实现 客人 {\n    函数 问候(): 字符串 => \"你好，${自身的姓名}\"\n}\n\n在 `实现` / `为 ... 实现 ...` 方法体内指向当前实例，支持 `自身.字段` 与属格 `自身的字段`")),
        ("成功", ("结果成功构造子", "返回 成功(值)\n匹配 结 { 成功(值) => ..., 失败(错) => ... }\n\n构造 `结果<T, E>` 的成功变体")),
        ("失败", ("结果失败构造子", "返回 失败(\"错误信息\")\n匹配 结 { 成功(值) => ..., 失败(错) => ... }\n\n构造 `结果<T, E>` 的失败变体")),
        ("有", ("选项有值构造子", "变量 备注: 选项<字符串> = 有(\"说明\")\n匹配 备注 { 有(文) => ..., 没有 => ... }\n\n构造 `选项<T>` 的有值变体")),
        ("没有", ("选项空值构造子", "变量 备注: 选项<字符串> = 没有\n打印行(备注 ?? \"默认值\")\n\n构造 `选项<T>` 的空值变体")),
        ("延迟", ("延迟清理 (defer)", "延迟 关闭(句柄)\n延迟 { 清理() }\n\n在函数所有退出路径（返回 / ? / 抛出）按 LIFO 逆序执行")),
        ("新建", ("构造实例/容器", "新建 点 { 横: 1, 纵: 2 }\n新建 Web.响应 { ... }\n新建 字典<字符串, 整数> { \"a\" => 1 }\n新建 数组<整数>()\n新建 通道<整数>(16)")),
        ("闭包", ("闭包表达式", "闭包(x: 整数) => x + 1\n闭包(x: 整数) { 变量 y = x * 2; 返回 y }\n闭包 [弱 自身] () { ... }\n\n单表达式与多语句块闭包均支持返回类型自动推导")),
        ("弱", ("弱引用字段 / 弱捕获", "结构体 节点 { 弱 父节点: 节点 }\n闭包 [弱 自身] () { ... }\n\n打破结构体或闭包之间的 ARC 强引用环")),
        ("JSON编码", ("编译期 JSON 序列化", "变量 串 = JSON编码(结构体或字典)\n\n支持结构体、数组、枚举、选项与字典<字符串, V>")),
        ("尝试JSON解码", ("严格 JSON 反序列化", "匹配 尝试JSON解码::<目标类型>(串) { 成功(值) => {}, 失败(原因) => {} }\n\n缺字段、类型不符、非法 JSON 都走 失败")),
        ("JSON解码", ("编译期 JSON 反序列化", "变量 值: 目标类型 = JSON解码(串)\n\n目标变量带类型注解或位于返回位时可省略 ::<T>")),
        ("询问", ("语言级结构化 LLM 调用", "变量 报告: 天气 = 询问(会话, \"北京天气\")\n\n类型即 Schema，自动校验重试")),
        ("尝试询问", ("容错结构化 LLM 调用", "匹配 尝试询问::<天气>(会话, \"...\") { 成功(值) => {}, 失败(错) => {} }")),
        ("异步询问", ("异步并发 LLM 调用", "变量 任务: 未来<天气> = 异步询问(会话, \"...\")\n变量 报告 = 等待 任务")),
        ("流式", ("Token 级流式 LLM 迭代", "遍历 流式(会话, \"介绍奇语\") 取 片段 { 打印(片段) }")),
        ("嵌入", ("文本向量嵌入", "变量 向量1: 数组<浮点数> = 嵌入(会话, \"文本\")")),
        ("相似度", ("向量余弦相似度", "变量 分数: 浮点数 = 相似度(向量1, 向量2)")),
        ("启动", ("启动协程", "启动 工作函数(参数)\n\n在 M:N 协程调度器上并发启动任务")),
        ("等待", ("等待异步结果", "变量 值 = 等待 异步调用()\n\n挂起当前协程直至 `未来<T>` 完成")),
        ("尝试", ("异常处理", "尝试 {\n    ...\n} 捕获 错误 {\n    ...\n} 最终 {\n    ...\n}")),
        ("捕获", ("捕获异常", "捕获 错误 { ... }")),
        ("抛出", ("抛出异常", "抛出 \"错误信息\"")),
        ("最终", ("最终清理块", "最终 { ... }\n\n无论是否抛异常都会执行")),
        ("且", ("逻辑与 (&&)", "条件1 且 条件2\n\n短路逻辑与，与 `&&` 等价")),
        ("或", ("逻辑或 (||)", "条件1 或 条件2\n\n短路逻辑或，与 `||` 等价")),
        ("非", ("逻辑非 (!)", "非 条件\n\n逻辑取反，与 `!` 等价")),
        ("打印行", ("内建打印（换行）", "打印行(\"消息\")\n\n输出到标准输出并换行")),
        ("打印", ("内建打印", "打印(\"消息\")\n\n输出到标准输出（不换行）")),
        ("长度", ("内建长度", "长度(容器) / 容器.长度\n\n获取数组、字典或字符串的长度")),
    ]);

    if let Some((kind, doc)) = keyword_docs.get(keyword) {
        let contents = HoverContents::Array(vec![
            MarkedString::String(format!("**{}**", kind)),
            MarkedString::String(format!("```qi\n{}\n```", doc)),
        ]);

        Some(Hover {
            contents,
            range: None,
        })
    } else {
        None
    }
}

/// Get hover information for types
fn get_type_hover_info(type_name: &str) -> Option<Hover> {
    let type_docs = std::collections::HashMap::from([
        ("整数", ("i64", "64 位有符号整数\n\n范围: -9,223,372,036,854,775,808 到 9,223,372,036,854,775,807")),
        ("C整数", ("i32 (C int)", "32 位 C ABI 整数，与外部 C 函数 `int` 参数/返回值对接时使用")),
        ("长整数", ("i64", "64 位有符号整数")),
        ("短整数", ("i16", "16 位有符号整数\n\n范围: -32,768 到 32,767")),
        ("字节", ("u8", "8 位无符号字节\n\n范围: 0 到 255")),
        ("浮点数", ("f64", "64 位 IEEE 754 双精度浮点数")),
        ("布尔", ("bool", "布尔值：`真` 或 `假`")),
        ("字符", ("char", "Unicode 标量字符")),
        ("字符串", ("UTF-8 字符串", "ARC 引用计数管理的 UTF-8 字符串，内置 `.切分` / `.包含` / `.开头是` / `.结尾是` / `.查找` / `.字节查找` / `.替换` / `.去空白` / `.转大写` / `.转小写` / `.取字` / `.字符数组` / `.字数` / `.字节数` / `.为空` 与 `遍历 文本 取 字`")),
        ("空", ("()", "空类型（无返回值）")),
        ("数组", ("数组<T>", "ARC 管理的泛型动态数组，支持 `新建 数组<T>()` / `[a, b]` / `arr[起..止]` / `.添加()` / `.弹出()` / `.映射()` / `.过滤()` / `.归约()` / `.长度`")),
        ("字典", ("字典<K, V>", "ARC 管理的泛型哈希字典，支持 `新建 字典<K, V> { k => v }` / `d[k]` / `.包含()` / `.获取()`")),
        ("通道", ("通道<T>", "协程通信通道，支持 `新建 通道<T>(容量)` / `ch <- v` / `<-ch` / `选择`")),
        ("未来", ("未来<T>", "异步函数返回句柄，使用 `等待 f` 获取结果")),
        ("选项", ("选项<T>", "可选值类型：构造子 `有(值)` / `没有`，支持 `?` 传播与 `??` 空合并")),
        ("结果", ("结果<T, E>", "带错误类型的结果值（省略 E 时默认为 `字符串`）：构造子 `成功(值)` / `失败(错)`，支持 `?` 传播")),
        ("列表", ("列表<T>", "列表容器类型")),
        ("指针", ("指针 / 指针<T>", "裸指针类型（C FFI 互操作）")),
    ]);

    if let Some((kind, doc)) = type_docs.get(type_name) {
        let contents = HoverContents::Array(vec![
            MarkedString::String(format!("**类型: {}**", kind)),
            MarkedString::String(doc.to_string()),
        ]);

        Some(Hover {
            contents,
            range: None,
        })
    } else {
        None
    }
}

/// Get hover information for symbols from the AST
fn get_symbol_hover_info(
    symbol: &str,
    ast: &qi_compiler::parser::Program,
    position: Position,
) -> Option<Hover> {
    // Search for symbol definition in the AST; return None for unknown identifiers
    // (such as imported stdlib symbols) instead of showing a noisy error popup.
    resolve_symbol(symbol, ast, position)
        .map(|symbol_info| create_symbol_hover(symbol, symbol_info))
}

/// Symbol information extracted from AST
#[derive(Debug, Clone)]
struct SymbolInfo {
    name: String,
    symbol_type: SymbolType,
    description: String,
    documentation: Option<String>,
    span: qi_compiler::lexer::tokens::Span,
}

/// Types of symbols for hover
#[derive(Debug, Clone)]
enum SymbolType {
    Variable {
        is_mutable: bool,
        var_type: Option<String>,
    },
    Function {
        parameters: Vec<String>,
        return_type: Option<String>,
    },
    Struct {
        fields: Vec<String>,
    },
    Enum {
        variants: Vec<String>,
    },
    Method {
        parameters: Vec<String>,
        return_type: Option<String>,
    },
    Parameter,
    Type,
}

/// Resolve a symbol in the AST
fn resolve_symbol(
    symbol_name: &str,
    ast: &qi_compiler::parser::Program,
    _position: Position,
) -> Option<SymbolInfo> {
    // Search through top-level statements
    for statement in &ast.statements {
        if let Some(info) = resolve_symbol_in_statement(symbol_name, statement) {
            return Some(info);
        }
    }

    None
}

/// Resolve symbol in a statement
fn resolve_symbol_in_statement(
    symbol_name: &str,
    statement: &qi_compiler::parser::AstNode,
) -> Option<SymbolInfo> {
    use qi_compiler::parser::AstNode;

    match statement {
        AstNode::VarDecl(var_decl) => {
            if var_decl.name == symbol_name {
                let var_type = var_decl
                    .type_annotation
                    .as_ref()
                    .map(format_type_annotation);
                let description = if var_decl.is_mutable {
                    format!("可变变量: {}", var_decl.name)
                } else {
                    format!("不可变变量: {}", var_decl.name)
                };

                return Some(SymbolInfo {
                    name: var_decl.name.clone(),
                    symbol_type: SymbolType::Variable {
                        is_mutable: var_decl.is_mutable,
                        var_type,
                    },
                    description,
                    documentation: Some("变量声明".to_string()),
                    span: var_decl.span,
                });
            }
        }
        AstNode::FnDecl(func_decl) => {
            if func_decl.name == symbol_name {
                let parameters = func_decl
                    .parameters
                    .iter()
                    .map(|p| {
                        format!(
                            "{}: {}",
                            p.name,
                            p.type_annotation
                                .as_ref()
                                .map(format_type_annotation)
                                .unwrap_or_else(|| "_".to_string())
                        )
                    })
                    .collect();
                let return_type = func_decl.return_type.as_ref().map(format_type_annotation);

                return Some(SymbolInfo {
                    name: func_decl.name.clone(),
                    symbol_type: SymbolType::Function {
                        parameters,
                        return_type,
                    },
                    description: format!("函数: {}", func_decl.name),
                    documentation: Some("函数声明".to_string()),
                    span: func_decl.span,
                });
            }
        }
        // Async functions are now handled by 函数声明 with is_async flag
        AstNode::StructDecl(struct_decl) => {
            if struct_decl.name == symbol_name {
                let fields = struct_decl
                    .fields
                    .iter()
                    .map(|f| format!("{}: {}", f.name, format_type_annotation(&f.type_annotation)))
                    .collect();

                return Some(SymbolInfo {
                    name: struct_decl.name.clone(),
                    symbol_type: SymbolType::Struct { fields },
                    description: format!("结构体: {}", struct_decl.name),
                    documentation: Some("结构体声明".to_string()),
                    span: struct_decl.span,
                });
            }
        }
        AstNode::TypeAliasDecl(ta) => {
            if ta.name == symbol_name {
                let target = format_type_annotation(&ta.target);
                return Some(SymbolInfo {
                    name: ta.name.clone(),
                    symbol_type: SymbolType::Type,
                    description: format!("类型别名: {} = {}", ta.name, target),
                    documentation: Some(format!("```qi\n类型 {} = {}\n```", ta.name, target)),
                    span: ta.span,
                });
            }
        }
        AstNode::ImplBlock(ib) => {
            for method in &ib.methods {
                if let Some(info) =
                    resolve_symbol_in_statement(symbol_name, &AstNode::MethodDecl(method.clone()))
                {
                    return Some(info);
                }
            }
        }
        AstNode::EnumDecl(enum_decl) => {
            if enum_decl.name == symbol_name {
                let variants = enum_decl.variants.iter().map(|v| v.name.clone()).collect();

                return Some(SymbolInfo {
                    name: enum_decl.name.clone(),
                    symbol_type: SymbolType::Enum { variants },
                    description: format!("枚举: {}", enum_decl.name),
                    documentation: Some("枚举声明".to_string()),
                    span: enum_decl.span,
                });
            }
        }
        AstNode::MethodDecl(method_decl) => {
            if method_decl.method_name == symbol_name {
                let parameters = method_decl
                    .parameters
                    .iter()
                    .map(|p| {
                        format!(
                            "{}: {}",
                            p.name,
                            p.type_annotation
                                .as_ref()
                                .map(format_type_annotation)
                                .unwrap_or_else(|| "_".to_string())
                        )
                    })
                    .collect();
                let return_type = method_decl.return_type.as_ref().map(format_type_annotation);

                return Some(SymbolInfo {
                    name: method_decl.method_name.clone(),
                    symbol_type: SymbolType::Method {
                        parameters,
                        return_type,
                    },
                    description: format!(
                        "方法: {}.{}",
                        method_decl.receiver_type, method_decl.method_name
                    ),
                    documentation: Some("方法声明".to_string()),
                    span: method_decl.span,
                });
            }
        }
        AstNode::BlockStmt(block_stmt) => {
            // Search recursively in block statements
            for stmt in &block_stmt.statements {
                if let Some(info) = resolve_symbol_in_statement(symbol_name, stmt) {
                    return Some(info);
                }
            }
        }
        AstNode::IfStmt(if_stmt) => {
            // Search in then branch
            for stmt in &if_stmt.then_branch {
                if let Some(info) = resolve_symbol_in_statement(symbol_name, stmt) {
                    return Some(info);
                }
            }
            // Search in else branch
            if let Some(else_branch) = &if_stmt.else_branch {
                if let Some(info) = resolve_symbol_in_statement(symbol_name, else_branch) {
                    return Some(info);
                }
            }
        }
        AstNode::WhileStmt(while_stmt) => {
            for stmt in &while_stmt.body {
                if let Some(info) = resolve_symbol_in_statement(symbol_name, stmt) {
                    return Some(info);
                }
            }
        }
        AstNode::ForStmt(for_stmt) => {
            if for_stmt.variable == symbol_name {
                return Some(SymbolInfo {
                    name: for_stmt.variable.clone(),
                    symbol_type: SymbolType::Variable {
                        is_mutable: false,
                        var_type: None,
                    },
                    description: format!("循环变量: {}", for_stmt.variable),
                    documentation: Some("遍历循环变量".to_string()),
                    span: for_stmt.span,
                });
            }
            if for_stmt.value_variable.as_deref() == Some(symbol_name) {
                return Some(SymbolInfo {
                    name: symbol_name.to_string(),
                    symbol_type: SymbolType::Variable {
                        is_mutable: false,
                        var_type: None,
                    },
                    description: format!("循环变量: {}", symbol_name),
                    documentation: Some("遍历解构循环变量".to_string()),
                    span: for_stmt.span,
                });
            }

            for stmt in &for_stmt.body {
                if let Some(info) = resolve_symbol_in_statement(symbol_name, stmt) {
                    return Some(info);
                }
            }
        }
        AstNode::LoopStmt(loop_stmt) => {
            for stmt in &loop_stmt.body {
                if let Some(info) = resolve_symbol_in_statement(symbol_name, stmt) {
                    return Some(info);
                }
            }
        }
        _ => {}
    }

    None
}

/// Create hover information for a symbol
fn create_symbol_hover(symbol_name: &str, symbol_info: SymbolInfo) -> Hover {
    let mut content = Vec::new();

    // Add symbol type and description
    content.push(MarkedString::String(format!(
        "**{}**",
        symbol_info.description
    )));

    // Add detailed information based on symbol type
    match symbol_info.symbol_type {
        SymbolType::Variable {
            is_mutable,
            var_type,
        } => {
            let mutability = if is_mutable { "可变" } else { "不可变" };
            let type_info = var_type.unwrap_or_else(|| "自动推断".to_string());
            content.push(MarkedString::String(format!("类型: {}", type_info)));
            content.push(MarkedString::String(format!("可变性: {}", mutability)));
        }
        SymbolType::Function {
            parameters,
            return_type,
        } => {
            let params_str = if parameters.is_empty() {
                String::new()
            } else {
                format!("({})", parameters.join(", "))
            };
            let return_str = return_type
                .map(|t| format!(" -> {}", t))
                .unwrap_or_default();

            content.push(MarkedString::String(format!(
                "```qi\n{}{}{}\n```",
                symbol_name, params_str, return_str
            )));
        }
        SymbolType::Method {
            parameters,
            return_type,
        } => {
            let params_str = if parameters.is_empty() {
                String::new()
            } else {
                format!("({})", parameters.join(", "))
            };
            let return_str = return_type
                .map(|t| format!(" -> {}", t))
                .unwrap_or_default();

            content.push(MarkedString::String(format!(
                "```qi\n{}{}{}\n```",
                symbol_name, params_str, return_str
            )));
        }
        SymbolType::Struct { fields } => {
            if !fields.is_empty() {
                let fields_str = fields.join("\n  ");
                content.push(MarkedString::String(format!("字段:\n  {}", fields_str)));
            } else {
                content.push(MarkedString::String("空结构体".to_string()));
            }
        }
        SymbolType::Enum { variants } => {
            if !variants.is_empty() {
                let variants_str = variants.join(", ");
                content.push(MarkedString::String(format!("变体: {}", variants_str)));
            } else {
                content.push(MarkedString::String("空枚举".to_string()));
            }
        }
        SymbolType::Parameter => {
            content.push(MarkedString::String("函数参数".to_string()));
        }
        SymbolType::Type => {
            content.push(MarkedString::String("类型定义".to_string()));
        }
    }

    // Add documentation if available
    if let Some(doc) = symbol_info.documentation {
        content.push(MarkedString::String(format!("\n{}", doc)));
    }

    let contents = HoverContents::Array(content);

    Hover {
        contents,
        range: None,
    }
}

/// Format type annotation for display
fn format_type_annotation(type_annotation: &qi_compiler::parser::TypeNode) -> String {
    crate::text::format_type_node(type_annotation)
}

/// Create hover information for a function
fn create_function_hover(name: &str, params: &[String], return_type: Option<&str>) -> Hover {
    let signature = if params.is_empty() {
        format!("函数 {}()", name)
    } else {
        format!("函数 {}({})", name, params.join(", "))
    };

    let mut doc = signature;
    if let Some(ret_type) = return_type {
        doc.push_str(&format!(" -> {}", ret_type));
    }
    doc.push_str("\n\n函数定义");

    let contents = HoverContents::Scalar(MarkedString::String(doc));

    Hover {
        contents,
        range: None,
    }
}

/// Create hover information for a variable
fn create_variable_hover(name: &str, var_type: &str, is_mutable: bool) -> Hover {
    let mutability = if is_mutable { "可变" } else { "不可变" };
    let doc = format!("**{}** `{}`: {}", mutability, name, var_type);

    let contents = HoverContents::Scalar(MarkedString::String(doc));

    Hover {
        contents,
        range: None,
    }
}
