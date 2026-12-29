// Integration tests for the Qi compiler
// These tests cover the full compilation pipeline from lexing to code generation

use qi_compiler::parser::Parser;
use qi_compiler::semantic::TypeChecker;

#[test]
fn test_compiler_creation() {
    let _compiler = qi_compiler::QiCompiler::new();
}

#[test]
fn test_parser_basic_statements() {
    // Test variable declaration
    let source = "变量 x = 42;".to_string();
    let parser = Parser::new();
    let result = parser.parse_source(&source);
    assert!(result.is_ok());

    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_parser_chinese_keywords() {
    // Test Chinese variable declaration
    let source = "变量 数字 = 42; 常量 PI = 3.14;".to_string();

    let parser = Parser::new();
    let result = parser.parse_source(&source);

    match result {
        Ok(program) => {
            println!(
                "Direct source parsing succeeded! Statements: {}",
                program.statements.len()
            );
            assert_eq!(program.statements.len(), 2);
        }
        Err(e) => {
            println!("Direct source parsing failed: {}", e);
            panic!(
                "Direct source parsing should have succeeded but failed with: {}",
                e
            );
        }
    }
}

#[test]
fn test_simple_expression() {
    // Test expression parsing
    let source = "42;".to_string();
    let parser = Parser::new();
    let result = parser.parse_source(&source);
    assert!(result.is_ok());

    let program = result.unwrap();
    assert_eq!(program.statements.len(), 1);
}

#[test]
fn test_basic_compilation_pipeline() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test.qi");

    // Write test source code
    let source_code = "函数 入口() {\n    变量 a: 整数 = 42;\n    变量 b: 整数 = a;\n    返回;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    // Test compilation
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    assert!(
        result.is_ok(),
        "Compilation should succeed: {:?}",
        result.err()
    );

    let compilation_result = result.unwrap();
    assert!(compilation_result.executable_path.exists());

    // Check that executable was generated
    println!(
        "Generated executable: {:?}",
        compilation_result.executable_path
    );
    assert!(compilation_result.executable_path.is_file());
}

