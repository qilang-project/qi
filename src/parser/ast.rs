//! Abstract Syntax Tree definitions for Qi language

use crate::lexer::tokens::Span;

/// Visibility modifier for declarations
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Public,  // public
    Private, // private (default)
}

impl Default for Visibility {
    fn default() -> Self {
        Visibility::Private
    }
}

/// AST node types
#[derive(Debug, Clone)]
pub enum AstNode {
    /// Top-level program
    Program(Program),

    // Statements
    VarDecl(VariableDeclaration),
    TupleDestructureDecl(TupleDestructureDeclaration),
    FnDecl(FunctionDeclaration),
    StructDecl(StructDeclaration),
    MethodDecl(MethodDeclaration),
    EnumDecl(EnumDeclaration),
    TraitDecl(TraitDeclaration),
    ImplBlock(ImplementationBlock),
    UnionDecl(UnionDeclaration),
    ExternDecl(ExternBlock),
    ExportFn(ExportFunction),
    IfStmt(IfStatement),
    LoopStmt(LoopStatement),
    WhileStmt(WhileStatement),
    ForStmt(ForStatement),
    ReturnStmt(ReturnStatement),
    BreakStmt(BreakStatement),
    ContinueStmt(ContinueStatement),
    ExprStmt(ExpressionStatement),
    BlockStmt(BlockStatement),
    TryStmt(TryStatement),
    ThrowStmt(ThrowStatement),
    DeferStmt(DeferStatement),

    // Expressions
    LiteralExpr(LiteralExpression),
    IdentExpr(IdentifierExpression),
    BinaryExpr(BinaryExpression),
    UnaryExpr(UnaryExpression),
    CastExpr(TypeCastExpression),
    CallExpr(FunctionCallExpression),
    IndirectCallExpr(IndirectCallExpression),
    AwaitExpr(AwaitExpression),
    SpawnExpr(GoroutineSpawnExpression),
    AsyncBlockExpr(AsyncBlockExpression),
    AssignExpr(AssignmentExpression),
    IndexExpr(ArrayAccessExpression),
    SliceExpr(ArraySliceExpression),
    ArrayLiteralExpr(ArrayLiteralExpression),
    TupleLiteralExpr(TupleLiteralExpression),
    RangeExpr(RangeExpression),
    StringConcatExpr(StringConcatExpression),
    StructInitExpr(StructLiteralExpression),
    FieldAccessExpr(FieldAccessExpression),
    MethodCallExpr(MethodCallExpression),
    ArrayNewExpr(ArrayCreateExpression),
    DictNewExpr(DictCreateExpression),
    ChannelNewExpr(ChannelCreateExpression),
    ChannelSendExpr(ChannelSendExpression),
    ChannelRecvExpr(ChannelReceiveExpression),
    SelectExpr(SelectExpression),
    AddrOfExpr(AddressOfExpression),
    DerefExpr(DereferenceExpression),
    ClosureExpr(ClosureExpression),
    MatchExpr(MatchExpression),
    FormatStringExpr(FormatStringExpression),
    TryPropagateExpr(TryPropagateExpression),
    NullCoalesceExpr(NullCoalesceExpression),
}

/// Program node
#[derive(Debug, Clone)]
pub struct Program {
    pub package_name: Option<String>,
    pub imports: Vec<ImportStatement>,
    pub statements: Vec<AstNode>,
    pub source_span: Span,
    /// 这个 Program 来自哪个文件。解析器不填（它只见到字符串），
    /// 由 collect_programs 在读文件时补上。
    ///
    /// 用途：**私有函数按文件消歧**。同一个包铺在十几个文件里时，
    /// 两个文件各写一个 `函数 一参(x)` 是完全正常的事，但它们的
    /// LLVM 符号会撞（包内符号名 只含 包+名+元数）。有了文件名就能给
    /// 撞车的那些私有函数各自加个文件前缀。
    pub source_path: Option<String>,
}

/// Import statement
#[derive(Debug, Clone)]
pub struct ImportStatement {
    pub module_path: Vec<String>, // Changed to Vec for module paths like "标准库.输入输出"
    pub items: Option<Vec<String>>, // Optional specific items to import
    pub alias: Option<String>,
    pub is_public: bool, // 是否是公开导入（重新导出）
    pub span: Span,
}

/// Variable declaration
#[derive(Debug, Clone)]
pub struct VariableDeclaration {
    pub name: String,
    pub type_annotation: Option<TypeNode>,
    pub initializer: Option<Box<AstNode>>,
    pub is_mutable: bool,
    pub span: Span,
}

/// 编译期声明注解：`@描述("...")` / `@可选` / `@工具("...")` / `@只读` / `@需审批` / `@禁止`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Annotation {
    pub name: String,
    pub arg: Option<String>,
}

/// 将前置注解列表附加到函数声明节点上（供 LALRPOP `AnnotatedFunctionDeclaration` 使用）。
pub fn attach_fn_annotations(mut node: AstNode, attrs: Vec<Annotation>) -> AstNode {
    if let AstNode::FnDecl(ref mut fd) = node {
        fd.annotations = attrs;
    }
    node
}

/// 将顶层声明（函数/方法/结构体/枚举/特性）标记为公开（供消除可空 Visibility 冲突使用）。
pub fn set_decl_public(mut node: AstNode) -> AstNode {
    match &mut node {
        AstNode::FnDecl(f) => f.visibility = Visibility::Public,
        AstNode::MethodDecl(m) => m.visibility = Visibility::Public,
        AstNode::StructDecl(s) => s.visibility = Visibility::Public,
        AstNode::EnumDecl(e) => e.visibility = Visibility::Public,
        AstNode::TraitDecl(t) => t.visibility = Visibility::Public,
        _ => {}
    }
    node
}

/// 将函数/方法声明标记为异步并自动将返回类型包裹为 `未来<T>`。
pub fn set_fn_async(mut node: AstNode) -> AstNode {
    match &mut node {
        AstNode::FnDecl(f) => {
            f.is_async = true;
            f.return_type = wrap_async_return(true, f.return_type.take());
        }
        AstNode::MethodDecl(m) => {
            m.return_type = wrap_async_return(true, m.return_type.take());
        }
        _ => {}
    }
    node
}

/// 将结构体字段标记为公开。
pub fn set_field_public(mut field: StructField) -> StructField {
    field.visibility = Visibility::Public;
    field
}

