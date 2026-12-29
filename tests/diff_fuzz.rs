//! 差分模糊测试 —— 随机生成**良类型**的 qi 程序，比对三份答案。
//!
//! # 为什么是差分，不是崩溃 fuzz
//!
//! 这个编译器最难查的错不是崩，是**跑完了、退出码 0、答案是错的**。崩溃
//! fuzz 抓不到这一类：程序没崩，它就认为过了。所以这里换个路子 —— 生成
//! 程序的同时用一个 Rust 参考求值器算出**期望输出**，构造上就知道正确答案。
//!
//! 三份答案两两必须一致：
//!
//!   1. 参考求值器（纯 Rust，不碰编译器）
//!   2. `优化=无` 编译出来的可执行文件
//!   3. `优化=最大` 编译出来的可执行文件
//!
//! 1 vs 2 抓 codegen 本身译错；**2 vs 3 抓优化管线**（同一份源码两个优化级别
//! 跑出不同结果 = 一定有 miscompile，不需要知道谁对）。第二条特别便宜，
//! 却是一整类 bug 唯一的自动化出口。
//!
//! # 生成的子集，以及每条限制的理由
//!
//! 只生成 整数 与 布尔。**浮点数故意不生成**：`-O0` 和 `-O2` 下浮点结果
//! 合法地可以不同（重结合、FMA 合并），拿它做差分只会刷假红。
//!
//! - **除数只取非零字面量，且排除 -1**。LLVM 的 sdiv 除零是 UB，
//!   `i64::MIN / -1` 也是 UB —— UB 上的差分毫无意义，编译器怎么译都不算错。
//! - **函数只能调编号更小的函数**（f2 可以调 f0/f1，反之不行）。没有递归，
//!   构造上保证停机。
//! - **循环是计数器形式**：`只要 i < 上界 { …; i = i + 步长; }`，上界和步长都是
//!   正字面量，迭代次数有上限。求值器再加一道 3 万次的保险，撞上就丢弃这个
//!   程序（不算失败）—— 生成器有 bug 时不至于把测试挂死。
//! - **整数字面量一律非负**，负数由减法产生。省掉「qi 的一元负号怎么写」
//!   这个跟本测试无关的变量。
//!
//! `与`/`或` 短路，求值器用 Rust 的 `&&`/`||` 对齐 —— 这是本差分器跑出的
//! 第一个真发现（种子 777024：qi 当时**不短路**，教科书守卫
//! `如果 (d != 0 与 (100 / d) > 5)` 直接除零崩掉），编译器随后改了。
//!
//! 溢出**照生成不误**：实测 qi 的 `+ - *` 是二补数回绕
//! （`9223372036854775807 + 1` → `-9223372036854775808`），
//! 求值器用 `wrapping_*` 精确对齐，所以回绕路径也在覆盖里。
//!
//! # 跑
//!
//! 默认 `#[ignore]`，因为每个程序要编译链接两次，比整套单测还慢，
//! 不该拖慢 `cargo test`。走 `make fuzz`（已挂进 `make ci`），或者：
//!
//!   cargo test --release --test 差分模糊 -- --ignored --nocapture
//!
//! 程序个数用 `QI_FUZZ_COUNT` 调（默认 12），起始种子用 `QI_FUZZ_SEED`。
//! **种子固定** —— CI 每次跑同一批程序，红了就能原样复现；想要新覆盖面
//! 就换种子，而不是让它每次随机、红一次再也复现不出来。
//!
//! 失败时会把源码、期望、两个实际输出全打出来，并保留 .qi 文件路径。

use qi_compiler::config::{CompilerConfig, OptimizationLevel};
use qi_compiler::QiCompiler;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// ─────────────────────────── 随机数 ───────────────────────────

/// xorshift64*，自带而不用 rand crate：种子→程序必须**完全确定**，
/// 跨机器跨版本都是同一批程序，否则「CI 红了本地复现不出来」。
struct Dice(u64);

