//! Timeline recorder: CPU, memory and counters over time, plus the function spans reported
//! by the profiler.
//!
//! - `QI_TRACE=out.json` records the whole run and writes Chrome Trace Event JSON at exit
//!   (opens in Perfetto). Function spans need a build with `QI_PROF=1`; the rest does not.
//! - `QI_TRACE_INTERVAL=ms` sets the sampling interval (default 10).
//! - The `/debug/qi` server keeps the last few minutes for its charts.

use std::collections::{HashMap, VecDeque};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const DEFAULT_INTERVAL: Duration = Duration::from_millis(10);
const LIVE_INTERVAL: Duration = Duration::from_secs(1);
/// Points kept for the live charts.
const LIVE_SAMPLES: usize = 300;
/// A recording that reaches this many samples drops every other one and samples half as often.
const MAX_SAMPLES: usize = 20_000;
/// A recording that reaches this many spans drops the shortest ones.
const MAX_SPANS: usize = 200_000;

#[derive(Clone, Copy, Default)]
struct Sample {
    at_us: u64,
    cpu_percent: f64,
    rss_bytes: i64,
    objects: i64,
    strings: i64,
    goroutines: i64,
    threads: i64,
}

/// One finished call. `name` is an immortal C string owned by the generated program.
#[derive(Clone, Copy)]
pub(crate) struct Span {
    pub name: usize,
    pub start_ns: u64,
    pub dur_ns: u64,
}

/// The kernel adds up CPU time in steps of a few milliseconds, so the load is averaged over
/// a stretch well above that.
const CPU_WINDOW: Duration = Duration::from_millis(100);

struct Recorder {
    /// Where to write the recording; `None` when only the live charts are wanted.
    output: Option<PathBuf>,
    interval: Duration,
    samples: VecDeque<Sample>,
    /// Earlier (time, CPU time used) readings, back to the start of [`CPU_WINDOW`].
    cpu_readings: VecDeque<(Instant, i64)>,
    /// (thread id, span)
    spans: Vec<(u64, Span)>,
    threads: HashMap<u64, String>,
    dropped_spans: u64,
}

static STARTED: AtomicBool = AtomicBool::new(false);
static SPANS_ON: AtomicBool = AtomicBool::new(false);
static MIN_SPAN_NS: AtomicU64 = AtomicU64::new(0);

/// The zero point of every timestamp, shared with the profiler.
pub(crate) fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

fn recorder() -> MutexGuard<'static, Recorder> {
    static RECORDER: OnceLock<Mutex<Recorder>> = OnceLock::new();
    RECORDER
        .get_or_init(|| {
            Mutex::new(Recorder {
                output: None,
                interval: LIVE_INTERVAL,
                samples: VecDeque::new(),
                cpu_readings: VecDeque::new(),
                spans: Vec::new(),
                threads: HashMap::new(),
                dropped_spans: 0,
            })
        })
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

impl Recorder {
    fn sample(&mut self) {
        let now = Instant::now();
        let cpu_us = super::process_stats_ffi::process_cpu_us();
        while self
            .cpu_readings
            .get(1)
            .is_some_and(|r| now.duration_since(r.0) >= CPU_WINDOW)
        {
            self.cpu_readings.pop_front();
        }
        let cpu_percent = self.cpu_readings.front().map_or(0.0, |(at, used)| {
            let wall_us = now.duration_since(*at).as_micros() as f64;
            // Too short a stretch says nothing about the load: repeat the last reading.
            if wall_us < 1_000.0 {
                self.samples.back().map_or(0.0, |s| s.cpu_percent)
            } else {
                (cpu_us - used).max(0) as f64 / wall_us * 100.0
            }
        });
        self.cpu_readings.push_back((now, cpu_us));
        let (objects, strings, _) = super::rc_obj::rc_live_counts();
        self.samples.push_back(Sample {
            at_us: now.duration_since(epoch()).as_micros() as u64,
            cpu_percent: (cpu_percent * 10.0).round() / 10.0,
            rss_bytes: super::process_stats_ffi::qi_proc_rss_bytes(),
            objects,
            strings,
            goroutines: crate::async_runtime::ffi::live_goroutine_count(),
            threads: super::process_stats_ffi::qi_proc_thread_count(),
        });
        if self.output.is_none() {
            while self.samples.len() > LIVE_SAMPLES {
                self.samples.pop_front();
            }
        } else if self.samples.len() >= MAX_SAMPLES {
            let mut keep = false;
            self.samples.retain(|_| {
                keep = !keep;
                keep
            });
            self.interval *= 2;
        }
    }