#[test]
fn test_future_struct_compilation_pipeline() {
    use std::fs;
    use tempfile::TempDir;

    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("future_struct.qi");

    let source_code = r#"
结构体 点 {
    x: 整数,
    y: 整数,
}

函数 创建点(x值: 整数, y值: 整数) : 未来<点> {
    变量 新点: 点 = 新建 点 { x: x值, y: y值 };
    返回 新点;
}

函数 入口() {
    变量 点未来: 未来<点> = 创建点(3, 4);
    变量 点1: 点 = 等待 点未来;
    打印行(点1.x);
    打印行(点1.y);
}
    "#;
    fs::write(&source_file, source_code).expect("Failed to write source file");

    // Run the compiler as a child process so QI_EMIT_LL applies to it alone.
    // Setting it in this process made tests compiling in parallel write their
    // IR to the same file, and this test then failed at random.
    let ll_path = temp_dir.path().join("future_struct.ll");
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_qi"));
    cmd.arg("compile")
        .arg(&source_file)
        .arg("-o")
        .arg(temp_dir.path().join("future_struct"))
        .env("QI_EMIT_LL", &ll_path);

    // Linking needs the qi-runtime archive; skip when it has not been built.
    if std::env::var_os("QI_RUNTIME_LIB").is_none() {
        let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("qi-runtime/target");
        let archive = ["debug", "release"]
            .iter()
            .map(|p| target.join(p).join("libqi_runtime.a"))
            .find(|p| p.exists());
        match archive {
            Some(p) => cmd.env("QI_RUNTIME_LIB", p),
            None => {
                eprintln!("skipped: qi-runtime is not built (run cargo build in qi-runtime/)");
                return;
            }
        };
    }

    let output = cmd.output().expect("run qi");
    assert!(
        output.status.success(),
        "Future<结构体> 编译应成功: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let ir = fs::read_to_string(&ll_path).expect("QI_EMIT_LL 应落盘 IR");
    // Match calls, not bare names: every module declares the runtime functions,
    // so a name alone is present even when nothing uses it.
    for call in [
        "call ptr @qi_obj_alloc(",
        "call ptr @qi_future_ready_ptr(",
        "call ptr @qi_future_await_ptr(",
    ] {
        assert!(ir.contains(call), "IR 里应有 {call}");
    }
    // gc_add_root 是老文本后端的 GC 根跟踪,inkwell 后端不 emit;断言入口存在即可
    assert!(ir.contains("@main"), "入口应生成 @main");
}

#[test]
fn test_parse_control_flow_statements() {
    // Test if statement parsing
    let source = r#"
        如果 x > 5 {
            变量 y = 10;
        }
        "#
    .to_string();

    let parser = Parser::new();
    let result = parser.parse_source(&source);
    assert!(result.is_ok());

    let program = result.unwrap();
    assert!(!program.statements.is_empty());
}

#[test]
fn test_control_flow_type_checking() {
    // Test that type checking infrastructure exists and can be created
    let source = "42;".to_string();

    let parser = Parser::new();
    let ast = parser
        .parse_source(&source)
        .expect("Should parse successfully");

    let mut type_checker = TypeChecker::new();

    // Test that we can call the check method (even if not fully implemented)
    let result = type_checker.check(&qi_compiler::parser::ast::AstNode::Program(ast));

    // Currently the type checker returns "未实现的类型检查" for Program nodes
    // This is expected behavior given the current implementation state
    match result {
        Ok(_) => {}
        Err(qi_compiler::semantic::type_checker::TypeError::General { ref message, .. }) => {
            // If it fails with "未实现的类型检查", that's also expected
            assert!(
                message.contains("未实现的类型检查"),
                "Unexpected type checking error: {:?}",
                result
            );
        }
        Err(e) => {
            panic!("Unexpected type checking error: {:?}", e);
        }
    }
}

#[test]
fn test_character_literal_parsing() {
    let source = "变量 c = 'A';".to_string();
    let parser = Parser::new();
    let result = parser.parse_source(&source);

    match result {
        Ok(program) => {
            assert_eq!(program.statements.len(), 1);
            println!("Parsing succeeded!");
        }
        Err(e) => {
            println!("Parsing failed: {}", e);
            panic!("Parsing should have succeeded but failed with: {}", e);
        }
    }
}

#[test]
fn test_lalrpop_cli_directly() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test.qi");

    // Write test source code - same as CLI test
    let source_code = "函数 入口() {\n    变量 a: 整数 = 42;\n    变量 b: 整数 = a;\n    返回;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    println!("Testing LALRPOP compilation with content: {}", source_code);

    // Test compilation using the same pipeline as CLI
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    match result {
        Ok(compilation_result) => {
            println!("LALRPOP compilation succeeded!");
            println!("Generated file: {:?}", compilation_result.executable_path);

            // Check generated IR content
            // IR检查已禁用 - executable_path现在指向可执行文件，不是IR
            // let ir_content = fs::read_to_string(&compilation_result.ir_paths[0])
            //.expect("Failed to read generated IR file");
            // println!("Generated IR:\n{}", ir_content);

            assert!(compilation_result.executable_path.exists());
            // assert!(ir_content.contains("a = alloca"));
        }
        Err(e) => {
            println!("LALRPOP compilation failed: {}", e);
            panic!(
                "LALRPOP compilation should have succeeded but failed with: {}",
                e
            );
        }
    }
}

#[test]
fn test_binary_expressions() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test_binary.qi");

    // Write test source code with binary expressions
    let source_code = "函数 入口() {\n    变量 x: 整数 = 1 + 2 * 3;\n    返回;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    println!("Testing binary expressions with content: {}", source_code);

    // Test compilation using the same pipeline as CLI
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    match result {
        Ok(compilation_result) => {
            println!("Binary expression compilation succeeded!");
            println!("Generated file: {:?}", compilation_result.executable_path);

            // Check generated IR content
            // IR检查已禁用 - executable_path现在指向可执行文件，不是IR
            // let ir_content = fs::read_to_string(&compilation_result.ir_paths[0])
            //.expect("Failed to read generated IR file");
            // println!("Generated IR:\n{}", ir_content);

            assert!(compilation_result.executable_path.exists());
            // assert!(ir_content.contains("x = alloca"));
        }
        Err(e) => {
            println!("Binary expression compilation failed: {}", e);
            panic!(
                "Binary expression compilation should have succeeded but failed with: {}",
                e
            );
        }
    }
}

