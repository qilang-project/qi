//! `qi trace`: runs a program while recording CPU, memory and function calls over time.
//!
//! The recording itself is made by the runtime (`qi-runtime/src/stdlib/trace.rs`); this
//! command builds with profiling, runs, and summarises the file it gets back.

use super::commands::CliError;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SPARK_WIDTH: usize = 40;

pub struct TraceOptions {
    pub output: Option<PathBuf>,
    pub interval_ms: u64,
    pub timeout: Option<u64>,
    pub json: bool,
}

fn error(message: impl Into<String>) -> CliError {
    CliError::Compilation(crate::CompilerError::Codegen(message.into()))
}

/// One bar per value, scaled from zero to `max`; long series are reduced to bucket peaks.
pub fn sparkline(values: &[f64], width: usize) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let width = width.min(values.len());
    let max = values.iter().copied().fold(0.0, f64::max);
    (0..width)
        .map(|i| {
            let bucket = &values[i * values.len() / width..(i + 1) * values.len() / width];
            let peak = bucket.iter().copied().fold(0.0, f64::max);
            let level = if max > 0.0 { peak / max * 7.0 } else { 0.0 };
            BARS[level.round() as usize]
        })
        .collect()
}

#[derive(Default)]
struct FunctionTime {
    calls: u64,
    total_us: f64,
    self_us: f64,
}

struct Summary {
    seconds: f64,
    cpu_percent: Vec<f64>,
    memory_mb: Vec<f64>,
    objects: Vec<f64>,
    functions: Vec<(String, FunctionTime)>,
    dropped_spans: u64,
}

fn summarise(trace: &Value) -> Summary {
    let empty = Vec::new();
    let events = trace["traceEvents"].as_array().unwrap_or(&empty);
    let series = |name: &str, key: &str| -> Vec<f64> {
        events
            .iter()
            .filter(|e| e["ph"] == "C" && e["name"] == name)
            .filter_map(|e| e["args"][key].as_f64())
            .collect()
    };
    let end = events
        .iter()
        .filter_map(|e| Some(e["ts"].as_f64()? + e["dur"].as_f64().unwrap_or(0.0)))
        .fold(0.0, f64::max);

    // Calls on one thread nest, so walking them by start time finds each one's caller.
    let mut spans: Vec<(u64, f64, f64, &str)> = events
        .iter()
        .filter(|e| e["ph"] == "X")
        .filter_map(|e| {
            Some((
                e["tid"].as_u64()?,
                e["ts"].as_f64()?,
                e["dur"].as_f64()?,
                e["name"].as_str()?,
            ))
        })
        .collect();
    spans.sort_by(|a, b| {
        (a.0.cmp(&b.0))
            .then(a.1.total_cmp(&b.1))
            .then(b.2.total_cmp(&a.2))
    });
    let mut functions: BTreeMap<&str, FunctionTime> = BTreeMap::new();
    let mut open: Vec<(u64, f64, &str)> = Vec::new();
    for (thread, start, dur, name) in spans {
        while open.last().is_some_and(|o| o.0 != thread || o.1 <= start) {
            open.pop();
        }
        if let Some((_, _, caller)) = open.last() {
            functions.entry(caller).or_default().self_us -= dur;
        }
        let recursive = open.iter().any(|o| o.2 == name);
        let f = functions.entry(name).or_default();
        f.calls += 1;
        f.self_us += dur;
        if !recursive {
            f.total_us += dur;
        }
        open.push((thread, start + dur, name));
    }
    let mut functions: Vec<(String, FunctionTime)> = functions
        .into_iter()
        .map(|(name, f)| (name.to_string(), f))
        .collect();
    functions.sort_by(|a, b| b.1.self_us.total_cmp(&a.1.self_us));

    Summary {
        seconds: end / 1e6,
        cpu_percent: series("CPU", "%"),
        memory_mb: series("内存", "MB"),
        objects: series("堆", "对象"),
        functions,
        dropped_spans: trace["droppedSpans"].as_u64().unwrap_or(0),
    }
}

fn peak(values: &[f64]) -> f64 {
    values.iter().copied().fold(0.0, f64::max)
}

fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len().max(1) as f64
}

fn print_summary(s: &Summary, path: &Path) {
    println!();
    println!("时长  {:.2}s", s.seconds);
    println!(
        "CPU   平均 {:.0}%  峰值 {:.0}%  {}",
        mean(&s.cpu_percent),
        peak(&s.cpu_percent),
        sparkline(&s.cpu_percent, SPARK_WIDTH)
    );
    println!(
        "内存  峰值 {:.1} MB  结束 {:.1} MB  {}",
        peak(&s.memory_mb),
        s.memory_mb.last().copied().unwrap_or(0.0),
        sparkline(&s.memory_mb, SPARK_WIDTH)
    );
    println!(
        "对象  峰值 {:.0}  结束 {:.0}  {}",
        peak(&s.objects),
        s.objects.last().copied().unwrap_or(0.0),
        sparkline(&s.objects, SPARK_WIDTH)
    );
    if !s.functions.is_empty() {
        println!("\n{:>10} {:>10} {:>10}  函数", "自身 ms", "总计 ms", "次数");
        for (name, f) in s.functions.iter().take(10) {
            println!(
                "{:>10.1} {:>10.1} {:>10}  {name}",
                f.self_us.max(0.0) / 1e3,
                f.total_us / 1e3,
                f.calls
            );
        }
        if s.dropped_spans > 0 {
            println!("省略 {} 次短调用", s.dropped_spans);
        }
    }
    println!("\n{}", path.display());
}

