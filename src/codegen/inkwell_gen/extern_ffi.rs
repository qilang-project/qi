//! 外部 C 函数声明 —— 手写 C FFI 绑定。
//!
//! `外部 "库名" { 函数 cos(x: 浮点数): 浮点数; ... }` 让用户直接声明并调用
//! C 库函数（libm/libc/libcrypto…）。这是 C bindgen 自动生成的前置语言特性。
//!
//! 设计要点：
//!   - C 名不 mangle（原样进 LLVM module），裸调用（`cos(3.14)`）与用户函数同名空间。
//!   - C ABI 类型映射：整数→i64、浮点数→f64、布尔→i64(0/1)、字符串→const char*(ptr)。
//!   - 字符串实参传 QiStr 的 data 指针（NUL 结尾，C 只读安全）。
//!   - 返回值不纳入 ARC（C 分配的内存 Qi 不管）；char* 返回是唯一例外，
//!     在调用点拷贝进 Qi 拥有的堆串，见 校验外部返回类型。
//!   - 库名收集在 lib.rs 侧扫 AST 完成，链接期加 `-l<库名>`。
//!   - 参数位可以是函数类型（`比较: 函数(指针, 指针): 整数`）—— C 回调槽，
//!     只收无捕获顶层函数，见 外部函数指针实参。
//!
//! ## 回调返回宽度：为什么不生成 i32 薄包装
//!
//! `qsort` 的比较器 C 侧原型返回 `int`(i32)，Qi 的 整数 是 i64。这里不插包装函数，
//! 因为返回值宽度收窄在两个目标 ABI 上都是**读取方**的事：
//!   - AArch64：callee 写整个 x0，caller 按 `int` 读 w0（低 32 位），高位规定为忽略；
//!   - x86-64 SysV：callee 写 rax，caller 读 eax。
//!
//! 也就是说 caller 侧的截断本来就会发生，包装函数做的截断跟它一模一样，
//! 只是多一层跳转。i64 的 -1/0/1 截成 i32 仍是 -1/0/1，符号正确。
//!
//! 真正会出错的是「比较器写成 `甲值 - 乙值` 且差值超过 i32」—— 但那在纯 C 里
//! 同样是经典 UB(整数溢出/截断)，不是 Qi 引入的问题，包装函数也救不了（截断就是截断）。
//! 结论：不加包装，示例里用 -1/0/1 三值比较，并在示例注释里点明这条。
//!
//! 形参方向相反、且**没有**这层保护：C 传 `int` 实参时高 32 位是垃圾，Qi 侧按 i64 读
//! 就读到垃圾。所以回调形参只放 指针/浮点数，以及确认 C 侧真按 64 位传的 整数。

use super::type_check::{CIntWidth, FnSignature};
use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{ExternBlock, ExternFn, Program, TypeNode};
use inkwell::types::BasicType;
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum};
use inkwell::AddressSpace;

/// 类型注解是不是 `C整数` / `C无符号整数`？
///
/// 这两个名字没进保留字表，词法上是普通标识符，所以到这里是
/// `TypeNode::自定义类型("C整数")`。只在外部块里认它 —— 别处写 `C整数`
/// 会照常按「未定义的自定义类型」报错，正是我们要的效果。
fn get_c_int_width(t: &TypeNode) -> Option<CIntWidth> {
    match t {
        TypeNode::CustomType(nm) => CIntWidth::from_type_name(nm),
        _ => None,
    }
}

impl<'ctx> CodegenBackend<'ctx> {
    /// 登记一个模块里所有外部块的 C 函数：建 LLVM 原型（C 名不修饰）+ 存签名。
    /// 与用户函数同名 → 人话报错（同名空间，撞名不允许）。
    pub(super) fn register_externs(&mut self, program: &Program) -> Result<(), String> {
        for stmt in &program.statements {
            if let crate::parser::ast::AstNode::ExternDecl(blk) = stmt {
                self.register_extern_block(blk)?;
            }
        }
        Ok(())
    }

