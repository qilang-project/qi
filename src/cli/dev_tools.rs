//! 开发者日常效率子命令集合：
//! - `qi new`   / `qi 新建` / `qi init` — 一键脚手架（基础 / cli / web / liveview / agent / 库）
//! - `qi watch` / `qi 监听`             — 文件变更自动重编重启（热重载开发循环）
//! - `qi doc`   / `qi 文档`             — 基于源码与 AST 提取中文 Markdown API 文档
//! - `qi bench` / `qi 基准`             — 最高优化编译 + 预热 + 多轮微基准统计（min/median/p95/max）

use super::commands::CliError;
use crate::config::{CompilerConfig, OptimizationLevel};
use crate::parser::ast::{AstNode, Visibility};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

// ───────────────────────── qi new / init ─────────────────────────

pub fn cmd_new(name: String, template: String, dir: Option<PathBuf>) -> Result<(), CliError> {
    let target_dir = dir.unwrap_or_else(|| PathBuf::from(&name));
    let name = Path::new(&name)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .unwrap_or("我的项目")
        .to_string();
    if target_dir.exists()
        && target_dir
            .read_dir()
            .map(|mut d| d.next().is_some())
            .unwrap_or(false)
    {
        return Err(CliError::Compilation(crate::CompilerError::Codegen(
            format!("目录已存在且非空: {}", target_dir.display()),
        )));
    }
    std::fs::create_dir_all(&target_dir)?;

    let tpl = template.trim().to_lowercase();
    let (qi_toml, main_qi, test_qi, extra_files): (String, String, String, Vec<(&str, &str)>) =
        match tpl.as_str() {
            "cli" | "命令行" => (
                format!(
                    "[包]\n名称 = \"{name}\"\n版本 = \"0.1.0\"\n入口 = \"主程序.qi\"\n\n[源码]\n目录 = [\".\"]\n\n[依赖]\nCLI = {{ 路径 = \"../qi-cli\" }}\n"
                ),
                format!(
                    r#"包 主程序

导入 CLI::{{
    上下文, 创建应用, 创建命令, 创建参数, 执行,
    应用版本, 应用简介, 应用执行, 应用添加命令,
    命令简介, 命令执行, 命令添加参数, 参数帮助, 值
}}

函数 处理问候(上下文值: 上下文): 整数 {{
    变量 名字 = 值(上下文值, "名字")
    变量 称呼 = 如果 名字.为空 {{ "世界" }} 否则 {{ 名字 }}
    打印行("你好，${{称呼}}！")
    返回 0
}}

函数 根执行(上下文值: 上下文): 整数 {{
    打印行("{name} — 使用 --help 查看子命令")
    返回 0
}}

函数 入口() {{
    变量 问候命令 = 创建命令("问候")
        |> 命令简介("向指定对象打招呼")
        |> 命令执行(处理问候)
        |> 命令添加参数(创建参数("名字") |> 参数帮助("目标称呼"))

    创建应用("{name}")
        |> 应用版本("0.1.0")
        |> 应用简介("由 qi new --模板 cli 生成的命令行应用")
        |> 应用执行(根执行)
        |> 应用添加命令(问候命令)
        |> 执行
}}
"#
                ),
                default_test_qi(&name),
                vec![],
            ),
            "web" | "api" => (
                format!(
                    "[包]\n名称 = \"{name}\"\n版本 = \"0.1.0\"\n入口 = \"主程序.qi\"\n\n[源码]\n目录 = [\".\"]\n\n[依赖]\nWeb = {{ 路径 = \"../qi-web\" }}\n"
                ),
                format!(
                    r#"包 主程序

导入 标准库.进程统计
导入 Web::{{应用, 上下文, 响应, 创建应用, 文本, JSON}}

结构体 健康响应 {{
    ok: 布尔,
    服务: 字符串,
    内存字节: 整数,
}}

函数 首页(上下文值: 上下文): 响应 => 文本("你好，欢迎访问 {name}！")

函数 健康检查(上下文值: 上下文): 响应 {{
    变量 状态 = 新建 健康响应 {{
        ok: 真,
        服务: "{name}",
        内存字节: 进程统计.常驻内存字节(),
    }}
    返回 JSON(JSON编码(状态))
}}

函数 入口() {{
    变量 主机 = "127.0.0.1"
    变量 端口 = 43910
    变量 应用值 = 创建应用()
        .配置(主机, 端口)
        .使用日志()
        .获取("/", 首页)
        .获取("/api/health", 健康检查)

    打印行("{name} 已启动: http://${{主机}}:${{端口}}/")
    应用值.运行()
}}
"#
                ),
                default_test_qi(&name),
                vec![],
            ),
            "liveview" | "实时页" => (
                format!(
                    "[包]\n名称 = \"{name}\"\n版本 = \"0.1.0\"\n入口 = \"主程序.qi\"\n\n[源码]\n目录 = [\".\"]\n\n[依赖]\nWeb = {{ 路径 = \"../qi-web\" }}\n"
                ),
                format!(
                    r#"包 主程序

导入 标准库.JSON 作为 J
导入 标准库.操作系统 作为 系统
导入 Web::{{应用, 上下文, HTML块, 创建应用, 实时块路由_无鉴权}}

函数 初始状态(): 整数 {{
    变量 状态 = J.创建对象()
    J.设置整数(状态, "计数", 0)
    返回 状态
}}

函数 渲染(状态: 整数): HTML块 {{
    变量 计数 = J.获取整数(状态, "计数")
    返回 HTML {{
        <main class="wrap">
            <h1>{name}</h1>
            <p class="num">{{整数转字符串(计数)}}</p>
            <div class="btns">
                <button data-click="减一">-1</button>
                <button class="primary" data-click="加一">+1</button>
            </div>
        </main>
    }}
}}

函数 处理事件(状态: 整数, 事件名: 字符串, 载荷JSON: 字符串): 整数 {{
    变量 当前 = J.获取整数(状态, "计数")
    匹配 事件名 {{
        "加一" => J.设置整数(状态, "计数", 当前 + 1),
        "减一" => J.设置整数(状态, "计数", 当前 - 1),
        _ => {{}},
    }}
    返回 状态
}}

函数 入口() {{
    变量 主机 = "127.0.0.1"
    变量 端口 = 43912
    变量 应用值 = 创建应用()
        .配置(主机, 端口)
        .静态目录("/static", 系统.当前目录() + "/static")
        .实时块路由_无鉴权("/", 初始状态, 渲染, 处理事件)

    打印行("{name} LiveView 已启动: http://${{主机}}:${{端口}}/")
    应用值.运行()
}}
"#
                ),
                default_test_qi(&name),
                vec![(
                    "static/app.css",
                    "body{font-family:system-ui,sans-serif;max-width:520px;margin:48px auto;padding:0 16px}\n.num{font-size:48px;font-weight:700}\n.btns{display:flex;gap:12px}\nbutton{padding:8px 18px;border-radius:8px;border:1px solid #cbd5e1;cursor:pointer}\nbutton.primary{background:#2563eb;color:#fff;border-color:#2563eb}\n",
                )],
            ),
            "agent" | "代理" => (
                format!(
                    "[包]\n名称 = \"{name}\"\n版本 = \"0.1.0\"\n入口 = \"主程序.qi\"\n\n[源码]\n目录 = [\".\"]\n\n[依赖]\nHarness = {{ 路径 = \"../qi-harness\" }}\n"
                ),
                format!(
                    r#"包 主程序

导入 标准库.操作系统 作为 系统
导入 Harness::{{
    大模型, 配置系统提示, 配置时间感知, 开启会话, 关闭会话Harness,
    创建代理, 启用生产护栏, 运行, 关闭代理
}}

函数 入口() {{
    变量 端点 = 系统.获取环境变量("QI_LLM_URL")
    变量 密钥 = 系统.获取环境变量("QI_LLM_KEY")
    变量 模型 = 系统.获取环境变量("QI_LLM_MODEL")
    如果 密钥.为空 {{
        打印行("请先设置环境变量 QI_LLM_URL / QI_LLM_KEY / QI_LLM_MODEL")
        返回
    }}
    变量 配置 = 大模型(端点, 密钥, 模型)
        |> 配置系统提示("你是 {name} 智能助手，回答简洁准确。")
        |> 配置时间感知("UTC+8")
    变量 会话 = 开启会话(配置)
    延迟 关闭会话Harness(会话)

    变量 代理值 = 创建代理("{name}", 会话) |> 启用生产护栏
    延迟 关闭代理(代理值)

    打印行(运行(代理值, "用一句话介绍你自己。"))
}}
"#
                ),
                default_test_qi(&name),
                vec![],
            ),
            "lib" | "库" => (
                format!(
                    "[包]\n名称 = \"{name}\"\n版本 = \"0.1.0\"\n\n[源码]\n目录 = [\".\"]\n"
                ),
                format!(
                    r#"/// {name} 库主模块
包 {name}

/// 计算两个整数的和
公开 函数 相加(甲: 整数, 乙: 整数): 整数 => 甲 + 乙

/// 向指定对象致意
公开 函数 问候(称呼: 字符串): 字符串 => "你好，${{称呼}}！"
"#
                ),
                format!(
                    r#"包 主程序

导入 标准库.测试

函数 相加(甲: 整数, 乙: 整数): 整数 => 甲 + 乙

函数 入口() {{
    测试.断言相等_整数(相加(2, 3), 5, "2 + 3 应等于 5")
    测试.测试通过("{name} 库测试通过")
}}
"#
                ),
                vec![],
            ),
            _ => (
                format!(
                    "[包]\n名称 = \"{name}\"\n版本 = \"0.1.0\"\n入口 = \"主程序.qi\"\n\n[源码]\n目录 = [\".\"]\n"
                ),
                format!(
                    r#"包 主程序

结构体 客人 {{
    姓名: 字符串,
    年龄: 整数,
}}

函数 称呼(客: 客人): 字符串 => 如果 客的年龄 >= 18 {{ "成年人" }} 否则 {{ "少年" }}

函数 入口() {{
    变量 姓名 = "小奇"
    变量 年龄 = 20
    变量 客 = 新建 客人 {{ 姓名, 年龄 }}
    打印行("欢迎来到 {name}，${{客的姓名}}（${{称呼(客)}}）！")
}}
"#
                ),
                default_test_qi(&name),
                vec![],
            ),
        };

    std::fs::write(target_dir.join("qi.toml"), qi_toml)?;
    let main_name = if matches!(tpl.as_str(), "lib" | "库") {
        format!("{}.qi", name)
    } else {
        "主程序.qi".to_string()
    };
    std::fs::write(target_dir.join(&main_name), main_qi)?;
    std::fs::write(target_dir.join("核心_测试.qi"), test_qi)?;
    std::fs::write(
        target_dir.join(".gitignore"),
        "*.o\n*.ll\n*.db\ntarget/\nqi_packages/\n",
    )?;
    for (rel, content) in extra_files {
        let p = target_dir.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(p, content)?;
    }

    println!(
        "✓ 已创建 Qi 项目: {} (模板: {})",
        target_dir.display(),
        template
    );
    println!("  • {}", target_dir.join("qi.toml").display());
    println!("  • {}", target_dir.join(&main_name).display());
    println!("  • {}", target_dir.join("核心_测试.qi").display());
    println!("\n下一步:");
    println!("  cd {}", target_dir.display());
    if matches!(tpl.as_str(), "lib" | "库") {
        println!("  qi test .");
        println!("  qi doc {}", main_name);
    } else {
        println!("  qi run {}", main_name);
        println!("  qi test .");
        println!("  qi watch {}", main_name);
    }
    Ok(())
}

