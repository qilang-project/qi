//! Qi 类型 ↔ LLVM 类型映射。
//!
//! 这里是「类型化 IR」的地基：编译期确定每个值的 Qi 语义类型（`Qi类型`），
//! 再由它派生出唯一确定的 LLVM 基础类型。杜绝旧后端「统统当 i64/ptr」的猜测。

use super::CodegenBackend;
use crate::parser::ast::{BasicType, TypeNode};
use inkwell::types::BasicTypeEnum;
use inkwell::AddressSpace;

/// Qi 的语义类型。类型检查器在各表达式/变量上标注它；
/// 降级时据它选择正确的 LLVM 指令（int vs float、i1 vs i64…）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QiType {
    整数,   // i64
    浮点数, // double
    布尔,   // i1
    字符串, // ptr (i8*)
    空,     // void
    /// 不透明 C 指针（void*）。C FFI 用：malloc/free/上下文句柄。
    /// LLVM ptr 表示，**非 RC**（Qi 不分配不回收，不入环图），
    /// Qi 侧只能存变量/传递/传回 C，不能解引用。
    指针,
    /// 结构体实例（按指针传递）。u32 是结构体在 结构体注册表 中的索引。
    结构体(u32),
    /// 无载荷枚举（纯 i64 tag，零分配，非 RC）。u32 是枚举注册表索引。
    枚举(u32),
    /// 带载荷枚举（堆指针：槽0=tag，槽1..=载荷）。RC 管理。u32 是枚举注册表索引。
    装箱枚举(u32),
    /// 函数值 / 函数指针。u32 是签名在 函数值签名 注册表中的索引。按指针传递。
    函数值(u32),
    /// 数组（连续堆分配，按指针传递）。参数是元素类型。
    数组(ElemType),
    /// 泛型字典 `字典<K, V>`（RC 对象指针）。u32 是 (键元素类型, 值元素类型) 在驻留表中的编号。
    字典(u32),
    /// 通道<T>（运行时通道句柄指针）。参数是元素类型 —— 收发两端据它做
    /// i64 位模式装/还原（浮点 bitcast、字符串/结构体 ptr↔int、布尔 zext/trunc）。
    /// 非 RC（句柄本体不回收，与旧行为一致）。
    通道(ElemType),
    /// 未来<T>（eager future 指针）。参数是内部值类型。按指针传递。
    未来(ElemType),
    /// 尚未确定 / 不关心的类型（如指针语义的复合值）。默认按 i64 处理。
    未知,
}

/// 数组元素类型（基础标量 + 结构体；嵌套数组/函数值按 指针 处理）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElemType {
    整数,
    浮点数,
    布尔,
    指针, // 字符串/函数值/类型不明的指针语义值
    /// 结构体元素（按指针存槽）。u32 是结构体注册表索引 —— Round E2：
    /// 已知元素是结构体时，数组释放走 qi.release.arr.s<idx> 类型化级联，
    /// 元素访问返回精确的 结构体(idx) 类型。
    结构体(u32),
    /// 嵌套数组元素（`数组<数组<T>>`）：槽里存内层数组指针。u32 是内层元素类型
    /// 在 [`nested_element_table`] 里的编号 —— 元素类型 要保持 Copy（Qi类型 到处按值传），
    /// 所以不能直接 Box 递归，改成全局驻留表。以前这里退化成 整数：取出来的
    /// 内层数组是个 i64，再对它取下标就在 into_pointer_value 处 panic。
    Nested(u32),
    /// 嵌套字典元素（`数组<字典<K, V>>` / `字典<K, 字典<K2, V2>>`）：u32 同 `Qi类型::字典(u32)`。
    Dict(u32),
    /// 函数值/闭包元素（`数组<函数(A): B>` / `字典<K, 函数(A): B>`）：u32 为函数值签名注册表索引。
    函数值(u32),
}

/// 嵌套数组的内层元素类型驻留表（进程级，只增不减；同一元素类型永远同一编号）。
/// 编号不进任何符号名，跨模块/并行 codegen 不需要稳定。
fn nested_element_table() -> &'static std::sync::Mutex<Vec<ElemType>> {
    static TABLE: std::sync::OnceLock<std::sync::Mutex<Vec<ElemType>>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// 泛型字典 `(键元素类型, 值元素类型)` 驻留表，保持 `Qi类型`/`元素类型` 为 `Copy`。
fn dict_type_table() -> &'static std::sync::Mutex<Vec<(ElemType, ElemType)>> {
    static TABLE: std::sync::OnceLock<std::sync::Mutex<Vec<(ElemType, ElemType)>>> =
        std::sync::OnceLock::new();
    TABLE.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

impl ElemType {
    /// 元素的标量 Qi 类型（用于 数组访问 返回类型）。
    pub fn scalar(self) -> QiType {
        match self {
            ElemType::整数 => QiType::整数,
            ElemType::浮点数 => QiType::浮点数,
            ElemType::布尔 => QiType::布尔,
            ElemType::指针 => QiType::字符串,
            ElemType::结构体(i) => QiType::结构体(i),
            ElemType::Nested(inner) => QiType::数组(ElemType::inner_of(inner)),
            ElemType::Dict(id) => QiType::字典(id),
            ElemType::函数值(id) => QiType::函数值(id),
        }
    }

    /// 内层数组的元素类型 → 嵌套数组元素（驻留编号）。
    pub fn nested(inner: ElemType) -> ElemType {
        let mut table = nested_element_table()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let id = match table.iter().position(|existing| *existing == inner) {
            Some(i) => i,
            None => {
                table.push(inner);
                table.len() - 1
            }
        };
        ElemType::Nested(id as u32)
    }

