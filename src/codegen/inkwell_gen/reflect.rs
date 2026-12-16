//! 运行时反射元数据 emit —— 编译期把用户函数 / 结构体 / 枚举 的定义登记进
//! 运行时反射注册表，让运行中的 Qi 程序（尤其内置 AI Agent）能自省「有哪些工具」。
//!
//! ## 怎么 emit
//! 在 `main` 序言里（用户 `入口()` 体运行之前）为每个用户函数生成一条
//! `qi_reflect_register_function(名, 签名文本)` 调用；结构体 / 枚举同理。名字与描述
//! 文本用 `emit_immortal_string`（immortal 全局常量、按内容去重），运行时侧
//! （reflect_ffi.rs）`to_string` 各存一份自有 String，不持有生成代码的指针。
//!
//! ## 为什么放 main 序言而非 global_ctors
//! 可执行程序当前不生成 `@llvm.global_ctors`（那是反向 FFI 库模式的自初始化用），
//! 单 module 里 `global_ctors` 只能有一条，与库模式冲突。放 main 序言零冲突、
//! 时序明确（早于任何用户代码），且库模式（插件）自身不需要自省，天然不受影响。
//!
//! ## 登记范围与确定性
//! 登记 `符号.函数` 里的用户函数（排除 `外部` C 函数与 `入口` 自身），按名字排序
//! 保证跨运行输出稳定。结构体 / 枚举按注册表索引序（即声明序）。

use super::types::{ElemType, QiType};
use super::CodegenBackend;

impl<'ctx> CodegenBackend<'ctx> {
    /// 声明反射注册运行时原型（3 个 `(ptr, ptr) -> void`）。幂等，随 声明运行时 调用。
    pub(super) fn declare_reflect_runtime(&self) {
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let recv_two_ptrs = self
            .ctx
            .void_type()
            .fn_type(&[ptrt.into(), ptrt.into()], false);
        for nm in [
            "qi_reflect_register_function",
            "qi_reflect_register_struct",
            "qi_reflect_register_enum",
        ] {
            if self.module.get_function(nm).is_none() {
                self.module.add_function(nm, recv_two_ptrs, None);
            }
        }
    }

    /// 在 main 入口序言里 emit 全部反射登记调用（须已 position 到 main 的 entry 块）。
    pub(super) fn emit_reflect_registration(&mut self) -> Result<(), String> {
        // ── 函数：名 + "参数类型, ... -> 返回类型" ──
        // HashMap 迭代无序 → 收集后按名字排序，输出跨运行确定。
        let mut fn_item: Vec<(String, String)> = Vec::new();
        {
            let mut name_list: Vec<String> = self
                .symbol
                .func
                .keys()
                .filter(|n| n.as_str() != "入口" && !self.symbol.extern_fn.contains(*n))
                .cloned()
                .collect();
            name_list.sort();
            for nm in name_list {
                if let Some(sig) = self.symbol.func.get(&nm) {
                    let params: Vec<String> = sig
                        .params
                        .iter()
                        .map(|t| self.type_display_name(*t))
                        .collect();
                    let ret = self.type_display_name(sig.ret);
                    let text = if params.is_empty() {
                        format!("() -> {}", ret)
                    } else {
                        format!("{} -> {}", params.join(", "), ret)
                    };
                    fn_item.push((nm, text));
                }
            }
        }

        // ── 结构体：名 + "字段:类型, ..." ──（按注册表索引序 = 声明序）
        let mut struct_item: Vec<(String, String)> = Vec::new();
        for s in &self.symbol.struct_def {
            let field: Vec<String> = s
                .field_name
                .iter()
                .zip(s.field_types.iter())
                .map(|(nm, t)| format!("{}:{}", nm, self.type_display_name(*t)))
                .collect();
            struct_item.push((s.name.clone(), field.join(", ")));
        }

        // ── 枚举：名 + "变体, ..." ──
        let mut enum_items: Vec<(String, String)> = Vec::new();
        for e in &self.symbol.enum_def {
            let variant: Vec<String> = e.variant.iter().map(|v| v.name.clone()).collect();
            enum_items.push((e.name.clone(), variant.join(", ")));
        }

        if fn_item.is_empty() && struct_item.is_empty() && enum_items.is_empty() {
            return Ok(());
        }

        self.emit_reflect_register_call("qi_reflect_register_function", &fn_item)?;
        self.emit_reflect_register_call("qi_reflect_register_struct", &struct_item)?;
        self.emit_reflect_register_call("qi_reflect_register_enum", &enum_items)?;
        Ok(())
    }

    fn emit_reflect_register_call(
        &mut self,
        runtime_name: &str,
        elem_item: &[(String, String)],
    ) -> Result<(), String> {
        if elem_item.is_empty() {
            return Ok(());
        }
        let f = self
            .module
            .get_function(runtime_name)
            .ok_or_else(|| format!("反射注册原型缺失: {}", runtime_name))?;
        for (nm, desc) in elem_item {
            let np = self.emit_immortal_string(nm, "qi.reflect.name")?;
            let dp = self.emit_immortal_string(desc, "qi.reflect.desc")?;
            self.builder
                .build_call(f, &[np.into(), dp.into()], "")
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Qi 类型 → 可读中文名（反射描述文本用）。复合类型给近似可读名。
    pub(super) fn type_display_name(&self, t: QiType) -> String {
        match t {
            QiType::Int => "整数".to_string(),
            QiType::Float => "浮点数".to_string(),
            QiType::Bool => "布尔".to_string(),
            QiType::String => "字符串".to_string(),
            QiType::Void => "空".to_string(),
            QiType::Pointer => "指针".to_string(),
            QiType::Struct(i) => self
                .symbol
                .struct_def
                .get(i as usize)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| "结构体".to_string()),
            QiType::Enum(i) | QiType::BoxedEnum(i) => self
                .symbol
                .enum_def
                .get(i as usize)
                .map(|e| e.name.clone())
                .unwrap_or_else(|| "枚举".to_string()),
            QiType::FnValue(_) => "函数".to_string(),
            QiType::Array(e) => format!("数组<{}>", self.elem_display_name(e)),
            QiType::Dict(_) => match t.dict_key_val() {
                Some((k, v)) => format!(
                    "字典<{}, {}>",
                    self.elem_display_name(k),
                    self.elem_display_name(v)
                ),
                None => "字典".to_string(),
            },
            QiType::Channel(e) => format!("通道<{}>", self.elem_display_name(e)),
            QiType::Future(e) => format!("未来<{}>", self.elem_display_name(e)),
            QiType::Unknown => "未知".to_string(),
        }
    }

    fn elem_display_name(&self, e: ElemType) -> String {
        self.type_display_name(e.scalar())
    }
}
