//! 语言级泛型 `字典<K, V>` 降级 —— 构造、下标读写、`.长度` 与内建方法。
//!
//! 底层委托 `qi-runtime` 的 `dict_ffi`（`QI_DICT_MAGIC` RC 对象）：
//! - 键支持 `字符串`（UTF-8 内容哈希）与 64 位标量（`整数`/`浮点数`/`布尔`/`枚举`）。
//! - 值支持任意 Qi 类型（标量、字符串、数组、结构体、装箱枚举、函数值、嵌套字典）。
//! - ARC 开启时向 `qi_dict_new` 传入与值类型匹配的类型化释放函数指针 `val_dtor`
//!   （如 `qi_string_free` / `qi.release.s<i>` / `qi.release.arr.*` / `qi_dict_release`），
//!   覆写、删除、清空、引用归零均自动级联释放，零泄漏。

use super::type_check::infer_expr_type;
use super::types::{ElemType, QiType};
use super::CodegenBackend;
use crate::parser::ast::{AstNode, DictCreateExpression};
use inkwell::values::{BasicValueEnum, IntValue, PointerValue};
use inkwell::{AddressSpace, IntPredicate};

impl<'ctx> CodegenBackend<'ctx> {
    /// `新建 字典<K, V>()` / `新建 字典<K, V> {}` / `新建 字典<K, V> { k => v, ... }`
    pub(super) fn emit_dict_create(
        &mut self,
        cre: &DictCreateExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let k_ty = self.symbol.resolve_type(&cre.key_type);
        let v_ty = self.symbol.resolve_type(&cre.value_type);
        validate_dict_key_type(k_ty)?;

        let k_elem = ElemType::from_scalar(k_ty);
        let v_elem = ElemType::from_scalar(v_ty);
        let dict_ty = QiType::dict_type(k_elem, v_elem);

        let i64t = self.ctx.i64_type();
        let key_is_str = i64t.const_int(u64::from(k_ty == QiType::String), false);
        let val_rc = self.arc_enabled() && super::ownership::is_rc_type(v_ty);
        let val_is_rc = i64t.const_int(u64::from(val_rc), false);
        let val_dtor = if val_rc {
            self.rc_release_fn_ptr(v_ty)
        } else {
            self.ctx.ptr_type(AddressSpace::default()).const_null()
        };

        let f_new = self
            .module
            .get_function("qi_dict_new")
            .ok_or_else(|| "运行时函数未声明: qi_dict_new".to_string())?;
        let ptr = self
            .builder
            .build_call(
                f_new,
                &[key_is_str.into(), val_is_rc.into(), val_dtor.into()],
                "dict",
            )
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "qi_dict_new 未返回".to_string())?
            .into_pointer_value();

        for (k_node, v_node) in &cre.entries {
            self.dict_insert_entry(ptr, k_elem, v_elem, k_node, v_node)?;
        }

