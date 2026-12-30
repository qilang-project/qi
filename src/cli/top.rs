//! `qi top` —— 终端实时进程诊断面板（支持 `/debug/qi` HTTP 接入或按 `--pid` 直接观测）。
//!
//! 用法：
//! - `qi top --url http://127.0.0.1:46060` — 接入运行中 Qi 服务的 `/debug/qi` 实时看 CPU%、
//!   RSS、按类型堆分布、活跃协程与 CPU 热点；
//! - `qi top --pid 12345` — 不需要改目标程序，直接通过系统进程接口观测任意运行中 Qi 进程；
//! - `--once` 单次采样退出；`--json` 输出机器可读 JSON（方便脚本/CI/AI 代理集成）。

use super::commands::CliError;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

fn fmt_bytes(b: i64) -> String {
    let f = b as f64;
    if b >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", f / (1024.0 * 1024.0 * 1024.0))
    } else if b >= 1024 * 1024 {
        format!("{:.2} MB", f / (1024.0 * 1024.0))
    } else if b >= 1024 {
        format!("{:.1} KB", f / 1024.0)
    } else {
        format!("{} B", b)
    }
}

/// 极简 HTTP/1.1 GET（仅需 std::net::TcpStream，免去异步运行时负担）。
fn http_get_json(base_url: &str, path: &str) -> Result<serde_json::Value, String> {
    let trimmed = base_url
        .trim()
        .trim_start_matches("http://")
        .trim_end_matches('/');
    let host_port = trimmed.split('/').next().unwrap_or(trimmed);
    let mut stream = TcpStream::connect(host_port)
        .map_err(|e| format!("无法连接诊断服务 {}: {}", host_port, e))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        path, host_port
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("发送请求失败: {}", e))?;
    let mut resp = Vec::new();
    stream
        .read_to_end(&mut resp)
        .map_err(|e| format!("读取响应失败: {}", e))?;
    let text = String::from_utf8_lossy(&resp);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .unwrap_or(text.as_ref());
    serde_json::from_str(body).map_err(|e| format!("解析 JSON 失败 ({}): {}", path, e))
}

fn sample_pid_unix(pid: u32) -> Result<serde_json::Value, String> {
    let out = std::process::Command::new("ps")
        .args(["-o", "pid=,pcpu=,rss=,etime=,comm=", "-p", &pid.to_string()])
        .output()
        .map_err(|e| format!("调用 ps 失败: {}", e))?;
    let s = String::from_utf8_lossy(&out.stdout);
    let line = s
        .lines()
        .find(|l| !l.trim().is_empty())
        .ok_or_else(|| format!("找不到 PID={} 的进程（可能已退出）", pid))?;
    let toks: Vec<&str> = line.split_whitespace().collect();
    if toks.len() < 5 {
        return Err(format!("无法解析 ps 输出: {}", line));
    }
    let cpu_pct: f64 = toks[1].parse().unwrap_or(0.0);
    let rss_kb: i64 = toks[2].parse().unwrap_or(0);
    let etime = toks[3].to_string();
    let comm = toks[4..].join(" ");
    Ok(serde_json::json!({
        "pid": pid,
        "cpu_percent": cpu_pct,
        "rss_bytes": rss_kb * 1024,
        "etime": etime,
        "command": comm,
    }))
}

