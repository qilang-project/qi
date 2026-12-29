//! Go to definition functionality for the Qi Language Server
//!
//! This module provides "go to definition" functionality, allowing
//! users to navigate to the definition of symbols in their code.

#![allow(dead_code)]

use anyhow::Result;
use log::debug;
use lsp_server::{Connection, Message, Request, Response};
use lsp_types::{GotoDefinitionParams, GotoDefinitionResponse, Location, Position, Range, Uri};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::document::DocumentManager;

/// Handle definition requests
pub async fn handle_definition(
    connection: &Connection,
    request: Request,
    document_manager: &DocumentManager,
) -> Result<()> {
    debug!("Handling definition request");

    let params: GotoDefinitionParams = serde_json::from_value(request.params)?;
    let uri = params
        .text_document_position_params
        .text_document
        .uri
        .to_string();
    let position = params.text_document_position_params.position;

    // Try to find the definition
    let definition_response = find_definition(&uri, position, document_manager);

    let response = Response {
        id: request.id,
        response_result: Ok(serde_json::to_value(definition_response)?),
    };

    connection.sender.send(Message::Response(response))?;
    debug!("Sent definition response");

    Ok(())
}

/// Token span on a single line (UTF-16 column offsets, matching LSP Position).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ImportToken {
    text: String,
    line: u32,
    start_char: u32,
    end_char: u32,
}

impl ImportToken {
    fn contains(&self, pos: Position) -> bool {
        pos.line == self.line && pos.character >= self.start_char && pos.character <= self.end_char
    }
}

/// Text-parsed import statement (independent of full-file AST parsing).
#[derive(Debug, Clone, PartialEq, Eq)]
struct TextImport {
    is_public: bool,
    segments: Vec<ImportToken>,
    alias: Option<ImportToken>,
    items: Vec<ImportToken>,
}

impl TextImport {
    fn module_path(&self) -> Vec<String> {
        self.segments.iter().map(|s| s.text.clone()).collect()
    }

    /// Match a qualifier chain (e.g. `["会话库"]`, `["Web"]`, or `["Web", "请求"]`) against this import.
    fn matches_qualifier(&self, qualifiers: &[String]) -> bool {
        if qualifiers.is_empty() {
            return false;
        }
        if qualifiers.len() == 1 {
            let q = &qualifiers[0];
            if let Some(alias) = &self.alias {
                if &alias.text == q {
                    return true;
                }
            }
            if let Some(last) = self.segments.last() {
                if &last.text == q && self.alias.is_none() {
                    return true;
                }
                // Also allow direct module name even when aliased (matches compiler behavior for stdlib/modules)
                if &last.text == q {
                    return true;
                }
            }
        }
        // Multi-segment qualifier matching full module path, e.g. `Web.请求.方法()`
        self.segments.len() == qualifiers.len()
            && self
                .segments
                .iter()
                .zip(qualifiers.iter())
                .all(|(s, q)| &s.text == q)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScanTokKind {
    Ident(String),
    DotDot,
    Dot,
    Slash,
    ColonColon,
    LBrace,
    RBrace,
    Comma,
    Semi,
    Newline,
    Other,
}

#[derive(Debug, Clone)]
struct ScanTok {
    kind: ScanTokKind,
    line: u32,
    start_char: u32,
    end_char: u32,
}

/// Lightweight lexer for extracting `导入` statements without needing a full AST parse.
fn scan_import_tokens(content: &str) -> Vec<ScanTok> {
    let mut tokens = Vec::new();
    let mut in_block_comment = false;

    for (line_idx, raw_line) in content.lines().enumerate() {
        let line = line_idx as u32;
        let chars: Vec<char> = raw_line.chars().collect();
        let mut i = 0;
        let mut utf16 = 0u32;

        while i < chars.len() {
            let ch = chars[i];
            let w = ch.len_utf16() as u32;

            if in_block_comment {
                if ch == '*' && i + 1 < chars.len() && chars[i + 1] == '/' {
                    in_block_comment = false;
                    utf16 += w + chars[i + 1].len_utf16() as u32;
                    i += 2;
                } else {
                    utf16 += w;
                    i += 1;
                }
                continue;
            }

            if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
                break; // Line comment
            }
            if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
                in_block_comment = true;
                utf16 += w + chars[i + 1].len_utf16() as u32;
                i += 2;
                continue;
            }
            if ch == '"' || ch == '\'' {
                let quote = ch;
                utf16 += w;
                i += 1;
                while i < chars.len() {
                    let c = chars[i];
                    let cw = c.len_utf16() as u32;
                    if c == '\\' && i + 1 < chars.len() {
                        utf16 += cw + chars[i + 1].len_utf16() as u32;
                        i += 2;
                        continue;
                    }
                    utf16 += cw;
                    i += 1;
                    if c == quote {
                        break;
                    }
                }
                continue;
            }
            if ch.is_whitespace() {
                utf16 += w;
                i += 1;
                continue;
            }

            let start_char = utf16;
            if crate::text::is_identifier_char(ch) {
                let mut text = String::new();
                while i < chars.len() && crate::text::is_identifier_char(chars[i]) {
                    text.push(chars[i]);
                    utf16 += chars[i].len_utf16() as u32;
                    i += 1;
                }
                tokens.push(ScanTok {
                    kind: ScanTokKind::Ident(text),
                    line,
                    start_char,
                    end_char: utf16,
                });
            } else if ch == '.' && i + 1 < chars.len() && chars[i + 1] == '.' {
                utf16 += w + chars[i + 1].len_utf16() as u32;
                i += 2;
                tokens.push(ScanTok {
                    kind: ScanTokKind::DotDot,
                    line,
                    start_char,
                    end_char: utf16,
                });
            } else if ch == ':' && i + 1 < chars.len() && chars[i + 1] == ':' {
                utf16 += w + chars[i + 1].len_utf16() as u32;
                i += 2;
                tokens.push(ScanTok {
                    kind: ScanTokKind::ColonColon,
                    line,
                    start_char,
                    end_char: utf16,
                });
            } else {
                let kind = match ch {
                    '.' => ScanTokKind::Dot,
                    '/' => ScanTokKind::Slash,
                    '{' => ScanTokKind::LBrace,
                    '}' => ScanTokKind::RBrace,
                    ',' | '，' => ScanTokKind::Comma,
                    ';' | '；' => ScanTokKind::Semi,
                    _ => ScanTokKind::Other,
                };
                utf16 += w;
                i += 1;
                tokens.push(ScanTok {
                    kind,
                    line,
                    start_char,
                    end_char: utf16,
                });
            }
        }

        tokens.push(ScanTok {
            kind: ScanTokKind::Newline,
            line,
            start_char: utf16,
            end_char: utf16,
        });
    }