/// Function declaration
#[derive(Debug, Clone)]
pub struct FunctionDeclaration {
    pub name: String,
    /// 泛型类型参数名（如 `最大<T>` → ["T"]；非泛型为空）。
    /// 泛型函数不直接生成代码，按调用点 (函数名, 类型实参) 单态化。
    pub type_params: Vec<String>,
    pub parameters: Vec<Parameter>,
    pub return_type: Option<TypeNode>,
    pub body: Vec<AstNode>,
    pub visibility: Visibility,
    pub is_inline: bool, // 是否为内联函数
    /// 异步函数标志：编译器把 body 转状态机，等待 表达式是真 yield 点。
    /// `异步 函数 f() : T` 自动等价于 `未来<T>`；已写 `未来<T>` 不重复包裹；无返回类型包成 `未来<空>`。
    pub is_async: bool,
    /// 编译期注解（`@工具("...")` / `@描述("...")` / `@只读` / `@需审批` / `@禁止`）。
    pub annotations: Vec<Annotation>,
    pub span: Span,
}

/// 若声明带 `异步` 关键字，将返回类型自动包成 `未来<T>`（已为 `未来<T>` 则保持原样；无返回类型包为 `未来<空>`）。
pub fn wrap_async_return(is_async: bool, return_type: Option<TypeNode>) -> Option<TypeNode> {
    if !is_async {
        return return_type;
    }
    match return_type {
        Some(t @ TypeNode::FutureType(_)) => Some(t),
        Some(t) => Some(TypeNode::FutureType(Box::new(t))),
        None => Some(TypeNode::FutureType(Box::new(TypeNode::BasicType(
            BasicType::Void,
        )))),
    }
}

/// 外部 C 函数声明块：`外部 "库名" { 函数 名(...): 类型; ... }`。
/// 块内每个签名对应一个手写 C FFI 绑定；`库名` 决定链接期 `-l<库名>`（空串=不额外链接）。
#[derive(Debug, Clone)]
pub struct ExternBlock {
    /// C 库名（如 "m"/"c"/"crypto"）；空串表示符号已在、不额外链接。
    pub library: String,
    pub functions: Vec<ExternFn>,
    pub span: Span,
}

/// 反向 FFI：把一个 Qi 函数以 C ABI 导出，供 C/Rust/Go 等外部语言调用。
/// `导出 ["C符号名"] 函数 名(...): 类型 { ... }`。
/// `c_name`：显式 C 符号名（`导出 "qi_add" 函数 ...`）；None 时用函数原名当符号
/// （clang/gcc/rustc 均接受 UTF-8 标识符，中文名可直接从 C 侧调用）。
/// `decl` 恒为 `AstNode::函数声明`（方法/内联不可导出，codegen 侧报错）。
#[derive(Debug, Clone)]
pub struct ExportFunction {
    pub c_name: Option<String>,
    pub decl: Box<AstNode>,
    pub span: Span,
}

/// 单个外部 C 函数签名（无函数体）。参数/返回沿用普通函数声明的类型子集。
#[derive(Debug, Clone)]
pub struct ExternFn {
    pub name: String,
    pub parameters: Vec<Parameter>,
    pub return_type: Option<TypeNode>,
    pub span: Span,
}

/// Parameter with default value
#[derive(Debug, Clone)]
pub struct ParameterWithDefault {
    pub name: String,
    pub type_annotation: Option<TypeNode>,
    pub default_value: Option<Box<AstNode>>,
    pub is_variadic: bool,
    pub span: Span,
}

/// Basic function parameter
#[derive(Debug, Clone)]
pub struct Parameter {
    pub name: String,
    pub type_annotation: Option<TypeNode>,
    pub default_value: Option<Box<AstNode>>,
    pub is_variadic: bool,
    pub annotations: Vec<Annotation>,
    pub span: Span,
}

/// If statement
#[derive(Debug, Clone)]
pub struct IfStatement {
    pub condition: Box<AstNode>,
    pub then_branch: Vec<AstNode>,
    pub else_branch: Option<Box<AstNode>>,
    pub span: Span,
}

/// Block statement
#[derive(Debug, Clone)]
pub struct BlockStatement {
    pub statements: Vec<AstNode>,
    pub span: Span,
}

/// Loop statement
#[derive(Debug, Clone)]
pub struct LoopStatement {
    pub body: Vec<AstNode>,
    pub span: Span,
}

/// While statement
#[derive(Debug, Clone)]
pub struct WhileStatement {
    pub condition: Box<AstNode>,
    pub body: Vec<AstNode>,
    pub span: Span,
}

/// For statement
#[derive(Debug, Clone)]
pub struct ForStatement {
    pub variable: String,
    /// Optional second binding for destructuring loops (`对于 (k, v) 在 字典` / `对于 (i, x) 在 数组`).
    pub value_variable: Option<String>,
    pub range: Box<AstNode>,
    pub body: Vec<AstNode>,
    pub span: Span,
}

/// Return statement
#[derive(Debug, Clone)]
pub struct ReturnStatement {
    pub value: Option<Box<AstNode>>,
    pub span: Span,
}

/// Break statement
#[derive(Debug, Clone)]
pub struct BreakStatement {
    pub span: Span,
}

/// Continue statement
#[derive(Debug, Clone)]
pub struct ContinueStatement {
    pub span: Span,
}

/// Expression statement
#[derive(Debug, Clone)]
pub struct ExpressionStatement {
    pub expression: Box<AstNode>,
    pub span: Span,
}

/// Literal expression
#[derive(Debug, Clone)]
pub struct LiteralExpression {
    pub value: LiteralValue,
    pub span: Span,
}

/// Literal values
#[derive(Debug, Clone)]
pub enum LiteralValue {
    Int(i64),
    Float(f64),
    String(String),
    Bool(bool),
    Char(char),
}

/// Identifier expression
#[derive(Debug, Clone)]
pub struct IdentifierExpression {
    pub name: String,
    pub span: Span,
}

/// Binary expression
#[derive(Debug, Clone)]
pub struct BinaryExpression {
    pub left: Box<AstNode>,
    pub operator: BinaryOperator,
    pub right: Box<AstNode>,
    pub span: Span,
}