fn default_test_qi(name: &str) -> String {
    format!(
        r#"包 主程序

导入 标准库.测试

函数 翻倍(值: 整数): 整数 => 值 * 2

函数 入口() {{
    测试.断言相等_整数(翻倍(21), 42, "翻倍计算正确")
    测试.测试通过("{name} 核心测试通过")
}}
"#
    )
}

// ───────────────────────── qi watch ─────────────────────────

fn collect_watch_snapshot(root: &Path) -> BTreeMap<PathBuf, SystemTime> {
    let mut map = BTreeMap::new();
    fn walk(dir: &Path, map: &mut BTreeMap<PathBuf, SystemTime>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let nm = entry.file_name();
            let nm_s = nm.to_string_lossy();
            if p.is_dir() {
                if matches!(
                    nm_s.as_ref(),
                    ".git" | "target" | "qi_packages" | "node_modules"
                ) {
                    continue;
                }
                walk(&p, map);
            } else if nm_s.ends_with(".qi") || nm_s == "qi.toml" {
                if let Ok(md) = entry.metadata() {
                    if let Ok(mtime) = md.modified() {
                        map.insert(p, mtime);
                    }
                }
            }
        }
    }
    if root.is_file() {
        if let Ok(md) = std::fs::metadata(root) {
            if let Ok(mtime) = md.modified() {
                map.insert(root.to_path_buf(), mtime);
            }
        }
        if let Some(parent) = root.parent() {
            walk(parent, &mut map);
        }
    } else {
        walk(root, &mut map);
    }
    map
}