    tokens
}

/// Parse all `[公开] 导入 ...` statements from document text with exact UTF-16 token spans.
fn parse_imports_from_text(content: &str) -> Vec<TextImport> {
    let tokens = scan_import_tokens(content);
    let mut imports = Vec::new();
    let mut i = 0;

    while i < tokens.len() {
        let at_stmt_start =
            i == 0 || matches!(tokens[i - 1].kind, ScanTokKind::Newline | ScanTokKind::Semi);
        if !at_stmt_start {
            i += 1;
            continue;
        }

        let mut is_public = false;
        let mut cur = i;
        if matches!(&tokens[cur].kind, ScanTokKind::Ident(s) if s == "公开") {
            is_public = true;
            cur += 1;
        }
        if cur >= tokens.len() || !matches!(&tokens[cur].kind, ScanTokKind::Ident(s) if s == "导入")
        {
            i += 1;
            continue;
        }
        cur += 1;

        // Parse module path: either relative (./.. + (./) + comp) or dot-separated Idents
        let mut segments = Vec::new();
        if cur < tokens.len() {
            match &tokens[cur].kind {
                ScanTokKind::Dot => {
                    segments.push(ImportToken {
                        text: ".".to_string(),
                        line: tokens[cur].line,
                        start_char: tokens[cur].start_char,
                        end_char: tokens[cur].end_char,
                    });
                    cur += 1;
                    loop {
                        if cur < tokens.len()
                            && matches!(tokens[cur].kind, ScanTokKind::Slash | ScanTokKind::Dot)
                        {
                            cur += 1;
                        } else {
                            break;
                        }
                        if cur >= tokens.len() {
                            break;
                        }
                        match &tokens[cur].kind {
                            ScanTokKind::Dot => {
                                segments.push(ImportToken {
                                    text: ".".to_string(),
                                    line: tokens[cur].line,
                                    start_char: tokens[cur].start_char,
                                    end_char: tokens[cur].end_char,
                                });
                                cur += 1;
                            }
                            ScanTokKind::DotDot => {
                                segments.push(ImportToken {
                                    text: "..".to_string(),
                                    line: tokens[cur].line,
                                    start_char: tokens[cur].start_char,
                                    end_char: tokens[cur].end_char,
                                });
                                cur += 1;
                            }
                            ScanTokKind::Ident(s) => {
                                segments.push(ImportToken {
                                    text: s.clone(),
                                    line: tokens[cur].line,
                                    start_char: tokens[cur].start_char,
                                    end_char: tokens[cur].end_char,
                                });
                                cur += 1;
                            }
                            _ => break,
                        }
                    }
                }
                ScanTokKind::DotDot => {
                    segments.push(ImportToken {
                        text: "..".to_string(),
                        line: tokens[cur].line,
                        start_char: tokens[cur].start_char,
                        end_char: tokens[cur].end_char,
                    });
                    cur += 1;
                    loop {
                        if cur < tokens.len()
                            && matches!(tokens[cur].kind, ScanTokKind::Slash | ScanTokKind::Dot)
                        {
                            cur += 1;
                        } else {
                            break;
                        }
                        if cur >= tokens.len() {
                            break;
                        }
                        match &tokens[cur].kind {
                            ScanTokKind::Dot => {
                                segments.push(ImportToken {
                                    text: ".".to_string(),
                                    line: tokens[cur].line,
                                    start_char: tokens[cur].start_char,
                                    end_char: tokens[cur].end_char,
                                });
                                cur += 1;
                            }
                            ScanTokKind::DotDot => {
                                segments.push(ImportToken {
                                    text: "..".to_string(),
                                    line: tokens[cur].line,
                                    start_char: tokens[cur].start_char,
                                    end_char: tokens[cur].end_char,
                                });
                                cur += 1;
                            }
                            ScanTokKind::Ident(s) => {
                                segments.push(ImportToken {
                                    text: s.clone(),
                                    line: tokens[cur].line,
                                    start_char: tokens[cur].start_char,
                                    end_char: tokens[cur].end_char,
                                });
                                cur += 1;
                            }
                            _ => break,
                        }
                    }
                }
                ScanTokKind::Ident(s) => {
                    segments.push(ImportToken {
                        text: s.clone(),
                        line: tokens[cur].line,
                        start_char: tokens[cur].start_char,
                        end_char: tokens[cur].end_char,
                    });
                    cur += 1;
                    while cur + 1 < tokens.len() && tokens[cur].kind == ScanTokKind::Dot {
                        if let ScanTokKind::Ident(next) = &tokens[cur + 1].kind {
                            segments.push(ImportToken {
                                text: next.clone(),
                                line: tokens[cur + 1].line,
                                start_char: tokens[cur + 1].start_char,
                                end_char: tokens[cur + 1].end_char,
                            });
                            cur += 2;
                        } else {
                            break;
                        }
                    }
                }
                _ => {
                    i = cur;
                    continue;
                }
            }
        }

        if segments.is_empty() {
            i = cur;
            continue;
        }

        let mut alias = None;
        let mut items = Vec::new();

        if cur < tokens.len() && tokens[cur].kind == ScanTokKind::ColonColon {
            cur += 1;
            if cur < tokens.len() && tokens[cur].kind == ScanTokKind::LBrace {
                cur += 1;
                while cur < tokens.len() && tokens[cur].kind != ScanTokKind::RBrace {
                    if let ScanTokKind::Ident(item_name) = &tokens[cur].kind {
                        items.push(ImportToken {
                            text: item_name.clone(),
                            line: tokens[cur].line,
                            start_char: tokens[cur].start_char,
                            end_char: tokens[cur].end_char,
                        });
                    }
                    cur += 1;
                }
                if cur < tokens.len() && tokens[cur].kind == ScanTokKind::RBrace {
                    cur += 1;
                }
            }
        } else if cur + 1 < tokens.len()
            && matches!(&tokens[cur].kind, ScanTokKind::Ident(s) if s == "作为" || s == "为")
        {
            if let ScanTokKind::Ident(alias_name) = &tokens[cur + 1].kind {
                alias = Some(ImportToken {
                    text: alias_name.clone(),
                    line: tokens[cur + 1].line,
                    start_char: tokens[cur + 1].start_char,
                    end_char: tokens[cur + 1].end_char,
                });
                cur += 2;
            }
        }

        imports.push(TextImport {
            is_public,
            segments,
            alias,
            items,
        });
        i = cur;
    }

    imports
}

