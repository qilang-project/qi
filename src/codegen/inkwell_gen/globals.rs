//! 模块顶层全局变量 / 常量降级。
//!
//! Qi 的全局是「每文件」的，但合并成单 LLVM 模块后同名会撞 —— 三项目里全局名各文件
//! 唯一（_连接/_基址/端口/主机…），故简单幂等（同名跳过重复登记）即可。
//!
//! 表示：每个全局 → LLVM global（先零初始化）。初值在 main 序言里 `生成表达式` 后 store
//! （字符串字面量也走序言 store，省去 const ptr initializer 的麻烦）。
//! 读写：`表达式.rs` 的标识符 / 赋值分支在 变量表(局部) miss 后 fallback 到 全局变量表。

use super::ownership::is_rc_type;
use super::type_check::infer_expr_type;
use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{AstNode, Program};

impl<'ctx> CodegenBackend<'ctx> {
    /// 登记所有模块顶层的全局变量 / 常量（零初始化 + 进符号表全局作用域）。
    /// 必须在函数体生成之前跑，否则函数里引用全局会定型不到。
    pub(super) fn register_globals(&mut self, program: &Program) -> Result<(), String> {
        for stmt in &program.statements {
            if let AstNode::VarDecl(vd) = stmt {
                // 丢弃绑定不建全局槽
                if vd.name == "_" {
                    continue;
                }
                // 幂等：同名全局已登记则跳过（跨文件合并）
                if self.global_vars.contains_key(&vd.name) {
                    continue;
                }
                // 定型：注解优先（结构体感知），否则由初值推断
                let annot_type = vd
                    .type_annotation
                    .as_ref()
                    .map(|t| self.symbol.resolve_type(t));
                let init_type = vd
                    .initializer
                    .as_ref()
                    .map(|init| infer_expr_type(init, &self.symbol));
                let ty = match (annot_type, init_type) {
                    (Some(t), _) if t != QiType::Unknown => t,
                    (_, Some(t)) if t != QiType::Unknown => t,
                    _ => QiType::Int,
                };

                let llvmt = self
                    .llvm_basic_type(ty)
                    .ok_or_else(|| format!("全局 {} 类型无效", vd.name))?;
                let g = self.module.add_global(llvmt, None, &vd.name);
                g.set_initializer(&llvmt.const_zero());
                self.global_vars.insert(vd.name.clone(), (g, ty));
                // 进符号表全局作用域（作用域栈底），供类型检查器在任意函数里定型
                self.symbol.declare_global(&vd.name, ty);
            }
        }
        Ok(())
    }

    /// 在 main 序言里初始化所有带初值的全局：`生成表达式(init)` → store 到 global。
    /// 调用点：`生成入口` 里、进入 body 之前。
    pub(super) fn emit_global_inits(&mut self, programs: &[Program]) -> Result<(), String> {
        let saved_pkg = self.current_pkg.clone();
        let saved_file = self.current_file.clone();
        for program in programs {
            self.set_current_program(program);
            for stmt in &program.statements {
                if let AstNode::VarDecl(vd) = stmt {
                    let init = match &vd.initializer {
                        Some(i) => i,
                        None => continue,
                    };
                    if vd.name == "_" {
                        if let Some((v, t)) = self.emit_expr(init)? {
                            self.arc_release_if_owned(v, t, init);
                        }
                        continue;
                    }
                    let (g, gt) = match self.global_vars.get(&vd.name) {
                        Some(x) => (x.0, x.1),
                        None => continue,
                    };
                    // 幂等：同名全局只初始化一次（用一个已见集合防重复 store）
                    if self.initialized_globals.contains(&vd.name) {
                        continue;
                    }
                    self.initialized_globals.insert(vd.name.clone());

                    let (mut v, vt) = self
                        .emit_expr(init)?
                        .ok_or_else(|| format!("全局 {} 初值无值", vd.name))?;
                    if gt.is_float() && !vt.is_float() {
                        v = self
                            .builder
                            .build_signed_int_to_float(
                                v.into_int_value(),
                                self.ctx.f64_type(),
                                "sitofp",
                            )
                            .map_err(|e| e.to_string())?
                            .into();
                    }
                    // ARC：RC 值（字符串/结构体/数组）存进全局（程序生命周期，
                    // 永不释放）—— BORROWED retain / OWNED 转移；无需释放旧值
                    // （zeroinit，只初始化一次）
                    if self.arc_enabled() && v.is_pointer_value() {
                        self.arc_store_rc_slot(v, init, gt);
                    }
                    self.builder
                        .build_store(g.as_pointer_value(), v)
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        self.activate_program_context(saved_pkg, saved_file);
        Ok(())
    }

    /// main 出口（每个 ret 之前，仅入口函数）：release 全局变量表里所有 RC 类型
    /// （字符串/结构体/数组/闭包/装箱枚举）。全局初始化时 弧存入槽2 已 retain/转移 +1，
    /// 出口 release -1 归零，QI_RC_REPORT 不再报活跃对象泄漏。
    /// 全局 zeroinit（未初始化则为 null），release(null) 安全；main 多个 ret 路径
    /// 运行期只走一条，逐条释放不会 double-free。
    pub(super) fn arc_release_globals(&mut self) -> Result<(), String> {
        if !self.arc_enabled() {
            return Ok(());
        }
        // 全局变量表是 HashMap，按名字排序定序 —— 否则 release 序列跟着随机哈希种子走，
        // 同一个文件连编两次产物不同（同 所有权.rs 弧释放局部）。各槽独立 release，顺序不影响语义。
        let mut named: Vec<(&String, inkwell::values::PointerValue<'ctx>, QiType)> = self
            .global_vars
            .iter()
            .filter(|(_, (_, t))| is_rc_type(*t))
            .map(|(nm, (g, t))| (nm, g.as_pointer_value(), *t))
            .collect();
        named.sort_by(|a, b| a.0.cmp(b.0));
        let slots: Vec<(inkwell::values::PointerValue<'ctx>, QiType)> =
            named.into_iter().map(|(_, p, t)| (p, t)).collect();
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        for (p, t) in slots {
            let v = self
                .builder
                .build_load(ptrt, p, "arc.global.exit")
                .map_err(|e| e.to_string())?;
            self.arc_release_any(v, t);
        }
        Ok(())
    }
}
