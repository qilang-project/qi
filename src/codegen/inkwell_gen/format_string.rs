//! 字符串插值 `"…${表达式}…"`（格式字符串）与 `填充模板` 的代码生成。
//!
//! 以前脱糖成左结合 `+` 链：每个 `+` 调一次 qi_runtime_string_concat（分配一次），
//! 每个数值洞先 int/float_to_string（再分配一次），N 段插值要 2N-1 次分配。
//! `"key${i}"` 三对 malloc+free，而 C/Rust 一次。
//!
//! 现在降成**一次** `qi_string_format_parts(段数组, 段数)`：
//!   - 段数组在函数 entry 块 alloca（`[2N x i64]`，与运行时的 `[N x {kind, value}]`
//!     同布局），循环里不吃栈；
//!   - 字面段 → kind 0 + 不朽常量指针；字符串洞 → kind 0 + 指针；
//!     整数/布尔/未知 → kind 1 + i64（零扩展）；浮点 → kind 2 + f64 位模式。
//!     数值洞不再先转串，运行时直接格式化进结果缓冲；
//!   - 结果是 rc=1 的新串（总长 0 时是不朽空串，free 为 no-op）—— 与 所有权.rs
//!     「含洞的格式字符串 → OWNED」的判定一致；
//!   - 字符串洞里「本次新建」的临时串（判定与 `生成拼接操作数` 同一口径）在调用
//!     返回后释放：运行时已把字节拷进结果，释放安全。
//!
//! 所有洞先求值成 SSA 值，最后才写段数组并调用 —— 洞里再嵌插值（各自有自己的
//! 段数组）或挂起点（协程帧自动溢出）都不会踩到这里的数组。

use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{AstNode, FormatStringExpression, FormatStringPart, LiteralValue};
use inkwell::values::{BasicValueEnum, IntValue, PointerValue};

/// 与 qi-runtime `str_format::FMT_PART_*` 一一对应
const PART_STR: u64 = 0;
const PART_INT: u64 = 1;
const PART_FLOAT: u64 = 2;
/// 字符段：值是 Unicode 码点，运行时编码成 UTF-8（见 char_display.rs）
const PART_CHAR: u64 = 3;
/// 已知合法 UTF-8 且无内部 NUL 的 RC 字符串（ptr-8 存精确字节长度，运行时免 strlen / UTF-8 复检）
const PART_RC_STR: u64 = 4;

/// 插值的一段：字面文本或洞里的表达式。
pub(super) enum InterpPart<'a> {
    Text(&'a str),
    Expr(Box<AstNode>),
}

fn string_literal(s: &str) -> AstNode {
    AstNode::LiteralExpr(crate::parser::ast::LiteralExpression {
        value: LiteralValue::String(s.to_string()),
        span: Default::default(),
    })
}

impl<'ctx> CodegenBackend<'ctx> {
    /// `f"文本{表达式}更多{另一个}"` / `"文本${表达式}"` 格式字符串。
    pub(super) fn gen_format_string(
        &mut self,
        fs: &FormatStringExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        // parse_format_string 解析失败的洞会退回「名字是洞原文」的裸标识符 ——
        // 名字含非标识符字符（调用/运算/索引…）时用 LALRPOP 的 pub Expr 入口重解析，
        // 解析不了就在这里报「不是合法表达式」。
        // 数字打头的也不是名字（`${0x1_0000_0000_0000_0000}` 这种超界字面量），
        // 不重解析就会报一句离谱的「未声明的变量」。
        let needs_reparse = |name: &str| {
            name.chars().any(|c| !c.is_alphanumeric() && c != '_')
                || name.chars().next().is_some_and(|c| c.is_ascii_digit())
        };
        let mut parts: Vec<InterpPart> = Vec::with_capacity(fs.parts.len());
        for p in fs.parts.iter() {
            parts.push(match p {
                FormatStringPart::Text(t) => InterpPart::Text(t),
                FormatStringPart::Expr { expr, .. } => match &**expr {
                    AstNode::IdentExpr(id) if needs_reparse(&id.name) => {
                        InterpPart::Expr(Box::new(
                            crate::parser::cached_expr_parser()
                                .parse(&id.name)
                                .map_err(|e| {
                                    format!(
                                        "格式字符串插值 `{{{}}}` 不是合法表达式: {:?}",
                                        id.name, e
                                    )
                                })?,
                        ))
                    }
                    other => InterpPart::Expr(Box::new(other.clone())),
                },
            });
        }
        self.gen_interpolation(&parts)
    }

