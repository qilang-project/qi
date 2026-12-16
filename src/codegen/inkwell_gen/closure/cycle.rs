//! 闭包自引用环静态检测（赋值点分析）—— 第 2 座山：把 ARC 引用环的最隐蔽口子焊死。
//!
//! 纯引用计数（ARC）无环收集器：`按钮.回调 = 闭包 { 按钮.响应() }` 这类
//! 「结构体持有闭包字段、闭包又强捕获该结构体」会让双方计数永不归零 → 永久泄漏。
//! 结构体/枚举/数组的静态环由 环检测.rs 处理；闭包环是它诚实标注的唯一缺口，
//! 本模块补上。
//!
//! ## 方案：精确赋值点分析（非保守近似）
//!
//! 只认一种**语法上 100% 确定成环**的形态：
//! ```text
//!   OBJ.字段 = 闭包 { …引用 OBJ… }
//! ```
//! 即赋值目标是 `标识符.字段`，右值是闭包字面量，且闭包体自由引用了同一个
//! 根变量 OBJ（`自身.回调 = 闭包 { 自身.做事() }` 是其经典特例，OBJ = 自身）。
//! 这条链是真环：OBJ 的字段强持有闭包，闭包又强捕获 OBJ。
//!
//! **为什么选精确赋值点分析而非「有函数值字段 + 存在捕获同类型闭包」的保守近似？**
//! 保守版会对「结构体有回调字段」这种极常见形态大面积误报，淹没真信号；
//! 赋值点分析直击 `self.callback = 闭包{self…}` 经典场景，误报率≈0
//! （闭包字面地写出了它捕获的那个持有者），代价是漏掉「闭包先存局部再赋值」
//! 这类间接形态（宁可少报精确的真环，也不误报——见文件末尾局限）。
//!
//! ## 编译期强制（焊死）
//!
//! 检出的**强**自引用环（未用 `弱` 打破）→ **编译错误**，要求改用
//! `闭包 [弱 OBJ] { … }` 弱捕获。已写 `弱 OBJ` 的：环已断，放行。
//! 这不受 QI_LINT 门控——它是确定性正确性错误、修复方式单一明确。

use crate::parser::ast::{AstNode, ClosureExpression, Program};
use std::collections::HashSet;

/// 一条闭包自引用环发现。
pub(in crate::codegen::inkwell_gen) struct ClosureCycleFinding {
    /// 被赋值的对象根变量名（也是闭包捕获的那个），如 `按钮` / `自身`。
    pub obj: String,
    /// 持有闭包的字段名，如 `回调`。
    pub field: String,
    /// 所在函数 / 方法名（诊断定位用）。
    pub pos: String,
    /// 是否已用 `弱` 打破（true = 弱捕获，环已断，不算真环 / 不报错）。
    pub already_weak: bool,
}

/// 扫全部模块，收集闭包自引用环发现（强 + 弱都收，调用方按 `已弱` 区分）。
pub(in crate::codegen::inkwell_gen) fn collect_closure_cycles(
    programs: &[Program],
) -> Vec<ClosureCycleFinding> {
    let mut found = Vec::new();
    for p in programs {
        for stmt in &p.statements {
            scan_top_decls(stmt, &mut found);
        }
    }
    found
}

/// 只返回**强**环（未弱化）的规范化描述串，供 doctor 静态段与编译期错误共用口径。
/// 形如 `按钮.回调 ↺ 闭包捕获 按钮`。
pub(in crate::codegen::inkwell_gen) fn collect_closure_strong_cycles(
    programs: &[Program],
) -> Vec<String> {
    let mut chain: Vec<String> = collect_closure_cycles(programs)
        .into_iter()
        .filter(|f| !f.already_weak)
        .map(|f| format!("{}.{} ↺ 闭包捕获 {}", f.obj, f.field, f.obj))
        .collect();
    chain.sort();
    chain.dedup();
    chain
}

