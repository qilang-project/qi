//! Rename functionality for the Qi Language Server
//!
//! This module provides rename (refactoring) functionality for Qi source code,
//! allowing users to safely rename symbols across their codebase.

use anyhow::Result;
use log::{debug, warn};
use lsp_server::{Connection, Message, Request, Response};
use lsp_types::{Position, RenameParams, TextEdit, WorkspaceEdit};
use std::collections::HashMap;

use crate::document::DocumentManager;
use qi_compiler::parser::AstNode;

/// Handle rename requests
pub async fn handle_rename(
    connection: &Connection,
    request: Request,
    document_manager: &DocumentManager,
) -> Result<()> {
    debug!("Handling rename request");

    let params: RenameParams = serde_json::from_value(request.params)?;
    let uri = params.text_document_position.text_document.uri.to_string();
    let position = params.text_document_position.position;
    let new_name = params.new_name;

    // Try to perform rename
    let workspace_edit = perform_rename(&uri, position, &new_name, document_manager);

    let response = Response {
        id: request.id,
        response_result: Ok(serde_json::to_value(workspace_edit)?),
    };

    connection.sender.send(Message::Response(response))?;
    debug!("Sent rename response");

    Ok(())
}

/// Perform rename operation
pub fn perform_rename(
    uri: &str,
    position: Position,
    new_name: &str,
    document_manager: &DocumentManager,
) -> Option<WorkspaceEdit> {
    // Get the word at cursor position
    let old_name = match get_word_at_position(uri, position, document_manager) {
        Some(word) => word,
        None => {
            warn!("No symbol found at position {:?}", position);
            return None;
        }
    };

    // Validate new name
    if !is_valid_identifier(new_name) {
        warn!("Invalid new name: '{}'", new_name);
        return None;
    }

    // Safety check: if new name is the same as old name, return empty edit
    if old_name == new_name {
        debug!("New name is same as old name, returning empty edit");
        return Some(WorkspaceEdit {
            changes: None,
            document_changes: None,
            change_annotations: None,
        });
    }

    // Check if rename is safe
    if !is_rename_safe(&old_name, new_name, document_manager) {
        warn!("Rename from '{}' to '{}' is not safe", old_name, new_name);
        return None;
    }

    // Find all references
    let references = find_all_references(&old_name, uri, document_manager);
    if references.is_empty() {
        debug!("No references found for symbol '{}'", old_name);
        return Some(WorkspaceEdit {
            changes: None,
            document_changes: None,
            change_annotations: None,
        });
    }

    // Group references by document
    // `WorkspaceEdit::changes` is keyed by `Uri`; its interior mutability is only a parse
    // cache that does not take part in hashing.
    #[allow(clippy::mutable_key_type)]
    let mut changes_by_document: HashMap<lsp_types::Uri, Vec<TextEdit>> = HashMap::new();

    for location in references {
        let doc_uri = location.uri;
        let text_edit = TextEdit {
            range: location.range,
            new_text: new_name.to_string(),
        };

        changes_by_document
            .entry(doc_uri)
            .or_default()
            .push(text_edit);
    }

    // Create workspace edit
    Some(WorkspaceEdit {
        changes: Some(changes_by_document),
        document_changes: None,
        change_annotations: None,
    })
}

/// Get the word at the current cursor position (CJK-safe).
fn get_word_at_position(
    uri: &str,
    position: Position,
    document_manager: &DocumentManager,
) -> Option<String> {
    crate::text::word_at_position(uri, position, document_manager).map(|(w, _)| w)
}

/// Check if a character is part of a word (identifier or Chinese character)
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch as u32 >= 0x4E00 && ch as u32 <= 0x9FFF
}

/// Validate if a string is a valid identifier
fn is_valid_identifier(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }

    // Check if name starts with a valid character
    if let Some(first_char) = name.chars().next() {
        let char_code = first_char as u32;
        if !first_char.is_alphabetic()
            && first_char != '_'
            && !(0x4E00..=0x9FFF).contains(&char_code)
        {
            return false;
        }
    }

    // Check all characters are valid
    for ch in name.chars() {
        if !is_word_char(ch) {
            return false;
        }
    }

    // Check for Qi language keywords
    !is_qi_keyword(name)
}

