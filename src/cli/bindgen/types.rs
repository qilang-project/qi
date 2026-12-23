//! `qi 绑定` 的类型翻译层 —— C 类型串 → qi 类型，以及 #define 的数字字面量。
//!
//! 跟 绑定生成.rs 分家的理由：那边全是「跟 clang 打交道」（起进程、走 AST JSON、
//! 追行标记、排版输出），这边全是纯字符串→类型的判断，没有任何 IO。
//! 拆开之后这一半可以完全靠单元测试盯住 —— 类型映射恰恰是最容易出静默错误的地方
//! （`Bytef *` 少展开一层就成了 字符串，C 往里一写就是内存损坏）。

use std::collections::HashMap;

use serde_json::Value;

/// C 类型翻过来的 qi 类型。只有这几种能出现在外部块里。
#[derive(Clone, PartialEq, Debug)]
pub(super) enum TypeMapping {
    Int,
    Float,
    String,
    Pointer,
    Void,
    /// C 回调槽：`函数(形参...): 返回`
    Function(Vec<TypeMapping>, Box<TypeMapping>),
}

impl TypeMapping {
    pub(super) fn qi_syntax(&self) -> String {
        match self {
            TypeMapping::Int => "整数".to_string(),
            TypeMapping::Float => "浮点数".to_string(),
            TypeMapping::String => "字符串".to_string(),
            TypeMapping::Pointer => "指针".to_string(),
            TypeMapping::Void => "空".to_string(),
            TypeMapping::Function(arg, ret_val) => {
                let ps: Vec<String> = arg.iter().map(|p| p.qi_syntax()).collect();
                format!("函数({}): {}", ps.join(", "), ret_val.qi_syntax())
            }
        }
    }
}

// ───────────────────────── C 类型 → qi 类型 ─────────────────────────

/// 取 (原始 qualType, 该用的类型串)。clang 给了 desugaredQualType 就用它。
pub(super) fn get_type_str(t: &Value) -> (String, String) {
    let orig = t
        .get("qualType")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let used = t
        .get("desugaredQualType")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| orig.clone());
    (orig, used)
}

/// 去掉限定词、把 `*` 的空白规整成 `T *` / `T **`。
///
/// 带括号的（函数指针 `int (*)(char *)`）原样放过 —— 这里的「把星号都挪到末尾」
/// 对它是毁灭性的：`int (*)(void *)` 会被压成 `int ( ) ( void ) **`，
/// 函数指针的形状就没了。这类串由 映射类型 单独走一条路，逐段再规范化。
fn normalize_c_type(s: &str) -> String {
    if s.contains('(') {
        return s.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    let mut word: Vec<String> = Vec::new();
    let mut star = 0usize;
    for slice_val in s.replace('*', " * ").split_whitespace() {
        match slice_val {
            "const"
            | "volatile"
            | "restrict"
            | "__restrict"
            | "__restrict__"
            | "_Nullable"
            | "_Nonnull"
            | "_Null_unspecified"
            | "__unsafe_unretained"
            | "__strong" => {}
            "*" => star += 1,
            other => word.push(other.to_string()),
        }
    }
    let base_val = word.join(" ");
    if star == 0 {
        base_val
    } else {
        format!("{} {}", base_val, "*".repeat(star))
    }
}

/// 按 typedef 表把类型串展开到底。`Bytef *` → `unsigned char *`。
pub(super) fn resolve_typedef(s: &str, alias: &HashMap<String, String>) -> String {
    let mut curr = normalize_c_type(s);
    for _ in 0..16 {
        let (base_val, star) = strip_pointer(&curr);
        if !is_c_ident(&base_val) {
            break;
        }
        let Some(base_ty) = alias.get(&base_val) else {
            break;
        };
        let new_val = normalize_c_type(base_ty);
        // typedef struct Foo Foo; —— 展开后还是自己，停。
        let expanded = if star == 0 {
            new_val.clone()
        } else {
            format!("{} {}", new_val, "*".repeat(star))
        };
        if expanded == curr {
            break;
        }
        curr = normalize_c_type(&expanded);
    }
    curr
}

fn strip_pointer(s: &str) -> (String, usize) {
    let star = s.chars().filter(|c| *c == '*').count();
    (s.replace('*', "").trim().to_string(), star)
}

fn is_c_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !s.chars().next().unwrap().is_ascii_digit()
}

const FLOAT_TYPES: &[&str] = &["float", "double", "long double"];