/// Binary operators
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOperator {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Gt,
    Lt,
    Ge,
    Le,
    And,
    Or,
    // 位运算（仅整数合法）：& | ^ << >>（>> 为算术右移）
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

/// Range expression（仅用于 `对于 i 在 起..止` / `对于 i 在 起 到 止` 的循环目标）。
/// `..` 为半开区间（不含 止），`到` 为闭区间（含 止），由 `inclusive` 区分。
#[derive(Debug, Clone)]
pub struct RangeExpression {
    pub start: Box<AstNode>,
    pub end: Box<AstNode>,
    pub inclusive: bool,
    pub span: Span,
}

/// Unary expression
#[derive(Debug, Clone)]
pub struct UnaryExpression {
    pub operator: UnaryOperator,
    pub operand: Box<AstNode>,
    pub span: Span,
}

/// Unary operators
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOperator {
    Not, // ! or 非 - logical not
    Neg, // - - negation
    Pos, // + - positive (unary plus)
}

/// Type cast expression (e.g., x 作为 整数)
#[derive(Debug, Clone)]
pub struct TypeCastExpression {
    pub expression: Box<AstNode>,
    pub target_type: TypeNode,
    pub span: Span,
}

/// Function call expression
#[derive(Debug, Clone)]
pub struct FunctionCallExpression {
    pub module_qualifier: Option<String>, // 模块前缀，如 "数学" 在 "数学.最大值" 中
    pub callee: String,
    /// 显式泛型类型实参（如 `最大<整数>(3, 5)` → [整数]；普通调用为空）。
    pub type_arguments: Vec<TypeNode>,
    pub arguments: Vec<AstNode>,
    pub span: Span,
}

/// Indirect call expression on an arbitrary callable expression (e.g. `arr[0](x)`, `factory()(y)`).
#[derive(Debug, Clone)]
pub struct IndirectCallExpression {
    pub callee: Box<AstNode>,
    pub arguments: Vec<AstNode>,
    pub span: Span,
}

/// Defer statement (`延迟 stmt;` / `延迟 { ... }`), executed LIFO on function exit.
#[derive(Debug, Clone)]
pub struct DeferStatement {
    pub body: Vec<AstNode>,
    pub span: Span,
}

/// Error/option propagation postfix operator (`expr?`).
#[derive(Debug, Clone)]
pub struct TryPropagateExpression {
    pub expression: Box<AstNode>,
    pub span: Span,
}

/// Null-coalescing operator for `选项<T>` (`opt ?? fallback`).
#[derive(Debug, Clone)]
pub struct NullCoalesceExpression {
    pub left: Box<AstNode>,
    pub right: Box<AstNode>,
    pub span: Span,
}

/// Lightweight tuple literal expression: `(a, b)` or `(a, b, c)`.
#[derive(Debug, Clone)]
pub struct TupleLiteralExpression {
    pub elements: Vec<AstNode>,
    pub span: Span,
}

/// Tuple destructuring variable declaration: `变量 (x, y) = expr;`.
#[derive(Debug, Clone)]
pub struct TupleDestructureDeclaration {
    pub names: Vec<String>,
    pub initializer: Box<AstNode>,
    pub is_mutable: bool,
    pub span: Span,
}

/// Array slice expression: `arr[start..end]`, `arr[..end]`, `arr[start..]`, `arr[start 到 end]`.
#[derive(Debug, Clone)]
pub struct ArraySliceExpression {
    pub array: Box<AstNode>,
    pub start: Option<Box<AstNode>>,
    pub end: Option<Box<AstNode>>,
    pub inclusive: bool,
    pub span: Span,
}

/// Method call expression (e.g., obj.method(args))
#[derive(Debug, Clone)]
pub struct MethodCallExpression {
    pub object: Box<AstNode>,
    pub method_name: String,
    pub arguments: Vec<AstNode>,
    pub span: Span,
}

/// Assignment expression
#[derive(Debug, Clone)]
pub struct AssignmentExpression {
    pub target: Box<AstNode>, // Changed from String to Box<AstNode> to support complex LValues
    pub value: Box<AstNode>,
    pub span: Span,
}

/// Type node
#[derive(Debug, Clone, PartialEq)]
pub enum TypeNode {
    BasicType(BasicType),
    FnType(FunctionType),
    ArrayType(ArrayType),
    StructType(StructType),
    EnumType(EnumType),
    DictType(DictionaryType),
    ListType(ListType),
    SetType(SetType),
    ChannelType(ChannelType),
    PointerType(PointerType),
    RefType(ReferenceType),
    FutureType(Box<TypeNode>), // Future<T> - 异步操作的返回类型
    ResultType(ResultType),    // Result<T, E> - 结果类型
    OptionType(OptionType),    // Option<T> - 选项类型
    GenericType(GenericType),  // Generic<T1, T2, ...> - 泛型类型
    UnionType(UnionType),      // Union type
    TupleType(Vec<TypeNode>),  // Lightweight tuple type: (T1, T2, ...)
    CustomType(String),        // 引用已定义的自定义类型(结构体或枚举)
}

impl TypeNode {
    /// `通道<T>` → `T`；不是通道类型原样返回。通道创建表达式用它从类型构造器里取元素类型。
    pub fn unwrap_channel_element(self) -> TypeNode {
        match self {
            TypeNode::ChannelType(ct) => *ct.element_type,
            other => other,
        }
    }
}

/// Basic types
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BasicType {
    // 数值类型
    Int,   // i32
    Long,  // i64
    Short, // i16
    Byte,  // u8
    Float, // f64

    // 逻辑和文本类型
    Bool,   // bool
    Char,   // char
    String, // String
    Void,   // void/unit

    // 容器类型
    Array, // array
    Dict,  // map/dict
    List,  // Vec/List
    Set,   // Set

    // 指针和引用类型
    Pointer, // pointer
    Ref,     // reference
    MutRef,  // mutable reference
}

impl BasicType {
    /// Chinese Qi surface type name for user-facing diagnostics and docs.
    pub fn qi_name(self) -> &'static str {
        match self {
            BasicType::Int => "整数",
            BasicType::Long => "长整数",
            BasicType::Short => "短整数",
            BasicType::Byte => "字节",
            BasicType::Float => "浮点数",
            BasicType::Bool => "布尔",
            BasicType::Char => "字符",
            BasicType::String => "字符串",
            BasicType::Void => "空",
            BasicType::Array => "数组",
            BasicType::Dict => "字典",
            BasicType::List => "列表",
            BasicType::Set => "集合",
            BasicType::Pointer => "指针",
            BasicType::Ref => "引用",
            BasicType::MutRef => "可变引用",
        }
    }
}