fn stop_child(child: &mut Option<std::process::Child>) {
    if let Some(mut c) = child.take() {
        #[cfg(unix)]
        unsafe {
            libc::kill(c.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_millis(800);
        loop {
            match c.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(30));
                }
                _ => {
                    let _ = c.kill();
                    let _ = c.wait();
                    return;
                }
            }
        }
    }
}

pub fn cmd_watch(
    file: PathBuf,
    args: Vec<String>,
    poll_ms: u64,
    once: bool,
    config: CompilerConfig,
) -> Result<(), CliError> {
    if !file.exists() {
        return Err(CliError::Compilation(crate::CompilerError::Codegen(
            format!("找不到文件: {}", file.display()),
        )));
    }
    let watch_root = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let poll = Duration::from_millis(poll_ms.clamp(100, 5000));
    let mut snapshot = collect_watch_snapshot(&watch_root);
    let mut running: Option<std::process::Child> = None;
    let mut last_exe: Option<PathBuf> = None;

    println!(
        "👀 qi watch 监听目录: {} (间隔 {}ms)",
        watch_root.display(),
        poll.as_millis()
    );
    println!(
        "   入口文件: {}（保存任意 .qi 文件将自动重编重启，Ctrl-C 退出）",
        file.display()
    );

    loop {
        stop_child(&mut running);
        if let Some(old_exe) = last_exe.take() {
            let _ = std::fs::remove_file(old_exe);
        }

        let t0 = Instant::now();
        let mut cfg = config.clone();
        cfg.optimization_level = OptimizationLevel::Basic;
        let compiler = crate::QiCompiler::with_config(cfg);
        match compiler.compile(file.clone()) {
            Ok(res) => {
                for obj in &res.object_paths {
                    let _ = std::fs::remove_file(obj);
                }
                for ir in &res.ir_paths {
                    let _ = std::fs::remove_file(ir);
                }
                println!(
                    "\n[qi-watch] ✓ 编译完成 ({}ms) → 启动 {}",
                    t0.elapsed().as_millis(),
                    file.display()
                );
                let mut cmd = std::process::Command::new(&res.executable_path);
                cmd.args(&args);
                if let Some(parent) = file.parent() {
                    if !parent.as_os_str().is_empty() {
                        cmd.current_dir(parent);
                    }
                }
                match cmd.spawn() {
                    Ok(mut child) => {
                        if once {
                            let status = child.wait()?;
                            let _ = std::fs::remove_file(&res.executable_path);
                            if !status.success() {
                                return Err(CliError::Compilation(crate::CompilerError::Codegen(
                                    format!("程序退出码: {:?}", status.code()),
                                )));
                            }
                            return Ok(());
                        }
                        running = Some(child);
                        last_exe = Some(res.executable_path);
                    }
                    Err(e) => {
                        eprintln!("[qi-watch] ✗ 启动失败: {}", e);
                        let _ = std::fs::remove_file(&res.executable_path);
                        if once {
                            return Err(CliError::Io(e));
                        }
                    }
                }
            }
            Err(e) => {
                eprintln!("\n[qi-watch] ✗ 编译失败（等待下次保存重试）:\n{}", e);
                if once {
                    return Err(CliError::Compilation(e));
                }
            }
        }

        // 等待文件变化
        loop {
            std::thread::sleep(poll);
            if let Some(child) = running.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    println!(
                        "[qi-watch] 进程已退出 ({:?})，继续等待文件变更…",
                        status.code()
                    );
                    running = None;
                }
            }
            let next_snap = collect_watch_snapshot(&watch_root);
            if next_snap != snapshot {
                snapshot = next_snap;
                println!("\n[qi-watch] 检测到源码变更，正在重新编译…");
                break;
            }
        }
    }
}

