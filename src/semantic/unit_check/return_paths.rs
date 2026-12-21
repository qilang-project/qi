//! 返回路径分析：声明了非 `空` 返回类型的函数/方法，是否有路径走到函数体结尾
//! 却没有 `返回`。
//!
//! codegen 在函数落底时补一条「返回零值」（inkwell_gen/声明.rs），所以漏写
//! `返回` 的函数**编译通过、静默返回 0 / 空串 / 空指针**——
//! `函数 绝对值(x: 整数): 整数 { 如果 x < 0 { 返回 -x; } }` 对 5 返回 0。
//!
//! 判定是「语句序列是否必然离开」（终结）：
//! - `返回` / `抛出` 终结；
//! - `如果` 只有在 then 与 否则 都终结时终结（`否则如果` 链递归）；
//! - `匹配` / `选择` 所有分支都终结时终结（不要求穷尽 —— 宽容，与文档一致）；
//! - `当 真 {}`（及 AST 里的无条件循环）里没有指向它的 `跳出` → 永不落出，视为终结；
//! - `尝试`：try 体与全部 捕获 都终结，或 最终 块终结；
//! - 调用名为 `退出` 的函数（进程.退出 等）视为终结。
//!
//! 宁可漏报不可误报：拿不准的结构（闭包、异步块里的跳出等）一律往「终结」
//! 那边靠，只在能证明有路径落底时才报。

use super::UnitChecker;
use crate::lexer::Span;
use crate::parser::ast::*;
use crate::semantic::diag_render::format_type_display;
use crate::semantic::type_checker::TypeError;

impl UnitChecker {
    /// 声明了非 `空` 返回类型、却有路径走到结尾没 `返回` → 报错。
    /// codegen 会在落底处补「返回零值」，不拦就是静默返回 0。
    pub(super) fn check_missing_return(
        &mut self,
        kind: &str,
        name: &str,
        return_type: &Option<TypeNode>,
        body: &[AstNode],
        span: Span,
    ) {
        if name == "入口" || !requires_return(return_type) {
            return;
        }
        if !falls_off_end(body) {
            return;
        }
        let shown = return_type
            .as_ref()
            .map(format_type_display)
            .unwrap_or_default();
        self.report(TypeError::General {
            message: format!(
                "{} `{}` 声明返回 {}，但有路径走到结尾没有 `返回`",
                kind, name, shown
            ),
            span,
        });
    }
}

/// 函数体是否**有路径落到结尾**（= 需要报错的情形）。
fn falls_off_end(body: &[AstNode]) -> bool {
    !block_terminates(body)
}

/// 返回类型是否要求显式 `返回`：未声明 / `空` / `未来<空>` 不要求。
fn requires_return(return_type: &Option<TypeNode>) -> bool {
    match return_type {
        None => false,
        Some(t) => !is_void(t),
    }
}

fn is_void(t: &TypeNode) -> bool {
    match t {
        TypeNode::BasicType(BasicType::Void) => true,
        TypeNode::CustomType(name) => name == "空",
        TypeNode::FutureType(inner) => is_void(inner),
        _ => false,
    }
}

fn block_terminates(stmts: &[AstNode]) -> bool {
    stmts.iter().any(stmt_terminates)
}

/// Whether a statement block definitely terminates or jumps out of the current
/// block (including `跳出` / `继续` inside a loop), matching codegen's
/// `cur_block_terminated()` check in `emit_match`.
pub(super) fn block_terminates_or_jumps(stmts: &[AstNode]) -> bool {
    stmts.iter().any(stmt_terminates_or_jumps)
}

fn stmt_terminates_or_jumps(node: &AstNode) -> bool {
    match node {
        AstNode::ReturnStmt(_)
        | AstNode::ThrowStmt(_)
        | AstNode::BreakStmt(_)
        | AstNode::ContinueStmt(_) => true,
        AstNode::BlockStmt(b) => block_terminates_or_jumps(&b.statements),
        AstNode::IfStmt(s) => {
            block_terminates_or_jumps(&s.then_branch)
                && s.else_branch
                    .as_deref()
                    .is_some_and(stmt_terminates_or_jumps)
        }
        AstNode::LoopStmt(s) => !contains_break(&s.body),
        AstNode::WhileStmt(s) => is_always_true(&s.condition) && !contains_break(&s.body),
        AstNode::TryStmt(s) => {
            let finally_exits = s
                .finally_body
                .as_deref()
                .is_some_and(block_terminates_or_jumps);
            let try_exits = block_terminates_or_jumps(&s.try_body)
                && s.catch_clauses
                    .iter()
                    .all(|c| block_terminates_or_jumps(&c.body));
            finally_exits || try_exits
        }
        AstNode::ExprStmt(e) => stmt_terminates_or_jumps(&e.expression),
        AstNode::MatchExpr(m) => {
            !m.arms.is_empty()
                && m.arms
                    .iter()
                    .all(|arm| block_terminates_or_jumps(&arm.body))
        }
        AstNode::SelectExpr(s) => {
            let mut arms = s
                .cases
                .iter()
                .chain(s.default_case.iter())
                .chain(s.timeout_case.iter())
                .peekable();
            arms.peek().is_some() && arms.all(|c| block_terminates_or_jumps(&c.body))
        }
        AstNode::CallExpr(call) => is_exit_name(&call.callee),
        AstNode::MethodCallExpr(call) => is_exit_name(&call.method_name),
        _ => false,
    }
}