/// Function type
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionType {
    pub parameters: Vec<TypeNode>,
    pub return_type: Box<TypeNode>,
}

/// Array type
#[derive(Debug, Clone, PartialEq)]
pub struct ArrayType {
    pub element_type: Box<TypeNode>,
    pub size: Option<usize>,
}

/// Array access expression (e.g., array[index])
#[derive(Debug, Clone)]
pub struct ArrayAccessExpression {
    pub array: Box<AstNode>,
    pub index: Box<AstNode>,
    pub span: Span,
}

/// Array literal expression (e.g., [1, 2, 3])
#[derive(Debug, Clone)]
pub struct ArrayLiteralExpression {
    pub elements: Vec<AstNode>,
    pub span: Span,
}

/// String concatenation expression (e.g., "hello" + " world")
#[derive(Debug, Clone)]
pub struct StringConcatExpression {
    pub left: Box<AstNode>,
    pub right: Box<AstNode>,
    pub span: Span,
}

/// Struct declaration
#[derive(Debug, Clone)]
pub struct StructDeclaration {
    pub name: String,
    /// 泛型类型参数名（如 `对<T>` → ["T"]；非泛型为空）。
    pub type_params: Vec<String>,
    pub fields: Vec<StructField>,
    pub methods: Vec<MethodDeclaration>,
    pub visibility: Visibility,
    pub span: Span,
}

/// Struct field definition
#[derive(Debug, Clone)]
pub struct StructField {
    pub name: String,
    pub type_annotation: TypeNode,
    pub is_embedded: bool, // 支持嵌入字段（类似Go的匿名字段）
    /// Weak/unowned reference field (`弱 父节点: 节点`): does not retain/release and breaks ARC cycles.
    pub is_weak: bool,
    pub visibility: Visibility,
    /// 字段默认值（`图宽: 整数 = 1200`）—— v1 仅限常量字面量（登记结构体时校验）；
    /// 无默认为 None。字面量字面量不参与相等比较（见下方手写 PartialEq）。
    pub default: Option<Box<AstNode>>,
    /// 编译期注解（`@描述("...")` / `@可选`）。
    pub annotations: Vec<Annotation>,
    pub span: Span,
}

// 手写 PartialEq：沿用原派生语义（名字/类型/嵌入/可见性/span 全等），唯独略过
// default —— 默认值是常量字面量，不构成类型身份的一部分，且 AstNode 未实现 PartialEq
// （StructType/TypeNode 依赖 StructField: PartialEq，故不能直接丢掉该实现）。
impl PartialEq for StructField {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.type_annotation == other.type_annotation
            && self.is_embedded == other.is_embedded
            && self.is_weak == other.is_weak
            && self.visibility == other.visibility
            && self.span == other.span
    }
}

/// Method declaration (associated with a struct)
#[derive(Debug, Clone)]
pub struct MethodDeclaration {
    pub receiver_name: String,         // 接收者变量名，如 "自己"
    pub receiver_type: String,         // 接收者类型名
    pub is_receiver_mutable: bool,     // 接收者是否可变
    pub method_name: String,           // 方法名
    pub parameters: Vec<Parameter>,    // 方法参数
    pub return_type: Option<TypeNode>, // 返回类型
    pub body: Vec<AstNode>,            // 方法体
    pub visibility: Visibility,
    pub span: Span,
}

/// Enum declaration
#[derive(Debug, Clone)]
pub struct EnumDeclaration {
    pub name: String,
    /// 泛型类型参数名（如 `盒装<T>` → ["T"]；非泛型为空）。
    pub type_params: Vec<String>,
    pub variants: Vec<EnumVariant>,
    pub visibility: Visibility,
    pub span: Span,
}

/// Enum variant definition
#[derive(Debug, Clone, PartialEq)]
pub struct EnumVariant {
    pub name: String,
    pub value: Option<i64>, // Optional explicit value
    /// 变体载荷类型列表（如 `圆(浮点数)` → [浮点数]；`矩形(浮点数,浮点数)` → [浮点数,浮点数]）。
    /// 空 = 无载荷变体（C 风格）。任一变体非空 ⇒ 整个枚举装箱（堆指针表示）。
    pub payload: Vec<TypeNode>,
    pub span: Span,
}

/// Trait declaration (特性声明)
#[derive(Debug, Clone)]
pub struct TraitDeclaration {
    pub name: String,
    pub methods: Vec<TraitMethod>,
    pub visibility: Visibility,
    pub span: Span,
}

/// Trait method signature (特性方法签名)
#[derive(Debug, Clone)]
pub struct TraitMethod {
    pub name: String,
    pub parameters: Vec<Parameter>,
    pub return_type: Option<TypeNode>,
    pub has_default_impl: bool,             // 是否有默认实现
    pub default_body: Option<Vec<AstNode>>, // 默认实现体
    pub span: Span,
}

/// Implementation block (实现块)
#[derive(Debug, Clone)]
pub struct ImplementationBlock {
    pub trait_name: Option<String>, // 如果是 "实现 特性 对于 类型"，则有值
    pub target_type: String,        // 被实现的类型名
    pub methods: Vec<MethodDeclaration>,
    pub span: Span,
}

/// Struct type
#[derive(Debug, Clone, PartialEq)]
pub struct StructType {
    pub name: String,
    pub fields: Vec<StructField>,
    pub methods: Vec<String>, // 方法名列表
}

/// Enum type
#[derive(Debug, Clone, PartialEq)]
pub struct EnumType {
    pub name: String,
    pub variants: Vec<EnumVariant>,
}

/// Struct literal expression (e.g., Point { x: 1, y: 2 })
#[derive(Debug, Clone)]
pub struct StructLiteralExpression {
    pub struct_name: String,
    /// 泛型类型实参（如 `对<整数> { … }` → [整数]；普通字面量为空）。
    pub type_arguments: Vec<TypeNode>,
    pub fields: Vec<StructFieldValue>,
    /// spread 更新基值（`新建 元信息 { ..旧值, 标题: "改" }`）—— None 表示无 spread。
    /// 基值须与本结构体同类型；未被 fields 显式覆盖的字段从基值逐字段拷贝
    /// （RC 字段拷贝时 retain，见 生成结构体字面量）。
    pub spread_base: Option<Box<AstNode>>,
    pub span: Span,
}