impl Dice {
    fn new_val(seed: u64) -> Self {
        // 先用 splitmix64 打散再进 xorshift。
        //
        // 第一版写的是 `骰子(种子 | 1)`（只为躲开「xorshift 卡死在 0」），
        // 结果 `777000 | 1 == 777001 | 1` —— **相邻的偶奇种子生成完全相同的
        // 程序**，一批 400 个实际只有 200 个不同的，白烧一半机时。
        // 逐程序打印耗时那行日志才让它现原形（连续两行源码行数一模一样）。
        let mut z = seed.wrapping_add(0x9E3779B97F4A7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^= z >> 31;
        Dice(if z == 0 { 1 } else { z })
    }
    fn next_val(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    /// [0, n) —— n 必须 > 0
    fn taken(&mut self, n: u64) -> u64 {
        self.next_val() % n
    }
    fn coin_flip(&mut self, one_in: u64) -> bool {
        self.taken(one_in) == 0
    }
}

// ─────────────────────────── 语法树 ───────────────────────────

#[derive(Clone)]
enum IntExpr {
    Literal(i64),
    Variable(String),
    Binary(Box<IntExpr>, OpKind, Box<IntExpr>),
    /// 除数只能是非零、非 -1 的字面量 —— 见模块文档
    Div(Box<IntExpr>, i64),
    Mod(Box<IntExpr>, i64),
    Call(usize, Vec<IntExpr>),
}

#[derive(Clone, Copy)]
enum OpKind {
    Add,
    Sub,
    Mul,
}

impl OpKind {
    fn symbol(self) -> &'static str {
        match self {
            OpKind::Add => "+",
            OpKind::Sub => "-",
            OpKind::Mul => "*",
        }
    }
    fn calc_op(self, first_val: i64, second_val: i64) -> i64 {
        match self {
            OpKind::Add => first_val.wrapping_add(second_val),
            OpKind::Sub => first_val.wrapping_sub(second_val),
            OpKind::Mul => first_val.wrapping_mul(second_val),
        }
    }
}

#[derive(Clone)]
enum BoolExpr {
    Cmp(IntExpr, CmpOp, IntExpr),
    And(Box<BoolExpr>, Box<BoolExpr>),
    Or(Box<BoolExpr>, Box<BoolExpr>),
}

#[derive(Clone, Copy)]
enum CmpOp {
    Eq,
    Neq,
    Lt,
    Gt,
    NotGt,
    NotLt,
}

impl CmpOp {
    fn symbol(self) -> &'static str {
        match self {
            CmpOp::Eq => "==",
            CmpOp::Neq => "!=",
            CmpOp::Lt => "<",
            CmpOp::Gt => ">",
            CmpOp::NotGt => "<=",
            CmpOp::NotLt => ">=",
        }
    }
    fn pred_op(self, first_val: i64, second_val: i64) -> bool {
        match self {
            CmpOp::Eq => first_val == second_val,
            CmpOp::Neq => first_val != second_val,
            CmpOp::Lt => first_val < second_val,
            CmpOp::Gt => first_val > second_val,
            CmpOp::NotGt => first_val <= second_val,
            CmpOp::NotLt => first_val >= second_val,
        }
    }
}

#[derive(Clone)]
enum Stmt {
    Decl(String, IntExpr),
    Assign(String, IntExpr),
    Branch(BoolExpr, Vec<Stmt>, Vec<Stmt>),
    /// 计数循环：`只要 <计数器> < <上界> { <体>; <计数器> = <计数器> + <步长>; }`
    Loop {
        counter: String,
        upper_bound: i64,
        step_val: i64,
        body: Vec<Stmt>,
    },
    Print(IntExpr),
}

struct FnDef {
    seq_idx: usize,
    formal_params: Vec<String>,
    body: Vec<Stmt>,
    ret: IntExpr,
}

struct FuzzProgram {
    fn_table: Vec<FnDef>,
    main_body: Vec<Stmt>,
}

// ─────────────────────────── 生成 ───────────────────────────

struct Generator<'a> {
    rng: &'a mut Dice,
    /// 当前作用域里可读的整数变量名
    visible_vars: Vec<String>,
    /// **可读但不许赋值**的名字 —— 目前只有循环计数器。
    ///
    /// 循环体里给计数器赋值是合法 qi，但那样循环可以永不终止，而永不终止的
    /// 程序对差分测试没有任何价值：参考求值器撞保险丝丢弃，编译出来的那份
    /// 却会把 harness 挂死在 Command::output 上。与其事后靠超时收拾，
    /// 不如构造上就不生成。
    no_assign: Vec<String>,
    /// 已经生成好的函数（序号 → 形参个数），只允许调用这些 —— 保证无递归
    existing_fn: Vec<usize>,
    next_var_id: usize,
}