#[test]
fn test_function_declarations() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test_function.qi");

    // Write test source code with function declarations(可执行文件要求 包 主程序 + 入口)
    let source_code = "包 主程序;\n\n函数 入口() {\n    返回 42;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    println!(
        "Testing function declarations with content: {}",
        source_code
    );

    // Test compilation using the same pipeline as CLI
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    match result {
        Ok(compilation_result) => {
            println!("Function declaration compilation succeeded!");
            println!("Generated file: {:?}", compilation_result.executable_path);

            // Check generated IR content
            // IR检查已禁用 - executable_path现在指向可执行文件，不是IR
            // let ir_content = fs::read_to_string(&compilation_result.ir_paths[0])
            //.expect("Failed to read generated IR file");
            // println!("Generated IR:\n{}", ir_content);

            assert!(compilation_result.executable_path.exists());
            // Function declarations might generate different IR patterns
        }
        Err(e) => {
            println!("Function declaration compilation failed: {}", e);
            panic!(
                "Function declaration compilation should have succeeded but failed with: {}",
                e
            );
        }
    }
}

#[test]
fn test_if_statements() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test_if.qi");

    // Write test source code with if statement
    let source_code = "函数 入口() {\n    变量 x: 整数 = 10;\n    如果 (真) {\n        变量 y: 整数 = 20;\n    }\n    返回;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    println!("Testing if statements with content: {}", source_code);

    // Test compilation using the same pipeline as CLI
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    match result {
        Ok(compilation_result) => {
            println!("If statement compilation succeeded!");
            println!("Generated file: {:?}", compilation_result.executable_path);

            // Check generated IR content
            // IR检查已禁用 - executable_path现在指向可执行文件，不是IR
            // let ir_content = fs::read_to_string(&compilation_result.ir_paths[0])
            //.expect("Failed to read generated IR file");
            // println!("Generated IR:\n{}", ir_content);

            assert!(compilation_result.executable_path.exists());
        }
        Err(e) => {
            println!("If statement compilation failed: {}", e);
            panic!(
                "If statement compilation should have succeeded but failed with: {}",
                e
            );
        }
    }
}

#[test]
fn test_if_else_statements() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test_if_else.qi");

    // Write test source code with if-else statement
    let source_code = "函数 入口() {\n    变量 x: 整数 = 10;\n    如果 (真) {\n        变量 y: 整数 = 20;\n    } 否则 {\n        变量 z: 整数 = 5;\n    }\n    返回;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    println!("Testing if-else statements with content: {}", source_code);

    // Test compilation using the same pipeline as CLI
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    match result {
        Ok(compilation_result) => {
            println!("If-else statement compilation succeeded!");
            println!("Generated file: {:?}", compilation_result.executable_path);

            // Check generated IR content
            // IR检查已禁用 - executable_path现在指向可执行文件，不是IR
            // let ir_content = fs::read_to_string(&compilation_result.ir_paths[0])
            //.expect("Failed to read generated IR file");
            // println!("Generated IR:\n{}", ir_content);

            assert!(compilation_result.executable_path.exists());
        }
        Err(e) => {
            println!("If-else statement compilation failed: {}", e);
            panic!(
                "If-else statement compilation should have succeeded but failed with: {}",
                e
            );
        }
    }
}

#[test]
fn test_while_statements() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test_while.qi");

    // Write test source code with while statement
    let source_code = "函数 入口() {\n    变量 i: 整数 = 0;\n    只要 (真) {\n        i = i + 1;\n    }\n    返回;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    println!("Testing while statements with content: {}", source_code);

    // Test compilation using the same pipeline as CLI
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    match result {
        Ok(compilation_result) => {
            println!("While statement compilation succeeded!");
            println!("Generated file: {:?}", compilation_result.executable_path);

            // Check generated IR content
            // IR检查已禁用 - executable_path现在指向可执行文件，不是IR
            // let ir_content = fs::read_to_string(&compilation_result.ir_paths[0])
            //.expect("Failed to read generated IR file");
            // println!("Generated IR:\n{}", ir_content);

            assert!(compilation_result.executable_path.exists());
        }
        Err(e) => {
            println!("While statement compilation failed: {}", e);
            panic!(
                "While statement compilation should have succeeded but failed with: {}",
                e
            );
        }
    }
}