// ───────────────────────── qi doc ─────────────────────────

fn collect_leading_doc(lines: &[&str], decl_line_1based: usize) -> String {
    if decl_line_1based <= 1 {
        return String::new();
    }
    let mut idx = (decl_line_1based - 2).min(lines.len().saturating_sub(1));
    let mut collected = Vec::new();
    loop {
        let trimmed = lines[idx].trim();
        if let Some(rest) = trimmed.strip_prefix("///") {
            collected.push(rest.trim().to_string());
        } else if let Some(rest) = trimmed.strip_prefix("//") {
            collected.push(rest.trim().to_string());
        } else {
            break;
        }
        if idx == 0 {
            break;
        }
        idx -= 1;
    }
    collected.reverse();
    collected.join("\n")
}

fn line_number_for_offset(src: &str, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(src.len());
    src.as_bytes()[..clamped]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

/// 在近似行号附近精确定位声明行（规避预处理/ASI 引入的少量偏移）
fn find_decl_line(lines: &[&str], approx_ln: usize, kw: &str, name: &str) -> usize {
    let needle_sp = format!("{} {}", kw, name);
    let start = approx_ln.saturating_sub(4).max(1);
    let end = (approx_ln + 4).min(lines.len());
    for ln in start..=end {
        let s = lines[ln - 1].trim();
        if s.contains(&needle_sp) || (s.contains(kw) && s.contains(name)) {
            return ln;
        }
    }
    approx_ln.min(lines.len())
}

fn fmt_basic(b: crate::parser::ast::BasicType) -> &'static str {
    use crate::parser::ast::BasicType;
    match b {
        BasicType::Int => "整数",
        BasicType::Long => "长整数",
        BasicType::Short => "短整数",
        BasicType::Byte => "字节",
        BasicType::Float => "浮点数",
        BasicType::Bool => "布尔",
        BasicType::Char => "字符",
        BasicType::String => "字符串",
        BasicType::Void => "空",
        BasicType::Array => "数组",
        BasicType::Dict => "字典",
        BasicType::List => "列表",
        BasicType::Set => "集合",
        _ => "未知",
    }
}