/// Convert a filesystem path + optional line/col range into an LSP Location with proper UTF-8 URI encoding.
fn file_location(path: &Path, range: Range) -> Option<Location> {
    let clean = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let uri_str = crate::navigation::fs_path_to_uri(&clean.to_string_lossy());
    let uri = uri_str.parse::<Uri>().ok()?;
    Some(Location { uri, range })
}

fn file_start_location(path: &Path) -> Option<Location> {
    file_location(
        path,
        Range {
            start: Position {
                line: 0,
                character: 0,
            },
            end: Position {
                line: 0,
                character: 0,
            },
        },
    )
}

/// Resolve a Qi module path from `current_file` using the compiler's exact resolution rules
/// (relative paths, qi.toml `[依赖]`/`[开发依赖]`, project root, `qi工作区.toml` `[覆盖]`,
/// `QI_PACKAGES_PATH`, `qi_packages`, `~/.qi/packages`, remote git cache).
fn resolve_module_to_file(module_path: &[String], current_file: &Path) -> Option<PathBuf> {
    if module_path.is_empty() {
        return None;
    }

    // Standard library Qi-implemented modules (when editing inside the qilang repo)
    if module_path[0] == "标准库" {
        if module_path.len() >= 2 {
            let name = format!("{}.qi", module_path[1]);
            let mut ancestor = current_file.parent()?.to_path_buf();
            loop {
                let candidate = ancestor.join("qi").join("标准库").join(&name);
                if candidate.is_file() {
                    return Some(candidate);
                }
                let direct = ancestor.join("标准库").join(&name);
                if direct.is_file() {
                    return Some(direct);
                }
                if !ancestor.pop() {
                    break;
                }
            }
        }
        return None;
    }

    let compiler = qi_compiler::QiCompiler::new();
    if let Ok(resolved) = compiler.resolve_import_path(current_file, module_path) {
        if resolved.is_file() {
            return Some(resolved);
        }
    }

    None
}

/// Read file content preferring open editor buffer over disk.
fn read_module_content(path: &Path, document_manager: &DocumentManager) -> Option<String> {
    let uri = crate::navigation::fs_path_to_uri(&path.to_string_lossy());
    if let Some(open) = document_manager.get_document_content(&uri) {
        return Some(open);
    }
    std::fs::read_to_string(path).ok()
}

/// Search for `symbol`'s declaration in `module_file` and recursively through any `公开 导入` re-exports.
fn find_declaration_in_module_file(
    module_file: &Path,
    symbol: &str,
    document_manager: &DocumentManager,
) -> Option<Location> {
    let mut visited = HashSet::new();
    find_declaration_in_module_recursive(module_file, symbol, document_manager, &mut visited, 0)
}

fn find_declaration_in_module_recursive(
    module_file: &Path,
    symbol: &str,
    document_manager: &DocumentManager,
    visited: &mut HashSet<PathBuf>,
    depth: usize,
) -> Option<Location> {
    if depth > 6 {
        return None;
    }
    let canonical = module_file
        .canonicalize()
        .unwrap_or_else(|_| module_file.to_path_buf());
    if !visited.insert(canonical) {
        return None;
    }

    let content = read_module_content(module_file, document_manager)?;
    if let Some(hit) = crate::navigation::find_declaration(&content, symbol) {
        return file_location(
            module_file,
            Range {
                start: Position {
                    line: hit.line,
                    character: hit.start_char,
                },
                end: Position {
                    line: hit.line,
                    character: hit.end_char,
                },
            },
        );
    }

    // Follow `公开 导入 ...` re-exports (e.g., `Web.qi` re-exporting `路由.qi`, `链式.qi`, etc.)
    let imports = parse_imports_from_text(&content);
    for imp in imports {
        if !imp.is_public {
            continue;
        }
        // If the public import has an explicit item list, only follow if it re-exports `symbol`.
        if !imp.items.is_empty() && !imp.items.iter().any(|it| it.text == symbol) {
            continue;
        }
        if let Some(sub_file) = resolve_module_to_file(&imp.module_path(), module_file) {
            if let Some(loc) = find_declaration_in_module_recursive(
                &sub_file,
                symbol,
                document_manager,
                visited,
                depth + 1,
            ) {
                return Some(loc);
            }
        }
    }

    None
}

/// If the cursor is positioned on an `导入` statement (module path segment, alias, or `::{item}`),
/// jump directly to the imported file or the specific imported symbol declaration.
fn try_jump_on_import_statement(
    imports: &[TextImport],
    position: Position,
    current_file: &Path,
    document_manager: &DocumentManager,
) -> Option<Location> {
    for imp in imports {
        // 1. Cursor on a destructured item inside `::{Item1, Item2}`
        for item in &imp.items {
            if item.contains(position) {
                let target_file = resolve_module_to_file(&imp.module_path(), current_file)?;
                return find_declaration_in_module_file(&target_file, &item.text, document_manager)
                    .or_else(|| file_start_location(&target_file));
            }
        }

        // 2. Cursor on alias (`作为 别名`)
        if let Some(alias) = &imp.alias {
            if alias.contains(position) {
                let target_file = resolve_module_to_file(&imp.module_path(), current_file)?;
                return file_start_location(&target_file);
            }
        }

        // 3. Cursor on any segment of the module path (`Web`, `请求`, `工具`, etc.)
        for (idx, seg) in imp.segments.iter().enumerate() {
            if seg.contains(position) {
                let full_path = imp.module_path();
                // Clicking an earlier segment like `Web` in `导入 Web.请求` tries resolving `["Web"]` first
                // (opens `Web.qi`), falling back to the full path (`Web.请求` -> `请求.qi`).
                if idx + 1 < full_path.len() && seg.text != "." && seg.text != ".." {
                    if let Some(prefix_file) =
                        resolve_module_to_file(&full_path[..=idx], current_file)
                    {
                        return file_start_location(&prefix_file);
                    }
                }
                let target_file = resolve_module_to_file(&full_path, current_file)?;
                return file_start_location(&target_file);
            }
        }
    }
    None
}

