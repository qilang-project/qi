//! ARC 循环引用静态检测 Linter —— 编译期警告可能的引用环。
//!
//! Qi 用纯引用计数（ARC，同 Swift）回收堆对象，**无环收集器**。一旦对象图里
//! 出现强引用环（A 强持有 B、B 又强持有 A），环上每个对象的引用计数永远 ≥1，
//! 到不了 0，就永久泄漏。这是文档记载的头号弱点。
//!
//! 本模块在「类型全部登记后、codegen 主体前」跑一趟静态分析：
//!   1) 构建 **RC 强引用有向图**：节点 = 每个 RC 类型（结构体 / 装箱枚举）；
//!      边 A→B = A 通过一个强引用字段/载荷直接持有 B。
//!   2) 用 Tarjan 求强连通分量（SCC）。含 ≥1 条边的 SCC（自环或多节点环）即为环。
//!   3) 每个成环 SCC 报一条诊断，列出一条规范化的环路径（类型名链）。
//!
//! 开关（环境变量 `QI_LINT`）：
//!   - 默认（未设 / 其它值）：开启，环以 **警告** 打到 stderr，不阻断编译。
//!   - `QI_LINT=0` / `false`：完全关闭。
//!   - `QI_LINT=strict`：环升为 **编译错误**（返回 Err，供 CI 卡关）。
//!
//! 入图规则（保守，只报真环，避免误报）：
//!   - **节点**：结构体、装箱枚举。标量（整数/浮点/布尔）与字符串是叶子，不入图
//!     （字符串虽是 immortal-or-RC，但不能再持有别的 RC 类型，不会成环）。
//!     无载荷枚举是纯 i64 tag、非 RC，也不入图。
//!   - **边**（强引用）：
//!       * 结构体字段类型是 结构体(i)          → 出边到该结构体
//!       * 结构体字段类型是 装箱枚举(i)        → 出边到该枚举
//!       * 结构体字段类型是 数组<结构体(i)>    → 出边到该结构体（自引用容器算真环）
//!       * 装箱枚举每个变体的每个载荷同上（选项<T>/结果<T>/用户泛型枚举均含在内）
//!   - 数组元素若是「指针」语义（装箱枚举/字符串/函数值）——`元素类型` 丢失了具体
//!     索引，无法追踪，保守 **不建边**（局限，见文件末尾说明）。
//!   - 通道/未来/函数值字段 **不建边**（通道/未来非 RC 拥有语义；函数值→闭包 env
//!     捕获类型在此阶段拿不到，见局限说明）。

use super::super::type_check::SymbolTable;
use super::super::types::{ElemType, QiType};
use std::collections::{HashMap, HashSet, VecDeque};

/// Linter 模式（由 QI_LINT 环境变量决定）。
enum LintMode {
    Off,
    Warn,
    Strict,
}

fn read_lint_mode() -> LintMode {
    match std::env::var("QI_LINT") {
        Ok(v) if v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off") => {
            LintMode::Off
        }
        Ok(v) if v.eq_ignore_ascii_case("strict") || v.eq_ignore_ascii_case("error") => {
            LintMode::Strict
        }
        _ => LintMode::Warn,
    }
}

/// RC 强引用图。节点按连续下标编号；`名字[i]` 为节点 i 的人类可读类型名。
struct RefGraph {
    adj: Vec<Vec<usize>>,
    name: Vec<String>,
}

/// 结构体/装箱枚举 在图里的键（用于去重建节点）。
#[derive(PartialEq, Eq, Hash, Clone, Copy)]
enum NodeKey {
    Struct(u32),
    Enum(u32),
}

/// 由一个字段/载荷类型求它强持有的目标节点键（无强引用则 None）。
/// 枚举一律查注册表的 `装箱` 标志判定 RC —— 因为自引用枚举的载荷类型在
/// `解析枚举变体` 阶段可能记成 `枚举(i)`（彼时 i 的装箱标志尚未回填），
/// 不能只信类型 tag 的 枚举/装箱枚举 之分。
fn out_edge_target(t: QiType, symbol: &SymbolTable) -> Option<NodeKey> {
    match t {
        QiType::Struct(i) => Some(NodeKey::Struct(i)),
        QiType::Enum(i) | QiType::BoxedEnum(i) => {
            if symbol
                .enum_def
                .get(i as usize)
                .map(|e| e.boxed)
                .unwrap_or(false)
            {
                Some(NodeKey::Enum(i))
            } else {
                None // 无载荷枚举 = 纯 i64 tag，非 RC
            }
        }
        // 数组<结构体>：自引用容器（树/图节点的经典环）要报。
        // 数组<指针语义元素>（装箱枚举/字符串/函数值）元素类型已丢索引，不建边。
        QiType::Array(ElemType::Struct(i)) => Some(NodeKey::Struct(i)),
        _ => None,
    }
}