fn fmt_type(t: &crate::parser::ast::TypeNode) -> String {
    use crate::parser::ast::TypeNode;
    match t {
        TypeNode::BasicType(b) => fmt_basic(*b).to_string(),
        TypeNode::CustomType(nm) => nm.clone(),
        TypeNode::ArrayType(a) => format!("数组<{}>", fmt_type(&a.element_type)),
        TypeNode::ListType(l) => format!("列表<{}>", fmt_type(&l.element_type)),
        TypeNode::SetType(s) => format!("集合<{}>", fmt_type(&s.element_type)),
        TypeNode::DictType(d) => format!(
            "字典<{}, {}>",
            fmt_type(&d.key_type),
            fmt_type(&d.value_type)
        ),
        TypeNode::ChannelType(c) => format!("通道<{}>", fmt_type(&c.element_type)),
        TypeNode::FutureType(f) => format!("未来<{}>", fmt_type(f)),
        TypeNode::OptionType(o) => format!("选项<{}>", fmt_type(&o.inner_type)),
        TypeNode::ResultType(r) => {
            format!("结果<{}, {}>", fmt_type(&r.ok_type), fmt_type(&r.err_type))
        }
        TypeNode::PointerType(p) => format!("指针<{}>", fmt_type(&p.target_type)),
        TypeNode::RefType(r) => format!("引用<{}>", fmt_type(&r.target_type)),
        TypeNode::TupleType(ts) => {
            let inner: Vec<String> = ts.iter().map(fmt_type).collect();
            format!("({})", inner.join(", "))
        }
        TypeNode::GenericType(g) => {
            let inner: Vec<String> = g.type_arguments.iter().map(fmt_type).collect();
            format!("{}<{}>", g.base_type, inner.join(", "))
        }
        TypeNode::FnType(f) => {
            let ps: Vec<String> = f.parameters.iter().map(fmt_type).collect();
            format!("函数({}): {}", ps.join(", "), fmt_type(&f.return_type))
        }
        TypeNode::StructType(s) => s.name.clone(),
        TypeNode::EnumType(e) => e.name.clone(),
        TypeNode::UnionType(u) => u.name.clone(),
    }
}

