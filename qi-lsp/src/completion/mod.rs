//! Code completion functionality for the Qi Language Server
//!
//! This module provides intelligent code completion suggestions
//! for Qi source code, including keywords, functions, variables, and more.

#![allow(dead_code)]

use anyhow::Result;
use log::debug;
use lsp_server::{Connection, Message, Request, Response};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionParams, CompletionResponse, InsertTextFormat,
    Position,
};

use crate::document::DocumentManager;

/// Handle completion requests
pub async fn handle_completion(
    connection: &Connection,
    request: Request,
    document_manager: &DocumentManager,
) -> Result<()> {
    debug!("Handling completion request");

    let params: CompletionParams = serde_json::from_value(request.params)?;
    let uri = params.text_document_position.text_document.uri.to_string();
    let position = params.text_document_position.position;

    // Decide completions in a single pass driven by context. The previous
    // implementation always pushed keywords+types unconditionally then ran a
    // second filter step that recomputed context, producing duplicates and
    // useless work on every keystroke.
    let ast = document_manager
        .get_document_ast(&uri)
        .or_else(|| document_manager.parse_without_line(&uri, position.line as usize));
    let completion_items = match ast {
        Some(ast) => get_context_completions(&ast, &uri, position, document_manager),
        None => {
            // Parse failed: fall back to keyword+type completions so the user
            // still sees something useful while the AST is broken.
            let mut items = get_keyword_completions();
            items.extend(get_type_completions());
            items
        }
    };

    let items_count = completion_items.len();
    let response = CompletionResponse::Array(completion_items);
    let response_json = serde_json::to_value(response)?;

    let response = Response {
        id: request.id,
        response_result: Ok(response_json),
    };

    connection.sender.send(Message::Response(response))?;
    debug!("Sent completion response with {} items", items_count);

    Ok(())
}

/// Get Qi keyword completions
fn get_keyword_completions() -> Vec<CompletionItem> {
    let keywords = vec![
        // 声明
        ("包", "package", "包 ${1:主程序}"),
        ("函数", "function", "函数 ${1:名称}(${2:参数}: ${3:整数})${4:: ${5:整数}} {\n    ${6:返回 ${7:结果}}\n}"),
        ("箭头函数", "single-expression arrow fn", "函数 ${1:名称}(${2:参数}: ${3:整数}): ${4:整数} => ${5:${2:参数}}"),
        ("异步", "async function", "异步 函数 ${1:名称}(${2:参数}: ${3:整数})${4:: ${5:整数}} {\n    ${6:返回 ${7:结果}}\n}"),
        ("变量", "variable", "变量 ${1:名称} = ${2:值}"),
        ("常量", "constant", "常量 ${1:名称} = ${2:值}"),
        ("导入", "import", "导入 标准库.${1:模块名}"),
        ("导出", "FFI export", "导出 函数 ${1:名称}(${2:参数}: ${3:整数}): ${4:整数} {\n    ${5:返回 0}\n}"),
        ("外部", "extern C FFI block", "外部 \"${1:c}\" {\n    函数 ${2:名称}(${3:参数}: ${4:整数}): ${5:整数}\n}"),
        ("作为", "alias / cast", "作为 ${1:别名}"),
        ("公开", "public", "公开"),
        ("延迟", "defer cleanup at scope exit", "延迟 ${1:关闭(资源)}"),
        // 控制流
        ("如果", "if statement / value expr", "如果 ${1:条件} {\n    ${2:}\n} 否则 {\n    ${3:}\n}"),
        ("否则如果", "else if", "否则如果 ${1:条件} {\n    ${2:}\n}"),
        ("否则", "else", "否则 {\n    ${1:}\n}"),
        ("只要", "while loop", "只要 ${1:条件} {\n    ${2:}\n}"),
        ("遍历", "for loop", "遍历 ${1:0..10} 取 ${2:项} {\n    ${3:}\n}"),
        ("取", "for-loop binding", "取 ${1:项}"),
        ("循环", "infinite loop", "循环 {\n    ${1:}\n}"),
        ("直到", "half-open range [a, b)", "直到"),
        ("到", "inclusive range [a, b]", "到"),
        ("跳出", "break", "跳出"),
        ("继续", "continue", "继续"),
        ("返回", "return", "返回 ${1:值}"),
        ("匹配", "match expression/statement", "匹配 ${1:值} {\n    ${2:模式} => ${3:结果},\n    _ => ${4:默认},\n}"),
        ("选择", "channel select", "选择 {\n    变量 ${1:值} = <-${2:通道} => {\n        ${3:}\n    }\n    超时(${4:1000}) => {\n        ${5:}\n    }\n    默认 => {\n        ${6:}\n    }\n}"),
        ("默认", "select default", "默认 => {\n    ${1:}\n}"),
        // 类型与面向对象
        ("结构体", "struct", "结构体 ${1:名称} {\n    ${2:字段}: ${3:整数},\n}"),
        ("类型", "type alias", "类型 ${1:别名} = ${2:原类型}"),
        ("枚举", "enum", "枚举 ${1:名称} {\n    ${2:变体},\n}"),
        ("特性", "trait", "特性 ${1:名称} {\n    函数 ${2:方法名}(${3:参数}: ${4:整数}): ${5:字符串}\n}"),
        ("为", "Chinese-ordered trait impl", "为 ${1:类型名} 实现 ${2:特性名} {\n    函数 ${3:方法名}(): ${4:字符串} => ${5:\"结果\"}\n}"),
        ("实现", "impl block", "实现 ${1:类型名} {\n    函数 ${2:方法名}(${3:参数}: ${4:整数}): ${5:整数} => ${6:0}\n}"),
        ("自身", "method receiver instance", "自身"),
        ("新建", "construct struct/dict/array/channel", "新建 ${1:类型} { ${2:字段} }"),
        ("新建字典", "new generic dict", "新建 字典<${1:字符串}, ${2:整数}> {\n    ${3:\"键\"} => ${4:1},\n}"),
        ("新建数组", "new generic array", "新建 数组<${1:整数}>(${2:})"),
        ("新建通道", "new channel", "新建 通道<${1:整数}>(${2:16})"),
        ("闭包", "closure (auto return inference with =>)", "闭包(${1:参数}: ${2:整数}) => ${3:${1:参数}}"),
        ("弱", "weak field or closure capture modifier", "弱 ${1:字段或变量}"),
        // 选项与结果构造子
        ("成功", "Result Ok constructor", "成功(${1:值})"),
        ("失败", "Result Err constructor", "失败(${1:\"原因\"})"),
        ("有", "Option Some constructor", "有(${1:值})"),
        ("没有", "Option None constructor", "没有"),
        // 并发
        ("启动", "spawn coroutine", "启动 ${1:函数名}(${2:})"),
        ("通道", "channel", "新建 通道<${1:整数}>(${2:16})"),
        ("等待", "await", "等待 ${1:异步调用}"),
        ("超时", "select timeout", "超时(${1:1000})"),
        // 错误处理
        ("尝试", "try", "尝试 {\n    ${1:}\n} 捕获 ${2:错误} {\n    ${3:}\n}"),
        ("捕获", "catch", "捕获 ${1:错误} {\n    ${2:}\n}"),
        ("抛出", "throw", "抛出 ${1:\"错误信息\"}"),
        ("最终", "finally", "最终 {\n    ${1:}\n}"),
        // 逻辑与字面量
        ("且", "logical AND (&&)", "且"),
        ("或", "logical OR (||)", "或"),
        ("非", "logical NOT (!)", "非"),
        ("真", "boolean true", "真"),
        ("假", "boolean false", "假"),
        // 内置与语言原语
        ("打印行", "println", "打印行(${1:\"内容\"})"),
        ("打印", "print", "打印(${1:\"内容\"})"),
        ("长度", "len", "长度(${1:容器})"),
        ("JSON编码", "compile-time struct/array JSON encode", "JSON编码(${1:值})"),
        ("尝试JSON解码", "typed JSON decode that reports missing or mistyped fields", "尝试JSON解码(${1:文本})"),
        ("JSON解码", "compile-time typed JSON decode", "JSON解码(${1:文本})"),
        ("询问", "typed LLM structured ask", "询问(${1:会话}, ${2:\"提示词\"})"),
        ("尝试询问", "fallible typed LLM ask", "尝试询问(${1:会话}, ${2:\"提示词\"})"),
        ("异步询问", "async typed LLM ask", "异步询问(${1:会话}, ${2:\"提示词\"})"),
        ("HTML", "LiveView structured HTML template block", "HTML {\n    <div>${1:内容}</div>\n}"),
    ];

    keywords
        .into_iter()
        .enumerate()
        .map(|(index, (keyword, detail, insert_text))| CompletionItem {
            label: keyword.to_string(),
            kind: Some(CompletionItemKind::KEYWORD),
            detail: Some(detail.to_string()),
            documentation: None,
            deprecated: Some(false),
            preselect: Some(false),
            sort_text: Some(format!("{:04}", index)),
            filter_text: Some(keyword.to_string()),
            insert_text: Some(insert_text.to_string()),
            insert_text_format: Some(InsertTextFormat::SNIPPET),
            insert_text_mode: Some(lsp_types::InsertTextMode::ADJUST_INDENTATION),
            label_details: None,
            text_edit: None,
            additional_text_edits: None,
            command: None,
            commit_characters: None,
            data: None,
            tags: None,
        })
        .collect()
}