/// 类型名的人类可读渲染：去掉 `结构体N_` 内部前缀、把 `模板$实参` 还原成 `模板<实参>`。
/// 如 `选项$结构体0_节点` → `选项<节点>`，`对$整数` → `对<整数>`，`账户` → `账户`。
fn display_type_name(nm: &str) -> String {
    match nm.split_once('$') {
        Some((template, args)) => {
            format!(
                "{}<{}>",
                clean_type_segment(template),
                display_type_name(args)
            )
        }
        None => clean_type_segment(nm),
    }
}

/// Drops every `结构体{N}_` prefix (see `SymbolTable::type_name`), also inside `数组<…>`.
fn clean_type_segment(segment: &str) -> String {
    let mut out = String::new();
    let mut rest = segment;
    while let Some(at) = rest.find("结构体") {
        let after = &rest[at + "结构体".len()..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        out.push_str(&rest[..at]);
        if digits > 0 && after[digits..].starts_with('_') {
            rest = &after[digits + 1..];
        } else {
            out.push_str("结构体");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// 从符号表构建 RC 强引用有向图。
fn build_ref_graph(symbol: &SymbolTable) -> RefGraph {
    // 1) 建节点：所有结构体 + 所有「装箱」枚举（无载荷枚举非 RC，跳过）。
    let mut key_to_id: HashMap<NodeKey, usize> = HashMap::new();
    let mut name: Vec<String> = Vec::new();

    for (i, s) in symbol.struct_def.iter().enumerate() {
        key_to_id.insert(NodeKey::Struct(i as u32), name.len());
        name.push(display_type_name(&s.name));
    }
    for (j, e) in symbol.enum_def.iter().enumerate() {
        if e.boxed {
            key_to_id.insert(NodeKey::Enum(j as u32), name.len());
            name.push(display_type_name(&e.name));
        }
    }

    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); name.len()];
    let add_edge = |adj: &mut Vec<Vec<usize>>, src_key: NodeKey, ty: QiType| {
        if let (Some(&u), Some(target)) = (key_to_id.get(&src_key), out_edge_target(ty, symbol)) {
            if let Some(&v) = key_to_id.get(&target) {
                if !adj[u].contains(&v) {
                    adj[u].push(v);
                }
            }
        }
    };

    // 2) 结构体字段边（弱字段不构成强引用，跳过以允许合法弱父指针）
    for (i, s) in symbol.struct_def.iter().enumerate() {
        for (fi, &ft) in s.field_types.iter().enumerate() {
            if s.field_weak.get(fi).copied().unwrap_or(false) {
                continue;
            }
            add_edge(&mut adj, NodeKey::Struct(i as u32), ft);
        }
    }
    // 3) 装箱枚举载荷边（含 选项/结果/用户泛型枚举的具体实例）
    for (j, e) in symbol.enum_def.iter().enumerate() {
        if !e.boxed {
            continue;
        }
        for variant in &e.variant {
            for &pt in &variant.payload {
                add_edge(&mut adj, NodeKey::Enum(j as u32), pt);
            }
        }
    }

    RefGraph { adj, name }
}

/// Tarjan 求强连通分量。返回每个 SCC 的节点下标列表。
fn compute_sccs(graph: &RefGraph) -> Vec<Vec<usize>> {
    let n = graph.adj.len();
    let mut seq_idx = vec![usize::MAX; n];
    let mut lowlink = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut count = 0usize;
    let mut result: Vec<Vec<usize>> = Vec::new();

    // 迭代式 Tarjan（避免深图递归爆栈）。帧 = (节点, 下一个待访问邻居下标)。
    for start_node in 0..n {
        if seq_idx[start_node] != usize::MAX {
            continue;
        }
        let mut frame_stack: Vec<(usize, usize)> = vec![(start_node, 0)];
        while let Some(&(v, ei)) = frame_stack.last() {
            if ei == 0 {
                seq_idx[v] = count;
                lowlink[v] = count;
                count += 1;
                stack.push(v);
                on_stack[v] = true;
            }
            if ei < graph.adj[v].len() {
                let w = graph.adj[v][ei];
                frame_stack.last_mut().unwrap().1 += 1;
                if seq_idx[w] == usize::MAX {
                    frame_stack.push((w, 0));
                } else if on_stack[w] {
                    lowlink[v] = lowlink[v].min(seq_idx[w]);
                }
            } else {
                // v 处理完：若是 SCC 根，弹出整簇
                if lowlink[v] == seq_idx[v] {
                    let mut cluster = Vec::new();
                    loop {
                        let x = stack.pop().unwrap();
                        on_stack[x] = false;
                        cluster.push(x);
                        if x == v {
                            break;
                        }
                    }
                    result.push(cluster);
                }
                frame_stack.pop();
                if let Some(&(parent, _)) = frame_stack.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[v]);
                }
            }
        }
    }
    result
}

/// 一个 SCC 是否真的成环：多节点必成环；单节点仅当带自环才算。
fn is_cycle_scc(graph: &RefGraph, cluster: &[usize]) -> bool {
    if cluster.len() > 1 {
        return true;
    }
    let v = cluster[0];
    graph.adj[v].contains(&v)
}

