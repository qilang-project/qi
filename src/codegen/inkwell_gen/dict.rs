//! 语言级泛型 `字典<K, V>` 降级 —— 构造、下标读写、`.长度` 与内建方法。
//!
//! 底层委托 `qi-runtime` 的 `dict_ffi`（`QI_DICT_MAGIC` RC 对象）：
//! - 键支持 `字符串`（UTF-8 内容哈希）与 64 位标量（`整数`/`浮点数`/`布尔`/`枚举`）。
//! - 值支持任意 Qi 类型（标量、字符串、数组、结构体、装箱枚举、函数值、嵌套字典）。
//! - ARC 开启时向 `qi_dict_new` 传入与值类型匹配的类型化释放函数指针 `val_dtor`
//!   （如 `qi_string_free` / `qi.release.s<i>` / `qi.release.arr.*` / `qi_dict_release`），
//!   覆写、删除、清空、引用归零均自动级联释放，零泄漏。

use super::type_check::推断表达式类型;
use super::types::{Qi类型, 元素类型};
use super::后端;
use crate::parser::ast::{AstNode, DictCreateExpression};
use inkwell::values::{BasicValueEnum, IntValue, PointerValue};
use inkwell::{AddressSpace, IntPredicate};

impl<'ctx> 后端<'ctx> {
    /// `新建 字典<K, V>()` / `新建 字典<K, V> {}` / `新建 字典<K, V> { k => v, ... }`
    pub(super) fn 生成字典创建(
        &mut self,
        cre: &DictCreateExpression,
    ) -> Result<(BasicValueEnum<'ctx>, Qi类型), String> {
        let k_ty = self.符号.解析类型(&cre.key_type);
        let v_ty = self.符号.解析类型(&cre.value_type);
        校验字典键类型(k_ty)?;

        let k_elem = 元素类型::从标量(k_ty);
        let v_elem = 元素类型::从标量(v_ty);
        let dict_ty = Qi类型::字典类型(k_elem, v_elem);

        let i64t = self.ctx.i64_type();
        let key_is_str = i64t.const_int(u64::from(k_ty == Qi类型::字符串), false);
        let val_rc = self.弧开() && super::ownership::是RC类型(v_ty);
        let val_is_rc = i64t.const_int(u64::from(val_rc), false);
        let val_dtor = if val_rc {
            self.rc释放函数指针(v_ty)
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
            self.字典写入条目(ptr, k_elem, v_elem, k_node, v_node)?;
        }

        Ok((ptr.into(), dict_ty))
    }

    /// `d[k]` 读取（BORROWED；字符串值缺键返回不朽空串 `""`，其余缺键返回 0 / 0.0 / 假 / null）。
    pub(super) fn 生成字典读取(
        &mut self,
        dict_ptr: PointerValue<'ctx>,
        k_elem: 元素类型,
        v_elem: 元素类型,
        index_node: &AstNode,
    ) -> Result<(BasicValueEnum<'ctx>, Qi类型), String> {
        let k_ty = k_elem.标量();
        let v_ty = v_elem.标量();
        let (kv, kt) = self
            .生成表达式(index_node)?
            .ok_or_else(|| "字典键表达式无值".to_string())?;
        let kv_coerced = self.协调到类型(kv, kt, k_ty)?;
        let k_i64 = self.值打包为i64(kv_coerced, k_ty)?;

        let use_rc_key = self.弧开() && k_ty == Qi类型::字符串;
        let result = if v_ty == Qi类型::字符串 {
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
            self.i64解包为值(raw, v_ty)?
        };

        // 键若是 OWNED 临时字符串，用完即放
        self.弧消费后释放2(kv_coerced, k_ty, index_node);
        Ok((result, v_ty))
    }

    /// `d[k] = v` 写入，返回写入的值（BORROWED）。
    pub(super) fn 生成字典赋值(
        &mut self,
        dict_ptr: PointerValue<'ctx>,
        k_elem: 元素类型,
        v_elem: 元素类型,
        index_node: &AstNode,
        value_node: &AstNode,
    ) -> Result<(BasicValueEnum<'ctx>, Qi类型), String> {
        let v_coerced =
            self.字典写入条目(dict_ptr, k_elem, v_elem, index_node, value_node)?;
        Ok((v_coerced, v_elem.标量()))
    }

