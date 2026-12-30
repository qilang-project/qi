//! `s = s + x` / `s = "${s}…"`: append to the string in place instead of rebuilding it.
//!
//! Lowered to `qi_string_append(old, add)`, which consumes the slot's reference to `old`.
//! The runtime extends the buffer when that reference is the only one and falls back to
//! concat + release otherwise, so sharing is never observable. Building a string in a loop
//! goes from quadratic to linear. Literals are appended without a call when they fit.
//!
//! The left operand is read after the appended operands are evaluated, so operands that
//! could reassign the target are rejected here and take the ordinary path.

use super::type_check::infer_expr_type;
use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{
    AstNode, BinaryOperator, FormatStringExpression, FormatStringPart, LiteralValue,
};
use inkwell::values::{BasicValue, BasicValueEnum, IntValue, PointerValue};
use inkwell::{AtomicOrdering, IntPredicate};

/// Size of the header before the content of a runtime string: magic, reference count, length.
const HEADER_SIZE: u64 = 24;
/// Longest string kept in a pooled slot (`POOL_MED_MAX_CAP` in the runtime's `qi_str.rs`).
const POOLED_MAX_LEN: u64 = 231;
/// Longer literals gain nothing from skipping the call.
const INLINE_MAX_LEN: usize = 64;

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
        let literal_len = match operands {
            [AstNode::LiteralExpr(l)] => match &l.value {
                LiteralValue::String(s) if s.len() <= INLINE_MAX_LEN => Some(s.len()),
                _ => None,
            },
            _ => None,
        };
        let new = match literal_len {
            Some(len) => self.emit_append_literal(old, add, len as u64)?,
            None => self.call_returning_ptr("qi_string_append", &[old.into(), add.into()])?,
        };
        self.builder
            .build_store(slot, new)
            .map_err(|e| e.to_string())?;
        if add_fresh {
            self.arc_release_str(add.into());
        }
        Ok((new.into(), QiType::String))
    }

    /// Appends a literal of `add_len` bytes: inline when `old` is a string owned only by us with
    /// room left in its size class (see `spare_room` in the runtime), otherwise by the runtime.
    fn emit_append_literal(
        &mut self,
        old: PointerValue<'ctx>,
        add: PointerValue<'ctx>,
        add_len: u64,
    ) -> Result<PointerValue<'ctx>, String> {
        let err = |e: inkwell::builder::BuilderError| e.to_string();
        let i64t = self.ctx.i64_type();
        let int = |n: u64| i64t.const_int(n, false);
        let function = self
            .builder
            .get_insert_block()
            .and_then(|b| b.get_parent())
            .ok_or("字符串追加不在函数体内")?;
        let block = |name| self.ctx.append_basic_block(function, name);
        let (header, owned, fits) = (block("app.header"), block("app.owned"), block("app.fits"));
        let (call, done) = (block("app.call"), block("app.done"));
        let offset = |base: PointerValue<'ctx>, by: IntValue<'ctx>, name: &str| unsafe {
            self.builder
                .build_gep(self.ctx.i8_type(), base, &[by], name)
                .map_err(err)
        };

        let is_null = self.builder.build_is_null(old, "app.null").map_err(err)?;
        self.builder
            .build_conditional_branch(is_null, call, header)
            .map_err(err)?;

        self.builder.position_at_end(header);
        let magic_ptr = offset(old, i64t.const_int(-24i64 as u64, true), "app.magic.p")?;
        let magic = self.builder.build_load(i64t, magic_ptr, "app.magic");
        let is_string = self
            .builder
            .build_int_compare(
                IntPredicate::EQ,
                magic.map_err(err)?.into_int_value(),
                int(super::expr::QI_STR_MAGIC),
                "app.isstr",
            )
            .map_err(err)?;
        self.builder
            .build_conditional_branch(is_string, owned, call)
            .map_err(err)?;

        self.builder.position_at_end(owned);
        let rc_ptr = offset(old, i64t.const_int(-16i64 as u64, true), "app.rc.p")?;
        let rc = self
            .builder
            .build_load(i64t, rc_ptr, "app.rc")
            .map_err(err)?;
        if let Some(load) = rc.as_instruction_value() {
            load.set_atomic_ordering(AtomicOrdering::Acquire)
                .map_err(|e| e.to_string())?;
            load.set_alignment(8).map_err(|e| e.to_string())?;
        }
        // Exactly 1: also rules out literals and strings with a weak reference
        let unique = self
            .builder
            .build_int_compare(IntPredicate::EQ, rc.into_int_value(), int(1), "app.uniq")
            .map_err(err)?;
        let len_ptr = offset(old, i64t.const_int(-8i64 as u64, true), "app.len.p")?;
        let len = self
            .builder
            .build_load(i64t, len_ptr, "app.len")
            .map_err(err)?
            .into_int_value();
        let unpooled = self
            .builder
            .build_int_compare(IntPredicate::UGT, len, int(POOLED_MAX_LEN), "app.big")
            .map_err(err)?;
        // size = header + len + NUL; classes are 2^(top bit of size-1, minus 3) apart
        let below = self
            .builder
            .build_int_add(len, int(HEADER_SIZE), "app.below")
            .map_err(err)?;
        let ctlz = inkwell::intrinsics::Intrinsic::find("llvm.ctlz")
            .and_then(|i| i.get_declaration(&self.module, &[i64t.into()]))
            .ok_or("找不到 llvm.ctlz")?;
        let not_zero = self.ctx.bool_type().const_int(1, false);
        let zeros = self
            .builder
            .build_call(ctlz, &[below.into(), not_zero.into()], "app.lz")
            .map_err(err)?
            .try_as_basic_value()
            .basic()
            .ok_or("llvm.ctlz 无返回值")?
            .into_int_value();
        // step - 1 = 2^(60 - zeros) - 1, written as a shift that is never out of range
        let mask = self
            .builder
            .build_right_shift(int((1 << 60) - 1), zeros, false, "app.mask")
            .map_err(err)?;
        // -(below + 1) == !below
        let inverted = self.builder.build_not(below, "app.inv").map_err(err)?;
        let room = self
            .builder
            .build_and(inverted, mask, "app.room")
            .map_err(err)?;
        let has_room = self
            .builder
            .build_int_compare(IntPredicate::UGE, room, int(add_len), "app.hasroom")
            .map_err(err)?;
        let ok = self
            .builder
            .build_and(unique, unpooled, "app.ok")
            .map_err(err)?;
        let ok = self
            .builder
            .build_and(ok, has_room, "app.ok")
            .map_err(err)?;
        self.builder
            .build_conditional_branch(ok, fits, call)
            .map_err(err)?;

        self.builder.position_at_end(fits);
        let end = offset(old, len, "app.end")?;
        // With its trailing NUL
        self.builder
            .build_memcpy(end, 1, add, 1, int(add_len + 1))
            .map_err(|e| e.to_string())?;
        let new_len = self
            .builder
            .build_int_add(len, int(add_len), "app.newlen")
            .map_err(err)?;
        self.builder.build_store(len_ptr, new_len).map_err(err)?;
        self.builder.build_unconditional_branch(done).map_err(err)?;

        self.builder.position_at_end(call);
        let rebuilt = self.call_returning_ptr("qi_string_append", &[old.into(), add.into()])?;
        let call_end = self.builder.get_insert_block().ok_or("缺少当前基本块")?;
        self.builder.build_unconditional_branch(done).map_err(err)?;

        self.builder.position_at_end(done);
        let result = self
            .builder
            .build_phi(
                self.ctx.ptr_type(inkwell::AddressSpace::default()),
                "app.new",
            )
            .map_err(err)?;
        result.add_incoming(&[(&old, fits), (&rebuilt, call_end)]);
        Ok(result.as_basic_value().into_pointer_value())
    }
}