const INT_TYPES: &[&str] = &[
    "int",
    "signed",
    "signed int",
    "unsigned",
    "unsigned int",
    "char",
    "signed char",
    "unsigned char",
    "short",
    "short int",
    "signed short",
    "signed short int",
    "unsigned short",
    "unsigned short int",
    "long",
    "long int",
    "signed long",
    "signed long int",
    "unsigned long",
    "unsigned long int",
    "long long",
    "long long int",
    "signed long long",
    "signed long long int",
    "unsigned long long",
    "unsigned long long int",
    "_Bool",
    "bool",
    "wchar_t",
];

/// C 里宽度 < 64 位的有符号整数 —— 返回位会出 4294967295 那个坑。
const NARROW_SIGNED_TYPES: &[&str] = &[
    "int",
    "signed",
    "signed int",
    "char",
    "signed char",
    "short",
    "short int",
    "signed short",
    "signed short int",
    "wchar_t",
];

pub(super) fn is_narrow_signed_int(s: &str) -> bool {
    let n = normalize_c_type(s);
    NARROW_SIGNED_TYPES.contains(&n.as_str()) || n.starts_with("enum ")
}

/// 类型出现的位置 —— 同一个 `char *` 在三个位置要翻成三种东西。
#[derive(Clone, Copy, PartialEq)]
pub(super) enum TypePos {
    Param,
    Return,
    /// C 回调签名里（形参与返回都算）
    Callback,
}

/// C 类型串 → qi 类型。
///
/// `char *` 的三分法（这是本生成器唯一一处「不照字面翻」的地方）：
///   - 返回位：→ 字符串。C 给的裸串在调用点被拷进 qi 自己的堆串，只读不写，安全。
///   - 参数位且带 const（`const char *`）：→ 字符串。是输入串，C 保证不写。
///   - 参数位不带 const（`char *`）：→ 指针。这种十有八九是**输出缓冲区**
///     （`gzgets(file, buf, len)`），翻成 字符串 就等于把 qi 的 ARC 堆串
///     交给 C 去写 —— 字面量还可能在只读段里，一写就是静默的内存损坏。
///     宁可让人用 malloc + 内存:: 原语自己配缓冲，也不留这个坑。
///   - 回调签名里：一律 指针。qi 的 字符串 是带隐藏 ARC header 的堆对象，
///     让 qi 回调按 字符串 接住 C 递来的裸 `const char*`，第一次读 header
///     就越界到串数据前面去了（这条是编译器 校验回调签名 定的，不是这里加的）。
pub(super) fn map_c_type(
    used: &str,
    orig: &str,
    alias: &HashMap<String, String>,
    bits: TypePos,
) -> Result<TypeMapping, String> {
    let in_callback = bits == TypePos::Callback;
    // va_list 在 arm64 上 desugar 成 char*，放过去会被当成字符串，必须先拦。
    if orig.contains("va_list") || used.contains("va_list") {
        return Err("是 va_list —— 没有对应的 qi 类型".to_string());
    }
    let s = resolve_typedef(used, alias);

    if s.contains("(^)") {
        return Err("是 Objective-C block —— 不是 C 函数指针".to_string());
    }
    if let Some(i) = s.find("(*)") {
        if in_callback {
            return Err("是嵌套函数指针 —— 回调签名里放不下".to_string());
        }
        let ret_str = s[..i].trim().to_string();
        let tail = &s[i + 3..];
        let param_str =
            paren_contents(tail).ok_or_else(|| format!("函数指针类型 `{}` 看不懂", s))?;
        let ret = map_c_type(&ret_str, &ret_str, alias, TypePos::Callback)?;
        let mut params = Vec::new();
        for p in split_top_commas(&param_str) {
            let p = p.trim();
            if p == "void" || p.is_empty() {
                continue;
            }
            if p == "..." {
                return Err("是变参回调 —— C 回调槽不支持 `...`".to_string());
            }
            params.push(map_c_type(p, p, alias, TypePos::Callback)?);
        }
        return Ok(TypeMapping::Function(params, Box::new(ret)));
    }
    // 数组形参在 C 里退化成指针，clang 一般已经给成指针；兜个底。
    if s.contains('[') {
        return Ok(TypeMapping::Pointer);
    }
    if s.ends_with('*') {
        let (base_val, star) = strip_pointer(&s);
        if star == 1 && base_val == "char" && !in_callback {
            let read_only =
                bits == TypePos::Return || ptr_points_to_const(used) || ptr_points_to_const(orig);
            if read_only {
                return Ok(TypeMapping::String);
            }
        }
        return Ok(TypeMapping::Pointer);
    }
    if s == "void" {
        return Ok(TypeMapping::Void);
    }
    if FLOAT_TYPES.contains(&s.as_str()) {
        return Ok(TypeMapping::Float);
    }
    if INT_TYPES.contains(&s.as_str()) || s.starts_with("enum ") {
        return Ok(TypeMapping::Int);
    }
    if s.starts_with("struct ") || s.starts_with("union ") {
        return Err(format!(
            "是按值传的 {} —— 生成器 v1 不产出结构体声明，请手写（见 examples/advanced/FFI与导出库/指针与结构体返回.qi）",
            s
        ));
    }
    Err(format!("是不支持的 C 类型 `{}`", s))
}