pub fn run_top(
    url: Option<String>,
    pid: Option<u32>,
    interval_secs: u64,
    once: bool,
    json: bool,
) -> Result<(), CliError> {
    let interval = Duration::from_secs(interval_secs.max(1));

    if let Some(target_url) = url {
        loop {
            let stats = http_get_json(&target_url, "/debug/qi/stats")
                .map_err(|e| CliError::Compilation(crate::CompilerError::Codegen(e)))?;
            let heap =
                http_get_json(&target_url, "/debug/qi/heap").unwrap_or(serde_json::json!({}));
            // Absent from programs built with an older runtime.
            let history =
                http_get_json(&target_url, "/debug/qi/history").unwrap_or(serde_json::json!({}));
            let goros =
                http_get_json(&target_url, "/debug/qi/goroutines").unwrap_or(serde_json::json!({}));
            let prof =
                http_get_json(&target_url, "/debug/qi/profile").unwrap_or(serde_json::json!({}));

            if json {
                let merged = serde_json::json!({
                    "url": target_url,
                    "stats": stats,
                    "heap": heap,
                    "history": history,
                    "goroutines": goros,
                    "profile": prof,
                });
                println!("{}", serde_json::to_string_pretty(&merged).unwrap());
            } else {
                if !once {
                    print!("\x1b[2J\x1b[H");
                }
                let pid_v = stats["pid"].as_i64().unwrap_or(0);
                let cpu = stats["cpu_percent"].as_f64().unwrap_or(0.0);
                let rss = stats["rss_bytes"].as_i64().unwrap_or(0);
                let peak = stats["peak_rss_bytes"].as_i64().unwrap_or(0);
                let thr = stats["thread_count"].as_i64().unwrap_or(0);
                let fds = stats["open_fd_count"].as_i64().unwrap_or(0);
                let up_s = stats["uptime_ms"].as_i64().unwrap_or(0) as f64 / 1000.0;
                let goro = stats["goroutines"].as_i64().unwrap_or(0);
                let jh = stats["json_handles"].as_i64().unwrap_or(0);
                let objs = heap["live_objects"].as_i64().unwrap_or(0);
                let strs = heap["live_strings"].as_i64().unwrap_or(0);
                let pool_hit = heap["pool_hit_rate_pct"].as_f64().unwrap_or(0.0);

                println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
                println!(
                    " Qi Top · {}  (PID {} · 运行 {:.1}s)",
                    target_url, pid_v, up_s
                );
                println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
                println!(
                    " CPU: {:>5.1}%  |  RSS: {:>9} (峰值 {:>9})  |  线程: {}  FD: {}",
                    cpu,
                    fmt_bytes(rss),
                    fmt_bytes(peak),
                    thr,
                    fds
                );
                for (name, key) in [("CPU", "cpu_percent"), ("RSS", "rss_bytes")] {
                    let values: Vec<f64> = history[key]
                        .as_array()
                        .map(|v| v.iter().filter_map(|x| x.as_f64()).collect())
                        .unwrap_or_default();
                    // One bar per second, for the last minute.
                    let recent = &values[values.len().saturating_sub(60)..];
                    if recent.len() > 1 {
                        println!(" {name} {}", super::trace::sparkline(recent, 60));
                    }
                }
                println!(
                    " 协程: {:<5}  |  RC对象: {}  串: {}  JSON句柄: {}  |  池命中: {:.1}%",
                    goro, objs, strs, jh, pool_hit
                );

                if let Some(types) = heap["types"].as_array() {
                    if !types.is_empty() {
                        println!("\n[内存热点 Top 6]");
                        println!(
                            "  {:<22} {:>8} {:>11} {:>10}",
                            "类型", "活跃数", "活跃字节", "累计分配"
                        );
                        for t in types.iter().take(6) {
                            println!(
                                "  {:<22} {:>8} {:>11} {:>10}",
                                t["type"].as_str().unwrap_or("?"),
                                t["live_count"].as_i64().unwrap_or(0),
                                fmt_bytes(t["live_bytes"].as_i64().unwrap_or(0)),
                                t["total_allocs"].as_u64().unwrap_or(0)
                            );
                        }
                    }
                }

                if let Some(funcs) = prof["functions"].as_array() {
                    if !funcs.is_empty() {
                        println!("\n[CPU 热点 Top 6]");
                        println!(
                            "  {:<22} {:>8} {:>10} {:>10} {:>7}",
                            "函数", "次数", "总计(ms)", "自身(ms)", "占比"
                        );
                        for f in funcs.iter().take(6) {
                            println!(
                                "  {:<22} {:>8} {:>10.2} {:>10.2} {:>6.1}%",
                                f["name"].as_str().unwrap_or("?"),
                                f["calls"].as_u64().unwrap_or(0),
                                f["total_ms"].as_f64().unwrap_or(0.0),
                                f["self_ms"].as_f64().unwrap_or(0.0),
                                f["ratio_pct"].as_f64().unwrap_or(0.0),
                            );
                        }
                    }
                }

                if let Some(items) = goros["items"].as_array() {
                    if !items.is_empty() {
                        println!("\n[活跃协程 Top 5]");
                        for g in items.iter().take(5) {
                            println!(
                                "  #{}  已运行 {} ms  (线程: {})",
                                g["id"].as_u64().unwrap_or(0),
                                g["age_ms"].as_u64().unwrap_or(0),
                                g["thread"].as_str().unwrap_or("worker")
                            );
                        }
                    }
                }
                if !once {
                    println!("\n(每 {}s 刷新，Ctrl-C 退出)", interval.as_secs());
                }
                let _ = std::io::stdout().flush();
            }

            if once {
                break;
            }
            std::thread::sleep(interval);
        }
        return Ok(());
    }

    if let Some(target_pid) = pid {
        loop {
            let sample = sample_pid_unix(target_pid)
                .map_err(|e| CliError::Compilation(crate::CompilerError::Codegen(e)))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&sample).unwrap());
            } else {
                if !once {
                    print!("\x1b[2J\x1b[H");
                }
                println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
                println!(
                    " Qi Top · PID {} ({})",
                    target_pid,
                    sample["command"].as_str().unwrap_or("")
                );
                println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
                println!(
                    " CPU: {:>5.1}%  |  RSS: {:>9}  |  已运行: {}",
                    sample["cpu_percent"].as_f64().unwrap_or(0.0),
                    fmt_bytes(sample["rss_bytes"].as_i64().unwrap_or(0)),
                    sample["etime"].as_str().unwrap_or("-")
                );
                println!(" 提示：启动目标程序时设 QI_DEBUG_ADDR=127.0.0.1:46060，再用");
                println!("       qi top --url http://127.0.0.1:46060 可看堆类型/协程/火焰图。");
                let _ = std::io::stdout().flush();
            }
            if once {
                break;
            }
            std::thread::sleep(interval);
        }
        return Ok(());
    }

    Err(CliError::Compilation(crate::CompilerError::Codegen(
        "请指定 --url <http://127.0.0.1:46060> 或 --pid <进程号>".to_string(),
    )))
}