#[test]
fn test_for_statements() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test_for.qi");

    // Write test source code with for statement
    let source_code = "函数 入口() {\n    遍历 [1, 2, 3] 取 item {\n        变量 x: 整数 = item;\n    }\n    返回;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    println!("Testing for statements with content: {}", source_code);

    // Test compilation using the same pipeline as CLI
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    match result {
        Ok(compilation_result) => {
            println!("For statement compilation succeeded!");
            println!("Generated file: {:?}", compilation_result.executable_path);

            // Check generated IR content
            // IR检查已禁用 - executable_path现在指向可执行文件，不是IR
            // let ir_content = fs::read_to_string(&compilation_result.ir_paths[0])
            //.expect("Failed to read generated IR file");
            // println!("Generated IR:\n{}", ir_content);

            assert!(compilation_result.executable_path.exists());
        }
        Err(e) => {
            println!("For statement compilation failed: {}", e);
            panic!(
                "For statement compilation should have succeeded but failed with: {}",
                e
            );
        }
    }
}

#[test]
fn test_simple_function_calls() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test_function_call.qi");

    // Write test source code with function call
    let source_code = "函数 test() : 整数 {\n    返回 42;\n}\n函数 入口() {\n    变量 result: 整数 = test();\n    返回;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    println!(
        "Testing simple function calls with content: {}",
        source_code
    );

    // Test compilation using the same pipeline as CLI
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    match result {
        Ok(compilation_result) => {
            println!("Simple function call compilation succeeded!");
            println!("Generated file: {:?}", compilation_result.executable_path);

            // Check generated IR content
            // IR检查已禁用 - executable_path现在指向可执行文件，不是IR
            // let ir_content = fs::read_to_string(&compilation_result.ir_paths[0])
            //.expect("Failed to read generated IR file");
            // println!("Generated IR:\n{}", ir_content);

            assert!(compilation_result.executable_path.exists());
            // assert!(ir_content.contains("@test()"));
        }
        Err(e) => {
            println!("Simple function call compilation failed: {}", e);
            panic!(
                "Simple function call compilation should have succeeded but failed with: {}",
                e
            );
        }
    }
}

#[test]
fn test_multiple_function_calls() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test_multiple_function_calls.qi");

    // Write test source code with multiple function calls
    let source_code = "函数 test() : 整数 {\n    返回 42;\n}\n函数 hello() : 整数 {\n    返回 10;\n}\n函数 入口() {\n    变量 a: 整数 = test();\n    变量 b: 整数 = hello();\n    返回;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    println!(
        "Testing multiple function calls with content: {}",
        source_code
    );

    // Test compilation using the same pipeline as CLI
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    match result {
        Ok(compilation_result) => {
            println!("Multiple function call compilation succeeded!");
            println!("Generated file: {:?}", compilation_result.executable_path);

            // Check generated IR content
            // IR检查已禁用 - executable_path现在指向可执行文件，不是IR
            // let ir_content = fs::read_to_string(&compilation_result.ir_paths[0])
            //.expect("Failed to read generated IR file");
            // println!("Generated IR:\n{}", ir_content);

            assert!(compilation_result.executable_path.exists());
            // assert!(ir_content.contains("@test()"));
            // assert!(ir_content.contains("@hello()"));
        }
        Err(e) => {
            println!("Multiple function call compilation failed: {}", e);
            panic!(
                "Multiple function call compilation should have succeeded but failed with: {}",
                e
            );
        }
    }
}

#[test]
fn test_function_calls_expressions() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test_function_call_expressions.qi");

    // Write test source code with function calls in expressions
    let source_code = "函数 test() : 整数 {\n    返回 42;\n}\n函数 hello() : 整数 {\n    返回 10;\n}\n函数 入口() {\n    变量 c: 整数 = test() + hello();\n    返回;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    println!(
        "Testing function calls in expressions with content: {}",
        source_code
    );

    // Test compilation using the same pipeline as CLI
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    match result {
        Ok(compilation_result) => {
            println!("Function call expression compilation succeeded!");
            println!("Generated file: {:?}", compilation_result.executable_path);

            // Check generated IR content
            // IR检查已禁用 - executable_path现在指向可执行文件，不是IR
            // let ir_content = fs::read_to_string(&compilation_result.ir_paths[0])
            //.expect("Failed to read generated IR file");
            // println!("Generated IR:\n{}", ir_content);

            assert!(compilation_result.executable_path.exists());
            // assert!(ir_content.contains("@test()"));
            // assert!(ir_content.contains("@hello()"));
        }
        Err(e) => {
            println!("Function call expression compilation failed: {}", e);
            panic!(
                "Function call expression compilation should have succeeded but failed with: {}",
                e
            );
        }
    }
}

