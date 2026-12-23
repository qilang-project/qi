//! `qi doctor` —— 一体化工程诊断命令（聚合器，不新造分析器）。
//!
//! 把三项**已有**能力编排成一份联动诊断报告：
//!   1. 静态段：ARC 环检测收集版（`inkwell_gen::静态分析`）+ 工程概况计数 —— 不运行程序。
//!   2. CPU 段：QI_PROF=1 编译插桩 → 运行 → 捕获 profiler 报告 → top-N 热点。
//!   3. 内存段：QI_RC_REPORT=1 运行 → 捕获退出活跃对象计数 → 结合静态环给关联提示。
//!
//! doctor 本身只做「设开关 + 编译 + 跑 + 收集 + 合并呈现」，底层三者各自仍可独立使用。

use super::commands::{Cli, CliError};
use std::path::PathBuf;

/// 单条 CPU 热点行（从 profiler 报告解析）。
struct HotspotRow {
    nm: String,
    call_count: String,
    total_ms: f64,
    self_ms: f64,
    ratio: f64,
}

/// 「明显热点」的绝对耗时门槛（毫秒）：整体运行时间低于此值的程序，
/// 各函数占比只是微秒级噪声，不值得报热点。
const HOTSPOT_THRESHOLD_MS: f64 = 50.0;

/// 程序是否跑得够久、值得报 CPU 热点（以最大 total_ms —— 通常是 入口帧 —— 为整体耗时）。
fn has_hotspot(hotspots: &[HotspotRow]) -> bool {
    hotspots.iter().map(|h| h.total_ms).fold(0.0f64, f64::max) >= HOTSPOT_THRESHOLD_MS
}

/// 内存活跃计数（从 `[qi-rc]` 行解析）。
#[derive(Clone, Copy)]
struct MemCounts {
    obj: i64,
    str_val: i64,
    closure: i64,
}