impl Generator<'_> {
    fn new_var_name(&mut self) -> String {
        let n = self.next_var_id;
        self.next_var_id += 1;
        format!("v{}", n)
    }

    /// 非零、非 -1 的除数
    fn safe_divisor(&mut self) -> i64 {
        let a = (self.rng.taken(60) + 2) as i64; // 2..=61
        if self.rng.coin_flip(2) {
            -a
        } else {
            a
        }
    }

    fn int_ast(&mut self, depth: u32) -> IntExpr {
        // 到底了就只出叶子，否则表达式会指数膨胀
        if depth == 0 || self.rng.coin_flip(3) {
            return if !self.visible_vars.is_empty() && self.rng.coin_flip(2) {
                let i = self.rng.taken(self.visible_vars.len() as u64) as usize;
                IntExpr::Variable(self.visible_vars[i].clone())
            } else {
                // 偶尔来个极大值，把回绕路径打进去
                let v = if self.rng.coin_flip(12) {
                    (i64::MAX as u64 - self.rng.taken(3)) as i64
                } else {
                    self.rng.taken(200) as i64
                };
                IntExpr::Literal(v)
            };
        }
        match self.rng.taken(10) {
            0..=4 => {
                let sym = match self.rng.taken(3) {
                    0 => OpKind::Add,
                    1 => OpKind::Sub,
                    _ => OpKind::Mul,
                };
                let lhs = self.int_ast(depth - 1);
                let rhs = self.int_ast(depth - 1);
                IntExpr::Binary(Box::new(lhs), sym, Box::new(rhs))
            }
            5..=6 => {
                let lhs = self.int_ast(depth - 1);
                let d = self.safe_divisor();
                IntExpr::Div(Box::new(lhs), d)
            }
            7 => {
                let lhs = self.int_ast(depth - 1);
                let d = self.safe_divisor();
                IntExpr::Mod(Box::new(lhs), d)
            }
            _ => {
                if self.existing_fn.is_empty() {
                    let lhs = self.int_ast(depth - 1);
                    let rhs = self.int_ast(depth - 1);
                    return IntExpr::Binary(Box::new(lhs), OpKind::Add, Box::new(rhs));
                }
                let i = self.rng.taken(self.existing_fn.len() as u64) as usize;
                let (seq_idx, arity) = (i, self.existing_fn[i]);
                let args: Vec<IntExpr> = (0..arity).map(|_| self.int_ast(depth - 1)).collect();
                IntExpr::Call(seq_idx, args)
            }
        }
    }

    fn bool_ast(&mut self, depth: u32) -> BoolExpr {
        if depth == 0 || self.rng.coin_flip(2) {
            let sym = match self.rng.taken(6) {
                0 => CmpOp::Eq,
                1 => CmpOp::Neq,
                2 => CmpOp::Lt,
                3 => CmpOp::Gt,
                4 => CmpOp::NotGt,
                _ => CmpOp::NotLt,
            };
            let lhs = self.int_ast(2);
            let rhs = self.int_ast(2);
            return BoolExpr::Cmp(lhs, sym, rhs);
        }
        let lhs = self.bool_ast(depth - 1);
        let rhs = self.bool_ast(depth - 1);
        if self.rng.coin_flip(2) {
            BoolExpr::And(Box::new(lhs), Box::new(rhs))
        } else {
            BoolExpr::Or(Box::new(lhs), Box::new(rhs))
        }
    }

    fn stmt_block(&mut self, stmt_count: usize, depth: u32) -> Vec<Stmt> {
        let saved_state = self.visible_vars.clone();
        let mut out: Vec<Stmt> = Vec::new();
        for _ in 0..stmt_count {
            out.push(self.single_stmt(depth));
        }
        // 块内声明的变量不该泄漏到块外
        self.visible_vars = saved_state;
        out
    }

    /// 可以出现在赋值左边的名字：可见的，减去计数器
    fn assignable_list(&self) -> Vec<String> {
        self.visible_vars
            .iter()
            .filter(|n| !self.no_assign.contains(n))
            .cloned()
            .collect()
    }

    fn single_stmt(&mut self, depth: u32) -> Stmt {
        let assignable = self.assignable_list();
        match self.rng.taken(10) {
            0..=3 => {
                let e = self.int_ast(3);
                let nm = self.new_var_name();
                self.visible_vars.push(nm.clone());
                Stmt::Decl(nm, e)
            }
            4..=5 if !assignable.is_empty() => {
                let i = self.rng.taken(assignable.len() as u64) as usize;
                let nm = assignable[i].clone();
                let e = self.int_ast(3);
                Stmt::Assign(nm, e)
            }
            6..=7 if depth > 0 => {
                let c = self.bool_ast(1);
                let then_count = 1 + self.rng.taken(2) as usize;
                let then_branch = self.stmt_block(then_count, depth - 1);
                let else_count = 1 + self.rng.taken(2) as usize;
                let else_branch = self.stmt_block(else_count, depth - 1);
                Stmt::Branch(c, then_branch, else_branch)
            }
            8 if depth > 0 => {
                // 计数器在发射时是循环**外面**那一层的 变量 声明，所以它出了
                // 循环还看得见；但**体内不许给它赋值**，否则循环可能不终止。
                let counter = self.new_var_name();
                self.visible_vars.push(counter.clone());
                self.no_assign.push(counter.clone());
                let body_len = 1 + self.rng.taken(2) as usize;
                let body = self.stmt_block(body_len, depth - 1);
                self.no_assign.pop();
                Stmt::Loop {
                    counter,
                    upper_bound: (self.rng.taken(12) + 1) as i64,
                    step_val: (self.rng.taken(3) + 1) as i64,
                    body,
                }
            }
            _ => {
                let e = self.int_ast(3);
                Stmt::Print(e)
            }
        }
    }
}