/// Struct field value in literal
#[derive(Debug, Clone)]
pub struct StructFieldValue {
    pub name: String,
    pub value: Box<AstNode>,
    pub span: Span,
}

/// Field access expression (e.g., point.x)
#[derive(Debug, Clone)]
pub struct FieldAccessExpression {
    pub object: Box<AstNode>,
    pub field: String,
    pub span: Span,
}

/// Await expression (e.g., 等待 async_function())
#[derive(Debug, Clone)]
pub struct AwaitExpression {
    pub expression: Box<AstNode>,
    pub span: Span,
}

// Additional type definitions for complete type system support

/// Dictionary type (map/dict)
#[derive(Debug, Clone, PartialEq)]
pub struct DictionaryType {
    pub key_type: Box<TypeNode>,
    pub value_type: Box<TypeNode>,
}

/// List type (Vec/List)
#[derive(Debug, Clone, PartialEq)]
pub struct ListType {
    pub element_type: Box<TypeNode>,
}

/// Set type
#[derive(Debug, Clone, PartialEq)]
pub struct SetType {
    pub element_type: Box<TypeNode>,
}

/// Channel type
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelType {
    pub element_type: Box<TypeNode>,
}

/// Pointer type
#[derive(Debug, Clone, PartialEq)]
pub struct PointerType {
    pub target_type: Box<TypeNode>,
}

/// Reference type
#[derive(Debug, Clone, PartialEq)]
pub struct ReferenceType {
    pub target_type: Box<TypeNode>,
    pub is_mutable: bool, // true for 可变引用, false for 引用
}

// ===== 并发语法节点 | Concurrency Syntax Nodes =====

/// Goroutine spawn expression (e.g., 启动 function();)
#[derive(Debug, Clone)]
pub struct GoroutineSpawnExpression {
    pub expression: Box<AstNode>,
    pub span: Span,
}

/// 定长数组构造（`数组<类型>(个数)`）—— 长度是运行期才知道的那种。
///
/// 数组字面量 `[a, b, c]` 只能写死元素，而服务端渲染、数据库查询这类场景
/// 长度要到运行时才知道。语法照 `通道<T>(n)` 那套，读起来是一家的。
#[derive(Debug, Clone)]
pub struct ArrayCreateExpression {
    pub element_type: TypeNode,
    pub length: Box<AstNode>,
    pub span: Span,
}

/// 泛型字典构造（`新建 字典<K, V>()` / `新建 字典<K, V> {}` / `新建 字典<K, V> { k => v, ... }`）
#[derive(Debug, Clone)]
pub struct DictCreateExpression {
    pub key_type: TypeNode,
    pub value_type: TypeNode,
    pub entries: Vec<(AstNode, AstNode)>,
    pub span: Span,
}

/// Channel create expression (e.g., 通道<类型>())
#[derive(Debug, Clone)]
pub struct ChannelCreateExpression {
    /// **元素类型**本身（`通道<字符串>()` 里的 `字符串`），不是 `通道<字符串>` 整体。
    /// 文法里 ChannelTypeConstructor 产出的是 通道类型 包装，创建表达式要先拆开
    /// （TypeNode::unwrap_channel_element）—— 以前没拆，后端/检查器都把元素当成「通道」，
    /// 推不出类型就退回 整数：`变量 x = <- 字符串通道` 打印出指针地址。
    pub element_type: TypeNode,
    pub capacity: Option<Box<AstNode>>, // Optional buffer capacity
    pub span: Span,
}

/// Channel send expression (e.g., channel <- value)
#[derive(Debug, Clone)]
pub struct ChannelSendExpression {
    pub channel: Box<AstNode>,
    pub value: Box<AstNode>,
    pub span: Span,
}

/// Channel receive expression (e.g., <-channel)
#[derive(Debug, Clone)]
pub struct ChannelReceiveExpression {
    pub channel: Box<AstNode>,
    pub span: Span,
}

/// Select expression (e.g., 选择 { case <-channel: ... })
#[derive(Debug, Clone)]
pub struct SelectExpression {
    pub cases: Vec<SelectCase>,
    pub default_case: Option<SelectCase>,
    pub timeout_case: Option<SelectCase>,
    pub span: Span,
}

/// Select case (branch in select statement)
#[derive(Debug, Clone)]
pub struct SelectCase {
    pub kind: SelectCaseKind,
    pub body: Vec<AstNode>,
    pub span: Span,
}

/// Address-of expression (&variable)
#[derive(Debug, Clone)]
pub struct AddressOfExpression {
    pub expression: Box<AstNode>,
    pub span: Span,
}

/// Dereference expression (*pointer)
#[derive(Debug, Clone)]
pub struct DereferenceExpression {
    pub expression: Box<AstNode>,
    pub span: Span,
}

/// Select case kinds
#[derive(Debug, Clone)]
pub enum SelectCaseKind {
    /// Channel receive case: case <-channel:
    ChannelRecv {
        channel: Box<AstNode>,
        variable: Option<String>,
    },
    /// Channel send case: case channel <- value:
    ChannelSend {
        channel: Box<AstNode>,
        value: Box<AstNode>,
    },
    /// Default case: 默认:
    Default,
    /// Timeout case: 情况 超时(毫秒):
    Timeout { ms: Box<AstNode> },
}

// ===== 新增语言特性的 AST 节点 | New Language Features AST Nodes =====

/// Try statement (尝试语句) - try/catch/finally
#[derive(Debug, Clone)]
pub struct TryStatement {
    pub try_body: Vec<AstNode>,
    pub catch_clauses: Vec<CatchClause>,
    pub finally_body: Option<Vec<AstNode>>,
    pub span: Span,
}

/// Catch clause (捕获子句)
#[derive(Debug, Clone)]
pub struct CatchClause {
    pub error_var: Option<String>,    // 错误变量名
    pub error_type: Option<TypeNode>, // 错误类型
    pub body: Vec<AstNode>,
    pub span: Span,
}

/// Throw statement (抛出语句)
#[derive(Debug, Clone)]
pub struct ThrowStatement {
    pub expression: Box<AstNode>,
    pub span: Span,
}