/// Get Qi type completions
fn get_type_completions() -> Vec<CompletionItem> {
    let types = vec![
        ("整数", "64-bit signed integer (i64)", "整数"),
        ("长整数", "64-bit signed integer (i64)", "长整数"),
        ("短整数", "16-bit signed integer (i16)", "短整数"),
        ("字节", "8-bit unsigned byte (u8)", "字节"),
        ("浮点数", "64-bit float (f64)", "浮点数"),
        ("布尔", "boolean (真/假)", "布尔"),
        ("字符", "Unicode character", "字符"),
        ("字符串", "UTF-8 string", "字符串"),
        ("空", "unit / void", "空"),
        ("数组", "generic dynamic array 数组<T>", "数组"),
        ("字典", "generic hash map 字典<K, V>", "字典"),
        ("通道", "typed channel 通道<T>", "通道"),
        ("未来", "async future 未来<T>", "未来"),
        ("选项", "optional value 选项<T>", "选项"),
        ("结果", "result value 结果<T, E>", "结果"),
        ("列表", "list 列表<T>", "列表"),
        ("指针", "raw pointer 指针 / 指针<T>", "指针"),
    ];

    types
        .into_iter()
        .enumerate()
        .map(|(index, (type_name, detail, insert_text))| CompletionItem {
            label: type_name.to_string(),
            kind: Some(CompletionItemKind::TYPE_PARAMETER),
            detail: Some(detail.to_string()),
            documentation: None,
            deprecated: Some(false),
            preselect: Some(false),
            sort_text: Some(format!("type{:04}", index)),
            filter_text: Some(type_name.to_string()),
            insert_text: Some(insert_text.to_string()),
            insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
            insert_text_mode: None,
            label_details: None,
            text_edit: None,
            additional_text_edits: None,
            command: None,
            commit_characters: None,
            data: None,
            tags: None,
        })
        .collect()
}