fn summary_json(s: &Summary, path: &Path) -> Value {
    let functions: Vec<Value> = s
        .functions
        .iter()
        .take(20)
        .map(|(name, f)| {
            serde_json::json!({
                "name": name,
                "calls": f.calls,
                "total_ms": f.total_us / 1e3,
                "self_ms": f.self_us.max(0.0) / 1e3,
            })
        })
        .collect();
    serde_json::json!({
        "trace": path.display().to_string(),
        "seconds": s.seconds,
        "cpu_percent": {"mean": mean(&s.cpu_percent), "peak": peak(&s.cpu_percent)},
        "memory_mb": {"peak": peak(&s.memory_mb), "end": s.memory_mb.last()},
        "live_objects": {"peak": peak(&s.objects), "end": s.objects.last()},
        "functions": functions,
        "dropped_spans": s.dropped_spans,
    })
}

/// Runs the program to its end. Ctrl-C and the timeout stop only the program, which then
/// still writes its recording.
fn run(mut cmd: std::process::Command, timeout: Option<u64>) -> Result<(), CliError> {
    let mut child = cmd.spawn().map_err(CliError::Io)?;
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_IGN);
    }
    let deadline = timeout.map(|s| Instant::now() + Duration::from_secs(s));
    let mut asked_to_stop = false;
    while child.try_wait().map_err(CliError::Io)?.is_none() {
        if let Some(deadline) = deadline {
            if !asked_to_stop && Instant::now() >= deadline {
                asked_to_stop = true;
                #[cfg(unix)]
                unsafe {
                    libc::kill(child.id() as i32, libc::SIGTERM);
                }
                #[cfg(not(unix))]
                child.kill().map_err(CliError::Io)?;
            } else if Instant::now() >= deadline + Duration::from_secs(10) {
                child.kill().map_err(CliError::Io)?;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

pub fn run_trace(
    file: PathBuf,
    args: Vec<String>,
    options: TraceOptions,
    config: crate::config::CompilerConfig,
) -> Result<(), CliError> {
    let output = options.output.unwrap_or_else(|| {
        let stem = file.file_stem().unwrap_or_default().to_string_lossy();
        PathBuf::from(format!("{stem}.trace.json"))
    });
    let output = std::path::absolute(output).map_err(CliError::Io)?;

    let before = std::env::var_os("QI_PROF");
    std::env::set_var("QI_PROF", "1");
    let compiled = crate::QiCompiler::with_config(config).compile(file);
    match before {
        Some(v) => std::env::set_var("QI_PROF", v),
        None => std::env::remove_var("QI_PROF"),
    }
    let compiled = compiled?;

    // A recording left by an earlier run must not pass for this one.
    match std::fs::remove_file(&output) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(CliError::Io(e)),
        _ => {}
    }
    let mut cmd = std::process::Command::new(&compiled.executable_path);
    cmd.args(&args)
        .env("QI_TRACE", &output)
        .env("QI_TRACE_INTERVAL", options.interval_ms.max(1).to_string())
        // The summary below replaces the profiler's own table.
        .env("QI_PROF", "0");
    if options.json {
        cmd.stdout(std::process::Stdio::null());
    }
    let ran = run(cmd, options.timeout);
    for path in compiled
        .object_paths
        .iter()
        .chain(&compiled.ir_paths)
        .chain([&compiled.executable_path])
    {
        let _ = std::fs::remove_file(path);
    }
    ran?;

    let text = std::fs::read_to_string(&output).map_err(|_| error("程序没有留下记录"))?;
    let trace: Value = serde_json::from_str(&text).map_err(|e| error(format!("记录损坏: {e}")))?;
    let summary = summarise(&trace);
    if options.json {
        println!("{:#}", summary_json(&summary, &output));
    } else {
        print_summary(&summary, &output);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparkline_scales_and_keeps_peaks() {
        assert_eq!(sparkline(&[0.0, 1.0], 10), "▁█");
        assert_eq!(sparkline(&[], 10), "");
        assert_eq!(sparkline(&[0.0, 0.0], 10), "▁▁");
        let mut long = vec![0.0; 100];
        long[42] = 5.0;
        assert_eq!(sparkline(&long, 10), "▁▁▁▁█▁▁▁▁▁");
    }

    #[test]
    fn summary_splits_self_time_between_callers_and_callees() {
        let span = |tid: u64, name: &str, ts: f64, dur: f64| serde_json::json!({"ph": "X", "tid": tid, "name": name, "ts": ts, "dur": dur});
        let s = summarise(&serde_json::json!({"droppedSpans": 2, "traceEvents": [
            span(1, "乙", 10.0, 30.0),
            span(1, "甲", 0.0, 100.0),
            span(1, "乙", 50.0, 20.0),
            span(1, "丙", 100.0, 5.0),
            span(2, "丙", 20.0, 5.0),
            {"ph": "C", "name": "CPU", "ts": 200.0, "args": {"%": 50.0}},
        ]}));
        let of = |name: &str| {
            let f = &s.functions.iter().find(|(n, _)| n == name).unwrap().1;
            (f.calls, f.total_us, f.self_us)
        };
        assert_eq!(of("甲"), (1, 100.0, 50.0));
        assert_eq!(of("乙"), (2, 50.0, 50.0));
        assert_eq!(of("丙"), (2, 10.0, 10.0));
        assert_eq!((s.seconds, s.dropped_spans), (0.0002, 2));
        assert_eq!(s.cpu_percent, [50.0]);
    }
}