    /// 段序列 → 字符串。没有洞 → 各字面段合成一个不朽字面量（BORROWED）；
    /// 有洞 → 一次 qi_string_format_parts（OWNED 新串）。
    pub(super) fn gen_interpolation(
        &mut self,
        parts: &[InterpPart],
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        if !parts.iter().any(|p| matches!(p, InterpPart::Expr(_))) {
            let text: String = parts
                .iter()
                .map(|p| match p {
                    InterpPart::Text(t) => *t,
                    InterpPart::Expr(_) => "",
                })
                .collect();
            return self
                .emit_expr(&string_literal(&text))?
                .ok_or_else(|| "格式字符串：字面量无值".to_string());
        }

        let i64t = self.ctx.i64_type();
        // 1) 逐段求值成 (kind, i64 值)，记下要在调用后释放的新建临时串
        let mut slots: Vec<(u64, IntValue<'ctx>)> = Vec::with_capacity(parts.len());
        let mut temps: Vec<PointerValue<'ctx>> = Vec::new();
        for part in parts {
            match part {
                InterpPart::Text(t) => {
                    if t.is_empty() {
                        continue;
                    }
                    let p = self.emit_immortal_string(t, "qi.str")?;
                    // 编译器发射的不朽字面量天然是合法 UTF-8 且在 ptr-8 存有字节长度；
                    // 仅当不含内部 NUL 时走 PART_RC_STR 零扫描快路径。
                    let kind = if t.as_bytes().contains(&0) {
                        PART_STR
                    } else {
                        PART_RC_STR
                    };
                    slots.push((kind, self.ptr_as_i64(p)?));
                }
                InterpPart::Expr(node) => {
                    let (kind, value, temp) = self.gen_interp_hole(node)?;
                    slots.push((kind, value));
                    temps.extend(temp);
                }
            }
        }

        // 2) entry 块里的段数组：[2N x i64]，偶数位 kind、奇数位值
        let n = slots.len() as u32;
        let array_type = i64t.array_type(2 * n);
        let array = self.entry_block_alloca(array_type.into(), "fmt.parts")?;
        for (i, (kind, value)) in slots.iter().enumerate() {
            let kind_slot = self.i64_slot(array, array_type, 2 * i as u64)?;
            self.builder
                .build_store(kind_slot, i64t.const_int(*kind, false))
                .map_err(|e| e.to_string())?;
            let value_slot = self.i64_slot(array, array_type, 2 * i as u64 + 1)?;
            self.builder
                .build_store(value_slot, *value)
                .map_err(|e| e.to_string())?;
        }

        // 3) 一次分配拼完；随后释放本次新建的字符串临时值
        let result = self.call_returning_ptr(
            "qi_string_format_parts",
            &[array.into(), i64t.const_int(n as u64, false).into()],
        )?;
        if !temps.is_empty() {
            let free = self
                .module
                .get_function("qi_string_free")
                .ok_or_else(|| "运行时函数未声明: qi_string_free".to_string())?;
            for t in temps {
                self.builder
                    .build_call(free, &[t.into()], "")
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok((result.into(), QiType::String))
    }

    /// 一个洞 → (kind, 值, 调用后要释放的临时串)。
    ///
    /// 「新建临时」的判定与 `生成拼接操作数` 完全同口径：ARC 开时用统一所有权判定
    /// （OWNED 即可在消费后释放），关时用老的结构启发式。数值洞不再产生临时串。
    fn gen_interp_hole(
        &mut self,
        node: &AstNode,
    ) -> Result<(u64, IntValue<'ctx>, Option<PointerValue<'ctx>>), String> {
        let is_char = self.is_char_expr(node);
        let owned = if self.arc_enabled() {
            self.expr_owns_str(node)
        } else {
            super::expr::is_fresh_string_expr(node)
        };
        let (v, t) = self
            .emit_expr(node)?
            .ok_or_else(|| "字符串插值的洞无值".to_string())?;
        match t {
            QiType::String => {
                let p = v.into_pointer_value();
                Ok((PART_STR, self.ptr_as_i64(p)?, owned.then_some(p)))
            }
            QiType::Int | QiType::Bool | QiType::Unknown => {
                if !v.is_int_value() {
                    return Err("字符串插值：洞的值类型无法确定，无法转成字符串".to_string());
                }
                let iv = self.widen_int_to_i64(v.into_int_value())?;
                Ok((if is_char { PART_CHAR } else { PART_INT }, iv, None))
            }
            QiType::Float => {
                let bits = self
                    .builder
                    .build_bit_cast(v.into_float_value(), self.ctx.i64_type(), "f2bits")
                    .map_err(|e| e.to_string())?
                    .into_int_value();
                Ok((PART_FLOAT, bits, None))
            }
            // 结构体 / 数组 / 函数值 / 空 … 报与 `+` 拼接同样的错
            _ => {
                self.emit_as_string_legacy(node, v, t)?;
                Err("字符串插值：不支持的洞类型".to_string())
            }
        }
    }

    /// 码点 → 新建的单字符串（rc=1，调用方负责释放）。打印 / `+` 拼接字符时用。
    pub(super) fn char_to_string(
        &mut self,
        code: IntValue<'ctx>,
    ) -> Result<PointerValue<'ctx>, String> {
        let i64t = self.ctx.i64_type();
        let code = self.widen_int_to_i64(code)?;
        let array_type = i64t.array_type(2);
        let array = self.entry_block_alloca(array_type.into(), "char.part")?;
        let kind_slot = self.i64_slot(array, array_type, 0)?;
        self.builder
            .build_store(kind_slot, i64t.const_int(PART_CHAR, false))
            .map_err(|e| e.to_string())?;
        let value_slot = self.i64_slot(array, array_type, 1)?;
        self.builder
            .build_store(value_slot, code)
            .map_err(|e| e.to_string())?;
        self.call_returning_ptr(
            "qi_string_format_parts",
            &[array.into(), i64t.const_int(1, false).into()],
        )
    }

    fn ptr_as_i64(&mut self, p: PointerValue<'ctx>) -> Result<IntValue<'ctx>, String> {
        self.builder
            .build_ptr_to_int(p, self.ctx.i64_type(), "p2i")
            .map_err(|e| e.to_string())
    }

    fn i64_slot(
        &mut self,
        array: PointerValue<'ctx>,
        array_type: inkwell::types::ArrayType<'ctx>,
        index: u64,
    ) -> Result<PointerValue<'ctx>, String> {
        let i64t = self.ctx.i64_type();
        unsafe {
            self.builder
                .build_in_bounds_gep(
                    array_type,
                    array,
                    &[i64t.const_zero(), i64t.const_int(index, false)],
                    "fmt.slot",
                )
                .map_err(|e| e.to_string())
        }
    }
}