/// 指针**指向的东西**是不是 const。看最后一个 `*` 前面有没有 const：
/// `const char *`（指向常量）→ 真；`char *const`（指针本身是常量，内容可写）→ 假。
fn ptr_points_to_const(s: &str) -> bool {
    match s.rfind('*') {
        Some(i) => s[..i].contains("const"),
        None => false,
    }
}

/// 从函数类型串 `RET (ARGS)` 里切出 RET：从尾巴上那个 `)` 反向配对找到它的 `(`。
pub(super) fn split_ret_type(fn_type: &str) -> Option<String> {
    let s = fn_type.trim();
    if !s.ends_with(')') {
        return None;
    }
    let byte_val: Vec<char> = s.chars().collect();
    let mut depth = 0i32;
    for i in (0..byte_val.len()).rev() {
        match byte_val[i] {
            ')' => depth += 1,
            '(' => {
                depth -= 1;
                if depth == 0 {
                    let ret: String = byte_val[..i].iter().collect();
                    let ret = ret.trim().to_string();
                    // `int (*(int))(void)` 这种返回函数指针的，前缀里还带括号，判掉。
                    if ret.is_empty() || ret.contains('(') {
                        return None;
                    }
                    return Some(ret);
                }
            }
            _ => {}
        }
    }
    None
}

/// 取开头那个 `(...)` 里的内容（要求 s 以 `(` 开头）。
fn paren_contents(s: &str) -> Option<String> {
    let s = s.trim_start();
    let byte_val: Vec<char> = s.chars().collect();
    if byte_val.first() != Some(&'(') {
        return None;
    }
    let mut depth = 0i32;
    for (i, c) in byte_val.iter().enumerate() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(byte_val[1..i].iter().collect());
                }
            }
            _ => {}
        }
    }
    None
}

fn split_top_commas(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut curr = String::new();
    for c in s.chars() {
        match c {
            '(' | '[' => {
                depth += 1;
                curr.push(c);
            }
            ')' | ']' => {
                depth -= 1;
                curr.push(c);
            }
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut curr));
            }
            _ => curr.push(c),
        }
    }
    if !curr.trim().is_empty() {
        out.push(curr);
    }
    out
}

// ───────────────────────── 宏值 ─────────────────────────

