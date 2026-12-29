//! qi 写的标准库模块 vs 原 Rust FFI 实现：同一份源码跑两遍，输出必须逐字节一致。
//!
//! 为什么要这样测，而不是逐个函数写断言：
//!
//! 标准库是一个一个模块搬过去的，每搬一个，都有一份现成的、在生产里跑了很久的
//! Rust 实现摆在旁边当参考答案。放着不用而去手写期望值，等于把「qi 版对不对」
//! 换成「我对日历规则记得对不对」—— 后者才是真正容易错的地方（ISO 周数、
//! 1970 前的负时间戳向下取整、400 年闰年例外，每一条都能悄悄写反）。
//!
//! 分发是**按函数**判定的（见 codegen 的 尝试标准库调用），所以语料里只放
//! qi 那边真正实现了的函数；没实现的照常走 FFI，两遍跑的是同一份代码，
//! 比了也没意义。
//!
//! 故意不一致的函数不进语料，单独在 时间_加月加年_改的是错行为 里钉住。

use std::path::{Path, PathBuf};
use std::process::Command;

fn qi_binary() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    [
        manifest.join("target/release/qi"),
        manifest.join("target/debug/qi"),
        manifest.join("../target/release/qi"),
        manifest.join("../target/debug/qi"),
    ]
    .into_iter()
    .find(|p| p.exists())
    .expect("找不到 qi 二进制（先 cargo build --release）")
}

fn runtime_ready() -> bool {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    [
        manifest.join("qi-runtime/target/release/libqi_runtime.a"),
        manifest.join("qi-runtime/target/debug/libqi_runtime.a"),
        manifest.join("../qi-runtime/target/release/libqi_runtime.a"),
        manifest.join("../qi-runtime/target/debug/libqi_runtime.a"),
    ]
    .into_iter()
    .any(|p| p.exists())
}

/// 每次调用给源码一份独占的临时拷贝。
///
/// 不这么做会踩并发：`qi run` 的产物路径是按源文件名定的，两个测试用同一份
/// 语料并行跑，就会同时往同一个可执行文件上写 —— 一个正在链接，另一个已经
/// 开始执行那个写了一半的文件。表现是随机一条测试报「跑 X 失败」而 stderr
/// 是空的，单独重跑又必过。cargo test 默认多线程，所以这条只在跑全量时炸。
fn exclusive_copy(src_path: &Path, tag: &str) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().expect("建不了临时目录");
    let dest = tmp.path().join(format!(
        "{}_{}.qi",
        src_path.file_stem().unwrap().to_string_lossy(),
        tag
    ));
    std::fs::copy(src_path, &dest).expect("拷不过去");
    (tmp, dest)
}