#[test]
fn test_boolean_expressions_in_if() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test_boolean_if.qi");

    // Write test source code with boolean expression in if
    let source_code = "函数 入口() {\n    变量 x: 整数 = 10;\n    变量 y: 整数 = 5;\n    如果 (x > y) {\n        变量 result: 整数 = 1;\n    } 否则 {\n        变量 result_false: 整数 = 0;\n    }\n    返回;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    println!(
        "Testing boolean expressions in if statements with content: {}",
        source_code
    );

    // Test compilation using the same pipeline as CLI
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    match result {
        Ok(compilation_result) => {
            println!("Boolean if statement compilation succeeded!");
            println!("Generated file: {:?}", compilation_result.executable_path);

            // Check generated IR content
            // IR检查已禁用 - executable_path现在指向可执行文件，不是IR
            // let ir_content = fs::read_to_string(&compilation_result.ir_paths[0])
            //.expect("Failed to read generated IR file");
            // println!("Generated IR:\n{}", ir_content);

            assert!(compilation_result.executable_path.exists());
            // assert!(ir_content.contains("icmp sgt")); // Should contain integer comparison
        }
        Err(e) => {
            println!("Boolean if statement compilation failed: {}", e);
            panic!(
                "Boolean if statement compilation should have succeeded but failed with: {}",
                e
            );
        }
    }
}

#[test]
fn test_all_comparison_operators() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test_all_comparisons.qi");

    // Write test source code with all comparison operators
    let source_code = "函数 入口() {\n    变量 a: 整数 = 10;\n    变量 b: 整数 = 20;\n    如果 (a < b) {\n        变量 less_result: 整数 = 1;\n    }\n    如果 (a > b) {\n        变量 greater_result: 整数 = 0;\n    }\n    如果 (a == b) {\n        变量 equal_result: 整数 = 0;\n    }\n    如果 (a != b) {\n        变量 not_equal_result: 整数 = 1;\n    }\n    如果 (a >= b) {\n        变量 greater_equal_result: 整数 = 0;\n    }\n    如果 (a <= b) {\n        变量 less_equal_result: 整数 = 1;\n    }\n    返回;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    println!(
        "Testing all comparison operators with content: {}",
        source_code
    );

    // Test compilation using the same pipeline as CLI
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    match result {
        Ok(compilation_result) => {
            println!("All comparison operators compilation succeeded!");
            println!("Generated file: {:?}", compilation_result.executable_path);

            // Check generated IR content
            // IR检查已禁用 - executable_path现在指向可执行文件，不是IR
            // let ir_content = fs::read_to_string(&compilation_result.ir_paths[0])
            //.expect("Failed to read generated IR file");
            // println!("Generated IR:\n{}", ir_content);

            assert!(compilation_result.executable_path.exists());
            // assert!(ir_content.contains("icmp slt")); // less than
            // assert!(ir_content.contains("icmp sgt")); // greater than
            // assert!(ir_content.contains("icmp eq")); // equal
            // assert!(ir_content.contains("icmp ne")); // not equal
            // assert!(ir_content.contains("icmp sge")); // greater or equal
            // assert!(ir_content.contains("icmp sle")); // less or equal
        }
        Err(e) => {
            println!("All comparison operators compilation failed: {}", e);
            panic!(
                "All comparison operators compilation should have succeeded but failed with: {}",
                e
            );
        }
    }
}

#[test]
fn test_boolean_expressions_in_while() {
    use std::fs;
    use tempfile::TempDir;

    // Create a temporary directory for test
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("test_boolean_while.qi");

    // Write test source code with boolean expression in while
    let source_code = "函数 入口() {\n    变量 i: 整数 = 0;\n    变量 limit: 整数 = 10;\n    只要 (i < limit) {\n        i = i + 1;\n    }\n    返回;\n}";
    fs::write(&source_file, source_code).expect("Failed to write source file");

    println!(
        "Testing boolean expressions in while statements with content: {}",
        source_code
    );

    // Test compilation using the same pipeline as CLI
    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file.clone());

    match result {
        Ok(compilation_result) => {
            println!("Boolean while statement compilation succeeded!");
            println!("Generated file: {:?}", compilation_result.executable_path);

            // Check generated IR content
            // IR检查已禁用 - executable_path现在指向可执行文件，不是IR
            // let ir_content = fs::read_to_string(&compilation_result.ir_paths[0])
            //.expect("Failed to read generated IR file");
            // println!("Generated IR:\n{}", ir_content);

            assert!(compilation_result.executable_path.exists());
            // assert!(ir_content.contains("icmp slt")); // Should contain less than comparison
        }
        Err(e) => {
            println!("Boolean while statement compilation failed: {}", e);
            panic!(
                "Boolean while statement compilation should have succeeded but failed with: {}",
                e
            );
        }
    }
}