/// 在一个成环 SCC 内找一条规范化的简单环路径（从字典序最小的节点名起）。
/// 返回节点下标序列 `[起, …, 终]`，环即 起→…→终→起。
fn find_cycle_path(graph: &RefGraph, cluster: &[usize]) -> Vec<usize> {
    let clusters: HashSet<usize> = cluster.iter().copied().collect();
    // 起点：SCC 内类型名字典序最小者（路径规范化，同一环只报一种链）
    let start_pos = *cluster
        .iter()
        .min_by(|&&a, &&b| graph.name[a].cmp(&graph.name[b]))
        .unwrap();

    // 自环
    if graph.adj[start_pos].contains(&start_pos) {
        return vec![start_pos];
    }

    // BFS 求 起 → 起 的最短环：记前驱，找一条 起→…→u 且 u→起 的最短路径。
    let mut pred: HashMap<usize, usize> = HashMap::new();
    let mut queue: VecDeque<usize> = VecDeque::new();
    let mut visited: HashSet<usize> = HashSet::new();
    queue.push_back(start_pos);
    visited.insert(start_pos);
    let mut closed_at: Option<usize> = None;
    'bfs: while let Some(v) = queue.pop_front() {
        for &w in &graph.adj[v] {
            if !clusters.contains(&w) {
                continue;
            }
            if w == start_pos {
                // v → 起 闭合成环
                closed_at = Some(v);
                break 'bfs;
            }
            if visited.insert(w) {
                pred.insert(w, v);
                queue.push_back(w);
            }
        }
    }

    let mut path = vec![start_pos];
    if let Some(mut u) = closed_at {
        let mut rev: Vec<usize> = Vec::new();
        while u != start_pos {
            rev.push(u);
            u = *pred.get(&u).unwrap();
        }
        rev.reverse();
        path.extend(rev);
    }
    path
}

/// 把一条环路径渲染成 `账户 → 交易 → 账户` 形式（结尾回到起点，直观呈现闭环）。
fn render_cycle_chain(graph: &RefGraph, path: &[usize]) -> String {
    let mut chain: Vec<&str> = path.iter().map(|&i| graph.name[i].as_str()).collect();
    chain.push(graph.name[path[0]].as_str()); // 回到起点
    chain.join(" → ")
}

/// 收集版（供 `qi doctor` 用）：跑同一套 图→SCC→成环判定，但**只返回**渲染好的
/// 环链列表（如 `["账户 → 交易 → 账户"]`），既不打 stderr 也不受 QI_LINT 开关影响。
/// 无环时返回空 Vec。与 `检测循环引用` 共用底层 `构建图/求scc/是环/环路径/渲染环`，
/// 保证 doctor 报告与编译期警告口径一致。
pub(in crate::codegen::inkwell_gen) fn collect_ref_cycles(symbol: &SymbolTable) -> Vec<String> {
    let graph = build_ref_graph(symbol);
    let sccs = compute_sccs(&graph);

    let mut cycle_chain: Vec<String> = Vec::new();
    for cluster in &sccs {
        if is_cycle_scc(&graph, cluster) {
            let path = find_cycle_path(&graph, cluster);
            cycle_chain.push(render_cycle_chain(&graph, &path));
        }
    }
    cycle_chain.sort();
    cycle_chain.dedup();
    cycle_chain
}

/// 主入口：检测循环引用。按 QI_LINT 模式打警告 / 报错 / 静默。
/// 在 mod.rs 里类型全部登记后、codegen 主体前调用一次。
pub(in crate::codegen::inkwell_gen) fn detect_ref_cycles(
    symbol: &SymbolTable,
) -> Result<(), String> {
    let lint_mode = match read_lint_mode() {
        LintMode::Off => return Ok(()),
        m => m,
    };

    let graph = build_ref_graph(symbol);
    let sccs = compute_sccs(&graph);

    let mut cycle_chain: Vec<String> = Vec::new();
    for cluster in &sccs {
        if is_cycle_scc(&graph, cluster) {
            let path = find_cycle_path(&graph, cluster);
            cycle_chain.push(render_cycle_chain(&graph, &path));
        }
    }
    if cycle_chain.is_empty() {
        return Ok(());
    }

    // 去重（不同 SCC 渲染出相同链的极端情形）+ 稳定排序
    cycle_chain.sort();
    cycle_chain.dedup();

    let prefix = match lint_mode {
        LintMode::Strict => "[环检测] 错误",
        _ => "[环检测] 警告",
    };
    let mut report = String::new();
    for chain in &cycle_chain {
        report.push_str(&format!(
            "{}: 检测到可能的循环引用（引用环 → 内存泄漏）: {}\n",
            prefix, chain
        ));
    }
    report.push_str(
        "  提示: Qi 使用纯引用计数（ARC）回收，无环收集器，引用环上的对象计数永不归零会永久泄漏。\n         考虑把环上回指字段改为弱引用（例如 `弱 父节点: 类型名`），或用整数 id 间接引用打破环。",
    );

    match lint_mode {
        LintMode::Strict => Err(report),
        _ => {
            // 经构建缓存的录制器打出：命中缓存时这条警告会原样重放
            crate::build_cache::emit_warning(&report);
            Ok(())
        }
    }
}
