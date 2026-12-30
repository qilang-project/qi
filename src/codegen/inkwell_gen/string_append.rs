//! `s = s + x` / `s = "${s}…"`: append to the string in place instead of rebuilding it.
//!
//! Lowered to `qi_string_append(old, add)`, which consumes the slot's reference to `old`.
//! The runtime extends the buffer when that reference is the only one and falls back to
//! concat + release otherwise, so sharing is never observable. Building a string in a loop
//! goes from quadratic to linear.
//!
//! The left operand is read after the appended operands are evaluated, so operands that
//! could reassign the target are rejected here and take the ordinary path.

use super::type_check::infer_expr_type;
use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{AstNode, BinaryOperator, FormatStringExpression, FormatStringPart};
use inkwell::values::{BasicValueEnum, PointerValue};

/// Splits `target + a + b` into `[a, b]`, or `"${target}…"` into its remaining parts.
/// Returns `None` when the value does not start with the target.
fn split_append(value: &AstNode, is_target: &dyn Fn(&AstNode) -> bool) -> Option<Vec<AstNode>> {
    let (left, right) = match value {
        AstNode::BinaryExpr(b) if b.operator == BinaryOperator::Add => (&b.left, &b.right),
        AstNode::StringConcatExpr(c) => (&c.left, &c.right),
        AstNode::FormatStringExpr(fs) => {
            let (first, rest) = fs.parts.split_first()?;
            return match first {
                FormatStringPart::Expr { expr, .. } if !rest.is_empty() && is_target(expr) => {
                    Some(vec![AstNode::FormatStringExpr(FormatStringExpression {
                        parts: rest.to_vec(),
                        span: fs.span,
                    })])
                }
                _ => None,
            };
        }
        _ => return None,
    };
    if is_target(left) {
        return Some(vec![right.as_ref().clone()]);
    }
    let mut operands = split_append(left, is_target)?;
    operands.push(right.as_ref().clone());
    Some(operands)
}

/// Whether evaluating `node` cannot reassign the target. Anything that may contain
/// statements is rejected. `calls` allows calls, which cannot reach a local slot.
fn cannot_reassign(node: &AstNode, calls: bool) -> bool {
    match node {
        AstNode::LiteralExpr(_) | AstNode::IdentExpr(_) => true,
        AstNode::BinaryExpr(b) => {
            cannot_reassign(&b.left, calls) && cannot_reassign(&b.right, calls)
        }
        AstNode::StringConcatExpr(c) => {
            cannot_reassign(&c.left, calls) && cannot_reassign(&c.right, calls)
        }
        AstNode::UnaryExpr(u) => cannot_reassign(&u.operand, calls),
        AstNode::CastExpr(c) => cannot_reassign(&c.expression, calls),
        AstNode::FieldAccessExpr(f) => cannot_reassign(&f.object, calls),
        AstNode::IndexExpr(i) => {
            cannot_reassign(&i.array, calls) && cannot_reassign(&i.index, calls)
        }
        AstNode::FormatStringExpr(fs) => fs.parts.iter().all(|p| match p {
            FormatStringPart::Text(_) => true,
            FormatStringPart::Expr { expr, .. } => cannot_reassign(expr, calls),
        }),
        AstNode::CallExpr(c) => calls && c.arguments.iter().all(|a| cannot_reassign(a, calls)),
        AstNode::MethodCallExpr(m) => {
            calls
                && cannot_reassign(&m.object, calls)
                && m.arguments.iter().all(|a| cannot_reassign(a, calls))
        }
        _ => false,
    }
}

