//! Unit tests for Qi parser module
//! 测试解析器模块

use qi_compiler::parser::*;

#[test]
fn test_parse_empty_program() {
    let source = "";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 0);
}

#[test]
fn test_parse_direct_source() {
    let source = "42;";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_simple_variable_declaration() {
    let source = "变量 x = 10;";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_multiple_statements() {
    let source = "变量 x = 10; 变量 y = 20;";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 2);
}

#[test]
fn test_parse_chinese_variable_names() {
    let source = "变量 数字 = 42; 变量 文本 = \"你好\";";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 2);
}

#[test]
fn test_parse_basic_expressions() {
    let source = "1 + 2 * 3;";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_function_declaration() {
    let source = "函数 测试() { }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_function_with_return() {
    let source = "函数 main() { 返回 42; }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_function_with_parameters() {
    let source = "函数 add(x, y) { 返回 x + y; }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_if_statement() {
    let source = "如果 x > 5 { 变量 y = 10; }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_if_else_statement() {
    let source = "如果 x > 5 { 变量 y = 10; } 否则 { 变量 y = 0; }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_while_loop() {
    let source = "只要 i < 10 { 变量 x = x + 1; }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_for_loop() {
    let source = "遍历 [1, 2, 3] 取 i { 总和 = 总和 + i; }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_range_inclusive_and_exclusive() {
    use qi_compiler::parser::ast::{AstNode, ForStatement};

    // 抽出 遍历 循环里 range 节点的 inclusive 标志。
    fn range_inclusive(src: &str) -> bool {
        let program = Parser::new()
            .parse_source(src)
            .unwrap_or_else(|e| panic!("应能解析 {src:?}: {e:?}"));
        // 找到第一个 遍历语句（可能嵌在函数体里）。
        fn find(node: &AstNode) -> Option<bool> {
            match node {
                AstNode::ForStmt(ForStatement { range, .. }) => match &**range {
                    AstNode::RangeExpr(r) => Some(r.inclusive),
                    _ => None,
                },
                AstNode::FnDecl(f) => f.body.iter().find_map(find),
                _ => None,
            }
        }
        program
            .statements
            .iter()
            .find_map(find)
            .expect("应含区间遍历循环")
    }

    // 到 = 闭区间（含端点）；直到 = 半开区间（不含端点）。
    assert!(
        range_inclusive("函数 入口() { 遍历 0 到 3 取 i { } }"),
        "`到` 应为闭区间 inclusive=true"
    );
    assert!(
        !range_inclusive("函数 入口() { 遍历 0 直到 3 取 i { } }"),
        "`直到` 应为半开区间 inclusive=false"
    );
    // 表达式端点也要能解析。
    assert!(
        !range_inclusive("函数 入口() { 遍历 0 直到 长度(列) 取 i { } }"),
        "`直到 长度(列)` 应解析为半开区间"
    );
}

#[test]
fn test_parse_nested_control_flow() {
    let source = r#"
    如果 x > 5 {
        只要 i < 10 {
            如果 i == 5 {
                返回 "找到";
            }
            i = i + 1;
        }
    }
    "#;

    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_function_call() {
    let source = "变量 result = test();";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_function_call_with_arguments() {
    let source = "变量 result = add(1, 2);";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_complex_expressions() {
    let source = "变量 result = (1 + 2) * (3 - 4) / 5;";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_string_literals() {
    let source = "变量 message = \"Hello, World!\";";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_character_literals() {
    let source = "变量 ch = 'A';";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_boolean_expressions() {
    let source = "变量 x = 10; 如果 x > 5 { 返回 真; }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 2);
}

#[test]
fn test_parse_comparison_operators() {
    let source = "如果 a == b && c != d { 返回 真; }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_array_literal() {
    let source = "变量 arr = [1, 2, 3];";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_struct_declaration() {
    let source = "结构体 Person { name: 字符串, age: 整数 }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_empty_struct() {
    let source = "结构体 Empty { }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_struct_with_single_field() {
    let source = "结构体 Point { x: 整数 }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_struct_with_multiple_fields() {
    let source = "结构体 Rectangle { width: 浮点数, height: 浮点数, color: 字符串 }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_struct_with_chinese_field_names() {
    let source = "结构体 学生 { 姓名: 字符串, 年龄: 整数, 成绩: 浮点数 }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_multiple_struct_declarations() {
    let source = "结构体 Person { name: 字符串 } 结构体 Point { x: 整数, y: 整数 }";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 2);
}

#[test]
fn test_parse_type_alias_and_reject_legacy_struct_forms() {
    let parser = Parser::new();

    // v3 新语法：`类型 别名 = 原类型;`
    let alias_res = parser.parse_source("类型 端口 = 整数; 公开 类型 文本表 = 数组<字符串>;");
    assert!(
        alias_res.is_ok(),
        "类型别名应解析通过: {:?}",
        alias_res.err()
    );
    assert_eq!(alias_res.unwrap().statements.len(), 2);

    // 已移除的旧结构体写法必须被拒绝
    assert!(parser.parse_source("类型 Point { x: 整数 }").is_err());
    assert!(parser
        .parse_source("结构体 Point { 整数 x; 整数 y; }")
        .is_err());
    assert!(parser
        .parse_source("类型 Point { 整数 x; 整数 y; }")
        .is_err());
}

#[test]
fn test_parse_assignment() {
    let source = "变量 x = 10; x = x + 1;";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 2);
}

#[test]
fn test_parse_complex_program() {
    let source = r#"
    函数 factorial(n) {
        如果 n <= 1 {
            返回 1;
        } 否则 {
            返回 n * factorial(n - 1);
        }
    }

    函数 main() {
        变量 result = factorial(5);
        返回 result;
    }
    "#;

    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 2);
}

#[test]
fn test_parse_default_and_variadic_parameters() {
    let source = r#"
    函数 问候(名字: 字符串 = "朋友") : 字符串 {
        返回 名字;
    }

    函数 求和(数字...: 整数) : 整数 {
        返回 0;
    }
    "#;

    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(
        result.is_ok(),
        "default/variadic parameters should parse: {:?}",
        result.err()
    );
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 2);
}

#[test]
fn test_parse_tuple_destructure_for_loop() {
    let source = r#"
    函数 入口() {
        遍历 数字列表 取 (索引, 数字) {
            变量 当前: 整数 = 数字;
        }
    }
    "#;

    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(
        result.is_ok(),
        "tuple-destructuring for loop should parse: {:?}",
        result.err()
    );
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);

    // 已移除的旧 `对于 (x 在 xs)` 语法必须被拒绝
    assert!(parser
        .parse_source("函数 入口() { 对于 (数字 在 数字列表) { } }")
        .is_err());
}

#[test]
fn test_parse_export_statement() {
    let source = r#"
    包 Web;
    导出 函数 加(甲: 整数, 乙: 整数): 整数 { 返回 甲 + 乙; }
    导出 "qi_mul" 函数 乘(甲: 整数, 乙: 整数): 整数 { 返回 甲 * 乙; }
    "#;

    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(
        result.is_ok(),
        "FFI export functions should parse: {:?}",
        result.err()
    );
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 2);

    // 已移除的空操作语法 `导出 模块::名字;` / `导出 名字;` 必须被拒绝
    assert!(parser.parse_source("包 Web; 导出 响应::响应404;").is_err());
    assert!(parser.parse_source("包 Web; 导出 响应404;").is_err());
}

#[test]
fn test_chinese_block_braces_supported_everywhere() {
    let parser = Parser::new();
    // 全中文输入法免切换键盘：全套中文标点（【】/｛｝/「」/［］/（）/《》/：“”/‘’/。/，/；/！）全语法支持
    let src = r#"
    包 主程序；

    导入 标准库。字符串；

    结构体 学生 【
        姓名：字符串，
        分数：数组《整数》，
    】

    实现 学生 【
        函数 总分（）：整数 【
            变量 和：整数 = 0；
            遍历 自身。分数 取 分 【
                和 += 分；
            】
            返回 和；
        】
    】

    函数 入口（）【
        变量 网址 = “https://qilang.org/演示”；
        变量 字符甲 = ‘A’；
        变量 班 = 新建 字典《字符串，数组《整数》》【
            “一班” =》 「90，95，100」，
        】；
        变量 小明 = 新建 学生 【
            姓名：“小明”，
            分数：班「“一班”」，
        】；
        变量 评价 = 匹配 小明。总分（）【
            总 如果 总 》= 280 =》 “优秀”，
            总 如果 总 ！= 0 且 非 （总 《 180）=》 “及格”，
            其他 =》 “加油”，
        】；
        变量 提示 = “【保留字面量】，含！《》”；
        变量 原弯 = "英文串里的“中文弯引号”不改动";
        变量 串 = “$｛小明。姓名｝（$｛评价｝）：总分=$｛小明。总分（）｝”；
        变量 插 = “网址=$｛网址｝”；
        变量 移 = 16 》》 2；
        遍历 0。。3 取 序 【
            打印行（串）；
        】
    】
    "#;
    let ast = parser
        .parse_source(src)
        .expect("全中文输入法免切换键盘写法应全部解析通过");
    let dump = format!("{ast:?}");
    assert!(
        dump.contains("https://qilang.org/演示"),
        "中文引号内 // 不得当注释"
    );
    assert!(
        dump.contains("【保留字面量】，含！《》"),
        "中文引号内标点不得被改写"
    );
    assert!(
        dump.contains("英文串里的“中文弯引号”不改动"),
        "英文串里的中文弯引号不得被改写"
    );
}

#[test]
fn test_removed_zombie_syntax_rejected() {
    let parser = Parser::new();
    // 已移除：`|x| { ... }` 竖线闭包
    assert!(parser
        .parse_source("函数 入口() { 变量 f = |x: 整数| { 返回 x; }; }")
        .is_err());
    assert!(parser
        .parse_source("函数 入口() { 变量 f = || { 返回 1; }; }")
        .is_err());
}

#[test]
fn test_self_and_length_as_normal_identifiers() {
    let source = r#"
    函数 自己(长度: 整数): 整数 {
        变量 自己: 整数 = 长度 + 1;
        返回 自己;
    }
    结构体 盒 { 值: 整数 }
    实现 盒 {
        函数 读(): 整数 {
            变量 自己: 整数 = 自身.值;
            返回 自己;
        }
    }
    "#;
    let parser = Parser::new();
    let result = parser.parse_source(source);
    assert!(
        result.is_ok(),
        "自己 和 长度 应可作为普通标识符: {:?}",
        result.err()
    );
    // 已移除的 Go 风格接收者语法必须被拒绝
    assert!(parser
        .parse_source("结构体 盒 { 值: 整数 } 函数 (自身 盒) 读(): 整数 { 返回 自身.值; }")
        .is_err());
}

#[test]
fn test_invalid_assignment_target_is_parse_error_not_panic() {
    let parser = Parser::new();
    for bad in [
        "函数 入口() { 1 + 2 = 3; }",
        "函数 入口() { f() = 1; }",
        "函数 入口() { 1 += 2; }",
        "函数 入口() { f() -= 1; }",
        "函数 入口() { (a + b) *= 2; }",
    ] {
        let res = parser.parse_source(bad);
        assert!(res.is_err(), "非法赋值左值应返回语法错: {bad}");
    }
}

#[test]
fn test_nested_generics_without_space_before_gt_gt() {
    let source = r#"
    函数 入口() {
        变量 d1: 字典<字符串, 数组<整数>> = 新建 字典<字符串, 数组<整数>>();
        变量 d2: 字典<字符串, 数组<整数>> = 新建 字典<字符串, 数组<整数>> {
            "a" => [1, 2],
        };
        变量 d3: 字典<字符串, 数组<整数>> = 新建 字典<字符串, 数组<整数>> {};
        变量 a = 数组<数组<整数>>();
        变量 a2 = 新建 数组<数组<整数>>();
        变量 a3 = 新建 数组<整数>(4);
        变量 c = 通道<数组<整数>>();
        变量 c2 = 新建 通道<数组<整数>>();
        变量 c3 = 新建 通道<字典<字符串, 整数>>(8);
        变量 s3: 盒装<字典<字符串, 数组<整数>>>;
        变量 s4: 甲<乙<丙<丁<整数>>>>;
        变量 f: 盒装<函数(整数): 数组<整数>>;
        变量 b = 新建 盒装<对<整数>> { 值: 新建 对<整数> { 左: 1, 右: 2 } };
        变量 m = 最大::<盒装<整数>>(b, b);
        变量 shift: 整数 = 16 >> 2;
    }
    "#;
    let parser = Parser::new();
    let result = parser.parse_source(source);
    assert!(
        result.is_ok(),
        "嵌套泛型免敲空格（含 >> / >>> / >>>>）与右移运算应全部解析通过: {:?}",
        result.err()
    );
}

#[test]
fn test_logical_ops_unified_to_qie_huo_fei_and_symbols() {
    let parser = Parser::new();
    // 且/或/非 + &&/||/! 全部合法，且 `与` 释放为普通标识符
    let ok_src = r#"
    函数 入口() {
        变量 与: 布尔 = 真;
        变量 x: 布尔 = (与 且 真) 或 (非 假 && !假) || 真;
    }
    "#;
    assert!(
        parser.parse_source(ok_src).is_ok(),
        "且/或/非 + 符号应全部通过，且 `与` 可当变量名"
    );
    // 已移除的 `与` 逻辑与运算符不再作为二元运算符解析
    assert!(parser
        .parse_source("函数 入口() { 变量 x = 真 与 假; }")
        .is_err());
}

#[test]
fn test_parse_length_as_identifier() {
    let source = r#"
    函数 入口() {
        变量 长度: 整数 = 10;
        变量 值: 整数 = 长度;
    }
    "#;

    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(
        result.is_ok(),
        "长度 should be usable as an identifier: {:?}",
        result.err()
    );
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parse_error_handling() {
    let source = "变量 x = ;"; // Incomplete assignment
    let parser = Parser::new();
    let result = parser.parse_source(source);

    // Should handle parse errors gracefully
    assert!(result.is_err());
}

#[test]
fn test_parse_unterminated_string() {
    let source = "变量 s = \"unclosed string;";
    let parser = Parser::new();
    let result = parser.parse_source(source);

    // Should handle unterminated string error
    assert!(result.is_err());
}

#[test]
fn test_parse_mismatched_brackets() {
    let source = "如果 x > 5 { 变量 y = 10;"; // Missing closing brace
    let parser = Parser::new();
    let result = parser.parse_source(source);

    // Should handle mismatched brackets error
    assert!(result.is_err());
}

#[test]
fn test_parser_default_trait() {
    let parser = Parser::default();
    let source = "变量 x = 42;";
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
#[ignore = "Triple-quoted multi-line comments not yet supported"]
fn test_parse_with_whitespace_and_comments() {
    let source = r#"
    // This is a comment
    变量 x = 10; /* Another comment */ 变量 y = 20;

    """
    Multi-line comment
    """
    函数 test() {
        返回 42;
    }
    "#;

    let parser = Parser::new();
    let result = parser.parse_source(source);

    assert!(result.is_ok());
    let program = result.unwrap();
    assert_eq!(program.statements.len(), 3);
}