/// Get context-aware completions from the AST
fn get_context_completions(
    ast: &qi_compiler::parser::Program,
    uri: &str,
    position: Position,
    document_manager: &DocumentManager,
) -> Vec<CompletionItem> {
    let mut completions = Vec::new();

    // Pull the text strictly before the cursor in a CJK-safe way.
    // (Slicing `line_content` by `character as bytes` panicked mid-codepoint.)
    let before_cursor = crate::text::line_before_cursor(uri, position, document_manager);

    // Analyze context based on what was typed before cursor
    let context = analyze_completion_context(&before_cursor, uri, position, document_manager);

    match context {
        CompletionContext::VariableDeclaration => {
            // Add built-in and user-declared types (structs, enums, type aliases) after `:`
            completions.extend(get_type_completions());
            completions.extend(get_user_type_completions(ast));
        }
        CompletionContext::FunctionCall => {
            // Add function suggestions
            completions.extend(get_function_completions(ast));
            completions.extend(get_scope_completions(ast, uri, position, document_manager));
        }
        CompletionContext::StructFieldAccess { struct_name } => {
            // 1) Struct fields/methods if receiver is a struct variable or struct type
            let lines = lines_in_scope(uri, position, document_manager);
            let var_type = type_of_variable(&lines, &struct_name);
            let lookup_type = var_type.clone().unwrap_or_else(|| struct_name.clone());
            completions.extend(get_field_completions(ast, &lookup_type));
            // 2) Standard library module member completion (`HTTP.`, `字符串.`, or aliased `网卡.`)
            if completions.is_empty() && var_type.is_none() {
                completions.extend(get_stdlib_module_completions(&struct_name, ast));
            }
            // 3) 不是结构体也不是标准库模块（字符串、数组、字典……）：给内建 SVO 方法
            if completions.is_empty() {
                completions.extend(get_method_completions(ast));
            }
        }
        CompletionContext::NewName => {}
        CompletionContext::MethodAccess => {
            // Add method completions
            completions.extend(get_method_completions(ast));
        }
        CompletionContext::ImportStatement => {
            // Add module suggestions
            completions.extend(get_import_completions());
        }
        CompletionContext::PackageDeclaration => {
            // Add package name suggestions
            completions.extend(get_package_completions());
        }
        CompletionContext::VariableReference => {
            // `小狗的年…`：前半截是结构体变量，就只给它的字段
            let lines = lines_in_scope(uri, position, document_manager);
            let word = trailing_identifier(&before_cursor);
            if let Some((owner, _)) = word.rsplit_once('的') {
                if let Some(type_name) = type_of_variable(&lines, owner) {
                    completions.extend(get_field_completions(ast, &type_name));
                    if !completions.is_empty() {
                        return completions;
                    }
                }
            }
            // 打到一半的词可能是关键字、函数，也可能是变量
            completions.extend(get_keyword_completions());
            completions.extend(get_type_completions());
            completions.extend(get_function_completions(ast));
            completions.extend(get_scope_completions(ast, uri, position, document_manager));
        }
        CompletionContext::General => {
            // Add all appropriate completions
            completions.extend(get_keyword_completions());
            completions.extend(get_type_completions());
            completions.extend(get_function_completions(ast));
            completions.extend(get_scope_completions(ast, uri, position, document_manager));
        }
    }

    completions
}

/// Completion context types
#[derive(Debug, PartialEq)]
enum CompletionContext {
    VariableDeclaration,
    FunctionCall,
    StructFieldAccess {
        struct_name: String,
    },
    MethodAccess,
    ImportStatement,
    PackageDeclaration,
    VariableReference,
    /// 正在给新东西起名字（`变量 …`、`函数 …`），什么都不该提示
    NewName,
    General,
}

/// Analyze the completion context from the code before cursor
fn analyze_completion_context(
    before_cursor: &str,
    _uri: &str,
    _position: Position,
    _document_manager: &DocumentManager,
) -> CompletionContext {
    // Trim whitespace
    let trimmed = before_cursor.trim_end();

    // `句.替…`：点后面已经打了几个字，和刚打完点是一回事
    let word = trailing_identifier(trimmed);
    let before_word = &trimmed[..trimmed.len() - word.len()];
    let trimmed = if before_word.ends_with('.') || before_word.ends_with('。') {
        before_word
    } else {
        trimmed
    };

    if is_naming(before_cursor) {
        return CompletionContext::NewName;
    }

    // Check for specific patterns
    if trimmed.ends_with(':') || trimmed.ends_with('：') {
        CompletionContext::VariableDeclaration
    } else if trimmed.ends_with('.') || trimmed.ends_with('。') {
        // Check if it's a struct field access or method call
        if let Some(struct_name) = extract_struct_name_before_dot(trimmed) {
            CompletionContext::StructFieldAccess { struct_name }
        } else {
            CompletionContext::MethodAccess
        }
    } else if trimmed.ends_with('(') || trimmed.ends_with('（') {
        CompletionContext::FunctionCall
    } else if trimmed.starts_with("导入") || trimmed.starts_with("import") {
        CompletionContext::ImportStatement
    } else if trimmed == "包" || trimmed.starts_with("包 ") || trimmed.starts_with("package") {
        CompletionContext::PackageDeclaration
    } else if is_identifier_context(trimmed) {
        CompletionContext::VariableReference
    } else {
        CompletionContext::General
    }
}

/// 光标前正在打的那个词（可能为空）
fn trailing_identifier(text: &str) -> &str {
    let start = text
        .char_indices()
        .rev()
        .take_while(|(_, ch)| crate::text::is_identifier_char(*ch))
        .last()
        .map_or(text.len(), |(index, _)| index);
    &text[start..]
}

/// 光标正停在一个新名字上：`变量 名…`、`函数 名…`、`遍历 ... 取 名…`
fn is_naming(before_cursor: &str) -> bool {
    let head = &before_cursor[..before_cursor.len() - trailing_identifier(before_cursor).len()];
    let Some(head) = head.strip_suffix([' ', '\u{3000}']) else {
        return false;
    };
    matches!(
        trailing_identifier(head.trim_end()),
        "变量" | "常量" | "函数" | "结构体" | "枚举" | "特性" | "取" | "捕获"
    )
}

/// 光标所在函数从开头到光标前一行的文本；不在函数里就是空的。
///
/// 直接看文本而不看语法树：打字打到一半时，语法树要么没有，要么位置对不上。
fn lines_in_scope(
    uri: &str,
    position: Position,
    document_manager: &DocumentManager,
) -> Vec<String> {
    let mut lines = Vec::new();
    for number in (0..position.line as usize).rev() {
        let Some(line) = document_manager.get_line_content(uri, number) else {
            continue;
        };
        let line = line.split("//").next().unwrap_or("").trim_end().to_string();
        // 顶格的 } 是上一个函数的结尾，说明光标在函数外面
        if line.starts_with('}') {
            return Vec::new();
        }
        let is_header = line
            .split_whitespace()
            .take(3)
            .any(|word| word == "函数" || word.starts_with("方法"));
        lines.push(line);
        if is_header {
            lines.reverse();
            return lines;
        }
    }
    Vec::new()
}

/// 函数头里的参数：`函数 比(甲: 宠物, 乙: 整数)` → [(甲, 宠物), (乙, 整数)]
fn header_parameters(header: &str) -> Vec<(String, String)> {
    let header = header
        .replace('（', "(")
        .replace('）', ")")
        .replace('：', ":");
    let Some((_, rest)) = header.split_once('(') else {
        return Vec::new();
    };
    rest.split(')')
        .next()
        .unwrap_or("")
        .split([',', '，'])
        .filter_map(|part| part.split_once(':'))
        .map(|(name, kind)| (name.trim().to_string(), kind.trim().to_string()))
        .filter(|(name, _)| !name.is_empty())
        .collect()
}

