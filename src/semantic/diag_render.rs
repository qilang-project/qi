//! 类型检查诊断的人话渲染 —— `qi check` 面向用户的错误文案。
//!
//! 与 compile 路径的调试输出（`[类型检查] 报错: <debug>`，扫描脚本靠它聚合）
//! 严格分离：本模块只服务 `qi check` 的渲染，绝不改动 Debug 格式。

use crate::lexer::Span;
use crate::parser::ast::TypeNode;
use crate::semantic::type_checker::TypeError;

/// 类型的人话显示：`基础类型(整数)` 调试串 → 「整数」；容器/泛型递归展开。
pub fn format_type_display(t: &TypeNode) -> String {
    match t {
        TypeNode::BasicType(b) => b.qi_name().to_string(),
        TypeNode::CustomType(n) => n.clone(),
        TypeNode::ArrayType(a) => format!("数组<{}>", format_type_display(&a.element_type)),
        TypeNode::ListType(l) => format!("列表<{}>", format_type_display(&l.element_type)),
        TypeNode::SetType(s) => format!("集合<{}>", format_type_display(&s.element_type)),
        TypeNode::DictType(d) => format!(
            "字典<{}, {}>",
            format_type_display(&d.key_type),
            format_type_display(&d.value_type)
        ),
        TypeNode::ChannelType(c) => format!("通道<{}>", format_type_display(&c.element_type)),
        TypeNode::PointerType(p) => format!("指针<{}>", format_type_display(&p.target_type)),
        TypeNode::RefType(r) => format!("引用<{}>", format_type_display(&r.target_type)),
        TypeNode::FutureType(inner) => format!("未来<{}>", format_type_display(inner)),
        TypeNode::OptionType(o) => format!("选项<{}>", format_type_display(&o.inner_type)),
        TypeNode::ResultType(r) => {
            format!(
                "结果<{}, {}>",
                format_type_display(&r.ok_type),
                format_type_display(&r.err_type)
            )
        }
        TypeNode::GenericType(g) => format!(
            "{}<{}>",
            g.base_type,
            g.type_arguments
                .iter()
                .map(format_type_display)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        TypeNode::FnType(_) => "函数".to_string(),
        TypeNode::TupleType(elems) => format!(
            "({})",
            elems
                .iter()
                .map(format_type_display)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => format!("{:?}", other), // 兜底：未知节点仍可读
    }
}

impl TypeError {
    /// 统一取 span（各变体都带）。
    pub fn span(&self) -> Span {
        match self {
            TypeError::TypeMismatch { span, .. }
            | TypeError::UndefinedVariable { span, .. }
            | TypeError::InvalidOperation { span, .. }
            | TypeError::FunctionCallError { span, .. }
            | TypeError::General { span, .. } => *span,
        }
    }

    /// 覆写 span（模板串洞内错误：洞节点 span 是 (0,0)/洞内相对偏移，
    /// 统一改指外层模板串本体）。
    pub fn with_span(&mut self, s: Span) {
        match self {
            TypeError::TypeMismatch { span, .. }
            | TypeError::UndefinedVariable { span, .. }
            | TypeError::InvalidOperation { span, .. }
            | TypeError::FunctionCallError { span, .. }
            | TypeError::General { span, .. } => *span = s,
        }
    }

    /// 人话渲染（`qi check` 用）。
    ///
    /// TypeMismatch 约定：单元检查器在建错时把上下文写进 expected（如
    /// 「变量 `x` 声明为 整数」），把带「却是」的实际情况写进 actual（如
    /// 「初值却是 字符串」）——两段直接拼接成完整句子；不带该约定的旧式
    /// 错误退化为通用文案。
    pub fn render_human(&self) -> String {
        match self {
            TypeError::TypeMismatch {
                expected, actual, ..
            } => {
                if actual.contains("却是") {
                    format!("{}，{}", expected, actual)
                } else {
                    format!("类型不匹配: 期望 {}, 实际 {}", expected, actual)
                }
            }
            TypeError::UndefinedVariable { name, .. } => {
                format!("未定义的变量 `{}`", name)
            }
            TypeError::InvalidOperation {
                operation,
                type_name,
                ..
            } => format!("无效的操作: {} 对于类型 {}", operation, type_name),
            TypeError::FunctionCallError { message, .. } | TypeError::General { message, .. } => {
                message.clone()
            }
        }
    }
}

/// 编译路径（`qi run` / `qi compile`）面向用户的一条诊断：
///
/// ```text
/// 错误：e1.qi:3:15 类型不匹配：函数 '平方' 第 1 个参数期望 整数，实参却是 字符串
/// ```
///
/// 以前是 `[类型检查] 报错: TypeMismatch /绝对/路径/e1.qi:3:15 …`，后面再跟一句
/// 「代码生成错误: 类型检查失败 …误报是检查器的 bug，开 issue」—— 初学者读到的是
/// 「编译器坏了」，而这其实是他自己代码里的一个普通错误。
pub fn render_diagnostic_line(
    severity: &str,
    error: &TypeError,
    location: Option<(&str, &str)>,
) -> String {
    let mut text: String = error.render_human().chars().take(500).collect();
    // 「…却是…」那种 TypeMismatch 的文案本身没点明是类型问题，补个标签；
    // 旧式文案自带「类型不匹配: 期望 …」，别重复。
    if matches!(error, TypeError::TypeMismatch { actual, .. } if actual.contains("却是")) {
        text = format!("类型不匹配：{}", text);
    }
    let span = error.span();
    // span (0,0) = 该错误类还没接真实位置 → 只给文件名
    match location {
        Some((path, source)) if !(span.start == 0 && span.end == 0) => {
            let (line, column) = span_line_col(source, span);
            format!(
                "{}：{}:{}:{} {}",
                severity,
                display_path(path),
                line,
                column,
                text
            )
        }
        Some((path, _)) => format!("{}：{} {}", severity, display_path(path), text),
        None => format!("{}：{}", severity, text),
    }
}

/// 把 AST span 换算成**原文件**的行列。`HTML { … }` 在解析前会被改写成更长的调用，
/// span 是改写后文本的偏移，直接拿去数原文件的行会指到别处。
pub(crate) fn span_line_col(source: &str, span: Span) -> (usize, usize) {
    let offset = crate::parser::html::original_offset(source, span.start);
    crate::parser::span::offset_to_line_col(source, offset)
}

/// 在当前目录底下的文件显示相对路径（`e1.qi:3:15`），否则原样。
pub(crate) fn display_path(path: &str) -> String {
    let Ok(cwd) = std::env::current_dir() else {
        return path.to_string();
    };
    let absolute = std::path::Path::new(path);
    let absolute = absolute
        .canonicalize()
        .unwrap_or_else(|_| absolute.to_path_buf());
    let cwd = cwd.canonicalize().unwrap_or(cwd);
    // 在根目录下跑时剥掉前缀只会剩一个缺了开头 `/` 的怪路径
    if cwd.parent().is_none() {
        return path.to_string();
    }
    match absolute.strip_prefix(&cwd) {
        Ok(relative) if !relative.as_os_str().is_empty() => relative.display().to_string(),
        _ => path.to_string(),
    }
}

/// 误报逃生口的说明，整次编译只说一遍。
pub const FALSE_POSITIVE_HINT: &str =
    "（如果你确定代码没错、是检查器误判，可以先用 QI_TYPECHECK=warn 绕过，并把代码报给我们）";