    fn register_extern_block(&mut self, blk: &ExternBlock) -> Result<(), String> {
        for f in &blk.functions {
            self.register_extern_fn(f, &blk.library)?;
        }
        Ok(())
    }

    fn register_extern_fn(&mut self, f: &ExternFn, lib_name: &str) -> Result<(), String> {
        // 撞名检查：与已声明的外部函数 / 用户函数同名 → 报错。
        if self.symbol.extern_fn.contains(&f.name) {
            return Err(format!(
                "外部函数 {} 重复声明（同一名字只能声明一次外部绑定）",
                f.name
            ));
        }
        if self.symbol.func.contains_key(&f.name) || self.symbol.has_fn(&f.name) {
            return Err(format!(
                "外部函数 {} 与已定义的函数同名 —— 外部函数与用户函数共用同一命名空间，请改名其一",
                f.name
            ));
        }

        // 参数类型：解析注解 → Qi类型，逐个校验 C ABI 可映射。
        // `C整数` / `C无符号整数` 在 qi 侧就是 `整数`，只额外记一笔"C 那边是 32 位"。
        let mut param_types: Vec<QiType> = Vec::new();
        let mut param_widths: Vec<Option<CIntWidth>> = Vec::new();
        for p in &f.parameters {
            if p.is_variadic {
                return Err(format!(
                    "外部函数 {} 的参数 {} 使用了变参 `...` —— C FFI 暂不支持变参绑定",
                    f.name, p.name
                ));
            }
            let annot = p
                .type_annotation
                .as_ref()
                .ok_or_else(|| format!("外部函数 {} 的参数 {} 缺少类型注解", f.name, p.name))?;
            let width = get_c_int_width(annot);
            let t = if width.is_some() {
                QiType::Int
            } else {
                self.symbol.resolve_type(annot)
            };
            self.validate_extern_param_type(&f.name, &p.name, t)?;
            param_types.push(t);
            param_widths.push(width);
        }

        let ret_width = f.return_type.as_ref().and_then(get_c_int_width);
        let ret_type = match (&f.return_type, ret_width) {
            (_, Some(_)) => QiType::Int,
            (Some(t), None) => self.symbol.resolve_type(t),
            (None, None) => QiType::Void,
        };
        self.validate_extern_ret_type(&f.name, ret_type)?;

        // 建 C ABI LLVM 原型（C 名原样，不 mangle）。标了 32 位的位置用 i32，
        // 让 LLVM 自己按 C ABI 收发窄整数 —— 加宽由调用点显式补，不靠寄存器残留。
        let i32t = self.ctx.i32_type();
        let param_llvm: Vec<inkwell::types::BasicMetadataTypeEnum> = param_types
            .iter()
            .zip(param_widths.iter())
            .map(|(t, w)| {
                if w.is_some() {
                    i32t.into()
                } else {
                    self.extern_llvm_type(*t).into()
                }
            })
            .collect();
        let fn_type = match (ret_type, ret_width) {
            (_, Some(_)) => i32t.fn_type(&param_llvm, false),
            (QiType::Void, None) => self.ctx.void_type().fn_type(&param_llvm, false),
            (other, None) => self.extern_llvm_type(other).fn_type(&param_llvm, false),
        };
        // 幂等：同名 C 符号跨模块可能重复声明（多个文件都 `外部 "m"`），复用已有原型。
        if self.module.get_function(&f.name).is_none() {
            self.module.add_function(&f.name, fn_type, None);
        }
        let _ = lib_name; // 库名在 lib.rs 侧扫 AST 收集用于链接，这里仅登记符号。

        // 签名进扁平表（供返回类型推断），并标记为外部（调用走 C ABI 降级）。
        self.symbol.func.insert(
            f.name.clone(),
            FnSignature {
                params: param_types,
                ret: ret_type,
            },
        );
        self.symbol.extern_fn.insert(f.name.clone());
        if ret_width.is_some() || param_widths.iter().any(|w| w.is_some()) {
            self.symbol
                .extern_c_widths
                .insert(f.name.clone(), (param_widths, ret_width));
        }
        Ok(())
    }