/// Closure expression (闭包表达式)
#[derive(Debug, Clone)]
pub struct ClosureExpression {
    pub parameters: Vec<Parameter>,
    pub return_type: Option<TypeNode>,
    pub body: Vec<AstNode>,
    pub captures: Vec<String>, // 捕获的外部变量
    /// 弱捕获名单（`闭包 [弱 自身] {...}` 里标注 `弱` 的变量名）。
    /// 弱捕获不增引用计数（unowned 语义），用于打破 self.回调 = 闭包{self...} 型引用环。
    pub weak_captures: Vec<String>,
    pub span: Span,
}

/// Match expression (匹配表达式)
#[derive(Debug, Clone)]
pub struct MatchExpression {
    pub value: Box<AstNode>,
    pub arms: Vec<MatchArm>,
    pub span: Span,
}

/// Match arm (匹配分支)
#[derive(Debug, Clone)]
pub struct MatchArm {
    pub pattern: MatchPattern,
    pub guard: Option<Box<AstNode>>, // 可选的守卫条件
    pub body: Vec<AstNode>,
    pub span: Span,
}

/// Match pattern (匹配模式)
#[derive(Debug, Clone)]
pub enum MatchPattern {
    /// Literal pattern: 1, "hello", true
    Literal(LiteralValue),
    /// Variable binding: x
    Binding(String),
    /// Wildcard pattern: _
    Wildcard,
    /// Struct pattern: Point { x, y }
    StructPattern {
        struct_name: String,
        fields: Vec<(String, MatchPattern)>,
    },
    /// Enum variant pattern: Some(x), None
    EnumVariantPattern {
        enum_name: Option<String>,
        variant_name: String,
        bindings: Vec<MatchPattern>,
    },
    /// Tuple pattern: (x, y)
    TuplePattern(Vec<MatchPattern>),
    /// Array pattern: [a, b, c]
    ArrayPattern(Vec<MatchPattern>),
    /// Range pattern: 1..10
    RangePattern {
        start: Option<Box<AstNode>>,
        end: Option<Box<AstNode>>,
        inclusive: bool,
    },
    /// Or pattern: A | B
    OrPattern(Vec<MatchPattern>),
}

/// Union declaration (联合体声明)
#[derive(Debug, Clone)]
pub struct UnionDeclaration {
    pub name: String,
    pub variants: Vec<UnionVariant>,
    pub visibility: Visibility,
    pub span: Span,
}

/// Union variant (联合体变体)
#[derive(Debug, Clone, PartialEq)]
pub struct UnionVariant {
    pub name: String,
    pub type_annotation: TypeNode,
    pub span: Span,
}

/// Async block expression (异步块表达式)
#[derive(Debug, Clone)]
pub struct AsyncBlockExpression {
    pub body: Vec<AstNode>,
    pub span: Span,
}

/// Format string expression (格式字符串表达式) - f"Hello {name}!"
#[derive(Debug, Clone)]
pub struct FormatStringExpression {
    /// Parts of the format string - either literal text or expressions to interpolate
    pub parts: Vec<FormatStringPart>,
    pub span: Span,
}

/// Part of a format string - either literal text or an interpolated expression
#[derive(Debug, Clone)]
pub enum FormatStringPart {
    /// Literal string text
    Text(String),
    /// Interpolated expression with optional format specifier
    Expr {
        expr: Box<AstNode>,
        format: Option<String>,
    },
}

// ===== 泛型支持 | Generic Support =====

/// Generic parameter (泛型参数)
#[derive(Debug, Clone, PartialEq)]
pub struct GenericParameter {
    pub name: String,
    pub bounds: Vec<String>, // 类型约束 (特性名)
    pub default: Option<TypeNode>,
}

/// Generic type (泛型类型)
#[derive(Debug, Clone, PartialEq)]
pub struct GenericType {
    pub base_type: String,
    pub type_arguments: Vec<TypeNode>,
}

// ===== 结果类型和选项类型 | Result and Option Types =====

/// Result type: 结果<成功类型, 错误类型>
#[derive(Debug, Clone, PartialEq)]
pub struct ResultType {
    pub ok_type: Box<TypeNode>,
    pub err_type: Box<TypeNode>,
}

/// Option type: 选项<类型>
#[derive(Debug, Clone, PartialEq)]
pub struct OptionType {
    pub inner_type: Box<TypeNode>,
}

/// Union type (联合体类型)
#[derive(Debug, Clone, PartialEq)]
pub struct UnionType {
    pub name: String,
    pub variants: Vec<UnionVariant>,
}

/// 显式泛型调用（turbofish 形态）的语法动作：`最大::<整数>(3, 5)`。
/// callee 位必须是裸标识符（函数名）。
/// （LALRPOP 语法文件不能放顶层 fn，动作辅助函数集中在这里。）
#[allow(non_snake_case)]
pub fn make_generic_call(
    callee: AstNode,
    targs: Vec<TypeNode>,
    args: Vec<AstNode>,
    sp_l: usize,
    sp_r: usize,
) -> Result<
    AstNode,
    lalrpop_util::ParseError<usize, lalrpop_util::lexer::Token<'static>, &'static str>,
> {
    match callee {
        AstNode::IdentExpr(id) => Ok(AstNode::CallExpr(FunctionCallExpression {
            module_qualifier: None,
            callee: id.name,
            type_arguments: targs,
            arguments: args,
            span: Span::new(sp_l, sp_r),
        })),
        _ => Err(lalrpop_util::ParseError::User {
            error: "显式泛型类型实参只能跟在函数名后，例如 最大::<整数>(3, 5)",
        }),
    }
}

/// 整数字面量文本 → i64。词法层已保证形状（见 grammar 的三条正则），这里只做换算。
///
/// - 十进制 `1_000_000`：下划线只是分组，去掉后按 i64 解析，超出 i64 报错。
/// - 十六进制 `0xFF_FF` / 二进制 `0b1010_0101`：按 **64 位位模式** 解析
///   （上限 u64::MAX，再按补码当 i64）。`0xFFFF_FFFF_FFFF_FFFF` 就是 -1 ——
///   写位掩码的人要的正是这些位，而不是「超出范围」。
pub fn parse_int_literal(text: &str) -> Result<i64, &'static str> {
    let digits: String = text.chars().filter(|c| *c != '_').collect();
    let (radix, body) = if let Some(rest) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        (16, rest)
    } else if let Some(rest) = digits
        .strip_prefix("0b")
        .or_else(|| digits.strip_prefix("0B"))
    {
        (2, rest)
    } else {
        return digits
            .parse::<i64>()
            .map_err(|_| "整数字面量超出范围（整数 是 64 位有符号，最大 9223372036854775807）");
    };
    u64::from_str_radix(body, radix)
        .map(|v| v as i64)
        .map_err(|_| "十六进制 / 二进制整数字面量超出 64 位")
}