/// Find the definition of a symbol at the given position
fn find_definition(
    uri: &str,
    position: Position,
    document_manager: &DocumentManager,
) -> Option<GotoDefinitionResponse> {
    let content = document_manager.get_document_content(uri);
    let current_file = crate::navigation::uri_to_fs_path(uri).map(PathBuf::from);
    let text_imports = content
        .as_deref()
        .map(parse_imports_from_text)
        .unwrap_or_default();

    // 1. Clicking directly on an `导入` statement (module path, alias, or `::{item}`)
    if let Some(cur_file) = current_file.as_deref() {
        if let Some(loc) =
            try_jump_on_import_statement(&text_imports, position, cur_file, document_manager)
        {
            return Some(GotoDefinitionResponse::Scalar(loc));
        }
    }

    // Get the word at the cursor position
    let word = get_word_at_position(uri, position, document_manager)?;

    // 2. Qualified member access: `OBJ.MEMBER` or `A.B.MEMBER`
    if let (Some((qualifiers, member)), Some(cur_file)) = (
        get_qualified_call_info(uri, position, document_manager),
        current_file.as_deref(),
    ) {
        debug!("Qualified access detected: {:?}.{}", qualifiers, member);
        for imp in &text_imports {
            if imp.matches_qualifier(&qualifiers) {
                if let Some(target_file) = resolve_module_to_file(&imp.module_path(), cur_file) {
                    if let Some(loc) =
                        find_declaration_in_module_file(&target_file, &member, document_manager)
                    {
                        return Some(GotoDefinitionResponse::Scalar(loc));
                    }
                }
            }
        }
    }

    // 3. 文本定位（可靠路径）：本文件声明优先。
    if let Some(content) = content.as_deref() {
        if let Some(hit) = crate::navigation::find_declaration(content, &word) {
            if let Ok(url) = uri.parse::<Uri>() {
                let range = Range {
                    start: Position {
                        line: hit.line,
                        character: hit.start_char,
                    },
                    end: Position {
                        line: hit.line,
                        character: hit.end_char,
                    },
                };
                return Some(GotoDefinitionResponse::Scalar(Location { uri: url, range }));
            }
        }
    }

    // 4. Imported symbol / module lookup from current file's `导入` statements:
    if let Some(cur_file) = current_file.as_deref() {
        // 4a. Explicitly destructured import: `导入 Web.请求::{上下文}` -> clicking `上下文` in code
        for imp in &text_imports {
            if imp.items.iter().any(|it| it.text == word) {
                if let Some(target_file) = resolve_module_to_file(&imp.module_path(), cur_file) {
                    if let Some(loc) =
                        find_declaration_in_module_file(&target_file, &word, document_manager)
                    {
                        return Some(GotoDefinitionResponse::Scalar(loc));
                    }
                    if let Some(loc) = file_start_location(&target_file) {
                        return Some(GotoDefinitionResponse::Scalar(loc));
                    }
                }
            }
        }

        // 4b. Clicking on an imported module name or alias in code (e.g. `会话库` in `会话库.创建()`)
        for imp in &text_imports {
            let matches_alias = imp.alias.as_ref().is_some_and(|a| a.text == word);
            let matches_module = imp.segments.last().is_some_and(|s| s.text == word);
            if matches_alias || matches_module {
                if let Some(target_file) = resolve_module_to_file(&imp.module_path(), cur_file) {
                    if let Some(loc) = file_start_location(&target_file) {
                        return Some(GotoDefinitionResponse::Scalar(loc));
                    }
                }
            }
        }

        // 4c. Whole-module imports (`导入 Web;`, `导入 路由;`, `导入 ./工具;`):
        // search imported files (and their `公开 导入` re-exports) for bare symbol usage.
        for imp in &text_imports {
            if !imp.items.is_empty() || imp.alias.is_some() {
                continue;
            }
            if let Some(target_file) = resolve_module_to_file(&imp.module_path(), cur_file) {
                if let Some(loc) =
                    find_declaration_in_module_file(&target_file, &word, document_manager)
                {
                    return Some(GotoDefinitionResponse::Scalar(loc));
                }
            }
        }
    }

    // 5. Try to find the definition in the current document's AST (fallback)
    if let Some(ast) = document_manager.get_document_ast(uri) {
        if let Some(location) = find_definition_in_ast(&word, uri, &ast, document_manager) {
            return Some(GotoDefinitionResponse::Scalar(location));
        }
    }

    // 6. 跨文件（已打开的其它文档）：用文本定位，覆盖编辑器里未保存的改动。
    for other_uri in document_manager.get_all_uris() {
        if other_uri == uri {
            continue;
        }
        if let Some(other_content) = document_manager.get_document_content(&other_uri) {
            if let Some(hit) = crate::navigation::find_declaration(&other_content, &word) {
                if let Ok(url) = other_uri.parse::<Uri>() {
                    let range = Range {
                        start: Position {
                            line: hit.line,
                            character: hit.start_char,
                        },
                        end: Position {
                            line: hit.line,
                            character: hit.end_char,
                        },
                    };
                    return Some(GotoDefinitionResponse::Scalar(Location { uri: url, range }));
                }
            }
        }
    }

    // 7. 跨文件（磁盘上未打开的文件）：从当前文件所在目录起递归扫工作区 .qi 文件。
    if let Some(cur) = current_file.as_deref() {
        if let Some(dir) = cur.parent() {
            if let Some((found, hit)) = crate::navigation::find_declaration_in_tree(dir, &word, cur)
            {
                if let Some(loc) = file_location(
                    &found,
                    Range {
                        start: Position {
                            line: hit.line,
                            character: hit.start_char,
                        },
                        end: Position {
                            line: hit.line,
                            character: hit.end_char,
                        },
                    },
                ) {
                    return Some(GotoDefinitionResponse::Scalar(loc));
                }
            }
        }
    }

    None
}

