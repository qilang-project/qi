//! 源码位置换算工具：字节偏移 → 行列。
//!
//! AST 节点的 `Span`（见 `crate::lexer::tokens::Span`）保存的是**原始源码的
//! UTF-8 字节偏移**（parser 预处理按等字节数替换实现，偏移不漂移；lexer 的
//! token span 亦按 `len_utf8` 递增）。诊断输出「文件:行:列」时用本模块换算。

/// 把 UTF-8 字节偏移换算为 (1-based 行, 1-based 列)。
///
/// - 列按**字符**计数（非字节），中文等多字节字符占 1 列，报错读起来自然。
/// - `偏移` 落在多字节字符中间时，归到该字符本身（不会 panic、不切坏 UTF-8）。
/// - `偏移` 超过源码长度时，返回末尾位置（最后一行的行尾再 +1 列）。
pub fn offset_to_line_col(source: &str, offset: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut col = 1usize;
    for (byte_pos, ch) in source.char_indices() {
        // 目标偏移落在当前字符的字节范围内（含首字节）：定位到该字符
        if offset <= byte_pos {
            break;
        }
        if offset < byte_pos + ch.len_utf8() {
            // 偏移指进了多字节字符中间 → 归到该字符
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

#[cfg(test)]
mod tests {
    use super::offset_to_line_col;

    #[test]
    fn empty_source_offset_zero() {
        assert_eq!(offset_to_line_col("", 0), (1, 1));
    }

    #[test]
    fn first_line_first_col() {
        assert_eq!(offset_to_line_col("变量 x = 1;\n", 0), (1, 1));
    }

    #[test]
    fn cjk_multibyte_col_by_chars() {
        // "变量 x" —— 变(3B) 量(3B) 空格(1B) x(1B)
        // 偏移 6 = 空格 → 第 1 行第 3 列；偏移 7 = x → 第 1 行第 4 列
        let src = "变量 x = 1;";
        assert_eq!(offset_to_line_col(src, 6), (1, 3));
        assert_eq!(offset_to_line_col(src, 7), (1, 4));
    }

    #[test]
    fn mid_multibyte_offset_snaps_to_char() {
        // 偏移 1、2 都在「变」(0..3) 内部 → 与偏移 0 同位置
        let src = "变量";
        assert_eq!(offset_to_line_col(src, 0), (1, 1));
        assert_eq!(offset_to_line_col(src, 1), (1, 1));
        assert_eq!(offset_to_line_col(src, 2), (1, 1));
        assert_eq!(offset_to_line_col(src, 3), (1, 2));
    }

    #[test]
    fn cross_line_start() {
        // 第 1 行 "包 主程序;"（3+1+9+1 = 14 字节）+ '\n'（1 字节）
        let src = "包 主程序;\n变量 x = 1;\n";
        let line2_start = "包 主程序;\n".len(); // 15
        assert_eq!(offset_to_line_col(src, line2_start), (2, 1));
    }

    #[test]
    fn eol_newline_itself() {
        // 偏移指向 '\n'：位于该行行尾（最后字符的下一列）
        let src = "ab\ncd";
        assert_eq!(offset_to_line_col(src, 2), (1, 3)); // '\n' 在第 1 行第 3 列
        assert_eq!(offset_to_line_col(src, 3), (2, 1)); // 'c'
        assert_eq!(offset_to_line_col(src, 4), (2, 2)); // 'd'
    }

    #[test]
    fn offset_past_end_clamps_to_eof() {
        let src = "ab\ncd";
        assert_eq!(offset_to_line_col(src, 5), (2, 3));
        assert_eq!(offset_to_line_col(src, 999), (2, 3));
    }

    #[test]
    fn third_line_cjk_decl_diag() {
        let src = "包 主程序;\n函数 入口() {\n    变量 x: 整数 = \"你好\";\n}\n";
        // 第 3 行的「变量」起点 = 前两行字节数 + 4 个空格缩进
        let line3_start = src.lines().take(2).map(|l| l.len() + 1).sum::<usize>();
        let var_offset = line3_start + 4;
        assert_eq!(offset_to_line_col(src, var_offset), (3, 5));
    }
}
