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
    Int,    // i64
    Float,  // double
    Bool,   // i1
    String, // ptr (i8*)
    Void,   // void
    /// 不透明 C 指针（void*）。C FFI 用：malloc/free/上下文句柄。
    /// LLVM ptr 表示，**非 RC**（Qi 不分配不回收，不入环图），
    /// Qi 侧只能存变量/传递/传回 C，不能解引用。
    Pointer,
    /// 结构体实例（按指针传递）。u32 是结构体在 结构体注册表 中的索引。
    Struct(u32),
    /// 无载荷枚举（纯 i64 tag，零分配，非 RC）。u32 是枚举注册表索引。
    Enum(u32),
    /// 带载荷枚举（堆指针：槽0=tag，槽1..=载荷）。RC 管理。u32 是枚举注册表索引。
    BoxedEnum(u32),
    /// 函数值 / 函数指针。u32 是签名在 函数值签名 注册表中的索引。按指针传递。
    FnValue(u32),
    /// 数组（连续堆分配，按指针传递）。参数是元素类型。
    Array(ElemType),
    /// 泛型字典 `字典<K, V>`（RC 对象指针）。u32 是 (键元素类型, 值元素类型) 在驻留表中的编号。
    Dict(u32),
    /// 通道<T>（运行时通道句柄指针）。参数是元素类型 —— 收发两端据它做
    /// i64 位模式装/还原（浮点 bitcast、字符串/结构体 ptr↔int、布尔 zext/trunc）。
    /// 非 RC（句柄本体不回收，与旧行为一致）。
    Channel(ElemType),
    /// 未来<T>（eager future 指针）。参数是内部值类型。按指针传递。
    Future(ElemType),
    /// 尚未确定 / 不关心的类型（如指针语义的复合值）。默认按 i64 处理。
    Unknown,
}

/// 数组元素类型（基础标量 + 结构体；嵌套数组/函数值按 指针 处理）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElemType {
    Int,
    Float,
    Bool,
    Pointer, // 字符串/函数值/类型不明的指针语义值
    /// 结构体元素（按指针存槽）。u32 是结构体注册表索引 —— Round E2：
    /// 已知元素是结构体时，数组释放走 qi.release.arr.s<idx> 类型化级联，
    /// 元素访问返回精确的 结构体(idx) 类型。
    Struct(u32),
    /// 嵌套数组元素（`数组<数组<T>>`）：槽里存内层数组指针。u32 是内层元素类型
    /// 在 [`nested_element_table`] 里的编号 —— 元素类型 要保持 Copy（Qi类型 到处按值传），
    /// 所以不能直接 Box 递归，改成全局驻留表。以前这里退化成 整数：取出来的
    /// 内层数组是个 i64，再对它取下标就在 into_pointer_value 处 panic。
    Nested(u32),
    /// 嵌套字典元素（`数组<字典<K, V>>` / `字典<K, 字典<K2, V2>>`）：u32 同 `Qi类型::字典(u32)`。
    Dict(u32),
    /// 函数值/闭包元素（`数组<函数(A): B>` / `字典<K, 函数(A): B>`）：u32 为函数值签名注册表索引。
    FnValue(u32),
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
            ElemType::Int => QiType::Int,
            ElemType::Float => QiType::Float,
            ElemType::Bool => QiType::Bool,
            ElemType::Pointer => QiType::String,
            ElemType::Struct(i) => QiType::Struct(i),
            ElemType::Nested(inner) => QiType::Array(ElemType::inner_of(inner)),
            ElemType::Dict(id) => QiType::Dict(id),
            ElemType::FnValue(id) => QiType::FnValue(id),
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
        table.get(id as usize).copied().unwrap_or(ElemType::Int)
    }

    /// 由标量 Qi 类型推元素类型。
    pub fn from_scalar(t: QiType) -> ElemType {
        match t {
            QiType::Float => ElemType::Float,
            QiType::Bool => ElemType::Bool,
            QiType::Struct(i) => ElemType::Struct(i),
            QiType::String => ElemType::Pointer,
            QiType::FnValue(id) => ElemType::FnValue(id),
            QiType::Array(inner) => ElemType::nested(inner),
            QiType::Dict(id) => ElemType::Dict(id),
            _ => ElemType::Int,
        }
    }
}