/// 跑一份源码，返回 stdout。走 FFI 时置 QI_STDLIB_FFI。
fn run_qi(src_path: &Path, force_ffi: Option<&str>) -> String {
    let (_tmp, src_path) = exclusive_copy(src_path, if force_ffi.is_some() { "ffi" } else { "qi" });
    let src_path = &src_path;
    let mut cmd = Command::new(qi_binary());
    cmd.arg("run").arg(src_path);
    // 本地时区一族要在非零偏移、且有夏令时的时区里比才有意义（UTC 下本地=UTC，
    // 两边都恒等于 UTC 版也照样一致）。Windows 不认 TZ，那边退化成机器时区。
    cmd.env("TZ", "America/New_York");
    match force_ffi {
        Some(module) => {
            cmd.env("QI_STDLIB_FFI", module);
        }
        // 显式清掉：外面设了这个变量会让「qi 版」那一趟其实也跑 FFI，
        // 两边一致于是测试绿 —— 一个什么都没验证的绿。
        None => {
            cmd.env_remove("QI_STDLIB_FFI");
        }
    }
    let out = cmd.output().expect("起不来 qi");
    assert!(
        out.status.success(),
        "run_qi {} 失败（QI_STDLIB_FFI={:?}）:\n{}\n{}",
        src_path.display(),
        force_ffi,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    // stdout + stderr 都要比。向量 的「维度不匹配」防御警告只走 stderr，
    // 只比 stdout 的话把警告整个丢掉也照样绿 —— 而那条警告正是这类
    // 「返回了值但那是防御值」的唯一提示，丢了就等于回到静默给假数据。
    format!(
        "{}--- stderr ---\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn compare(module: &str) {
    if !runtime_ready() {
        eprintln!("跳过：未找到 qi-runtime 归档（先在 qi-runtime/ run_qi cargo build --release）");
        return;
    }
    let src_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/标准库qi语料")
        .join(format!("{}.qi", module));
    let qi_out = run_qi(&src_path, None);
    let ffi_out = run_qi(&src_path, Some(module));

    assert!(!qi_out.trim().is_empty(), "{} 语料没有任何输出", module);
    if qi_out != ffi_out {
        let diffs: Vec<String> = qi_out
            .lines()
            .zip(ffi_out.lines())
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .take(20)
            .map(|(i, (a, b))| format!("  第{}行  qi: {}   rust: {}", i + 1, a, b))
            .collect();
        panic!(
            "标准库.{} 的 qi 实现与 Rust FFI 输出不一致（前 20 处）：\n{}",
            module,
            diffs.join("\n")
        );
    }
}

#[test]
fn time_qi_matches_ffi_byte_for_byte() {
    compare("时间");
}

/// 标准库.测试 已升级为现代纯奇语泛型断言（断言相等<T> / 断言不等<T> / 断言为真 / 断言为假），
/// 不再对应旧 C FFI 的 断言相等_整数 等函数；这里直接端到端验证纯奇语版标准输出与错误输出。
#[test]
fn test_module_pure_qi_assertions_work() {
    if !runtime_ready() {
        eprintln!("跳过：未找到 qi-runtime 归档");
        return;
    }
    let src_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/标准库qi语料/测试.qi");
    let out = run_qi(&src_path, None);
    for expected in [
        "eq_i_ok=真",
        "eq_i_no=假",
        "eq_f_ok=真",
        "eq_f_no=假",
        "eq_s_ok=真",
        "eq_s_no=假",
        "eq_b_ok=真",
        "eq_b_no=假",
        "true_ok=真",
        "true_no=假",
        "false_ok=真",
        "false_no=假",
        "ne_i_ok=真",
        "ne_i_no=假",
        "✅ 测试通过: 语料通过",
        "❌ 断言失败: 期望 8, 实际 7",
        "   消息: 差1",
        "❌ 断言失败: 期望 乙, 实际 甲",
        "   消息: 串差",
        "❌ 断言失败: 期望为真, 实际为假",
        "❌ 断言失败: 期望为假, 实际为真",
        "❌ 断言失败: 值不应该等于 9",
        "❌ 测试失败: 语料失败 - 示例原因",
    ] {
        assert!(
            out.contains(expected),
            "标准库.测试 缺少 `{}`，实际输出：\n{}",
            expected,
            out
        );
    }
}

#[test]
fn path_qi_matches_ffi_byte_for_byte() {
    compare("路径");
}

#[test]
fn csv_qi_matches_ffi_byte_for_byte() {
    compare("CSV");
}

#[test]
fn jwt_qi_matches_ffi_byte_for_byte() {
    compare("JWT");
}

#[test]
fn cron_qi_matches_ffi_byte_for_byte() {
    compare("定时");
}

#[test]
fn multipart_qi_matches_ffi_byte_for_byte() {
    compare("多段表单");
}

#[test]
fn config_ini_qi_matches_ffi_byte_for_byte() {
    compare("配置");
}

#[test]
fn logger_qi_matches_ffi_byte_for_byte() {
    compare("日志");
}

#[test]
fn mcp_server_qi_matches_ffi_byte_for_byte() {
    compare("MCP服务器");
}

/// 加月 / 加年 是**故意**跟 Rust 版不一样的：那边是 `+ 月数*30天` 和
/// `+ 年数*365天`，压根不是日历运算。这个测试钉住新行为，免得哪天有人
/// 「修」回去对齐 FFI。
/// 一个模块只搬一半，两边的函数混在同一个程序里也得都对。
///
/// 时间 就是这种状态：日历那 50 个走 qi，取当前时刻 / 格式化 / 睡眠那 11 个
/// 还在 FFI。这条把两边的函数写进同一个表达式 —— qi 算出来的时间戳直接喂给
/// FFI 的 格式化，格式化的结果再拿去比。任何一边的调用约定错了都会当场炸。
#[test]
fn time_partial_migration_mixes_both_sides() {
    if !runtime_ready() {
        eprintln!("跳过：未找到 qi-runtime 归档");
        return;
    }
    let src_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/标准库qi语料/时间_混用.qi");
    let out = run_qi(&src_path, None);
    for expected in [
        "本月开始 2026-08-01 00:00:00",
        "本年结束 2026-12-31 23:59:59",
        "加月跨年 2027-01-15 08:30:00",
        "往回三年 2023-08-26 14:30:45",
    ] {
        assert!(
            out.contains(expected),
            "缺少 `{}`，实际输出：\n{}",
            expected,
            out
        );
    }
}

#[test]
fn time_add_month_year_fixes_wrong_behavior() {
    if !runtime_ready() {
        eprintln!("跳过：未找到 qi-runtime 归档");
        return;
    }
    let src_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/标准库qi语料/时间_加月加年.qi");
    let out = run_qi(&src_path, None);
    for expected in [
        "1月31日 +1月 -> 2026-2-28", // 截到月末，不是溢出到 3 月 2 日
        "3月31日 +1月 -> 2026-4-30",
        "12月15日 +1月 -> 2027-1-15", // 跨年不掉一天
        "1月15日 -1月 -> 2025-12-15",
        "1月15日 -13月 -> 2024-12-15",
        "2月29日 +1年 -> 2025-2-28", // 闰日落到平年的 2 月 28
        "8月26日 -3年 -> 2023-8-26", // 跨闰年往回不掉一天
    ] {
        assert!(
            out.contains(expected),
            "缺少 `{}`，实际输出：\n{}",
            expected,
            out
        );
    }
}

/// QI_STDLIB_FFI 是逃生口，必须真的能把整个模块切回 FFI。
/// 它坏了的话上面那条对照测试会变成「自己跟自己比」，永远绿。
#[test]
fn escape_hatch_really_switches_to_ffi() {
    if !runtime_ready() {
        eprintln!("跳过：未找到 qi-runtime 归档");
        return;
    }
    let src_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/标准库qi语料/时间_加月加年.qi");
    assert_ne!(
        run_qi(&src_path, None),
        run_qi(&src_path, Some("时间")),
        "QI_STDLIB_FFI=时间 没有切回 FFI —— 两条实现在 加月 上行为不同，输出不该一样"
    );
}