fn fmt_param(p: &crate::parser::ast::Parameter) -> String {
    match &p.type_annotation {
        Some(ty) => format!("{}: {}", p.name, fmt_type(ty)),
        None => p.name.clone(),
    }
}

fn doc_for_file(path: &Path, public_only: bool) -> Result<String, String> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| format!("读取 {} 失败: {}", path.display(), e))?;
    let parser = crate::parser::Parser::new();
    let program = parser
        .parse_source(&src)
        .map_err(|e| format!("解析 {} 失败: {}", path.display(), e))?;
    let lines: Vec<&str> = src.lines().collect();

    let mut md = String::new();
    let pkg = program
        .package_name
        .as_deref()
        .unwrap_or_else(|| path.file_stem().and_then(|s| s.to_str()).unwrap_or("模块"));
    md.push_str(&format!("# 模块 `{}`\n\n", pkg));
    md.push_str(&format!("> 源文件：`{}`\n\n", path.display()));

    let mut structs = Vec::new();
    let mut enums = Vec::new();
    let mut traits = Vec::new();
    let mut funcs = Vec::new();

    for stmt in &program.statements {
        match stmt {
            AstNode::StructDecl(s) if !public_only || s.visibility == Visibility::Public => {
                let ln = find_decl_line(
                    &lines,
                    line_number_for_offset(&src, s.span.start),
                    "结构体",
                    &s.name,
                );
                let doc = collect_leading_doc(&lines, ln);
                let mut item = format!("### `结构体 {}`\n\n", s.name);
                if !doc.is_empty() {
                    item.push_str(&format!("{}\n\n", doc));
                }
                if !s.fields.is_empty() {
                    item.push_str("| 字段 | 类型 |\n| :--- | :--- |\n");
                    for f in &s.fields {
                        let wk = if f.is_weak { "弱 " } else { "" };
                        item.push_str(&format!(
                            "| `{}{}` | `{}` |\n",
                            wk,
                            f.name,
                            fmt_type(&f.type_annotation)
                        ));
                    }
                    item.push('\n');
                }
                structs.push(item);
            }
            AstNode::EnumDecl(e) if !public_only || e.visibility == Visibility::Public => {
                let ln = find_decl_line(
                    &lines,
                    line_number_for_offset(&src, e.span.start),
                    "枚举",
                    &e.name,
                );
                let doc = collect_leading_doc(&lines, ln);
                let mut item = format!("### `枚举 {}`\n\n", e.name);
                if !doc.is_empty() {
                    item.push_str(&format!("{}\n\n", doc));
                }
                let vs: Vec<String> = e.variants.iter().map(|v| format!("`{}`", v.name)).collect();
                item.push_str(&format!("变体：{}\n\n", vs.join("、")));
                enums.push(item);
            }
            AstNode::TraitDecl(t) if !public_only || t.visibility == Visibility::Public => {
                let ln = find_decl_line(
                    &lines,
                    line_number_for_offset(&src, t.span.start),
                    "特性",
                    &t.name,
                );
                let doc = collect_leading_doc(&lines, ln);
                let mut item = format!("### `特性 {}`\n\n", t.name);
                if !doc.is_empty() {
                    item.push_str(&format!("{}\n\n", doc));
                }
                for m in &t.methods {
                    let ps: Vec<String> = m.parameters.iter().map(fmt_param).collect();
                    let ret = m
                        .return_type
                        .as_ref()
                        .map(|r| format!(": {}", fmt_type(r)))
                        .unwrap_or_default();
                    item.push_str(&format!("- `函数 {}({}){}`\n", m.name, ps.join(", "), ret));
                }
                item.push('\n');
                traits.push(item);
            }
            AstNode::FnDecl(f) if !public_only || f.visibility == Visibility::Public => {
                let ln = find_decl_line(
                    &lines,
                    line_number_for_offset(&src, f.span.start),
                    "函数",
                    &f.name,
                );
                let doc = collect_leading_doc(&lines, ln);
                let ps: Vec<String> = f.parameters.iter().map(fmt_param).collect();
                let ret = f
                    .return_type
                    .as_ref()
                    .map(|r| format!(": {}", fmt_type(r)))
                    .unwrap_or_default();
                let vis = if f.visibility == Visibility::Public {
                    "公开 "
                } else {
                    ""
                };
                let mut item =
                    format!("### `{}函数 {}({}){}`\n\n", vis, f.name, ps.join(", "), ret);
                if !doc.is_empty() {
                    item.push_str(&format!("{}\n\n", doc));
                }
                funcs.push(item);
            }
            _ => {}
        }
    }

    if !structs.is_empty() {
        md.push_str("## 结构体\n\n");
        for s in structs {
            md.push_str(&s);
        }
    }
    if !enums.is_empty() {
        md.push_str("## 枚举\n\n");
        for e in enums {
            md.push_str(&e);
        }
    }
    if !traits.is_empty() {
        md.push_str("## 特性\n\n");
        for t in traits {
            md.push_str(&t);
        }
    }
    if !funcs.is_empty() {
        md.push_str("## 函数\n\n");
        for f in funcs {
            md.push_str(&f);
        }
    }
    Ok(md)
}