/// Check if a string is a Qi language hard reserved keyword
/// 单一事实源：编译器的 `parser::reserved::is_reserved`（v3 硬保留字表）。
fn is_qi_keyword(name: &str) -> bool {
    qi_compiler::parser::reserved::is_reserved(name)
}

/// Check if rename operation is safe
fn is_rename_safe(old_name: &str, new_name: &str, document_manager: &DocumentManager) -> bool {
    // Check if old name is a keyword
    if is_qi_keyword(old_name) {
        warn!("Cannot rename keyword: '{}'", old_name);
        return false;
    }

    // Check if new name conflicts with existing symbols in scope
    // This is a simplified check - in a full implementation we would
    // need to analyze the scope at the cursor position
    let all_uris = document_manager.get_all_uris();

    for uri in all_uris {
        if let Some(ast) = document_manager.get_document_ast(&uri) {
            if has_symbol_conflict(&ast, new_name) {
                warn!("New name '{}' conflicts with existing symbol", new_name);
                return false;
            }
        }
    }

    true
}

/// Check if AST contains a symbol that conflicts with the new name
fn has_symbol_conflict(ast: &qi_compiler::parser::Program, new_name: &str) -> bool {
    for statement in &ast.statements {
        if symbol_node_contains_name(statement, new_name) {
            return true;
        }
    }

    false
}

/// Check if an AST node contains a symbol with the given name
fn symbol_node_contains_name(node: &qi_compiler::parser::AstNode, name: &str) -> bool {
    match node {
        AstNode::FnDecl(func_decl) => {
            func_decl.name == name
                || func_decl
                    .body
                    .iter()
                    .any(|stmt| symbol_node_contains_name(stmt, name))
        }
        AstNode::StructDecl(struct_decl) => struct_decl.name == name,
        AstNode::EnumDecl(enum_decl) => enum_decl.name == name,
        AstNode::TypeAliasDecl(type_alias) => type_alias.name == name,
        AstNode::TraitDecl(trait_decl) => trait_decl.name == name,
        AstNode::ImplBlock(impl_block) => impl_block
            .methods
            .iter()
            .any(|m| symbol_node_contains_name(&AstNode::MethodDecl(m.clone()), name)),
        AstNode::VarDecl(var_decl) => var_decl.name == name,
        AstNode::MethodDecl(method_decl) => {
            method_decl.method_name == name
                || method_decl
                    .body
                    .iter()
                    .any(|stmt| symbol_node_contains_name(stmt, name))
        }

        // Recursively check nested nodes
        AstNode::BlockStmt(block_stmt) => block_stmt
            .statements
            .iter()
            .any(|stmt| symbol_node_contains_name(stmt, name)),
        AstNode::IfStmt(if_stmt) => {
            if_stmt
                .then_branch
                .iter()
                .any(|stmt| symbol_node_contains_name(stmt, name))
                || if_stmt
                    .else_branch
                    .as_ref()
                    .is_some_and(|stmt| symbol_node_contains_name(stmt, name))
        }
        AstNode::WhileStmt(while_stmt) => while_stmt
            .body
            .iter()
            .any(|stmt| symbol_node_contains_name(stmt, name)),
        AstNode::ForStmt(for_stmt) => for_stmt
            .body
            .iter()
            .any(|stmt| symbol_node_contains_name(stmt, name)),
        AstNode::LoopStmt(loop_stmt) => loop_stmt
            .body
            .iter()
            .any(|stmt| symbol_node_contains_name(stmt, name)),
        _ => false,
    }
}