impl QiType {
    /// 从类型注解节点推断 Qi 类型（不解析自定义类型 —— 那要注册表）。
    /// 自定义/结构体类型返回 未知，由 符号表::解析类型 补全为 结构体(idx)。
    pub fn from_annotation(t: &TypeNode) -> QiType {
        match t {
            TypeNode::BasicType(BasicType::Int)
            | TypeNode::BasicType(BasicType::Long)
            | TypeNode::BasicType(BasicType::Short)
            | TypeNode::BasicType(BasicType::Byte) => QiType::Int,
            TypeNode::BasicType(BasicType::Float) => QiType::Float,
            TypeNode::BasicType(BasicType::Bool) => QiType::Bool,
            TypeNode::BasicType(BasicType::String) => QiType::String,
            TypeNode::BasicType(BasicType::Void) => QiType::Void,
            // 不透明 C 指针：裸 `指针`（BasicType::指针）与 `指针<T>` 都当 void* 句柄。
            TypeNode::BasicType(BasicType::Pointer) => QiType::Pointer,
            TypeNode::PointerType(_) => QiType::Pointer,
            _ => QiType::Unknown,
        }
    }

    /// 是否浮点，用于选择 f-指令还是 i-指令。
    pub fn is_float(&self) -> bool {
        matches!(self, QiType::Float)
    }

    /// 是否结构体（指针语义）。
    pub fn struct_index(&self) -> Option<u32> {
        match self {
            QiType::Struct(i) => Some(*i),
            _ => None,
        }
    }

    /// 是否枚举（无载荷或装箱），返回其枚举注册表索引。
    pub fn enum_index(&self) -> Option<u32> {
        match self {
            QiType::Enum(i) | QiType::BoxedEnum(i) => Some(*i),
            _ => None,
        }
    }

    /// 是否函数值，返回其签名索引。
    pub fn fn_value_index(&self) -> Option<u32> {
        match self {
            QiType::FnValue(i) => Some(*i),
            _ => None,
        }
    }

    /// 是否数组，返回其元素类型。
    pub fn array_elem(&self) -> Option<ElemType> {
        match self {
            QiType::Array(e) => Some(*e),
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
        QiType::Dict(id as u32)
    }

    /// 是否泛型字典，返回其 `(键元素类型, 值元素类型)`。
    pub fn dict_key_val(&self) -> Option<(ElemType, ElemType)> {
        match self {
            QiType::Dict(id) => {
                let table = dict_type_table().lock().unwrap_or_else(|e| e.into_inner());
                table.get(*id as usize).copied()
            }
            _ => None,
        }
    }

    /// 是否未来，返回其内部值类型。
    pub fn future_inner(&self) -> Option<ElemType> {
        match self {
            QiType::Future(e) => Some(*e),
            _ => None,
        }
    }

    /// 是否通道，返回其元素类型。
    pub fn channel_elem(&self) -> Option<ElemType> {
        match self {
            QiType::Channel(e) => Some(*e),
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
            QiType::Int | QiType::Unknown | QiType::Enum(_) => self.ctx.i64_type().into(),
            QiType::Float => self.ctx.f64_type().into(),
            QiType::Bool => self.ctx.bool_type().into(),
            // 装箱枚举 = 堆指针；通道 = 运行时句柄指针
            QiType::String
            | QiType::Pointer
            | QiType::Struct(_)
            | QiType::BoxedEnum(_)
            | QiType::FnValue(_)
            | QiType::Array(_)
            | QiType::Dict(_)
            | QiType::Channel(_)
            | QiType::Future(_) => self.ctx.ptr_type(AddressSpace::default()).into(),
            QiType::Void => return None,
        })
    }
}
