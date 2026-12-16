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
            if let AstNode::变量声明(vd) = stmt {
                // 幂等：同名全局已登记则跳过（跨文件合并）
                if self.全局变量表.contains_key(&vd.name) {
                    continue;
                }
                // 定型：注解优先（结构体感知），否则由初值推断
                let 注解类型 = vd
                    .type_annotation
                    .as_ref()
                    .map(|t| self.符号.resolve_type(t));
                let 初值类型 = vd
                    .initializer
                    .as_ref()
                    .map(|init| infer_expr_type(init, &self.符号));
                let 类型 = match (注解类型, 初值类型) {
                    (Some(t), _) if t != QiType::未知 => t,
                    (_, Some(t)) if t != QiType::未知 => t,
                    _ => QiType::整数,
                };

                let llvmt = self
                    .llvm_basic_type(类型)
                    .ok_or_else(|| format!("全局 {} 类型无效", vd.name))?;
                let g = self.module.add_global(llvmt, None, &vd.name);
                g.set_initializer(&llvmt.const_zero());
                self.全局变量表.insert(vd.name.clone(), (g, 类型));
                // 进符号表全局作用域（作用域栈底），供类型检查器在任意函数里定型
                self.符号.declare_global(&vd.name, 类型);
            }
        }
        Ok(())
    }

    /// 在 main 序言里初始化所有带初值的全局：`生成表达式(init)` → store 到 global。
    /// 调用点：`生成入口` 里、进入 body 之前。
    pub(super) fn emit_global_inits(&mut self, programs: &[Program]) -> Result<(), String> {
        for program in programs {
            for stmt in &program.statements {
                if let AstNode::变量声明(vd) = stmt {
                    let init = match &vd.initializer {
                        Some(i) => i,
                        None => continue,
                    };
                    let (g, gt) = match self.全局变量表.get(&vd.name) {
                        Some(x) => (x.0, x.1),
                        None => continue,
                    };
                    // 幂等：同名全局只初始化一次（用一个已见集合防重复 store）
                    if self.已初始化全局.contains(&vd.name) {
                        continue;
                    }
                    self.已初始化全局.insert(vd.name.clone());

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
        let mut 具名: Vec<(&String, inkwell::values::PointerValue<'ctx>, QiType)> = self
            .全局变量表
            .iter()
            .filter(|(_, (_, t))| is_rc_type(*t))
            .map(|(名, (g, t))| (名, g.as_pointer_value(), *t))
            .collect();
        具名.sort_by(|a, b| a.0.cmp(b.0));
        let 槽们: Vec<(inkwell::values::PointerValue<'ctx>, QiType)> =
            具名.into_iter().map(|(_, p, t)| (p, t)).collect();
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        for (p, t) in 槽们 {
            let v = self
                .builder
                .build_load(ptrt, p, "arc.global.exit")
                .map_err(|e| e.to_string())?;
            self.arc_release_any(v, t);
        }
        Ok(())
    }
}
