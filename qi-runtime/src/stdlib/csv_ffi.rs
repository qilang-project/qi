//! 标准库.CSV —— RFC 4180 CSV 解析与生成（与 JSON 互通，可直接配合 `JSON解码` 映射结构体数组）。

#![allow(non_snake_case)]

use std::ffi::CStr;
use std::os::raw::c_char;

use super::qi_str::rc_cstr_from_string;

fn cstr_to_str<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        return "";
    }
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
}

/// RFC 4180 解析器：支持双引号包裹、字段内逗号、换行与 `""` 转义。
pub fn parse_csv_rows(input: &str) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut chars = input.chars().peekable();
    let mut in_quotes = false;
    let mut field_started = false;

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
        } else {
            match c {
                '"' if !field_started => {
                    in_quotes = true;
                    field_started = true;
                }
                ',' => {
                    row.push(std::mem::take(&mut field));
                    field_started = false;
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                    field_started = false;
                }
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                    field_started = false;
                }
                _ => {
                    field.push(c);
                    field_started = true;
                }
            }
        }
    }
    if field_started || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    // 去掉尾部纯空行
    while rows.last().is_some_and(|r| r.len() == 1 && r[0].is_empty()) {
        rows.pop();
    }
    rows
}

fn escape_csv_cell(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for c in s.chars() {
            if c == '"' {
                out.push_str("\"\"");
            } else {
                out.push(c);
            }
        }
        out.push('"');
        out
    } else {
        s.to_string()
    }
}

fn json_val_to_cell(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

pub fn stringify_csv_from_json(json_str: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_str) else {
        return String::new();
    };
    let Some(arr) = val.as_array() else {
        return String::new();
    };
    if arr.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = Vec::new();
    if arr[0].is_object() {
        // 对象数组：收集表头（保持插入序）
        let mut headers: Vec<String> = Vec::new();
        for item in arr {
            if let Some(obj) = item.as_object() {
                for k in obj.keys() {
                    if !headers.contains(k) {
                        headers.push(k.clone());
                    }
                }
            }
        }
        lines.push(
            headers
                .iter()
                .map(|h| escape_csv_cell(h))
                .collect::<Vec<_>>()
                .join(","),
        );
        for item in arr {
            let row = headers
                .iter()
                .map(|h| {
                    let s = item.get(h).map(json_val_to_cell).unwrap_or_default();
                    escape_csv_cell(&s)
                })
                .collect::<Vec<_>>()
                .join(",");
            lines.push(row);
        }
    } else {
        // 二维数组
        for item in arr {
            if let Some(row) = item.as_array() {
                let line = row
                    .iter()
                    .map(|c| escape_csv_cell(&json_val_to_cell(c)))
                    .collect::<Vec<_>>()
                    .join(",");
                lines.push(line);
            }
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// 解析 CSV 为二维数组 JSON：`[["a","b"],["1","2"]]`。
#[no_mangle]
pub extern "C" fn qi_csv_parse(text: *const c_char) -> *mut c_char {
    let rows = parse_csv_rows(cstr_to_str(text));
    rc_cstr_from_string(serde_json::to_string(&rows).unwrap_or_else(|_| "[]".to_string()))
}

/// 以首行为表头解析 CSV 为对象数组 JSON：`[{"姓名":"张三","年龄":"20"}]`。
#[no_mangle]
pub extern "C" fn qi_csv_parse_objects(text: *const c_char) -> *mut c_char {
    let rows = parse_csv_rows(cstr_to_str(text));
    if rows.len() < 2 {
        return rc_cstr_from_string("[]".to_string());
    }
    let headers = &rows[0];
    let mut objs = Vec::with_capacity(rows.len() - 1);
    for r in &rows[1..] {
        let mut map = serde_json::Map::new();
        for (i, h) in headers.iter().enumerate() {
            let v = r.get(i).cloned().unwrap_or_default();
            map.insert(h.clone(), serde_json::Value::String(v));
        }
        objs.push(serde_json::Value::Object(map));
    }
    rc_cstr_from_string(serde_json::to_string(&objs).unwrap_or_else(|_| "[]".to_string()))
}

/// 将 JSON（二维数组或对象数组）编码为 RFC 4180 CSV 文本。
#[no_mangle]
pub extern "C" fn qi_csv_stringify(json_text: *const c_char) -> *mut c_char {
    rc_cstr_from_string(stringify_csv_from_json(cstr_to_str(json_text)))
}

/// 读取 CSV 文件并按首行表头解析为对象数组 JSON（失败返回 `"[]"`）。
#[no_mangle]
pub extern "C" fn qi_csv_read_file(path: *const c_char) -> *mut c_char {
    let p = cstr_to_str(path);
    match std::fs::read_to_string(p) {
        Ok(content) => {
            let rows = parse_csv_rows(&content);
            if rows.len() < 2 {
                return rc_cstr_from_string("[]".to_string());
            }
            let headers = &rows[0];
            let mut objs = Vec::with_capacity(rows.len() - 1);
            for r in &rows[1..] {
                let mut map = serde_json::Map::new();
                for (i, h) in headers.iter().enumerate() {
                    let v = r.get(i).cloned().unwrap_or_default();
                    map.insert(h.clone(), serde_json::Value::String(v));
                }
                objs.push(serde_json::Value::Object(map));
            }
            rc_cstr_from_string(serde_json::to_string(&objs).unwrap_or_else(|_| "[]".to_string()))
        }
        Err(_) => rc_cstr_from_string("[]".to_string()),
    }
}

/// 将 JSON（二维数组或对象数组）编码为 CSV 并写入文件（成功 1，失败 0）。
#[no_mangle]
pub extern "C" fn qi_csv_write_file(path: *const c_char, json_text: *const c_char) -> i64 {
    let p = cstr_to_str(path);
    let csv = stringify_csv_from_json(cstr_to_str(json_text));
    i64::from(std::fs::write(p, csv).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_roundtrip_with_quotes_and_commas() {
        let raw = "姓名,城市,备注\n\"张,三\",成都,\"他说\"\"你好\"\"\"\n李四,北京,普通\n";
        let rows = parse_csv_rows(raw);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1], vec!["张,三", "成都", "他说\"你好\""]);
        let json = serde_json::json!([
            {"姓名": "张,三", "城市": "成都"},
            {"姓名": "李四", "城市": "北京"}
        ])
        .to_string();
        let csv = stringify_csv_from_json(&json);
        assert!(csv.contains("\"张,三\",成都"));
    }
}
