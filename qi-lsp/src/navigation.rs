//! 基于文本扫描的声明定位 —— 跳转/悬停的可靠数据源。
//!
//! 为什么不用 AST span：编译器语法把所有声明的 span 设成 Default(0,0)（解析器不记录源位置），
//! 所以 AST 路径的「跳转」永远指向文件开头、悬停拿不到东西。这里直接在文档文本里找声明，
//! 算出正确的 UTF-16 行列，给跳转/悬停用。等语法补齐 span 后可换回 AST 路径。

use std::path::{Path, PathBuf};

/// Qi 标识符字符：CJK / 字母数字 / 下划线
fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// 某行内，给定字节下标处的 UTF-16 列号（LSP position 用 UTF-16 单位）。
fn utf16_col(line: &str, byte_idx: usize) -> u32 {
    let mut col = 0u32;
    for (b, c) in line.char_indices() {
        if b >= byte_idx {
            break;
        }
        col += c.len_utf16() as u32;
    }
    col
}

/// 符号的 UTF-16 长度
fn utf16_len(s: &str) -> u32 {
    s.chars().map(|c| c.len_utf16() as u32).sum()
}

/// 一处声明的定位结果。
pub struct DeclHit {
    /// 声明所在行号（0 起）
    pub line: u32,
    /// 符号名起始列（UTF-16）
    pub start_char: u32,
    /// 符号名结束列（UTF-16）
    pub end_char: u32,
    /// 声明所在行（去首尾空白），用于悬停预览
    pub decl_line: String,
    /// 声明种类中文名（函数/变量/类型…）
    pub kind: &'static str,
}

const DECL_KEYWORDS: &[(&str, &str)] = &[
    ("函数", "函数"),
    ("变量", "变量"),
    ("常量", "常量"),
    ("类型", "类型"),
    ("结构体", "结构体"),
    ("枚举", "枚举"),
    ("特性", "特性"),
];

/// 在文档文本里找 `symbol` 的声明。扫描每行，匹配 `关键字 <空白> symbol`（整词）以及
/// Go 风格方法 `函数 (接收者 类型) symbol(`，跳过 `//` 注释后的部分，
/// 覆盖 公开/异步 前缀（它们在关键字之前，不影响匹配）。
pub fn find_declaration(content: &str, symbol: &str) -> Option<DeclHit> {
    if symbol.is_empty() {
        return None;
    }
    for (li, raw_line) in content.lines().enumerate() {
        let line = raw_line.split("//").next().unwrap_or(raw_line);
        for (kw, kind) in DECL_KEYWORDS {
            let mut from = 0;
            while let Some(rel) = line[from..].find(kw) {
                let kw_start = from + rel;
                // 确保关键字前不是标识符字符，避免命中 `子函数 foo`
                let prev_ok = line[..kw_start]
                    .chars()
                    .next_back()
                    .map_or(true, |c| !is_ident_char(c));
                let after_kw = kw_start + kw.len();
                if prev_ok {
                    let rest = &line[after_kw..];
                    let trimmed = rest.trim_start();
                    let ws = rest.len() - trimmed.len();
                    // 情况 1：`关键字 名字`
                    if ws > 0 && trimmed.starts_with(symbol) {
                        let next = trimmed[symbol.len()..].chars().next();
                        if next.map_or(true, |c| !is_ident_char(c)) {
                            let sym_byte = after_kw + ws;
                            let start_char = utf16_col(raw_line, sym_byte);
                            return Some(DeclHit {
                                line: li as u32,
                                start_char,
                                end_char: start_char + utf16_len(symbol),
                                decl_line: raw_line.trim().to_string(),
                                kind,
                            });
                        }
                    }
                    // 情况 2：Go 风格接收者方法 `函数 (接收者 类型) 方法名(`
                    if *kw == "函数" && (trimmed.starts_with('(') || trimmed.starts_with('（')) {
                        if let Some(close_rel) = trimmed.find(|c| c == ')' || c == '）') {
                            let close_len = trimmed[close_rel..]
                                .chars()
                                .next()
                                .map(|c| c.len_utf8())
                                .unwrap_or(1);
                            let after_recv = &trimmed[close_rel + close_len..];
                            let method_part = after_recv.trim_start();
                            let m_ws = after_recv.len() - method_part.len();
                            if method_part.starts_with(symbol) {
                                let next = method_part[symbol.len()..].chars().next();
                                if next.map_or(true, |c| !is_ident_char(c)) {
                                    let sym_byte = after_kw + ws + close_rel + close_len + m_ws;
                                    let start_char = utf16_col(raw_line, sym_byte);
                                    return Some(DeclHit {
                                        line: li as u32,
                                        start_char,
                                        end_char: start_char + utf16_len(symbol),
                                        decl_line: raw_line.trim().to_string(),
                                        kind: "方法",
                                    });
                                }
                            }
                        }
                    }
                }
                from = after_kw;
            }
        }
    }
    None
}

