//! 标准库.YAML —— 纯 Rust 轻量 YAML ↔ JSON 解析与序列化（零额外依赖）。
//!
//! 支持：嵌套映射、缩进列表（`- 项`）、行内 `[a, b]` / `{k: v}`、单双引号字符串、
//! 整数/浮点/布尔/null 标量、`#` 注释。输出标准 JSON，可直接配合 `JSON解码` 映射结构体。

#![allow(non_snake_case)]

use serde_json::{Map, Value};
use std::ffi::CStr;
use std::os::raw::c_char;

use super::qi_str::rc_cstr_from_string;

fn cstr_to_str<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        return "";
    }
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
}

fn strip_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single && !in_double => {
                if i == 0 || bytes[i - 1].is_ascii_whitespace() {
                    return line[..i].trim_end();
                }
            }
            _ => {}
        }
    }
    line.trim_end()
}

fn parse_scalar(raw: &str) -> Value {
    let s = raw.trim();
    if s.is_empty() || s == "null" || s == "~" {
        return Value::Null;
    }
    if s == "true" {
        return Value::Bool(true);
    }
    if s == "false" {
        return Value::Bool(false);
    }
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        let inner = &s[1..s.len() - 1];
        if s.starts_with('"') {
            return Value::String(
                inner
                    .replace("\\n", "\n")
                    .replace("\\t", "\t")
                    .replace("\\\"", "\"")
                    .replace("\\\\", "\\"),
            );
        }
        return Value::String(inner.replace("''", "'"));
    }
    if (s.starts_with('[') && s.ends_with(']')) || (s.starts_with('{') && s.ends_with('}')) {
        if let Ok(v) = serde_json::from_str::<Value>(s) {
            return v;
        }
        // 简单无引号行内列表 `[a, b, c]`
        if s.starts_with('[') && s.ends_with(']') {
            let inner = s[1..s.len() - 1].trim();
            if inner.is_empty() {
                return Value::Array(vec![]);
            }
            return Value::Array(inner.split(',').map(parse_scalar).collect());
        }
    }
    if let Ok(n) = s.parse::<i64>() {
        return Value::Number(n.into());
    }
    if let Ok(f) = s.parse::<f64>() {
        if let Some(num) = serde_json::Number::from_f64(f) {
            return Value::Number(num);
        }
    }
    Value::String(s.to_string())
}

fn split_key_val(s: &str) -> Option<(&str, &str)> {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b':' if !in_single && !in_double => {
                if i + 1 == bytes.len() || bytes[i + 1].is_ascii_whitespace() {
                    let k = s[..i].trim().trim_matches('"').trim_matches('\'');
                    let v = s[i + 1..].trim();
                    return Some((k, v));
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_block(lines: &[(usize, &str)], idx: &mut usize, min_indent: usize) -> Value {
    if *idx >= lines.len() {
        return Value::Null;
    }
    let base_indent = lines[*idx].0;
    if base_indent < min_indent {
        return Value::Null;
    }
    if lines[*idx].1.starts_with("- ") || lines[*idx].1 == "-" {
        let mut arr = Vec::new();
        while *idx < lines.len() {
            let (ind, text) = lines[*idx];
            if ind < base_indent {
                break;
            }
            if ind > base_indent {
                break;
            }
            if !(text.starts_with("- ") || text == "-") {
                break;
            }
            let rest = text.strip_prefix('-').unwrap_or("").trim();
            *idx += 1;
            if rest.is_empty() {
                arr.push(parse_block(lines, idx, base_indent + 1));
            } else if let Some((k, v)) = split_key_val(rest) {
                let mut obj = Map::new();
                if v.is_empty() {
                    obj.insert(k.to_string(), parse_block(lines, idx, base_indent + 2));
                } else {
                    obj.insert(k.to_string(), parse_scalar(v));
                }
                while *idx < lines.len() && lines[*idx].0 > base_indent {
                    let sub_ind = lines[*idx].0;
                    if let Some((sk, sv)) = split_key_val(lines[*idx].1) {
                        *idx += 1;
                        let val = if sv.is_empty() {
                            parse_block(lines, idx, sub_ind + 1)
                        } else {
                            parse_scalar(sv)
                        };
                        obj.insert(sk.to_string(), val);
                    } else {
                        break;
                    }
                }
                arr.push(Value::Object(obj));
            } else {
                arr.push(parse_scalar(rest));
            }
        }
        return Value::Array(arr);
    }

    let mut map = Map::new();
    while *idx < lines.len() {
        let (ind, text) = lines[*idx];
        if ind < base_indent {
            break;
        }
        if ind > base_indent {
            *idx += 1;
            continue;
        }
        if let Some((k, v)) = split_key_val(text) {
            *idx += 1;
            let val = if v.is_empty() {
                parse_block(lines, idx, base_indent + 1)
            } else {
                parse_scalar(v)
            };
            map.insert(k.to_string(), val);
        } else {
            break;
        }
    }
    Value::Object(map)
}

pub fn yaml_to_json(input: &str) -> Value {
    let mut cleaned: Vec<(usize, &str)> = Vec::new();
    for raw in input.lines() {
        let no_cmt = strip_comment(raw);
        let trimmed = no_cmt.trim_start();
        if trimmed.is_empty() || trimmed == "---" || trimmed == "..." {
            continue;
        }
        let indent = no_cmt.len() - trimmed.len();
        cleaned.push((indent, trimmed));
    }
    if cleaned.is_empty() {
        return Value::Object(Map::new());
    }
    let mut idx = 0;
    parse_block(&cleaned, &mut idx, 0)
}

fn format_yaml_scalar(s: &str) -> String {
    let needs_quote = s.is_empty()
        || s == "true"
        || s == "false"
        || s == "null"
        || s == "~"
        || s.parse::<f64>().is_ok()
        || s.contains([':', '#', '\n', '"', '\'', '{', '}', '[', ']'])
        || s.starts_with(' ')
        || s.ends_with(' ');
    if needs_quote {
        let escaped = s
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n");
        format!("\"{}\"", escaped)
    } else {
        s.to_string()
    }
}

fn write_yaml(val: &Value, indent: usize, out: &mut String) {
    let pad = " ".repeat(indent);
    match val {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => out.push_str(&format_yaml_scalar(s)),
        Value::Array(arr) => {
            if arr.is_empty() {
                out.push_str("[]");
                return;
            }
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push('\n');
                    out.push_str(&pad);
                }
                match item {
                    Value::Object(_) | Value::Array(_) => {
                        out.push_str("-\n");
                        out.push_str(&" ".repeat(indent + 2));
                        write_yaml(item, indent + 2, out);
                    }
                    _ => {
                        out.push_str("- ");
                        write_yaml(item, indent + 2, out);
                    }
                }
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push('\n');
                    out.push_str(&pad);
                }
                out.push_str(&format_yaml_scalar(k));
                match v {
                    Value::Object(m) if !m.is_empty() => {
                        out.push_str(":\n");
                        out.push_str(&" ".repeat(indent + 2));
                        write_yaml(v, indent + 2, out);
                    }
                    Value::Array(a) if !a.is_empty() => {
                        out.push_str(":\n");
                        out.push_str(&" ".repeat(indent + 2));
                        write_yaml(v, indent + 2, out);
                    }
                    _ => {
                        out.push_str(": ");
                        write_yaml(v, indent + 2, out);
                    }
                }
            }
        }
    }
}