/// Find all references to a symbol across open workspace documents.
///
/// Scans source tokens (skipping comments and string literals) when the symbol is
/// declared as a type alias (`类型 别名 = 原类型`), struct, enum, trait, function,
/// or variable so every declaration site and type/value usage receives an exact
/// UTF-16 identifier range (including CJK names and type annotations).
fn find_all_references(
    symbol: &str,
    uri: &str,
    document_manager: &DocumentManager,
) -> Vec<lsp_types::Location> {
    let mut references = Vec::new();
    let mut seen_locs: std::collections::HashSet<(String, u32, u32, u32, u32)> =
        std::collections::HashSet::new();
    let push_unique = |references: &mut Vec<lsp_types::Location>,
                       seen_locs: &mut std::collections::HashSet<(String, u32, u32, u32, u32)>,
                       loc: lsp_types::Location| {
        let key = (
            loc.uri.to_string(),
            loc.range.start.line,
            loc.range.start.character,
            loc.range.end.line,
            loc.range.end.character,
        );
        if seen_locs.insert(key) {
            references.push(loc);
        }
    };

    // Prefer exact token occurrences across all open documents (skipping comments and strings),
    // which accurately covers `类型 别名 = 原类型` declarations, type annotations, impl blocks,
    // and CJK identifiers.
    let mut uris = vec![uri.to_string()];
    for other in document_manager.get_all_uris() {
        if other != uri {
            uris.push(other);
        }
    }

    for doc_uri in &uris {
        if let Some(content) = document_manager.get_document_content(doc_uri) {
            for loc in find_exact_ident_occurrences(&content, symbol, doc_uri) {
                push_unique(&mut references, &mut seen_locs, loc);
            }
        }
    }

    if !references.is_empty() {
        return references;
    }

    // AST fallback if text scan found nothing
    if let Some(ast) = document_manager.get_document_ast(uri) {
        if let Some(definition) =
            crate::definition::find_definition_in_ast(symbol, uri, &ast, document_manager)
        {
            push_unique(&mut references, &mut seen_locs, definition);
        }
    }
    for doc_uri in &uris {
        for loc in find_all_references_in_document(symbol, doc_uri, document_manager) {
            push_unique(&mut references, &mut seen_locs, loc);
        }
    }

    references
}