/// Helper function to unescape string literals
pub fn unescape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                match next {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    '\'' => out.push('\''),
                    '0' => out.push('\0'),
                    _ => out.push(next),
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Parse a format string content into a FormatStringExpression
/// Format: "text {expr} more text {expr2}" -> FormatStringExpression with parts
pub fn parse_format_string(content: &str) -> AstNode {
    let mut parts = Vec::new();
    let mut current_text = String::new();
    let chars: Vec<char> = content.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            // Handle escape sequences
            match chars[i + 1] {
                'n' => current_text.push('\n'),
                't' => current_text.push('\t'),
                'r' => current_text.push('\r'),
                '\\' => current_text.push('\\'),
                '"' => current_text.push('"'),
                '{' => current_text.push('{'),
                '}' => current_text.push('}'),
                c => current_text.push(c),
            }
            i += 2;
            continue;
        }

        // 洞的花括号全/半角等价：{名字} 与 ｛名字｝ 都是插值洞（中文输入法免切换）
        if chars[i] == '{' || chars[i] == '｛' {
            // Save current text if any
            if !current_text.is_empty() {
                parts.push(FormatStringPart::Text(current_text.clone()));
                current_text.clear();
            }

            // Find matching closing brace
            let start = i + 1;
            if chars[i] == '{' {
                // 半角洞：共用扫描器找配对的 }。洞里的字符串 / 反引号串 / 字符字面量
                // 整段跳过，其中的 {、}、" 都不算数 —— f"{取(表, "}")}" 是一个洞
                i = crate::parser::interpolation_hole_close(&chars, start).unwrap_or(chars.len());
            } else {
                // 全角洞 ｛…｝：老扫描法原样保留（全角括号共用扫描器不认）
                let mut brace_depth = 1;
                i += 1;
                while i < chars.len() && brace_depth > 0 {
                    if chars[i] == '"' {
                        // 洞内字符串字面量：整串跳过，其中的 {}/｛｝ 不参与平衡
                        i += 1;
                        while i < chars.len() && chars[i] != '"' {
                            if chars[i] == '\\' {
                                i += 1;
                            }
                            i += 1;
                        }
                    } else if chars[i] == '{' || chars[i] == '｛' {
                        brace_depth += 1;
                    } else if chars[i] == '}' || chars[i] == '｝' {
                        brace_depth -= 1;
                    }
                    if brace_depth > 0 {
                        i += 1;
                    }
                }
            }

            if i < chars.len() && (chars[i] == '}' || chars[i] == '｝') {
                let expr_str: String = chars[start..i].iter().collect();
                let expr_str = expr_str.trim();

                // 洞在这里就解析成真表达式。以前只造一个「名字是洞原文」的裸标识符，
                // 让 codegen / 类型检查各自再解析一遍 —— 没再解析的地方就看不见洞里
                // 的东西：闭包捕获分析碰到 "${号 * 10}" 只看到一个叫「号 * 10」的
                // 名字，号 于是漏捕，报「未声明的变量」。
                // 解析失败就退回老的裸标识符：codegen 那边照旧报「不是合法表达式」，
                // 报错位置和措辞都不变。
                let expr = match crate::parser::cached_expr_parser().parse(expr_str) {
                    Ok(node) => node,
                    Err(_) => AstNode::IdentExpr(IdentifierExpression {
                        name: expr_str.to_string(),
                        span: Default::default(),
                    }),
                };

                parts.push(FormatStringPart::Expr {
                    expr: Box::new(expr),
                    format: None,
                });
                i += 1;
            }
            continue;
        }

        current_text.push(chars[i]);
        i += 1;
    }

    // Save any remaining text
    if !current_text.is_empty() {
        parts.push(FormatStringPart::Text(current_text));
    }

    AstNode::FormatStringExpr(FormatStringExpression {
        parts,
        span: Default::default(),
    })
}

// ── 内建类型名 → 类型节点 ────────────────────────────────────────────
//
// qi 2.0 起 `整数` / `字符串` / `列表` / `结果` 这些**不再是语法关键字**，
// 而是普通标识符加一张预定义名字表。
//
// 为什么这么改：LALRPOP 内建词法器里字面量优先于标识符正则，只要一个词在
// 语法里出现过，它就永远当不成名字 —— 用户写 `变量 结果: 整数` 只会收到
// 「意外的标记 `结果`」。想放行就得在 `Identifier` 里逐个列出来，而实测往
// `Identifier` 加 29 个候选会让 LR 状态表爆炸（十几分钟没编完）。
//
// 反过来做就便宜了：把这些字面量从语法里**删掉**，走已有的 `TypeName` /
// `GenericUserType` 那条路，在动作里按名字映射。语法规则更少、状态更少，
// 而且这些词自动在所有位置变回普通标识符。

/// 裸类型名：内建的映射成基础类型节点，其余当自定义类型。
pub fn type_node_from_name(name: String) -> TypeNode {
    match name.as_str() {
        "整数" => TypeNode::BasicType(BasicType::Int),
        "长整数" => TypeNode::BasicType(BasicType::Long),
        "短整数" => TypeNode::BasicType(BasicType::Short),
        "字节" => TypeNode::BasicType(BasicType::Byte),
        "浮点数" => TypeNode::BasicType(BasicType::Float),
        "布尔" => TypeNode::BasicType(BasicType::Bool),
        "字符" => TypeNode::BasicType(BasicType::Char),
        "字符串" => TypeNode::BasicType(BasicType::String),
        "空" => TypeNode::BasicType(BasicType::Void),
        // 裸 `指针` = 不透明 C void*（C FFI 句柄：malloc/free/上下文指针）
        "指针" => TypeNode::BasicType(BasicType::Pointer),
        _ => TypeNode::CustomType(name),
    }
}