/// Get the word at the current cursor position.
///
/// Shares the CJK-safe helper with hover/completion. Previously this had its
/// own copy that byte-sliced character indices and panicked on any cursor
/// inside a Chinese identifier.
fn get_word_at_position(
    uri: &str,
    position: Position,
    document_manager: &DocumentManager,
) -> Option<String> {
    crate::text::word_at_position(uri, position, document_manager).map(|(w, _)| w)
}

/// Get qualified call / member access info when the cursor is on `MEMBER` in
/// `OBJ.MEMBER` or `A.B.MEMBER`.
///
/// Works on a `chars()` Vec to stay CJK-safe.
fn get_qualified_call_info(
    uri: &str,
    position: Position,
    document_manager: &DocumentManager,
) -> Option<(Vec<String>, String)> {
    let line = document_manager.get_line_content(uri, position.line as usize)?;
    let chars: Vec<char> = line
        .trim_end_matches('\n')
        .trim_end_matches('\r')
        .chars()
        .collect();
    let char_pos = position.character as usize;
    if char_pos > chars.len() {
        return None;
    }

    let is_ident = crate::text::is_identifier_char;

    let mut member_start = char_pos;
    while member_start > 0 && is_ident(chars[member_start - 1]) {
        member_start -= 1;
    }
    let mut member_end = char_pos;
    while member_end < chars.len() && is_ident(chars[member_end]) {
        member_end += 1;
    }
    if member_start >= member_end {
        return None;
    }
    let member_name: String = chars[member_start..member_end].iter().collect();

    // Collect qualifier chain to the left across `.` separators (v3 uses `.` for module/member access).
    let mut qualifiers_rev = Vec::new();
    let mut cursor = member_start;
    loop {
        let mut sep_pos = cursor;
        while sep_pos > 0 && chars[sep_pos - 1].is_whitespace() {
            sep_pos -= 1;
        }
        let before_sep = if sep_pos >= 1 && matches!(chars[sep_pos - 1], '.' | '。') {
            sep_pos - 1
        } else {
            break;
        };

        let mut seg_end = before_sep;
        while seg_end > 0 && chars[seg_end - 1].is_whitespace() {
            seg_end -= 1;
        }
        let mut seg_start = seg_end;
        while seg_start > 0 && is_ident(chars[seg_start - 1]) {
            seg_start -= 1;
        }
        if seg_start >= seg_end {
            break;
        }
        qualifiers_rev.push(chars[seg_start..seg_end].iter().collect::<String>());
        cursor = seg_start;
    }

    if qualifiers_rev.is_empty() {
        return None;
    }
    qualifiers_rev.reverse();
    Some((qualifiers_rev, member_name))
}

/// Get method call info when the cursor is on the method portion of `OBJ.METHOD`.
fn get_method_call_info(
    uri: &str,
    position: Position,
    document_manager: &DocumentManager,
) -> Option<(String, String)> {
    let (qualifiers, method) = get_qualified_call_info(uri, position, document_manager)?;
    let obj = qualifiers.into_iter().last()?;
    Some((obj, method))
}

/// Find the location of an imported package file
fn find_imported_package_location(
    module_path: &[String],
    current_uri: &str,
    _document_manager: &DocumentManager,
) -> Option<Location> {
    let current_path = crate::navigation::uri_to_fs_path(current_uri)?;
    let resolved = resolve_module_to_file(module_path, Path::new(&current_path))?;
    file_start_location(&resolved)
}

/// Find a symbol definition in an imported package
fn find_symbol_in_imported_package(
    symbol: &str,
    module_path: &[String],
    current_uri: &str,
    document_manager: &DocumentManager,
) -> Option<Location> {
    let current_path = crate::navigation::uri_to_fs_path(current_uri)?;
    let target_file = resolve_module_to_file(module_path, Path::new(&current_path))?;
    find_declaration_in_module_file(&target_file, symbol, document_manager)
}

/// Find the definition of a symbol in the AST
pub fn find_definition_in_ast(
    symbol: &str,
    uri: &str,
    ast: &qi_compiler::parser::Program,
    document_manager: &DocumentManager,
) -> Option<Location> {
    // First, check if symbol matches an import statement
    for import in &ast.imports {
        // Check if clicking on the module path itself
        let module_name = import.module_path.last()?;
        if module_name == symbol {
            // Try to find the imported package file
            if let Some(location) =
                find_imported_package_location(&import.module_path, uri, document_manager)
            {
                return Some(location);
            }
        }

        // Check if clicking on an imported item (if specific items are imported)
        if let Some(items) = &import.items {
            if items.contains(&symbol.to_string()) {
                // Find the definition in the imported package
                if let Some(location) = find_symbol_in_imported_package(
                    symbol,
                    &import.module_path,
                    uri,
                    document_manager,
                ) {
                    return Some(location);
                }
            }
        }
    }

    // Search through the AST for the symbol definition
    for statement in &ast.statements {
        if let Some(location) =
            search_statement_for_definition(symbol, uri, statement, document_manager)
        {
            return Some(location);
        }
    }

    None
}