fn gen_program(roll: &mut Dice) -> FuzzProgram {
    let num_fns = roll.taken(3) as usize; // 0..=2
    let mut fn_table: Vec<FnDef> = Vec::new();
    let mut existing_fn: Vec<usize> = Vec::new();

    for seq_idx in 0..num_fns {
        let arity = roll.taken(3) as usize; // 0..=2
        let formal_params: Vec<String> = (0..arity).map(|i| format!("p{}", i)).collect();
        let mut g = Generator {
            rng: roll,
            visible_vars: formal_params.clone(),
            no_assign: Vec::new(),
            existing_fn: existing_fn.clone(),
            next_var_id: 0,
        };
        let body_len = 1 + g.rng.taken(3) as usize;
        let body = g.stmt_block(body_len, 2);
        // 返回值在形参环境里算（块内声明的已经出栈了）
        let mut g2 = Generator {
            rng: roll,
            visible_vars: formal_params.clone(),
            no_assign: Vec::new(),
            existing_fn: existing_fn.clone(),
            next_var_id: 100,
        };
        let ret = g2.int_ast(3);
        fn_table.push(FnDef {
            seq_idx,
            formal_params,
            body,
            ret,
        });
        existing_fn.push(arity);
    }

    let mut g = Generator {
        rng: roll,
        visible_vars: Vec::new(),
        no_assign: Vec::new(),
        existing_fn,
        next_var_id: 0,
    };
    // 至少有一条打印，否则这个程序什么都没验到
    let main_stmt_count = 3 + g.rng.taken(4) as usize;
    let mut main_body = g.stmt_block(main_stmt_count, 2);
    let e = g.int_ast(3);
    main_body.push(Stmt::Print(e));
    FuzzProgram {
        fn_table,
        main_body,
    }
}

// ─────────────────────────── 发射 qi 源码 ───────────────────────────

fn emit_int_expr(e: &IntExpr, out: &mut String) {
    match e {
        IntExpr::Literal(v) => {
            // 只发非负字面量（生成器保证），负数由减法产生
            out.push_str(&v.to_string());
        }
        IntExpr::Variable(nm) => out.push_str(nm),
        IntExpr::Binary(lhs, sym, rhs) => {
            out.push('(');
            emit_int_expr(lhs, out);
            out.push_str(&format!(" {} ", sym.symbol()));
            emit_int_expr(rhs, out);
            out.push(')');
        }
        IntExpr::Div(lhs, d) => {
            out.push('(');
            emit_int_expr(lhs, out);
            out.push_str(" / ");
            emit_divisor(*d, out);
            out.push(')');
        }
        IntExpr::Mod(lhs, d) => {
            out.push('(');
            emit_int_expr(lhs, out);
            out.push_str(" % ");
            emit_divisor(*d, out);
            out.push(')');
        }
        IntExpr::Call(seq_idx, args) => {
            out.push_str(&format!("f{}(", seq_idx));
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_int_expr(a, out);
            }
            out.push(')');
        }
    }
}