/// Whether a statement list contains a `返回` statement (outside nested closures/functions).
pub(super) fn block_contains_return(stmts: &[AstNode]) -> bool {
    stmts.iter().any(stmt_contains_return)
}

fn stmt_contains_return(node: &AstNode) -> bool {
    match node {
        AstNode::ReturnStmt(_) => true,
        AstNode::BlockStmt(b) => block_contains_return(&b.statements),
        AstNode::IfStmt(s) => {
            block_contains_return(&s.then_branch)
                || s.else_branch.as_deref().is_some_and(stmt_contains_return)
        }
        AstNode::WhileStmt(s) => block_contains_return(&s.body),
        AstNode::LoopStmt(s) => block_contains_return(&s.body),
        AstNode::ForStmt(s) => block_contains_return(&s.body),
        AstNode::TryStmt(s) => {
            block_contains_return(&s.try_body)
                || s.catch_clauses
                    .iter()
                    .any(|c| block_contains_return(&c.body))
                || s.finally_body.as_deref().is_some_and(block_contains_return)
        }
        AstNode::ExprStmt(e) => stmt_contains_return(&e.expression),
        AstNode::MatchExpr(m) => m.arms.iter().any(|arm| block_contains_return(&arm.body)),
        AstNode::SelectExpr(s) => s
            .cases
            .iter()
            .chain(s.default_case.iter())
            .chain(s.timeout_case.iter())
            .any(|c| block_contains_return(&c.body)),
        _ => false,
    }
}

fn stmt_terminates(node: &AstNode) -> bool {
    match node {
        AstNode::ReturnStmt(_) | AstNode::ThrowStmt(_) => true,
        AstNode::BlockStmt(b) => block_terminates(&b.statements),
        AstNode::IfStmt(s) => {
            block_terminates(&s.then_branch)
                && s.else_branch.as_deref().is_some_and(stmt_terminates)
        }
        AstNode::LoopStmt(s) => !contains_break(&s.body),
        AstNode::WhileStmt(s) => is_always_true(&s.condition) && !contains_break(&s.body),
        AstNode::TryStmt(s) => {
            let finally_exits = s.finally_body.as_deref().is_some_and(block_terminates);
            let try_exits = block_terminates(&s.try_body)
                && s.catch_clauses.iter().all(|c| block_terminates(&c.body));
            finally_exits || try_exits
        }
        AstNode::ExprStmt(e) => stmt_terminates(&e.expression),
        AstNode::MatchExpr(m) => {
            !m.arms.is_empty() && m.arms.iter().all(|arm| block_terminates(&arm.body))
        }
        AstNode::SelectExpr(s) => {
            let mut arms = s
                .cases
                .iter()
                .chain(s.default_case.iter())
                .chain(s.timeout_case.iter())
                .peekable();
            arms.peek().is_some() && arms.all(|c| block_terminates(&c.body))
        }
        AstNode::CallExpr(call) => is_exit_name(&call.callee),
        AstNode::MethodCallExpr(call) => is_exit_name(&call.method_name),
        _ => false,
    }
}

/// 进程.退出(码) 之类：调用后不回来。只按名字认 —— 认错（用户自己的
/// `退出` 方法其实会返回）只会少报，不会误报。
fn is_exit_name(name: &str) -> bool {
    matches!(name, "退出" | "exit")
}

fn is_always_true(cond: &AstNode) -> bool {
    match cond {
        AstNode::LiteralExpr(lit) => match &lit.value {
            LiteralValue::Bool(b) => *b,
            LiteralValue::Int(n) => *n != 0,
            _ => false,
        },
        _ => false,
    }
}

/// 循环体里有没有指向**这一层**循环的 `跳出`。嵌套循环里的跳出属于内层；
/// 闭包 / 异步块是另一个函数体，跳不出来。如果、匹配、选择、尝试、块
/// 里的跳出都指向这一层（codegen 只有循环会压 循环栈）。
fn contains_break(stmts: &[AstNode]) -> bool {
    stmts.iter().any(break_in)
}

fn break_in(node: &AstNode) -> bool {
    match node {
        AstNode::BreakStmt(_) => true,
        AstNode::BlockStmt(b) => contains_break(&b.statements),
        AstNode::IfStmt(s) => {
            contains_break(&s.then_branch) || s.else_branch.as_deref().is_some_and(break_in)
        }
        AstNode::TryStmt(s) => {
            contains_break(&s.try_body)
                || s.catch_clauses.iter().any(|c| contains_break(&c.body))
                || s.finally_body.as_deref().is_some_and(contains_break)
        }
        AstNode::ExprStmt(e) => break_in(&e.expression),
        AstNode::MatchExpr(m) => m.arms.iter().any(|arm| contains_break(&arm.body)),
        AstNode::SelectExpr(s) => s
            .cases
            .iter()
            .chain(s.default_case.iter())
            .chain(s.timeout_case.iter())
            .any(|c| contains_break(&c.body)),
        // 内层循环自己的跳出不算；闭包/异步块/嵌套函数是另一个函数体
        _ => false,
    }
}