impl Cli {
    /// `qi doctor 程序.qi [--测CPU] [--查漏] [--火焰图 out.svg] [--folded out.folded] [--内存详情] [--超时 秒] [--json] [-- 参数...]`
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn doctor_file(
        &self,
        file: PathBuf,
        args: Vec<String>,
        mut cpu_prof: bool,
        mut leak_check: bool,
        flamegraph: Option<PathBuf>,
        folded: Option<PathBuf>,
        mem_detail: bool,
        timeout: Option<u64>,
        json: bool,
        config: crate::config::CompilerConfig,
    ) -> Result<(), CliError> {
        // 指定火焰图/folded 时自动启用 CPU 剖析；指定内存详情时自动启用查漏
        if flamegraph.is_some() || folded.is_some() {
            cpu_prof = true;
        }
        if mem_detail {
            leak_check = true;
        }
        // 默认（两个动态开关都没给）：做全面体检（CPU + 查漏都开）。
        if !cpu_prof && !leak_check {
            cpu_prof = true;
            leak_check = true;
        }

        // ━━ 静态段：解析模块集 → 环检测收集版 + 工程概况 ━━
        let compiler = crate::QiCompiler::with_config(config.clone());
        let programs = compiler.collect_programs(&file)?;
        let is_static = crate::codegen::inkwell_gen::static_analyze(&programs)
            .map_err(|e| CliError::Compilation(crate::CompilerError::Codegen(e)))?;

        // ━━ 动态段：编译（按需插桩）+ 运行，捕获 profiler / RC 报告 ━━
        let mut hotspots: Vec<HotspotRow> = Vec::new();
        let mut mem: Option<MemCounts> = None;
        let mut mem_prof_lines: Vec<String> = Vec::new();
        let mut dyn_err: Option<String> = None;

        if cpu_prof || leak_check {
            let old_prof = std::env::var("QI_PROF").ok();
            let old_mem = std::env::var("QI_MEM_PROF").ok();
            if cpu_prof {
                std::env::set_var("QI_PROF", "1");
            } else {
                std::env::remove_var("QI_PROF");
            }
            if mem_detail {
                std::env::set_var("QI_MEM_PROF", "1");
            } else {
                std::env::remove_var("QI_MEM_PROF");
            }
            let old_lint = std::env::var("QI_LINT").ok();
            std::env::set_var("QI_LINT", "0");

            let dyn_compiler = crate::QiCompiler::with_config(config.clone());
            let compiled = dyn_compiler.compile(file.clone());

            match old_prof {
                Some(v) => std::env::set_var("QI_PROF", v),
                None => std::env::remove_var("QI_PROF"),
            }
            match old_mem {
                Some(v) => std::env::set_var("QI_MEM_PROF", v),
                None => std::env::remove_var("QI_MEM_PROF"),
            }
            match old_lint {
                Some(v) => std::env::set_var("QI_LINT", v),
                None => std::env::remove_var("QI_LINT"),
            }

            match compiled {
                Ok(compile_res) => {
                    let mut sub_env: Vec<(String, String)> = Vec::new();
                    if cpu_prof {
                        sub_env.push(("QI_PROF".into(), "1".into()));
                    }
                    if leak_check {
                        sub_env.push(("QI_RC_REPORT".into(), "1".into()));
                    }
                    if mem_detail {
                        sub_env.push(("QI_MEM_PROF".into(), "1".into()));
                    }
                    if let Some(svg_path) = &flamegraph {
                        sub_env.push(("QI_PROF_SVG".into(), svg_path.display().to_string()));
                    }
                    if let Some(folded_path) = &folded {
                        sub_env.push(("QI_PROF_FOLDED".into(), folded_path.display().to_string()));
                    }

                    let env_refs: Vec<(&str, &str)> = sub_env
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    let run_fn =
                        run_and_capture(&compile_res.executable_path, &args, &env_refs, timeout);

                    // 清理编译中间产物 + 可执行文件
                    for obj in &compile_res.object_paths {
                        let _ = std::fs::remove_file(obj);
                    }
                    for ir in &compile_res.ir_paths {
                        let _ = std::fs::remove_file(ir);
                    }
                    let _ = std::fs::remove_file(&compile_res.executable_path);

                    match run_fn {
                        Ok(diag_out) => {
                            if cpu_prof {
                                hotspots = parse_prof_report(&diag_out);
                            }
                            if leak_check {
                                mem = parse_rc_report(&diag_out);
                                if mem_detail {
                                    mem_prof_lines = extract_mem_prof_section(&diag_out);
                                }
                            }
                        }
                        Err(e) => dyn_err = Some(e),
                    }
                }
                Err(e) => dyn_err = Some(format!("编译失败: {}", e)),
            }
        }

        // ━━ 呈现 ━━
        if json {
            print_json_report(
                &file,
                &is_static,
                &hotspots,
                mem,
                cpu_prof,
                leak_check,
                flamegraph.as_deref(),
                &dyn_err,
            );
        } else {
            print_text_report(
                &file,
                &is_static,
                &hotspots,
                mem,
                &mem_prof_lines,
                cpu_prof,
                leak_check,
                flamegraph.as_deref(),
                folded.as_deref(),
                timeout,
                &dyn_err,
            );
        }
        Ok(())
    }
}

/// 编译产物运行并捕获 stdout+stderr（合并成一段文本供解析）。
/// `超时`：Some(秒) 时到点发 SIGTERM（Unix）—— profiler 看门狗据此打报告并退出；
/// None 时阻塞到程序自然退出（适合会退出的普通程序）。
fn run_and_capture(
    exe: &std::path::Path,
    args: &[String],
    env: &[(&str, &str)],
    timeout: Option<u64>,
) -> Result<String, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let mut cmd = Command::new(exe);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }

    let mut child = cmd.spawn().map_err(|e| format!("无法启动程序: {}", e))?;

    // 先把管道取出，交给读线程 —— 防止长驻程序写满管道阻塞。
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(ref mut p) = out_pipe {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let err_handle = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(ref mut p) = err_pipe {
            let _ = p.read_to_string(&mut s);
        }
        s
    });

    if let Some(secs) = timeout {
        let cutoff = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if std::time::Instant::now() >= cutoff {
                        // 发 SIGTERM：profiler 看门狗收到后打报告 + exit(130)。
                        kill_child_process(&mut child);
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(e) => return Err(format!("等待程序失败: {}", e)),
            }
        }
    }

    let _ = child.wait();
    let mut merged = out_handle.join().unwrap_or_default();
    merged.push('\n');
    merged.push_str(&err_handle.join().unwrap_or_default());
    Ok(merged)
}

