//! qi-bindgen 核心 —— 解析 C 头文件，自动生成 Qi 的 `外部` 声明。
//!
//! 复用 OpenSSL / FFmpeg 等 C 生态的最后一公里：把 C 函数原型翻译成
//! `外部 "库名" { 函数 名(p0: 类型): 返回; }`，让 Qi 直接裸调 C 库函数。
//!
//! # 为什么用 libclang（选择 A）而不是纯 Qi 自举（选择 B）
//!
//! Qi 现在能用 `外部` 调 C 函数，理论上能自举调用 libclang 的 C API。但 libclang
//! 的核心遍历接口 `clang_visitChildren` 需要传**函数指针回调**，且 `clang_getCursorSpelling`
//! 等返回 **CXString 结构体（按值）**、游标本身是 **CXCursor 结构体（按值传参/返回）**。
//! Qi 的 `外部` v1 只支持 整数/浮点数/布尔/字符串 参数与 整数/浮点数/布尔/空 返回，
//! **不支持函数指针参数、也不支持结构体按值传返**。因此选择 B 目前走不通——这本身
//! 就是 `外部` v1 能力边界的有价值反馈。等 `外部` 支持结构体 + 函数指针后可再自举。
//!
//! 所以本工具走选择 A：Rust bin + clang-sys 动态加载 libclang，遍历 TranslationUnit
//! 的顶层 FunctionDecl 游标，做 C 类型 → Qi 类型映射。

pub mod ctypes;
pub mod generate;
pub mod parse;

/// Qi 可映射的参数类型（`外部` v2 参数子集）。
/// v2 新增 指针（void*/对象指针，如 OpenSSL 的 SHA256_CTX*）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QiParamType {
    Int,
    Float,
    Bool,
    String,
    Pointer,
}

impl QiParamType {
    pub fn test_bindgen_name(self) -> &'static str {
        match self {
            QiParamType::Int => "整数",
            QiParamType::Float => "浮点数",
            QiParamType::Bool => "布尔",
            QiParamType::String => "字符串",
            QiParamType::Pointer => "指针",
        }
    }
}

/// Qi 可映射的返回类型（`外部` v2 返回子集）。
/// v2 新增 字符串（char* 返回，调用点拷贝进 Qi 堆串）与 指针（void*/对象指针）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QiRetType {
    Int,
    Float,
    Bool,
    Void,
    String,
    Pointer,
}

impl QiRetType {
    pub fn test_bindgen_name(self) -> &'static str {
        match self {
            QiRetType::Int => "整数",
            QiRetType::Float => "浮点数",
            QiRetType::Bool => "布尔",
            QiRetType::Void => "空",
            QiRetType::String => "字符串",
            QiRetType::Pointer => "指针",
        }
    }
}

/// 一个成功映射的外部函数。
#[derive(Debug, Clone)]
pub struct MappedFn {
    pub name: String,
    /// (参数名, 类型)。C 头常无参数名 → 用 p0/p1/...
    pub params: Vec<(String, QiParamType)>,
    pub ret: QiRetType,
}

/// 一个被跳过的函数 + 原因（生成为注释，不让文件编译失败）。
#[derive(Debug, Clone)]
pub struct SkippedFn {
    pub name: String,
    pub reason: String,
}

/// 解析一个头文件的完整结果。
#[derive(Debug, Default)]
pub struct BindgenResult {
    pub mapped: Vec<MappedFn>,
    pub skipped: Vec<SkippedFn>,
}