/// file:// URI 的路径部分百分号解码成真实文件系统路径（CJK 路径在 LSP 里是 %XX 编码）。
/// 对未编码的原始路径也安全（无 % 时原样返回）。
pub fn uri_to_fs_path(uri: &str) -> Option<String> {
    let p = uri.strip_prefix("file://")?;
    let bytes = p.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&p[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// 真实文件系统路径 → file:// URI（非 ASCII 字节百分号编码，保证是合法 URI）。
pub fn fs_path_to_uri(path: &str) -> String {
    let mut out = String::from("file://");
    for &b in path.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~' | b':') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// 跨文件定位：从 `root` 目录起递归扫 `.qi` 文件，找 `symbol` 的声明。
/// 返回 (文件绝对路径, 命中)。跳过 qi_packages/target/隐藏目录与 `skip`（通常是当前文件）。
/// 有文件数预算上限，避免在巨大目录里失控。
pub fn find_declaration_in_tree(
    root: &Path,
    symbol: &str,
    skip: &Path,
) -> Option<(PathBuf, DeclHit)> {
    let mut stack = vec![root.to_path_buf()];
    let mut budget: i32 = 3000;
    // 目录访问也要预算：不然 root 落在浅层（极端如 `/`）时 .qi 文件稀少、
    // 文件预算烧不完，read_dir 会把整块磁盘爬穿（测试/CI 直接挂死）。
    let mut dir_budget: i32 = 2000;
    while let Some(dir) = stack.pop() {
        dir_budget -= 1;
        if dir_budget < 0 {
            return None;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for ent in entries.flatten() {
            let p = ent.path();
            if p.is_dir() {
                let name = p
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                if name == "qi_packages" || name == "target" || name.starts_with('.') {
                    continue;
                }
                stack.push(p);
            } else if p.extension().map_or(false, |e| e == "qi") && p != skip {
                budget -= 1;
                if budget < 0 {
                    return None;
                }
                if let Ok(content) = std::fs::read_to_string(&p) {
                    if let Some(hit) = find_declaration(&content, symbol) {
                        return Some((p, hit));
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_cjk_function() {
        let src = "包 主程序;\n函数 翻倍(n: 整数) : 整数 { 返回 n * 2; }\n函数 入口() { 变量 d = 翻倍(3); }\n";
        let hit = find_declaration(src, "翻倍").unwrap();
        assert_eq!(hit.line, 1);
        // 「函数 」= 函(2)+空格(1) → UTF-16 列 3
        assert_eq!(hit.start_char, 3);
        assert_eq!(hit.kind, "函数");
    }

    #[test]
    fn finds_variable_not_substring() {
        let src = "函数 翻倍2() {}\n变量 翻倍 = 1;\n";
        let hit = find_declaration(src, "翻倍").unwrap();
        // 应命中第 1 行的 变量 翻倍，而不是 函数 翻倍2（整词校验）
        assert_eq!(hit.line, 1);
        assert_eq!(hit.kind, "变量");
    }

    #[test]
    fn finds_struct_trait_and_receiver_method() {
        let src = "// 结构体 假象 {}\n结构体 点 { 横: 整数 }\n特性 可绘 {}\n函数 (自身 点) 移动(dx: 整数) {}\n";
        let s = find_declaration(src, "点").unwrap();
        assert_eq!(s.line, 1);
        assert_eq!(s.kind, "结构体");
        assert!(find_declaration(src, "假象").is_none());

        let t = find_declaration(src, "可绘").unwrap();
        assert_eq!(t.line, 2);
        assert_eq!(t.kind, "特性");

        let m = find_declaration(src, "移动").unwrap();
        assert_eq!(m.line, 3);
        assert_eq!(m.kind, "方法");
    }
}
