//! 直接跑 LSP 的解析 + 语义分析，打印诊断（绕过 LSP 协议，便于核对与编译器是否一致）。
//! 用法: lsp_diag <file.qi>

use qi_lsp::diagnostics::semantic;
use qi_lsp::document::DocumentManager;

fn main() {
    let path = std::env::args().nth(1).expect("用法: lsp_diag <file.qi>");
    let content = std::fs::read_to_string(&path).expect("读不了文件");
    let dm = DocumentManager::new();
    let uri = format!("file://{}", std::fs::canonicalize(&path).unwrap().display());
    dm.open_document(&uri, content);
    match dm.get_document_ast(&uri) {
        Some(ast) => {
            let mut diags = Vec::new();
            semantic::analyze_semantics(&uri, &ast, &mut diags, &dm);
            println!("{} 个诊断", diags.len());
            for d in &diags {
                println!(
                    "  [{:?}] {}",
                    d.severity,
                    d.message.lines().next().unwrap_or("")
                );
            }
        }
        None => println!("解析失败（无 AST）"),
    }
}