    /// C ABI 参数类型校验。v2 支持：整数/浮点数/布尔/字符串/指针/小结构体/函数值。
    ///   - 指针：不透明 void*（malloc/free/上下文句柄）。
    ///   - 结构体：仅「全整数/浮点字段、总大小 ≤16 字节」的小结构体按值传（C ABI）。
    ///   - 函数值：C 回调（裸函数指针）—— 仅无捕获顶层函数可传，实参处校验。
    fn validate_extern_param_type(
        &self,
        fn_name: &str,
        param_name: &str,
        t: QiType,
    ) -> Result<(), String> {
        match t {
            QiType::Int | QiType::Float | QiType::Bool | QiType::String | QiType::Pointer => Ok(()),
            // 回调签名在**声明处**就校验：错在这里报，位置离 `外部` 块最近，
            // 比等到调用点才发现「传的函数不匹配」好定位。
            QiType::FnValue(idx) => self.validate_callback_sig(fn_name, param_name, idx),
            QiType::Struct(idx) => self.validate_small_struct(fn_name, idx).map(|_| ()),
            _ => Err(format!(
                "外部函数 {} 的参数 {} 类型不被 C FFI 支持 —— \
                 参数仅支持 整数/浮点数/布尔/字符串/指针/小结构体/函数指针",
                fn_name, param_name
            )),
        }
    }

    /// C ABI 返回类型校验。v2 支持：整数/浮点数/布尔/空/指针/字符串(char*)/小结构体。
    ///   - 字符串(char*) 返回：调用点拷贝进 Qi 拥有的堆串（rc=1），全程 ARC 安全；
    ///     原 C 内存不碰（getenv 静态串安全；C malloc 的原串需用户按 指针 手动 free）。
    fn validate_extern_ret_type(&self, fn_name: &str, t: QiType) -> Result<(), String> {
        match t {
            QiType::Int
            | QiType::Float
            | QiType::Bool
            | QiType::Void
            | QiType::Pointer
            | QiType::String => Ok(()),
            QiType::Struct(idx) => self.validate_small_struct(fn_name, idx).map(|_| ()),
            _ => Err(format!(
                "外部函数 {} 的返回类型不被 C FFI 支持 —— \
                 返回仅支持 整数/浮点数/布尔/空/指针/字符串(char*)/小结构体",
                fn_name
            )),
        }
    }

    /// C 回调签名校验（声明处）。回调形参 / 返回只允许「一个寄存器塞得下的标量」：
    /// 整数(i64) / 布尔(i64) / 浮点数(f64) / 指针(void*)，返回另可 空(void)。
    ///
    /// 为什么把 字符串 挡在外面：Qi 的 字符串 是带隐藏 ARC header 的堆对象，
    /// 而 C 回调传进来的是裸 `const char*`。让 Qi 函数按 字符串 收下它，
    /// 第一次读 header 就越界到字符串数据前面 —— 静默读坏内存，比编译期报错糟得多。
    /// 需要拿 C 串就声明成 指针，再自行拷贝。结构体/数组同理（布局不是 C 的）。
    fn validate_callback_sig(
        &self,
        fn_name: &str,
        param_name: &str,
        idx: u32,
    ) -> Result<(), String> {
        let sig = self
            .symbol
            .fn_value_sig(idx)
            .ok_or_else(|| format!("外部函数 {} 的回调参数 {} 签名缺失", fn_name, param_name))?;
        for (i, pt) in sig.params.iter().enumerate() {
            if Self::extern_abi_slots(*pt).is_none() {
                return Err(format!(
                    "外部函数 {} 的回调参数 {} 第 {} 个形参类型 {} 不能出现在 C 回调签名里 —— \
                     回调形参只允许 整数/布尔/浮点数/指针（一个寄存器宽的标量）。\
                     要收 C 字符串 / 结构体请声明成 指针，进函数体后自行解读。",
                    fn_name,
                    param_name,
                    i + 1,
                    self.symbol.type_name(*pt)
                ));
            }
        }
        if sig.ret != QiType::Void && Self::extern_abi_slots(sig.ret).is_none() {
            return Err(format!(
                "外部函数 {} 的回调参数 {} 返回类型 {} 不能出现在 C 回调签名里 —— \
                 回调返回只允许 空/整数/布尔/浮点数/指针。",
                fn_name,
                param_name,
                self.symbol.type_name(sig.ret)
            ));
        }
        Ok(())
    }

