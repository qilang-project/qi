//! 标准库.定时 —— 标准 5 段 Cron 表达式解析、匹配与下次触发时间计算。
//!
//! 表达式格式：`分 时 日 月 周`（支持 `*`、`*/N`、`a-b`、`a-b/N`、`a,b,c`；周支持 0 或 7 表示周日）。

#![allow(non_snake_case)]

use chrono::{Datelike, Local, TimeZone, Timelike};
use std::collections::BTreeSet;
use std::ffi::CStr;
use std::os::raw::c_char;

use super::qi_str::rc_cstr_from_string;

fn cstr_to_str<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        return "";
    }
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
}

pub struct CronSchedule {
    pub minutes: BTreeSet<u32>,
    pub hours: BTreeSet<u32>,
    pub days: BTreeSet<u32>,
    pub months: BTreeSet<u32>,
    pub weekdays: BTreeSet<u32>, // 0 = Sunday .. 6 = Saturday
}

fn parse_field(field: &str, min: u32, max: u32, is_dow: bool) -> Option<BTreeSet<u32>> {
    let mut set = BTreeSet::new();
    for part in field.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        let (range_part, step) = match part.split_once('/') {
            Some((r, s)) => {
                let st = s.parse::<u32>().ok()?;
                if st == 0 {
                    return None;
                }
                (r, st)
            }
            None => (part, 1),
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let sa = a.parse::<u32>().ok()?;
            let sb = b.parse::<u32>().ok()?;
            if sa > sb || sa < min || sb > max {
                return None;
            }
            (sa, sb)
        } else {
            let v = range_part.parse::<u32>().ok()?;
            if v < min || v > max {
                return None;
            }
            if part.contains('/') {
                (v, max)
            } else {
                (v, v)
            }
        };
        let mut cur = start;
        while cur <= end {
            let val = if is_dow && cur == 7 { 0 } else { cur };
            set.insert(val);
            match cur.checked_add(step) {
                Some(n) => cur = n,
                None => break,
            }
        }
    }
    if set.is_empty() {
        None
    } else {
        Some(set)
    }
}

pub fn parse_cron(expr: &str) -> Option<CronSchedule> {
    let parts: Vec<&str> = expr.split_whitespace().collect();
    if parts.len() != 5 {
        return None;
    }
    Some(CronSchedule {
        minutes: parse_field(parts[0], 0, 59, false)?,
        hours: parse_field(parts[1], 0, 23, false)?,
        days: parse_field(parts[2], 1, 31, false)?,
        months: parse_field(parts[3], 1, 12, false)?,
        weekdays: parse_field(parts[4], 0, 7, true)?,
    })
}

impl CronSchedule {
    pub fn matches_epoch(&self, epoch_secs: i64) -> bool {
        let Some(dt) = Local.timestamp_opt(epoch_secs, 0).single() else {
            return false;
        };
        self.minutes.contains(&dt.minute())
            && self.hours.contains(&dt.hour())
            && self.days.contains(&dt.day())
            && self.months.contains(&dt.month())
            && self.weekdays.contains(&dt.weekday().num_days_from_sunday())
    }

    pub fn next_after(&self, base_epoch_secs: i64) -> Option<i64> {
        // 对齐到严格大于 base 的下一个整分钟，最多向前扫描 4 年（覆盖闰年 2/29）
        let mut cur = (base_epoch_secs / 60 + 1) * 60;
        let limit = cur + 4 * 366 * 86400;
        while cur <= limit {
            let Some(dt) = Local.timestamp_opt(cur, 0).single() else {
                cur += 60;
                continue;
            };
            if !self.months.contains(&dt.month()) {
                cur += 86400;
                cur = (cur / 60) * 60;
                continue;
            }
            if !self.days.contains(&dt.day())
                || !self.weekdays.contains(&dt.weekday().num_days_from_sunday())
            {
                cur += 3600;
                continue;
            }
            if !self.hours.contains(&dt.hour()) {
                cur += 3600 - (dt.minute() as i64) * 60;
                continue;
            }
            if self.minutes.contains(&dt.minute()) {
                return Some(cur);
            }
            cur += 60;
        }
        None
    }
}

/// 校验 5 段 Cron 表达式是否合法（合法返回 1，否则 0）。
#[no_mangle]
pub extern "C" fn qi_cron_validate(expr: *const c_char) -> i64 {
    i64::from(parse_cron(cstr_to_str(expr)).is_some())
}

/// 判断给定 Unix 秒时间戳是否匹配 Cron 表达式（匹配返回 1，否则 0）。
#[no_mangle]
pub extern "C" fn qi_cron_matches(expr: *const c_char, epoch_secs: i64) -> i64 {
    parse_cron(cstr_to_str(expr))
        .map(|s| i64::from(s.matches_epoch(epoch_secs)))
        .unwrap_or(0)
}

/// 计算严格晚于 `base_epoch_secs`（<=0 时取当前时间）的下一次触发 Unix 秒，无效返回 -1。
#[no_mangle]
pub extern "C" fn qi_cron_next_epoch(expr: *const c_char, base_epoch_secs: i64) -> i64 {
    let base = if base_epoch_secs <= 0 {
        Local::now().timestamp()
    } else {
        base_epoch_secs
    };
    parse_cron(cstr_to_str(expr))
        .and_then(|s| s.next_after(base))
        .unwrap_or(-1)
}

/// 返回下一次触发的本地时间字符串（`YYYY-MM-DD HH:MM:00`），无效返回空串。
#[no_mangle]
pub extern "C" fn qi_cron_next_text(expr: *const c_char) -> *mut c_char {
    let next = qi_cron_next_epoch(expr, 0);
    if next < 0 {
        return rc_cstr_from_string(String::new());
    }
    let text = Local
        .timestamp_opt(next, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M:00").to_string())
        .unwrap_or_default();
    rc_cstr_from_string(text)
}

/// 返回 Cron 解析详情 JSON（各段展开列表 + 下次触发时间）。
#[no_mangle]
pub extern "C" fn qi_cron_describe(expr: *const c_char) -> *mut c_char {
    let e = cstr_to_str(expr);
    let Some(s) = parse_cron(e) else {
        return rc_cstr_from_string(r#"{"有效":false}"#.to_string());
    };
    let next = s.next_after(Local::now().timestamp()).unwrap_or(-1);
    let next_text = if next >= 0 {
        Local
            .timestamp_opt(next, 0)
            .single()
            .map(|dt| dt.format("%Y-%m-%d %H:%M:00").to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };
    let v = serde_json::json!({
        "有效": true,
        "分钟": s.minutes.iter().copied().collect::<Vec<_>>(),
        "小时": s.hours.iter().copied().collect::<Vec<_>>(),
        "日": s.days.iter().copied().collect::<Vec<_>>(),
        "月": s.months.iter().copied().collect::<Vec<_>>(),
        "周": s.weekdays.iter().copied().collect::<Vec<_>>(),
        "下次触发秒": next,
        "下次触发时间": next_text,
    });
    rc_cstr_from_string(v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_parse_and_next() {
        let s = parse_cron("*/15 9-17 * * 1-5").expect("valid cron");
        assert_eq!(s.minutes.len(), 4);
        assert_eq!(s.hours.len(), 9);
        assert!(parse_cron("bad cron").is_none());
        let base = Local::now().timestamp();
        let next = s.next_after(base).expect("should find next");
        assert!(next > base);
        assert!(s.matches_epoch(next));
    }
}