/// Search a statement for a symbol definition
fn search_statement_for_definition(
    symbol: &str,
    uri: &str,
    statement: &qi_compiler::parser::AstNode,
    document_manager: &DocumentManager,
) -> Option<Location> {
    use qi_compiler::parser::AstNode;

    match statement {
        AstNode::FnDecl(func_decl) => {
            if func_decl.name == symbol {
                return span_to_location(&func_decl.span, uri, document_manager);
            }
        }
        AstNode::VarDecl(var_decl) => {
            if var_decl.name == symbol {
                return span_to_location(&var_decl.span, uri, document_manager);
            }
        }
        AstNode::StructDecl(struct_decl) => {
            if struct_decl.name == symbol {
                return span_to_location(&struct_decl.span, uri, document_manager);
            }
            // Also search in struct fields
            for field in &struct_decl.fields {
                if field.name == symbol {
                    return span_to_location(&field.span, uri, document_manager);
                }
            }
        }
        AstNode::TypeAliasDecl(ta) => {
            if ta.name == symbol {
                return span_to_location(&ta.span, uri, document_manager);
            }
        }
        AstNode::TraitDecl(td) => {
            if td.name == symbol {
                return span_to_location(&td.span, uri, document_manager);
            }
            for m in &td.methods {
                if m.name == symbol {
                    return span_to_location(&m.span, uri, document_manager);
                }
            }
        }
        AstNode::ImplBlock(ib) => {
            for m in &ib.methods {
                if m.method_name == symbol {
                    return span_to_location(&m.span, uri, document_manager);
                }
            }
        }
        AstNode::ExportFn(exp) => {
            return search_statement_for_definition(symbol, uri, &exp.decl, document_manager);
        }
        AstNode::EnumDecl(enum_decl) => {
            if enum_decl.name == symbol {
                return span_to_location(&enum_decl.span, uri, document_manager);
            }
            // Also search in enum variants
            for variant in &enum_decl.variants {
                if variant.name == symbol {
                    return span_to_location(&variant.span, uri, document_manager);
                }
            }
        }
        AstNode::MethodDecl(method_decl) => {
            if method_decl.method_name == symbol {
                return span_to_location(&method_decl.span, uri, document_manager);
            }
        }
        AstNode::BlockStmt(block_stmt) => {
            // Search recursively in block statements
            for stmt in &block_stmt.statements {
                if let Some(location) =
                    search_statement_for_definition(symbol, uri, stmt, document_manager)
                {
                    return Some(location);
                }
            }
        }
        AstNode::IfStmt(if_stmt) => {
            // Search in then branch
            for stmt in &if_stmt.then_branch {
                if let Some(location) =
                    search_statement_for_definition(symbol, uri, stmt, document_manager)
                {
                    return Some(location);
                }
            }
            // Search in else branch
            if let Some(else_branch) = &if_stmt.else_branch {
                if let Some(location) =
                    search_statement_for_definition(symbol, uri, else_branch, document_manager)
                {
                    return Some(location);
                }
            }
        }
        AstNode::WhileStmt(while_stmt) => {
            for stmt in &while_stmt.body {
                if let Some(location) =
                    search_statement_for_definition(symbol, uri, stmt, document_manager)
                {
                    return Some(location);
                }
            }
        }
        AstNode::ForStmt(for_stmt) => {
            for stmt in &for_stmt.body {
                if let Some(location) =
                    search_statement_for_definition(symbol, uri, stmt, document_manager)
                {
                    return Some(location);
                }
            }
        }
        AstNode::LoopStmt(loop_stmt) => {
            for stmt in &loop_stmt.body {
                if let Some(location) =
                    search_statement_for_definition(symbol, uri, stmt, document_manager)
                {
                    return Some(location);
                }
            }
        }
        AstNode::AddrOfExpr(address_of_expr) => {
            // Search inside address-of expression
            return search_statement_for_definition(
                symbol,
                uri,
                &address_of_expr.expression,
                document_manager,
            );
        }
        AstNode::DerefExpr(dereference_expr) => {
            // Search inside dereference expression
            return search_statement_for_definition(
                symbol,
                uri,
                &dereference_expr.expression,
                document_manager,
            );
        }
        // Handle other statement types as needed
        _ => {}
    }

    None
}

/// Convert a span to an LSP location
pub fn span_to_location(
    span: &qi_compiler::lexer::tokens::Span,
    uri: &str,
    document_manager: &DocumentManager,
) -> Option<Location> {
    let url = uri.parse::<Uri>().ok()?;
    let range = span_to_range(span, uri, document_manager)?;

    Some(Location { uri: url, range })
}

/// Convert a span to an LSP range
fn span_to_range(
    span: &qi_compiler::lexer::tokens::Span,
    uri: &str,
    document_manager: &DocumentManager,
) -> Option<Range> {
    let content = document_manager.get_document_content(uri)?;
    let lines: Vec<&str> = content.lines().collect();

    if lines.is_empty() {
        return None;
    }

    // Find line and character positions from byte offsets
    let mut byte_offset = 0;
    let mut start_line = 0;
    let mut start_char = 0;
    let mut end_line = 0;
    let mut end_char = 0;

    for (line_idx, line) in lines.iter().enumerate() {
        let line_start = byte_offset;
        let line_end = byte_offset + line.len() + 1; // +1 for newline

        if span.start >= line_start && span.start < line_end {
            start_line = line_idx;
            start_char = span.start - line_start;
        }

        if span.end >= line_start && span.end <= line_end {
            end_line = line_idx;
            end_char = span.end - line_start;
            break;
        }

        byte_offset = line_end;
    }

    Some(Range {
        start: Position {
            line: start_line as u32,
            character: start_char as u32,
        },
        end: Position {
            line: end_line as u32,
            character: end_char as u32,
        },
    })
}

/// Find all references to a symbol
pub fn find_references(
    symbol: &str,
    uri: &str,
    _position: Position,
    document_manager: &DocumentManager,
) -> Vec<Location> {
    let mut references = Vec::new();

    // Find references in current document
    if let Some(ast) = document_manager.get_document_ast(uri) {
        references.extend(find_symbol_references(symbol, uri, &ast, document_manager));
    }

    // Find references in other workspace documents
    let all_uris = document_manager.get_all_uris();
    for other_uri in all_uris {
        if other_uri != uri {
            if let Some(ast) = document_manager.get_document_ast(&other_uri) {
                references.extend(find_symbol_references(
                    symbol,
                    &other_uri,
                    &ast,
                    document_manager,
                ));
            }
        }
    }

    references
}