#[cfg(unix)]
fn kill_child_process(child: &mut std::process::Child) {
    // SIGTERM 让 profiler 看门狗优雅收尾（打报告）；给它一点时间后再兜底 kill。
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    let _ = child.kill();
}

#[cfg(not(unix))]
fn kill_child_process(child: &mut std::process::Child) {
    let _ = child.kill();
}

/// 从合并输出里抠 profiler 报告表，解析成热点行（兼容 5 列旧格式和 6 列带自身耗时格式）。
fn parse_prof_report(output: &str) -> Vec<HotspotRow> {
    let mut rows: Vec<HotspotRow> = Vec::new();
    let mut in_table = false;
    let mut has_self_col = false;
    for line in output.lines() {
        if line.contains("=== Qi Profiler") {
            in_table = true;
            continue;
        }
        if !in_table {
            continue;
        }
        if line.starts_with("=== (") {
            break;
        }
        if line.contains("占比%") {
            has_self_col = line.contains("自身(ms)");
            continue;
        }
        let toks: Vec<&str> = line.split_whitespace().collect();
        let n = toks.len();
        if has_self_col && n >= 6 {
            let ratio: f64 = toks[n - 1].trim_end_matches('%').parse().unwrap_or(0.0);
            let self_ms: f64 = toks[n - 3].parse().unwrap_or(0.0);
            let total_ms: f64 = toks[n - 4].parse().unwrap_or(0.0);
            let call_count = toks[n - 5].to_string();
            let nm = toks[..n - 5].join(" ");
            rows.push(HotspotRow {
                nm,
                call_count,
                total_ms,
                self_ms,
                ratio,
            });
        } else if n >= 5 {
            let ratio: f64 = toks[n - 1].trim_end_matches('%').parse().unwrap_or(0.0);
            let total_ms: f64 = toks[n - 3].parse().unwrap_or(0.0);
            let call_count = toks[n - 4].to_string();
            let nm = toks[..n - 4].join(" ");
            rows.push(HotspotRow {
                nm,
                call_count,
                total_ms,
                self_ms: total_ms,
                ratio,
            });
        }
    }
    rows
}

fn extract_mem_prof_section(output: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut in_sec = false;
    for line in output.lines() {
        if line.contains("=== Qi Memory Profiler") {
            in_sec = true;
            continue;
        }
        if !in_sec {
            continue;
        }
        if line.starts_with("=== (") {
            break;
        }
        lines.push(line.to_string());
    }
    lines
}

/// 从合并输出里找 `[qi-rc] 活跃对象=.. 活跃字符串=.. 活跃闭包=..`。
fn parse_rc_report(output: &str) -> Option<MemCounts> {
    for line in output.lines() {
        if !line.contains("[qi-rc]") {
            continue;
        }
        let taken = |key: &str| -> i64 {
            line.split_whitespace()
                .find_map(|t| t.strip_prefix(key))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0)
        };
        return Some(MemCounts {
            obj: taken("活跃对象="),
            str_val: taken("活跃字符串="),
            closure: taken("活跃闭包="),
        });
    }
    None
}

// ─────────────────────────── 文本报告 ───────────────────────────

const SEPARATOR: &str = "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━";