        Ok((ptr.into(), dict_ty))
    }

    /// `d[k]` 读取（BORROWED；字符串值缺键返回不朽空串 `""`，其余缺键返回 0 / 0.0 / 假 / null）。
    pub(super) fn emit_dict_get(
        &mut self,
        dict_ptr: PointerValue<'ctx>,
        k_elem: ElemType,
        v_elem: ElemType,
        index_node: &AstNode,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let k_ty = k_elem.scalar();
        let v_ty = v_elem.scalar();
        let (kv, kt) = self
            .emit_expr(index_node)?
            .ok_or_else(|| "字典键表达式无值".to_string())?;
        let kv_coerced = self.coerce_to_type(kv, kt, k_ty)?;
        let k_i64 = self.pack_val_to_i64(kv_coerced, k_ty)?;

        let use_rc_key = self.arc_enabled() && k_ty == QiType::String;
        let result = if v_ty == QiType::String {
            let fname = if use_rc_key {
                "qi_dict_get_str_rc_str"
            } else {
                "qi_dict_get_str"
            };
            let f = self
                .module
                .get_function(fname)
                .ok_or_else(|| format!("运行时函数未声明: {}", fname))?;
            self.builder
                .build_call(f, &[dict_ptr.into(), k_i64.into()], "dget.s")
                .map_err(|e| e.to_string())?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| format!("{} 未返回", fname))?
        } else {
            let fname = if use_rc_key {
                "qi_dict_get_rc_str"
            } else {
                "qi_dict_get"
            };
            let f = self
                .module
                .get_function(fname)
                .ok_or_else(|| format!("运行时函数未声明: {}", fname))?;
            let zero = self.ctx.i64_type().const_zero();
            let raw = self
                .builder
                .build_call(f, &[dict_ptr.into(), k_i64.into(), zero.into()], "dget")
                .map_err(|e| e.to_string())?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| format!("{} 未返回", fname))?
                .into_int_value();
            self.unpack_i64_to_val(raw, v_ty)?
        };

        // 键若是 OWNED 临时字符串，用完即放
        self.arc_release_if_owned(kv_coerced, k_ty, index_node);
        Ok((result, v_ty))
    }

    /// `d[k] = v` 写入，返回写入的值（BORROWED）。
    pub(super) fn emit_dict_set(
        &mut self,
        dict_ptr: PointerValue<'ctx>,
        k_elem: ElemType,
        v_elem: ElemType,
        index_node: &AstNode,
        value_node: &AstNode,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let v_coerced = self.dict_insert_entry(dict_ptr, k_elem, v_elem, index_node, value_node)?;
        Ok((v_coerced, v_elem.scalar()))
    }

    /// 内部通用写入：求值 key & val → 调 `qi_dict_set`（运行时 retain RC 值并释放旧值）→
    /// 释放 OWNED 临时 key/val（值已被字典持有 +1，所以返回 BORROWED 安全）。
    fn dict_insert_entry(
        &mut self,
        dict_ptr: PointerValue<'ctx>,
        k_elem: ElemType,
        v_elem: ElemType,
        key_node: &AstNode,
        val_node: &AstNode,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        let k_ty = k_elem.scalar();
        let v_ty = v_elem.scalar();

        let (kv, kt) = self
            .emit_expr(key_node)?
            .ok_or_else(|| "字典键表达式无值".to_string())?;
        let kv_coerced = self.coerce_to_type(kv, kt, k_ty)?;
        let k_i64 = self.pack_val_to_i64(kv_coerced, k_ty)?;

        let (vv, vt) = self
            .emit_expr(val_node)?
            .ok_or_else(|| "字典值表达式无值".to_string())?;
        let vv_coerced = self.coerce_to_type(vv, vt, v_ty)?;
        let v_i64 = self.pack_val_to_i64(vv_coerced, v_ty)?;

        let set_fn = if self.arc_enabled() && k_ty == QiType::String {
            "qi_dict_set_rc_str"
        } else {
            "qi_dict_set"
        };
        let f = self
            .module
            .get_function(set_fn)
            .ok_or_else(|| format!("运行时函数未声明: {}", set_fn))?;
        self.builder
            .build_call(f, &[dict_ptr.into(), k_i64.into(), v_i64.into()], "")
            .map_err(|e| e.to_string())?;

        // 运行时已拷贝键串并 retain 了 RC 值，临时实参的 OWNED 引用在此归还
        self.arc_release_if_owned(kv_coerced, k_ty, key_node);
        self.arc_release_if_owned(vv_coerced, v_ty, val_node);
        Ok(vv_coerced)
    }

    /// `d.长度` → `qi_dict_len(d)`（整数）。
    pub(super) fn emit_dict_len(
        &mut self,
        dict_ptr: PointerValue<'ctx>,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let f = self
            .module
            .get_function("qi_dict_len")
            .ok_or_else(|| "运行时函数未声明: qi_dict_len".to_string())?;
        let v = self
            .builder
            .build_call(f, &[dict_ptr.into()], "dlen")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "qi_dict_len 未返回".to_string())?;
        Ok((v, QiType::Int))
    }

    /// 尝试把 `obj.方法(args)` 分发为泛型字典的内建方法。
    /// 返回 `Ok(None)` 表示接收者不是字典；`Ok(Some(res))` 表示已处理。
    pub(super) fn try_dict_method(
        &mut self,
        object: &AstNode,
        method: &str,
        args: &[AstNode],
    ) -> Result<Option<Option<(BasicValueEnum<'ctx>, QiType)>>, String> {
        let recv_ty = infer_expr_type(object, &self.symbol);
        let Some((k_elem, v_elem)) = recv_ty.dict_key_val() else {
            return Ok(None);
        };

        let (dv, dt) = self
            .emit_expr(object)?
            .ok_or_else(|| "字典表达式无值".to_string())?;
        let dict_ptr = dv.into_pointer_value();
        let k_ty = k_elem.scalar();
        let v_ty = v_elem.scalar();

        let res = match method {
            "包含" | "存在" => {
                if args.len() != 1 {
                    return Err(format!("字典.{} 需要 1 个键参数", method));
                }
                let (kv, kt) = self
                    .emit_expr(&args[0])?
                    .ok_or_else(|| "字典键参数无值".to_string())?;
                let kv_c = self.coerce_to_type(kv, kt, k_ty)?;
                let k_i64 = self.pack_val_to_i64(kv_c, k_ty)?;
                let f = self
                    .module
                    .get_function("qi_dict_has")
                    .ok_or_else(|| "运行时函数未声明: qi_dict_has".to_string())?;
                let raw = self
                    .builder
                    .build_call(f, &[dict_ptr.into(), k_i64.into()], "dhas")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_dict_has 未返回".to_string())?
                    .into_int_value();
                self.arc_release_if_owned(kv_c, k_ty, &args[0]);
                let b = self
                    .builder
                    .build_int_compare(
                        IntPredicate::NE,
                        raw,
                        self.ctx.i64_type().const_zero(),
                        "dhas.b",
                    )
                    .map_err(|e| e.to_string())?;
                Some((b.into(), QiType::Bool))
            }
            "删除" => {
                if args.len() != 1 {
                    return Err("字典.删除 需要 1 个键参数".to_string());
                }
                let (kv, kt) = self
                    .emit_expr(&args[0])?
                    .ok_or_else(|| "字典键参数无值".to_string())?;
                let kv_c = self.coerce_to_type(kv, kt, k_ty)?;
                let k_i64 = self.pack_val_to_i64(kv_c, k_ty)?;
                let f = self
                    .module
                    .get_function("qi_dict_remove")
                    .ok_or_else(|| "运行时函数未声明: qi_dict_remove".to_string())?;
                let raw = self
                    .builder
                    .build_call(f, &[dict_ptr.into(), k_i64.into()], "drem")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_dict_remove 未返回".to_string())?
                    .into_int_value();
                self.arc_release_if_owned(kv_c, k_ty, &args[0]);
                let b = self
                    .builder
                    .build_int_compare(
                        IntPredicate::NE,
                        raw,
                        self.ctx.i64_type().const_zero(),
                        "drem.b",
                    )
                    .map_err(|e| e.to_string())?;
                Some((b.into(), QiType::Bool))
            }
            "清空" => {
                if !args.is_empty() {
                    return Err("字典.清空 不接受参数".to_string());
                }
                let f = self
                    .module
                    .get_function("qi_dict_clear")
                    .ok_or_else(|| "运行时函数未声明: qi_dict_clear".to_string())?;
                self.builder
                    .build_call(f, &[dict_ptr.into()], "")
                    .map_err(|e| e.to_string())?;
                None
            }
            "键" => {
                if !args.is_empty() {
                    return Err("字典.键 不接受参数".to_string());
                }
                let f = self
                    .module
                    .get_function("qi_dict_keys")
                    .ok_or_else(|| "运行时函数未声明: qi_dict_keys".to_string())?;
                let arr = self
                    .builder
                    .build_call(f, &[dict_ptr.into()], "dkeys")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_dict_keys 未返回".to_string())?;
                Some((arr, QiType::Array(k_elem)))
            }
            "值" => {
                if !args.is_empty() {
                    return Err("字典.值 不接受参数".to_string());
                }
                let f = self
                    .module
                    .get_function("qi_dict_values")
                    .ok_or_else(|| "运行时函数未声明: qi_dict_values".to_string())?;
                let arr = self
                    .builder
                    .build_call(f, &[dict_ptr.into()], "dvals")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_dict_values 未返回".to_string())?;
                Some((arr, QiType::Array(v_elem)))
            }
            "获取" => {
                if args.len() != 2 {
                    return Err("字典.获取 需要 2 个参数：获取(键, 默认值)".to_string());
                }
                let func = self
                    .builder
                    .get_insert_block()
                    .and_then(|b| b.get_parent())
                    .ok_or_else(|| "字典.获取：builder 无插入点".to_string())?;
                let (kv, kt) = self
                    .emit_expr(&args[0])?
                    .ok_or_else(|| "字典.获取 键参数无值".to_string())?;
                let kv_c = self.coerce_to_type(kv, kt, k_ty)?;
                let k_i64 = self.pack_val_to_i64(kv_c, k_ty)?;

                let f_has = self
                    .module
                    .get_function("qi_dict_has")
                    .ok_or_else(|| "运行时函数未声明: qi_dict_has".to_string())?;
                let has_raw = self
                    .builder
                    .build_call(f_has, &[dict_ptr.into(), k_i64.into()], "dget.has")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_dict_has 未返回".to_string())?
                    .into_int_value();
                let cond = self
                    .builder
                    .build_int_compare(
                        IntPredicate::NE,
                        has_raw,
                        self.ctx.i64_type().const_zero(),
                        "dget.c",
                    )
                    .map_err(|e| e.to_string())?;

                let hit_bb = self.ctx.append_basic_block(func, "dget.hit");
                let miss_bb = self.ctx.append_basic_block(func, "dget.miss");
                let end_bb = self.ctx.append_basic_block(func, "dget.end");
                self.builder
                    .build_conditional_branch(cond, hit_bb, miss_bb)
                    .map_err(|e| e.to_string())?;

                // hit：读字典中的值；若是 RC 类型，retain(+1) 使返回约定统一为 OWNED
                self.builder.position_at_end(hit_bb);
                let get_fn = if self.arc_enabled() && k_ty == QiType::String {
                    "qi_dict_get_rc_str"
                } else {
                    "qi_dict_get"
                };
                let f_get = self
                    .module
                    .get_function(get_fn)
                    .ok_or_else(|| format!("运行时函数未声明: {}", get_fn))?;
                let raw_hit = self
                    .builder
                    .build_call(
                        f_get,
                        &[
                            dict_ptr.into(),
                            k_i64.into(),
                            self.ctx.i64_type().const_zero().into(),
                        ],
                        "dget.raw",
                    )
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_dict_get 未返回".to_string())?
                    .into_int_value();
                let hit_val = self.unpack_i64_to_val(raw_hit, v_ty)?;
                if self.arc_enabled()
                    && super::ownership::is_rc_type(v_ty)
                    && hit_val.is_pointer_value()
                {
                    self.arc_retain_any(hit_val, v_ty);
                }
                let hit_end = self.builder.get_insert_block().unwrap();
                self.builder
                    .build_unconditional_branch(end_bb)
                    .map_err(|e| e.to_string())?;

                // miss：惰性求值默认值；若 BORROWED RC 则 retain(+1) 转为 OWNED
                self.builder.position_at_end(miss_bb);
                let (dv_raw, dt_raw) = self
                    .emit_expr(&args[1])?
                    .ok_or_else(|| "字典.获取 默认值参数无值".to_string())?;
                let miss_val = self.coerce_to_type(dv_raw, dt_raw, v_ty)?;
                if self.arc_enabled()
                    && super::ownership::is_rc_type(v_ty)
                    && miss_val.is_pointer_value()
                    && !self.expr_owns_rc(&args[1], v_ty)
                {
                    self.arc_retain_any(miss_val, v_ty);
                }
                let miss_end = self.builder.get_insert_block().unwrap();
                self.builder
                    .build_unconditional_branch(end_bb)
                    .map_err(|e| e.to_string())?;

                self.builder.position_at_end(end_bb);
                let v_llvm = self
                    .llvm_basic_type(v_ty)
                    .ok_or_else(|| "字典值类型无效".to_string())?;
                let phi = self
                    .builder
                    .build_phi(v_llvm, "dget.val")
                    .map_err(|e| e.to_string())?;
                phi.add_incoming(&[(&hit_val, hit_end), (&miss_val, miss_end)]);
                self.arc_release_if_owned(kv_c, k_ty, &args[0]);
                Some((phi.as_basic_value(), v_ty))
            }
            // `长度` is a property, so listing it as a supported method was self-contradictory.
            "长度" => {
                return Err("字典 的 `长度` 是属性，不是方法：去掉括号，写 `表.长度`".to_string());
            }
            other => {
                return Err(format!(
                    "字典 没有方法 `{}`（支持：包含、存在、获取、删除、清空、键、值；另有属性 `长度`）",
                    other
                ));
            }
        };

        // 接收者若是 OWNED 临时字典（如 `新建 字典<...>{...}.键()`），方法结束后释放
        self.arc_release_if_owned(dv, dt, object);
        Ok(Some(res))
    }

    /// 任意 Qi 值打包为 64 位 i64 槽（整数直传、布尔 zext、浮点 bitcast、指针 ptrtoint）。
    pub(super) fn pack_val_to_i64(
        &mut self,
        v: BasicValueEnum<'ctx>,
        t: QiType,
    ) -> Result<IntValue<'ctx>, String> {
        let i64t = self.ctx.i64_type();
        match v {
            BasicValueEnum::IntValue(iv) => {
                if iv.get_type().get_bit_width() < 64 {
                    self.builder
                        .build_int_z_extend(iv, i64t, "dpack.zext")
                        .map_err(|e| e.to_string())
                } else {
                    Ok(iv)
                }
            }
            BasicValueEnum::FloatValue(fv) => self
                .builder
                .build_bit_cast(fv, i64t, "dpack.f2i")
                .map(|v| v.into_int_value())
                .map_err(|e| e.to_string()),
            BasicValueEnum::PointerValue(pv) => self
                .builder
                .build_ptr_to_int(pv, i64t, "dpack.p2i")
                .map_err(|e| e.to_string()),
            _ => Err(format!("字典暂不支持打包该类型值: {:?}", t)),
        }
    }

    /// 64 位 i64 槽解包还原为目标 Qi 类型值。
    pub(super) fn unpack_i64_to_val(
        &mut self,
        raw: IntValue<'ctx>,
        t: QiType,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        match t {
            QiType::Int | QiType::Unknown | QiType::Enum(_) => Ok(raw.into()),
            QiType::Bool => {
                let b = self
                    .builder
                    .build_int_compare(
                        IntPredicate::NE,
                        raw,
                        self.ctx.i64_type().const_zero(),
                        "dunpack.b",
                    )
                    .map_err(|e| e.to_string())?;
                Ok(b.into())
            }
            QiType::Float => self
                .builder
                .build_bit_cast(raw, self.ctx.f64_type(), "dunpack.i2f")
                .map_err(|e| e.to_string()),
            QiType::String
            | QiType::Pointer
            | QiType::Struct(_)
            | QiType::BoxedEnum(_)
            | QiType::FnValue(_)
            | QiType::Array(_)
            | QiType::Dict(_)
            | QiType::Channel(_)
            | QiType::Future(_) => self
                .builder
                .build_int_to_ptr(
                    raw,
                    self.ctx.ptr_type(AddressSpace::default()),
                    "dunpack.i2p",
                )
                .map(Into::into)
                .map_err(|e| e.to_string()),
            QiType::Void => Err("字典值类型不能为 空".to_string()),
        }
    }

    /// 取 RC 类型的精确析构函数指针 `void (*)(void*)`，交给 `qi_dict_new` 做级联释放。
    fn rc_release_fn_ptr(&mut self, t: QiType) -> PointerValue<'ctx> {
        let name = match t {
            QiType::String => "qi_string_free".to_string(),
            QiType::Struct(idx) => super::ownership::struct_release_name(idx),
            QiType::Array(e) => super::ownership::array_release_name(e),
            QiType::BoxedEnum(idx) => super::enum_gen::enum_release_name(idx),
            QiType::FnValue(_) => "qi_closure_release".to_string(),
            QiType::Dict(_) => "qi_dict_release".to_string(),
            _ => return self.ctx.ptr_type(AddressSpace::default()).const_null(),
        };
        let f = self.arc_runtime_fn(&name);
        f.as_global_value().as_pointer_value()
    }
}

fn validate_dict_key_type(k: QiType) -> Result<(), String> {
    match k {
        QiType::String | QiType::Int | QiType::Float | QiType::Bool | QiType::Enum(_) => Ok(()),
        _ => Err(format!(
            "字典 键类型仅支持 字符串、整数、浮点数、布尔 或无载荷枚举（当前为 {:?}）",
            k
        )),
    }
}