/// 光标前声明过的局部变量名，按出现顺序，不重复
fn local_names(lines: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if let Some(header) = lines.first() {
        names.extend(header_parameters(header).into_iter().map(|(name, _)| name));
    }
    for line in lines.iter().skip(1) {
        let words: Vec<&str> = line
            .split(|ch: char| !crate::text::is_identifier_char(ch))
            .filter(|word| !word.is_empty())
            .collect();
        for (index, word) in words.iter().enumerate() {
            match *word {
                "变量" | "常量" | "捕获" => {
                    names.extend(words.get(index + 1).map(|name| name.to_string()));
                }
                "遍历" => {
                    if let Some(pos) = words[index + 1..].iter().position(|w| *w == "取") {
                        names.extend(
                            words[index + 1 + pos + 1..]
                                .iter()
                                .take(2)
                                .map(|name| name.to_string()),
                        );
                    }
                }
                _ => {}
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    names.retain(|name| seen.insert(name.clone()));
    names
}

/// 变量的结构体类型：看参数标注、`变量 甲: 宠物` 或 `变量 甲 = 新建 宠物`
fn type_of_variable(lines: &[String], name: &str) -> Option<String> {
    for line in lines.iter().skip(1).rev() {
        let Some((_, rest)) = line.split_once("变量 ") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix(name) else {
            continue;
        };
        let rest = rest.trim_start();
        let kind = if let Some(kind) = rest.strip_prefix([':', '：']) {
            kind
        } else if let Some((_, kind)) = rest.split_once("新建 ") {
            kind
        } else {
            continue;
        };
        let kind: String = kind
            .trim_start()
            .chars()
            .take_while(|ch| crate::text::is_identifier_char(*ch))
            .collect();
        return (!kind.is_empty()).then_some(kind);
    }
    header_parameters(lines.first()?)
        .into_iter()
        .find(|(parameter, _)| parameter == name)
        .map(|(_, kind)| kind)
}

/// Extract struct name before a dot
fn extract_struct_name_before_dot(text: &str) -> Option<String> {
    let trimmed = text.trim_end_matches(['.', '。']);
    if trimmed.is_empty() {
        return None;
    }

    // Find the last identifier before the dot
    let chars = trimmed.chars().rev();
    let mut identifier = String::new();

    for ch in chars {
        if ch.is_whitespace() || ch == '=' || ch == '(' || ch == ')' || ch == '{' || ch == '}' {
            break;
        }
        identifier.insert(0, ch);
    }

    if identifier.is_empty() {
        None
    } else {
        Some(identifier)
    }
}

/// Check if we're in an identifier context
fn is_identifier_context(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }

    // Check if the last character suggests we're typing an identifier
    let last_char = trimmed.chars().last().unwrap();
    last_char.is_alphabetic()
        || last_char == '_'
        || (last_char as u32 >= 0x4E00 && last_char as u32 <= 0x9FFF)
}

/// Get function completions from AST
fn get_function_completions(ast: &qi_compiler::parser::Program) -> Vec<CompletionItem> {
    let mut completions = Vec::new();

    for statement in &ast.statements {
        if let qi_compiler::parser::AstNode::FnDecl(func_decl) = statement {
            if func_decl.name.starts_with("__内部_") {
                continue;
            }
            let params = func_decl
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
                .collect::<Vec<_>>()
                .join(", ");

            let return_type = func_decl
                .return_type
                .as_ref()
                .map(|t| format!(" -> {}", format_type_annotation(t)))
                .unwrap_or_default();

            completions.push(CompletionItem {
                label: func_decl.name.clone(),
                kind: Some(CompletionItemKind::FUNCTION),
                detail: Some(format!("函数({}){}", params, return_type)),
                documentation: None,
                deprecated: Some(false),
                preselect: Some(false),
                sort_text: Some(format!("func{}", func_decl.name)),
                filter_text: Some(func_decl.name.clone()),
                insert_text: Some(format!(
                    "{}({})",
                    func_decl.name,
                    func_decl
                        .parameters
                        .iter()
                        .enumerate()
                        .map(|(i, p)| format!("${{{}:{}}}", i + 1, p.name))
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
                insert_text_format: Some(InsertTextFormat::SNIPPET),
                insert_text_mode: None,
                label_details: None,
                text_edit: None,
                additional_text_edits: None,
                command: None,
                commit_characters: None,
                data: None,
                tags: None,
            });
        }
    }

    completions
}

/// Get user-declared type completions (structs, enums, type aliases) from the AST.
fn get_user_type_completions(ast: &qi_compiler::parser::Program) -> Vec<CompletionItem> {
    let mut completions = Vec::new();
    for statement in &ast.statements {
        match statement {
            qi_compiler::parser::AstNode::StructDecl(sd) if !sd.name.starts_with("__内部_") => {
                completions.push(create_simple_completion(
                    &sd.name,
                    CompletionItemKind::STRUCT,
                    Some("结构体"),
                ));
            }
            qi_compiler::parser::AstNode::EnumDecl(ed) if !ed.name.starts_with("__内部_") => {
                completions.push(create_simple_completion(
                    &ed.name,
                    CompletionItemKind::ENUM,
                    Some("枚举"),
                ));
            }
            qi_compiler::parser::AstNode::TypeAliasDecl(ta) if !ta.name.starts_with("__内部_") => {
                let detail = format!("类型别名 = {}", format_type_annotation(&ta.target));
                completions.push(create_simple_completion(
                    &ta.name,
                    CompletionItemKind::TYPE_PARAMETER,
                    Some(&detail),
                ));
            }
            _ => {}
        }
    }
    completions
}

/// Get function completions for a standard library module (e.g. `HTTP.`, `字符串.`, or alias).
/// Strictly filters out internal helper functions starting with `__内部_`.
fn get_stdlib_module_completions(
    qualifier: &str,
    ast: &qi_compiler::parser::Program,
) -> Vec<CompletionItem> {
    let Some((_full_name, module)) = crate::text::resolve_stdlib_module(qualifier, Some(ast))
    else {
        return Vec::new();
    };
    let mut names: Vec<&String> = module.function_names();
    names.sort();
    let mut out = Vec::new();
    for fn_name in names {
        if fn_name.starts_with("__内部_") {
            continue;
        }
        let Some(func) = module.get_function(fn_name) else {
            continue;
        };
        let detail = format!("({}): {}", func.param_types.join(", "), func.return_type);
        out.push(create_simple_completion(
            &func.name,
            CompletionItemKind::FUNCTION,
            Some(&detail),
        ));
    }
    out
}

/// Get field completions for a struct
fn get_field_completions(
    ast: &qi_compiler::parser::Program,
    struct_name: &str,
) -> Vec<CompletionItem> {
    let mut completions = Vec::new();

    for statement in &ast.statements {
        if let qi_compiler::parser::AstNode::StructDecl(struct_decl) = statement {
            if struct_decl.name == struct_name {
                for field in &struct_decl.fields {
                    completions.push(CompletionItem {
                        label: field.name.clone(),
                        kind: Some(CompletionItemKind::FIELD),
                        detail: Some(format!(
                            "字段: {}",
                            format_type_annotation(&field.type_annotation)
                        )),
                        documentation: None,
                        deprecated: Some(false),
                        preselect: Some(false),
                        sort_text: Some(format!("field{}", field.name)),
                        filter_text: Some(field.name.clone()),
                        insert_text: Some(field.name.clone()),
                        insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
                        insert_text_mode: None,
                        label_details: None,
                        text_edit: None,
                        additional_text_edits: None,
                        command: None,
                        commit_characters: None,
                        data: None,
                        tags: None,
                    });
                }

                // Also add methods
                for method in &struct_decl.methods {
                    completions.push(CompletionItem {
                        label: method.method_name.clone(),
                        kind: Some(CompletionItemKind::METHOD),
                        detail: Some(format!("方法: {}", method.method_name)),
                        documentation: None,
                        deprecated: Some(false),
                        preselect: Some(false),
                        sort_text: Some(format!("method{}", method.method_name)),
                        filter_text: Some(method.method_name.clone()),
                        insert_text: Some(method.method_name.clone()),
                        insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
                        insert_text_mode: None,
                        label_details: None,
                        text_edit: None,
                        additional_text_edits: None,
                        command: None,
                        commit_characters: None,
                        data: None,
                        tags: None,
                    });
                }
            }
        } else if let qi_compiler::parser::AstNode::MethodDecl(method) = statement {
            if method.receiver_type == struct_name {
                completions.push(create_simple_completion(
                    &method.method_name,
                    CompletionItemKind::METHOD,
                    Some(&format!(
                        "方法: {}.{}",
                        method.receiver_type, method.method_name
                    )),
                ));
            }
        } else if let qi_compiler::parser::AstNode::ImplBlock(impl_block) = statement {
            if impl_block.target_type == struct_name {
                for method in &impl_block.methods {
                    completions.push(create_simple_completion(
                        &method.method_name,
                        CompletionItemKind::METHOD,
                        Some(&format!(
                            "方法: {}.{}",
                            impl_block.target_type, method.method_name
                        )),
                    ));
                }
            }
        }
    }

    completions
}

/// Get method completions (all methods across all structs, receiver methods, and impl blocks)
fn get_method_completions(ast: &qi_compiler::parser::Program) -> Vec<CompletionItem> {
    let mut completions = Vec::new();

    for statement in &ast.statements {
        match statement {
            qi_compiler::parser::AstNode::StructDecl(struct_decl) => {
                for method in &struct_decl.methods {
                    if method.method_name.starts_with("__内部_") {
                        continue;
                    }
                    completions.push(create_simple_completion(
                        &method.method_name,
                        CompletionItemKind::METHOD,
                        Some(&format!(
                            "方法: {}.{}",
                            struct_decl.name, method.method_name
                        )),
                    ));
                }
            }
            qi_compiler::parser::AstNode::MethodDecl(method) => {
                if method.method_name.starts_with("__内部_") {
                    continue;
                }
                completions.push(create_simple_completion(
                    &method.method_name,
                    CompletionItemKind::METHOD,
                    Some(&format!(
                        "方法: {}.{}",
                        method.receiver_type, method.method_name
                    )),
                ));
            }
            qi_compiler::parser::AstNode::ImplBlock(impl_block) => {
                for method in &impl_block.methods {
                    if method.method_name.starts_with("__内部_") {
                        continue;
                    }
                    completions.push(create_simple_completion(
                        &method.method_name,
                        CompletionItemKind::METHOD,
                        Some(&format!(
                            "方法: {}.{}",
                            impl_block.target_type, method.method_name
                        )),
                    ));
                }
            }
            _ => {}
        }
    }

    // 内建原生 v3 SVO 方法与属性补全（字符串 / 数组 / 字典，与编译器 member_rules.rs 对齐）
    for (name, detail) in [
        ("长度", "容器长度或字符串字节数 (整数)"),
        ("字节数", "字符串 UTF-8 字节数 (整数)"),
        ("字数", "字符串 Unicode 字符数 (整数)"),
        ("为空", "字符串是否为空 (布尔)"),
        ("去空白", "去除首尾空白 -> 字符串"),
        ("切分", "按分隔符切分 -> 数组<字符串>"),
        ("字符数组", "按 Unicode 字符拆分为数组 -> 数组<字符串>"),
        ("包含", "是否包含子串或键 -> 布尔"),
        ("开头是", "是否以某前缀开头 -> 布尔"),
        ("结尾是", "是否以某后缀结尾 -> 布尔"),
        ("查找", "查找子串字符下标 -> 整数"),
        ("字节查找", "查找子串字节下标 -> 整数"),
        ("替换", "替换子串 -> 字符串"),
        ("转大写", "转为大写 -> 字符串"),
        ("转小写", "转为小写 -> 字符串"),
        ("取字", "按字符范围截取 -> 字符串"),
        ("添加", "向数组尾部追加元素"),
        ("弹出", "弹出数组尾部元素"),
        ("映射", "对数组每个元素应用函数 -> 数组<U>"),
        ("过滤", "按谓词函数筛选数组元素 -> 数组<T>"),
        ("归约", "左归约数组 (初始值, 函数(累计, 元素)) -> Acc"),
        ("存在", "字典是否包含指定键 -> 布尔"),
        ("获取", "字典按键取值（带默认值）"),
        ("键", "返回字典全部键 -> 数组<K>"),
        ("值", "返回字典全部值 -> 数组<V>"),
        ("删除", "从字典删除指定键 -> 布尔"),
        ("清空", "清空字典"),
    ] {
        completions.push(create_simple_completion(
            name,
            CompletionItemKind::METHOD,
            Some(detail),
        ));
    }

    completions
}

/// Get import completions
fn get_import_completions() -> Vec<CompletionItem> {
    let modules = vec![
        // 基础
        ("标准库.输入输出", "I/O 输入输出"),
        ("标准库.字符串", "字符串处理"),
        ("标准库.数学", "数学运算"),
        ("标准库.时间", "时间与格式化"),
        ("标准库.日期", "日期时间"),
        ("标准库.随机", "随机数生成"),
        // 数据结构与科学计算
        ("标准库.哈希表", "哈希表"),
        ("标准库.列表", "动态列表句柄"),
        ("标准库.字节切片", "二进制字节缓冲"),
        ("标准库.向量", "浮点向量与余弦相似度"),
        ("标准库.张量", "多维张量与矩阵运算"),
        ("标准库.本地嵌入", "进程内句向量模型"),
        ("标准库.词法索引", "BM25 词法全文检索"),
        // 文件与系统
        (
            "标准库.文件",
            "现代文件读写门面（结果<T, 字符串> / 选项<T> / 布尔）",
        ),
        ("标准库.路径", "路径处理（纯奇语自举）"),
        ("标准库.操作系统", "操作系统接口"),
        ("标准库.进程", "进程参数与 PID"),
        ("标准库.子进程", "子进程生成与管道"),
        (
            "标准库.进程统计",
            "RSS / CPU% / 堆快照与Diff / 协程转储 / /debug/qi",
        ),
        ("标准库.环境", "环境变量"),
        ("标准库.配置", "TOML / INI 配置读取"),
        ("标准库.信号", "SIGINT/SIGTERM 信号处理"),
        ("标准库.反射", "运行时结构体/函数反射"),
        // 并发与取消
        ("标准库.同步", "互斥锁 / 读写锁 / 等待组 / 原子计数"),
        ("标准库.取消", "层级取消令牌与超时"),
        ("标准库.任务存储", "每个任务一份的键值，子任务继承副本"),
        ("标准库.货币", "带币种的金额，不同币种相加会报错"),
        ("标准库.邮箱", "单消费者消息队列与定时投递"),
        ("标准库.定时", "Cron 表达式解析与定时任务调度"),
        // 网络与协议
        ("标准库.网络", "TCP/UDP 网络"),
        ("标准库.TLS", "TLS 加密连接"),
        (
            "标准库.HTTP",
            "HTTP/1.1 & HTTP/2 客户端 (GET/POST/PUT/DELETE/HEAD/PATCH/OPTIONS)",
        ),
        ("标准库.事件流", "Server-Sent Events (SSE) 流式解析与生成"),
        ("标准库.多段表单", "二进制安全 multipart/form-data 上传解析"),
        ("标准库.WebSocket", "WebSocket 客户端/服务端"),
        ("标准库.gRPC", "gRPC 服务端/客户端与动态 Protobuf"),
        // 数据格式与安全
        ("标准库.JSON", "JSON 序列化/反序列化"),
        ("标准库.CSV", "RFC 4180 CSV 解析与生成"),
        ("标准库.YAML", "YAML 解析与序列化（与 JSON 互通）"),
        ("标准库.正则", "正则表达式"),
        ("标准库.压缩", "Gzip/Deflate 压缩解压"),
        ("标准库.加密", "SHA/HMAC/AES/Base64 加密"),
        ("标准库.JWT", "HS256/HS384/HS512 JWT 签发与验签"),
        ("标准库.日志", "分级结构化日志（文本/JSON/文件轮转）"),
        // 数据库与缓存
        ("标准库.数据库", "SQLite / PostgreSQL / MySQL 统一接口"),
        ("标准库.Redis", "Redis 客户端与连接池"),
        // AI / MCP
        ("标准库.大模型", "LLM 对话/流式/嵌入/磁带回放"),
        ("标准库.MCP服务器", "MCP 协议服务器"),
        ("标准库.MCP客户端", "MCP 协议客户端"),
        // 图形 / CLI / 测试
        ("标准库.图形化", "跨平台桌面 GUI"),
        ("标准库.命令行", "命令行参数解析"),
        ("标准库.测试", "单元测试断言"),
    ];

    modules
        .into_iter()
        .map(|(module, detail)| CompletionItem {
            label: module.to_string(),
            kind: Some(CompletionItemKind::MODULE),
            detail: Some(detail.to_string()),
            documentation: None,
            deprecated: Some(false),
            preselect: Some(false),
            sort_text: Some(format!("module{}", module)),
            filter_text: Some(module.to_string()),
            insert_text: Some(module.to_string()),
            insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
            insert_text_mode: None,
            label_details: None,
            text_edit: None,
            additional_text_edits: None,
            command: None,
            commit_characters: None,
            data: None,
            tags: None,
        })
        .collect()
}

/// Get package completions
fn get_package_completions() -> Vec<CompletionItem> {
    let packages = vec![
        ("主程序", "main package"),
        ("库", "library package"),
        ("测试", "test package"),
        ("示例", "example package"),
    ];

    packages
        .into_iter()
        .map(|(package, detail)| CompletionItem {
            label: package.to_string(),
            kind: Some(CompletionItemKind::MODULE),
            detail: Some(detail.to_string()),
            documentation: None,
            deprecated: Some(false),
            preselect: Some(false),
            sort_text: Some(format!("pkg{}", package)),
            filter_text: Some(package.to_string()),
            insert_text: Some(package.to_string()),
            insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
            insert_text_mode: None,
            label_details: None,
            text_edit: None,
            additional_text_edits: None,
            command: None,
            commit_characters: None,
            data: None,
            tags: None,
        })
        .collect()
}

/// Get completions for symbols in scope
fn get_scope_completions(
    ast: &qi_compiler::parser::Program,
    uri: &str,
    position: Position,
    document_manager: &DocumentManager,
) -> Vec<CompletionItem> {
    let mut completions: Vec<CompletionItem> =
        local_names(&lines_in_scope(uri, position, document_manager))
            .iter()
            .map(|name| create_simple_completion(name, CompletionItemKind::VARIABLE, Some("变量")))
            .collect();

    // Extract top-level symbols
    for statement in &ast.statements {
        match statement {
            qi_compiler::parser::AstNode::VarDecl(var_decl)
                if !var_decl.name.starts_with("__内部_") =>
            {
                completions.push(CompletionItem {
                    label: var_decl.name.clone(),
                    kind: Some(CompletionItemKind::VARIABLE),
                    detail: var_decl
                        .type_annotation
                        .as_ref()
                        .map(|t| format!("变量: {}", format_type_annotation(t))),
                    documentation: None,
                    deprecated: Some(false),
                    preselect: Some(false),
                    sort_text: Some(format!("var{}", var_decl.name)),
                    filter_text: Some(var_decl.name.clone()),
                    insert_text: Some(var_decl.name.clone()),
                    insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
                    insert_text_mode: None,
                    label_details: None,
                    text_edit: None,
                    additional_text_edits: None,
                    command: None,
                    commit_characters: None,
                    data: None,
                    tags: None,
                });
            }
            qi_compiler::parser::AstNode::StructDecl(struct_decl)
                if !struct_decl.name.starts_with("__内部_") =>
            {
                completions.push(CompletionItem {
                    label: struct_decl.name.clone(),
                    kind: Some(CompletionItemKind::STRUCT),
                    detail: Some("结构体".to_string()),
                    documentation: None,
                    deprecated: Some(false),
                    preselect: Some(false),
                    sort_text: Some(format!("struct{}", struct_decl.name)),
                    filter_text: Some(struct_decl.name.clone()),
                    insert_text: Some(struct_decl.name.clone()),
                    insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
                    insert_text_mode: None,
                    label_details: None,
                    text_edit: None,
                    additional_text_edits: None,
                    command: None,
                    commit_characters: None,
                    data: None,
                    tags: None,
                });
            }
            qi_compiler::parser::AstNode::EnumDecl(enum_decl)
                if !enum_decl.name.starts_with("__内部_") =>
            {
                completions.push(CompletionItem {
                    label: enum_decl.name.clone(),
                    kind: Some(CompletionItemKind::ENUM),
                    detail: Some("枚举".to_string()),
                    documentation: None,
                    deprecated: Some(false),
                    preselect: Some(false),
                    sort_text: Some(format!("enum{}", enum_decl.name)),
                    filter_text: Some(enum_decl.name.clone()),
                    insert_text: Some(enum_decl.name.clone()),
                    insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
                    insert_text_mode: None,
                    label_details: None,
                    text_edit: None,
                    additional_text_edits: None,
                    command: None,
                    commit_characters: None,
                    data: None,
                    tags: None,
                });
            }
            qi_compiler::parser::AstNode::TypeAliasDecl(ta) if !ta.name.starts_with("__内部_") => {
                let detail = format!("类型别名 = {}", format_type_annotation(&ta.target));
                completions.push(create_simple_completion(
                    &ta.name,
                    CompletionItemKind::TYPE_PARAMETER,
                    Some(&detail),
                ));
            }
            _ => {}
        }
    }

    completions
}

/// Format type annotation for display
fn format_type_annotation(type_annotation: &qi_compiler::parser::TypeNode) -> String {
    crate::text::format_type_node(type_annotation)
}

/// Filter completions based on current context.
///
/// Kept around for callers that already have a ready item list — but the main
/// `handle_completion` path now goes straight through `get_context_completions`
/// which already picks the right set.
#[allow(dead_code)]
fn filter_completions_by_context(
    items: Vec<CompletionItem>,
    uri: &str,
    position: Position,
    document_manager: &DocumentManager,
) -> Vec<CompletionItem> {
    let before_cursor = crate::text::line_before_cursor(uri, position, document_manager);

    if before_cursor.ends_with('.') {
        // Field/method access context - only show appropriate items
        items
            .into_iter()
            .filter(|item| {
                matches!(
                    item.kind,
                    Some(
                        CompletionItemKind::METHOD
                            | CompletionItemKind::FIELD
                            | CompletionItemKind::PROPERTY
                    )
                )
            })
            .collect()
    } else if before_cursor.ends_with(':') {
        // Type annotation context
        items
            .into_iter()
            .filter(|item| {
                matches!(
                    item.kind,
                    Some(
                        CompletionItemKind::TYPE_PARAMETER
                            | CompletionItemKind::CLASS
                            | CompletionItemKind::INTERFACE
                    )
                )
            })
            .collect()
    } else {
        // General context - return all items
        items
    }
}

/// Create a simple completion item
fn create_simple_completion(
    label: &str,
    kind: CompletionItemKind,
    detail: Option<&str>,
) -> CompletionItem {
    CompletionItem {
        label: label.to_string(),
        kind: Some(kind),
        detail: detail.map(|s| s.to_string()),
        documentation: None,
        deprecated: Some(false),
        preselect: Some(false),
        sort_text: Some(label.to_string()),
        filter_text: Some(label.to_string()),
        insert_text: Some(label.to_string()),
        insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
        insert_text_mode: None,
        label_details: None,
        text_edit: None,
        additional_text_edits: None,
        command: None,
        commit_characters: None,
        data: None,
        tags: None,
    }
}

/// Create a snippet completion item
fn create_snippet_completion(
    label: &str,
    kind: CompletionItemKind,
    detail: Option<&str>,
    insert_text: &str,
) -> CompletionItem {
    CompletionItem {
        label: label.to_string(),
        kind: Some(kind),
        detail: detail.map(|s| s.to_string()),
        documentation: None,
        deprecated: Some(false),
        preselect: Some(false),
        sort_text: Some(label.to_string()),
        filter_text: Some(label.to_string()),
        insert_text: Some(insert_text.to_string()),
        insert_text_format: Some(InsertTextFormat::SNIPPET),
        insert_text_mode: Some(lsp_types::InsertTextMode::ADJUST_INDENTATION),
        label_details: None,
        text_edit: None,
        additional_text_edits: None,
        command: None,
        commit_characters: None,
        data: None,
        tags: None,
    }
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
    fn analyze_context_detects_type_annotation() {
        // Cursor right after `:` should request a type completion.
        // Use a string that already ends with `:` so we don't need cursor math.
        assert_eq!(
            analyze_completion_context(
                "变量 x:",
                "file:///t.qi",
                Position {
                    line: 0,
                    character: 0
                },
                &DocumentManager::new()
            ),
            CompletionContext::VariableDeclaration
        );
    }

    #[test]
    fn analyze_context_detects_dot_access() {
        let ctx = analyze_completion_context(
            "用户1.",
            "file:///t.qi",
            Position {
                line: 0,
                character: 0,
            },
            &DocumentManager::new(),
        );
        match ctx {
            CompletionContext::StructFieldAccess { struct_name } => {
                assert_eq!(struct_name, "用户1");
            }
            other => panic!("expected StructFieldAccess, got {:?}", other),
        }
    }

    #[test]
    fn analyze_context_detects_import_prefix() {
        let ctx = analyze_completion_context(
            "导入 标",
            "file:///t.qi",
            Position {
                line: 0,
                character: 0,
            },
            &DocumentManager::new(),
        );
        assert_eq!(ctx, CompletionContext::ImportStatement);
    }

    #[test]
    fn context_completions_no_panic_on_cjk_cursor() {
        // Regression: cursor placed inside CJK identifiers previously byte-sliced
        // and panicked in `before_cursor` extraction.
        let src = "包 主程序;\n变量 名字 = 1;\n函数 计算(参数: 整数) { }\n";
        let (dm, uri) = mgr_with(src);
        let ast = dm.get_document_ast(&uri).expect("parses");
        for line in 0..3u32 {
            for col in 0..30u32 {
                let _ = get_context_completions(
                    &ast,
                    &uri,
                    Position {
                        line,
                        character: col,
                    },
                    &dm,
                );
            }
        }
    }

    #[test]
    fn type_completion_picked_after_colon() {
        let src = "变量 x: \n";
        let (dm, uri) = mgr_with(src);
        let ast = dm.get_document_ast(&uri);
        // Without AST or with AST: ending in `:` should produce TYPE_PARAMETER items.
        let items = match ast {
            Some(ast) => get_context_completions(
                &ast,
                &uri,
                Position {
                    line: 0,
                    character: 7,
                },
                &dm,
            ),
            None => get_type_completions(),
        };
        assert!(items.iter().any(|i| i.label == "整数"));
        // Should NOT include keyword 函数 in pure type context.
        assert!(!items
            .iter()
            .any(|i| i.label == "函数" && i.kind == Some(CompletionItemKind::KEYWORD)));
    }

    /// 光标放在 `|` 处，走和真实请求一样的路，返回补全的名字
    fn complete(source: &str) -> Vec<String> {
        let at = source.find('|').expect("用 | 标出光标");
        let before = &source[..at];
        let position = Position {
            line: before.matches('\n').count() as u32,
            character: before.rsplit('\n').next().unwrap().chars().count() as u32,
        };
        let (dm, uri) = mgr_with(&source.replacen('|', "", 1));
        let ast = dm
            .get_document_ast(&uri)
            .or_else(|| dm.parse_without_line(&uri, position.line as usize))
            .expect("去掉正在打的那一行应该能解析");
        get_context_completions(&ast, &uri, position, &dm)
            .into_iter()
            .map(|item| item.label)
            .collect()
    }

    fn has(labels: &[String], name: &str) -> bool {
        labels.iter().any(|label| label == name)
    }

    const 宠物程序: &str = "包 主程序\n结构体 宠物 {\n    名字: 字符串,\n    年龄: 整数\n}\n函数 比(甲: 宠物, 几次: 整数) {\n    @\n}\n函数 入口() {\n    变量 小狗 = 新建 宠物 { 名字: \"旺财\", 年龄: 2 }\n    遍历 成绩 取 (键名, 分数) {\n    }\n    #\n}\n";

    fn 主(text: &str) -> Vec<String> {
        complete(&宠物程序.replace('@', "").replace('#', text))
    }

    #[test]
    fn partial_word_offers_keywords_functions_and_locals() {
        let labels = 主("小|");
        for name in ["打印行", "如果", "比", "小狗", "键名", "分数"] {
            assert!(has(&labels, name), "缺 {name}");
        }
        // 别的函数的参数不该出现
        assert!(!has(&labels, "几次"));
    }

    #[test]
    fn parameters_are_offered_inside_their_function() {
        let labels = complete(&宠物程序.replace('#', "").replace('@', "几|"));
        assert!(has(&labels, "几次") && !has(&labels, "小狗"));
    }

    #[test]
    fn fields_after_dot_and_possessive() {
        for text in ["小狗.|", "小狗.年|", "小狗的|", "打印行(小狗的年|)"] {
            assert_eq!(主(text), ["名字", "年龄"], "{text}");
        }
        assert_eq!(
            complete(&宠物程序.replace('#', "").replace('@', "甲的|")),
            ["名字", "年龄"]
        );
    }

    #[test]
    fn builtin_methods_after_text() {
        for text in ["\"你好\".|", "\"你好\".替|"] {
            assert!(has(&主(text), "替换"), "{text}");
        }
    }

    #[test]
    fn nothing_offered_while_naming() {
        assert!(主("变量 小|").is_empty());
        assert!(主("变量 |").is_empty());
    }

    #[test]
    fn v3_keywords_svo_methods_and_stdlib_completions_are_clean() {
        let kw_labels: Vec<String> = get_keyword_completions()
            .into_iter()
            .map(|c| c.label)
            .collect();
        for kw in [
            "遍历", "取", "只要", "循环", "选择", "默认", "类型", "自身", "成功", "失败", "有",
            "没有",
        ] {
            assert!(has(&kw_labels, kw), "missing v3 keyword `{kw}`");
        }
        for removed in ["对于", "当", "情况", "在"] {
            assert!(
                !has(&kw_labels, removed),
                "removed v2 keyword `{removed}` should not be offered"
            );
        }

        let svo = 主("\"你好\".|");
        for ok_m in ["归约", "开头是", "结尾是", "查找", "字节查找", "字符数组"] {
            assert!(has(&svo, ok_m), "missing v3 SVO method `{ok_m}`");
        }
        for removed_m in ["折叠", "前缀", "后缀", "第几字", "从字"] {
            assert!(
                !has(&svo, removed_m),
                "removed v2 SVO alias `{removed_m}` must not be offered"
            );
        }

        // Stdlib module dot completion (HTTP & 字符串) with `__内部_*` filtered out
        let http_labels =
            complete("包 主程序\n导入 标准库.HTTP 作为 网卡\n函数 入口() {\n    网卡.|\n}\n");
        for verb in ["GET", "POST", "PUT", "DELETE", "HEAD", "PATCH", "OPTIONS"] {
            assert!(has(&http_labels, verb), "HTTP completion missing `{verb}`");
        }
        assert!(
            !http_labels.iter().any(|l| l.starts_with("__内部_")),
            "__内部_* must be filtered from HTTP completions"
        );

        let str_labels =
            complete("包 主程序\n导入 标准库.字符串\n函数 入口() {\n    字符串.|\n}\n");
        for fn_name in ["从位置查找", "开头是", "结尾是"] {
            assert!(
                has(&str_labels, fn_name),
                "字符串 completion missing `{fn_name}`"
            );
        }
        assert!(
            !str_labels.iter().any(|l| l.starts_with("__内部_")),
            "__内部_* must be filtered from 字符串 completions"
        );
    }

    #[test]
    fn type_alias_offered_after_colon() {
        let labels = complete("包 主程序\n类型 用户号 = 整数\n函数 入口() {\n    变量 编: |\n}\n");
        assert!(
            has(&labels, "用户号"),
            "TypeAliasDecl `用户号` missing in {labels:?}"
        );
    }
}