/// 带类型参数的名字：`列表<T>` / `结果<T,E>` / `指针<T>` 这些映射成专用节点，
/// 其余走泛型自定义类型。参数个数对不上就退回泛型节点，让后面的检查去报错，
/// 语法层不做数量校验。
pub fn generic_type_node_from_name(name: String, mut args: Vec<TypeNode>) -> TypeNode {
    match (name.as_str(), args.len()) {
        ("数组", 1) => TypeNode::ArrayType(ArrayType {
            element_type: Box::new(args.remove(0)),
            size: None,
        }),
        ("列表", 1) => TypeNode::ListType(ListType {
            element_type: Box::new(args.remove(0)),
        }),
        ("通道", 1) => TypeNode::ChannelType(ChannelType {
            element_type: Box::new(args.remove(0)),
        }),
        ("未来", 1) => TypeNode::FutureType(Box::new(args.remove(0))),
        ("指针", 1) => TypeNode::PointerType(PointerType {
            target_type: Box::new(args.remove(0)),
        }),
        ("选项", 1) => TypeNode::OptionType(OptionType {
            inner_type: Box::new(args.remove(0)),
        }),
        // `结果<T>` 的错误类型默认字符串 —— 与 2.0 之前的语法规则一致
        ("结果", 1) => TypeNode::ResultType(ResultType {
            ok_type: Box::new(args.remove(0)),
            err_type: Box::new(TypeNode::BasicType(BasicType::String)),
        }),
        ("结果", 2) => {
            let err = args.remove(1);
            TypeNode::ResultType(ResultType {
                ok_type: Box::new(args.remove(0)),
                err_type: Box::new(err),
            })
        }
        ("字典", 2) => {
            let value_type = args.remove(1);
            TypeNode::DictType(DictionaryType {
                key_type: Box::new(args.remove(0)),
                value_type: Box::new(value_type),
            })
        }
        _ => TypeNode::GenericType(GenericType {
            base_type: name,
            type_arguments: args,
        }),
    }
}

/// `新建 名<T...> {}`：当 `名 == "字典"` 且恰好 2 个类型实参时构造空泛型字典，否则构造空泛型结构体。
pub fn generic_empty_brace_expr(name: String, mut targs: Vec<TypeNode>, span: Span) -> AstNode {
    if name == "字典" && targs.len() == 2 {
        let value_type = targs.remove(1);
        AstNode::DictNewExpr(DictCreateExpression {
            key_type: targs.remove(0),
            value_type,
            entries: vec![],
            span,
        })
    } else {
        AstNode::StructInitExpr(StructLiteralExpression {
            struct_name: name,
            type_arguments: targs,
            fields: vec![],
            spread_base: None,
            span,
        })
    }
}

/// `新建 名<K, V> { k => v, ... }` / `新建 名<K, V>()`：仅用于泛型字典构造。
pub fn generic_dict_create_expr(
    name: String,
    mut targs: Vec<TypeNode>,
    entries: Vec<(AstNode, AstNode)>,
    span: Span,
) -> Result<AstNode, &'static str> {
    if name == "字典" && targs.len() == 2 {
        let value_type = targs.remove(1);
        Ok(AstNode::DictNewExpr(DictCreateExpression {
            key_type: targs.remove(0),
            value_type,
            entries,
            span,
        }))
    } else {
        Err("只有 字典<键类型, 值类型> 支持该构造语法")
    }
}

/// 普通赋值左值校验：`a = b` / `s.f = b` / `a[i] = b`；非法左值返回语法错而非 panic。
pub fn make_assign_expr(
    left: AstNode,
    right: AstNode,
    span: Span,
) -> Result<AstNode, &'static str> {
    match &left {
        AstNode::IdentExpr(_) | AstNode::FieldAccessExpr(_) | AstNode::IndexExpr(_) => {
            Ok(AstNode::AssignExpr(AssignmentExpression {
                target: Box::new(left),
                value: Box::new(right),
                span,
            }))
        }
        _ => Err("无效的赋值目标：只能给变量、字段或下标赋值"),
    }
}

/// 复合赋值脱糖：`a += b` → `a = a + b`；非法左值返回语法错而非 panic。
pub fn make_compound_assign_expr(
    left: AstNode,
    operator: BinaryOperator,
    right: AstNode,
    span: Span,
) -> Result<AstNode, &'static str> {
    match &left {
        AstNode::IdentExpr(_) | AstNode::FieldAccessExpr(_) | AstNode::IndexExpr(_) => {
            Ok(AstNode::AssignExpr(AssignmentExpression {
                target: Box::new(left.clone()),
                value: Box::new(AstNode::BinaryExpr(BinaryExpression {
                    left: Box::new(left),
                    operator,
                    right: Box::new(right),
                    span,
                })),
                span,
            }))
        }
        _ => Err("无效的赋值目标：只能给变量、字段或下标赋值"),
    }
}

/// 管道运算符脱糖：`x |> f` → `f(x)`，`x |> f(a, b)` → `f(x, a, b)`，`x |> m.f(a)` → `m.f(x, a)`，
/// `x |> expr` → `expr(x)`（间接调用）。
pub fn make_pipe_expr(lhs: AstNode, rhs: AstNode, span: Span) -> AstNode {
    match rhs {
        AstNode::CallExpr(mut c) => {
            c.arguments.insert(0, lhs);
            c.span = span;
            AstNode::CallExpr(c)
        }
        AstNode::MethodCallExpr(mut mc) => {
            mc.arguments.insert(0, lhs);
            mc.span = span;
            AstNode::MethodCallExpr(mc)
        }
        AstNode::IdentExpr(id) => AstNode::CallExpr(FunctionCallExpression {
            module_qualifier: None,
            callee: id.name,
            type_arguments: vec![],
            arguments: vec![lhs],
            span,
        }),
        other => AstNode::IndirectCallExpr(IndirectCallExpression {
            callee: Box::new(other),
            arguments: vec![lhs],
            span,
        }),
    }
}

/// 单表达式箭头体脱糖：`=> expr` → `{ 返回 expr; }`。
pub fn make_arrow_body(expr: AstNode, span: Span) -> Vec<AstNode> {
    vec![AstNode::ReturnStmt(ReturnStatement {
        value: Some(Box::new(expr)),
        span,
    })]
}