pub fn cmd_doc(path: PathBuf, output: Option<PathBuf>, public_only: bool) -> Result<(), CliError> {
    let mut files = Vec::new();
    if path.is_file() {
        files.push(path);
    } else if path.is_dir() {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                let p = e.path();
                let nm = e.file_name().to_string_lossy().to_string();
                if p.is_dir() {
                    if matches!(
                        nm.as_str(),
                        ".git" | "target" | "qi_packages" | "node_modules"
                    ) {
                        continue;
                    }
                    walk(&p, out);
                } else if nm.ends_with(".qi")
                    && !nm.ends_with("_测试.qi")
                    && !nm.ends_with("_测.qi")
                    && !nm.ends_with("_test.qi")
                {
                    out.push(p);
                }
            }
        }
        walk(&path, &mut files);
    } else {
        return Err(CliError::Compilation(crate::CompilerError::Codegen(
            format!("路径不存在: {}", path.display()),
        )));
    }

    let mut combined = String::new();
    for (idx, f) in files.iter().enumerate() {
        if idx > 0 {
            combined.push_str("\n---\n\n");
        }
        let section = doc_for_file(f, public_only)
            .map_err(|e| CliError::Compilation(crate::CompilerError::Codegen(e)))?;
        combined.push_str(&section);
    }

    if let Some(out_path) = output {
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(&out_path, &combined)?;
        println!(
            "✓ 已生成文档 ({} 个源文件) → {}",
            files.len(),
            out_path.display()
        );
    } else {
        print!("{}", combined);
    }
    Ok(())
}

// ───────────────────────── qi bench ─────────────────────────