/// Find references to a symbol in a specific document
fn find_symbol_references(
    symbol: &str,
    uri: &str,
    ast: &qi_compiler::parser::Program,
    document_manager: &DocumentManager,
) -> Vec<Location> {
    let mut references = Vec::new();
    // Full AST traversal to find all references
    find_references_in_ast(
        symbol,
        uri,
        &qi_compiler::parser::AstNode::Program((*ast).clone()),
        &mut references,
        document_manager,
    );
    references
}

/// Recursively search AST for symbol references
fn find_references_in_ast(
    symbol: &str,
    uri: &str,
    node: &qi_compiler::parser::AstNode,
    references: &mut Vec<Location>,
    document_manager: &DocumentManager,
) {
    use qi_compiler::parser::AstNode;

    match node {
        // Check if this node is a reference to the symbol
        AstNode::IdentExpr(ident_expr) => {
            if ident_expr.name == symbol {
                if let Some(location) = span_to_location(&ident_expr.span, uri, document_manager) {
                    references.push(location);
                }
            }
        }
        AstNode::CallExpr(func_call) => {
            if func_call.callee == symbol {
                if let Some(location) = span_to_location(&func_call.span, uri, document_manager) {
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
                if let Some(location) = span_to_location(&method_call.span, uri, document_manager) {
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
        AstNode::FieldAccessExpr(field_access) => {
            if field_access.field == symbol {
                if let Some(location) = span_to_location(&field_access.span, uri, document_manager)
                {
                    references.push(location);
                }
            }
            // Check object
            find_references_in_ast(
                symbol,
                uri,
                &field_access.object,
                references,
                document_manager,
            );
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
        // Handle statement nodes
        AstNode::BlockStmt(block_stmt) => {
            for stmt in &block_stmt.statements {
                find_references_in_ast(symbol, uri, stmt, references, document_manager);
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
        // Handle declaration nodes (these are definitions, not references)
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
                    &AstNode::MethodDecl(method.clone()),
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
        AstNode::AddrOfExpr(address_of_expr) => {
            find_references_in_ast(
                symbol,
                uri,
                &address_of_expr.expression,
                references,
                document_manager,
            );
        }
        AstNode::DerefExpr(dereference_expr) => {
            find_references_in_ast(
                symbol,
                uri,
                &dereference_expr.expression,
                references,
                document_manager,
            );
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::DocumentManager;

    fn mgr_with(content: &str) -> (DocumentManager, String) {
        let dm = DocumentManager::new();
        let uri = "file:///t.qi".to_string();
        dm.open_document(&uri, content.to_string());
        (dm, uri)
    }

    #[test]
    fn method_call_info_extracts_cjk_obj_and_method() {
        let (dm, uri) = mgr_with("变量 r = 工具包.加法(1, 2);\n");
        // line:  变 量 ␣ r ␣ = ␣ 工 具 包 . 加 法 ( ...
        // char:   0  1 2 3 4 5 6 7 8 9 10 11 12 13
        let info = get_method_call_info(
            &uri,
            Position {
                line: 0,
                character: 12,
            },
            &dm,
        );
        assert_eq!(info, Some(("工具包".to_string(), "加法".to_string())));
    }

    #[test]
    fn qualified_call_info_supports_dot_and_chain_only() {
        let (dm, uri) = mgr_with(
            "变量 r = Web.创建应用()\n变量 s = Web.请求.获取()\n变量 旧 = Web::创建应用()\n",
        );
        assert_eq!(
            get_qualified_call_info(
                &uri,
                Position {
                    line: 0,
                    character: 12,
                },
                &dm,
            ),
            Some((vec!["Web".to_string()], "创建应用".to_string()))
        );
        assert_eq!(
            get_qualified_call_info(
                &uri,
                Position {
                    line: 1,
                    character: 15,
                },
                &dm,
            ),
            Some((
                vec!["Web".to_string(), "请求".to_string()],
                "获取".to_string()
            ))
        );
        // Legacy `::` static call is removed in v3
        assert_eq!(
            get_qualified_call_info(
                &uri,
                Position {
                    line: 2,
                    character: 14,
                },
                &dm,
            ),
            None
        );
    }

    #[test]
    fn jumps_to_type_alias_definition() {
        let src = "包 主程序\n类型 用户号 = 整数\n函数 入口() {\n    变量 编: 用户号 = 1\n}\n";
        let (dm, uri) = mgr_with(src);
        let resp = find_definition(
            &uri,
            Position {
                line: 3,
                character: 11,
            },
            &dm,
        )
        .expect("should jump to TypeAliasDecl");
        let loc = match resp {
            GotoDefinitionResponse::Scalar(l) => l,
            other => panic!("expected scalar location, got {other:?}"),
        };
        assert_eq!(loc.range.start.line, 1);
        assert_eq!(loc.range.start.character, 3);

        // AST fallback path also finds TypeAliasDecl
        let ast = dm.get_document_ast(&uri).expect("parses");
        let ast_loc =
            find_definition_in_ast("用户号", &uri, &ast, &dm).expect("AST finds TypeAliasDecl");
        assert_eq!(ast_loc.range.start.line, 1);
    }

    #[test]
    fn method_call_info_none_when_no_dot() {
        let (dm, uri) = mgr_with("函数 计算() {}\n");
        let info = get_method_call_info(
            &uri,
            Position {
                line: 0,
                character: 4,
            },
            &dm,
        );
        assert_eq!(info, None);
    }

    #[test]
    fn find_definition_does_not_panic_on_cjk_cursor() {
        // Regression: scan every cursor index across a CJK-heavy line.
        let (dm, uri) = mgr_with("包 主程序;\n变量 名字 = 1;\n函数 计算() { 名字 = 2; }\n");
        for line in 0..3u32 {
            for col in 0..30u32 {
                let _ = find_definition(
                    &uri,
                    Position {
                        line,
                        character: col,
                    },
                    &dm,
                );
            }
        }
    }

    #[test]
    fn parses_all_qi_import_forms() {
        let src = r#"
导入 ./工具;
公开 导入 路由;
导入 Web.会话 作为 会话库;
导入 Web.请求::{
    上下文,
    请求头
};
"#;
        let imps = parse_imports_from_text(src);
        assert_eq!(imps.len(), 4);
        assert_eq!(imps[0].module_path(), vec![".", "工具"]);
        assert!(!imps[0].is_public);
        assert_eq!(imps[1].module_path(), vec!["路由"]);
        assert!(imps[1].is_public);
        assert_eq!(imps[2].module_path(), vec!["Web", "会话"]);
        assert_eq!(imps[2].alias.as_ref().unwrap().text, "会话库");
        assert_eq!(imps[3].module_path(), vec!["Web", "请求"]);
        assert_eq!(
            imps[3]
                .items
                .iter()
                .map(|x| x.text.as_str())
                .collect::<Vec<_>>(),
            vec!["上下文", "请求头"]
        );
    }

    #[test]
    fn jumps_to_imported_package_files_and_reexported_symbols() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // Create workspace override `qi工作区.toml` pointing `Web` -> `./qi-web`
        std::fs::write(root.join("qi工作区.toml"), "[覆盖]\nWeb = \"./qi-web\"\n").unwrap();

        let web_dir = root.join("qi-web");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("qi.toml"), "[包]\n名称 = \"Web\"\n").unwrap();
        std::fs::write(web_dir.join("Web.qi"), "包 Web;\n公开 导入 路由;\n").unwrap();
        std::fs::write(web_dir.join("路由.qi"), "包 Web;\n函数 创建应用() {}\n").unwrap();
        std::fs::write(
            web_dir.join("请求.qi"),
            "包 Web;\n结构体 上下文 { 路径: 字符串 }\n",
        )
        .unwrap();
        std::fs::write(web_dir.join("会话.qi"), "包 Web;\n函数 取会话() {}\n").unwrap();

        let app_dir = root.join("应用");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(app_dir.join("工具.qi"), "包 应用;\n函数 帮助() {}\n").unwrap();

        let main_path = app_dir.join("主程序.qi");
        let main_src = concat!(
            "包 应用;\n",
            "导入 Web;\n",
            "导入 Web.请求::{上下文};\n",
            "导入 Web.会话 作为 会话库;\n",
            "导入 ./工具;\n",
            "函数 入口() {\n",
            "    Web.创建应用();\n",
            "    会话库.取会话();\n",
            "    变量 c: 上下文;\n",
            "    帮助();\n",
            "}\n",
        );
        std::fs::write(&main_path, main_src).unwrap();

        let dm = DocumentManager::new();
        let main_uri = crate::navigation::fs_path_to_uri(&main_path.to_string_lossy());
        dm.open_document(&main_uri, main_src.to_string());

        let expect_file = |resp: Option<GotoDefinitionResponse>, expected_name: &str, line: u32| {
            let loc = match resp.expect("expected definition location") {
                GotoDefinitionResponse::Scalar(l) => l,
                other => panic!("expected scalar location, got {:?}", other),
            };
            let got_path = crate::navigation::uri_to_fs_path(&loc.uri.to_string()).unwrap();
            assert!(
                got_path.ends_with(expected_name),
                "expected path ending with {}, got {}",
                expected_name,
                got_path
            );
            assert_eq!(loc.range.start.line, line);
        };

        // 1. Clicking `Web` on `导入 Web;` -> qi-web/Web.qi
        expect_file(
            find_definition(
                &main_uri,
                Position {
                    line: 1,
                    character: 4,
                },
                &dm,
            ),
            "qi-web/Web.qi",
            0,
        );
        // 2. Clicking `请求` on `导入 Web.请求::{上下文};` -> qi-web/请求.qi
        expect_file(
            find_definition(
                &main_uri,
                Position {
                    line: 2,
                    character: 8,
                },
                &dm,
            ),
            "qi-web/请求.qi",
            0,
        );
        // 3. Clicking `上下文` on `导入 Web.请求::{上下文};` -> qi-web/请求.qi line 1
        expect_file(
            find_definition(
                &main_uri,
                Position {
                    line: 2,
                    character: 13,
                },
                &dm,
            ),
            "qi-web/请求.qi",
            1,
        );
        // 4. Clicking `会话库` on `导入 Web.会话 作为 会话库;` -> qi-web/会话.qi
        expect_file(
            find_definition(
                &main_uri,
                Position {
                    line: 3,
                    character: 13,
                },
                &dm,
            ),
            "qi-web/会话.qi",
            0,
        );
        // 5. Clicking `工具` on `导入 ./工具;` -> 应用/工具.qi
        expect_file(
            find_definition(
                &main_uri,
                Position {
                    line: 4,
                    character: 6,
                },
                &dm,
            ),
            "应用/工具.qi",
            0,
        );
        // 6. Clicking `创建应用` on `Web.创建应用();` -> follows `公开 导入 路由;` to qi-web/路由.qi line 1
        expect_file(
            find_definition(
                &main_uri,
                Position {
                    line: 6,
                    character: 9,
                },
                &dm,
            ),
            "qi-web/路由.qi",
            1,
        );
        // 7. Clicking `取会话` on `会话库.取会话();` -> qi-web/会话.qi line 1
        expect_file(
            find_definition(
                &main_uri,
                Position {
                    line: 7,
                    character: 9,
                },
                &dm,
            ),
            "qi-web/会话.qi",
            1,
        );
        // 8. Clicking `会话库` on `会话库.取会话();` -> qi-web/会话.qi line 0
        expect_file(
            find_definition(
                &main_uri,
                Position {
                    line: 7,
                    character: 5,
                },
                &dm,
            ),
            "qi-web/会话.qi",
            0,
        );
        // 9. Clicking `上下文` on `变量 c: 上下文;` -> qi-web/请求.qi line 1
        expect_file(
            find_definition(
                &main_uri,
                Position {
                    line: 8,
                    character: 11,
                },
                &dm,
            ),
            "qi-web/请求.qi",
            1,
        );
        // 10. Clicking `帮助` on `帮助();` -> 应用/工具.qi line 1
        expect_file(
            find_definition(
                &main_uri,
                Position {
                    line: 9,
                    character: 5,
                },
                &dm,
            ),
            "应用/工具.qi",
            1,
        );
    }
}