// ───────────── 顶层声明分发 ─────────────

fn scan_top_decls(node: &AstNode, found: &mut Vec<ClosureCycleFinding>) {
    match node {
        AstNode::FnDecl(f) => scan_body(&f.body, &f.name, found),
        AstNode::MethodDecl(m) => scan_body(
            &m.body,
            &method_location(&m.receiver_type, &m.method_name),
            found,
        ),
        AstNode::StructDecl(s) => {
            for m in &s.methods {
                scan_body(&m.body, &method_location(&s.name, &m.method_name), found);
            }
        }
        AstNode::ImplBlock(b) => {
            for m in &b.methods {
                scan_body(
                    &m.body,
                    &method_location(&m.receiver_type, &m.method_name),
                    found,
                );
            }
        }
        AstNode::ExportFn(ef) => scan_top_decls(&ef.decl, found),
        _ => {}
    }
}

fn method_location(ty: &str, method: &str) -> String {
    format!("{}.{}", ty, method)
}

fn scan_body(body: &[AstNode], pos: &str, found: &mut Vec<ClosureCycleFinding>) {
    for s in body {
        scan_node(s, pos, found);
    }
}

// ───────────── 递归找赋值点 ─────────────

/// 递归遍历任意节点：命中 `OBJ.字段 = 闭包{…}` 就判环，其余下钻子节点。
fn scan_node(node: &AstNode, pos: &str, found: &mut Vec<ClosureCycleFinding>) {
    if let AstNode::AssignExpr(a) = node {
        if let (AstNode::FieldAccessExpr(fa), AstNode::ClosureExpr(c)) =
            (a.target.as_ref(), a.value.as_ref())
        {
            if let AstNode::IdentExpr(root) = fa.object.as_ref() {
                if closure_ref_name(c, &root.name) {
                    found.push(ClosureCycleFinding {
                        obj: root.name.clone(),
                        field: fa.field.clone(),
                        pos: pos.to_string(),
                        already_weak: c.weak_captures.iter().any(|n| n == &root.name),
                    });
                }
            }
        }
    }
    for child in child_nodes(node) {
        scan_node(child, pos, found);
    }
}

// ───────────── 闭包体是否自由引用某名字 ─────────────

/// 闭包体是否自由引用变量 `name`（受闭包自身参数 + 顶层局部声明屏蔽）。
fn closure_ref_name(c: &ClosureExpression, name: &str) -> bool {
    let mut masked: HashSet<String> = c.parameters.iter().map(|p| p.name.clone()).collect();
    for s in &c.body {
        if let AstNode::VarDecl(vd) = s {
            masked.insert(vd.name.clone());
        }
    }
    if masked.contains(name) {
        return false;
    }
    let mut hit = false;
    for s in &c.body {
        find_ref(s, name, &masked, &mut hit);
        if hit {
            break;
        }
    }
    hit
}

/// 递归查 `name` 是否作为标识符 / 字段接收者 / 方法接收者 / fat-call callee 出现。
/// 遇嵌套闭包：把其参数并入屏蔽后继续下钻（外层名穿透嵌套闭包仍算引用）。
fn find_ref(node: &AstNode, name: &str, masked: &HashSet<String>, hit: &mut bool) {
    if *hit {
        return;
    }
    match node {
        AstNode::IdentExpr(id) => {
            if id.name == name && !masked.contains(&id.name) {
                *hit = true;
            }
        }
        // fat 调用：callee 是被捕获的函数值变量（`回调()` 里 回调 == name）
        AstNode::CallExpr(call) => {
            if call.callee == name && !masked.contains(&call.callee) {
                *hit = true;
                return;
            }
            for a in &call.arguments {
                find_ref(a, name, masked, hit);
            }
        }
        AstNode::ClosureExpr(c) => {
            let mut inner_masked = masked.clone();
            for p in &c.parameters {
                inner_masked.insert(p.name.clone());
            }
            for s in &c.body {
                find_ref(s, name, &inner_masked, hit);
            }
        }
        _ => {
            for child in child_nodes(node) {
                find_ref(child, name, masked, hit);
            }
        }
    }
}