/// 负除数写成 `(0 - N)` —— 不去碰「一元负号该怎么写」这个跟本测试无关的问题
fn emit_divisor(d: i64, out: &mut String) {
    if d < 0 {
        out.push_str(&format!("(0 - {})", -d));
    } else {
        out.push_str(&d.to_string());
    }
}

fn emit_bool_expr(b: &BoolExpr, out: &mut String) {
    match b {
        BoolExpr::Cmp(lhs, sym, rhs) => {
            emit_int_expr(lhs, out);
            out.push_str(&format!(" {} ", sym.symbol()));
            emit_int_expr(rhs, out);
        }
        BoolExpr::And(lhs, rhs) => {
            out.push('(');
            emit_bool_expr(lhs, out);
            out.push_str(" 且 ");
            emit_bool_expr(rhs, out);
            out.push(')');
        }
        BoolExpr::Or(lhs, rhs) => {
            out.push('(');
            emit_bool_expr(lhs, out);
            out.push_str(" 或 ");
            emit_bool_expr(rhs, out);
            out.push(')');
        }
    }
}

fn emit_stmt(s: &Stmt, indent: usize, out: &mut String) {
    let empty = " ".repeat(indent);
    match s {
        Stmt::Decl(nm, e) => {
            out.push_str(&format!("{}变量 {}: 整数 = ", empty, nm));
            emit_int_expr(e, out);
            out.push_str(";\n");
        }
        Stmt::Assign(nm, e) => {
            out.push_str(&format!("{}{} = ", empty, nm));
            emit_int_expr(e, out);
            out.push_str(";\n");
        }
        Stmt::Branch(c, then_branch, else_branch) => {
            out.push_str(&format!("{}如果 (", empty));
            emit_bool_expr(c, out);
            out.push_str(") {\n");
            for s in then_branch {
                emit_stmt(s, indent + 4, out);
            }
            out.push_str(&format!("{}}} 否则 {{\n", empty));
            for s in else_branch {
                emit_stmt(s, indent + 4, out);
            }
            out.push_str(&format!("{}}}\n", empty));
        }
        Stmt::Loop {
            counter,
            upper_bound,
            step_val,
            body,
        } => {
            out.push_str(&format!("{}变量 {}: 整数 = 0;\n", empty, counter));
            out.push_str(&format!("{}只要 {} < {} {{\n", empty, counter, upper_bound));
            for s in body {
                emit_stmt(s, indent + 4, out);
            }
            out.push_str(&format!(
                "{}    {} = {} + {};\n{}}}\n",
                empty, counter, counter, step_val, empty
            ));
        }
        Stmt::Print(e) => {
            out.push_str(&format!("{}打印行(", empty));
            emit_int_expr(e, out);
            out.push_str(");\n");
        }
    }
}

fn emit_program(p: &FuzzProgram) -> String {
    let mut out = String::from("包 主程序;\n\n");
    for f in &p.fn_table {
        let formal_params: Vec<String> = f
            .formal_params
            .iter()
            .map(|n| format!("{}: 整数", n))
            .collect();
        out.push_str(&format!(
            "函数 f{}({}) : 整数 {{\n",
            f.seq_idx,
            formal_params.join(", ")
        ));
        for s in &f.body {
            emit_stmt(s, 4, &mut out);
        }
        out.push_str("    返回 ");
        emit_int_expr(&f.ret, &mut out);
        out.push_str(";\n}\n\n");
    }
    out.push_str("函数 入口() {\n");
    for s in &p.main_body {
        emit_stmt(s, 4, &mut out);
    }
    out.push_str("}\n");
    out
}

// ─────────────────────────── 参考求值 ───────────────────────────

/// 迭代次数保险丝。撞上说明生成器出了 bug（构造上不该发生），
/// 这时丢弃这个程序而不是判失败 —— 免得测试挂死在这儿。
const STEP_LIMIT: u64 = 30_000;

struct Evaluator<'a> {
    program: &'a FuzzProgram,
    output: Vec<i64>,
    steps: u64,
}