    fn add_spans(&mut self, thread: u64, spans: &mut Vec<Span>) {
        self.threads.entry(thread).or_insert_with(|| {
            let current = std::thread::current();
            current.name().unwrap_or("worker").to_string()
        });
        self.spans.extend(spans.drain(..).map(|s| (thread, s)));
        while self.spans.len() > MAX_SPANS {
            let min = (MIN_SPAN_NS.load(Ordering::Relaxed) * 2).max(1_000);
            MIN_SPAN_NS.store(min, Ordering::Relaxed);
            let before = self.spans.len();
            self.spans.retain(|(_, s)| s.dur_ns >= min);
            self.dropped_spans += (before - self.spans.len()) as u64;
        }
    }

    fn write(&self, out: impl Write) -> std::io::Result<()> {
        let mut out = BufWriter::new(out);
        let pid = std::process::id();
        write!(out, "{{\"displayTimeUnit\":\"ms\",\"droppedSpans\":")?;
        write!(out, "{},\"traceEvents\":[", self.dropped_spans)?;
        let program = std::env::args_os()
            .next()
            .and_then(|p| PathBuf::from(p).file_name().map(|n| n.to_os_string()))
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "qi".into());
        write!(
            out,
            "{}",
            serde_json::json!({"ph": "M", "name": "process_name", "pid": pid, "args": {"name": program}})
        )?;
        for (tid, name) in &self.threads {
            write!(
                out,
                ",\n{}",
                serde_json::json!({"ph": "M", "name": "thread_name", "pid": pid, "tid": tid, "args": {"name": name}})
            )?;
        }
        for s in &self.samples {
            let ts = s.at_us;
            for (name, args) in [
                ("CPU", format!("{{\"%\":{}}}", s.cpu_percent)),
                (
                    "内存",
                    format!("{{\"MB\":{:.3}}}", s.rss_bytes as f64 / 1_048_576.0),
                ),
                (
                    "堆",
                    format!("{{\"对象\":{},\"字符串\":{}}}", s.objects, s.strings),
                ),
                ("协程", format!("{{\"协程\":{}}}", s.goroutines)),
                ("线程", format!("{{\"线程\":{}}}", s.threads)),
            ] {
                write!(
                    out,
                    ",\n{{\"ph\":\"C\",\"name\":\"{name}\",\"pid\":{pid},\"ts\":{ts},\"args\":{args}}}"
                )?;
            }
        }
        let mut names: HashMap<usize, String> = HashMap::new();
        for (tid, s) in &self.spans {
            let name = names.entry(s.name).or_insert_with(|| {
                let name = unsafe { super::profiler::ptr_to_name(s.name) };
                serde_json::Value::String(name).to_string()
            });
            write!(
                out,
                ",\n{{\"ph\":\"X\",\"cat\":\"qi\",\"name\":{name},\"pid\":{pid},\"tid\":{tid},\"ts\":{:.3},\"dur\":{:.3}}}",
                s.start_ns as f64 / 1_000.0,
                s.dur_ns as f64 / 1_000.0
            )?;
        }
        write!(out, "]}}")?;
        out.flush()
    }
}

/// Samples in a background thread until the process exits.
fn start_sampler() {
    epoch();
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    super::rc_obj::enable_rc_counts_runtime();
    recorder().sample();
    let _ = std::thread::Builder::new()
        .name("qi-trace".into())
        .spawn(|| loop {
            let interval = recorder().interval;
            std::thread::sleep(interval);
            recorder().sample();
        });
}

/// Keeps recent samples for the live charts.
pub(crate) fn start_live() {
    start_sampler();
}

/// Starts recording if `QI_TRACE` (or the older `QI_PROF_TRACE`) names a file.
pub(crate) fn init_from_env() {
    let Some(output) = ["QI_TRACE", "QI_PROF_TRACE"]
        .iter()
        .find_map(|key| std::env::var_os(key).filter(|v| !v.is_empty()))
    else {
        return;
    };
    let interval = std::env::var("QI_TRACE_INTERVAL")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_INTERVAL);
    {
        let mut r = recorder();
        r.output = Some(PathBuf::from(output));
        r.interval = interval;
    }
    SPANS_ON.store(true, Ordering::Relaxed);
    start_sampler();
    super::profiler::maybe_register_report();
}