// ───────────── 通用子节点枚举 ─────────────

/// 返回一个节点的所有子表达式 / 子语句（用于两趟递归）。
/// 覆盖常见语句/表达式；漏掉的冷门形态只会漏报（宁可少报，不误报/不崩）。
pub(in crate::codegen::inkwell_gen) fn child_nodes(node: &AstNode) -> Vec<&AstNode> {
    let mut v: Vec<&AstNode> = Vec::new();
    match node {
        AstNode::VarDecl(vd) => {
            if let Some(init) = &vd.initializer {
                v.push(init);
            }
        }
        AstNode::IfStmt(i) => {
            v.push(&i.condition);
            v.extend(i.then_branch.iter());
            if let Some(e) = &i.else_branch {
                v.push(e);
            }
        }
        AstNode::LoopStmt(l) => v.extend(l.body.iter()),
        AstNode::WhileStmt(w) => {
            v.push(&w.condition);
            v.extend(w.body.iter());
        }
        AstNode::ForStmt(f) => {
            v.push(&f.range);
            v.extend(f.body.iter());
        }
        AstNode::ReturnStmt(r) => {
            if let Some(x) = &r.value {
                v.push(x);
            }
        }
        AstNode::ExprStmt(e) => v.push(&e.expression),
        AstNode::BlockStmt(b) => v.extend(b.statements.iter()),
        AstNode::TryStmt(t) => {
            v.extend(t.try_body.iter());
            for c in &t.catch_clauses {
                v.extend(c.body.iter());
            }
            if let Some(fb) = &t.finally_body {
                v.extend(fb.iter());
            }
        }
        AstNode::ThrowStmt(t) => v.push(&t.expression),
        AstNode::BinaryExpr(b) => {
            v.push(&b.left);
            v.push(&b.right);
        }
        AstNode::UnaryExpr(u) => v.push(&u.operand),
        AstNode::CastExpr(t) => v.push(&t.expression),
        AstNode::CallExpr(c) => v.extend(c.arguments.iter()),
        AstNode::AwaitExpr(a) => v.push(&a.expression),
        AstNode::SpawnExpr(g) => v.push(&g.expression),
        AstNode::AssignExpr(a) => {
            v.push(&a.target);
            v.push(&a.value);
        }
        AstNode::IndexExpr(a) => {
            v.push(&a.array);
            v.push(&a.index);
        }
        AstNode::ArrayLiteralExpr(a) => v.extend(a.elements.iter()),
        AstNode::RangeExpr(r) => {
            v.push(&r.start);
            v.push(&r.end);
        }
        AstNode::StringConcatExpr(s) => {
            v.push(&s.left);
            v.push(&s.right);
        }
        AstNode::StructInitExpr(s) => {
            for f in &s.fields {
                v.push(&f.value);
            }
        }
        AstNode::FieldAccessExpr(f) => v.push(&f.object),
        AstNode::MethodCallExpr(m) => {
            v.push(&m.object);
            v.extend(m.arguments.iter());
        }
        AstNode::ChannelSendExpr(c) => {
            v.push(&c.channel);
            v.push(&c.value);
        }
        AstNode::ChannelRecvExpr(c) => v.push(&c.channel),
        AstNode::AddrOfExpr(a) => v.push(&a.expression),
        AstNode::DerefExpr(d) => v.push(&d.expression),
        AstNode::ClosureExpr(c) => v.extend(c.body.iter()),
        AstNode::MatchExpr(m) => {
            v.push(&m.value);
            for arm in &m.arms {
                if let Some(g) = &arm.guard {
                    v.push(g);
                }
                v.extend(arm.body.iter());
            }
        }
        _ => {}
    }
    v
}