impl<'ctx> CodegenBackend<'ctx> {
    /// `name = name + …` on a string variable. `None`: not that shape, use the ordinary path.
    pub(super) fn try_append_to_variable(
        &mut self,
        name: &str,
        value: &AstNode,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        let (slot, t, local) = if let Some((p, t)) = self.var_table.get(name) {
            (*p, *t, true)
        } else if let Some((g, t)) = self.global_vars.get(name) {
            (g.as_pointer_value(), *t, false)
        } else {
            return Ok(None);
        };
        // A borrowed slot does not own a reference that could be consumed
        if !self.arc_enabled() || t != QiType::String || self.weak_locals.contains(name) {
            return Ok(None);
        }
        let is_target = |n: &AstNode| matches!(n, AstNode::IdentExpr(id) if id.name == name);
        let Some(operands) = split_append(value, &is_target) else {
            return Ok(None);
        };
        if !operands.iter().all(|o| cannot_reassign(o, local)) {
            return Ok(None);
        }
        self.emit_append(slot, &operands).map(Some)
    }

    /// `object.field = object.field + …` where `object` is a variable.
    pub(super) fn try_append_to_field(
        &mut self,
        object: &AstNode,
        field: &str,
        value: &AstNode,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        let AstNode::IdentExpr(base) = object else {
            return Ok(None);
        };
        if !self.arc_enabled() || !self.var_table.contains_key(&base.name) {
            return Ok(None);
        }
        let same_field = |n: &AstNode| {
            matches!(n, AstNode::FieldAccessExpr(f) if f.field == field
                && matches!(f.object.as_ref(), AstNode::IdentExpr(id) if id.name == base.name))
        };
        let is_target = |n: &AstNode| match n {
            // 中文属格: `自身的缓冲` is a single identifier
            AstNode::IdentExpr(id)
                if !self.var_table.contains_key(&id.name)
                    && !self.global_vars.contains_key(&id.name) =>
            {
                self.symbol
                    .resolve_possessive_chain(&id.name, id.span)
                    .is_some_and(|(n, _)| same_field(&n))
            }
            _ => same_field(n),
        };
        let Some(operands) = split_append(value, &is_target) else {
            return Ok(None);
        };
        if !operands.iter().all(|o| cannot_reassign(o, false)) {
            return Ok(None);
        }
        let Some(idx) = infer_expr_type(object, &self.symbol).struct_index() else {
            return Ok(None);
        };
        let Some((fidx, weak)) = self.symbol.struct_info(idx).and_then(|s| {
            let (i, t) = s.lookup_field(field)?;
            let weak = s.field_weak.get(i as usize).copied().unwrap_or(false);
            (t == QiType::String).then_some((i, weak))
        }) else {
            return Ok(None);
        };
        if weak {
            return Ok(None);
        }
        let (ptr, _) = self.eval_struct_ptr(object)?;
        let st = self.get_struct_llvm(idx)?;
        let slot = self.field_ptr(ptr, st, fidx, field)?;
        self.emit_append(slot, &operands).map(Some)
    }

    /// Evaluates every operand first (they may read the target), then appends them in order.
    fn emit_append(
        &mut self,
        slot: PointerValue<'ctx>,
        operands: &[AstNode],
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let mut parts: Vec<(PointerValue<'ctx>, bool)> = Vec::with_capacity(operands.len());
        for operand in operands {
            parts.push(self.emit_concat_operand(operand)?);
        }
        // With several operands a later one may alias the target (`s = s + a + s`), which the
        // first append would change under it: join them into one string beforehand.
        let (mut add, mut add_fresh) = parts[0];
        for (next, next_fresh) in parts.drain(..).skip(1) {
            add = self
                .concat_strings_with_release(add, add_fresh, next, next_fresh)?
                .into_pointer_value();
            add_fresh = true;
        }
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let old = self
            .builder
            .build_load(ptrt, slot, "app.old")
            .map_err(|e| e.to_string())?
            .into_pointer_value();
        let new = self.call_returning_ptr("qi_string_append", &[old.into(), add.into()])?;
        self.builder
            .build_store(slot, new)
            .map_err(|e| e.to_string())?;
        if add_fresh {
            self.arc_release_str(add.into());
        }
        Ok((new.into(), QiType::String))
    }
}