/// Scan a Qi document for exact whole-identifier occurrences of `symbol`,
/// skipping line comments, nested block comments, and string/char literals,
/// returning UTF-16 LSP `Location`s.
fn find_exact_ident_occurrences(
    content: &str,
    symbol: &str,
    uri: &str,
) -> Vec<lsp_types::Location> {
    let Ok(parsed_uri) = uri.parse::<lsp_types::Uri>() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let chars: Vec<char> = content.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut line: u32 = 0;
    let mut col: u32 = 0;
    let mut block_comment = 0usize;

    while i < n {
        let ch = chars[i];
        if block_comment > 0 {
            if ch == '\n' {
                line += 1;
                col = 0;
                i += 1;
            } else if ch == '/' && i + 1 < n && chars[i + 1] == '*' {
                block_comment += 1;
                col += 2;
                i += 2;
            } else if ch == '*' && i + 1 < n && chars[i + 1] == '/' {
                block_comment -= 1;
                col += 2;
                i += 2;
            } else {
                col += ch.len_utf16() as u32;
                i += 1;
            }
            continue;
        }
        match ch {
            '\n' => {
                line += 1;
                col = 0;
                i += 1;
            }
            '/' if i + 1 < n && chars[i + 1] == '/' => {
                while i < n && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if i + 1 < n && chars[i + 1] == '*' => {
                block_comment = 1;
                col += 2;
                i += 2;
            }
            '"' | '“' | '`' | '\'' | '‘' => {
                let end = match ch {
                    '"' => qi_compiler::parser::ascii_quoted_string_end_cn(&chars, i),
                    '“' => qi_compiler::parser::cn_quoted_string_end(&chars, i),
                    '`' => qi_compiler::parser::raw_string_end(&chars, i),
                    '\'' => qi_compiler::parser::char_literal_end(&chars, i),
                    _ => qi_compiler::parser::cn_char_literal_end(&chars, i),
                };
                for &c in &chars[i..end] {
                    if c == '\n' {
                        line += 1;
                        col = 0;
                    } else {
                        col += c.len_utf16() as u32;
                    }
                }
                i = end;
            }
            c if is_word_char(c) => {
                let start_col = col;
                let mut word = String::new();
                while i < n && is_word_char(chars[i]) {
                    word.push(chars[i]);
                    col += chars[i].len_utf16() as u32;
                    i += 1;
                }
                if word == symbol {
                    out.push(lsp_types::Location {
                        uri: parsed_uri.clone(),
                        range: lsp_types::Range {
                            start: Position {
                                line,
                                character: start_col,
                            },
                            end: Position {
                                line,
                                character: col,
                            },
                        },
                    });
                }
            }
            _ => {
                col += ch.len_utf16() as u32;
                i += 1;
            }
        }
    }
    out
}

/// Find all references to a symbol in a specific document
fn find_all_references_in_document(
    symbol: &str,
    uri: &str,
    document_manager: &DocumentManager,
) -> Vec<lsp_types::Location> {
    let mut references = Vec::new();

    if let Some(ast) = document_manager.get_document_ast(uri) {
        find_references_in_ast(
            symbol,
            uri,
            &qi_compiler::parser::AstNode::Program((*ast).clone()),
            &mut references,
            document_manager,
        );
    }

    references
}

/// Recursively search the AST for references to a symbol
fn find_references_in_ast(
    symbol: &str,
    uri: &str,
    node: &qi_compiler::parser::AstNode,
    references: &mut Vec<lsp_types::Location>,
    document_manager: &DocumentManager,
) {
    use qi_compiler::parser::AstNode;

    match node {
        AstNode::IdentExpr(ident_expr) => {
            if ident_expr.name == symbol {
                if let Some(location) =
                    crate::definition::span_to_location(&ident_expr.span, uri, document_manager)
                {
                    references.push(location);
                }
            }
        }
        AstNode::CallExpr(func_call) => {
            if func_call.callee == symbol {
                if let Some(location) =
                    crate::definition::span_to_location(&func_call.span, uri, document_manager)
                {
                    references.push(location);
                }
            }
            // Check arguments
            for arg in &func_call.arguments {
                find_references_in_ast(symbol, uri, arg, references, document_manager);
            }
        }
        AstNode::MethodCallExpr(method_call) => {
            if method_call.method_name == symbol {
                if let Some(location) =
                    crate::definition::span_to_location(&method_call.span, uri, document_manager)
                {
                    references.push(location);
                }
            }
            // Check object and arguments
            find_references_in_ast(
                symbol,
                uri,
                &method_call.object,
                references,
                document_manager,
            );
            for arg in &method_call.arguments {
                find_references_in_ast(symbol, uri, arg, references, document_manager);
            }
        }
        AstNode::AssignExpr(assign_expr) => {
            // Check target and value
            find_references_in_ast(
                symbol,
                uri,
                &assign_expr.target,
                references,
                document_manager,
            );
            find_references_in_ast(
                symbol,
                uri,
                &assign_expr.value,
                references,
                document_manager,
            );
        }
        AstNode::BinaryExpr(binary_expr) => {
            // Check left and right operands
            find_references_in_ast(symbol, uri, &binary_expr.left, references, document_manager);
            find_references_in_ast(
                symbol,
                uri,
                &binary_expr.right,
                references,
                document_manager,
            );
        }
        AstNode::ExprStmt(expr_stmt) => {
            find_references_in_ast(
                symbol,
                uri,
                &expr_stmt.expression,
                references,
                document_manager,
            );
        }
        AstNode::ReturnStmt(return_stmt) => {
            if let Some(value) = &return_stmt.value {
                find_references_in_ast(symbol, uri, value, references, document_manager);
            }
        }
        AstNode::IfStmt(if_stmt) => {
            find_references_in_ast(
                symbol,
                uri,
                &if_stmt.condition,
                references,
                document_manager,
            );
            for stmt in &if_stmt.then_branch {
                find_references_in_ast(symbol, uri, stmt, references, document_manager);
            }
            if let Some(else_branch) = &if_stmt.else_branch {
                find_references_in_ast(symbol, uri, else_branch, references, document_manager);
            }
        }
        AstNode::BlockStmt(block_stmt) => {
            for stmt in &block_stmt.statements {
                find_references_in_ast(symbol, uri, stmt, references, document_manager);
            }
        }
        AstNode::WhileStmt(while_stmt) => {
            find_references_in_ast(
                symbol,
                uri,
                &while_stmt.condition,
                references,
                document_manager,
            );
            for stmt in &while_stmt.body {
                find_references_in_ast(symbol, uri, stmt, references, document_manager);
            }
        }
        AstNode::ForStmt(for_stmt) => {
            find_references_in_ast(symbol, uri, &for_stmt.range, references, document_manager);
            for stmt in &for_stmt.body {
                find_references_in_ast(symbol, uri, stmt, references, document_manager);
            }
        }
        AstNode::LoopStmt(loop_stmt) => {
            for stmt in &loop_stmt.body {
                find_references_in_ast(symbol, uri, stmt, references, document_manager);
            }
        }
        AstNode::FnDecl(func_decl) => {
            // Search in function body (handles both regular and async functions)
            for stmt in &func_decl.body {
                find_references_in_ast(symbol, uri, stmt, references, document_manager);
            }
        }
        AstNode::MethodDecl(method_decl) => {
            // Search in method body
            for stmt in &method_decl.body {
                find_references_in_ast(symbol, uri, stmt, references, document_manager);
            }
        }
        AstNode::ImplBlock(impl_block) => {
            for method in &impl_block.methods {
                find_references_in_ast(
                    symbol,
                    uri,
                    &AstNode::MethodDecl(method.clone()),
                    references,
                    document_manager,
                );
            }
        }
        AstNode::StructDecl(struct_decl) => {
            // Search in struct methods
            for method in &struct_decl.methods {
                find_references_in_ast(
                    symbol,
                    uri,
                    &qi_compiler::parser::AstNode::MethodDecl(method.clone()),
                    references,
                    document_manager,
                );
            }
        }
        AstNode::AwaitExpr(await_expr) => {
            find_references_in_ast(
                symbol,
                uri,
                &await_expr.expression,
                references,
                document_manager,
            );
        }
        AstNode::StringConcatExpr(string_concat) => {
            find_references_in_ast(
                symbol,
                uri,
                &string_concat.left,
                references,
                document_manager,
            );
            find_references_in_ast(
                symbol,
                uri,
                &string_concat.right,
                references,
                document_manager,
            );
        }
        AstNode::StructInitExpr(struct_literal) => {
            for field in &struct_literal.fields {
                find_references_in_ast(symbol, uri, &field.value, references, document_manager);
            }
        }
        AstNode::ArrayLiteralExpr(array_literal) => {
            for element in &array_literal.elements {
                find_references_in_ast(symbol, uri, element, references, document_manager);
            }
        }
        // Add other node types as needed
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renames_type_alias_across_decl_and_type_annotations() {
        let src = "包 主程序\n类型 用户号 = 整数\n// 注释里的 用户号 不该改\n函数 查(编: 用户号): 用户号 {\n    变量 默: 用户号 = 编\n    返回 默\n}\n";
        let dm = DocumentManager::new();
        let uri = "file:///rename_ta.qi";
        dm.open_document(uri, src.to_string());

        // Cursor on `用户号` in `类型 用户号 = 整数`
        let edit = perform_rename(
            uri,
            Position {
                line: 1,
                character: 4,
            },
            "账户号",
            &dm,
        )
        .expect("type alias rename should succeed");
        let changes = edit.changes.expect("changes present");
        let edits = changes.values().next().unwrap();
        // 4 occurrences: decl, param type, return type, var type (comment skipped!)
        assert_eq!(edits.len(), 4, "edits={edits:?}");
        assert!(edits.iter().all(|e| e.new_text == "账户号"));
        assert!(edits.iter().all(|e| e.range.start.line != 2));
    }

    #[test]
    fn rejects_conflict_with_existing_type_alias_and_v3_hard_keywords() {
        let src = "包 主程序\n类型 用户号 = 整数\n类型 订单号 = 整数\n";
        let dm = DocumentManager::new();
        let uri = "file:///rename_conflict.qi";
        dm.open_document(uri, src.to_string());

        // Conflict with existing TypeAliasDecl `订单号`
        assert!(perform_rename(
            uri,
            Position {
                line: 1,
                character: 4,
            },
            "订单号",
            &dm
        )
        .is_none());

        // Hard v3 keywords (`遍历`, `只要`) cannot be used as target name
        assert!(perform_rename(
            uri,
            Position {
                line: 1,
                character: 4,
            },
            "遍历",
            &dm
        )
        .is_none());
        assert!(perform_rename(
            uri,
            Position {
                line: 1,
                character: 4,
            },
            "只要",
            &dm
        )
        .is_none());
    }
}