/// 求值中途放弃（撞保险丝）
struct Aborted;

impl Evaluator<'_> {
    fn count_step(&mut self) -> Result<(), Aborted> {
        self.steps += 1;
        if self.steps > STEP_LIMIT {
            return Err(Aborted);
        }
        Ok(())
    }

    fn eval_int_expr(&mut self, e: &IntExpr, env: &HashMap<String, i64>) -> Result<i64, Aborted> {
        self.count_step()?;
        Ok(match e {
            IntExpr::Literal(v) => *v,
            // 生成器只在变量可见时引用它，取不到就是生成器的 bug
            IntExpr::Variable(nm) => *env.get(nm).ok_or(Aborted)?,
            IntExpr::Binary(lhs, sym, rhs) => {
                let a = self.eval_int_expr(lhs, env)?;
                let b = self.eval_int_expr(rhs, env)?;
                sym.calc_op(a, b)
            }
            IntExpr::Div(lhs, d) => {
                let a = self.eval_int_expr(lhs, env)?;
                // 生成器保证 d ∉ {0, -1}，wrapping_div 与 LLVM sdiv 同为向零截断
                a.wrapping_div(*d)
            }
            IntExpr::Mod(lhs, d) => {
                let a = self.eval_int_expr(lhs, env)?;
                a.wrapping_rem(*d)
            }
            IntExpr::Call(seq_idx, args) => {
                let mut val: Vec<i64> = Vec::with_capacity(args.len());
                for a in args {
                    val.push(self.eval_int_expr(a, env)?);
                }
                let f = self.program.fn_table.get(*seq_idx).ok_or(Aborted)?;
                let mut inner_env: HashMap<String, i64> = HashMap::new();
                for (nm, v) in f.formal_params.iter().zip(val) {
                    inner_env.insert(nm.clone(), v);
                }
                // 函数体和返回式的 AST 借着 self.程序 的生命周期，先克隆出来
                // 免得跟 &mut self 打架（程序都很小，克隆的代价无所谓）
                let body = f.body.clone();
                let ret = f.ret.clone();
                for s in &body {
                    self.exec_stmt(s, &mut inner_env)?;
                }
                self.eval_int_expr(&ret, &inner_env)?
            }
        })
    }

    fn eval_bool_expr(
        &mut self,
        b: &BoolExpr,
        env: &HashMap<String, i64>,
    ) -> Result<bool, Aborted> {
        self.count_step()?;
        Ok(match b {
            BoolExpr::Cmp(lhs, sym, rhs) => {
                let a = self.eval_int_expr(lhs, env)?;
                let c = self.eval_int_expr(rhs, env)?;
                sym.pred_op(a, c)
            }
            // 短路 —— 跟 qi 的语义一致（2026-08-22 起）。
            //
            // 这两行是有历史的：本差分器第一次真跑（种子 777024）就发现
            // qi 的 与/或 **不短路**，生成的程序比参考求值器多打印一次副作用。
            // 当时先把求值器改成两侧都求值来对齐现状，随后编译器改成了短路
            // （见 inkwell_gen/表达式.rs 的 短路.右/短路.汇合），这里跟着改回来。
            //
            // 生成的表达式目前没有副作用，所以短路与否不影响**答案**；
            // 真正的差异靠 tests/codegen回归/31 那条守卫用例盯着。
            BoolExpr::And(lhs, rhs) => {
                self.eval_bool_expr(lhs, env)? && self.eval_bool_expr(rhs, env)?
            }
            BoolExpr::Or(lhs, rhs) => {
                self.eval_bool_expr(lhs, env)? || self.eval_bool_expr(rhs, env)?
            }
        })
    }

    fn exec_stmt(&mut self, s: &Stmt, env: &mut HashMap<String, i64>) -> Result<(), Aborted> {
        self.count_step()?;
        match s {
            Stmt::Decl(nm, e) | Stmt::Assign(nm, e) => {
                let v = self.eval_int_expr(e, env)?;
                env.insert(nm.clone(), v);
            }
            // ── 出块**不回滚**环境 ────────────────────────────────────
            //
            // 第一版在这儿存档 + `*环境 = 存档`，想模拟块作用域。那是错的，
            // 而且错得很贵：qi 里块内 `变量 x` 确实出块失效，但**块内对外层
            // 变量的赋值是保留的**（实测 `变量 外 = 1; 如果(…){ 外 = 99; }`
            // 打出 99）。回滚把这些赋值一起吞了。
            //
            // 后果不只是答案对不上：分支里对循环计数器的赋值被吞掉之后，
            // 求值器算出「循环会停」，真程序却停不下来 —— 于是 harness 卡死在
            // Command::output 上，300 个程序跑了 35 分钟还没完，看着像编译器慢。
            //
            // 不回滚是安全的：生成器只会引用当前 可见变量 里的名字，而变量名
            // 在同一作用域里唯一，所以出块后残留的绑定不会被任何表达式读到。
            Stmt::Branch(c, then_branch, else_branch) => {
                let take_then = self.eval_bool_expr(c, env)?;
                let arm = if take_then { then_branch } else { else_branch };
                for s in arm {
                    self.exec_stmt(s, env)?;
                }
            }
            Stmt::Loop {
                counter,
                upper_bound,
                step_val,
                body,
            } => {
                // 计数器在发射时是**循环外**那一层的 `变量 计数器: 整数 = 0;`，
                // 所以它在环境里的生命周期也到外层为止
                env.insert(counter.clone(), 0);
                loop {
                    self.count_step()?;
                    let i = *env.get(counter).ok_or(Aborted)?;
                    if i >= *upper_bound {
                        break;
                    }
                    for s in body {
                        self.exec_stmt(s, env)?;
                    }
                    let cur_count = *env.get(counter).ok_or(Aborted)?;
                    env.insert(counter.clone(), cur_count.wrapping_add(*step_val));
                }
            }
            Stmt::Print(e) => {
                let v = self.eval_int_expr(e, env)?;
                self.output.push(v);
            }
        }
        Ok(())
    }
}