    /// C ABI 传参「槽」分类：同槽 = 同一类寄存器、同一宽度，互换安全。
    /// 0 = 整数寄存器(i64)、1 = 浮点寄存器(f64)、2 = 指针寄存器(void*)。
    /// 不可用作回调形参/返回的类型返回 None。
    fn extern_abi_slots(t: QiType) -> Option<u8> {
        match t {
            QiType::Int | QiType::Bool => Some(0),
            QiType::Float => Some(1),
            QiType::Pointer => Some(2),
            _ => None,
        }
    }

    /// 小结构体按值 C ABI 校验：字段全为 整数/浮点数/布尔，且总大小 ≤16 字节
    /// （每字段按 8 字节计 —— Qi 结构体字段全 8 字节槽）。返回 8 字节字段数（≤2）。
    /// 超范围报人话错误（大结构体 / 含指针·字符串·嵌套结构体字段留后续）。
    fn validate_small_struct(&self, fn_name: &str, idx: u32) -> Result<usize, String> {
        let info = self
            .symbol
            .struct_info(idx)
            .ok_or_else(|| format!("外部函数 {} 引用了未知结构体", fn_name))?;
        for (nm, ft) in info.field_name.iter().zip(info.field_types.iter()) {
            match ft {
                QiType::Int | QiType::Float | QiType::Bool => {}
                _ => {
                    return Err(format!(
                        "外部函数 {} 的结构体 {} 字段 {} 类型不支持按值传 C —— \
                         v2 小结构体字段仅支持 整数/浮点数/布尔",
                        fn_name, info.name, nm
                    ))
                }
            }
        }
        let field_count = info.field_name.len();
        if field_count == 0 || field_count > 2 {
            return Err(format!(
                "外部函数 {} 的结构体 {} 有 {} 个字段（{} 字节）—— \
                 v2 按值传 C 仅支持 1~2 个 8 字节字段的小结构体（≤16 字节）。\
                 更大的结构体请改用 指针 传递。",
                fn_name,
                info.name,
                field_count,
                field_count * 8
            ));
        }
        Ok(field_count)
    }