/// 只收「纯数字字面量」的宏。返回 qi 写得出来的十进制文本。
/// qi 没有 `0x` 字面量，十六/八进制在这里就换算成十进制。
pub(super) fn parse_numeric_macro(orig: &str) -> Option<String> {
    let mut s = orig.trim();
    if s.is_empty() {
        return None;
    }
    // 去掉行尾注释。
    if let Some(i) = s.find("/*") {
        s = s[..i].trim();
    }
    if let Some(i) = s.find("//") {
        s = s[..i].trim();
    }
    // 层层剥掉包裹的括号：`(-1)` → `-1`。
    let mut curr = s.to_string();
    loop {
        let t = curr.trim().to_string();
        if t.starts_with('(')
            && t.ends_with(')')
            && paren_contents(&t).map(|c| c.len() + 2) == Some(t.len())
        {
            curr = paren_contents(&t)?;
            continue;
        }
        curr = t;
        break;
    }
    let mut t = curr.trim();
    let mut neg_op = false;
    while let Some(r) = t.strip_prefix('-').or_else(|| t.strip_prefix('+')) {
        if t.starts_with('-') {
            neg_op = !neg_op;
        }
        t = r.trim();
    }
    if t.is_empty() {
        return None;
    }
    // 浮点：含小数点或指数。
    let looks_float = t.contains('.')
        || (!t.starts_with("0x") && !t.starts_with("0X") && (t.contains('e') || t.contains('E')));
    if looks_float {
        let stripped = t.trim_end_matches(['f', 'F', 'l', 'L']);
        let v: f64 = stripped.parse().ok()?;
        let v = if neg_op { -v } else { v };
        if !v.is_finite() {
            return None;
        }
        // qi 没有科学计数法字面量（`1.4e16` 直接语法错误，math.h 的 X_TLOSS 就是），
        // 所以用 Display 展开成纯十进制；Display 对 f64 从不输出指数形式，
        // 而 Debug（`{:?}`）会，别换回去。整数值再补个 .0 才是浮点字面量。
        let mut text = format!("{}", v);
        if !text.contains('.') {
            text.push_str(".0");
        }
        return Some(text);
    }
    let stripped = t.trim_end_matches(['u', 'U', 'l', 'L']);
    if stripped.is_empty() {
        return None;
    }
    let v: i128 = if let Some(h) = stripped
        .strip_prefix("0x")
        .or_else(|| stripped.strip_prefix("0X"))
    {
        i128::from_str_radix(h, 16).ok()?
    } else if let Some(b) = stripped
        .strip_prefix("0b")
        .or_else(|| stripped.strip_prefix("0B"))
    {
        i128::from_str_radix(b, 2).ok()?
    } else if stripped.len() > 1 && stripped.starts_with('0') {
        i128::from_str_radix(&stripped[1..], 8).ok()?
    } else {
        stripped.parse::<i128>().ok()?
    };
    let v = if neg_op { -v } else { v };
    // qi 的 整数 是 i64，装不下的（0xFFFFFFFFFFFFFFFF 这类）不给。
    if v > i64::MAX as i128 || v < i64::MIN as i128 {
        return None;
    }
    Some(v.to_string())
}

#[cfg(test)]
mod test_case {
    use super::*;

    fn empty_typedefs() -> HashMap<String, String> {
        HashMap::new()
    }

    #[test]
    fn test_scalar_mapping() {
        let m = empty_typedefs();
        // size_t / int64_t 这类由 clang 给 desugaredQualType（或走 typedef 表），
        // 到这里已经是 unsigned long / long long 了，见 typedef展开。
        for c in [
            "int",
            "unsigned",
            "unsigned long",
            "long long",
            "char",
            "_Bool",
        ] {
            assert_eq!(
                map_c_type(c, c, &m, TypePos::Param).unwrap(),
                TypeMapping::Int,
                "{}",
                c
            );
        }
        assert_eq!(
            map_c_type("double", "double", &m, TypePos::Param).unwrap(),
            TypeMapping::Float
        );
        assert_eq!(
            map_c_type("void", "void", &m, TypePos::Return).unwrap(),
            TypeMapping::Void
        );
    }

    #[test]
    fn test_ptr_and_string() {
        let m = empty_typedefs();
        assert_eq!(
            map_c_type("const char *", "const char *", &m, TypePos::Param).unwrap(),
            TypeMapping::String
        );
        // 回调签名里 char* 必须降成 指针（qi 的 字符串 是带 ARC header 的堆对象）
        assert_eq!(
            map_c_type("const char *", "const char *", &m, TypePos::Callback).unwrap(),
            TypeMapping::Pointer
        );
        // 非 const 的 char* 形参多半是输出缓冲区（gzgets 的 buf），翻成 字符串
        // 就等于把 qi 的 ARC 堆串交给 C 去写 —— 只给 指针。
        assert_eq!(
            map_c_type("char *", "char *", &m, TypePos::Param).unwrap(),
            TypeMapping::Pointer
        );
        // 返回位不管 const 与否都是 字符串：调用点会拷一份，只读，安全。
        assert_eq!(
            map_c_type("char *", "char *", &m, TypePos::Return).unwrap(),
            TypeMapping::String
        );
        // `char *const` 是「指针本身 const」，内容照样可写 → 仍是 指针
        assert_eq!(
            map_c_type("char *const", "char *const", &m, TypePos::Param).unwrap(),
            TypeMapping::Pointer
        );
        assert_eq!(
            map_c_type("char **", "char **", &m, TypePos::Param).unwrap(),
            TypeMapping::Pointer
        );
        assert_eq!(
            map_c_type("unsigned char *", "unsigned char *", &m, TypePos::Param).unwrap(),
            TypeMapping::Pointer
        );
        assert_eq!(
            map_c_type("struct Foo *", "struct Foo *", &m, TypePos::Param).unwrap(),
            TypeMapping::Pointer
        );
    }