    /// 内部通用写入：求值 key & val → 调 `qi_dict_set`（运行时 retain RC 值并释放旧值）→
    /// 释放 OWNED 临时 key/val（值已被字典持有 +1，所以返回 BORROWED 安全）。
    fn 字典写入条目(
        &mut self,
        dict_ptr: PointerValue<'ctx>,
        k_elem: 元素类型,
        v_elem: 元素类型,
        key_node: &AstNode,
        val_node: &AstNode,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        let k_ty = k_elem.标量();
        let v_ty = v_elem.标量();

        let (kv, kt) = self
            .生成表达式(key_node)?
            .ok_or_else(|| "字典键表达式无值".to_string())?;
        let kv_coerced = self.协调到类型(kv, kt, k_ty)?;
        let k_i64 = self.值打包为i64(kv_coerced, k_ty)?;

        let (vv, vt) = self
            .生成表达式(val_node)?
            .ok_or_else(|| "字典值表达式无值".to_string())?;
        let vv_coerced = self.协调到类型(vv, vt, v_ty)?;
        let v_i64 = self.值打包为i64(vv_coerced, v_ty)?;

        let set_fn = if self.弧开() && k_ty == Qi类型::字符串 {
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
        self.弧消费后释放2(kv_coerced, k_ty, key_node);
        self.弧消费后释放2(vv_coerced, v_ty, val_node);
        Ok(vv_coerced)
    }

    /// `d.长度` → `qi_dict_len(d)`（整数）。
    pub(super) fn 生成字典长度(
        &mut self,
        dict_ptr: PointerValue<'ctx>,
    ) -> Result<(BasicValueEnum<'ctx>, Qi类型), String> {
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
        Ok((v, Qi类型::整数))
    }

    /// 尝试把 `obj.方法(args)` 分发为泛型字典的内建方法。
    /// 返回 `Ok(None)` 表示接收者不是字典；`Ok(Some(res))` 表示已处理。
    pub(super) fn 尝试字典方法(
        &mut self,
        object: &AstNode,
        method: &str,
        args: &[AstNode],
    ) -> Result<Option<Option<(BasicValueEnum<'ctx>, Qi类型)>>, String> {
        let recv_ty = 推断表达式类型(object, &self.符号);
        let Some((k_elem, v_elem)) = recv_ty.字典键值() else {
            return Ok(None);
        };

        let (dv, dt) = self
            .生成表达式(object)?
            .ok_or_else(|| "字典表达式无值".to_string())?;
        let dict_ptr = dv.into_pointer_value();
        let k_ty = k_elem.标量();
        let v_ty = v_elem.标量();

        let res = match method {
            "包含" | "存在" => {
                if args.len() != 1 {
                    return Err(format!("字典.{} 需要 1 个键参数", method));
                }
                let (kv, kt) = self
                    .生成表达式(&args[0])?
                    .ok_or_else(|| "字典键参数无值".to_string())?;
                let kv_c = self.协调到类型(kv, kt, k_ty)?;
                let k_i64 = self.值打包为i64(kv_c, k_ty)?;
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
                self.弧消费后释放2(kv_c, k_ty, &args[0]);
                let b = self
                    .builder
                    .build_int_compare(
                        IntPredicate::NE,
                        raw,
                        self.ctx.i64_type().const_zero(),
                        "dhas.b",
                    )
                    .map_err(|e| e.to_string())?;
                Some((b.into(), Qi类型::布尔))
            }
            "删除" => {
                if args.len() != 1 {
                    return Err("字典.删除 需要 1 个键参数".to_string());
                }
                let (kv, kt) = self
                    .生成表达式(&args[0])?
                    .ok_or_else(|| "字典键参数无值".to_string())?;
                let kv_c = self.协调到类型(kv, kt, k_ty)?;
                let k_i64 = self.值打包为i64(kv_c, k_ty)?;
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
                self.弧消费后释放2(kv_c, k_ty, &args[0]);
                let b = self
                    .builder
                    .build_int_compare(
                        IntPredicate::NE,
                        raw,
                        self.ctx.i64_type().const_zero(),
                        "drem.b",
                    )
                    .map_err(|e| e.to_string())?;
                Some((b.into(), Qi类型::布尔))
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
                Some((arr, Qi类型::数组(k_elem)))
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
                Some((arr, Qi类型::数组(v_elem)))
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
                    .生成表达式(&args[0])?
                    .ok_or_else(|| "字典.获取 键参数无值".to_string())?;
                let kv_c = self.协调到类型(kv, kt, k_ty)?;
                let k_i64 = self.值打包为i64(kv_c, k_ty)?;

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
                let get_fn = if self.弧开() && k_ty == Qi类型::字符串 {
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
                let hit_val = self.i64解包为值(raw_hit, v_ty)?;
                if self.弧开() && super::ownership::是RC类型(v_ty) && hit_val.is_pointer_value()
                {
                    self.弧retain任意(hit_val, v_ty);
                }
                let hit_end = self.builder.get_insert_block().unwrap();
                self.builder
                    .build_unconditional_branch(end_bb)
                    .map_err(|e| e.to_string())?;

                // miss：惰性求值默认值；若 BORROWED RC 则 retain(+1) 转为 OWNED
                self.builder.position_at_end(miss_bb);
                let (dv_raw, dt_raw) = self
                    .生成表达式(&args[1])?
                    .ok_or_else(|| "字典.获取 默认值参数无值".to_string())?;
                let miss_val = self.协调到类型(dv_raw, dt_raw, v_ty)?;
                if self.弧开()
                    && super::ownership::是RC类型(v_ty)
                    && miss_val.is_pointer_value()
                    && !self.表达式拥有RC(&args[1], v_ty)
                {
                    self.弧retain任意(miss_val, v_ty);
                }
                let miss_end = self.builder.get_insert_block().unwrap();
                self.builder
                    .build_unconditional_branch(end_bb)
                    .map_err(|e| e.to_string())?;

                self.builder.position_at_end(end_bb);
                let v_llvm = self
                    .llvm基础类型(v_ty)
                    .ok_or_else(|| "字典值类型无效".to_string())?;
                let phi = self
                    .builder
                    .build_phi(v_llvm, "dget.val")
                    .map_err(|e| e.to_string())?;
                phi.add_incoming(&[(&hit_val, hit_end), (&miss_val, miss_end)]);
                self.弧消费后释放2(kv_c, k_ty, &args[0]);
                Some((phi.as_basic_value(), v_ty))
            }
            other => {
                return Err(format!(
                    "字典 没有方法 `{}`（支持：长度、包含、存在、获取、删除、清空、键、值）",
                    other
                ));
            }
        };

        // 接收者若是 OWNED 临时字典（如 `新建 字典<...>{...}.键()`），方法结束后释放
        self.弧消费后释放2(dv, dt, object);
        Ok(Some(res))
    }

    /// 任意 Qi 值打包为 64 位 i64 槽（整数直传、布尔 zext、浮点 bitcast、指针 ptrtoint）。
    pub(super) fn 值打包为i64(
        &mut self,
        v: BasicValueEnum<'ctx>,
        t: Qi类型,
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
    pub(super) fn i64解包为值(
        &mut self,
        raw: IntValue<'ctx>,
        t: Qi类型,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        match t {
            Qi类型::整数 | Qi类型::未知 | Qi类型::枚举(_) => Ok(raw.into()),
            Qi类型::布尔 => {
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
            Qi类型::浮点数 => self
                .builder
                .build_bit_cast(raw, self.ctx.f64_type(), "dunpack.i2f")
                .map_err(|e| e.to_string()),
            Qi类型::字符串
            | Qi类型::指针
            | Qi类型::结构体(_)
            | Qi类型::装箱枚举(_)
            | Qi类型::函数值(_)
            | Qi类型::数组(_)
            | Qi类型::字典(_)
            | Qi类型::通道(_)
            | Qi类型::未来(_) => self
                .builder
                .build_int_to_ptr(
                    raw,
                    self.ctx.ptr_type(AddressSpace::default()),
                    "dunpack.i2p",
                )
                .map(Into::into)
                .map_err(|e| e.to_string()),
            Qi类型::空 => Err("字典值类型不能为 空".to_string()),
        }
    }

    /// 取 RC 类型的精确析构函数指针 `void (*)(void*)`，交给 `qi_dict_new` 做级联释放。
    fn rc释放函数指针(&mut self, t: Qi类型) -> PointerValue<'ctx> {
        let name = match t {
            Qi类型::字符串 => "qi_string_free".to_string(),
            Qi类型::结构体(idx) => super::ownership::结构体释放名(idx),
            Qi类型::数组(e) => super::ownership::数组释放名(e),
            Qi类型::装箱枚举(idx) => super::enum_gen::枚举释放名(idx),
            Qi类型::函数值(_) => "qi_closure_release".to_string(),
            Qi类型::字典(_) => "qi_dict_release".to_string(),
            _ => return self.ctx.ptr_type(AddressSpace::default()).const_null(),
        };
        let f = self.弧函数(&name);
        f.as_global_value().as_pointer_value()
    }
}

fn 校验字典键类型(k: Qi类型) -> Result<(), String> {
    match k {
        Qi类型::字符串 | Qi类型::整数 | Qi类型::浮点数 | Qi类型::布尔 | Qi类型::枚举(_) => {
            Ok(())
        }
        _ => Err(format!(
            "字典 键类型仅支持 字符串、整数、浮点数、布尔 或无载荷枚举（当前为 {:?}）",
            k
        )),
    }
}