fn ref_eval(p: &FuzzProgram) -> Option<Vec<i64>> {
    let mut eval_state = Evaluator {
        program: p,
        output: Vec::new(),
        steps: 0,
    };
    let mut env: HashMap<String, i64> = HashMap::new();
    for s in &p.main_body {
        if eval_state.exec_stmt(s, &mut env).is_err() {
            return None;
        }
    }
    Some(eval_state.output)
}

// ─────────────────────────── 编译并跑 ───────────────────────────

fn locate_runtime_archive() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("QI_RUNTIME_LIB") {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    [
        manifest.join("qi-runtime/target/release/libqi_runtime.a"),
        manifest.join("qi-runtime/target/debug/libqi_runtime.a"),
        manifest.join("../qi-runtime/target/release/libqi_runtime.a"),
        manifest.join("../qi-runtime/target/debug/libqi_runtime.a"),
    ]
    .into_iter()
    .find(|p| p.exists())
}

/// 跑出来的程序最多给这么久。生成器构造上保证停机（循环有界、无递归、
/// 计数器不可赋值），所以撞上超时**本身就是个发现** —— 要么编译器把循环
/// 译错了，要么生成器有漏洞，两种都得看见，不能挂在那儿。
///
/// 这一条是踩出来的：第一版没有超时，参考求值器又错误地回滚了块内赋值，
/// 于是「求值器说会停、真程序停不下来」，`Command::output` 直接阻塞，
/// 300 个程序跑了 35 分钟毫无产出，表面上还像是编译慢。
const PER_PROG_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// 编译到可执行文件并运行，返回 stdout 的每一行
fn compile_and_run(src_file: &Path, opt: OptimizationLevel) -> Result<Vec<String>, String> {
    let cfg = CompilerConfig {
        optimization_level: opt,
        ..Default::default()
    };
    let compiler_bin = QiCompiler::with_config(cfg);
    let result = compiler_bin
        .compile(src_file.to_path_buf())
        .map_err(|e| format!("编译失败({}): {:?}", opt, e))?;

    // 用 spawn + 轮询 try_wait 而不是 output()：标准库没有带超时的等待。
    // stdout/stderr 收进管道，程序小（几十行数字），装得下 64K 管道缓冲，
    // 不会因为写满而在退出前卡住。
    let mut child = std::process::Command::new(&result.executable_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("起不来({}): {}", opt, e))?;
    let start_pos = std::time::Instant::now();
    let state = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start_pos.elapsed() > PER_PROG_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "跑不完({})：超过 {} 秒还没退出。生成的程序构造上一定停机，\n\
                         所以这要么是循环被译错了，要么是生成器漏了一条终止性约束。",
                        opt,
                        PER_PROG_TIMEOUT.as_secs()
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) => return Err(format!("等不到({}): {}", opt, e)),
        }
    };
    let output = child
        .wait_with_output()
        .map_err(|e| format!("收不到输出({}): {}", opt, e))?;
    if !state.success() {
        return Err(format!(
            "运行失败({}): 退出码 {:?}\nstderr: {}",
            opt,
            state.code(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.trim_end_matches('\r').to_string())
        .collect())
}

fn read_env_usize(nm: &str, default_val: u64) -> u64 {
    std::env::var(nm)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_val)
}