    #[test]
    fn test_typedef_expand() {
        let mut m = empty_typedefs();
        m.insert("Bytef".into(), "unsigned char".into());
        m.insert("uLong".into(), "unsigned long".into());
        m.insert("uLongf".into(), "uLong".into());
        m.insert("gzFile".into(), "struct gzFile_s *".into());
        assert_eq!(
            map_c_type("Bytef *", "Bytef *", &m, TypePos::Param).unwrap(),
            TypeMapping::Pointer
        );
        assert_eq!(
            map_c_type("uLongf *", "uLongf *", &m, TypePos::Param).unwrap(),
            TypeMapping::Pointer
        );
        assert_eq!(
            map_c_type("uLong", "uLong", &m, TypePos::Param).unwrap(),
            TypeMapping::Int
        );
        assert_eq!(
            map_c_type("gzFile", "gzFile", &m, TypePos::Param).unwrap(),
            TypeMapping::Pointer
        );
    }

    #[test]
    fn test_self_ref_typedef_no_loop() {
        let mut m = empty_typedefs();
        m.insert("Foo".into(), "struct Foo".into());
        assert_eq!(resolve_typedef("Foo *", &m), "struct Foo *");
    }

    #[test]
    fn test_fn_ptr_typedef_expand() {
        // zlib 的 in_func：typedef 后面藏着函数指针，展开时不能被「星号挪末尾」压坏
        let mut m = empty_typedefs();
        m.insert(
            "in_func".into(),
            "unsigned int (*)(void *, unsigned char **)".into(),
        );
        let t = map_c_type("in_func", "in_func", &m, TypePos::Param).unwrap();
        assert_eq!(t.qi_syntax(), "函数(指针, 指针): 整数");
    }

    #[test]
    fn test_fn_ptr_param() {
        let m = empty_typedefs();
        let t = map_c_type(
            "int (*)(const char *, void *)",
            "int (*)(const char *, void *)",
            &m,
            TypePos::Param,
        )
        .unwrap();
        assert_eq!(t.qi_syntax(), "函数(指针, 指针): 整数");
        let v = map_c_type("void (*)(void)", "void (*)(void)", &m, TypePos::Param).unwrap();
        assert_eq!(v.qi_syntax(), "函数(): 空");
    }

    #[test]
    fn test_struct_by_val_rejected() {
        let m = empty_typedefs();
        assert!(map_c_type("struct Pair", "struct Pair", &m, TypePos::Param).is_err());
        assert!(map_c_type("va_list", "char *", &m, TypePos::Param).is_err());
    }

    #[test]
    fn test_split_ret_type() {
        assert_eq!(split_ret_type("int (int, int)").unwrap(), "int");
        assert_eq!(
            split_ret_type("const char *(void)").unwrap(),
            "const char *"
        );
        assert_eq!(
            split_ret_type("void (int *, size_t, int (*)(const char *, void *), void *)").unwrap(),
            "void"
        );
        // 返回函数指针：判不出干净的返回类型，直接不要
        assert!(split_ret_type("int (*(int))(void)").is_none());
    }

    #[test]
    fn test_macro_literals() {
        assert_eq!(parse_numeric_macro("0").unwrap(), "0");
        assert_eq!(parse_numeric_macro("(-1)").unwrap(), "-1");
        assert_eq!(parse_numeric_macro("0x12c0").unwrap(), "4800");
        assert_eq!(parse_numeric_macro("16U").unwrap(), "16");
        assert_eq!(parse_numeric_macro("1L").unwrap(), "1");
        assert_eq!(parse_numeric_macro("3.5").unwrap(), "3.5");
        // qi 没有科学计数法字面量，得展成十进制（math.h 的 X_TLOSS 就长这样）
        assert_eq!(
            parse_numeric_macro("1.414847550405688e16").unwrap(),
            "14148475504056880.0"
        );
        assert_eq!(parse_numeric_macro("2.0e0").unwrap(), "2.0");
        assert_eq!(parse_numeric_macro("0755").unwrap(), "493");
        assert!(parse_numeric_macro("\"1.2.12\"").is_none());
        assert!(parse_numeric_macro("some_call(x)").is_none());
    }

    #[test]
    fn test_narrow_ret_detection() {
        assert!(is_narrow_signed_int("int"));
        assert!(is_narrow_signed_int("short"));
        assert!(is_narrow_signed_int("enum Color"));
        assert!(!is_narrow_signed_int("long"));
        assert!(!is_narrow_signed_int("unsigned long"));
        assert!(!is_narrow_signed_int("double"));
    }
}