pub fn json_to_yaml(json_str: &str) -> String {
    let Ok(val) = serde_json::from_str::<Value>(json_str) else {
        return String::new();
    };
    let mut out = String::new();
    write_yaml(&val, 0, &mut out);
    out.push('\n');
    out
}

/// 解析 YAML 文本为 JSON 字符串。
#[no_mangle]
pub extern "C" fn qi_yaml_parse(yaml_text: *const c_char) -> *mut c_char {
    let v = yaml_to_json(cstr_to_str(yaml_text));
    rc_cstr_from_string(v.to_string())
}

/// 将 JSON 字符串编码为缩进 YAML 文本。
#[no_mangle]
pub extern "C" fn qi_yaml_stringify(json_text: *const c_char) -> *mut c_char {
    rc_cstr_from_string(json_to_yaml(cstr_to_str(json_text)))
}

/// 读取 YAML 文件并解析为 JSON 字符串（失败返回 `"{}"`）。
#[no_mangle]
pub extern "C" fn qi_yaml_read_file(path: *const c_char) -> *mut c_char {
    match std::fs::read_to_string(cstr_to_str(path)) {
        Ok(content) => rc_cstr_from_string(yaml_to_json(&content).to_string()),
        Err(_) => rc_cstr_from_string("{}".to_string()),
    }
}

/// 将 JSON 字符串编码为 YAML 并写入文件（成功 1，失败 0）。
#[no_mangle]
pub extern "C" fn qi_yaml_write_file(path: *const c_char, json_text: *const c_char) -> i64 {
    let yaml = json_to_yaml(cstr_to_str(json_text));
    i64::from(std::fs::write(cstr_to_str(path), yaml).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_parse_and_roundtrip() {
        let src = r#"
# 应用配置
名称: 番茄看板
端口: 43827
启用: true
标签:
  - 效率
  - 中文
数据库:
  驱动: sqlite
  路径: ./data.db
"#;
        let v = yaml_to_json(src);
        assert_eq!(v["名称"], "番茄看板");
        assert_eq!(v["端口"], 43827);
        assert_eq!(v["启用"], true);
        assert_eq!(v["标签"][0], "效率");
        assert_eq!(v["数据库"]["驱动"], "sqlite");

        let back = json_to_yaml(&v.to_string());
        let v2 = yaml_to_json(&back);
        assert_eq!(v, v2);
    }
}