/// Whether a call that took `dur_ns` should be kept for the recording.
#[inline(always)]
pub(crate) fn wants_span(dur_ns: u64) -> bool {
    SPANS_ON.load(Ordering::Relaxed) && dur_ns >= MIN_SPAN_NS.load(Ordering::Relaxed)
}

/// Hands over the finished calls of the current thread.
pub(crate) fn add_spans(spans: &mut Vec<Span>) {
    if spans.is_empty() {
        return;
    }
    static NEXT: AtomicU64 = AtomicU64::new(1);
    thread_local!(static THREAD: u64 = NEXT.fetch_add(1, Ordering::Relaxed));
    // The thread-local is gone when called while the thread shuts down.
    let thread = THREAD.try_with(|t| *t).unwrap_or(0);
    recorder().add_spans(thread, spans);
}

/// Writes the recording, if one was requested.
pub(crate) fn finish() {
    let mut r = recorder();
    let Some(path) = r.output.clone() else {
        return;
    };
    r.sample();
    match std::fs::File::create(&path).and_then(|f| r.write(f)) {
        Ok(()) => eprintln!("[qi-trace] {}", path.display()),
        Err(e) => eprintln!("[qi-trace] {}: {}", path.display(), e),
    }
}

/// Recent samples, one array per series, for `/debug/qi/history`.
pub(crate) fn history_json() -> String {
    let r = recorder();
    let skip = r.samples.len().saturating_sub(LIVE_SAMPLES);
    let recent: Vec<&Sample> = r.samples.iter().skip(skip).collect();
    let column = |f: fn(&Sample) -> f64| recent.iter().map(|s| f(s)).collect::<Vec<_>>();
    serde_json::json!({
        "at_ms": column(|s| (s.at_us / 1_000) as f64),
        "cpu_percent": column(|s| s.cpu_percent),
        "rss_bytes": column(|s| s.rss_bytes as f64),
        "live_objects": column(|s| s.objects as f64),
        "live_strings": column(|s| s.strings as f64),
        "goroutines": column(|s| s.goroutines as f64),
        "threads": column(|s| s.threads as f64),
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty(output: Option<PathBuf>) -> Recorder {
        Recorder {
            output,
            interval: DEFAULT_INTERVAL,
            samples: VecDeque::new(),
            cpu_readings: VecDeque::new(),
            spans: Vec::new(),
            threads: HashMap::new(),
            dropped_spans: 0,
        }
    }

    #[test]
    fn writes_counters_and_spans_as_valid_json() {
        let name = std::ffi::CString::new("函数\"甲\"").unwrap();
        let mut r = empty(Some("x".into()));
        r.sample();
        r.sample();
        r.add_spans(
            3,
            &mut vec![Span {
                name: name.as_ptr() as usize,
                start_ns: 1_500,
                dur_ns: 2_000,
            }],
        );
        let mut out = Vec::new();
        r.write(&mut out).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out).expect("valid JSON");
        let events = v["traceEvents"].as_array().unwrap();
        let of = |ph: &str| events.iter().filter(|e| e["ph"] == ph).count();
        assert_eq!(of("C"), 10, "five counters per sample");
        let span = events.iter().find(|e| e["ph"] == "X").unwrap();
        assert_eq!(span["name"], "函数\"甲\"");
        assert_eq!(
            (span["ts"].as_f64(), span["dur"].as_f64()),
            (Some(1.5), Some(2.0))
        );
        assert_eq!(span["tid"], 3);
    }

    #[test]
    fn long_recordings_thin_out_and_live_ones_slide() {
        let mut r = empty(Some("x".into()));
        r.samples = (0..MAX_SAMPLES as u64 - 1)
            .map(|i| Sample {
                at_us: i,
                ..Sample::default()
            })
            .collect();
        r.sample();
        assert_eq!(r.samples.len(), MAX_SAMPLES / 2);
        assert_eq!(r.samples[0].at_us, 0, "the start is kept");
        assert_eq!(r.interval, DEFAULT_INTERVAL * 2);

        let mut live = empty(None);
        for _ in 0..LIVE_SAMPLES + 5 {
            live.sample();
        }
        assert_eq!(live.samples.len(), LIVE_SAMPLES);
    }
}