#[test]
#[ignore = "要编译链接，比整套单测还慢；走 make fuzz"]
fn test_diff_fuzz() {
    let Some(archive) = locate_runtime_archive() else {
        eprintln!("跳过：未找到 qi-runtime 归档（先在 qi-runtime/ 跑 cargo build --release）");
        return;
    };
    std::env::set_var("QI_RUNTIME_LIB", &archive);

    let qty = read_env_usize("QI_FUZZ_COUNT", 12);
    let start_seed = read_env_usize("QI_FUZZ_SEED", 20260822);
    let tmp = tempfile::tempdir().expect("建临时目录");

    let mut ran_count = 0u64;
    let mut discarded = 0u64;
    let mut failed: Vec<String> = Vec::new();

    // 逐个程序报一行耗时。看着啰嗦，但没有它就是个黑盒：
    // 第一版跑 300 个程序 35 分钟没动静，光看 CPU 占用完全判断不出是
    // 「编译慢」还是「卡在某一个程序上」，白等了半小时。
    let verbose = std::env::var("QI_FUZZ_QUIET").is_err();

    for i in 0..qty {
        let seed = start_seed.wrapping_add(i);
        let mut roll = Dice::new_val(seed);
        let p = gen_program(&mut roll);

        let Some(expected) = ref_eval(&p) else {
            discarded += 1;
            if verbose {
                eprintln!("种子 {} 丢弃（求值撞保险丝）", seed);
            }
            continue;
        };
        let source = emit_program(&p);
        let src_file = tmp.path().join(format!("模糊{}.qi", seed));
        std::fs::write(&src_file, &source).expect("写源文件");

        let timer = std::time::Instant::now();
        let no_opt = compile_and_run(&src_file, OptimizationLevel::None);
        let max_opt = compile_and_run(&src_file, OptimizationLevel::Maximum);
        if verbose {
            eprintln!(
                "种子 {} 用时 {:.1}s（源码 {} 行，打印 {} 条）",
                seed,
                timer.elapsed().as_secs_f32(),
                source.lines().count(),
                expected.len()
            );
        }

        let report_err = |because: String| -> String {
            format!(
                "\n════ 种子 {} ════\n{}\n── 期望（参考求值器）──\n{:?}\n── {} ──\n源码留在 {}\n",
                seed,
                source,
                expected,
                because,
                src_file.display()
            )
        };

        match (no_opt, max_opt) {
            (Err(e), _) | (_, Err(e)) => failed.push(report_err(e)),
            (Ok(first_val), Ok(second_val)) => {
                let expected_str: Vec<String> = expected.iter().map(|v| v.to_string()).collect();
                // 先比两个优化级别：它俩不一致 = 一定有 miscompile，
                // 而且不需要知道谁对，这条最硬
                if first_val != second_val {
                    failed.push(report_err(format!(
                        "优化级别之间就不一致：无优化 {:?} vs 最大优化 {:?}",
                        first_val, second_val
                    )));
                } else if first_val != expected_str {
                    failed.push(report_err(format!(
                        "与参考求值器不符：实际 {:?}",
                        first_val
                    )));
                } else {
                    ran_count += 1;
                }
            }
        }
    }

    eprintln!(
        "差分模糊：种子 {}..{}，通过 {}，丢弃 {}，失败 {}",
        start_seed,
        start_seed + qty - 1,
        ran_count,
        discarded,
        failed.len()
    );
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    assert!(
        ran_count > 0,
        "一个程序都没真跑起来（丢弃 {}）—— 生成器或环境有问题",
        discarded
    );
}