#[allow(clippy::too_many_arguments)]
fn print_text_report(
    file: &std::path::Path,
    is_static: &crate::codegen::inkwell_gen::StaticDiag,
    hotspots: &[HotspotRow],
    mem: Option<MemCounts>,
    mem_prof_lines: &[String],
    cpu_prof: bool,
    leak_check: bool,
    flamegraph: Option<&std::path::Path>,
    folded: Option<&std::path::Path>,
    timeout: Option<u64>,
    dyn_err: &Option<String>,
) {
    println!("{}", SEPARATOR);
    println!("  Qi Doctor · 工程诊断报告");
    println!("  文件: {}", file.display());
    println!("{}", SEPARATOR);

    // ── 静态拓扑 ──
    println!("\n━━ 静态拓扑 ━━");
    println!(
        "  工程概况: 结构体 {} · 枚举 {} · 函数 {} · 外部函数 {} · 导出函数 {}",
        is_static.struct_count,
        is_static.enum_count,
        is_static.fn_count,
        is_static.extern_fn_count,
        is_static.export_fn_count
    );
    if is_static.cycles.is_empty() {
        println!("  内存拓扑: ✓ 无循环引用");
    } else {
        println!(
            "  内存拓扑: ⚠ 发现 {} 个潜在引用环（纯 ARC 无环收集器 → 永久泄漏风险）",
            is_static.cycles.len()
        );
        for (i, cycle) in is_static.cycles.iter().enumerate() {
            println!("    {}. {}", i + 1, cycle);
        }
        println!("    提示: 把环上一条边改用 `弱` 引用或整数 id 间接引用以打破环。");
    }
    if is_static.closure_cycles.is_empty() {
        println!("  闭包环: ✓ 无闭包自引用环");
    } else {
        println!(
            "  闭包环: ⚠ 发现 {} 个闭包自引用环（字段持有闭包 + 闭包强捕获持有者 → 永久泄漏）",
            is_static.closure_cycles.len()
        );
        for (i, cycle) in is_static.closure_cycles.iter().enumerate() {
            println!("    {}. {}", i + 1, cycle);
        }
        println!("    提示: 把闭包写成 `闭包 [弱 持有者] (…) {{ … }}` 弱捕获以打破环。");
    }

    // ── CPU 热点 ──
    if cpu_prof {
        println!("\n━━ CPU 热点 ━━");
        if let Some(e) = dyn_err {
            println!("  ✗ 未能采集: {}", e);
        } else if hotspots.is_empty() {
            println!("  ✓ 无明显热点（程序过快或未产生可归因的函数调用）");
        } else if !has_hotspot(hotspots) {
            let whole = hotspots.iter().map(|h| h.total_ms).fold(0.0f64, f64::max);
            println!(
                "  ✓ 无明显热点（整体耗时 {:.1}ms < {:.0}ms 门槛，占比皆为微秒级噪声）",
                whole, HOTSPOT_THRESHOLD_MS
            );
        } else {
            println!(
                "  {:<22} {:>10} {:>11} {:>11} {:>8}",
                "函数", "调用次数", "总耗时(ms)", "自身(ms)", "占比%"
            );
            // 优先按自身耗时（self_ms）降序展示真实热点叶子函数，避免整张表被顶层包装帧霸占
            let mut by_self: Vec<&HotspotRow> = hotspots.iter().collect();
            let has_self_signal = by_self.iter().any(|h| h.self_ms > 0.0);
            if has_self_signal {
                by_self.sort_by(|a, b| {
                    b.self_ms
                        .partial_cmp(&a.self_ms)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| {
                            b.total_ms
                                .partial_cmp(&a.total_ms)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        })
                });
            }
            for h in by_self.iter().take(10) {
                println!(
                    "  {:<22} {:>10} {:>11.3} {:>11.3} {:>7.1}%",
                    h.nm, h.call_count, h.total_ms, h.self_ms, h.ratio
                );
            }
            println!("  (按自身耗时降序；总耗时含子调用，自身耗时已扣除子调用)");
        }
        if let Some(p) = flamegraph {
            println!("  🔥 火焰图 SVG: {}", p.display());
        }
        if let Some(p) = folded {
            println!("  📄 Folded 调用栈: {}", p.display());
        }
    }

    // ── 内存 ──
    if leak_check {
        println!("\n━━ 内存 ━━");
        match mem {
            None => {
                if let Some(e) = dyn_err {
                    println!("  ✗ 未能采集: {}", e);
                } else {
                    println!("  ? 未捕获到 RC 报告（程序可能未退出或无 RC 分配）");
                }
            }
            Some(m) => {
                let leaked = m.obj > 0 || m.str_val > 0 || m.closure > 0;
                if leaked {
                    println!(
                        "  ⚠ 退出时活跃: 对象 {} · 字符串 {} · 闭包 {}（>0 提示可能泄漏）",
                        m.obj, m.str_val, m.closure
                    );
                    if !is_static.cycles.is_empty() && m.obj > 0 {
                        println!(
                            "    联动: 活跃对象未归零，很可能来自上面的 {} 个引用环 —— 优先排查环上类型。",
                            is_static.cycles.len()
                        );
                    }
                } else {
                    println!("  ✓ 退出时活跃对象 0 · 字符串 0 · 闭包 0（无明显泄漏）");
                }
            }
        }
        if !mem_prof_lines.is_empty() {
            println!("\n  [按类型内存详情]");
            for ln in mem_prof_lines.iter().take(18) {
                println!("  {}", ln);
            }
        }
    }

    // ── 诊断结论 ──
    println!("\n━━ 诊断结论 ━━");
    println!(
        "  {}",
        build_verdict(is_static, hotspots, mem, cpu_prof, leak_check)
    );
    if let Some(secs) = timeout {
        println!("  (动态段用了 {} 秒超时采样)", secs);
    }
    println!("{}", SEPARATOR);
}