pub fn cmd_bench(
    path: PathBuf,
    args: Vec<String>,
    iters: usize,
    warmup: usize,
    json: bool,
    config: CompilerConfig,
) -> Result<(), CliError> {
    let mut files = Vec::new();
    if path.is_file() {
        files.push(path);
    } else if path.is_dir() {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                let p = e.path();
                let nm = e.file_name().to_string_lossy().to_string();
                if p.is_dir() {
                    if matches!(
                        nm.as_str(),
                        ".git" | "target" | "qi_packages" | "node_modules"
                    ) {
                        continue;
                    }
                    walk(&p, out);
                } else if nm.ends_with("_基准.qi") || nm.ends_with("_bench.qi") {
                    out.push(p);
                }
            }
        }
        walk(&path, &mut files);
    }
    if files.is_empty() {
        return Err(CliError::Compilation(crate::CompilerError::Codegen(
            "未找到基准测试文件（请传入 .qi 文件或在目录中命名 *_基准.qi）".to_string(),
        )));
    }

    let iters = iters.max(1);
    let mut cfg = config;
    cfg.optimization_level = OptimizationLevel::Maximum;
    let mut results = Vec::new();

    for f in &files {
        let compiler = crate::QiCompiler::with_config(cfg.clone());
        let compiled = compiler.compile(f.clone())?;
        for obj in &compiled.object_paths {
            let _ = std::fs::remove_file(obj);
        }
        for ir in &compiled.ir_paths {
            let _ = std::fs::remove_file(ir);
        }

        // 预热
        for _ in 0..warmup {
            let out = std::process::Command::new(&compiled.executable_path)
                .args(&args)
                .output()?;
            if !out.status.success() {
                let _ = std::fs::remove_file(&compiled.executable_path);
                return Err(CliError::Compilation(crate::CompilerError::Codegen(
                    format!(
                        "基准预热失败 {}: {}",
                        f.display(),
                        String::from_utf8_lossy(&out.stderr)
                    ),
                )));
            }
        }

        // 实测
        let mut samples_ms: Vec<f64> = Vec::with_capacity(iters);
        for _ in 0..iters {
            let t0 = Instant::now();
            let out = std::process::Command::new(&compiled.executable_path)
                .args(&args)
                .output()?;
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            if !out.status.success() {
                let _ = std::fs::remove_file(&compiled.executable_path);
                return Err(CliError::Compilation(crate::CompilerError::Codegen(
                    format!("基准执行失败 {}", f.display()),
                )));
            }
            samples_ms.push(ms);
        }
        let _ = std::fs::remove_file(&compiled.executable_path);

        samples_ms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let min_ms = samples_ms[0];
        let max_ms = *samples_ms.last().unwrap();
        let median_ms = samples_ms[samples_ms.len() / 2];
        let mean_ms = samples_ms.iter().sum::<f64>() / samples_ms.len() as f64;
        let p95_idx = ((samples_ms.len() as f64 * 0.95).ceil() as usize)
            .saturating_sub(1)
            .min(samples_ms.len() - 1);
        let p95_ms = samples_ms[p95_idx];

        results.push(serde_json::json!({
            "file": f.display().to_string(),
            "iterations": iters,
            "warmup": warmup,
            "min_ms": (min_ms * 1000.0).round() / 1000.0,
            "median_ms": (median_ms * 1000.0).round() / 1000.0,
            "mean_ms": (mean_ms * 1000.0).round() / 1000.0,
            "p95_ms": (p95_ms * 1000.0).round() / 1000.0,
            "max_ms": (max_ms * 1000.0).round() / 1000.0,
        }));
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&results).unwrap());
    } else {
        println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
        println!(
            " Qi Bench (-O maximum · 预热 {} 轮 · 采样 {} 轮)",
            warmup, iters
        );
        println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
        println!(
            " {:<26} {:>9} {:>9} {:>9} {:>9} {:>9}",
            "文件", "最小(ms)", "中位(ms)", "均值(ms)", "P95(ms)", "最大(ms)"
        );
        for r in &results {
            let nm = Path::new(r["file"].as_str().unwrap_or(""))
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("?");
            println!(
                " {:<26} {:>9.2} {:>9.2} {:>9.2} {:>9.2} {:>9.2}",
                nm,
                r["min_ms"].as_f64().unwrap_or(0.0),
                r["median_ms"].as_f64().unwrap_or(0.0),
                r["mean_ms"].as_f64().unwrap_or(0.0),
                r["p95_ms"].as_f64().unwrap_or(0.0),
                r["max_ms"].as_f64().unwrap_or(0.0),
            );
        }
    }
    Ok(())
}