    /// Qi 类型 → C ABI 的 LLVM 基础类型（布尔按 i64 传，C 侧当 int）。
    /// 仅对已通过校验的类型调用。
    fn extern_llvm_type(&self, t: QiType) -> inkwell::types::BasicTypeEnum<'ctx> {
        match t {
            QiType::Int | QiType::Bool => self.ctx.i64_type().into(),
            QiType::Float => self.ctx.f64_type().into(),
            QiType::String | QiType::Pointer | QiType::FnValue(_) => {
                self.ctx.ptr_type(AddressSpace::default()).into()
            }
            // 小结构体按值：用具名 LLVM struct 类型（{i64/f64 ...}），由 LLVM 走
            // SysV/AArch64 小结构体寄存器传参（≤16B INTEGER/SSE 类）。
            QiType::Struct(idx) => self.extern_struct_llvm(idx).into(),
            // 校验已排除其余类型；防御性回退 i64。
            _ => self.ctx.i64_type().into(),
        }
    }

    /// 小结构体的按值 C ABI LLVM 类型：字段逐个映射为 i64/f64 组成的匿名 struct。
    /// 布尔按 i64（C int 宽化到 8 字节槽）。仅对已过 校验小结构体 的索引调用。
    fn extern_struct_llvm(&self, idx: u32) -> inkwell::types::StructType<'ctx> {
        let i64t = self.ctx.i64_type();
        let f64t = self.ctx.f64_type();
        let field: Vec<inkwell::types::BasicTypeEnum<'ctx>> = self
            .symbol
            .struct_info(idx)
            .map(|info| {
                info.field_types
                    .iter()
                    .map(|ft| match ft {
                        QiType::Float => f64t.into(),
                        _ => i64t.into(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.ctx.struct_type(&field, false)
    }

    /// 外部 C 函数调用降级。callee 已确认在 符号.外部函数 里。
    /// 按 C ABI 传参（字符串传 data ptr、布尔 zext 到 i64），返回不纳入 ARC。
    pub(super) fn emit_extern_call(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        let sig = self
            .symbol
            .func
            .get(&call.callee)
            .cloned()
            .ok_or_else(|| format!("外部函数签名缺失: {}", call.callee))?;
        let f = self
            .module
            .get_function(&call.callee)
            .ok_or_else(|| format!("外部函数原型缺失: {}", call.callee))?;

        if call.arguments.len() != sig.params.len() {
            return Err(format!(
                "外部函数 {} 需要 {} 个参数，却传了 {} 个",
                call.callee,
                sig.params.len(),
                call.arguments.len()
            ));
        }

        let i64t = self.ctx.i64_type();
        // 这个函数哪些位置是 C 的 32 位整数（没标就是全 64 位，表里查不到）。
        let width_table = self.symbol.extern_c_widths.get(&call.callee).cloned();
        let mut args: Vec<BasicMetadataValueEnum> = Vec::new();
        for (i, a) in call.arguments.iter().enumerate() {
            let pt = sig.params[i];
            let param_w = width_table
                .as_ref()
                .and_then(|(ps, _)| ps.get(i).copied().flatten());
            match pt {
                // 小结构体按值：从 Qi 堆结构体 load 出字段，组成 LLVM struct 值传入。
                QiType::Struct(idx) => {
                    let sv = self.extern_pack_struct_arg(a, idx)?;
                    args.push(sv.into());
                    continue;
                }
                // C 回调：取无捕获顶层函数的裸 LLVM 函数指针（fat 闭包不行）。
                QiType::FnValue(idx) => {
                    let fp = self.extern_fn_ptr_arg(a, &call.callee, idx)?;
                    args.push(fp.into());
                    continue;
                }
                _ => {}
            }
            let (v, vt) = self
                .emit_with_expected(a, Some(pt))?
                .ok_or_else(|| "外部函数实参无值".to_string())?;
            // 先按 Qi 语义协调到形参类型（int↔float、ptr 句柄等），再补 C ABI 加宽。
            let v = self.coerce_to_type(v, vt, pt)?;
            let v = match pt {
                // 布尔：i1 → i64（C 侧当 int）。协调后若仍是窄整数则加宽。
                QiType::Bool => {
                    let iv = v.into_int_value();
                    if iv.get_type().get_bit_width() < 64 {
                        self.builder
                            .build_int_z_extend(iv, i64t, "b2i64")
                            .map_err(|e| e.to_string())?
                            .into()
                    } else {
                        v
                    }
                }
                _ => v,
            };
            // 标了 C 32 位的形参：i64 → i32 截断（C 侧本来就只看低 32 位）。
            let v = if param_w.is_some() {
                let iv = v.into_int_value();
                if iv.get_type().get_bit_width() > 32 {
                    self.builder
                        .build_int_truncate(iv, self.ctx.i32_type(), "c_i32arg")
                        .map_err(|e| e.to_string())?
                        .into()
                } else {
                    v
                }
            } else {
                v
            };
            args.push(v.into());
        }

        let cs = self
            .builder
            .build_call(f, &args, "cffi")
            .map_err(|e| e.to_string())?;

        // C 侧是 32 位的返回值：i32 → i64 扩展后才是 qi 的 整数。
        // 符号性必须照 C 声明来 —— `int` 用 sext（-1 才是 -1），`unsigned` 用 zext。
        if let Some(width) = width_table.as_ref().and_then(|(_, r)| *r) {
            let rv = cs
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| "外部函数应有返回值".to_string())?
                .into_int_value();
            let ext = match width {
                CIntWidth::I32 => self.builder.build_int_s_extend(rv, i64t, "c_i32ret_s"),
                CIntWidth::U32 => self.builder.build_int_z_extend(rv, i64t, "c_i32ret_u"),
            }
            .map_err(|e| e.to_string())?;
            return Ok(Some((ext.into(), QiType::Int)));
        }

        match sig.ret {
            QiType::Void => Ok(None),
            QiType::Bool => {
                // C 返回 int(i64) → 截回 i1（!= 0）。
                let rv = cs
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "外部函数应有返回值".to_string())?
                    .into_int_value();
                let b = self
                    .builder
                    .build_int_compare(inkwell::IntPredicate::NE, rv, i64t.const_zero(), "c2bool")
                    .map_err(|e| e.to_string())?;
                Ok(Some((b.into(), QiType::Bool)))
            }
            // char* 返回：C 给的裸指针拷贝进 Qi 拥有的堆串（rc=1，带 magic header），
            // 全程 ARC 安全（原 C 内存不碰）。null → 空串。
            QiType::String => {
                let raw = cs
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "外部函数应返回 char*".to_string())?;
                let copyf = self
                    .module
                    .get_function("qi_string_from_cstr")
                    .ok_or_else(|| "运行时函数未声明: qi_string_from_cstr".to_string())?;
                let owned = self
                    .builder
                    .build_call(copyf, &[raw.into()], "cstr2qi")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_string_from_cstr 未返回".to_string())?;
                Ok(Some((owned, QiType::String)))
            }
            // 小结构体按值返回：C 给的 LLVM struct 值 store 进新 qi_obj 堆结构体（带 ARC header）。
            QiType::Struct(idx) => {
                let rv = cs
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "外部函数应返回结构体".to_string())?;
                let p = self.extern_unpack_struct_ret(rv, idx)?;
                Ok(Some((p.into(), QiType::Struct(idx))))
            }
            other => {
                let rv = cs
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "外部函数应有返回值".to_string())?;
                Ok(Some((rv, other)))
            }
        }
    }

    /// 小结构体实参装配：a 求值成 Qi 堆结构体(idx)，逐字段 load 组成按值 LLVM struct。
    /// 布尔字段 i1→i64 加宽；整数/浮点直读。
    fn extern_pack_struct_arg(
        &mut self,
        a: &crate::parser::ast::AstNode,
        idx: u32,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        let (v, vt) = self
            .emit_with_expected(a, Some(QiType::Struct(idx)))?
            .ok_or_else(|| "外部结构体实参无值".to_string())?;
        let arg_idx = vt.struct_index().ok_or_else(|| {
            format!(
                "外部函数结构体实参类型不符（期望结构体 {}，实为 {:?}）",
                idx, vt
            )
        })?;
        if arg_idx != idx {
            return Err(format!(
                "外部函数结构体实参类型不符（期望结构体索引 {}，实为 {}）",
                idx, arg_idx
            ));
        }
        let base = v.into_pointer_value();
        let heap_st = self.get_struct_llvm(idx)?;
        let byval_ty = self.extern_struct_llvm(idx);
        let i64t = self.ctx.i64_type();
        let field_types = self
            .symbol
            .struct_info(idx)
            .map(|s| s.field_types.clone())
            .unwrap_or_default();
        let field_name = self
            .symbol
            .struct_info(idx)
            .map(|s| s.field_name.clone())
            .unwrap_or_default();
        let mut agg = byval_ty.get_undef();
        for (fi, ft) in field_types.iter().enumerate() {
            let name = field_name.get(fi).map(|s| s.as_str()).unwrap_or("f");
            let fptr = self.field_ptr(base, heap_st, fi as u32, name)?;
            let llvmt = self
                .llvm_basic_type(*ft)
                .ok_or_else(|| "结构体字段类型无效".to_string())?;
            let mut fv = self
                .builder
                .build_load(llvmt, fptr, "sf")
                .map_err(|e| e.to_string())?;
            if *ft == QiType::Bool {
                let iv = fv.into_int_value();
                if iv.get_type().get_bit_width() < 64 {
                    fv = self
                        .builder
                        .build_int_z_extend(iv, i64t, "b2i64")
                        .map_err(|e| e.to_string())?
                        .into();
                }
            }
            agg = self
                .builder
                .build_insert_value(agg, fv, fi as u32, "ins")
                .map_err(|e| e.to_string())?
                .into_struct_value();
        }
        Ok(agg.into())
    }

    /// C 回调实参：只接受无捕获的顶层函数名，取其裸 LLVM 函数指针。
    /// 有捕获闭包 / 闭包变量 → 人话报错（C 无处放 env）。
    ///
    /// 顶层具名函数在 LLVM 里是真符号、真代码地址，且 Qi 的调用约定就是 C ABI
    /// （整数/布尔 → i64、浮点数 → f64、指针 → void*），所以裸地址可以直接交给 C。
    /// 闭包不行：闭包值是「env 对象地址」，不是代码指针，C 一 call 就是 SIGBUS。
    ///
    /// 传进来的 声明idx 是 `外部` 块里那个函数类型参数的签名索引 —— 拿它跟被传函数的
    /// 真实签名逐位比对。不比对的话，把一元函数塞给 C 的二元回调能默默编译过，
    /// C 按两个参数调用，第二个实参落在没人写过的寄存器上 → 用垃圾地址解引用。
    fn extern_fn_ptr_arg(
        &mut self,
        a: &crate::parser::ast::AstNode,
        callee: &str,
        decl_idx: u32,
    ) -> Result<inkwell::values::PointerValue<'ctx>, String> {
        use crate::parser::ast::AstNode;
        let decl = self
            .symbol
            .fn_value_sig(decl_idx)
            .cloned()
            .ok_or_else(|| format!("外部函数 {} 的回调签名缺失", callee))?;
        if let AstNode::IdentExpr(id) = a {
            // 必须是顶层函数（不是持有闭包的局部/全局变量）
            let is_local =
                self.var_table.contains_key(&id.name) || self.global_vars.contains_key(&id.name);
            if !is_local {
                // 按声明的形参个数解析：重载函数也能据此选中元数相符的那个。
                if let Some((f, actual_sig)) = self.try_resolve_user_fn(&id.name, decl.params.len())
                {
                    if let Some(actual_sig) = actual_sig {
                        self.validate_callback_arg_sig(callee, &id.name, &decl, &actual_sig)?;
                    }
                    return Ok(f.as_global_value().as_pointer_value());
                }
            }
            return Err(format!(
                "外部函数 {} 的回调实参 {} 不是无捕获顶层函数 —— \
                 C 回调只能传裸函数指针，有捕获的闭包 / 闭包变量无处安放 env。\
                 带状态请改用 C 库的 userdata 参数模式（把状态放进 指针，由 C 回传给回调）。",
                callee, id.name
            ));
        }
        Err(format!(
            "外部函数 {} 的回调实参必须是无捕获顶层函数名（不能是闭包字面量 / 表达式）。\
             带状态请改用 C 库的 userdata 参数模式。",
            callee
        ))
    }

    /// 被传函数的真实签名 vs `外部` 块里声明的回调签名：元数必须相等，
    /// 每个形参与返回必须落在同一个 C ABI 槽（见 外部abi槽）。
    fn validate_callback_arg_sig(
        &self,
        callee: &str,
        fn_name: &str,
        decl: &FnSignature,
        actual_sig: &FnSignature,
    ) -> Result<(), String> {
        if decl.params.len() != actual_sig.params.len() {
            return Err(format!(
                "外部函数 {} 的回调实参 {} 元数不符 —— 声明要 {} 个参数，{} 有 {} 个。\
                 C 按声明的个数调用，多出来的形参会读到没人写过的寄存器。",
                callee,
                fn_name,
                decl.params.len(),
                fn_name,
                actual_sig.params.len()
            ));
        }
        for (i, (expected, actual)) in decl.params.iter().zip(actual_sig.params.iter()).enumerate()
        {
            if Self::extern_abi_slots(*expected) != Self::extern_abi_slots(*actual) {
                return Err(format!(
                    "外部函数 {} 的回调实参 {} 第 {} 个形参类型不符 —— \
                     声明是 {}，{} 收的是 {}。两者 C ABI 槽不同，不能互换。",
                    callee,
                    fn_name,
                    i + 1,
                    self.symbol.type_name(*expected),
                    fn_name,
                    self.symbol.type_name(*actual)
                ));
            }
        }
        // 返回：空↔非空绝不能混（C 会去读一个没人写的返回寄存器）。
        // 非空之间按槽比对。
        let (expected_slot, actual_slot) = (
            Self::extern_abi_slots(decl.ret),
            Self::extern_abi_slots(actual_sig.ret),
        );
        if expected_slot != actual_slot {
            return Err(format!(
                "外部函数 {} 的回调实参 {} 返回类型不符 —— 声明是 {}，{} 返回 {}。",
                callee,
                fn_name,
                self.symbol.type_name(decl.ret),
                fn_name,
                self.symbol.type_name(actual_sig.ret)
            ));
        }
        Ok(())
    }

    /// 小结构体返回拆解：C 给的按值 LLVM struct 存进新 qi_obj 堆结构体（带 ARC header），
    /// 返回堆指针（类型 结构体(idx)，OWNED rc=1）。布尔字段 i64→i1 截断。
    fn extern_unpack_struct_ret(
        &mut self,
        rv: BasicValueEnum<'ctx>,
        idx: u32,
    ) -> Result<inkwell::values::PointerValue<'ctx>, String> {
        let heap_st = self.get_struct_llvm(idx)?;
        let field_types = self
            .symbol
            .struct_info(idx)
            .map(|s| s.field_types.clone())
            .unwrap_or_default();
        let field_name = self
            .symbol
            .struct_info(idx)
            .map(|s| s.field_name.clone())
            .unwrap_or_default();
        let size = self
            .ctx
            .i64_type()
            .const_int((field_types.len() as u64) * 8, false);
        let alloc_name = if self.arc_enabled() {
            "qi_obj_alloc"
        } else {
            "qi_runtime_alloc"
        };
        let alloc = self
            .module
            .get_function(alloc_name)
            .ok_or_else(|| format!("运行时函数未声明: {}", alloc_name))?;
        let base = self
            .builder
            .build_call(alloc, &[size.into()], "cstructmem")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "结构体分配未返回指针".to_string())?
            .into_pointer_value();
        let sv = rv.into_struct_value();
        for (fi, ft) in field_types.iter().enumerate() {
            let name = field_name.get(fi).map(|s| s.as_str()).unwrap_or("f");
            let mut fv = self
                .builder
                .build_extract_value(sv, fi as u32, "ex")
                .map_err(|e| e.to_string())?;
            if *ft == QiType::Bool {
                let iv = fv.into_int_value();
                let b = self
                    .builder
                    .build_int_compare(
                        inkwell::IntPredicate::NE,
                        iv,
                        self.ctx.i64_type().const_zero(),
                        "c2bool",
                    )
                    .map_err(|e| e.to_string())?;
                fv = b.into();
            }
            let fptr = self.field_ptr(base, heap_st, fi as u32, name)?;
            self.builder
                .build_store(fptr, fv)
                .map_err(|e| e.to_string())?;
        }
        Ok(base)
    }
}