    /// 驻留编号 → 内层元素类型（查不到按 整数，只可能是编号伪造）。
    pub fn inner_of(id: u32) -> ElemType {
        let table = nested_element_table()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        table.get(id as usize).copied().unwrap_or(ElemType::整数)
    }

    /// 由标量 Qi 类型推元素类型。
    pub fn from_scalar(t: QiType) -> ElemType {
        match t {
            QiType::浮点数 => ElemType::浮点数,
            QiType::布尔 => ElemType::布尔,
            QiType::结构体(i) => ElemType::结构体(i),
            QiType::字符串 => ElemType::指针,
            QiType::函数值(id) => ElemType::函数值(id),
            QiType::数组(inner) => ElemType::nested(inner),
            QiType::字典(id) => ElemType::Dict(id),
            _ => ElemType::整数,
        }
    }
}

impl QiType {
    /// 从类型注解节点推断 Qi 类型（不解析自定义类型 —— 那要注册表）。
    /// 自定义/结构体类型返回 未知，由 符号表::解析类型 补全为 结构体(idx)。
    pub fn from_annotation(t: &TypeNode) -> QiType {
        match t {
            TypeNode::基础类型(BasicType::整数)
            | TypeNode::基础类型(BasicType::长整数)
            | TypeNode::基础类型(BasicType::短整数)
            | TypeNode::基础类型(BasicType::字节) => QiType::整数,
            TypeNode::基础类型(BasicType::浮点数) => QiType::浮点数,
            TypeNode::基础类型(BasicType::布尔) => QiType::布尔,
            TypeNode::基础类型(BasicType::字符串) => QiType::字符串,
            TypeNode::基础类型(BasicType::空) => QiType::空,
            // 不透明 C 指针：裸 `指针`（BasicType::指针）与 `指针<T>` 都当 void* 句柄。
            TypeNode::基础类型(BasicType::指针) => QiType::指针,
            TypeNode::指针类型(_) => QiType::指针,
            _ => QiType::未知,
        }
    }

    /// 是否浮点，用于选择 f-指令还是 i-指令。
    pub fn is_float(&self) -> bool {
        matches!(self, QiType::浮点数)
    }

    /// 是否结构体（指针语义）。
    pub fn struct_index(&self) -> Option<u32> {
        match self {
            QiType::结构体(i) => Some(*i),
            _ => None,
        }
    }

    /// 是否枚举（无载荷或装箱），返回其枚举注册表索引。
    pub fn enum_index(&self) -> Option<u32> {
        match self {
            QiType::枚举(i) | QiType::装箱枚举(i) => Some(*i),
            _ => None,
        }
    }

    /// 是否函数值，返回其签名索引。
    pub fn fn_value_index(&self) -> Option<u32> {
        match self {
            QiType::函数值(i) => Some(*i),
            _ => None,
        }
    }

    /// 是否数组，返回其元素类型。
    pub fn array_elem(&self) -> Option<ElemType> {
        match self {
            QiType::数组(e) => Some(*e),
            _ => None,
        }
    }

    /// 驻留并构造 `Qi类型::字典(id)`。
    pub fn dict_type(key: ElemType, val: ElemType) -> QiType {
        let mut table = dict_type_table().lock().unwrap_or_else(|e| e.into_inner());
        let id = match table.iter().position(|existing| *existing == (key, val)) {
            Some(i) => i,
            None => {
                table.push((key, val));
                table.len() - 1
            }
        };
        QiType::字典(id as u32)
    }

    /// 是否泛型字典，返回其 `(键元素类型, 值元素类型)`。
    pub fn dict_key_val(&self) -> Option<(ElemType, ElemType)> {
        match self {
            QiType::字典(id) => {
                let table = dict_type_table().lock().unwrap_or_else(|e| e.into_inner());
                table.get(*id as usize).copied()
            }
            _ => None,
        }
    }

    /// 是否未来，返回其内部值类型。
    pub fn future_inner(&self) -> Option<ElemType> {
        match self {
            QiType::未来(e) => Some(*e),
            _ => None,
        }
    }

    /// 是否通道，返回其元素类型。
    pub fn channel_elem(&self) -> Option<ElemType> {
        match self {
            QiType::通道(e) => Some(*e),
            _ => None,
        }
    }
}

impl<'ctx> CodegenBackend<'ctx> {
    /// Qi 类型 → LLVM 基础类型。`空` 无基础类型，返回 None。
    /// 结构体按指针传递（不透明 ptr）。
    pub(super) fn llvm_basic_type(&self, t: QiType) -> Option<BasicTypeEnum<'ctx>> {
        Some(match t {
            // 无载荷枚举 = i64 tag
            QiType::整数 | QiType::未知 | QiType::枚举(_) => self.ctx.i64_type().into(),
            QiType::浮点数 => self.ctx.f64_type().into(),
            QiType::布尔 => self.ctx.bool_type().into(),
            // 装箱枚举 = 堆指针；通道 = 运行时句柄指针
            QiType::字符串
            | QiType::指针
            | QiType::结构体(_)
            | QiType::装箱枚举(_)
            | QiType::函数值(_)
            | QiType::数组(_)
            | QiType::字典(_)
            | QiType::通道(_)
            | QiType::未来(_) => self.ctx.ptr_type(AddressSpace::default()).into(),
            QiType::空 => return None,
        })
    }
}