/// 结论用的「顶级热点」：跳过 入口/main/测试框架包装帧，
/// 优先按自身耗时（self_ms）选出真正消耗 CPU 的叶子热点函数；
/// 若未采集到 self_ms（兼容旧格式），退回按总耗时选第一名。
fn top_hotspot(hotspots: &[HotspotRow]) -> Option<&HotspotRow> {
    let is_wrapper =
        |nm: &str| nm == "入口" || nm == "main" || nm == "运行用例" || nm.starts_with("__closure_");
    let candidates: Vec<&HotspotRow> = hotspots.iter().filter(|h| !is_wrapper(&h.nm)).collect();
    if candidates.is_empty() {
        return hotspots.first();
    }
    if candidates.iter().any(|h| h.self_ms > 0.0) {
        candidates.into_iter().max_by(|a, b| {
            a.self_ms
                .partial_cmp(&b.self_ms)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    } else {
        candidates.into_iter().next()
    }
}

/// 一句话总评。
fn build_verdict(
    is_static: &crate::codegen::inkwell_gen::StaticDiag,
    hotspots: &[HotspotRow],
    mem: Option<MemCounts>,
    cpu_prof: bool,
    leak_check: bool,
) -> String {
    let mut piece: Vec<String> = Vec::new();

    if is_static.cycles.is_empty() && is_static.closure_cycles.is_empty() {
        piece.push("内存拓扑健康（无引用环）".to_string());
    } else {
        let sum_val = is_static.cycles.len() + is_static.closure_cycles.len();
        piece.push(format!("发现 {} 个引用环需打破", sum_val));
    }

    if cpu_prof {
        // 结论里的「热点」跳过 入口/main 包装 —— 它 wall-inclusive 恒 100%（含所有子调用），
        // 真正有意义的热点是它下面占比最高的那个用户函数。程序太快则无热点可言。
        if !hotspots.is_empty() && !has_hotspot(hotspots) {
            piece.push("无明显热点".to_string());
        } else if let Some(top) = top_hotspot(hotspots) {
            piece.push(format!("热点集中在 {}（{:.1}%）", top.nm, top.ratio));
        }
    }

    if leak_check {
        if let Some(m) = mem {
            if m.obj > 0 || m.str_val > 0 || m.closure > 0 {
                piece.push(format!("退出仍有 {} 个活跃对象", m.obj));
            } else {
                piece.push("退出无泄漏".to_string());
            }
        }
    }

    let has_issue = !is_static.cycles.is_empty()
        || !is_static.closure_cycles.is_empty()
        || mem
            .map(|m| m.obj > 0 || m.str_val > 0 || m.closure > 0)
            .unwrap_or(false);
    let prefix = if has_issue {
        "需要关注："
    } else {
        "✓ 整体健康："
    };

    if piece.is_empty() {
        format!("{}未采集到诊断信号。", prefix)
    } else {
        let mut suggestion = String::new();
        if !is_static.closure_cycles.is_empty() {
            suggestion = "；建议用 `弱` 捕获打破闭包环".to_string();
        } else if !is_static.cycles.is_empty() {
            suggestion = "；建议优先用 id 间接引用打破环".to_string();
        } else if cpu_prof && has_hotspot(hotspots) {
            if let Some(top) = top_hotspot(hotspots) {
                if top.ratio > 60.0 {
                    suggestion = format!("；建议优化 {} 降低热点占比", top.nm);
                }
            }
        }
        format!("{}{}{}。", prefix, piece.join("，"), suggestion)
    }
}

// ─────────────────────────── JSON 报告 ───────────────────────────

#[allow(clippy::too_many_arguments)]
fn print_json_report(
    file: &std::path::Path,
    is_static: &crate::codegen::inkwell_gen::StaticDiag,
    hotspots: &[HotspotRow],
    mem: Option<MemCounts>,
    cpu_prof: bool,
    leak_check: bool,
    flamegraph: Option<&std::path::Path>,
    dyn_err: &Option<String>,
) {
    // 手写 JSON（避免引入 serde 到本命令；字段值均为已知形状，做最小转义）。
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!(
        "  \"file\": \"{}\",\n",
        esc(&file.display().to_string())
    ));

    // 静态
    out.push_str("  \"static\": {\n");
    out.push_str(&format!("    \"structs\": {},\n", is_static.struct_count));
    out.push_str(&format!("    \"enums\": {},\n", is_static.enum_count));
    out.push_str(&format!("    \"functions\": {},\n", is_static.fn_count));
    out.push_str(&format!(
        "    \"externs\": {},\n",
        is_static.extern_fn_count
    ));
    out.push_str(&format!(
        "    \"exports\": {},\n",
        is_static.export_fn_count
    ));
    let cycle = is_static
        .cycles
        .iter()
        .map(|c| format!("\"{}\"", esc(c)))
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!("    \"cycles\": [{}],\n", cycle));
    let closure_cycle = is_static
        .closure_cycles
        .iter()
        .map(|c| format!("\"{}\"", esc(c)))
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!("    \"closure_cycles\": [{}]\n", closure_cycle));
    out.push_str("  },\n");

    // CPU
    if cpu_prof {
        let rows = hotspots
            .iter()
            .take(8)
            .map(|h| {
                format!(
                    "{{\"name\": \"{}\", \"calls\": \"{}\", \"total_ms\": {:.3}, \"self_ms\": {:.3}, \"pct\": {:.1}}}",
                    esc(&h.nm),
                    esc(&h.call_count),
                    h.total_ms,
                    h.self_ms,
                    h.ratio
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("  \"cpu\": [{}],\n", rows));
        if let Some(p) = flamegraph {
            out.push_str(&format!(
                "  \"flamegraph_svg\": \"{}\",\n",
                esc(&p.display().to_string())
            ));
        }
    }

    // 内存
    if leak_check {
        match mem {
            Some(m) => out.push_str(&format!(
                "  \"memory\": {{\"objects\": {}, \"strings\": {}, \"closures\": {}}},\n",
                m.obj, m.str_val, m.closure
            )),
            None => out.push_str("  \"memory\": null,\n"),
        }
    }

    match dyn_err {
        Some(e) => out.push_str(&format!("  \"dynamic_error\": \"{}\",\n", esc(e))),
        None => out.push_str("  \"dynamic_error\": null,\n"),
    }

    out.push_str(&format!(
        "  \"summary\": \"{}\"\n",
        esc(&build_verdict(
            is_static, hotspots, mem, cpu_prof, leak_check
        ))
    ));
    out.push('}');
    println!("{}", out);
}