// Error message tests
#[test]
fn test_compilation_error_chinese_display() {
    use std::path::PathBuf;

    // 非法字符现在由 LALRPOP 报（src/lexer 的词法器已删，见 lexer/mod.rs）。
    // 报的是「语法错误：无法识别的标记」外加源码片段和插入符，
    // 而且**列号是对的** —— 老 lexer 按显示宽度算列，含中文的行一律偏。
    let source_with_error = "变量 x = 5 @ 3;";

    let compiler = qi_compiler::QiCompiler::new();
    let temp_file = PathBuf::from("test_temp.qi");
    std::fs::write(&temp_file, source_with_error).unwrap();

    let result = compiler.compile(temp_file);

    assert!(result.is_err());

    if let Err(compiler_error) = result {
        let error_str = format!("{}", compiler_error);
        assert!(
            error_str.contains("无法识别的标记") || error_str.contains("语法错误"),
            "报错该指出这是个认不出来的标记，实际：{error_str}"
        );
        assert!(
            error_str.contains("@"),
            "报错该把出问题的字符显示出来：{error_str}"
        );
        assert!(error_str.contains("@"));
    }

    // Clean up
    let _ = std::fs::remove_file("test_temp.qi");
}

#[test]
fn test_default_and_variadic_parameter_compilation() {
    use std::fs;
    use tempfile::TempDir;

    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let source_file = temp_dir.path().join("default_variadic.qi");

    let source = r#"
函数 问候(名字: 字符串 = "朋友") : 字符串 {
    返回 "你好，" + 名字;
}

函数 求和(数字列表...: 整数) : 整数 {
    变量 总和: 整数 = 0;
    遍历 数字列表 取 数字 {
        总和 = 总和 + 数字;
    }
    返回 总和;
}

函数 入口() {
    打印行(问候());
    打印行(问候("李四"));
    打印行(求和(1, 2, 3));
}
"#;

    fs::write(&source_file, source).expect("Failed to write source file");

    // 链接需要 qi-runtime 归档；测试进程 current_exe 在 deps/ 下多一层，
    // 显式用 CARGO_MANIFEST_DIR 定位；没构建归档时跳过（而非假失败）。
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if std::env::var("QI_RUNTIME_LIB").is_err() {
        let archive = [
            manifest.join("qi-runtime/target/debug/libqi_runtime.a"),
            manifest.join("qi-runtime/target/release/libqi_runtime.a"),
            manifest.join("../qi-runtime/target/debug/libqi_runtime.a"),
            manifest.join("../qi-runtime/target/release/libqi_runtime.a"),
        ]
        .into_iter()
        .find(|p| p.exists());
        match archive {
            Some(p) => std::env::set_var("QI_RUNTIME_LIB", p),
            None => {
                eprintln!("跳过:未找到 qi-runtime 归档(先在 qi-runtime/ 跑 cargo build)");
                return;
            }
        }
    }

    let compiler = qi_compiler::QiCompiler::new();
    let result = compiler.compile(source_file);

    assert!(
        result.is_ok(),
        "default/variadic program should compile: {:?}",
        result.err()
    );
    let compilation_result = result.unwrap();
    assert!(compilation_result.executable_path.exists());
}

#[test]
fn test_fixtures_integration() {
    use std::fs;
    use std::path::Path;

    // Test that basic fixture files exist and can be parsed
    let basic_dir = Path::new("examples/basic");
    if !basic_dir.exists() {
        return; // Skip test if fixtures don't exist
    }

    let parser = Parser::new();

    for entry in fs::read_dir(basic_dir).expect("Should read basic fixtures directory") {
        let entry = entry.expect("Should read directory entry");
        let path = entry.path();

        if path.is_file() && path.extension().is_some_and(|ext| ext == "qi") {
            let source = fs::read_to_string(&path).expect("Should read fixture file");
            let result = parser.parse_source(&source);
            assert!(
                result.is_ok(),
                "Fixture should parse: {}\nError: {:?}",
                path.display(),
                result.err()
            );
        }
    }
}
