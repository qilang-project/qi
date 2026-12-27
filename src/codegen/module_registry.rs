//! Module Registry for Qi Language
//!
//! This module provides a registry system for managing standard library modules
//! and their functions, enabling modular imports and namespace resolution.

use std::collections::HashMap;

use super::stdlib_abi::{TENSOR_ABI, TOOL_CONTROL_ABI, WEB_RUNTIME_ABI};

/// Represents a single function in a module
#[derive(Debug, Clone)]
pub struct ModuleFunction {
    /// Function name in Chinese (e.g., "MD5哈希")
    pub name: String,
    /// Corresponding runtime C FFI function name (e.g., "qi_crypto_md5")
    pub runtime_name: String,
    /// Parameter types
    pub param_types: Vec<String>,
    /// Return type
    pub return_type: String,
}

impl ModuleFunction {
    /// Create a new module function
    pub fn new(
        name: impl Into<String>,
        runtime_name: impl Into<String>,
        param_types: Vec<String>,
        return_type: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            runtime_name: runtime_name.into(),
            param_types,
            return_type: return_type.into(),
        }
    }
}

/// Represents a module containing related functions
#[derive(Debug, Clone)]
pub struct Module {
    /// Module name (e.g., "加密")
    pub name: String,
    /// Functions in this module (canonical Chinese names)
    functions: HashMap<String, ModuleFunction>,
    /// Multilingual aliases (English / Traditional Chinese -> canonical name)
    aliases: HashMap<String, String>,
}

impl Module {
    /// Create a new module
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            functions: HashMap::new(),
            aliases: HashMap::new(),
        }
    }

    /// Add a function to this module
    pub fn add_function(&mut self, function: ModuleFunction) {
        self.functions.insert(function.name.clone(), function);
    }

    /// Register an alias pointing to a canonical function name in this module
    pub fn add_alias(&mut self, canonical: &str, alias: &str) {
        if self.functions.contains_key(canonical) && alias != canonical {
            self.aliases
                .insert(alias.to_string(), canonical.to_string());
        }
    }

    /// Get a function by canonical name or multilingual alias
    pub fn get_function(&self, name: &str) -> Option<&ModuleFunction> {
        self.functions
            .get(name)
            .or_else(|| self.aliases.get(name).and_then(|c| self.functions.get(c)))
    }

    /// Check if a function exists (canonical or alias)
    pub fn has_function(&self, name: &str) -> bool {
        self.functions.contains_key(name) || self.aliases.contains_key(name)
    }

    /// Get all canonical function names
    pub fn function_names(&self) -> Vec<&String> {
        self.functions.keys().collect()
    }
}

/// Registry for managing all available modules
#[derive(Debug, Clone)]
pub struct ModuleRegistry {
    /// Registered modules: path -> Module
    /// e.g., "标准库.加密" -> Module
    modules: HashMap<String, Module>,
}

impl ModuleRegistry {
    /// Create a new module registry
    pub fn new() -> Self {
        let mut registry = Self {
            modules: HashMap::new(),
        };
        registry.register_stdlib_modules();
        registry
    }

    /// Register all standard library modules
    fn register_stdlib_modules(&mut self) {
        // Register crypto module (加密模块)
        self.register_crypto_module();

        // Register IO module (IO模块)
        self.register_io_module();

        // Register network module (网络模块)
        self.register_network_module();

        // Register HTTP module (HTTP模块)
        self.register_http_module();

        // Register WebSocket module (WebSocket模块)
        self.register_websocket_module();

        // Register vector module (向量模块)
        self.register_vector_module();
        self.register_local_embed_module();

        // Register tensor module (张量模块：f32 二维张量 + 矩阵乘，训练小模型用)
        self.register_tensor_module();

        // Register data structure modules (数据结构模块)
        self.register_list_module();
        self.register_hashmap_module();

        // Register datetime module (日期时间模块)
        self.register_datetime_module();

        // Register JSON module (JSON模块)
        self.register_json_module();

        // Register MCP Server module (MCP服务器模块)
        self.register_mcp_module();

        // Register MCP Client core module (标准库.MCP客户端)
        self.register_mcp_client_module();

        // Register string module (字符串模块)
        self.register_string_module();

        // Register new standard library modules
        self.register_regex_module();
        self.register_path_module();
        self.register_random_module();
        self.register_env_module();
        self.register_process_module();
        self.register_process_stats_module();
        self.register_csv_module();
        self.register_yaml_module();
        self.register_jwt_module();
        self.register_logger_module();
        self.register_cron_module();
        self.register_subprocess_module();
        self.register_config_module();
        self.register_compress_module();
        self.register_test_module();
        self.register_database_module();
        self.register_redis_module();
        self.register_protobuf_module();
        self.register_grpc_module();
        self.register_web_runtime_module();
        self.register_tls_module();
        self.register_sync_module();
        self.register_cancel_module();
        self.register_task_local_module();
        self.register_mailbox_module();
        self.register_reflect_module();
        self.register_plugin_module();
        self.register_tool_control_module();
        self.register_mem_module();
        self.register_multilingual_aliases();
    }

    /// 为核心标准库模块补充英文与繁体中文函数别名（指向同一底层运行时 FFI 符号，零开销）。
    fn add_module_aliases(&mut self, module_name: &str, aliases: &[(&str, &str)]) {
        let full_key = format!("标准库.{}", module_name);
        for key in [module_name.to_string(), full_key] {
            if let Some(m) = self.modules.get_mut(&key) {
                for &(canonical, alias) in aliases {
                    m.add_alias(canonical, alias);
                }
            }
        }
    }

    fn register_multilingual_aliases(&mut self) {
        self.add_module_aliases(
            "数学",
            &[
                ("指数", "exp"),
                ("自然对数", "ln"),
                ("对数10", "log10"),
                ("对数2", "log2"),
                ("开方", "sqrt"),
                ("开方", "開方"),
                ("立方根", "cbrt"),
                ("幂", "pow"),
                ("幂", "冪"),
                ("绝对值", "abs"),
                ("绝对值", "絕對值"),
                ("向上取整", "ceil"),
                ("向下取整", "floor"),
                ("四舍五入", "round"),
                ("四舍五入", "四捨五入"),
                ("正弦", "sin"),
                ("余弦", "cos"),
                ("余弦", "餘弦"),
                ("正切", "tan"),
                ("反正弦", "asin"),
                ("反余弦", "acos"),
                ("反正切", "atan"),
                ("双曲正切", "tanh"),
                ("最大", "max"),
                ("最小", "min"),
                ("圆周率", "pi"),
                ("圆周率", "圓周率"),
                ("自然常数", "e"),
                ("自然常数", "自然常數"),
            ],
        );

        self.add_module_aliases(
            "输入输出",
            &[
                ("打印", "print"),
                ("打印", "列印"),
                ("打印行", "println"),
                ("打印行", "列印行"),
                ("打印错误行", "eprintln"),
                ("打印错误", "eprint"),
                ("读取文件", "read_file"),
                ("读取文件", "讀取文件"),
                ("读取文件", "讀取檔案"),
                ("写入文件", "write_file"),
                ("写入文件", "寫入文件"),
                ("写入文件", "寫入檔案"),
                ("追加文件", "append_file"),
                ("删除文件", "remove_file"),
                ("删除文件", "刪除文件"),
                ("重命名", "rename"),
                ("文件存在", "exists"),
                ("文件存在", "文件存在"),
                ("文件大小", "file_size"),
                ("创建目录", "mkdir"),
                ("创建目录", "建立目錄"),
                ("删除目录", "rmdir"),
            ],
        );

        self.add_module_aliases(
            "字符串",
            &[
                ("查找", "find"),
                ("子串", "substring"),
                ("字节长度", "byte_len"),
                ("字符数量", "char_count"),
                ("分割", "split"),
                ("替换", "replace"),
                ("替换", "替換"),
                ("去空白", "trim"),
                ("转大写", "to_upper"),
                ("转大写", "轉大寫"),
                ("转小写", "to_lower"),
                ("转小写", "轉小寫"),
                ("包含", "contains"),
                ("开始于", "starts_with"),
                ("开始于", "開始於"),
                ("结束于", "ends_with"),
                ("结束于", "結束於"),
                ("等于", "equals"),
                ("等于", "等於"),
            ],
        );

        self.add_module_aliases(
            "时间",
            &[
                ("现在", "now"),
                ("现在", "現在"),
                ("现在毫秒", "now_ms"),
                ("现在微秒", "now_us"),
                ("现在纳秒", "now_ns"),
                ("格式化", "format"),
                ("格式化本地", "format_local"),
                ("解析", "parse"),
                ("睡眠秒", "sleep_secs"),
                ("睡眠毫秒", "sleep_ms"),
            ],
        );

        self.add_module_aliases(
            "随机",
            &[
                ("生成整数", "int"),
                ("生成整数", "生成整數"),
                ("生成浮点", "float"),
                ("生成浮点", "生成浮點"),
                ("生成布尔", "bool"),
                ("生成字符串", "string"),
                ("UUID", "uuid"),
            ],
        );

        self.add_module_aliases(
            "路径",
            &[
                ("连接", "join"),
                ("连接", "連接"),
                ("文件名", "file_name"),
                ("父目录", "parent"),
                ("扩展名", "extension"),
                ("绝对路径", "abs"),
                ("存在", "exists"),
                ("是目录", "is_dir"),
                ("是文件", "is_file"),
            ],
        );

        self.add_module_aliases(
            "环境",
            &[
                ("获取", "get"),
                ("获取", "獲取"),
                ("设置", "set"),
                ("设置", "設置"),
                ("删除", "remove"),
                ("当前目录", "cwd"),
                ("改变目录", "chdir"),
                ("主目录", "home"),
                ("全部", "all"),
            ],
        );

        self.add_module_aliases(
            "测试",
            &[
                ("断言相等_整数", "assert_eq_int"),
                ("断言相等_整数", "斷言相等_整數"),
                ("断言相等_浮点", "assert_eq_float"),
                ("断言相等_字符串", "assert_eq_str"),
                ("断言相等_字符串", "斷言相等_字串"),
                ("断言真", "assert_true"),
                ("断言真", "斷言真"),
                ("断言假", "assert_false"),
                ("断言假", "斷言假"),
                ("断言不等_整数", "assert_ne_int"),
                ("测试通过", "pass"),
                ("测试通过", "測試通過"),
                ("测试失败", "fail"),
                ("测试失败", "測試失敗"),
            ],
        );

        self.add_module_aliases(
            "进程统计",
            &[
                ("常驻内存字节", "rss_bytes"),
                ("常驻内存字节", "常駐記憶體位元組"),
                ("峰值内存字节", "peak_rss_bytes"),
                ("线程数", "threads"),
                ("运行毫秒", "uptime_ms"),
                ("统计JSON", "stats_json"),
                ("CPU占比", "cpu_percent"),
                ("堆快照JSON", "heap_snapshot_json"),
                ("标记堆基线", "mark_heap_baseline"),
                ("标记堆基线", "標記堆基線"),
                ("堆增量JSON", "heap_diff_json"),
                ("协程转储JSON", "goroutines_json"),
                ("协程转储JSON", "協程轉儲JSON"),
                ("启动诊断服务", "start_debug_server"),
                ("调用栈", "backtrace"),
            ],
        );

        self.add_module_aliases(
            "CSV",
            &[
                ("解析", "parse"),
                ("解析为对象", "parse_objects"),
                ("解析为对象", "解析為物件"),
                ("解析为对象", "解析為對象"),
                ("编码", "encode"),
                ("编码", "編碼"),
                ("读取文件", "read_file"),
                ("读取文件", "讀取文件"),
                ("写入文件", "write_file"),
                ("写入文件", "寫入文件"),
            ],
        );

        self.add_module_aliases(
            "YAML",
            &[
                ("解析", "parse"),
                ("编码", "encode"),
                ("编码", "編碼"),
                ("读取文件", "read_file"),
                ("读取文件", "讀取文件"),
                ("写入文件", "write_file"),
                ("写入文件", "寫入文件"),
            ],
        );

        self.add_module_aliases(
            "JWT",
            &[
                ("签发", "sign"),
                ("签发", "簽發"),
                ("签发算法", "sign_alg"),
                ("签发算法", "簽發演算法"),
                ("验证", "verify"),
                ("验证", "驗證"),
                ("仅解码", "decode_unverified"),
                ("仅解码", "僅解碼"),
            ],
        );

        self.add_module_aliases(
            "日志",
            &[
                ("设置级别", "set_level"),
                ("设置级别", "設定級別"),
                ("设置级别", "設置級別"),
                ("设置格式", "set_format"),
                ("设置格式", "設定格式"),
                ("设置格式", "設置格式"),
                ("设置文件", "set_file"),
                ("设置文件", "設定檔案"),
                ("调试", "debug"),
                ("调试", "除錯"),
                ("信息", "info"),
                ("信息", "資訊"),
                ("警告", "warn"),
                ("错误", "error"),
                ("错误", "錯誤"),
                ("带字段", "with_fields"),
                ("带字段", "帶欄位"),
                ("带字段", "帶字段"),
            ],
        );

        self.add_module_aliases(
            "定时",
            &[
                ("校验", "validate"),
                ("校验", "校驗"),
                ("是否匹配", "matches"),
                ("下次触发秒", "next_secs"),
                ("下次触发秒", "下次觸發秒"),
                ("下次触发文本", "next_text"),
                ("下次触发文本", "下次觸發文本"),
                ("解析详情", "describe"),
                ("解析详情", "解析詳情"),
            ],
        );

        self.add_module_aliases(
            "加密",
            &[
                ("MD5哈希", "md5"),
                ("SHA256哈希", "sha256"),
                ("SHA256字节", "sha256_bytes"),
                ("SHA512哈希", "sha512"),
                ("Base64编码", "base64_encode"),
                ("Base64解码", "base64_decode"),
                ("HMAC_SHA256", "hmac_sha256"),
            ],
        );

        self.add_module_aliases(
            "HTTP",
            &[
                ("获取", "get"),
                ("发送", "post"),
                ("更新", "put"),
                ("删除", "delete"),
            ],
        );

        self.add_module_aliases(
            "正则",
            &[
                ("是否匹配", "is_match"),
                ("查找", "find"),
                ("查找全部", "find_all"),
                ("全部替换", "replace_all"),
                ("切割", "split"),
            ],
        );

        self.add_module_aliases(
            "操作系统",
            &[
                ("获取环境变量", "getenv"),
                ("设置环境变量", "setenv"),
                ("当前目录", "cwd"),
                ("临时目录", "temp_dir"),
                ("CPU核心数", "cpu_count"),
                ("进程ID", "pid"),
                ("退出程序", "exit"),
            ],
        );

        self.add_module_aliases(
            "压缩",
            &[
                ("压缩字符串", "compress_str"),
                ("解压字符串", "decompress_str"),
            ],
        );

        self.add_module_aliases(
            "取消",
            &[
                ("创建", "new"),
                ("带超时", "with_timeout"),
                ("子令牌", "child"),
                ("触发", "cancel"),
                ("已取消", "is_cancelled"),
                ("原因", "reason"),
                ("剩余毫秒", "remaining_ms"),
                ("释放", "drop"),
            ],
        );
    }

    /// 裸内存读写 —— 只给手写 C FFI 用。
    ///
    /// `外部 "c"` 能拿到 malloc 的 指针，C 回调也能收到 `void*`，但在此之前 Qi 侧
    /// 没有任何办法把那块内存里的 i64 取出来 / 放回去（`*p` 只能读偏移 0，且不能赋值）。
    /// qsort 的比较器就卡在这一步，所以补这两个原语。
    ///
    /// 没有边界检查是有意的：基址来自 C，Qi 拿不到那块分配的真实长度，
    /// 补个 长度 参数只是安全的假象。用它就等于接受手写 FFI 的责任。
    fn register_mem_module(&mut self) {
        let mut mem_module = Module::new("内存");
        mem_module.add_function(ModuleFunction::new(
            "读整数",
            "qi_mem_read_i64",
            vec!["指针".to_string(), "整数".to_string()], // 基址, 字节偏移
            "整数",
        ));
        mem_module.add_function(ModuleFunction::new(
            "写整数",
            "qi_mem_write_i64",
            vec!["指针".to_string(), "整数".to_string(), "整数".to_string()], // 基址, 字节偏移, 值
            "空",
        ));
        self.modules.insert("内存".to_string(), mem_module.clone());
        self.modules.insert("标准库.内存".to_string(), mem_module);
    }

    fn register_tool_control_module(&mut self) {
        let mut module = Module::new("工具控制");
        for declaration in TOOL_CONTROL_ABI {
            module.add_function(ModuleFunction::new(
                declaration.qi_name,
                declaration.runtime_name,
                declaration
                    .param_types
                    .iter()
                    .map(|ty| (*ty).to_string())
                    .collect(),
                declaration.return_type,
            ));
        }
        self.modules.insert("工具控制".to_string(), module.clone());
        self.modules.insert("标准库.工具控制".to_string(), module);
    }

    /// 运行时反射注册表（反射）：Qi 程序自省当前系统的中文函数 / 结构体 / 枚举。
    /// 元数据由 codegen 在 main 序言里 qi_reflect_register_* 灌入（见 反射.rs）。
    fn register_reflect_module(&mut self) {
        let mut m = Module::new("反射");
        // 列表：返回 数组<字符串>
        m.add_function(ModuleFunction::new(
            "函数列表",
            "qi_reflect_function_list",
            vec![],
            "字符串数组",
        ));
        m.add_function(ModuleFunction::new(
            "结构体列表",
            "qi_reflect_struct_list",
            vec![],
            "字符串数组",
        ));
        m.add_function(ModuleFunction::new(
            "枚举列表",
            "qi_reflect_enum_list",
            vec![],
            "字符串数组",
        ));
        // 描述文本
        m.add_function(ModuleFunction::new(
            "函数签名",
            "qi_reflect_function_signature",
            vec!["字符串".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "结构体字段",
            "qi_reflect_struct_fields",
            vec!["字符串".to_string()],
            "字符串",
        ));
        // 判定 / 索引遍历
        // 返回整数 1/0（而非布尔）—— 运行时 FFI 按 i64 返回，避免 i1/i64 ABI 错配。
        m.add_function(ModuleFunction::new(
            "有函数",
            "qi_reflect_has_function",
            vec!["字符串".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "函数数量",
            "qi_reflect_function_count",
            vec![],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "函数名",
            "qi_reflect_function_name",
            vec!["整数".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "结构体数量",
            "qi_reflect_struct_count",
            vec![],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "结构体名",
            "qi_reflect_struct_name",
            vec!["整数".to_string()],
            "字符串",
        ));
        self.modules.insert("反射".to_string(), m.clone());
        self.modules.insert("标准库.反射".to_string(), m);
    }

    /// dlopen 插件热加载（插件）：运行中加载 Qi 编的 .so/.dylib、调导出函数、卸载换新版。
    /// 句柄 / 函数指针以不透明整数（i64 位模式）表示，见 plugin_ffi.rs。
    fn register_plugin_module(&mut self) {
        let mut m = Module::new("插件");
        m.add_function(ModuleFunction::new(
            "加载",
            "qi_plugin_load",
            vec!["字符串".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "取函数",
            "qi_plugin_sym",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "调用整数",
            "qi_plugin_call_i64",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "调用无参整数",
            "qi_plugin_call_i64_noarg",
            vec!["整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "调用字符串",
            "qi_plugin_call_str",
            vec!["整数".to_string(), "字符串".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "卸载",
            "qi_plugin_unload",
            vec!["整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "错误",
            "qi_plugin_error",
            vec![],
            "字符串",
        ));
        self.modules.insert("插件".to_string(), m.clone());
        self.modules.insert("标准库.插件".to_string(), m);
    }

    fn register_tls_module(&mut self) {
        let mut tls_module = Module::new("TLS");

        tls_module.add_function(ModuleFunction::new(
            "创建配置",
            "qi_tls_create_config",
            vec!["字符串".to_string(), "字符串".to_string()], // 证书路径, 私钥路径
            "整数",
        ));
        tls_module.add_function(ModuleFunction::new(
            "释放配置",
            "qi_tls_free_config",
            vec!["整数".to_string()],
            "整数",
        ));
        tls_module.add_function(ModuleFunction::new(
            "TLS监听",
            "qi_tls_listen",
            vec![
                "字符串".to_string(),
                "整数".to_string(),
                "整数".to_string(),
                "整数".to_string(),
            ], // host, port, backlog, config_handle
            "整数",
        ));
        tls_module.add_function(ModuleFunction::new(
            "TLS接受连接",
            "qi_tls_accept",
            vec!["整数".to_string()],
            "整数",
        ));
        tls_module.add_function(ModuleFunction::new(
            "TLS读取",
            "qi_tls_read_string",
            vec!["整数".to_string(), "整数".to_string()],
            "字符串",
        ));
        tls_module.add_function(ModuleFunction::new(
            "TLS写入",
            "qi_tls_write_string",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        tls_module.add_function(ModuleFunction::new(
            "TLS关闭",
            "qi_tls_close",
            vec!["整数".to_string()],
            "整数",
        ));
        tls_module.add_function(ModuleFunction::new(
            "TLS服务器关闭",
            "qi_tls_server_close",
            vec!["整数".to_string()],
            "整数",
        ));

        self.modules.insert("TLS".to_string(), tls_module.clone());
        self.modules.insert("标准库.TLS".to_string(), tls_module);

        let mut h2_module = Module::new("HTTP2");
        h2_module.add_function(ModuleFunction::new(
            "运行服务器",
            "qi_h2_serve",
            vec![
                "字符串".to_string(), // 证书路径
                "字符串".to_string(), // 私钥路径
                "字符串".to_string(), // 主机
                "整数".to_string(),   // 端口
                "指针".to_string(),   // 处理函数指针 (处理原始请求)
                "指针".to_string(),   // 应用值指针
            ],
            "整数",
        ));
        self.modules.insert("HTTP2".to_string(), h2_module.clone());
        self.modules.insert("标准库.HTTP2".to_string(), h2_module);

        let mut bytes_module = Module::new("字节切片");
        bytes_module.add_function(ModuleFunction::new(
            "创建",
            "qi_bytes_create",
            vec![],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "创建带容量",
            "qi_bytes_with_capacity",
            vec!["整数".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "从字符串",
            "qi_bytes_from_string",
            vec!["字符串".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "转字符串",
            "qi_bytes_to_string",
            vec!["整数".to_string()],
            "字符串",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "长度",
            "qi_bytes_length",
            vec!["整数".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "获取",
            "qi_bytes_get",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "设置",
            "qi_bytes_set",
            vec!["整数".to_string(), "整数".to_string(), "整数".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "追加字节",
            "qi_bytes_push",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "追加字符串",
            "qi_bytes_push_string",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "追加切片",
            "qi_bytes_extend",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "切片",
            "qi_bytes_slice",
            vec!["整数".to_string(), "整数".to_string(), "整数".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "比较",
            "qi_bytes_compare",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "查找",
            "qi_bytes_find",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "读取文件",
            "qi_bytes_read_file",
            vec!["字符串".to_string()],
            "整数",
        ));

        bytes_module.add_function(ModuleFunction::new(
            "写入文件",
            "qi_bytes_write_file",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        // 追加到文件尾：边收边落盘，不用把整个文件端在内存里
        bytes_module.add_function(ModuleFunction::new(
            "追加到文件",
            "qi_bytes_append_file",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "转十六进制",
            "qi_bytes_to_hex",
            vec!["整数".to_string()],
            "字符串",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "从十六进制",
            "qi_bytes_from_hex",
            vec!["字符串".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "转Base64",
            "qi_bytes_to_base64",
            vec!["整数".to_string()],
            "字符串",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "从Base64",
            "qi_bytes_from_base64",
            vec!["字符串".to_string()],
            "整数",
        ));
        bytes_module.add_function(ModuleFunction::new(
            "释放切片",
            "qi_bytes_free",
            vec!["整数".to_string()],
            "整数",
        ));

        self.modules
            .insert("字节切片".to_string(), bytes_module.clone());
        self.modules
            .insert("标准库.字节切片".to_string(), bytes_module);

        let mut signal_module = Module::new("信号");
        signal_module.add_function(ModuleFunction::new(
            "安装关闭处理",
            "qi_signal_install_shutdown",
            vec![],
            "整数",
        ));
        signal_module.add_function(ModuleFunction::new(
            "应关闭",
            "qi_signal_should_shutdown",
            vec![],
            "整数",
        ));
        signal_module.add_function(ModuleFunction::new(
            "重置",
            "qi_signal_reset",
            vec![],
            "整数",
        ));
        self.modules
            .insert("信号".to_string(), signal_module.clone());
        self.modules
            .insert("标准库.信号".to_string(), signal_module);

        let mut mp_module = Module::new("多段表单");
        mp_module.add_function(ModuleFunction::new(
            "解析",
            "qi_multipart_parse",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        mp_module.add_function(ModuleFunction::new(
            "提取边界",
            "qi_multipart_extract_boundary",
            vec!["字符串".to_string()],
            "字符串",
        ));
        mp_module.add_function(ModuleFunction::new(
            "数量",
            "qi_multipart_count",
            vec!["整数".to_string()],
            "整数",
        ));
        mp_module.add_function(ModuleFunction::new(
            "字段名",
            "qi_multipart_name",
            vec!["整数".to_string(), "整数".to_string()],
            "字符串",
        ));
        mp_module.add_function(ModuleFunction::new(
            "文件名",
            "qi_multipart_filename",
            vec!["整数".to_string(), "整数".to_string()],
            "字符串",
        ));
        mp_module.add_function(ModuleFunction::new(
            "内容类型",
            "qi_multipart_content_type",
            vec!["整数".to_string(), "整数".to_string()],
            "字符串",
        ));
        mp_module.add_function(ModuleFunction::new(
            "主体",
            "qi_multipart_body",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        mp_module.add_function(ModuleFunction::new(
            "释放",
            "qi_multipart_free",
            vec!["整数".to_string()],
            "整数",
        ));
        self.modules
            .insert("多段表单".to_string(), mp_module.clone());
        self.modules
            .insert("标准库.多段表单".to_string(), mp_module);
    }

    /// 标准库.张量 —— 签名全在 stdlib_abi::TENSOR_ABI（ABI 一致性测试读同一张表）
    fn register_tensor_module(&mut self) {
        let mut tensor_module = Module::new("张量");
        for declaration in TENSOR_ABI {
            tensor_module.add_function(ModuleFunction::new(
                declaration.qi_name,
                declaration.runtime_name,
                declaration
                    .param_types
                    .iter()
                    .map(|ty| (*ty).to_string())
                    .collect(),
                declaration.return_type,
            ));
        }
        self.modules
            .insert("张量".to_string(), tensor_module.clone());
        self.modules
            .insert("标准库.张量".to_string(), tensor_module);
    }

    fn register_web_runtime_module(&mut self) {
        let mut web_module = Module::new("Web运行时");

        for declaration in WEB_RUNTIME_ABI {
            web_module.add_function(ModuleFunction::new(
                declaration.qi_name,
                declaration.runtime_name,
                declaration
                    .param_types
                    .iter()
                    .map(|ty| (*ty).to_string())
                    .collect(),
                declaration.return_type,
            ));
        }

        // 调用一个 ptr→ptr 的 handler 时用 catch_unwind 包裹；panic 时返回 0/null
        web_module.add_function(ModuleFunction::new(
            "安全调用处理器",
            "qi_web_call_handler_safe",
            vec!["指针".to_string(), "指针".to_string()], // handler 函数指针, 上下文指针
            "指针",                                       // 响应指针（panic 时为 null）
        ));

        web_module.add_function(ModuleFunction::new(
            "安全处理请求",
            "qi_web_safe_process_request",
            vec!["指针".to_string(), "指针".to_string(), "字符串".to_string()],
            "字符串", // panic 时返回预制 500 响应
        ));

        web_module.add_function(ModuleFunction::new(
            "测试_故意panic",
            "qi_web_panic_for_test",
            vec![],
            "整数",
        ));

        // 一次性 HTTP/1.1 响应序列化：避免 qi 端 8 次字符串 + 拼接 + 字节池往返
        web_module.add_function(ModuleFunction::new(
            "序列化响应",
            "qi_runtime_serialize_http_response",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数", // 字节切片句柄
        ));

        // HTTP 请求解析 fast path —— 替代 qi 端 13 次 字符串::子串/查找
        web_module.add_function(ModuleFunction::new(
            "解析请求字节",
            "qi_web_parse_request_bytes",
            vec!["整数".to_string()],
            "整数", // 不透明 RequestParts 指针
        ));
        web_module.add_function(ModuleFunction::new(
            "解析请求字符串",
            "qi_web_parse_request_cstr",
            vec!["字符串".to_string()],
            "整数",
        ));
        web_module.add_function(ModuleFunction::new(
            "请求方法",
            "qi_web_request_method",
            vec!["整数".to_string()],
            "字符串",
        ));
        web_module.add_function(ModuleFunction::new(
            "请求路径",
            "qi_web_request_path",
            vec!["整数".to_string()],
            "字符串",
        ));
        web_module.add_function(ModuleFunction::new(
            "请求查询",
            "qi_web_request_query",
            vec!["整数".to_string()],
            "字符串",
        ));
        web_module.add_function(ModuleFunction::new(
            "请求头部",
            "qi_web_request_headers",
            vec!["整数".to_string()],
            "字符串",
        ));
        web_module.add_function(ModuleFunction::new(
            "请求主体",
            "qi_web_request_body",
            vec!["整数".to_string()],
            "字符串",
        ));
        web_module.add_function(ModuleFunction::new(
            "释放请求",
            "qi_web_request_parts_free",
            vec!["整数".to_string()],
            "整数", // 实际返回 0 — 用 整数 避开 void-call 赋值问题
        ));

        // 预解析的 keep-alive 标志（HTTP/1.1 默认 1 除非 Connection: close）
        web_module.add_function(ModuleFunction::new(
            "请求保持连接",
            "qi_web_request_keep_alive",
            vec!["整数".to_string()],
            "整数",
        ));

        // 一次性序列化 + 自动 Connection 头
        web_module.add_function(ModuleFunction::new(
            "序列化响应保持",
            "qi_runtime_serialize_http_response_ka",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
            ],
            "整数",
        ));

        // 缓存体：预构建完整 HTTP 响应（ka/close 两变体）注册为持久字节，
        // handler 用 X-Qi-Cached-Body 标记头引用 → 每请求零分配零拷贝直发。
        // (body, content_type) → 体id（>0；失败 -1）
        web_module.add_function(ModuleFunction::new(
            "缓存体注册",
            "qi_web_cache_body_register",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));

        // 路由 Rust 镜像表 —— 注册时同步推一份；匹配走 Rust
        web_module.add_function(ModuleFunction::new(
            "路由注册",
            "qi_web_router_register",
            vec![
                "字符串".to_string(), // method
                "字符串".to_string(), // path
                "整数".to_string(),   // handler index
            ],
            "整数", // 0 ok / -1 unknown method / -2 param conflict
        ));
        web_module.add_function(ModuleFunction::new(
            "路由匹配",
            "qi_web_router_match",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数", // *mut MatchResult，0 = 路径不存在
        ));
        web_module.add_function(ModuleFunction::new(
            "匹配处理器",
            "qi_web_match_handler",
            vec!["整数".to_string()],
            "整数",
        ));
        web_module.add_function(ModuleFunction::new(
            "匹配路径命中",
            "qi_web_match_path_hit",
            vec!["整数".to_string()],
            "整数",
        ));
        web_module.add_function(ModuleFunction::new(
            "匹配参数",
            "qi_web_match_params",
            vec!["整数".to_string()],
            "字符串",
        ));
        web_module.add_function(ModuleFunction::new(
            "匹配方法掩码",
            "qi_web_match_method_mask",
            vec!["整数".to_string()],
            "整数",
        ));
        web_module.add_function(ModuleFunction::new(
            "匹配释放",
            "qi_web_match_free",
            vec!["整数".to_string()],
            "整数",
        ));

        // 一次 alloc 构建 请求标识文本（替代 prefix + "-" + int_to_string 三步链）
        web_module.add_function(ModuleFunction::new(
            "构建请求标识",
            "qi_web_build_request_id",
            vec!["字符串".to_string(), "整数".to_string()],
            "字符串",
        ));

        self.modules
            .insert("Web运行时".to_string(), web_module.clone());
        self.modules
            .insert("标准库.Web运行时".to_string(), web_module);
    }

    /// Register the crypto module
    fn register_crypto_module(&mut self) {
        let mut crypto_module = Module::new("加密");

        // MD5哈希
        crypto_module.add_function(ModuleFunction::new(
            "MD5哈希",
            "qi_crypto_md5",
            vec!["字符串".to_string()],
            "字符串",
        ));

        // SHA256哈希
        crypto_module.add_function(ModuleFunction::new(
            "SHA256哈希",
            "qi_crypto_sha256",
            vec!["字符串".to_string()],
            "字符串",
        ));

        // SHA256字节：直接对字节切片句柄算，二进制安全
        crypto_module.add_function(ModuleFunction::new(
            "SHA256字节",
            "qi_crypto_sha256_bytes",
            vec!["整数".to_string()],
            "字符串",
        ));

        // SHA512哈希
        crypto_module.add_function(ModuleFunction::new(
            "SHA512哈希",
            "qi_crypto_sha512",
            vec!["字符串".to_string()],
            "字符串",
        ));

        // Base64编码
        crypto_module.add_function(ModuleFunction::new(
            "Base64编码",
            "qi_crypto_base64_encode",
            vec!["字符串".to_string()],
            "字符串",
        ));

        // Base64解码
        crypto_module.add_function(ModuleFunction::new(
            "Base64解码",
            "qi_crypto_base64_decode",
            vec!["字符串".to_string()],
            "字符串",
        ));

        // HMAC_SHA256 / HMAC_SHA384 / HMAC_SHA512
        crypto_module.add_function(ModuleFunction::new(
            "HMAC_SHA256",
            "qi_crypto_hmac_sha256",
            vec!["字符串".to_string(), "字符串".to_string()],
            "字符串",
        ));
        crypto_module.add_function(ModuleFunction::new(
            "HMAC_SHA384",
            "qi_crypto_hmac_sha384",
            vec!["字符串".to_string(), "字符串".to_string()],
            "字符串",
        ));
        crypto_module.add_function(ModuleFunction::new(
            "HMAC_SHA512",
            "qi_crypto_hmac_sha512",
            vec!["字符串".to_string(), "字符串".to_string()],
            "字符串",
        ));

        // Register module with both Chinese and path formats
        self.modules
            .insert("加密".to_string(), crypto_module.clone());
        self.modules
            .insert("标准库.加密".to_string(), crypto_module);
    }

    /// Register the IO module
    fn register_io_module(&mut self) {
        let mut io_module = Module::new("输入输出");

        // 打印函数 - 也作为内置函数可用，但也支持通过模块调用
        io_module.add_function(ModuleFunction::new(
            "打印",
            "qi_runtime_print",
            vec!["字符串".to_string()],
            "i32", // qi_runtime_print returns i32
        ));

        io_module.add_function(ModuleFunction::new(
            "打印行",
            "qi_runtime_println",
            vec!["字符串".to_string()],
            "i32", // qi_runtime_println returns i32
        ));

        // 往 stderr 写。以前整张表里一个 stderr 出口都没有 —— 程序想把诊断和
        // 正常输出分开（管道下游只吃 stdout 的场景尤其需要）根本做不到。
        // 用 qi 写标准库之后这变成硬需求：Rust 版标准库到处用 eprintln! 打
        // 「返回了 0.0 但那是防御值」这类警告，没有这个口子就只能把警告丢掉。
        io_module.add_function(ModuleFunction::new(
            "打印错误行",
            "qi_io_eprintln",
            vec!["字符串".to_string()],
            "i32",
        ));

        io_module.add_function(ModuleFunction::new(
            "打印错误",
            "qi_io_eprint",
            vec!["字符串".to_string()],
            "i32",
        ));

        io_module.add_function(ModuleFunction::new(
            "读取行",
            "qi_io_read_stdin_line",
            vec![],
            "字符串",
        ));

        // 文件操作函数
        io_module.add_function(ModuleFunction::new(
            "读取文件",
            "qi_io_read_file",
            vec!["字符串".to_string()],
            "字符串",
        ));

        io_module.add_function(ModuleFunction::new(
            "写入文件",
            "qi_io_write_file",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数", // Returns 0 or 1 as i64
        ));

        io_module.add_function(ModuleFunction::new(
            "追加文件",
            "qi_io_append_file",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数", // Returns 0 or 1 as i64
        ));

        io_module.add_function(ModuleFunction::new(
            "删除文件",
            "qi_io_delete_file",
            vec!["字符串".to_string()],
            "整数", // Returns 0 or 1 as i64
        ));

        // 重命名 / 移动：上传要「先落临时文件、收完再挪到正式位置」
        io_module.add_function(ModuleFunction::new(
            "重命名",
            "qi_io_rename",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));
        io_module.add_function(ModuleFunction::new(
            "创建文件",
            "qi_io_create_file",
            vec!["字符串".to_string()],
            "整数", // Returns 0 or 1 as i64
        ));

        io_module.add_function(ModuleFunction::new(
            "文件存在",
            "qi_io_file_exists",
            vec!["字符串".to_string()],
            "整数", // Returns 0 or 1 as i64
        ));

        io_module.add_function(ModuleFunction::new(
            "文件大小",
            "qi_io_file_size",
            vec!["字符串".to_string()],
            "整数",
        ));

        io_module.add_function(ModuleFunction::new(
            "创建符号链接",
            "qi_io_symlink",
            vec!["字符串".to_string(), "字符串".to_string()], // 目标, 链接路径
            "整数",
        ));
        io_module.add_function(ModuleFunction::new(
            "创建目录",
            "qi_io_create_dir",
            vec!["字符串".to_string()],
            "整数", // Returns 0 or 1 as i64
        ));

        io_module.add_function(ModuleFunction::new(
            "删除目录",
            "qi_io_delete_dir",
            vec!["字符串".to_string()],
            "整数", // Returns 0 or 1 as i64
        ));

        // Register module with both Chinese and path formats
        self.modules
            .insert("输入输出".to_string(), io_module.clone());
        self.modules
            .insert("标准库.输入输出".to_string(), io_module);
    }

    /// Register the network module
    fn register_network_module(&mut self) {
        let mut network_module = Module::new("网络");

        // TCP 连接函数
        network_module.add_function(ModuleFunction::new(
            "TCP连接",
            "qi_network_tcp_connect",
            vec!["字符串".to_string(), "整数".to_string(), "整数".to_string()], // 主机, 端口, 超时(毫秒)
            "整数",                                                             // 返回连接句柄
        ));

        network_module.add_function(ModuleFunction::new(
            "TCP读取",
            "qi_network_tcp_read_string",
            vec!["整数".to_string(), "整数".to_string()], // 句柄, 缓冲区大小
            "字符串",                                     // 返回读取的字符串
        ));

        network_module.add_function(ModuleFunction::new(
            "TCP写入",
            "qi_network_tcp_write_string",
            vec!["整数".to_string(), "字符串".to_string()], // 句柄, 数据字符串
            "整数",                                         // 返回写入字节数
        ));

        network_module.add_function(ModuleFunction::new(
            "TCP关闭",
            "qi_network_tcp_close",
            vec!["整数".to_string()], // 句柄
            "整数",                   // 返回成功/失败
        ));

        network_module.add_function(ModuleFunction::new(
            "TCP刷新",
            "qi_network_tcp_flush",
            vec!["整数".to_string()], // 句柄
            "整数",                   // 返回成功/失败
        ));

        network_module.add_function(ModuleFunction::new(
            "解析主机",
            "qi_network_resolve_host",
            vec!["字符串".to_string()], // 主机名
            "字符串",                   // 返回 IP 地址
        ));

        network_module.add_function(ModuleFunction::new(
            "端口可用",
            "qi_network_port_available",
            vec!["整数".to_string()], // 端口
            "整数",                   // 返回 1 可用，0 不可用
        ));

        network_module.add_function(ModuleFunction::new(
            "获取本机IP",
            "qi_network_get_local_ip",
            vec![],   // 无参数
            "字符串", // 返回本机 IP
        ));

        // TCP Server functions
        network_module.add_function(ModuleFunction::new(
            "TCP监听",
            "qi_network_tcp_listen",
            vec!["字符串".to_string(), "整数".to_string(), "整数".to_string()], // 主机, 端口, 队列大小
            "整数",                                                             // 返回服务器句柄
        ));

        network_module.add_function(ModuleFunction::new(
            "TCP接受连接",
            "qi_network_tcp_accept",
            vec!["整数".to_string()], // 服务器句柄
            "整数",                   // 返回客户端句柄
        ));

        network_module.add_function(ModuleFunction::new(
            "TCP服务器关闭",
            "qi_network_tcp_server_close",
            vec!["整数".to_string()], // 服务器句柄
            "整数",                   // 返回成功/失败
        ));

        network_module.add_function(ModuleFunction::new(
            "TCP设置非阻塞",
            "qi_network_tcp_listener_set_nonblocking",
            vec!["整数".to_string(), "整数".to_string()], // 服务器句柄, 0/1
            "整数",
        ));

        // 真 M:N 异步服务器：runtime 接管整个 accept 循环 + 每条连接的 IO。
        // 完整性检测在 Rust 侧内联，不再调 Qi 回调。
        // (服务器句柄, 处理函数, 应用值指针) -> 0 成功 / -1 错误
        network_module.add_function(ModuleFunction::new(
            "异步服务",
            "qi_runtime_async_serve",
            vec!["整数".to_string(), "ptr".to_string(), "ptr".to_string()],
            "整数",
        ));

        // 空闲连接不占线程、处理函数跑在普通线程上（可以阻塞、流式写、开协程）。
        // (服务器句柄, 处理函数, 接管函数, 应用值, 主体上限) -> 0 正常结束 / -1 错误
        // 接管函数 (应用值, 客户端句柄, 已读字节) 收走要升级协议的连接，由它负责关闭
        network_module.add_function(ModuleFunction::new(
            "服务连接",
            "qi_network_serve_connections",
            vec![
                "整数".to_string(),
                "ptr".to_string(),
                "ptr".to_string(),
                "ptr".to_string(),
                "整数".to_string(),
            ],
            "整数",
        ));

        network_module.add_function(ModuleFunction::new(
            "TCP读取字节",
            "qi_network_tcp_read_bytes",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        network_module.add_function(ModuleFunction::new(
            "TCP写入字节",
            "qi_network_tcp_write_bytes",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));

        // 异步 TCP IO — 返回 未来<整数>，用 等待 关键字消费
        network_module.add_function(ModuleFunction::new(
            "异步TCP连接",
            "qi_network_async_tcp_connect",
            vec!["字符串".to_string(), "整数".to_string()],
            "未来<整数>",
        ));
        network_module.add_function(ModuleFunction::new(
            "异步TCP读取字节",
            "qi_network_async_tcp_read_bytes",
            vec!["整数".to_string(), "整数".to_string()],
            "未来<整数>",
        ));
        network_module.add_function(ModuleFunction::new(
            "异步TCP写入字节",
            "qi_network_async_tcp_write_bytes",
            vec!["整数".to_string(), "整数".to_string()],
            "未来<整数>",
        ));
        network_module.add_function(ModuleFunction::new(
            "异步TCP关闭",
            "qi_network_async_tcp_close",
            vec!["整数".to_string()],
            "整数",
        ));
        network_module.add_function(ModuleFunction::new(
            "异步TCP监听",
            "qi_network_async_tcp_listen",
            vec!["字符串".to_string(), "整数".to_string()],
            "未来<整数>",
        ));
        network_module.add_function(ModuleFunction::new(
            "异步TCP接受",
            "qi_network_async_tcp_accept",
            vec!["整数".to_string()],
            "未来<整数>",
        ));
        network_module.add_function(ModuleFunction::new(
            "异步TCP监听关闭",
            "qi_network_async_tcp_listener_close",
            vec!["整数".to_string()],
            "整数",
        ));

        // UDP functions
        network_module.add_function(ModuleFunction::new(
            "UDP绑定",
            "qi_network_udp_bind",
            vec!["字符串".to_string(), "整数".to_string()], // 主机, 端口
            "整数",                                         // 返回 UDP 套接字句柄
        ));

        network_module.add_function(ModuleFunction::new(
            "UDP发送到",
            "qi_network_udp_send_string",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
            ], // 句柄, 消息, 目标主机, 目标端口
            "整数", // 返回发送字节数
        ));

        network_module.add_function(ModuleFunction::new(
            "UDP接收",
            "qi_network_udp_recv_string",
            vec!["整数".to_string(), "整数".to_string()], // 句柄, 缓冲区大小
            "字符串",                                     // 返回接收到的数据
        ));

        network_module.add_function(ModuleFunction::new(
            "UDP关闭",
            "qi_network_udp_close",
            vec!["整数".to_string()], // 句柄
            "整数",                   // 返回成功/失败
        ));

        network_module.add_function(ModuleFunction::new(
            "UDP设置超时",
            "qi_network_udp_set_timeout",
            vec!["整数".to_string(), "整数".to_string()], // 句柄, 超时毫秒
            "整数",                                       // 返回成功/失败
        ));

        network_module.add_function(ModuleFunction::new(
            "UDP设置广播",
            "qi_network_udp_set_broadcast",
            vec!["整数".to_string(), "整数".to_string()], // 句柄, 启用(1)/禁用(0)
            "整数",                                       // 返回成功/失败
        ));

        // Register module with both Chinese and path formats
        self.modules
            .insert("网络".to_string(), network_module.clone());
        self.modules
            .insert("标准库.网络".to_string(), network_module);
    }

    /// Register the HTTP module
    fn register_http_module(&mut self) {
        let mut http_module = Module::new("HTTP");

        // 基本 HTTP 请求方法 (使用全中文函数名)
        http_module.add_function(ModuleFunction::new(
            "获取",
            "qi_http_get",
            vec!["字符串".to_string()], // URL
            "字符串",                   // 返回响应体
        ));

        http_module.add_function(ModuleFunction::new(
            "发送",
            "qi_http_post",
            vec!["字符串".to_string(), "字符串".to_string()], // URL, 请求体
            "字符串",                                         // 返回响应体
        ));

        http_module.add_function(ModuleFunction::new(
            "更新",
            "qi_http_put",
            vec!["字符串".to_string(), "字符串".to_string()], // URL, 请求体
            "字符串",                                         // 返回响应体
        ));

        http_module.add_function(ModuleFunction::new(
            "删除",
            "qi_http_delete",
            vec!["字符串".to_string()], // URL
            "字符串",                   // 返回响应体
        ));

        http_module.add_function(ModuleFunction::new(
            "请求头",
            "qi_http_head",
            vec!["字符串".to_string()], // URL
            "字符串",                   // 返回状态信息
        ));

        http_module.add_function(ModuleFunction::new(
            "修补",
            "qi_http_patch",
            vec!["字符串".to_string(), "字符串".to_string()], // URL, 请求体
            "字符串",                                         // 返回响应体
        ));

        http_module.add_function(ModuleFunction::new(
            "选项",
            "qi_http_options",
            vec!["字符串".to_string()], // URL
            "字符串",                   // 返回响应体
        ));

        http_module.add_function(ModuleFunction::new(
            "请求",
            "qi_http_request",
            vec![
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "字符串",
        ));

        // 高级请求构建器
        http_module.add_function(ModuleFunction::new(
            "创建请求",
            "qi_http_request_create",
            vec!["字符串".to_string(), "字符串".to_string()], // 方法, URL
            "整数",                                           // 返回请求句柄
        ));

        http_module.add_function(ModuleFunction::new(
            "设置请求头",
            "qi_http_request_set_header",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 句柄, 名称, 值
            "整数", // 返回成功/失败
        ));

        http_module.add_function(ModuleFunction::new(
            "设置请求体",
            "qi_http_request_set_body",
            vec!["整数".to_string(), "字符串".to_string()], // 句柄, 请求体
            "整数",                                         // 返回成功/失败
        ));

        // 名字不带单位太容易写错：`设置超时(请求, 180)` 看着像 180 秒，
        // 实际是 180 毫秒 —— 请求秒挂，报的还是笼统的 "error sending request"，
        // 完全看不出是超时。所以补一个把单位写进名字的别名，老名字保留兼容。
        http_module.add_function(ModuleFunction::new(
            "设置超时",
            "qi_http_request_set_timeout",
            vec!["整数".to_string(), "整数".to_string()], // 句柄, 超时(毫秒)
            "整数",                                       // 返回成功/失败
        ));
        http_module.add_function(ModuleFunction::new(
            "设置超时毫秒",
            "qi_http_request_set_timeout",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        http_module.add_function(ModuleFunction::new(
            "设置超时秒",
            "qi_http_request_set_timeout_secs",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));

        http_module.add_function(ModuleFunction::new(
            "执行请求",
            "qi_http_request_execute",
            vec!["整数".to_string()], // 句柄
            "字符串",                 // 返回响应体
        ));

        http_module.add_function(ModuleFunction::new(
            "获取状态码",
            "qi_http_get_status",
            vec!["字符串".to_string()], // URL
            "整数",                     // 返回状态码
        ));

        // 下载二进制到文件。
        //
        // 上面那些（获取/执行请求…）返回的都是 `字符串`，二进制过一遍 UTF-8
        // 必坏 —— wav/mp3/图片/模型权重一个都下不了。这个函数把响应体按
        // **字节**落盘，中间不做编码转换。
        //
        // 返回写入的字节数；失败返回负数（见 runtime 侧 qi_http_download_file）。
        // ── 流式读 ──────────────────────────────────────────────
        //
        // 上面那一票（获取/发送/执行请求…）都是「等响应体整个收完再返回」。
        // SSE、chunked 长响应、大文件在那套接口下根本表达不出来 —— SSE 永远
        // 不关连接，等于永远不返回。
        //
        // 这一组把响应体按到达顺序交出来，**分帧留给 qi 写**（SSE 就是按
        // \n\n 切、剥 "data: " 前缀，纯文本处理，没理由在 Rust 里）。
        // 实现见 qi-runtime/src/io/http_stream_ffi.rs。
        http_module.add_function(ModuleFunction::new(
            "打开流",
            "qi_http_stream_open",
            vec![
                "字符串".to_string(), // 方法 GET/POST/...
                "字符串".to_string(), // URL
                "字符串".to_string(), // 请求头 JSON 对象，可空串
                "字符串".to_string(), // 请求体，可空串
                "整数".to_string(),   // 连接超时毫秒，<=0 用默认 30 秒
                "整数".to_string(),   // 总时限毫秒，<=0 不限（SSE 常态）
            ],
            "整数", // 正数句柄；-1 参数无效 / -2 构建失败 / -3 连不上
        ));

        http_module.add_function(ModuleFunction::new(
            "流状态码",
            "qi_http_stream_status",
            vec!["整数".to_string()],
            "整数",
        ));

        http_module.add_function(ModuleFunction::new(
            "流响应头",
            "qi_http_stream_headers",
            vec!["整数".to_string()],
            "字符串", // JSON 对象，头名小写
        ));

        // 读一块文本。结尾不完整的多字节字符会留到下次，不会交出半个汉字。
        http_module.add_function(ModuleFunction::new(
            "读取流",
            "qi_http_stream_read",
            vec!["整数".to_string(), "整数".to_string()], // 句柄, 超时毫秒
            "字符串",
        ));

        // 读一块原始字节，不做任何解码（下载文件 / 二进制协议用）。
        http_module.add_function(ModuleFunction::new(
            "读取流字节",
            "qi_http_stream_read_bytes",
            vec!["整数".to_string(), "整数".to_string()],
            "整数", // 字节切片句柄；0 表示没读到
        ));

        // 「读到空串」本身有歧义（超时？结束？真的空块？），所以状态单独问。
        // 0 有数据 / 1 超时 / 2 结束 / 3 出错 / 4 无此流
        http_module.add_function(ModuleFunction::new(
            "流状态",
            "qi_http_stream_state",
            vec!["整数".to_string()],
            "整数",
        ));

        http_module.add_function(ModuleFunction::new(
            "流错误",
            "qi_http_stream_error",
            vec!["整数".to_string()],
            "字符串",
        ));

        http_module.add_function(ModuleFunction::new(
            "关闭流",
            "qi_http_stream_close",
            vec!["整数".to_string()],
            "整数",
        ));

        http_module.add_function(ModuleFunction::new(
            "下载文件",
            "qi_http_download_file",
            vec!["字符串".to_string(), "字符串".to_string()], // 网址, 落盘路径
            "整数",                                           // 返回写入字节数；负数为错误
        ));

        // 执行已构建的请求，响应体按字节写文件。
        //
        // 跟 下载文件 的区别：那个只做 GET，这个复用 创建请求/设置请求头/
        // 设置请求体 攒出来的完整请求 —— 本地 TTS 那类「POST 一段 JSON 换回
        // 一段音频」的接口只能走这条。
        http_module.add_function(ModuleFunction::new(
            "执行请求到文件",
            "qi_http_request_execute_to_file",
            vec!["整数".to_string(), "字符串".to_string()], // 请求句柄, 落盘路径
            "整数",                                         // 返回写入字节数；负数为错误
        ));

        // HTTP 服务器功能
        http_module.add_function(ModuleFunction::new(
            "创建服务器",
            "qi_http_server_create",
            vec!["字符串".to_string(), "整数".to_string()], // 主机, 端口
            "整数",                                         // 返回服务器句柄
        ));

        http_module.add_function(ModuleFunction::new(
            "处理请求",
            "qi_http_server_handle_request",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()], // 服务器句柄, 响应体, 状态码
            "字符串", // 返回请求信息 "方法|路径|请求体"
        ));

        http_module.add_function(ModuleFunction::new(
            "接受连接",
            "qi_http_server_accept",
            vec!["整数".to_string()], // 服务器句柄
            "字符串",                 // 返回完整HTTP请求
        ));

        http_module.add_function(ModuleFunction::new(
            "关闭服务器",
            "qi_http_server_close",
            vec!["整数".to_string()], // 服务器句柄
            "整数",                   // 返回成功/失败
        ));

        // Register module with both Chinese and path formats
        self.modules.insert("HTTP".to_string(), http_module.clone());
        self.modules.insert("标准库.HTTP".to_string(), http_module);
    }

    /// Register the WebSocket module
    fn register_websocket_module(&mut self) {
        let mut ws_module = Module::new("WebSocket");

        // WebSocket客户端连接。ws:// 明文，wss:// 走 TLS（rustls + 内置根证书；
        // 内网/自签 CA 用环境变量 QI_TLS_CA_FILE 指一个 PEM 追加信任）
        ws_module.add_function(ModuleFunction::new(
            "连接",
            "qi_websocket_connect",
            vec!["字符串".to_string()], // URL (ws:// 或 wss://host:port/path)
            "整数",                     // 返回连接句柄，<0 表示失败
        ));

        // 带自定义请求头连接：头是 JSON 对象 {"Authorization":"Bearer …"}。
        // 实时语音（OpenAI Realtime / 百炼 qwen-omni）、MCP over wss 都在
        // **握手阶段**用 Authorization 头鉴权，浏览器设不了，所以必须由服务端连。
        ws_module.add_function(ModuleFunction::new(
            "连接带头",
            "qi_websocket_connect_headers",
            vec!["字符串".to_string(), "字符串".to_string()], // URL, 头JSON
            "整数",
        ));

        // WebSocket服务端接受连接（升级HTTP连接为WebSocket）
        ws_module.add_function(ModuleFunction::new(
            "接受升级",
            "qi_websocket_accept",
            vec!["字符串".to_string(), "整数".to_string()], // host, port
            "整数",                                         // 返回连接句柄，-1表示失败
        ));

        // 发送文本消息
        ws_module.add_function(ModuleFunction::new(
            "发送文本",
            "qi_websocket_send_text",
            vec!["整数".to_string(), "字符串".to_string()], // 句柄, 消息
            "整数",                                         // 返回0成功，-1失败
        ));

        // 接收文本消息
        ws_module.add_function(ModuleFunction::new(
            "接收文本",
            "qi_websocket_recv_text",
            vec!["整数".to_string()], // 句柄
            "字符串",                 // 返回接收到的消息
        ));

        // 带超时的接收：最多等 N 毫秒。返回空串时用 已连接() 区分「超时」和「断开」。
        // 有了它，连接循环才能在等客户端的间隙腾出手来干服务端自己的活
        // （查邮箱、跑定时器），也就是 Phoenix 的 handle_info 那条路。
        ws_module.add_function(ModuleFunction::new(
            "接收文本超时",
            "qi_websocket_recv_text_timeout",
            vec!["整数".to_string(), "整数".to_string()], // 句柄, 超时毫秒
            "字符串",
        ));

        // 发送二进制数据
        ws_module.add_function(ModuleFunction::new(
            "发送二进制",
            "qi_websocket_send_binary",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()], // 句柄, 数据指针, 长度
            "整数",                                                             // 返回0成功，-1失败
        ));

        // 发送Ping帧
        ws_module.add_function(ModuleFunction::new(
            "发送心跳",
            "qi_websocket_ping",
            vec!["整数".to_string()], // 句柄
            "整数",                   // 返回0成功，-1失败
        ));

        // 关闭连接
        ws_module.add_function(ModuleFunction::new(
            "关闭",
            "qi_websocket_close",
            vec!["整数".to_string(), "整数".to_string(), "字符串".to_string()], // 句柄, 状态码, 原因
            "整数",                                                             // 返回0成功，-1失败
        ));

        // 检查连接状态
        ws_module.add_function(ModuleFunction::new(
            "已连接",
            "qi_websocket_is_connected",
            vec!["整数".to_string()], // 句柄
            "整数",                   // 返回1已连接，0未连接
        ));

        // 检查是否为WebSocket升级请求
        ws_module.add_function(ModuleFunction::new(
            "是升级请求",
            "qi_websocket_is_upgrade_request",
            vec!["字符串".to_string()], // HTTP请求头
            "整数",                     // 返回1是，0否
        ));

        // 获取客户端的WebSocket Key
        ws_module.add_function(ModuleFunction::new(
            "获取客户端密钥",
            "qi_websocket_get_client_key",
            vec!["字符串".to_string()], // HTTP请求头
            "字符串",                   // 返回Sec-WebSocket-Key
        ));

        // 创建WebSocket升级响应
        ws_module.add_function(ModuleFunction::new(
            "创建升级响应",
            "qi_websocket_create_upgrade_response",
            vec!["字符串".to_string()], // 客户端密钥
            "字符串",                   // 返回完整的HTTP升级响应
        ));

        // 释放字符串内存
        ws_module.add_function(ModuleFunction::new(
            "释放字符串",
            "qi_websocket_free_string",
            vec!["字符串".to_string()], // 字符串指针
            "空",
        ));

        // 将TCP连接注册为WebSocket连接
        ws_module.add_function(ModuleFunction::new(
            "注册TCP连接",
            "qi_websocket_register_tcp",
            vec!["整数".to_string(), "整数".to_string()], // TCP文件描述符, 是否服务器端(1/0)
            "整数",                                       // 返回WebSocket句柄
        ));

        // 注销WebSocket连接（不关闭底层TCP）
        ws_module.add_function(ModuleFunction::new(
            "注销连接",
            "qi_websocket_unregister",
            vec!["整数".to_string()], // WebSocket句柄
            "整数",                   // 返回1成功，0失败
        ));

        // Register module with both Chinese and path formats
        self.modules
            .insert("WebSocket".to_string(), ws_module.clone());
        self.modules
            .insert("标准库.WebSocket".to_string(), ws_module);
    }

    /// 标准库.本地嵌入：进程内句向量模型（qi-runtime/src/stdlib/local_embed）
    fn register_local_embed_module(&mut self) {
        let mut module = Module::new("本地嵌入");
        for (name, runtime, params, ret) in [
            ("安装", "qi_local_embed_install", 1, "字符串"),
            ("从目录安装", "qi_local_embed_install_from", 2, "字符串"),
            ("检查", "qi_local_embed_check", 1, "字符串"),
            ("嵌入", "qi_local_embed_text", 2, "字符串"),
            ("嵌入查询", "qi_local_embed_query", 2, "字符串"),
            ("地址", "qi_local_embed_url", 1, "字符串"),
            ("维度", "qi_local_embed_dim", 1, "整数"),
            ("相似下限", "qi_local_embed_floor", 1, "浮点数"),
        ] {
            module.add_function(ModuleFunction::new(
                name,
                runtime,
                vec!["字符串".to_string(); params],
                ret,
            ));
        }
        self.modules.insert("本地嵌入".to_string(), module.clone());
        self.modules.insert("标准库.本地嵌入".to_string(), module);
    }

    /// Register the vector module
    fn register_vector_module(&mut self) {
        let mut vector_module = Module::new("向量");

        // 签名与 qi-runtime/src/stdlib/vector_ffi.rs 一一对应（Qi 友好形态：
        // 直接收 Qi 数组指针，长度从数组头读，无出参缓冲）。
        // 参数 "数组" → ptr 直传；返回 "浮点数组" → rc=1 新数组（数组(浮点数)）。

        // 向量点积: 点积(数组, 数组) : 浮点数
        vector_module.add_function(ModuleFunction::new(
            "点积",
            "qi_vector_dot",
            vec!["数组".to_string(), "数组".to_string()],
            "浮点数",
        ));

        // 向量加法: 加(数组, 数组) : 数组（返回新数组）
        vector_module.add_function(ModuleFunction::new(
            "加",
            "qi_vector_add",
            vec!["数组".to_string(), "数组".to_string()],
            "浮点数组",
        ));

        // 向量长度(模): 长度(数组) : 浮点数
        vector_module.add_function(ModuleFunction::new(
            "长度",
            "qi_vector_magnitude",
            vec!["数组".to_string()],
            "浮点数",
        ));

        // 向量归一化: 归一化(数组) : 数组（返回新数组）
        vector_module.add_function(ModuleFunction::new(
            "归一化",
            "qi_vector_normalize",
            vec!["数组".to_string()],
            "浮点数组",
        ));

        // 余弦相似度: 余弦相似度(数组, 数组) : 浮点数
        vector_module.add_function(ModuleFunction::new(
            "余弦相似度",
            "qi_vector_cosine_similarity",
            vec!["数组".to_string(), "数组".to_string()],
            "浮点数",
        ));

        // 向量数乘: 数乘(数组, 浮点数) : 数组（返回新数组）
        vector_module.add_function(ModuleFunction::new(
            "数乘",
            "qi_vector_scale",
            vec!["数组".to_string(), "浮点数".to_string()],
            "浮点数组",
        ));

        // Register module with both Chinese and path formats
        self.modules
            .insert("向量".to_string(), vector_module.clone());
        self.modules
            .insert("标准库.向量".to_string(), vector_module);

        // 向量索引 —— 内存态增量精确 top-K 相似搜索（语义记忆下沉到 Rust，比 Qi 扫描快 ~100x）
        let mut vindex_module = Module::new("向量索引");
        vindex_module.add_function(ModuleFunction::new(
            "重置",
            "qi_vindex_reset",
            vec!["整数".to_string()], // 键（用 SQLite 库句柄）
            "整数",
        ));
        vindex_module.add_function(ModuleFunction::new(
            "添加",
            "qi_vindex_add",
            vec!["整数".to_string(), "整数".to_string(), "字符串".to_string()], // 键, id, 向量JSON
            "整数",                                                             // 返回条数
        ));
        vindex_module.add_function(ModuleFunction::new(
            "搜索",
            "qi_vindex_search",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()], // 键, 查询向量JSON, k
            "字符串", // 返回 [{"id":..,"score":..}] JSON
        ));
        vindex_module.add_function(ModuleFunction::new(
            "大小",
            "qi_vindex_size",
            vec!["整数".to_string()],
            "整数",
        ));
        vindex_module.add_function(ModuleFunction::new(
            "卸载",
            "qi_vindex_free",
            vec!["整数".to_string()],
            "整数",
        ));
        self.modules
            .insert("向量索引".to_string(), vindex_module.clone());
        self.modules
            .insert("标准库.向量索引".to_string(), vindex_module);

        // 词法索引 —— BM25 词法检索（中文 单字+bigram，ASCII 切词），与 向量索引 成对做混合检索
        let mut lexidx_module = Module::new("词法索引");
        lexidx_module.add_function(ModuleFunction::new(
            "重置",
            "qi_lexidx_reset",
            vec!["整数".to_string()], // 键（惯例：与向量库同句柄）
            "整数",
        ));
        lexidx_module.add_function(ModuleFunction::new(
            "添加",
            "qi_lexidx_add",
            vec!["整数".to_string(), "整数".to_string(), "字符串".to_string()], // 键, id, 文本
            "整数",                                                             // 返回文档数
        ));
        lexidx_module.add_function(ModuleFunction::new(
            "搜索",
            "qi_lexidx_search",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()], // 键, 查询文本, k
            "字符串", // 返回 [{"id":..,"score":..}] JSON
        ));
        lexidx_module.add_function(ModuleFunction::new(
            "大小",
            "qi_lexidx_size",
            vec!["整数".to_string()],
            "整数",
        ));
        lexidx_module.add_function(ModuleFunction::new(
            "卸载",
            "qi_lexidx_free",
            vec!["整数".to_string()],
            "整数",
        ));
        self.modules
            .insert("词法索引".to_string(), lexidx_module.clone());
        self.modules
            .insert("标准库.词法索引".to_string(), lexidx_module);

        // LLM Module - 大模型模块
        let mut llm_module = Module::new("大模型");

        // 创建会话
        llm_module.add_function(ModuleFunction::new(
            "创建会话",
            "qi_llm_create_session",
            vec![
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 端点, 模型, 密钥
            "整数", // 返回会话句柄
        ));

        // 对话
        llm_module.add_function(ModuleFunction::new(
            "对话",
            "qi_llm_chat",
            vec!["整数".to_string(), "字符串".to_string()], // 会话句柄, 提示
            "字符串",                                       // 返回LLM响应
        ));

        // 一次请求多个候选（OpenAI 的 n 参数；anthropic/gemini 无 n 语义，退化为串行 n 次）。
        // 返回 JSON 数组文本，每个元素是一个候选的 content 字符串；
        // 历史只追加第一个候选（避免分叉），其余候选仅作返回值。
        llm_module.add_function(ModuleFunction::new(
            "对话多候选",
            "qi_llm_chat_choices",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()], // 会话句柄, 提示, 候选个数
            "字符串", // 返回 JSON 数组文本
        ));

        // 文本嵌入：走会话端点 base + /embeddings（OpenAI 兼容），model 用会话模型
        // （建嵌入会话时传嵌入模型，如 text-embedding-v4）。返回 数组<浮点数>（rc=1 交出）。
        // 语言级糖 `嵌入(会话, 文本)` 脱糖到此。
        llm_module.add_function(ModuleFunction::new(
            "嵌入",
            "qi_llm_embed",
            vec!["整数".to_string(), "字符串".to_string()], // 会话句柄, 文本
            "浮点数组",                                     // 返回 数组<浮点数>
        ));

        // 多模态图像对话：文本提示 + 单张图 URL（按会话 provider 构造带图消息）
        llm_module.add_function(ModuleFunction::new(
            "对话图像",
            "qi_llm_chat_image",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 会话句柄, 提示, 图像URL
            "字符串", // 返回LLM响应
        ));

        // 设置配置（含 provider："openai"/"anthropic"/"gemini"，默认 openai）
        llm_module.add_function(ModuleFunction::new(
            "设置配置",
            "qi_llm_set_config",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 会话句柄, 键, 值
            "整数", // 返回状态
        ));

        // 清空历史
        llm_module.add_function(ModuleFunction::new(
            "清空历史",
            "qi_llm_clear_history",
            vec!["整数".to_string()], // 会话句柄
            "整数",                   // 返回状态
        ));

        // 获取历史数量
        llm_module.add_function(ModuleFunction::new(
            "历史数量",
            "qi_llm_get_history_count",
            vec!["整数".to_string()], // 会话句柄
            "整数",                   // 返回数量
        ));

        // 获取整段历史（OpenAI 消息数组 JSON 串）—— 上下文窗口管理读取口
        llm_module.add_function(ModuleFunction::new(
            "历史JSON",
            "qi_llm_get_history_json",
            vec!["整数".to_string()], // 会话句柄
            "字符串",                 // 返回消息数组 JSON
        ));

        // 用 JSON 数组整体替换历史 —— 上下文压缩写回口，返回替换后条数
        llm_module.add_function(ModuleFunction::new(
            "设置历史JSON",
            "qi_llm_set_history_json",
            vec!["整数".to_string(), "字符串".to_string()], // 会话句柄, 消息数组 JSON
            "整数",                                         // 返回条数（-1 失败）
        ));

        // 最近一次非流式请求的 token 用量：JSON {"prompt":..,"completion":..,"total":..}
        llm_module.add_function(ModuleFunction::new(
            "用量",
            "qi_llm_last_usage",
            vec!["整数".to_string()], // 会话句柄
            "字符串",                 // 返回用量 JSON
        ));

        // 会话 token 预算：设上限(0=不限)后自动累计，超限直接拒绝调用（不打 API）
        llm_module.add_function(ModuleFunction::new(
            "设置预算",
            "qi_llm_set_budget",
            vec!["整数".to_string(), "整数".to_string()], // 会话句柄, token 上限
            "整数",
        ));
        llm_module.add_function(ModuleFunction::new(
            "已用预算",
            "qi_llm_budget_used",
            vec!["整数".to_string()], // 会话句柄
            "整数",                   // 累计已用 token
        ));

        // ── 提示缓存（prompt cache）计数 ──────────────────────
        //
        // 跟 用量/已用预算 并列，**不**并进它们：累计用量 的语义（各家 usage 的
        // total 之和）保持原样，缓存量单列。Anthropic 的 input_tokens 不含
        // cache_read、DeepSeek 的 prompt_tokens 含 —— 两家口径不同，混在一个
        // 数里就再也拆不开了。
        llm_module.add_function(ModuleFunction::new(
            "缓存用量",
            "qi_llm_cache_usage",
            vec!["整数".to_string()], // 会话句柄
            "字符串",                 // {"read":..,"write":..,"read_total":..,"write_total":..}
        ));
        llm_module.add_function(ModuleFunction::new(
            "上次缓存命中率",
            "qi_llm_cache_hit_rate",
            vec!["整数".to_string()], // 会话句柄
            "整数",                   // 百分比整数 0-100
        ));

        // 关闭会话
        llm_module.add_function(ModuleFunction::new(
            "关闭会话",
            "qi_llm_close_session",
            vec!["整数".to_string()], // 会话句柄
            "整数",                   // 返回状态
        ));

        // ── 给 qi 侧实现用的三件套 ──────────────────────────────
        //
        // 对话 / 嵌入 已改成 qi 写（qi/标准库/大模型.qi）。缝划在「qi 管请求
        // 成形与响应归一化、Rust 管状态密钥 HTTP 磁带」，因为三条约束咬死：
        // 密钥不能进 qi；会话池只能有一个（流式和工具还在 Rust，共用历史）；
        // 磁带键必须逐字节一致（键是请求体序列化文本的哈希，且 serde_json
        // 开了 preserve_order —— 字段顺序错一个就是静默全部回放未命中）。
        llm_module.add_function(ModuleFunction::new(
            "会话视图",
            "qi_llm_session_view",
            vec!["整数".to_string()],
            "字符串", // JSON；**不含密钥**
        ));

        llm_module.add_function(ModuleFunction::new(
            "交换",
            "qi_llm_exchange",
            vec![
                "整数".to_string(),   // 会话句柄
                "字符串".to_string(), // 用途 "chat" / "embed"
                "字符串".to_string(), // 请求体 JSON
            ],
            "字符串", // {"ok":true,"body":...} 或 {"ok":false,"error":"..."}
        ));

        // 流式：qi 侧实现 流式对话/读取流/关闭流 用的三件。
        // Rust 只管「带鉴权发出去」和「流式磁带存取」，SSE 分帧在 qi
        // （标准库.事件流），增量拼接和历史落账也在 qi。
        llm_module.add_function(ModuleFunction::new(
            "打开流传输",
            "qi_llm_stream_open",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数", // HTTP 流句柄（标准库.HTTP 那套）；负数为错误
        ));

        // 流打不开或读到一半断掉的原因；没出错为空串
        llm_module.add_function(ModuleFunction::new(
            "流错误",
            "qi_llm_stream_error",
            vec!["整数".to_string()], // 会话句柄
            "字符串",
        ));
        llm_module.add_function(ModuleFunction::new(
            "记流错误",
            "qi_llm_set_stream_error",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));

        llm_module.add_function(ModuleFunction::new(
            "流式磁带查",
            "qi_llm_stream_tape_get",
            vec!["字符串".to_string()],
            "字符串", // {"命中":0/1,"回放":0/1,"要录":0/1,"键":"...","块":[...]}
        ));

        llm_module.add_function(ModuleFunction::new(
            "流式磁带存",
            "qi_llm_stream_tape_put",
            vec![
                "字符串".to_string(), // 请求体 JSON
                "字符串".to_string(), // 内容块字符串数组
                "字符串".to_string(), // tool_calls 数组；空串/空数组 = 纯文本流
            ],
            "整数",
        ));

        llm_module.add_function(ModuleFunction::new(
            "合并额外参数",
            "qi_llm_merge_extra",
            vec!["整数".to_string(), "字符串".to_string()],
            "字符串", // 合并后的请求体 JSON
        ));

        llm_module.add_function(ModuleFunction::new(
            "落账",
            "qi_llm_commit",
            vec![
                "整数".to_string(),   // 会话句柄
                "字符串".to_string(), // user 消息 JSON，空串=不入历史
                "字符串".to_string(), // assistant 消息 JSON，空串=不入历史
                "整数".to_string(),   // prompt tokens
                "整数".to_string(),   // completion tokens
                "整数".to_string(),   // total tokens
            ],
            "整数",
        ));

        // 落账的缓存版：只记 cache read / cache write 两个数，不碰历史。
        // **没有**把这两个参数加到 落账 上 —— 那个六参签名是 ABI，已经编出去的
        // .qi 按六参调它，加参数就是让它们全崩。理由详见 qi_llm_record_cache。
        llm_module.add_function(ModuleFunction::new(
            "落账缓存",
            "qi_llm_record_cache",
            vec![
                "整数".to_string(), // 会话句柄
                "整数".to_string(), // cache read tokens
                "整数".to_string(), // cache write / creation tokens
            ],
            "整数",
        ));

        // 异步对话 (返回 Future<字符串>)
        llm_module.add_function(ModuleFunction::new(
            "异步对话",
            "qi_llm_chat_async",
            vec!["整数".to_string(), "字符串".to_string()], // 会话句柄, 提示
            "未来<字符串>",                                 // 返回Future<字符串>
        ));

        // 流式对话
        llm_module.add_function(ModuleFunction::new(
            "流式对话",
            "qi_llm_stream_chat",
            vec!["整数".to_string(), "字符串".to_string()], // 会话句柄, 提示
            "整数",                                         // 返回流句柄
        ));

        // v2 可靠流：事件协议、显式取消/提交，以及基于历史版本的 CAS。
        llm_module.add_function(ModuleFunction::new(
            "打开流V2",
            "qi_llm_stream_v2_open",
            vec!["整数".to_string(), "字符串".to_string()], // 会话句柄, 请求 JSON
            "整数",
        ));
        llm_module.add_function(ModuleFunction::new(
            "读取流事件V2",
            "qi_llm_stream_v2_next_event",
            vec!["整数".to_string()],
            "字符串",
        ));
        llm_module.add_function(ModuleFunction::new(
            "限时读取流事件V2",
            "qi_llm_stream_v2_next_event_timeout",
            vec!["整数".to_string(), "整数".to_string()], // 流句柄, 最长等待毫秒
            "字符串",
        ));
        llm_module.add_function(ModuleFunction::new(
            "取消流V2",
            "qi_llm_stream_v2_cancel",
            vec!["整数".to_string(), "字符串".to_string()], // 流句柄, 原因
            "整数",
        ));
        llm_module.add_function(ModuleFunction::new(
            "流快照V2",
            "qi_llm_stream_v2_snapshot",
            vec!["整数".to_string()],
            "字符串",
        ));
        llm_module.add_function(ModuleFunction::new(
            "提交流V2",
            "qi_llm_stream_v2_commit",
            vec!["整数".to_string(), "整数".to_string()], // 流句柄, 预期历史版本
            "整数",
        ));
        llm_module.add_function(ModuleFunction::new(
            "放弃流V2",
            "qi_llm_stream_v2_abort",
            vec!["整数".to_string()],
            "整数",
        ));
        llm_module.add_function(ModuleFunction::new(
            "关闭流V2",
            "qi_llm_stream_v2_close",
            vec!["整数".to_string()],
            "整数",
        ));
        llm_module.add_function(ModuleFunction::new(
            "历史版本",
            "qi_llm_history_revision",
            vec!["整数".to_string()],
            "整数",
        ));
        llm_module.add_function(ModuleFunction::new(
            "能力版本",
            "qi_llm_runtime_capability",
            vec!["字符串".to_string()],
            "整数",
        ));

        // 读取流片段
        llm_module.add_function(ModuleFunction::new(
            "读取流",
            "qi_llm_stream_next",
            vec!["整数".to_string()], // 流句柄
            "字符串",
        ));

        // 关闭流
        llm_module.add_function(ModuleFunction::new(
            "关闭流",
            "qi_llm_stream_close",
            vec!["整数".to_string()], // 流句柄
            "整数",
        ));

        // 流式工具对话（流 + tool_calls）
        llm_module.add_function(ModuleFunction::new(
            "流式工具对话",
            "qi_llm_stream_chat_with_tools",
            vec!["整数".to_string(), "字符串".to_string()], // 会话句柄, 提示
            "整数",                                         // 返回流句柄
        ));

        // 流式继续工具对话（回写工具结果后流式续传）
        llm_module.add_function(ModuleFunction::new(
            "流式继续工具对话",
            "qi_llm_stream_continue_with_tools",
            vec!["整数".to_string()], // 会话句柄
            "整数",                   // 返回流句柄
        ));

        // 取流式 assistant 消息（含 content + tool_calls 的 JSON）
        llm_module.add_function(ModuleFunction::new(
            "流取助手消息",
            "qi_llm_stream_assistant_message",
            vec!["整数".to_string()], // 流句柄
            "字符串",
        ));

        // 注册工具
        llm_module.add_function(ModuleFunction::new(
            "注册工具",
            "qi_llm_register_tool",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));

        // 清空工具
        llm_module.add_function(ModuleFunction::new(
            "清空工具",
            "qi_llm_clear_tools",
            vec!["整数".to_string()],
            "整数",
        ));

        // 工具对话
        llm_module.add_function(ModuleFunction::new(
            "工具对话",
            "qi_llm_chat_with_tools",
            vec!["整数".to_string(), "字符串".to_string()],
            "字符串",
        ));

        // 继续工具对话
        llm_module.add_function(ModuleFunction::new(
            "继续工具对话",
            "qi_llm_continue_with_tools",
            vec!["整数".to_string()],
            "字符串",
        ));

        // 是否有工具调用
        llm_module.add_function(ModuleFunction::new(
            "有工具调用",
            "qi_llm_has_tool_call",
            vec!["字符串".to_string()],
            "整数",
        ));

        // 获取工具调用 ID
        llm_module.add_function(ModuleFunction::new(
            "工具调用ID",
            "qi_llm_get_tool_call_id",
            vec!["字符串".to_string()],
            "字符串",
        ));

        // 获取工具调用名称
        llm_module.add_function(ModuleFunction::new(
            "工具调用名称",
            "qi_llm_get_tool_call_name",
            vec!["整数".to_string(), "字符串".to_string()],
            "字符串",
        ));

        // 获取工具调用参数
        llm_module.add_function(ModuleFunction::new(
            "工具调用参数",
            "qi_llm_get_tool_call_arguments",
            vec!["字符串".to_string()],
            "字符串",
        ));

        // ===== Parallel tool_calls 支持 — 按 index 访问 =====
        llm_module.add_function(ModuleFunction::new(
            "工具调用数量",
            "qi_llm_get_tool_call_count",
            vec!["字符串".to_string()],
            "整数",
        ));
        llm_module.add_function(ModuleFunction::new(
            "工具调用ID索引",
            "qi_llm_get_tool_call_id_at",
            vec!["字符串".to_string(), "整数".to_string()],
            "字符串",
        ));
        llm_module.add_function(ModuleFunction::new(
            "工具调用名称索引",
            "qi_llm_get_tool_call_name_at",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()],
            "字符串",
        ));
        llm_module.add_function(ModuleFunction::new(
            "工具调用参数索引",
            "qi_llm_get_tool_call_arguments_at",
            vec!["字符串".to_string(), "整数".to_string()],
            "字符串",
        ));

        // 添加工具结果
        llm_module.add_function(ModuleFunction::new(
            "添加工具结果",
            "qi_llm_add_tool_result",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));

        // Register module with both Chinese and path formats
        self.modules
            .insert("大模型".to_string(), llm_module.clone());
        self.modules
            .insert("标准库.大模型".to_string(), llm_module.clone());
        self.modules.insert("LLM".to_string(), llm_module);

        // ===== 操作系统模块 (OS Module) =====
        let mut os_module = Module::new("操作系统");

        // 环境变量操作
        os_module.add_function(ModuleFunction::new(
            "获取环境变量",
            "qi_os_getenv",
            vec!["字符串".to_string()], // 变量名
            "字符串",                   // 返回变量值
        ));

        os_module.add_function(ModuleFunction::new(
            "设置环境变量",
            "qi_os_setenv",
            vec!["字符串".to_string(), "字符串".to_string()], // 变量名, 变量值
            "整数",                                           // 返回状态码
        ));

        os_module.add_function(ModuleFunction::new(
            "删除环境变量",
            "qi_os_unsetenv",
            vec!["字符串".to_string()], // 变量名
            "整数",                     // 返回状态码
        ));

        os_module.add_function(ModuleFunction::new(
            "所有环境变量",
            "qi_os_environ",
            vec![], // 无参数
            // 2.0 起返回字符串列表句柄，每元素一条 KEY=VALUE。值里带换行的
            // 环境变量（多行 PEM 之类）以前会把换行拼串撕开。
            "整数",
        ));

        // 目录操作
        os_module.add_function(ModuleFunction::new(
            "当前目录",
            "qi_os_getcwd",
            vec![],   // 无参数
            "字符串", // 返回当前目录路径
        ));

        os_module.add_function(ModuleFunction::new(
            "切换目录",
            "qi_os_chdir",
            vec!["字符串".to_string()], // 目标路径
            "整数",                     // 返回状态码
        ));

        os_module.add_function(ModuleFunction::new(
            "用户主目录",
            "qi_os_homedir",
            vec![],   // 无参数
            "字符串", // 返回主目录路径
        ));

        os_module.add_function(ModuleFunction::new(
            "临时目录",
            "qi_os_tempdir",
            vec![],   // 无参数
            "字符串", // 返回临时目录路径
        ));

        // 系统信息
        os_module.add_function(ModuleFunction::new(
            "操作系统类型",
            "qi_os_type",
            vec![],   // 无参数
            "字符串", // 返回 windows/linux/macos
        ));

        os_module.add_function(ModuleFunction::new(
            "系统架构",
            "qi_os_arch",
            vec![],   // 无参数
            "字符串", // 返回 x86_64/aarch64
        ));

        os_module.add_function(ModuleFunction::new(
            "系统家族",
            "qi_os_family",
            vec![],   // 无参数
            "字符串", // 返回 unix/windows
        ));

        os_module.add_function(ModuleFunction::new(
            "主机名",
            "qi_os_hostname",
            vec![],   // 无参数
            "字符串", // 返回主机名
        ));

        os_module.add_function(ModuleFunction::new(
            "用户名",
            "qi_os_username",
            vec![],   // 无参数
            "字符串", // 返回用户名
        ));

        // CPU信息
        os_module.add_function(ModuleFunction::new(
            "CPU核心数",
            "qi_os_cpu_count",
            vec![], // 无参数
            "整数", // 返回CPU核心数
        ));

        // 进程信息
        os_module.add_function(ModuleFunction::new(
            "进程ID",
            "qi_os_getpid",
            vec![], // 无参数
            "整数", // 返回进程ID
        ));

        os_module.add_function(ModuleFunction::new(
            "退出程序",
            "qi_os_exit",
            vec!["整数".to_string()], // 退出码
            "void",                   // 无返回值
        ));

        // 环境变量文件加载
        os_module.add_function(ModuleFunction::new(
            "加载环境文件",
            "qi_os_load_env",
            vec!["字符串".to_string()], // .env 文件路径
            "整数",                     // 返回加载的环境变量数量
        ));

        // 目录操作
        // 2.0 起返回**字符串列表句柄**（每元素一个名字），不再是换行拼串。
        // 打不开目录回 -1，空目录回一个空表 —— 以前两者都是空串。
        os_module.add_function(ModuleFunction::new(
            "列出目录",
            "qi_os_list_dir",
            vec!["字符串".to_string()], // 目录路径
            "整数",                     // 字符串列表句柄，调用方负责 删除列表
        ));

        os_module.add_function(ModuleFunction::new(
            "是否为目录",
            "qi_os_is_dir",
            vec!["字符串".to_string()], // 路径
            "整数",                     // 返回1或0
        ));

        os_module.add_function(ModuleFunction::new(
            "是否为文件",
            "qi_os_is_file",
            vec!["字符串".to_string()], // 路径
            "整数",                     // 返回1或0
        ));

        // 内存释放
        os_module.add_function(ModuleFunction::new(
            "释放字符串",
            "qi_os_free_string",
            vec!["字符串".to_string()], // 字符串指针
            "void",                     // 无返回值
        ));

        // Register module with various names
        self.modules
            .insert("操作系统".to_string(), os_module.clone());
        self.modules
            .insert("标准库.操作系统".to_string(), os_module.clone());
        self.modules.insert("OS".to_string(), os_module);

        // ===== 命令行模块 =====
        self.register_cli_module();
    }

    /// 注册命令行参数解析模块
    fn register_cli_module(&mut self) {
        let mut cli_module = Module::new("命令行");

        // 应用创建与配置
        cli_module.add_function(ModuleFunction::new(
            "创建应用",
            "qi_cli_create_app",
            vec!["字符串".to_string()], // 应用名称
            "整数",                     // 返回应用ID
        ));

        cli_module.add_function(ModuleFunction::new(
            "设置版本",
            "qi_cli_set_version",
            vec!["整数".to_string(), "字符串".to_string()], // 应用ID, 版本号
            "整数",                                         // 成功返回1
        ));

        cli_module.add_function(ModuleFunction::new(
            "设置作者",
            "qi_cli_set_author",
            vec!["整数".to_string(), "字符串".to_string()], // 应用ID, 作者
            "整数",
        ));

        cli_module.add_function(ModuleFunction::new(
            "设置关于",
            "qi_cli_set_about",
            vec!["整数".to_string(), "字符串".to_string()], // 应用ID, 描述
            "整数",
        ));
        cli_module.add_function(ModuleFunction::new(
            "设置详细",
            "qi_cli_set_long_about",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        cli_module.add_function(ModuleFunction::new(
            "设置用法",
            "qi_cli_set_override_usage",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        cli_module.add_function(ModuleFunction::new(
            "设置尾部帮助",
            "qi_cli_set_after_help",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));

        // 参数创建与配置
        cli_module.add_function(ModuleFunction::new(
            "创建参数",
            "qi_cli_create_arg",
            vec!["字符串".to_string()], // 参数名称
            "整数",                     // 返回参数ID
        ));

        cli_module.add_function(ModuleFunction::new(
            "参数设置短名",
            "qi_cli_arg_set_short",
            vec!["整数".to_string(), "字符串".to_string()], // 参数ID, 短名
            "整数",
        ));

        cli_module.add_function(ModuleFunction::new(
            "参数设置长名",
            "qi_cli_arg_set_long",
            vec!["整数".to_string(), "字符串".to_string()], // 参数ID, 长名
            "整数",
        ));

        cli_module.add_function(ModuleFunction::new(
            "参数设置帮助",
            "qi_cli_arg_set_help",
            vec!["整数".to_string(), "字符串".to_string()], // 参数ID, 帮助文本
            "整数",
        ));

        cli_module.add_function(ModuleFunction::new(
            "参数设置必需",
            "qi_cli_arg_set_required",
            vec!["整数".to_string(), "整数".to_string()], // 参数ID, 是否必需(布尔)
            "整数",
        ));

        cli_module.add_function(ModuleFunction::new(
            "参数设置默认值",
            "qi_cli_arg_set_default",
            vec!["整数".to_string(), "字符串".to_string()], // 参数ID, 默认值
            "整数",
        ));

        cli_module.add_function(ModuleFunction::new(
            "参数设置为标志",
            "qi_cli_arg_set_flag",
            vec!["整数".to_string()], // 参数ID
            "整数",
        ));

        cli_module.add_function(ModuleFunction::new(
            "参数设置多值",
            "qi_cli_arg_set_multiple",
            vec!["整数".to_string()], // 参数ID
            "整数",
        ));

        cli_module.add_function(ModuleFunction::new(
            "参数设置环境变量",
            "qi_cli_arg_set_env",
            vec!["整数".to_string(), "字符串".to_string()], // 参数ID, 环境变量名
            "整数",
        ));

        cli_module.add_function(ModuleFunction::new(
            "参数设置全局",
            "qi_cli_arg_set_global",
            vec!["整数".to_string()], // 参数ID
            "整数",
        ));

        // 应用参数添加
        cli_module.add_function(ModuleFunction::new(
            "应用添加参数",
            "qi_cli_app_add_arg",
            vec!["整数".to_string(), "整数".to_string()], // 应用ID, 参数ID
            "整数",
        ));

        // 子命令支持
        cli_module.add_function(ModuleFunction::new(
            "创建子命令",
            "qi_cli_create_subcommand",
            vec!["字符串".to_string()], // 子命令名称
            "整数",                     // 返回子命令ID
        ));

        cli_module.add_function(ModuleFunction::new(
            "应用添加子命令",
            "qi_cli_app_add_subcommand",
            vec!["整数".to_string(), "整数".to_string()], // 应用ID, 子命令ID
            "整数",
        ));
        cli_module.add_function(ModuleFunction::new(
            "添加别名",
            "qi_cli_app_add_alias",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        cli_module.add_function(ModuleFunction::new(
            "显示帮助",
            "qi_cli_print_help",
            vec!["整数".to_string()],
            "整数",
        ));

        // 参数解析
        cli_module.add_function(ModuleFunction::new(
            "解析",
            "qi_cli_parse",
            vec!["整数".to_string()], // 应用ID
            "整数",                   // 返回匹配结果ID
        ));

        // 结果获取
        cli_module.add_function(ModuleFunction::new(
            "获取值",
            "qi_cli_get_value",
            vec!["整数".to_string(), "字符串".to_string()], // 匹配结果ID, 参数名
            "字符串",                                       // 返回值
        ));

        cli_module.add_function(ModuleFunction::new(
            "获取标志",
            "qi_cli_get_flag",
            vec!["整数".to_string(), "字符串".to_string()], // 匹配结果ID, 参数名
            "整数",                                         // 返回布尔值(0/1)
        ));

        cli_module.add_function(ModuleFunction::new(
            "有值",
            "qi_cli_has_value",
            vec!["整数".to_string(), "字符串".to_string()], // 匹配结果ID, 参数名
            "整数",                                         // 返回布尔值(0/1)
        ));

        cli_module.add_function(ModuleFunction::new(
            "包含子命令",
            "qi_cli_has_subcommand",
            vec!["整数".to_string(), "字符串".to_string()], // 匹配结果ID, 子命令名
            "整数",                                         // 返回布尔值(0/1)
        ));

        cli_module.add_function(ModuleFunction::new(
            "获取子命令",
            "qi_cli_get_subcommand",
            vec!["整数".to_string(), "字符串".to_string()], // 匹配结果ID, 子命令名
            "整数",                                         // 返回子命令匹配结果ID
        ));

        // 内存管理
        cli_module.add_function(ModuleFunction::new(
            "释放字符串",
            "qi_cli_free_string",
            vec!["字符串".to_string()], // 字符串指针
            "void",
        ));

        cli_module.add_function(ModuleFunction::new(
            "释放应用",
            "qi_cli_free_app",
            vec!["整数".to_string()], // 应用ID
            "整数",
        ));

        cli_module.add_function(ModuleFunction::new(
            "释放参数",
            "qi_cli_free_arg",
            vec!["整数".to_string()], // 参数ID
            "整数",
        ));

        cli_module.add_function(ModuleFunction::new(
            "释放匹配结果",
            "qi_cli_free_matches",
            vec!["整数".to_string()], // 匹配结果ID
            "整数",
        ));

        // Register module with various names
        self.modules
            .insert("命令行".to_string(), cli_module.clone());
        self.modules
            .insert("标准库.命令行".to_string(), cli_module.clone());
        self.modules.insert("CLI".to_string(), cli_module);

        // ===== 图形化模块 (GUI Module) =====
        self.register_gui_module();
    }

    /// 注册图形化窗口模块
    fn register_gui_module(&mut self) {
        let mut gui_module = Module::new("图形化");

        // 单轨 egui：用 应用创建 + 帧开始/帧结束 主循环，
        // 逐帧驱动控件与画布（见下方 egui 控件层与画布层）。

        // 获取版本
        gui_module.add_function(ModuleFunction::new(
            "版本",
            "qi_gui_version",
            vec![],
            "字符串",
        ));

        // 释放字符串
        gui_module.add_function(ModuleFunction::new(
            "释放字符串",
            "qi_gui_free_string",
            vec!["字符串".to_string()],
            "void",
        ));

        // 音频功能
        // 加载音频文件
        gui_module.add_function(ModuleFunction::new(
            "加载音频",
            "qi_gui_audio_load",
            vec!["字符串".to_string()],
            "整数",
        ));

        // 播放音频
        gui_module.add_function(ModuleFunction::new(
            "播放音频",
            "qi_gui_audio_play",
            vec!["整数".to_string()],
            "void",
        ));

        // 暂停音频
        gui_module.add_function(ModuleFunction::new(
            "暂停音频",
            "qi_gui_audio_pause",
            vec!["整数".to_string()],
            "void",
        ));

        // 停止音频
        gui_module.add_function(ModuleFunction::new(
            "停止音频",
            "qi_gui_audio_stop",
            vec!["整数".to_string()],
            "void",
        ));

        // 设置音量
        gui_module.add_function(ModuleFunction::new(
            "设置音量",
            "qi_gui_audio_set_volume",
            vec!["整数".to_string(), "浮点数".to_string()],
            "void",
        ));

        // 音频是否正在播放
        gui_module.add_function(ModuleFunction::new(
            "音频是否播放",
            "qi_gui_audio_is_playing",
            vec!["整数".to_string()],
            "整数",
        ));

        // 音频是否播放完成
        gui_module.add_function(ModuleFunction::new(
            "音频是否完成",
            "qi_gui_audio_is_finished",
            vec!["整数".to_string()],
            "整数",
        ));

        // 释放音频播放器
        gui_module.add_function(ModuleFunction::new(
            "释放音频",
            "qi_gui_audio_free",
            vec!["整数".to_string()],
            "void",
        ));

        // ===== egui 控件层（immediate mode GUI · 单轨架构）=====
        let s = || "字符串".to_string();
        let i = || "整数".to_string();

        // 应用创建(标题,宽,高) → 句柄
        gui_module.add_function(ModuleFunction::new(
            "应用创建",
            "qi_gui_egui_app_create",
            vec![s(), i(), i()],
            "整数",
        ));
        // 帧开始(句柄) → 整数（1=存活，0=已关闭）
        gui_module.add_function(ModuleFunction::new(
            "帧开始",
            "qi_gui_egui_frame_begin",
            vec![i()],
            "整数",
        ));
        // 帧结束(句柄)
        gui_module.add_function(ModuleFunction::new(
            "帧结束",
            "qi_gui_egui_frame_end",
            vec![i()],
            "void",
        ));
        // 关闭应用(句柄)
        gui_module.add_function(ModuleFunction::new(
            "关闭应用",
            "qi_gui_egui_app_close",
            vec![i()],
            "void",
        ));
        // 标签(文本)
        gui_module.add_function(ModuleFunction::new(
            "标签",
            "qi_gui_egui_label",
            vec![s()],
            "void",
        ));
        // 标题文本(文本)：大号标题
        gui_module.add_function(ModuleFunction::new(
            "标题文本",
            "qi_gui_egui_heading",
            vec![s()],
            "void",
        ));
        // 彩色标签(文本,r,g,b)
        gui_module.add_function(ModuleFunction::new(
            "彩色标签",
            "qi_gui_egui_colored_label",
            vec![s(), i(), i(), i()],
            "void",
        ));
        // 按钮(文本) → 整数（本帧点击 1/0）
        gui_module.add_function(ModuleFunction::new(
            "按钮",
            "qi_gui_egui_button",
            vec![s()],
            "整数",
        ));
        // 输入框(id, 当前值) → 新值字符串
        gui_module.add_function(ModuleFunction::new(
            "输入框",
            "qi_gui_egui_text_edit",
            vec![s(), s()],
            "字符串",
        ));
        // 多行输入(id, 当前值) → 新值字符串
        gui_module.add_function(ModuleFunction::new(
            "多行输入",
            "qi_gui_egui_text_edit_multiline",
            vec![s(), s()],
            "字符串",
        ));
        // 滑条(id, 当前, 最小, 最大) → 新值整数
        gui_module.add_function(ModuleFunction::new(
            "滑条",
            "qi_gui_egui_slider",
            vec![s(), i(), i(), i()],
            "整数",
        ));
        // 复选框(id, 文本, 当前) → 新值整数（1/0）
        gui_module.add_function(ModuleFunction::new(
            "复选框",
            "qi_gui_egui_checkbox",
            vec![s(), s(), i()],
            "整数",
        ));
        // 下拉选择(id, 选项CSV, 当前序号) → 新序号
        gui_module.add_function(ModuleFunction::new(
            "下拉选择",
            "qi_gui_egui_combo",
            vec![s(), s(), i()],
            "整数",
        ));
        // 分隔线()
        gui_module.add_function(ModuleFunction::new(
            "分隔线",
            "qi_gui_egui_separator",
            vec![],
            "void",
        ));
        // 空行()
        gui_module.add_function(ModuleFunction::new(
            "空行",
            "qi_gui_egui_space",
            vec![],
            "void",
        ));
        // 水平开始()
        gui_module.add_function(ModuleFunction::new(
            "水平开始",
            "qi_gui_egui_horizontal_begin",
            vec![],
            "void",
        ));
        // 水平结束()
        gui_module.add_function(ModuleFunction::new(
            "水平结束",
            "qi_gui_egui_horizontal_end",
            vec![],
            "void",
        ));
        // 分组开始(标题)
        gui_module.add_function(ModuleFunction::new(
            "分组开始",
            "qi_gui_egui_group_begin",
            vec![s()],
            "void",
        ));
        // 分组结束()
        gui_module.add_function(ModuleFunction::new(
            "分组结束",
            "qi_gui_egui_group_end",
            vec![],
            "void",
        ));
        // 进度条(0-100)
        gui_module.add_function(ModuleFunction::new(
            "进度条",
            "qi_gui_egui_progress",
            vec![i()],
            "void",
        ));
        // 折线图(id, 值CSV, 宽, 高)
        gui_module.add_function(ModuleFunction::new(
            "折线图",
            "qi_gui_egui_plot",
            vec![s(), s(), i(), i()],
            "void",
        ));
        // 消息弹窗(文本)
        gui_module.add_function(ModuleFunction::new(
            "消息弹窗",
            "qi_gui_egui_message",
            vec![s()],
            "void",
        ));

        // ── egui 第二批：容器 / 数据展示 / 外观（2026-07-17）──
        let f = || "浮点数".to_string();
        // 滚动开始(id, 高度pt) / 滚动结束()：固定高度垂直滚动视口
        gui_module.add_function(ModuleFunction::new(
            "滚动开始",
            "qi_gui_egui_scroll_begin",
            vec![s(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "滚动结束",
            "qi_gui_egui_scroll_end",
            vec![],
            "void",
        ));
        // 折叠开始(标题) → 1 展开 / 0 收起；与 折叠结束() 配对
        gui_module.add_function(ModuleFunction::new(
            "折叠开始",
            "qi_gui_egui_collapse_begin",
            vec![s()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "折叠结束",
            "qi_gui_egui_collapse_end",
            vec![],
            "void",
        ));
        // 单选(文本, 是否选中) → 1 被点击
        gui_module.add_function(ModuleFunction::new(
            "单选",
            "qi_gui_egui_radio",
            vec![s(), i()],
            "整数",
        ));
        // 选择项(文本, 是否选中) → 1 被点击（整行高亮的列表项）
        gui_module.add_function(ModuleFunction::new(
            "选择项",
            "qi_gui_egui_selectable",
            vec![s(), i()],
            "整数",
        ));
        // 数字输入(id, 当前值) → 新值（可拖拽/双击编辑）
        gui_module.add_function(ModuleFunction::new(
            "数字输入",
            "qi_gui_egui_drag_value",
            vec![s(), i()],
            "整数",
        ));
        // 浮点滑条(id, 当前, 最小, 最大) → 新值
        gui_module.add_function(ModuleFunction::new(
            "浮点滑条",
            "qi_gui_egui_slider_f64",
            vec![s(), f(), f(), f()],
            "浮点数",
        ));
        // 超链接(文本, 网址)：点击用系统浏览器打开
        gui_module.add_function(ModuleFunction::new(
            "超链接",
            "qi_gui_egui_hyperlink",
            vec![s(), s()],
            "void",
        ));
        // 悬浮标签(文本, 提示)：悬停出气泡
        gui_module.add_function(ModuleFunction::new(
            "悬浮标签",
            "qi_gui_egui_label_tip",
            vec![s(), s()],
            "void",
        ));
        // 表格(id, 表头CSV, 行数据)：行以换行分隔、列以逗号分隔，斑马纹
        gui_module.add_function(ModuleFunction::new(
            "表格",
            "qi_gui_egui_table",
            vec![s(), s(), s()],
            "void",
        ));
        // 柱状图(id, 值CSV, 宽, 高)
        gui_module.add_function(ModuleFunction::new(
            "柱状图",
            "qi_gui_egui_bar_chart",
            vec![s(), s(), i(), i()],
            "void",
        ));
        // 图片显示(路径, 宽, 高)：0=原尺寸/按比例；png/jpg，首载缓存
        gui_module.add_function(ModuleFunction::new(
            "图片显示",
            "qi_gui_egui_image",
            vec![s(), i(), i()],
            "void",
        ));
        // 设置主题(深色)：1 深 / 0 浅
        gui_module.add_function(ModuleFunction::new(
            "设置主题",
            "qi_gui_egui_set_theme",
            vec![i()],
            "void",
        ));
        // 界面缩放(百分比)：50..300
        gui_module.add_function(ModuleFunction::new(
            "界面缩放",
            "qi_gui_egui_set_zoom",
            vec![i()],
            "void",
        ));
        // 设置窗口标题(应用, 标题)
        gui_module.add_function(ModuleFunction::new(
            "设置窗口标题",
            "qi_gui_egui_set_window_title",
            vec![i(), s()],
            "void",
        ));

        // ── egui 画布层（帧循环内自绘）（2026-07-18）──
        // 画布开始(id, 宽, 高) / 画布结束()：在当前 Ui 占一块定尺寸自绘区
        gui_module.add_function(ModuleFunction::new(
            "画布开始",
            "qi_gui_egui_canvas_begin",
            vec![s(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "画布结束",
            "qi_gui_egui_canvas_end",
            vec![],
            "void",
        ));
        // 画布矩形(x, y, 宽, 高, r, g, b)：局部坐标填充矩形
        gui_module.add_function(ModuleFunction::new(
            "画布矩形",
            "qi_gui_egui_canvas_rect",
            vec![i(), i(), i(), i(), i(), i(), i()],
            "void",
        ));
        // 画布圆(x, y, 半径, r, g, b)：(x,y) 为圆心局部坐标
        gui_module.add_function(ModuleFunction::new(
            "画布圆",
            "qi_gui_egui_canvas_circle",
            vec![i(), i(), i(), i(), i(), i()],
            "void",
        ));
        // 画布线(x1, y1, x2, y2, 粗, r, g, b)
        gui_module.add_function(ModuleFunction::new(
            "画布线",
            "qi_gui_egui_canvas_line",
            vec![i(), i(), i(), i(), i(), i(), i(), i()],
            "void",
        ));
        // 画布文本(x, y, 文本, 字号, r, g, b)：左上对齐
        gui_module.add_function(ModuleFunction::new(
            "画布文本",
            "qi_gui_egui_canvas_text",
            vec![i(), i(), s(), i(), i(), i(), i()],
            "void",
        ));
        // 画布点击() → 整数（本帧画布被点击 1/0）
        gui_module.add_function(ModuleFunction::new(
            "画布点击",
            "qi_gui_egui_canvas_clicked",
            vec![],
            "整数",
        ));
        // 画布鼠标X() → 整数（局部 X，无悬停 -1）
        gui_module.add_function(ModuleFunction::new(
            "画布鼠标X",
            "qi_gui_egui_canvas_mouse_x",
            vec![],
            "整数",
        ));
        // 画布鼠标Y() → 整数（局部 Y，无悬停 -1）
        gui_module.add_function(ModuleFunction::new(
            "画布鼠标Y",
            "qi_gui_egui_canvas_mouse_y",
            vec![],
            "整数",
        ));

        // ── 键盘（2026-08）──
        // 按键按住(键名) → 整数：本帧该键处于按下状态（持续触发，适合移动）
        // 键名大小写不敏感：上/下/左/右（也认 UP/DOWN/LEFT/RIGHT）、A~Z、0~9、
        // 空格/回车/ESC/SHIFT/TAB。认不出的键名返回 0 并警告一次。
        gui_module.add_function(ModuleFunction::new(
            "按键按住",
            "qi_gui_egui_key_down",
            vec![s()],
            "整数",
        ));
        // 按键刚按(键名) → 整数：本帧刚按下的边沿（适合跳跃/开火，按住不连发）
        gui_module.add_function(ModuleFunction::new(
            "按键刚按",
            "qi_gui_egui_key_pressed",
            vec![s()],
            "整数",
        ));
        // 任意键刚按() → 整数：本帧有任何键刚按下（"按任意键开始"）
        gui_module.add_function(ModuleFunction::new(
            "任意键刚按",
            "qi_gui_egui_any_key_pressed",
            vec![],
            "整数",
        ));

        // ── 编辑器层（2026-10）──
        // 文字编辑器一类程序用的通用原语，实现见 qi-gui/src/egui_editor.rs。
        // 富文本开始() / 富文本片段(文本, 字号, 样式位, 颜色) / 富文本结束(缩进, 竖线)：
        // 一行由多个片段组成，样式位 1粗 2斜 4等宽 8删除线 16下划线 32行内代码底色，
        // 字号 <=0 用正文字号，颜色 <0 用主题文字色（打包整数 r*65536+g*256+b）
        gui_module.add_function(ModuleFunction::new(
            "富文本开始",
            "qi_gui_egui_rich_begin",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "富文本片段",
            "qi_gui_egui_rich_span",
            vec![s(), i(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "富文本结束",
            "qi_gui_egui_rich_end",
            vec![i(), i()],
            "void",
        ));
        // 代码块(文本, 字号)：等宽 + 底色框，字号 <=0 用等宽默认字号
        gui_module.add_function(ModuleFunction::new(
            "代码块",
            "qi_gui_egui_code_block",
            vec![s(), i()],
            "void",
        ));
        // 分栏开始(左栏千分比) / 分栏下一栏() / 分栏结束()：两栏占满剩余区域
        gui_module.add_function(ModuleFunction::new(
            "分栏开始",
            "qi_gui_egui_columns_begin",
            vec![i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "分栏下一栏",
            "qi_gui_egui_columns_next",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "分栏结束",
            "qi_gui_egui_columns_end",
            vec![],
            "void",
        ));
        // 编辑区(id, 当前值, 等宽, 字号) → 新值：撑满剩余区域、自带滚动的多行输入
        gui_module.add_function(ModuleFunction::new(
            "编辑区",
            "qi_gui_egui_editor",
            vec![s(), s(), i(), i()],
            "字符串",
        ));
        // 编辑区光标() → 最近一次 编辑区 调用后的光标字符下标，没有光标 -1
        gui_module.add_function(ModuleFunction::new(
            "编辑区光标",
            "qi_gui_egui_editor_cursor",
            vec![],
            "整数",
        ));
        // 编辑区光标行() / 编辑区光标列() → 同一个光标在第几行（按换行分）、本行第几个字符，
        // 都从 1 起；没有光标 -1。状态栏「行:列」用，不必把正文切开数
        gui_module.add_function(ModuleFunction::new(
            "编辑区光标行",
            "qi_gui_egui_editor_cursor_row",
            vec![],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "编辑区光标列",
            "qi_gui_egui_editor_cursor_col",
            vec![],
            "整数",
        ));
        // 设置编辑区光标(id, 字符下标)：下一帧生效
        gui_module.add_function(ModuleFunction::new(
            "设置编辑区光标",
            "qi_gui_egui_editor_set_cursor",
            vec![s(), i()],
            "void",
        ));
        // 托管编辑区(id, 等宽, 字号) → 版本：正文由运行时持有、不再每帧往返全文；
        // 内容每改一次版本 +1，qi 只在版本变了时用 编辑区文本 取一次
        gui_module.add_function(ModuleFunction::new(
            "托管编辑区",
            "qi_gui_egui_editor_managed",
            vec![s(), i(), i()],
            "整数",
        ));
        // 设置编辑区文本(id, 文本)：整篇换掉（打开、新建、程序插入），版本 +1，高亮清空
        gui_module.add_function(ModuleFunction::new(
            "设置编辑区文本",
            "qi_gui_egui_editor_set_text",
            vec![s(), s()],
            "void",
        ));
        // 编辑区文本(id) → 托管编辑区的当前正文
        gui_module.add_function(ModuleFunction::new(
            "编辑区文本",
            "qi_gui_egui_editor_text",
            vec![s()],
            "字符串",
        ));
        // 编辑区版本(id) → 内容版本号，没建过的编辑区 0
        gui_module.add_function(ModuleFunction::new(
            "编辑区版本",
            "qi_gui_egui_editor_version",
            vec![s()],
            "整数",
        ));
        // 设置编辑区高亮(id, "起,止,样式;…")：字节区间 + 样式位（1 标题 2 粗 4 斜 8 行内代码
        // 16 链接 32 记号 64 引用 128 代码块 256 删除线 512 列表符号），重叠处按位或
        gui_module.add_function(ModuleFunction::new(
            "设置编辑区高亮",
            "qi_gui_egui_editor_set_highlight",
            vec![s(), s()],
            "void",
        ));
        // 设置高亮颜色(样式位, 颜色)：覆盖某个样式的颜色，颜色 <0 恢复默认（从外观派生）
        gui_module.add_function(ModuleFunction::new(
            "设置高亮颜色",
            "qi_gui_egui_set_highlight_color",
            vec![i(), i()],
            "void",
        ));
        // 组合键(键名, 上档) → 整数：Cmd/Ctrl + 键刚按下；上档=1 要求按着 Shift，=0 要求没按
        gui_module.add_function(ModuleFunction::new(
            "组合键",
            "qi_gui_egui_shortcut",
            vec![s(), i()],
            "整数",
        ));

        // 设置窗口边距(像素)：根区域离窗口边缘多远，默认 10
        gui_module.add_function(ModuleFunction::new(
            "设置窗口边距",
            "qi_gui_egui_window_margin",
            vec![i()],
            "void",
        ));
        // 设置外观(底色, 文字, 弱文字, 强调, 边框, 字号)：全套配色 + 基准字号，颜色是打包整数
        gui_module.add_function(ModuleFunction::new(
            "设置外观",
            "qi_gui_egui_set_appearance",
            vec![i(), i(), i(), i(), i(), i()],
            "void",
        ));
        // 弱标签(文本)：次要信息用的浅色文字
        gui_module.add_function(ModuleFunction::new(
            "弱标签",
            "qi_gui_egui_weak_label",
            vec![s()],
            "void",
        ));
        // 空白(像素)：沿当前布局方向留空
        gui_module.add_function(ModuleFunction::new(
            "空白",
            "qi_gui_egui_add_space",
            vec![i()],
            "void",
        ));
        // 区域开始(高度, 内边距, 背景色, 最大宽)：高度>0 定高，0 随内容，-1 撑满，-(N+1) 撑满让出 N 像素；背景色<0 不画；最大宽>0 居中
        gui_module.add_function(ModuleFunction::new(
            "区域开始",
            "qi_gui_egui_region_begin",
            vec![i(), i(), i(), i()],
            "void",
        ));
        // 区域结束()
        gui_module.add_function(ModuleFunction::new(
            "区域结束",
            "qi_gui_egui_region_end",
            vec![],
            "void",
        ));
        // 右对齐开始()：这一行剩下的宽度里从右往左排
        gui_module.add_function(ModuleFunction::new(
            "右对齐开始",
            "qi_gui_egui_right_begin",
            vec![],
            "void",
        ));
        // 右对齐结束()
        gui_module.add_function(ModuleFunction::new(
            "右对齐结束",
            "qi_gui_egui_right_end",
            vec![],
            "void",
        ));

        // 适应图片(路径, 最大宽) → 1/0：按比例缩到可用宽度（不超过最大宽、不放大），圆角
        gui_module.add_function(ModuleFunction::new(
            "适应图片",
            "qi_gui_egui_image_fit",
            vec![s(), i()],
            "整数",
        ));
        // 拖入文件() → 这一帧拖进窗口的文件路径，多个用换行分开，没有则空串
        gui_module.add_function(ModuleFunction::new(
            "拖入文件",
            "qi_gui_egui_dropped_files",
            vec![],
            "字符串",
        ));
        // 进度拖条(id, 千分比, 宽) → 本帧点/拖到的千分比，没动 -1；宽 <=0 占满
        gui_module.add_function(ModuleFunction::new(
            "进度拖条",
            "qi_gui_egui_seek_bar",
            vec![s(), i(), i()],
            "整数",
        ));
        // 音频位置(句柄) / 音频时长(句柄) → 毫秒（时长给不出时 0）；音频跳到(句柄, 毫秒) → 1/0
        gui_module.add_function(ModuleFunction::new(
            "音频位置",
            "qi_gui_audio_position_ms",
            vec![i()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "音频时长",
            "qi_gui_audio_duration_ms",
            vec![i()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "音频跳到",
            "qi_gui_audio_seek_ms",
            vec![i(), i()],
            "整数",
        ));

        // ── 窗口内视频（2026-10）──
        // ffmpeg 子进程解码（画面 rawvideo RGBA、声音 s16le PCM），声音交给 rodio，
        // 画面以声音为钟同步。没装 ffmpeg 时 视频加载 返回 0，调用方退回封面/外部播放器。
        // 实现见 qi-gui/src/egui_video.rs。
        // 视频可用() → 1/0：本机有没有 ffmpeg + ffprobe
        gui_module.add_function(ModuleFunction::new(
            "视频可用",
            "qi_gui_egui_video_available",
            vec![],
            "整数",
        ));
        // 视频加载(路径) → 句柄，失败 0。加载即解出第一帧当封面，不播放
        gui_module.add_function(ModuleFunction::new(
            "视频加载",
            "qi_gui_egui_video_load",
            vec![s()],
            "整数",
        ));
        // 视频画(句柄, 最大宽) → 1 画面本帧被点了 / 0：按比例占满可用宽度，暂停时中间画播放钮
        gui_module.add_function(ModuleFunction::new(
            "视频画",
            "qi_gui_egui_video_draw",
            vec![i(), i()],
            "整数",
        ));
        // 视频播放(句柄) / 视频暂停(句柄) / 视频释放(句柄)
        gui_module.add_function(ModuleFunction::new(
            "视频播放",
            "qi_gui_egui_video_play",
            vec![i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "视频暂停",
            "qi_gui_egui_video_pause",
            vec![i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "视频释放",
            "qi_gui_egui_video_free",
            vec![i()],
            "void",
        ));
        // 视频跳到(句柄, 毫秒)
        gui_module.add_function(ModuleFunction::new(
            "视频跳到",
            "qi_gui_egui_video_seek",
            vec![i(), i()],
            "void",
        ));
        // 视频位置(句柄) / 视频时长(句柄) → 毫秒
        gui_module.add_function(ModuleFunction::new(
            "视频位置",
            "qi_gui_egui_video_position",
            vec![i()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "视频时长",
            "qi_gui_egui_video_duration",
            vec![i()],
            "整数",
        ));
        // 视频播放中(句柄) → 1/0，放到头自动停
        gui_module.add_function(ModuleFunction::new(
            "视频播放中",
            "qi_gui_egui_video_playing",
            vec![i()],
            "整数",
        ));

        // ── 原生文件对话框（rfd）──
        // 模态；选中返回路径，取消返回空串。实现见 qi-gui/src/native_dialog.rs。
        // 选择打开文件(标题, 扩展名过滤)：过滤写 "md,txt" 或 "图片:png,jpg;音频:mp3"，空串不过滤
        gui_module.add_function(ModuleFunction::new(
            "选择打开文件",
            "qi_gui_dialog_open_file",
            vec![s(), s()],
            "字符串",
        ));
        // 选择保存文件(标题, 默认名)：默认名可带目录，带了就从那个目录开始
        gui_module.add_function(ModuleFunction::new(
            "选择保存文件",
            "qi_gui_dialog_save_file",
            vec![s(), s()],
            "字符串",
        ));
        // 选择文件夹(标题)
        gui_module.add_function(ModuleFunction::new(
            "选择文件夹",
            "qi_gui_dialog_pick_folder",
            vec![s()],
            "字符串",
        ));

        // ── 原生菜单栏（muda，macOS / Windows；Linux 返回 0）──
        // 实现见 qi-gui/src/native_menu.rs。菜单在 应用创建 之后建一次，不要每帧调。
        // 菜单添加(菜单名, 项名, 快捷键) → 编号：快捷键 "Cmd+S" / "Cmd+Shift+S"（Cmd 在
        // macOS 是 ⌘、其它系统是 Ctrl），空串不设；没有原生菜单的平台返回 0
        gui_module.add_function(ModuleFunction::new(
            "菜单添加",
            "qi_gui_menu_add",
            vec![s(), s(), s()],
            "整数",
        ));
        // 菜单分隔线(菜单名)
        gui_module.add_function(ModuleFunction::new(
            "菜单分隔线",
            "qi_gui_menu_separator",
            vec![s()],
            "void",
        ));
        // 菜单添加编辑项(菜单名) → 1/0：撤销/重做/剪切/拷贝/粘贴/全选，作用于有焦点的输入框
        gui_module.add_function(ModuleFunction::new(
            "菜单添加编辑项",
            "qi_gui_menu_add_edit",
            vec![s()],
            "整数",
        ));
        // 菜单被点() → 编号，没有 0。逐帧轮询，一次取一个
        gui_module.add_function(ModuleFunction::new(
            "菜单被点",
            "qi_gui_menu_clicked",
            vec![],
            "整数",
        ));

        // ── 画布精灵（2026-08）──
        // 在画布上贴图片：Scratch「角色」的平替，给儿童编程做小游戏用。
        // 纹理按路径缓存（每帧重解码 PNG 会把帧率打死），加载失败画品红占位方块。
        // 相对路径相对**进程 CWD** 解析（示例约定 cd 到自己目录再跑）。
        // 实现见 qi-gui/src/egui_sprite.rs。
        //
        // 画布图片(路径, x, y, 宽, 高)：左上角对齐，拉伸到宽高（<=0 按原图比例补）
        gui_module.add_function(ModuleFunction::new(
            "画布图片",
            "qi_gui_egui_canvas_image",
            vec![s(), i(), i(), i(), i()],
            "void",
        ));
        // 画布图片旋转(路径, 中心x, 中心y, 宽, 高, 角度)：绕中心转，角度制整数，正数顺时针
        gui_module.add_function(ModuleFunction::new(
            "画布图片旋转",
            "qi_gui_egui_canvas_image_rotated",
            vec![s(), i(), i(), i(), i(), i()],
            "void",
        ));
        // 画布图片翻转(路径, x, y, 宽, 高, 水平翻)：水平翻 != 0 时左右镜像（角色转身用）
        gui_module.add_function(ModuleFunction::new(
            "画布图片翻转",
            "qi_gui_egui_canvas_image_flipped",
            vec![s(), i(), i(), i(), i(), i()],
            "void",
        ));
        // 图片宽(路径) / 图片高(路径) → 整数：原始像素尺寸（等比缩放要用；读不到返回 0）
        gui_module.add_function(ModuleFunction::new(
            "图片宽",
            "qi_gui_egui_image_width",
            vec![s()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "图片高",
            "qi_gui_egui_image_height",
            vec![s()],
            "整数",
        ));
        // 精灵层版本() → 整数：能力探测（无 GUI 的运行时返回 0）
        gui_module.add_function(ModuleFunction::new(
            "精灵层版本",
            "qi_gui_egui_sprite_version",
            vec![],
            "整数",
        ));

        // ── 桌面交互原语（2026-12）──
        // 停靠面板、真模态弹窗、右键上下文菜单、密码框、占位提示输入框、颜色选择、禁用态、轻提示、网格
        gui_module.add_function(ModuleFunction::new(
            "弹出提示",
            "qi_gui_egui_toast_push",
            vec![s(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "顶栏开始",
            "qi_gui_egui_panel_top_begin",
            vec![i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "顶栏结束",
            "qi_gui_egui_panel_top_end",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "底栏开始",
            "qi_gui_egui_panel_bottom_begin",
            vec![i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "底栏结束",
            "qi_gui_egui_panel_bottom_end",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "左栏开始",
            "qi_gui_egui_panel_left_begin",
            vec![s(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "左栏结束",
            "qi_gui_egui_panel_left_end",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "右栏开始",
            "qi_gui_egui_panel_right_begin",
            vec![s(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "右栏结束",
            "qi_gui_egui_panel_right_end",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "弹窗开始",
            "qi_gui_egui_modal_begin",
            vec![s(), s(), i(), i()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "弹窗结束",
            "qi_gui_egui_modal_end",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "右键区域开始",
            "qi_gui_egui_context_area_begin",
            vec![s()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "右键区域结束",
            "qi_gui_egui_context_area_end",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "打开右键菜单",
            "qi_gui_egui_context_menu_open",
            vec![s()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "右键菜单开始",
            "qi_gui_egui_context_menu_begin",
            vec![s()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "右键菜单项",
            "qi_gui_egui_context_menu_item",
            vec![s()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "右键菜单分隔线",
            "qi_gui_egui_context_menu_separator",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "右键菜单结束",
            "qi_gui_egui_context_menu_end",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "密码框",
            "qi_gui_egui_password_edit",
            vec![s(), s()],
            "字符串",
        ));
        gui_module.add_function(ModuleFunction::new(
            "提示输入框",
            "qi_gui_egui_text_edit_hint",
            vec![s(), s(), s()],
            "字符串",
        ));
        gui_module.add_function(ModuleFunction::new(
            "颜色选择",
            "qi_gui_egui_color_picker",
            vec![s(), i()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "禁用开始",
            "qi_gui_egui_disabled_begin",
            vec![i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "禁用结束",
            "qi_gui_egui_disabled_end",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "网格开始",
            "qi_gui_egui_grid_begin",
            vec![s(), s(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "网格下一列",
            "qi_gui_egui_grid_next_col",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "网格换行",
            "qi_gui_egui_grid_next_row",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "网格结束",
            "qi_gui_egui_grid_end",
            vec![],
            "void",
        ));

        // ── 窗口管理、剪贴板与扩展原生对话框（2026-12）──
        gui_module.add_function(ModuleFunction::new(
            "窗口宽",
            "qi_gui_egui_window_width",
            vec![i()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "窗口高",
            "qi_gui_egui_window_height",
            vec![i()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "设置窗口尺寸",
            "qi_gui_egui_window_set_size",
            vec![i(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "设置最小尺寸",
            "qi_gui_egui_window_set_min_size",
            vec![i(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "设置全屏",
            "qi_gui_egui_window_set_fullscreen",
            vec![i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "设置置顶",
            "qi_gui_egui_window_set_always_on_top",
            vec![i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "设置窗口边框",
            "qi_gui_egui_window_set_decorations",
            vec![i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "窗口最小化",
            "qi_gui_egui_window_minimize",
            vec![i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "设置窗口最大化",
            "qi_gui_egui_window_set_maximized",
            vec![i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "窗口聚焦中",
            "qi_gui_egui_window_focused",
            vec![i()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "读取剪贴板",
            "qi_gui_egui_clipboard_get",
            vec![],
            "字符串",
        ));
        gui_module.add_function(ModuleFunction::new(
            "写入剪贴板",
            "qi_gui_egui_clipboard_set",
            vec![s()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "选择多个文件",
            "qi_gui_dialog_open_files",
            vec![s(), s()],
            "字符串",
        ));
        gui_module.add_function(ModuleFunction::new(
            "确认弹窗",
            "qi_gui_dialog_confirm",
            vec![s(), s()],
            "整数",
        ));

        // ── 树形视图、虚拟滚动列表与交互式数据表（2026-12）──
        gui_module.add_function(ModuleFunction::new(
            "树节点开始",
            "qi_gui_egui_tree_node_begin",
            vec![s(), s(), i()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "树节点结束",
            "qi_gui_egui_tree_node_end",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "树叶节点",
            "qi_gui_egui_tree_leaf",
            vec![s(), i()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "虚拟列表开始",
            "qi_gui_egui_virtual_list_begin",
            vec![s(), i(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "虚拟列表起始行",
            "qi_gui_egui_virtual_list_start",
            vec![],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "虚拟列表结束行",
            "qi_gui_egui_virtual_list_end_row",
            vec![],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "虚拟列表结束",
            "qi_gui_egui_virtual_list_end",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "数据表开始",
            "qi_gui_egui_data_table_begin",
            vec![s(), s(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "数据表表头",
            "qi_gui_egui_data_table_header",
            vec![s(), i()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "数据表行开始",
            "qi_gui_egui_data_table_row_begin",
            vec![i(), i()],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "数据表下一列",
            "qi_gui_egui_data_table_cell_next",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "数据表行结束",
            "qi_gui_egui_data_table_row_end",
            vec![],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "数据表结束",
            "qi_gui_egui_data_table_end",
            vec![],
            "void",
        ));

        // ── 进阶 2D 画布原语（2026-12）──
        gui_module.add_function(ModuleFunction::new(
            "画布圆角矩形",
            "qi_gui_egui_canvas_rounded_rect",
            vec![i(), i(), i(), i(), i(), i(), i(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "画布矩形框",
            "qi_gui_egui_canvas_rect_stroke",
            vec![i(), i(), i(), i(), i(), i(), i(), i(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "画布透明圆",
            "qi_gui_egui_canvas_circle_rgba",
            vec![i(), i(), i(), i(), i(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "画布圆环",
            "qi_gui_egui_canvas_circle_stroke",
            vec![i(), i(), i(), i(), i(), i(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "画布透明线",
            "qi_gui_egui_canvas_line_rgba",
            vec![i(), i(), i(), i(), i(), i(), i(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "画布多边形",
            "qi_gui_egui_canvas_polygon",
            vec![s(), i(), i(), i(), i(), i(), i(), i(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "画布折线",
            "qi_gui_egui_canvas_polyline",
            vec![s(), i(), i(), i(), i(), i()],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "画布贝塞尔",
            "qi_gui_egui_canvas_bezier",
            vec![
                i(),
                i(),
                i(),
                i(),
                i(),
                i(),
                i(),
                i(),
                i(),
                i(),
                i(),
                i(),
                i(),
            ],
            "void",
        ));
        gui_module.add_function(ModuleFunction::new(
            "画布按下",
            "qi_gui_egui_canvas_mouse_down",
            vec![],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "画布右键点击",
            "qi_gui_egui_canvas_right_clicked",
            vec![],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "画布滚轮",
            "qi_gui_egui_canvas_scroll_delta",
            vec![],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "画布拖拽X",
            "qi_gui_egui_canvas_drag_x",
            vec![],
            "整数",
        ));
        gui_module.add_function(ModuleFunction::new(
            "画布拖拽Y",
            "qi_gui_egui_canvas_drag_y",
            vec![],
            "整数",
        ));

        // Register module with various names
        self.modules
            .insert("图形化".to_string(), gui_module.clone());
        self.modules
            .insert("标准库.图形化".to_string(), gui_module.clone());
        self.modules.insert("GUI".to_string(), gui_module);
    }

    /// 注册列表模块
    fn register_list_module(&mut self) {
        let mut list_module = Module::new("列表");

        // 整数列表
        list_module.add_function(ModuleFunction::new(
            "创建整数列表",
            "qi_list_int_create",
            vec![],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "添加整数",
            "qi_list_int_push",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "获取整数",
            "qi_list_int_get",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "设置整数",
            "qi_list_int_set",
            vec!["整数".to_string(), "整数".to_string(), "整数".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "整数列表大小",
            "qi_list_int_size",
            vec!["整数".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "弹出整数",
            "qi_list_int_pop",
            vec!["整数".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "清空整数列表",
            "qi_list_int_clear",
            vec!["整数".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "删除整数元素",
            "qi_list_int_remove",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "插入整数",
            "qi_list_int_insert",
            vec!["整数".to_string(), "整数".to_string(), "整数".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "包含整数",
            "qi_list_int_contains",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "查找整数索引",
            "qi_list_int_index_of",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));

        // 浮点数列表
        list_module.add_function(ModuleFunction::new(
            "创建浮点列表",
            "qi_list_float_create",
            vec![],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "添加浮点数",
            "qi_list_float_push",
            vec!["整数".to_string(), "浮点数".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "获取浮点数",
            "qi_list_float_get",
            vec!["整数".to_string(), "整数".to_string()],
            "浮点数",
        ));
        list_module.add_function(ModuleFunction::new(
            "浮点列表大小",
            "qi_list_float_size",
            vec!["整数".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "清空浮点列表",
            "qi_list_float_clear",
            vec!["整数".to_string()],
            "整数",
        ));

        // 字符串列表
        list_module.add_function(ModuleFunction::new(
            "创建字符串列表",
            "qi_list_string_create",
            vec![],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "添加字符串",
            "qi_list_string_push",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "获取字符串",
            "qi_list_string_get",
            vec!["整数".to_string(), "整数".to_string()],
            "字符串",
        ));
        list_module.add_function(ModuleFunction::new(
            "字符串列表大小",
            "qi_list_string_size",
            vec!["整数".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "清空字符串列表",
            "qi_list_string_clear",
            vec!["整数".to_string()],
            "整数",
        ));
        // 列表句柄 → 数组<字符串>。`对于 x 在 y` 和 HTML 的 `对于={项 在 表}`
        // 要的是数组，而 分割 / 数据库查询 给的都是列表句柄 —— 中间就差这一步。
        list_module.add_function(ModuleFunction::new(
            "转字符串数组",
            "qi_list_string_to_array",
            vec!["整数".to_string()],
            "字符串数组",
        ));

        // 指针列表
        list_module.add_function(ModuleFunction::new(
            "创建指针列表",
            "qi_list_ptr_create",
            vec![],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "添加指针",
            "qi_list_ptr_push",
            vec!["整数".to_string(), "指针".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "获取指针",
            "qi_list_ptr_get",
            vec!["整数".to_string(), "整数".to_string()],
            "指针",
        ));
        list_module.add_function(ModuleFunction::new(
            "设置指针",
            "qi_list_ptr_set",
            vec!["整数".to_string(), "整数".to_string(), "指针".to_string()],
            "整数",
        ));
        list_module.add_function(ModuleFunction::new(
            "指针列表大小",
            "qi_list_ptr_size",
            vec!["整数".to_string()],
            "整数",
        ));

        // 通用操作
        list_module.add_function(ModuleFunction::new(
            "删除列表",
            "qi_list_free",
            vec!["整数".to_string()],
            "整数",
        ));

        self.modules.insert("列表".to_string(), list_module.clone());
        self.modules.insert("标准库.列表".to_string(), list_module);
    }

    /// 注册哈希表模块
    fn register_hashmap_module(&mut self) {
        let mut map_module = Module::new("哈希表");

        // 整数哈希表
        map_module.add_function(ModuleFunction::new(
            "创建整数表",
            "qi_hashmap_int_create",
            vec![],
            "整数",
        ));
        map_module.add_function(ModuleFunction::new(
            "设置整数",
            "qi_hashmap_int_set",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()],
            "整数",
        ));
        map_module.add_function(ModuleFunction::new(
            "获取整数",
            "qi_hashmap_int_get",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        // 包含键 / 删除键：通用分派（整数/浮点/字符串表统一），此前只认整数表
        map_module.add_function(ModuleFunction::new(
            "包含键",
            "qi_hashmap_contains",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        map_module.add_function(ModuleFunction::new(
            "删除键",
            "qi_hashmap_remove",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        map_module.add_function(ModuleFunction::new(
            "表大小",
            "qi_hashmap_int_size",
            vec!["整数".to_string()],
            "整数",
        ));
        map_module.add_function(ModuleFunction::new(
            "清空表",
            "qi_hashmap_int_clear",
            vec!["整数".to_string()],
            "整数",
        ));

        // 浮点数哈希表
        map_module.add_function(ModuleFunction::new(
            "创建浮点表",
            "qi_hashmap_float_create",
            vec![],
            "整数",
        ));
        map_module.add_function(ModuleFunction::new(
            "设置浮点数",
            "qi_hashmap_float_set",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "浮点数".to_string(),
            ],
            "整数",
        ));
        map_module.add_function(ModuleFunction::new(
            "获取浮点数",
            "qi_hashmap_float_get",
            vec!["整数".to_string(), "字符串".to_string()],
            "浮点数",
        ));
        map_module.add_function(ModuleFunction::new(
            "浮点表大小",
            "qi_hashmap_float_size",
            vec!["整数".to_string()],
            "整数",
        ));

        // 字符串哈希表
        map_module.add_function(ModuleFunction::new(
            "创建字符串表",
            "qi_hashmap_string_create",
            vec![],
            "整数",
        ));
        map_module.add_function(ModuleFunction::new(
            "设置字符串",
            "qi_hashmap_string_set",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        map_module.add_function(ModuleFunction::new(
            "获取字符串",
            "qi_hashmap_string_get",
            vec!["整数".to_string(), "字符串".to_string()],
            "字符串",
        ));
        map_module.add_function(ModuleFunction::new(
            "字符串表大小",
            "qi_hashmap_string_size",
            vec!["整数".to_string()],
            "整数",
        ));

        // 通用操作
        map_module.add_function(ModuleFunction::new(
            "释放表",
            "qi_hashmap_free",
            vec!["整数".to_string()],
            "整数",
        ));

        self.modules
            .insert("哈希表".to_string(), map_module.clone());
        self.modules.insert("标准库.哈希表".to_string(), map_module);
    }

    /// 注册JSON模块
    fn register_json_module(&mut self) {
        let mut json_module = Module::new("JSON");

        // JSON编码
        json_module.add_function(ModuleFunction::new(
            "编码",
            "qi_json_encode",
            vec!["字符串".to_string()], // 接受任意对象的字符串表示
            "字符串",                   // 返回JSON字符串
        ));

        // JSON解码
        json_module.add_function(ModuleFunction::new(
            "解码",
            "qi_json_decode",
            vec!["字符串".to_string()], // JSON字符串
            "整数",                     // 返回JSON对象句柄
        ));

        // JSON对象操作
        json_module.add_function(ModuleFunction::new(
            "创建对象",
            "qi_json_create_object",
            vec![],
            "整数", // 返回JSON对象句柄
        ));

        json_module.add_function(ModuleFunction::new(
            "创建数组",
            "qi_json_create_array",
            vec![],
            "整数", // 返回JSON数组句柄
        ));

        // 对象字段设置
        json_module.add_function(ModuleFunction::new(
            "设置字符串",
            "qi_json_set_string",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 对象句柄, 键, 值
            "整数", // 返回状态
        ));

        json_module.add_function(ModuleFunction::new(
            "设置整数",
            "qi_json_set_int",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()], // 对象句柄, 键, 值
            "整数",                                                             // 返回状态
        ));

        json_module.add_function(ModuleFunction::new(
            "设置浮点数",
            "qi_json_set_float",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "浮点数".to_string(),
            ], // 对象句柄, 键, 值
            "整数", // 返回状态
        ));

        json_module.add_function(ModuleFunction::new(
            "设置布尔",
            "qi_json_set_bool",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()], // 对象句柄, 键, 值(0/1)
            "整数",                                                             // 返回状态
        ));

        json_module.add_function(ModuleFunction::new(
            "设置对象",
            "qi_json_set_object",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()], // 对象句柄, 键, 子对象句柄
            "整数",                                                             // 返回状态
        ));

        json_module.add_function(ModuleFunction::new(
            "设置数组",
            "qi_json_set_array",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()], // 对象句柄, 键, 数组句柄
            "整数",                                                             // 返回状态
        ));

        // 对象字段获取
        json_module.add_function(ModuleFunction::new(
            "获取字符串",
            "qi_json_get_string",
            vec!["整数".to_string(), "字符串".to_string()], // 对象句柄, 键
            "字符串",                                       // 返回值
        ));

        json_module.add_function(ModuleFunction::new(
            "获取整数",
            "qi_json_get_int",
            vec!["整数".to_string(), "字符串".to_string()], // 对象句柄, 键
            "整数",                                         // 返回值
        ));

        json_module.add_function(ModuleFunction::new(
            "获取浮点数",
            "qi_json_get_float",
            vec!["整数".to_string(), "字符串".to_string()], // 对象句柄, 键
            "浮点数",                                       // 返回值
        ));

        json_module.add_function(ModuleFunction::new(
            "获取布尔",
            "qi_json_get_bool",
            vec!["整数".to_string(), "字符串".to_string()], // 对象句柄, 键
            "整数",                                         // 返回值(0/1)
        ));

        json_module.add_function(ModuleFunction::new(
            "获取对象",
            "qi_json_get_object",
            vec!["整数".to_string(), "字符串".to_string()], // 对象句柄, 键
            "整数",                                         // 返回子对象句柄
        ));

        json_module.add_function(ModuleFunction::new(
            "获取数组",
            "qi_json_get_array",
            vec!["整数".to_string(), "字符串".to_string()], // 对象句柄, 键
            "整数",                                         // 返回数组句柄
        ));

        // 数组操作
        json_module.add_function(ModuleFunction::new(
            "数组添加字符串",
            "qi_json_array_push_string",
            vec!["整数".to_string(), "字符串".to_string()], // 数组句柄, 值
            "整数",                                         // 返回状态
        ));

        json_module.add_function(ModuleFunction::new(
            "数组添加整数",
            "qi_json_array_push_int",
            vec!["整数".to_string(), "整数".to_string()], // 数组句柄, 值
            "整数",                                       // 返回状态
        ));

        json_module.add_function(ModuleFunction::new(
            "数组添加浮点数",
            "qi_json_array_push_float",
            vec!["整数".to_string(), "浮点数".to_string()], // 数组句柄, 值
            "整数",                                         // 返回状态
        ));

        json_module.add_function(ModuleFunction::new(
            "数组添加布尔",
            "qi_json_array_push_bool",
            vec!["整数".to_string(), "整数".to_string()], // 数组句柄, 值(0/1)
            "整数",                                       // 返回状态
        ));

        json_module.add_function(ModuleFunction::new(
            "数组添加对象",
            "qi_json_array_push_object",
            vec!["整数".to_string(), "整数".to_string()], // 数组句柄, 对象句柄
            "整数",                                       // 返回状态
        ));

        // 数组访问
        json_module.add_function(ModuleFunction::new(
            "数组获取字符串",
            "qi_json_array_get_string",
            vec!["整数".to_string(), "整数".to_string()], // 数组句柄, 索引
            "字符串",                                     // 返回值
        ));

        json_module.add_function(ModuleFunction::new(
            "数组获取整数",
            "qi_json_array_get_int",
            vec!["整数".to_string(), "整数".to_string()], // 数组句柄, 索引
            "整数",                                       // 返回值
        ));

        json_module.add_function(ModuleFunction::new(
            "数组获取浮点数",
            "qi_json_array_get_float",
            vec!["整数".to_string(), "整数".to_string()], // 数组句柄, 索引
            "浮点数",                                     // 返回值
        ));

        json_module.add_function(ModuleFunction::new(
            "数组获取布尔",
            "qi_json_array_get_bool",
            vec!["整数".to_string(), "整数".to_string()], // 数组句柄, 索引
            "整数",                                       // 返回值(0/1)
        ));

        json_module.add_function(ModuleFunction::new(
            "数组获取对象",
            "qi_json_array_get_object",
            vec!["整数".to_string(), "整数".to_string()], // 数组句柄, 索引
            "整数",                                       // 返回对象句柄
        ));
        // 数组元素本身是数组时用这个（数组获取对象 只认对象，取不出嵌套数组）
        json_module.add_function(ModuleFunction::new(
            "数组获取数组",
            "qi_json_array_get_array",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));

        // 工具函数
        json_module.add_function(ModuleFunction::new(
            "数组长度",
            "qi_json_array_length",
            vec!["整数".to_string()], // 数组句柄
            "整数",                   // 返回长度
        ));

        // 按显示形态取值 —— 通用表格渲染要的就是它：不必先知道列是什么类型。
        // 只有 获取字符串 的话，数字列一律渲染成空白，而空白看着像「没数据」。
        json_module.add_function(ModuleFunction::new(
            "取显示值",
            "qi_json_get_display",
            vec!["整数".to_string(), "字符串".to_string()],
            "字符串",
        ));

        // 对象的键列表 —— 没有它就没法遍历一个对象（合并载荷、导出字段都要）
        json_module.add_function(ModuleFunction::new(
            "键列表",
            "qi_json_object_keys",
            vec!["整数".to_string()],
            "字符串数组",
        ));
        json_module.add_function(ModuleFunction::new(
            "是否包含键",
            "qi_json_has_key",
            vec!["整数".to_string(), "字符串".to_string()], // 对象句柄, 键
            "整数",                                         // 返回1或0
        ));
        // 语义相等：对象不看键序，数字按值比（1 与 1.0 相等）。直接比 转字符串
        // 的结果是错的 —— 运行时开了 preserve_order，同一个对象字段顺序不同就是两个串。
        json_module.add_function(ModuleFunction::new(
            "相等",
            "qi_json_equal",
            vec!["整数".to_string(), "整数".to_string()], // 句柄甲, 句柄乙
            "整数",                                       // 返回1或0
        ));

        // 按结构描述检查 JSON 文本：没问题返回空串，否则返回第一处问题。尝试JSON解码 用它
        json_module.add_function(ModuleFunction::new(
            "校验",
            "qi_json_check",
            vec!["字符串".to_string(), "字符串".to_string()], // JSON 文本, 结构（JSON Schema 子集）
            "字符串",
        ));

        json_module.add_function(ModuleFunction::new(
            "转字符串",
            "qi_json_to_string",
            vec!["整数".to_string()], // 对象或数组句柄
            "字符串",                 // 返回JSON字符串
        ));

        json_module.add_function(ModuleFunction::new(
            "格式化",
            "qi_json_to_string_pretty",
            vec!["整数".to_string()], // 对象或数组句柄
            "字符串",                 // 返回格式化的JSON字符串
        ));

        json_module.add_function(ModuleFunction::new(
            "从键值",
            "qi_json_from_pairs",
            vec!["字符串".to_string()], // 形如 "键=值;键2=值2"
            "字符串",                   // 返回JSON字符串
        ));

        json_module.add_function(ModuleFunction::new(
            "从文本",
            "qi_json_from_text",
            vec!["字符串".to_string()],
            "字符串", // 返回 {"结果":"..."}
        ));

        // 内存管理
        json_module.add_function(ModuleFunction::new(
            "删除",
            "qi_json_free",
            vec!["整数".to_string()], // JSON对象或数组句柄
            "整数",                   // 返回状态
        ));

        // 枚举序号：候选名(逗号分隔) 里找值的下标 —— 询问::<T> 反序列化枚举字段用
        json_module.add_function(ModuleFunction::new(
            "枚举序号",
            "qi_json_enum_tag",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));

        // 对象字段(JSON数组) → Qi 原生数组（询问 数组字段反序列化；rc=1 交出）
        json_module.add_function(ModuleFunction::new(
            "字段字符串数组",
            "qi_json_field_str_array",
            vec!["整数".to_string(), "字符串".to_string()],
            "字符串数组",
        ));
        json_module.add_function(ModuleFunction::new(
            "字段整数数组",
            "qi_json_field_int_array",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数数组",
        ));
        json_module.add_function(ModuleFunction::new(
            "字段浮点数组",
            "qi_json_field_float_array",
            vec!["整数".to_string(), "字符串".to_string()],
            "浮点数组",
        ));
        // n 槽指针数组分配（询问 数组of结构体反序列化用；槽零初始化，rc=1 交出。
        // 返回类型标"字符串数组"=数组(指针)——结构体元素同为指针槽，运行时布局相同）
        json_module.add_function(ModuleFunction::new(
            "分配对象数组",
            "qi_json_alloc_obj_array",
            vec!["整数".to_string()],
            "字符串数组",
        ));

        // Register module with both Chinese and path formats
        self.modules.insert("JSON".to_string(), json_module.clone());
        self.modules.insert("标准库.JSON".to_string(), json_module);
    }

    /// 注册MCP服务器模块
    fn register_mcp_module(&mut self) {
        let mut mcp_module = Module::new("MCP服务器");

        // 服务器管理
        mcp_module.add_function(ModuleFunction::new(
            "创建服务器",
            "qi_mcp_create_server",
            vec![
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 名称, 版本, 描述
            "整数", // 返回服务器ID
        ));

        mcp_module.add_function(ModuleFunction::new(
            "启动服务器",
            "qi_mcp_start_server",
            vec!["整数".to_string()], // 服务器ID
            "i32",                    // 返回状态 (FFI返回i32)
        ));

        mcp_module.add_function(ModuleFunction::new(
            "停止服务器",
            "qi_mcp_stop_server",
            vec!["整数".to_string()], // 服务器ID
            "i32",                    // 返回状态 (FFI返回i32)
        ));

        mcp_module.add_function(ModuleFunction::new(
            "是否运行中",
            "qi_mcp_is_running",
            vec!["整数".to_string()], // 服务器ID
            "i32",                    // 返回1或0 (FFI返回i32)
        ));

        mcp_module.add_function(ModuleFunction::new(
            "销毁服务器",
            "qi_mcp_destroy_server",
            vec!["整数".to_string()], // 服务器ID
            "i32",                    // 返回状态 (FFI返回i32)
        ));

        mcp_module.add_function(ModuleFunction::new(
            "获取服务器信息",
            "qi_mcp_get_server_info",
            vec!["整数".to_string()], // 服务器ID
            "ptr",                    // 返回JSON字符串 (FFI返回*mut c_char)
        ));

        // 工具管理
        mcp_module.add_function(ModuleFunction::new(
            "注册工具",
            "qi_mcp_register_tool",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 服务器ID, 工具名, 描述
            "i32", // 返回状态 (FFI返回i32)
        ));

        mcp_module.add_function(ModuleFunction::new(
            "执行工具",
            "qi_mcp_call_tool",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 服务器ID, 工具名, 参数JSON
            "ptr", // 返回结果JSON (FFI返回*mut c_char)
        ));

        mcp_module.add_function(ModuleFunction::new(
            "列出工具",
            "qi_mcp_list_tools",
            vec!["整数".to_string()], // 服务器ID
            "ptr",                    // 返回JSON数组 (FFI返回*mut c_char)
        ));

        // 资源管理
        mcp_module.add_function(ModuleFunction::new(
            "注册资源",
            "qi_mcp_register_resource",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
            ], // 服务器ID, URI, 名称, 描述, 类型
            "i32", // 返回状态 (FFI返回i32)
        ));

        mcp_module.add_function(ModuleFunction::new(
            "列出资源",
            "qi_mcp_list_resources",
            vec!["整数".to_string()], // 服务器ID
            "ptr",                    // 返回JSON数组 (FFI返回*mut c_char)
        ));

        // 提示管理
        mcp_module.add_function(ModuleFunction::new(
            "注册提示",
            "qi_mcp_register_prompt",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 服务器ID, 名称, 描述, 模板
            "i32", // 返回状态 (FFI返回i32)
        ));

        mcp_module.add_function(ModuleFunction::new(
            "获取提示",
            "qi_mcp_get_prompt",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 服务器ID, 提示名, 参数JSON
            "ptr", // 返回填充后的文本 (FFI返回*mut c_char)
        ));

        mcp_module.add_function(ModuleFunction::new(
            "列出提示",
            "qi_mcp_list_prompts",
            vec!["整数".to_string()], // 服务器ID
            "ptr",                    // 返回JSON数组 (FFI返回*mut c_char)
        ));

        // 添加工具参数
        mcp_module.add_function(ModuleFunction::new(
            "添加工具参数",
            "qi_mcp_add_tool_parameter",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
            ],
            // 服务器ID, 工具名, 参数名, 参数类型, 参数描述, 是否必需
            "i32", // 返回状态 (FFI返回i32)
        ));

        // 设置工具回调
        mcp_module.add_function(ModuleFunction::new(
            "设置工具回调",
            "qi_mcp_set_tool_callback",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 服务器ID, 工具名, 回调ID
            "i32", // 返回状态 (FFI返回i32)
        ));

        // 设置工具回调闭包对象指针 (Qi 闭包对象版本)
        mcp_module.add_function(ModuleFunction::new(
            "设置工具回调指针",
            "qi_mcp_set_tool_callback_ptr",
            vec!["整数".to_string(), "字符串".to_string(), "指针".to_string()], // 服务器ID, 工具名, Qi闭包对象指针
            "i32", // 返回状态 (FFI返回i32)
        ));

        // 设置工具原始 inputSchema (完整 JSON Schema 字符串)
        mcp_module.add_function(ModuleFunction::new(
            "设置工具schema",
            "qi_mcp_set_tool_schema",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 服务器ID, 工具名, inputSchema JSON
            "i32", // 返回状态 (FFI返回i32)
        ));

        // stdio JSON-RPC 2.0 服务器主循环 (阻塞直到 stdin EOF)
        mcp_module.add_function(ModuleFunction::new(
            "运行stdio",
            "qi_mcp_serve_stdio",
            vec!["整数".to_string()], // 服务器ID
            "i32",                    // 返回状态
        ));

        // Streamable HTTP 传输主循环 (阻塞)
        mcp_module.add_function(ModuleFunction::new(
            "运行HTTP",
            "qi_mcp_serve_http",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()], // 服务器ID, 主机, 端口
            "i32",                                                              // 返回状态
        ));

        // 资源内容管理
        mcp_module.add_function(ModuleFunction::new(
            "设置资源文本内容",
            "qi_mcp_set_resource_text_content",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 服务器ID, URI, 内容
            "i32", // 返回状态 (FFI返回i32)
        ));

        mcp_module.add_function(ModuleFunction::new(
            "设置资源JSON内容",
            "qi_mcp_set_resource_json_content",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 服务器ID, URI, JSON内容
            "i32", // 返回状态 (FFI返回i32)
        ));

        mcp_module.add_function(ModuleFunction::new(
            "读取资源文本",
            "qi_mcp_read_resource_text",
            vec!["整数".to_string(), "字符串".to_string()], // 服务器ID, URI
            "ptr",                                          // 返回文本内容 (FFI返回*mut c_char)
        ));

        mcp_module.add_function(ModuleFunction::new(
            "读取资源JSON",
            "qi_mcp_read_resource_json",
            vec!["整数".to_string(), "字符串".to_string()], // 服务器ID, URI
            "ptr",                                          // 返回JSON内容 (FFI返回*mut c_char)
        ));

        // 内存管理
        mcp_module.add_function(ModuleFunction::new(
            "释放字符串",
            "qi_mcp_free_string",
            vec!["字符串".to_string()], // 字符串指针
            "void",
        ));

        // P2: 服务器→客户端推送通知
        mcp_module.add_function(ModuleFunction::new(
            "通知工具变更",
            "qi_mcp_notify_tools_changed",
            vec!["整数".to_string()], // 服务器ID
            "i32",                    // 返回状态
        ));

        mcp_module.add_function(ModuleFunction::new(
            "通知资源变更",
            "qi_mcp_notify_resources_changed",
            vec!["整数".to_string()], // 服务器ID
            "i32",                    // 返回状态
        ));

        mcp_module.add_function(ModuleFunction::new(
            "通知提示变更",
            "qi_mcp_notify_prompts_changed",
            vec!["整数".to_string()], // 服务器ID
            "i32",                    // 返回状态
        ));

        mcp_module.add_function(ModuleFunction::new(
            "日志消息",
            "qi_mcp_log_message",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // 服务器ID, 级别, 消息
            "i32", // 返回状态
        ));

        mcp_module.add_function(ModuleFunction::new(
            "通知进度",
            "qi_mcp_notify_progress",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
                "整数".to_string(),
            ], // 服务器ID, token, progress, total
            "i32", // 返回状态
        ));

        // Register module with various names
        self.modules
            .insert("MCP服务器".to_string(), mcp_module.clone());
        self.modules
            .insert("标准库.MCP服务器".to_string(), mcp_module.clone());
        self.modules.insert("MCP".to_string(), mcp_module);
    }

    /// 注册 MCP 客户端核心模块（标准库.MCP客户端）
    fn register_mcp_client_module(&mut self) {
        let mut m = Module::new("MCP客户端");

        // 连接 stdio MCP server（启动子进程）
        m.add_function(ModuleFunction::new(
            "连接stdio",
            "qi_mcpc_connect_stdio",
            vec!["字符串".to_string(), "字符串".to_string()], // cmd, args_json
            "整数",                                           // conn_id (>0=成功)
        ));

        // 连接 HTTP/HTTPS (Streamable) MCP server
        m.add_function(ModuleFunction::new(
            "连接http",
            "qi_mcpc_connect_http",
            vec!["字符串".to_string()], // base_url
            "整数",                     // conn_id (>0=成功)
        ));

        // 连接 HTTP/HTTPS (Streamable) MCP server（带自定义请求头 JSON，如 Bearer Token）
        m.add_function(ModuleFunction::new(
            "连接http带头",
            "qi_mcpc_connect_http_with_headers",
            vec!["字符串".to_string(), "字符串".to_string()], // base_url, headers_json
            "整数",                                           // conn_id (>0=成功)
        ));

        // 发送 MCP 请求，返回 result 字段 JSON 串
        m.add_function(ModuleFunction::new(
            "请求",
            "qi_mcpc_request",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ], // conn_id, method, params_json
            "字符串", // result JSON 串
        ));

        // 关闭连接
        m.add_function(ModuleFunction::new(
            "关闭",
            "qi_mcpc_close",
            vec!["整数".to_string()], // conn_id
            "整数",
        ));

        // P4b: server→client 双向（仅 stdio）
        // 注册 sampling/createMessage 处理器（Qi 闭包对象指针）
        m.add_function(ModuleFunction::new(
            "设置采样处理",
            "qi_mcpc_set_sampling_handler",
            vec!["整数".to_string(), "指针".to_string()], // conn_id, Qi 闭包对象指针
            "i32",
        ));

        // 注册 elicitation/create 处理器（Qi 闭包对象指针）
        m.add_function(ModuleFunction::new(
            "设置询问处理",
            "qi_mcpc_set_elicitation_handler",
            vec!["整数".to_string(), "指针".to_string()],
            "整数",
        ));

        // 设置 roots/list 返回的 roots 数组（JSON 串）
        m.add_function(ModuleFunction::new(
            "设置根目录",
            "qi_mcpc_set_roots",
            vec!["整数".to_string(), "字符串".to_string()], // conn_id, roots_json
            "i32",
        ));

        // 排空缓冲的 server→client 通知（JSON 数组串）
        m.add_function(ModuleFunction::new(
            "取通知",
            "qi_mcpc_drain_notifications",
            vec!["整数".to_string()], // conn_id
            "字符串",
        ));

        // 内存管理（Qi 通常不需要手动调用）
        m.add_function(ModuleFunction::new(
            "释放字符串",
            "qi_mcpc_free_string",
            vec!["字符串".to_string()],
            "void",
        ));

        // Register module with canonical and short names
        self.modules.insert("MCP客户端".to_string(), m.clone());
        self.modules.insert("标准库.MCP客户端".to_string(), m);
    }

    /// 注册时间模块
    fn register_datetime_module(&mut self) {
        let mut dt_module = Module::new("时间");

        // 当前时间
        dt_module.add_function(ModuleFunction::new(
            "现在",
            "qi_datetime_now",
            vec![],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "现在毫秒",
            "qi_datetime_now_millis",
            vec![],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "当前毫秒",
            "qi_datetime_now_millis",
            vec![],
            "整数",
        )); // 别名，用于 Web 框架
        dt_module.add_function(ModuleFunction::new(
            "现在微秒",
            "qi_datetime_now_micros",
            vec![],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "现在纳秒",
            "qi_datetime_now_nanos",
            vec![],
            "整数",
        ));
        // 本地时区一族。时间戳永远是 Unix 秒（绝对时刻），上面的 年/月/日/时… 按 UTC 拆；
        // 要墙上的钟就用「本地」前缀这一套。本地时间() 返回的是本地墙钟读数
        // （= 转本地(现在())），只能拿给 年/时/格式化 这类 UTC 系函数读分量。
        dt_module.add_function(ModuleFunction::new(
            "本地时间",
            "qi_datetime_now_local",
            vec![],
            "整数",
        ));
        for (name, ffi) in [
            ("时区偏移", "qi_datetime_local_offset"),
            ("转本地", "qi_datetime_to_local"),
            ("从本地", "qi_datetime_from_local"),
            ("本地年", "qi_datetime_local_year"),
            ("本地月", "qi_datetime_local_month"),
            ("本地日", "qi_datetime_local_day"),
            ("本地时", "qi_datetime_local_hour"),
            ("本地分", "qi_datetime_local_minute"),
            ("本地秒", "qi_datetime_local_second"),
            ("本地星期几", "qi_datetime_local_weekday"),
            ("本地季度", "qi_datetime_local_quarter"),
            ("本地年的第几天", "qi_datetime_local_day_of_year"),
            ("本地当天开始", "qi_datetime_local_start_of_day"),
            ("本地当天结束", "qi_datetime_local_end_of_day"),
            ("是本地今天", "qi_datetime_is_local_today"),
        ] {
            dt_module.add_function(ModuleFunction::new(
                name,
                ffi,
                vec!["整数".to_string()],
                "整数",
            ));
        }
        dt_module.add_function(ModuleFunction::new(
            "从本地年月日",
            "qi_datetime_from_local_ymd",
            vec!["整数".to_string(), "整数".to_string(), "整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "从本地年月日时分秒",
            "qi_datetime_from_local_ymdhms",
            vec!["整数".to_string(); 6],
            "整数",
        ));

        // 格式化
        dt_module.add_function(ModuleFunction::new(
            "格式化",
            "qi_datetime_format",
            vec!["整数".to_string(), "字符串".to_string()],
            "字符串",
        ));
        dt_module.add_function(ModuleFunction::new(
            "格式化本地",
            "qi_datetime_format_local",
            vec!["整数".to_string(), "字符串".to_string()],
            "字符串",
        ));

        // 解析
        dt_module.add_function(ModuleFunction::new(
            "解析",
            "qi_datetime_parse",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "解析本地",
            "qi_datetime_parse_local",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));

        // 日期组件
        dt_module.add_function(ModuleFunction::new(
            "年",
            "qi_datetime_year",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "月",
            "qi_datetime_month",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "日",
            "qi_datetime_day",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "时",
            "qi_datetime_hour",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "分",
            "qi_datetime_minute",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "秒",
            "qi_datetime_second",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "星期几",
            "qi_datetime_weekday",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "季度",
            "qi_datetime_quarter",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "年的第几天",
            "qi_datetime_day_of_year",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "年的第几周",
            "qi_datetime_week_of_year",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "毫秒",
            "qi_datetime_millisecond",
            vec!["整数".to_string()],
            "整数",
        ));

        // 日期计算
        dt_module.add_function(ModuleFunction::new(
            "加秒",
            "qi_datetime_add_seconds",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "加分钟",
            "qi_datetime_add_minutes",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "加小时",
            "qi_datetime_add_hours",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "加天",
            "qi_datetime_add_days",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "加周",
            "qi_datetime_add_weeks",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "加月",
            "qi_datetime_add_months",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "加年",
            "qi_datetime_add_years",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "相差天数",
            "qi_datetime_diff_days",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "相差小时",
            "qi_datetime_diff_hours",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "相差分钟",
            "qi_datetime_diff_minutes",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "相差秒数",
            "qi_datetime_diff_seconds",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));

        // 日期创建
        dt_module.add_function(ModuleFunction::new(
            "从年月日",
            "qi_datetime_from_ymd",
            vec!["整数".to_string(), "整数".to_string(), "整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "从年月日时分秒",
            "qi_datetime_from_ymdhms",
            vec![
                "整数".to_string(),
                "整数".to_string(),
                "整数".to_string(),
                "整数".to_string(),
                "整数".to_string(),
                "整数".to_string(),
            ],
            "整数",
        ));

        // 工具函数
        dt_module.add_function(ModuleFunction::new(
            "是闰年",
            "qi_datetime_is_leap_year",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "月天数",
            "qi_datetime_days_in_month",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));

        // 时间边界
        dt_module.add_function(ModuleFunction::new(
            "当天开始",
            "qi_datetime_start_of_day",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "当天结束",
            "qi_datetime_end_of_day",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "本周开始",
            "qi_datetime_start_of_week",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "本周结束",
            "qi_datetime_end_of_week",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "本月开始",
            "qi_datetime_start_of_month",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "本月结束",
            "qi_datetime_end_of_month",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "本年开始",
            "qi_datetime_start_of_year",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "本年结束",
            "qi_datetime_end_of_year",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "本季度开始",
            "qi_datetime_start_of_quarter",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "本季度结束",
            "qi_datetime_end_of_quarter",
            vec!["整数".to_string()],
            "整数",
        ));

        // 时间判断
        dt_module.add_function(ModuleFunction::new(
            "在范围内",
            "qi_datetime_is_between",
            vec!["整数".to_string(), "整数".to_string(), "整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "是今天",
            "qi_datetime_is_today",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "是本周",
            "qi_datetime_is_this_week",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "是本月",
            "qi_datetime_is_this_month",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "是本年",
            "qi_datetime_is_this_year",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "是周末",
            "qi_datetime_is_weekend",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "是工作日",
            "qi_datetime_is_weekday",
            vec!["整数".to_string()],
            "整数",
        ));

        // 时间转换
        dt_module.add_function(ModuleFunction::new(
            "秒转毫秒",
            "qi_datetime_seconds_to_millis",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "毫秒转秒",
            "qi_datetime_millis_to_seconds",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "秒转微秒",
            "qi_datetime_seconds_to_micros",
            vec!["整数".to_string()],
            "整数",
        ));
        dt_module.add_function(ModuleFunction::new(
            "微秒转秒",
            "qi_datetime_micros_to_seconds",
            vec!["整数".to_string()],
            "整数",
        ));

        // 睡眠函数
        dt_module.add_function(ModuleFunction::new(
            "睡眠秒",
            "qi_datetime_sleep_seconds",
            vec!["整数".to_string()],
            "空",
        ));
        dt_module.add_function(ModuleFunction::new(
            "睡眠毫秒",
            "qi_datetime_sleep_millis",
            vec!["整数".to_string()],
            "空",
        ));
        dt_module.add_function(ModuleFunction::new(
            "睡眠微秒",
            "qi_datetime_sleep_micros",
            vec!["整数".to_string()],
            "空",
        ));
        // 异步睡眠（同步 block_in_place 版）— 仍 pin worker
        dt_module.add_function(ModuleFunction::new(
            "异步睡眠毫秒",
            "qi_datetime_async_sleep_millis",
            vec!["整数".to_string()],
            "空",
        ));
        // 异步睡眠返回 Future — 真正的 Future API。 用 等待 时间.异步睡眠未来(N) 调
        dt_module.add_function(ModuleFunction::new(
            "异步睡眠未来",
            "qi_datetime_async_sleep_future",
            vec!["整数".to_string()],
            "未来<空>",
        ));

        self.modules.insert("时间".to_string(), dt_module.clone());
        self.modules
            .insert("标准库.时间".to_string(), dt_module.clone());
        // 添加日期别名
        self.modules.insert("日期".to_string(), dt_module.clone());
        self.modules.insert("标准库.日期".to_string(), dt_module);
    }

    /// Get a module by path
    /// 运行时符号（qi_xxx）→ 它属于哪个标准库模块。
    ///
    /// 给 wasm 链接失败的报错用：链接器只会吐 `undefined symbol: qi_http_get`，
    /// 用户还得自己猜这是哪个模块。有了这张反查，报错能直接说
    /// 「`标准库.HTTP` 在 wasm 里不可用」。
    pub fn module_of_runtime_symbol(&self, symbol: &str) -> Option<&str> {
        // 同一个模块在注册表里既有裸名（"HTTP"）又有全名（"标准库.HTTP"）。
        // HashMap 迭代无序，不挑的话同一条报错里会一会儿一种写法 —— 统一取全名。
        let mut hit: Option<&str> = None;
        for (path, module) in &self.modules {
            for name in module.function_names() {
                if let Some(f) = module.get_function(name) {
                    if f.runtime_name == symbol {
                        if path.starts_with("标准库.") {
                            return Some(path.as_str());
                        }
                        hit = Some(path.as_str());
                    }
                }
            }
        }
        hit
    }

    pub fn get_module(&self, path: &str) -> Option<&Module> {
        self.modules.get(path)
    }

    /// Check if a module exists
    pub fn has_module(&self, path: &str) -> bool {
        self.modules.contains_key(path)
    }

    /// Get a function from a module
    pub fn get_function(&self, module_path: &str, function_name: &str) -> Option<&ModuleFunction> {
        self.get_module(module_path)
            .and_then(|module| module.get_function(function_name))
    }

    /// Check if a function exists in a module
    pub fn has_function(&self, module_path: &str, function_name: &str) -> bool {
        self.get_function(module_path, function_name).is_some()
    }

    /// Resolve a module path from import statement
    /// e.g., ["标准库", "加密"] -> "标准库.加密"
    pub fn resolve_module_path(&self, path_parts: &[String]) -> Option<String> {
        let full_path = path_parts.join(".");

        // Try exact match first
        if self.has_module(&full_path) {
            return Some(full_path);
        }

        // Try without "标准库" prefix
        if path_parts.len() > 1 && path_parts[0] == "标准库" {
            let short_path = path_parts[1..].join(".");
            if self.has_module(&short_path) {
                return Some(short_path);
            }
        }

        None
    }

    /// Get all registered module paths
    pub fn module_paths(&self) -> Vec<&String> {
        self.modules.keys().collect()
    }

    /// 注册字符串模块
    fn register_string_module(&mut self) {
        let mut string_module = Module::new("字符串");

        // 查找子字符串位置
        string_module.add_function(ModuleFunction::new(
            "查找",
            "qi_string_find",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));

        // 从指定位置开始查找
        string_module.add_function(ModuleFunction::new(
            "查找从位置",
            "qi_string_find_from",
            vec![
                "字符串".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
            ],
            "整数",
        ));

        // 提取子字符串 (开始位置, 长度)
        string_module.add_function(ModuleFunction::new(
            "子串",
            "qi_string_substring",
            vec!["字符串".to_string(), "整数".to_string(), "整数".to_string()],
            "字符串",
        ));

        // 从位置提取到末尾
        string_module.add_function(ModuleFunction::new(
            "子串从位置",
            "qi_string_substring_from",
            vec!["字符串".to_string(), "整数".to_string()],
            "字符串",
        ));

        // 获取字符串字节长度
        // 实时页面增量下发用：公共前缀/后缀（字节数，已对齐字符边界）
        string_module.add_function(ModuleFunction::new(
            "公共前缀",
            "qi_string_common_prefix",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));
        string_module.add_function(ModuleFunction::new(
            "公共后缀",
            "qi_string_common_suffix",
            vec![
                "字符串".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
            ],
            "整数",
        ));

        string_module.add_function(ModuleFunction::new(
            "字节长度",
            "qi_string_byte_length",
            vec!["字符串".to_string()],
            "整数",
        ));

        // 按字节取：0..=255，越界（含负下标）返回 -1。写解析器 / 判 ASCII 用。
        string_module.add_function(ModuleFunction::new(
            "字节",
            "qi_string_byte_at",
            vec!["字符串".to_string(), "整数".to_string()],
            "整数",
        ));

        // 获取字符串字符数量 (UTF-8)
        string_module.add_function(ModuleFunction::new(
            "字符数量",
            "qi_string_char_count",
            vec!["字符串".to_string()],
            "整数",
        ));

        // 按字符（Unicode 标量）提取子串 (起字符, 字符数)，越界钳制
        string_module.add_function(ModuleFunction::new(
            "字符子串",
            "qi_string_char_substring",
            vec!["字符串".to_string(), "整数".to_string(), "整数".to_string()],
            "字符串",
        ));

        // 按字符查找子串，返回字符索引，未找到返回 -1
        string_module.add_function(ModuleFunction::new(
            "字符查找",
            "qi_string_char_find",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));

        // 按字符索引取单个字符（返回单字符串），越界返回空串
        string_module.add_function(ModuleFunction::new(
            "字符取",
            "qi_string_char_at",
            vec!["字符串".to_string(), "整数".to_string()],
            "字符串",
        ));

        // 按字符从指定位置取到末尾
        string_module.add_function(ModuleFunction::new(
            "字符从位置",
            "qi_string_char_from",
            vec!["字符串".to_string(), "整数".to_string()],
            "字符串",
        ));

        // 字符串分割
        string_module.add_function(ModuleFunction::new(
            "分割",
            "qi_string_split",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数", // 返回列表句柄
        ));

        // 字符串替换
        string_module.add_function(ModuleFunction::new(
            "替换",
            "qi_string_replace",
            vec![
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "字符串",
        ));

        // 去除首尾空白
        string_module.add_function(ModuleFunction::new(
            "去空白",
            "qi_string_trim",
            vec!["字符串".to_string()],
            "字符串",
        ));

        // 转大写
        string_module.add_function(ModuleFunction::new(
            "转大写",
            "qi_string_to_upper",
            vec!["字符串".to_string()],
            "字符串",
        ));

        // 转小写
        string_module.add_function(ModuleFunction::new(
            "转小写",
            "qi_string_to_lower",
            vec!["字符串".to_string()],
            "字符串",
        ));

        // 是否包含子串
        string_module.add_function(ModuleFunction::new(
            "包含",
            "qi_string_contains",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数", // 返回 1 (true) 或 0 (false)
        ));

        // 是否以某字符串开始
        string_module.add_function(ModuleFunction::new(
            "开始于",
            "qi_string_starts_with",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));

        // 是否以某字符串结束
        string_module.add_function(ModuleFunction::new(
            "结束于",
            "qi_string_ends_with",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));

        // 字符串相等比较
        string_module.add_function(ModuleFunction::new(
            "等于",
            "qi_string_equals",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));

        // Note: qi_string_free is already available from future.rs, so we don't need to register it separately

        self.modules
            .insert("字符串".to_string(), string_module.clone());
        self.modules
            .insert("标准库.字符串".to_string(), string_module.clone());
        // 使用 "文本" 作为别名，因为 "字符串" 是类型关键词，无法在导入语句中使用
        self.modules
            .insert("文本".to_string(), string_module.clone());
        self.modules
            .insert("标准库.文本".to_string(), string_module);
    }

    /// 注册正则表达式模块
    fn register_regex_module(&mut self) {
        let mut regex_module = Module::new("正则");

        regex_module.add_function(ModuleFunction::new(
            "是否匹配",
            "qi_regex_is_match",
            vec!["字符串".to_string(), "字符串".to_string()],
            "i32",
        ));

        regex_module.add_function(ModuleFunction::new(
            "查找",
            "qi_regex_find",
            vec!["字符串".to_string(), "字符串".to_string()],
            "ptr",
        ));

        regex_module.add_function(ModuleFunction::new(
            "查找全部",
            "qi_regex_find_all",
            vec!["字符串".to_string(), "字符串".to_string()],
            "ptr",
        ));

        regex_module.add_function(ModuleFunction::new(
            "全部替换",
            "qi_regex_replace_all",
            vec![
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "ptr",
        ));

        regex_module.add_function(ModuleFunction::new(
            "切割",
            "qi_regex_split",
            vec!["字符串".to_string(), "字符串".to_string()],
            "ptr",
        ));

        self.modules
            .insert("正则".to_string(), regex_module.clone());
        self.modules.insert("标准库.正则".to_string(), regex_module);
    }

    /// 注册路径处理模块
    fn register_path_module(&mut self) {
        let mut path_module = Module::new("路径");

        path_module.add_function(ModuleFunction::new(
            "连接",
            "qi_path_join",
            vec!["字符串".to_string(), "字符串".to_string()],
            "ptr",
        ));

        path_module.add_function(ModuleFunction::new(
            "文件名",
            "qi_path_filename",
            vec!["字符串".to_string()],
            "ptr",
        ));

        path_module.add_function(ModuleFunction::new(
            "父目录",
            "qi_path_parent",
            vec!["字符串".to_string()],
            "ptr",
        ));

        path_module.add_function(ModuleFunction::new(
            "扩展名",
            "qi_path_extension",
            vec!["字符串".to_string()],
            "ptr",
        ));

        path_module.add_function(ModuleFunction::new(
            "绝对路径",
            "qi_path_absolute",
            vec!["字符串".to_string()],
            "ptr",
        ));

        path_module.add_function(ModuleFunction::new(
            "存在",
            "qi_path_exists",
            vec!["字符串".to_string()],
            "i32",
        ));

        path_module.add_function(ModuleFunction::new(
            "是目录",
            "qi_path_is_dir",
            vec!["字符串".to_string()],
            "i32",
        ));

        path_module.add_function(ModuleFunction::new(
            "是文件",
            "qi_path_is_file",
            vec!["字符串".to_string()],
            "i32",
        ));

        self.modules.insert("路径".to_string(), path_module.clone());
        self.modules.insert("标准库.路径".to_string(), path_module);
    }

    /// 注册随机数模块
    fn register_random_module(&mut self) {
        let mut random_module = Module::new("随机");

        random_module.add_function(ModuleFunction::new(
            "生成整数",
            "qi_random_int",
            vec!["整数".to_string(), "整数".to_string()],
            "i64",
        ));

        random_module.add_function(ModuleFunction::new(
            "生成浮点",
            "qi_random_float",
            vec!["浮点数".to_string(), "浮点数".to_string()],
            "double",
        ));

        random_module.add_function(ModuleFunction::new(
            "生成布尔",
            "qi_random_bool",
            vec![],
            "i32",
        ));

        random_module.add_function(ModuleFunction::new(
            "生成字符串",
            "qi_random_string",
            vec!["整数".to_string()],
            "ptr",
        ));

        random_module.add_function(ModuleFunction::new("UUID", "qi_random_uuid", vec![], "ptr"));

        self.modules
            .insert("随机".to_string(), random_module.clone());
        self.modules
            .insert("标准库.随机".to_string(), random_module);

        // ── 数学 模块：浮点标量数学函数（math_ffi.rs，底层 libm）──
        let mut math_module = Module::new("数学");
        let unary = |nm: &str, ffi: &str| {
            ModuleFunction::new(nm, ffi, vec!["浮点数".to_string()], "double")
        };
        let binary = |nm: &str, ffi: &str| {
            ModuleFunction::new(
                nm,
                ffi,
                vec!["浮点数".to_string(), "浮点数".to_string()],
                "double",
            )
        };
        math_module.add_function(unary("指数", "qi_math_exp")); // e^x
        math_module.add_function(unary("自然对数", "qi_math_ln"));
        math_module.add_function(unary("对数10", "qi_math_log10"));
        math_module.add_function(unary("对数2", "qi_math_log2"));
        math_module.add_function(unary("开方", "qi_math_sqrt"));
        math_module.add_function(unary("立方根", "qi_math_cbrt"));
        math_module.add_function(binary("幂", "qi_math_pow")); // 底^指
        math_module.add_function(unary("绝对值", "qi_math_abs"));
        math_module.add_function(unary("向上取整", "qi_math_ceil"));
        math_module.add_function(unary("向下取整", "qi_math_floor"));
        math_module.add_function(unary("四舍五入", "qi_math_round"));
        math_module.add_function(unary("正弦", "qi_math_sin"));
        math_module.add_function(unary("余弦", "qi_math_cos"));
        math_module.add_function(unary("正切", "qi_math_tan"));
        math_module.add_function(unary("反正弦", "qi_math_asin"));
        math_module.add_function(unary("反余弦", "qi_math_acos"));
        math_module.add_function(unary("反正切", "qi_math_atan"));
        math_module.add_function(unary("双曲正切", "qi_math_tanh")); // 神经网络激活
        math_module.add_function(binary("最大", "qi_math_max"));
        math_module.add_function(binary("最小", "qi_math_min"));
        math_module.add_function(ModuleFunction::new(
            "圆周率",
            "qi_math_pi",
            vec![],
            "double",
        ));
        math_module.add_function(ModuleFunction::new(
            "自然常数",
            "qi_math_e",
            vec![],
            "double",
        ));
        self.modules.insert("数学".to_string(), math_module.clone());
        self.modules.insert("标准库.数学".to_string(), math_module);
    }

    /// 注册环境变量模块
    fn register_env_module(&mut self) {
        let mut env_module = Module::new("环境");

        env_module.add_function(ModuleFunction::new(
            "获取",
            "qi_env_get",
            vec!["字符串".to_string()],
            "ptr",
        ));

        env_module.add_function(ModuleFunction::new(
            "设置",
            "qi_env_set",
            vec!["字符串".to_string(), "字符串".to_string()],
            "i32",
        ));

        env_module.add_function(ModuleFunction::new(
            "删除",
            "qi_env_remove",
            vec!["字符串".to_string()],
            "i32",
        ));

        env_module.add_function(ModuleFunction::new(
            "当前目录",
            "qi_env_current_dir",
            vec![],
            "ptr",
        ));

        env_module.add_function(ModuleFunction::new(
            "改变目录",
            "qi_env_set_current_dir",
            vec!["字符串".to_string()],
            "i32",
        ));

        env_module.add_function(ModuleFunction::new(
            "主目录",
            "qi_env_home_dir",
            vec![],
            "ptr",
        ));

        env_module.add_function(ModuleFunction::new("全部", "qi_env_all", vec![], "ptr"));

        self.modules.insert("环境".to_string(), env_module.clone());
        self.modules.insert("标准库.环境".to_string(), env_module);
    }

    /// 注册进程管理模块
    fn register_process_module(&mut self) {
        let mut process_module = Module::new("进程");

        process_module.add_function(ModuleFunction::new(
            "执行",
            "qi_process_execute",
            vec!["字符串".to_string(), "字符串".to_string()],
            "ptr",
        ));

        process_module.add_function(ModuleFunction::new(
            "当前ID",
            "qi_process_current_pid",
            vec![],
            "i64",
        ));

        // 原始命令行参数，**含程序名**：[0] 是程序路径，用户参数从 [1] 开始
        process_module.add_function(ModuleFunction::new(
            "参数",
            "qi_process_args",
            vec![],
            "字符串数组",
        ));

        process_module.add_function(ModuleFunction::new(
            "退出",
            "qi_process_exit",
            vec!["i32".to_string()],
            "void",
        ));

        self.modules
            .insert("进程".to_string(), process_module.clone());
        self.modules
            .insert("标准库.进程".to_string(), process_module);
    }

    /// 注册进程运行统计模块（`进程统计` / `标准库.进程统计`）
    ///
    /// 进程自身的资源快照：常驻内存 / 峰值内存 / CPU 时间 / 线程数 / 打开文件数 /
    /// 运行时长，以及一次性拼好的 JSON。运行时实现在 qi-runtime
    /// `stdlib/process_stats_ffi.rs`，三平台各有各的取法（拿不到返回 0，不崩）。
    /// 名字叫「进程统计」而不是「进程」：「进程」已经是上面那个执行/退出模块了。
    fn register_process_stats_module(&mut self) {
        let mut m = Module::new("进程统计");

        m.add_function(ModuleFunction::new(
            "常驻内存字节",
            "qi_proc_rss_bytes",
            vec![],
            "整数", // RSS 字节数，拿不到为 0
        ));
        m.add_function(ModuleFunction::new(
            "峰值内存字节",
            "qi_proc_peak_rss_bytes",
            vec![],
            "整数", // 进程生命周期峰值 RSS（各平台已统一成字节）
        ));
        m.add_function(ModuleFunction::new(
            "CPU用户毫秒",
            "qi_proc_cpu_user_ms",
            vec![],
            "整数", // 用户态 CPU 累计毫秒
        ));
        m.add_function(ModuleFunction::new(
            "CPU系统毫秒",
            "qi_proc_cpu_sys_ms",
            vec![],
            "整数", // 内核态 CPU 累计毫秒
        ));
        m.add_function(ModuleFunction::new(
            "线程数",
            "qi_proc_thread_count",
            vec![],
            "整数", // 当前线程数
        ));
        m.add_function(ModuleFunction::new(
            "打开文件数",
            "qi_proc_open_fd_count",
            vec![],
            "整数", // 打开的 fd 数（Windows 为句柄数）
        ));
        m.add_function(ModuleFunction::new(
            "运行毫秒",
            "qi_proc_uptime_ms",
            vec![],
            "整数", // 进程已运行毫秒
        ));
        m.add_function(ModuleFunction::new(
            "统计JSON",
            "qi_proc_stats_json",
            vec![],
            "字符串", // {"rss_bytes":…,"cpu_percent":…,"goroutines":…,…}
        ));
        m.add_function(ModuleFunction::new(
            "CPU占比",
            "qi_proc_cpu_percent",
            vec![],
            "浮点数", // 瞬时 CPU 使用率百分比（多核可超 100.0）
        ));
        m.add_function(ModuleFunction::new(
            "堆快照JSON",
            "qi_proc_heap_snapshot_json",
            vec![],
            "字符串", // 按类型 RC 活跃数/字节/累计分配与 TLS 池命中率
        ));
        m.add_function(ModuleFunction::new(
            "标记堆基线",
            "qi_proc_heap_mark",
            vec![],
            "字符串", // 拍下当前堆基线快照供 堆增量JSON 对比
        ));
        m.add_function(ModuleFunction::new(
            "堆增量JSON",
            "qi_proc_heap_diff_json",
            vec![],
            "字符串", // 当前堆相对基线快照的增量（ΔRSS/Δ对象/Δ字节）
        ));
        m.add_function(ModuleFunction::new(
            "协程转储JSON",
            "qi_proc_goroutines_json",
            vec![],
            "字符串", // 活跃协程 ID/耗时/线程转储
        ));
        m.add_function(ModuleFunction::new(
            "启动诊断服务",
            "qi_proc_start_debug_server",
            vec!["字符串".to_string()],
            "整数", // 启动 /debug/qi HTTP 诊断面板，成功返回 1
        ));
        m.add_function(ModuleFunction::new(
            "调用栈",
            "qi_backtrace_string",
            vec![],
            "字符串", // 当前已还原中文符号的调用栈文本
        ));

        self.modules.insert("进程统计".to_string(), m.clone());
        self.modules.insert("标准库.进程统计".to_string(), m);
    }

    /// 注册 CSV 模块（`CSV` / `标准库.CSV`）
    fn register_csv_module(&mut self) {
        let mut m = Module::new("CSV");
        m.add_function(ModuleFunction::new(
            "解析",
            "qi_csv_parse",
            vec!["字符串".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "解析为对象",
            "qi_csv_parse_objects",
            vec!["字符串".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "编码",
            "qi_csv_stringify",
            vec!["字符串".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "读取文件",
            "qi_csv_read_file",
            vec!["字符串".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "写入文件",
            "qi_csv_write_file",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));
        self.modules.insert("CSV".to_string(), m.clone());
        self.modules.insert("标准库.CSV".to_string(), m);
    }

    /// 注册 YAML 模块（`YAML` / `标准库.YAML`）
    fn register_yaml_module(&mut self) {
        let mut m = Module::new("YAML");
        m.add_function(ModuleFunction::new(
            "解析",
            "qi_yaml_parse",
            vec!["字符串".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "编码",
            "qi_yaml_stringify",
            vec!["字符串".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "读取文件",
            "qi_yaml_read_file",
            vec!["字符串".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "写入文件",
            "qi_yaml_write_file",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));
        self.modules.insert("YAML".to_string(), m.clone());
        self.modules.insert("标准库.YAML".to_string(), m);
    }

    /// 注册 JWT 模块（`JWT` / `标准库.JWT`）
    fn register_jwt_module(&mut self) {
        let mut m = Module::new("JWT");
        m.add_function(ModuleFunction::new(
            "签发",
            "qi_jwt_sign",
            vec![
                "字符串".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
            ],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "签发算法",
            "qi_jwt_sign_alg",
            vec![
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
            ],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "验证",
            "qi_jwt_verify",
            vec!["字符串".to_string(), "字符串".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "仅解码",
            "qi_jwt_decode_unverified",
            vec!["字符串".to_string()],
            "字符串",
        ));
        self.modules.insert("JWT".to_string(), m.clone());
        self.modules.insert("标准库.JWT".to_string(), m);
    }

    /// 注册结构化日志模块（`日志` / `标准库.日志`）
    fn register_logger_module(&mut self) {
        let mut m = Module::new("日志");
        m.add_function(ModuleFunction::new(
            "设置级别",
            "qi_log_set_level",
            vec!["字符串".to_string()],
            "空",
        ));
        m.add_function(ModuleFunction::new(
            "设置格式",
            "qi_log_set_format",
            vec!["字符串".to_string()],
            "空",
        ));
        m.add_function(ModuleFunction::new(
            "设置文件",
            "qi_log_set_file",
            vec!["字符串".to_string(), "整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "调试",
            "qi_log_debug",
            vec!["字符串".to_string()],
            "空",
        ));
        m.add_function(ModuleFunction::new(
            "信息",
            "qi_log_info",
            vec!["字符串".to_string()],
            "空",
        ));
        m.add_function(ModuleFunction::new(
            "警告",
            "qi_log_warn",
            vec!["字符串".to_string()],
            "空",
        ));
        m.add_function(ModuleFunction::new(
            "错误",
            "qi_log_error",
            vec!["字符串".to_string()],
            "空",
        ));
        m.add_function(ModuleFunction::new(
            "带字段",
            "qi_log_with_fields",
            vec![
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "空",
        ));
        self.modules.insert("日志".to_string(), m.clone());
        self.modules.insert("标准库.日志".to_string(), m);
    }

    /// 注册 Cron 定时表达式模块（`定时` / `标准库.定时`）
    fn register_cron_module(&mut self) {
        let mut m = Module::new("定时");
        m.add_function(ModuleFunction::new(
            "校验",
            "qi_cron_validate",
            vec!["字符串".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "是否匹配",
            "qi_cron_matches",
            vec!["字符串".to_string(), "整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "下次触发秒",
            "qi_cron_next_epoch",
            vec!["字符串".to_string(), "整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "下次触发文本",
            "qi_cron_next_text",
            vec!["字符串".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "解析详情",
            "qi_cron_describe",
            vec!["字符串".to_string()],
            "字符串",
        ));
        self.modules.insert("定时".to_string(), m.clone());
        self.modules.insert("标准库.定时".to_string(), m);
    }

    /// 注册子进程模块
    fn register_subprocess_module(&mut self) {
        let mut m = Module::new("子进程");

        m.add_function(ModuleFunction::new(
            "生成",
            "qi_subprocess_spawn",
            vec!["字符串".to_string(), "字符串".to_string()], // 命令, 参数JSON
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "写入行",
            "qi_subprocess_write_line",
            vec!["i64".to_string(), "字符串".to_string()], // 句柄, 行内容
            "i32",
        ));
        m.add_function(ModuleFunction::new(
            "读取行",
            "qi_subprocess_read_line",
            vec!["i64".to_string()],
            "ptr", // 返回字符串
        ));
        m.add_function(ModuleFunction::new(
            "读取行超时",
            "qi_subprocess_read_line_timeout",
            vec!["i64".to_string(), "i64".to_string()], // 句柄, 超时毫秒
            "ptr",                                      // 返回字符串
        ));
        m.add_function(ModuleFunction::new(
            "存活",
            "qi_subprocess_is_alive",
            vec!["i64".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "结束",
            "qi_subprocess_terminate",
            vec!["i64".to_string()],
            "整数",
        ));

        self.modules.insert("子进程".to_string(), m.clone());
        self.modules.insert("标准库.子进程".to_string(), m);
    }

    /// 注册配置文件模块
    fn register_config_module(&mut self) {
        let mut config_module = Module::new("配置");

        config_module.add_function(ModuleFunction::new(
            "读取TOML",
            "qi_config_read_toml",
            vec!["字符串".to_string()],
            "ptr",
        ));

        config_module.add_function(ModuleFunction::new(
            "写入TOML",
            "qi_config_write_toml",
            vec!["字符串".to_string(), "字符串".to_string()],
            "i32",
        ));

        config_module.add_function(ModuleFunction::new(
            "读取INI",
            "qi_config_read_ini",
            vec!["字符串".to_string()],
            "ptr",
        ));

        config_module.add_function(ModuleFunction::new(
            "写入INI",
            "qi_config_write_ini",
            vec!["字符串".to_string(), "字符串".to_string()],
            "i32",
        ));

        self.modules
            .insert("配置".to_string(), config_module.clone());
        self.modules
            .insert("标准库.配置".to_string(), config_module);
    }

    /// 注册压缩解压模块
    fn register_compress_module(&mut self) {
        let mut compress_module = Module::new("压缩");

        compress_module.add_function(ModuleFunction::new(
            "压缩文件",
            "qi_compress_gzip_file",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));

        compress_module.add_function(ModuleFunction::new(
            "解压文件",
            "qi_compress_gunzip_file",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));

        compress_module.add_function(ModuleFunction::new(
            "压缩字符串",
            "qi_compress_gzip_string",
            vec!["字符串".to_string()],
            "ptr",
        ));

        compress_module.add_function(ModuleFunction::new(
            "解压字符串",
            "qi_compress_gunzip_string",
            vec!["字符串".to_string()],
            "ptr",
        ));

        // 二进制安全：直接对字节切片句柄做 gzip / gunzip，不经 base64
        compress_module.add_function(ModuleFunction::new(
            "压缩字节",
            "qi_compress_gzip_bytes",
            vec!["整数".to_string()],
            "整数",
        ));

        compress_module.add_function(ModuleFunction::new(
            "解压字节",
            "qi_compress_gunzip_bytes",
            vec!["整数".to_string()],
            "整数",
        ));

        self.modules
            .insert("压缩".to_string(), compress_module.clone());
        self.modules
            .insert("标准库.压缩".to_string(), compress_module);
    }

    /// 注册测试框架模块
    fn register_test_module(&mut self) {
        let mut test_module = Module::new("测试");

        test_module.add_function(ModuleFunction::new(
            "断言相等_整数",
            "qi_test_assert_eq_int",
            vec!["整数".to_string(), "整数".to_string(), "字符串".to_string()],
            "i32",
        ));

        test_module.add_function(ModuleFunction::new(
            "断言相等_浮点",
            "qi_test_assert_eq_float",
            vec![
                "浮点数".to_string(),
                "浮点数".to_string(),
                "字符串".to_string(),
            ],
            "i32",
        ));

        test_module.add_function(ModuleFunction::new(
            "断言相等_字符串",
            "qi_test_assert_eq_string",
            vec![
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "i32",
        ));

        test_module.add_function(ModuleFunction::new(
            "断言真",
            "qi_test_assert_true",
            vec!["i32".to_string(), "字符串".to_string()],
            "i32",
        ));

        test_module.add_function(ModuleFunction::new(
            "断言假",
            "qi_test_assert_false",
            vec!["i32".to_string(), "字符串".to_string()],
            "i32",
        ));

        test_module.add_function(ModuleFunction::new(
            "断言不等_整数",
            "qi_test_assert_ne_int",
            vec!["整数".to_string(), "整数".to_string(), "字符串".to_string()],
            "i32",
        ));

        test_module.add_function(ModuleFunction::new(
            "测试通过",
            "qi_test_pass",
            vec!["字符串".to_string()],
            "void",
        ));

        test_module.add_function(ModuleFunction::new(
            "测试失败",
            "qi_test_fail",
            vec!["字符串".to_string(), "字符串".to_string()],
            "void",
        ));

        self.modules.insert("测试".to_string(), test_module.clone());
        self.modules.insert("标准库.测试".to_string(), test_module);
    }

    /// 注册数据库模块
    fn register_database_module(&mut self) {
        let mut db_module = Module::new("数据库");

        db_module.add_function(ModuleFunction::new(
            "连接",
            "qi_db_connect",
            vec!["字符串".to_string()],
            "整数",
        ));

        db_module.add_function(ModuleFunction::new(
            "执行",
            "qi_db_execute",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));

        db_module.add_function(ModuleFunction::new(
            "查询",
            "qi_db_query",
            vec!["整数".to_string(), "字符串".to_string()],
            "ptr",
        ));

        db_module.add_function(ModuleFunction::new(
            "执行参数",
            "qi_db_execute_params",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "ptr",
        ));

        db_module.add_function(ModuleFunction::new(
            "查询参数",
            "qi_db_query_params",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "ptr",
        ));

        db_module.add_function(ModuleFunction::new(
            "关闭",
            "qi_db_close",
            vec!["整数".to_string()],
            "整数",
        ));

        db_module.add_function(ModuleFunction::new(
            "开始事务",
            "qi_db_begin_transaction",
            vec!["整数".to_string()],
            "整数",
        ));

        db_module.add_function(ModuleFunction::new(
            "提交",
            "qi_db_commit",
            vec!["整数".to_string()],
            "整数",
        ));

        db_module.add_function(ModuleFunction::new(
            "回滚",
            "qi_db_rollback",
            vec!["整数".to_string()],
            "整数",
        ));

        db_module.add_function(ModuleFunction::new(
            "开启事务",
            "qi_db_transaction_open",
            vec!["整数".to_string()],
            "整数",
        ));

        db_module.add_function(ModuleFunction::new(
            "事务执行参数",
            "qi_db_transaction_execute_params",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "ptr",
        ));

        db_module.add_function(ModuleFunction::new(
            "事务查询参数",
            "qi_db_transaction_query_params",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "ptr",
        ));

        db_module.add_function(ModuleFunction::new(
            "提交事务",
            "qi_db_transaction_commit",
            vec!["整数".to_string()],
            "整数",
        ));

        db_module.add_function(ModuleFunction::new(
            "回滚事务",
            "qi_db_transaction_rollback",
            vec!["整数".to_string()],
            "整数",
        ));

        // ── 多后端只读查询（见 qi-web/docs/多数据库设计.md 第五节）──────────
        // 驱动层不抹平 DDL 方言（自增主键 / 当前时间 / upsert 三家写法互不兼容），
        // 上层要靠 `后端()` 自己挑；`最后插入id()` 则把三家的取法收成一个 ——
        // SQLite 有 rowid，PG 得问 lastval()，MySQL 是 LAST_INSERT_ID()。
        db_module.add_function(ModuleFunction::new(
            "后端",
            "qi_db_backend",
            vec!["整数".to_string()],
            "ptr",
        ));

        db_module.add_function(ModuleFunction::new(
            "最后插入id",
            "qi_db_last_insert_id",
            vec!["整数".to_string()],
            "整数",
        ));

        self.modules.insert("数据库".to_string(), db_module.clone());
        self.modules.insert("标准库.数据库".to_string(), db_module);
    }

    /// 注册 Redis 模块（标准库.Redis）
    ///
    /// 签名与 qi-runtime/src/stdlib/redis_ffi.rs 一一对应。
    /// 失败约定：整数返回 -1，字符串返回 ""；"" 同时也是「键不存在」，
    /// 分不清的时候用 最后错误()。
    fn register_redis_module(&mut self) {
        let mut m = Module::new("Redis");

        // 连接串：redis://host:port/db，rediss:// 走 TLS。
        // 池参数跟数据库层同一套：?pool_max=16&pool_timeout_ms=3000
        m.add_function(ModuleFunction::new(
            "连接",
            "qi_redis_connect",
            vec!["字符串".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "关闭",
            "qi_redis_close",
            vec!["整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "探活",
            "qi_redis_ping",
            vec!["整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "最后错误",
            "qi_redis_last_error",
            vec!["整数".to_string()],
            "ptr",
        ));

        // ── 字符串键值 ──
        m.add_function(ModuleFunction::new(
            "设",
            "qi_redis_set",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        // 会话、验证码这类东西用这个，别 设() 完再 设过期() ——
        // 中间断一下就留下一个永不过期的键
        m.add_function(ModuleFunction::new(
            "设并过期",
            "qi_redis_set_ex",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
            ],
            "整数",
        ));
        // SET NX EX：抢到 1，已被占 0。分布式锁的基本件
        m.add_function(ModuleFunction::new(
            "设若不存在",
            "qi_redis_set_nx",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
            ],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "取",
            "qi_redis_get",
            vec!["整数".to_string(), "字符串".to_string()],
            "ptr",
        ));
        m.add_function(ModuleFunction::new(
            "删",
            "qi_redis_del",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "存在",
            "qi_redis_exists",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        // 注意：自增后的新值可能是负数，别拿 -1 当失败判据
        m.add_function(ModuleFunction::new(
            "自增",
            "qi_redis_incr",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "自增量",
            "qi_redis_incr_by",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "设过期",
            "qi_redis_expire",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()],
            "整数",
        ));
        // 剩余秒数；-1 没设过期；-2 键不存在
        m.add_function(ModuleFunction::new(
            "剩余时间",
            "qi_redis_ttl",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));

        // ── 哈希 ──
        m.add_function(ModuleFunction::new(
            "哈希设",
            "qi_redis_hset",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "哈希取",
            "qi_redis_hget",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "ptr",
        ));
        // 返回 JSON 对象
        m.add_function(ModuleFunction::new(
            "哈希全取",
            "qi_redis_hgetall",
            vec!["整数".to_string(), "字符串".to_string()],
            "ptr",
        ));
        m.add_function(ModuleFunction::new(
            "哈希删",
            "qi_redis_hdel",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));

        // ── 列表 ──
        m.add_function(ModuleFunction::new(
            "左推",
            "qi_redis_lpush",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "右推",
            "qi_redis_rpush",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "左弹",
            "qi_redis_lpop",
            vec!["整数".to_string(), "字符串".to_string()],
            "ptr",
        ));
        m.add_function(ModuleFunction::new(
            "右弹",
            "qi_redis_rpop",
            vec!["整数".to_string(), "字符串".to_string()],
            "ptr",
        ));
        m.add_function(ModuleFunction::new(
            "列表长度",
            "qi_redis_llen",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        // 返回 JSON 数组；止 = -1 表示到末尾
        m.add_function(ModuleFunction::new(
            "列表范围",
            "qi_redis_lrange",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
                "整数".to_string(),
            ],
            "ptr",
        ));

        // ── 集合 ──
        m.add_function(ModuleFunction::new(
            "集合添加",
            "qi_redis_sadd",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "集合移除",
            "qi_redis_srem",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "集合包含",
            "qi_redis_sismember",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "集合成员",
            "qi_redis_smembers",
            vec!["整数".to_string(), "字符串".to_string()],
            "ptr",
        ));

        // 走 SCAN 游标，不是 KEYS —— KEYS 在大库上会把单线程的 Redis 卡住
        m.add_function(ModuleFunction::new(
            "扫描键",
            "qi_redis_scan",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()],
            "ptr",
        ));

        // ── 发布订阅 ──
        m.add_function(ModuleFunction::new(
            "发布",
            "qi_redis_publish",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        // 订阅独占一条连接，所以传 URL 自己连，不占用池
        m.add_function(ModuleFunction::new(
            "订阅",
            "qi_redis_subscribe",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));
        // 收一条，最多等 N 毫秒；超时返回空串
        m.add_function(ModuleFunction::new(
            "订阅接收",
            "qi_redis_sub_recv",
            vec!["整数".to_string(), "整数".to_string()],
            "ptr",
        ));
        // 连接断了之后 订阅接收 只会一直返回空串，跟「没人发消息」一模一样。
        // 长跑的中继循环必须定期问这个，否则会静静地聋掉。
        m.add_function(ModuleFunction::new(
            "订阅活着",
            "qi_redis_sub_alive",
            vec!["整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "退订",
            "qi_redis_unsubscribe",
            vec!["整数".to_string()],
            "整数",
        ));

        // 逃生口：没包到的命令不用等下一版运行时
        m.add_function(ModuleFunction::new(
            "命令",
            "qi_redis_command",
            vec!["整数".to_string(), "字符串".to_string()],
            "ptr",
        ));

        self.modules.insert("Redis".to_string(), m.clone());
        self.modules.insert("标准库.Redis".to_string(), m);
    }

    /// 注册 protobuf 模块（标准库.协议）
    ///
    /// 运行时编译 .proto 拿描述符，之后一律 JSON ↔ 线格式互转 —— qi 侧不认识
    /// protobuf 的类型系统，只认 JSON。签名与
    /// qi-runtime/src/stdlib/protobuf_ffi.rs 一一对应。
    ///
    /// 二进制走 标准库.字节切片 的句柄，不借道字符串 —— qi 的字符串是 C 串，
    /// 装不了含 NUL 的字节。
    fn register_protobuf_module(&mut self) {
        let mut m = Module::new("协议");

        // 文件表/导入目录都是逗号分隔；导入目录留空按文件自己的目录算
        m.add_function(ModuleFunction::new(
            "加载",
            "qi_pb_load",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "释放",
            "qi_pb_free",
            vec!["整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "最后错误",
            "qi_pb_last_error",
            vec!["整数".to_string()],
            "ptr",
        ));
        // 注册路由前自查，别等对面调用了才发现类型名拼错
        m.add_function(ModuleFunction::new(
            "有消息",
            "qi_pb_has_message",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        // 返回 JSON：服务名、方法名、请求/响应类型、是否流式
        m.add_function(ModuleFunction::new(
            "服务表",
            "qi_pb_services",
            vec!["整数".to_string()],
            "ptr",
        ));

        // JSON → 线格式，返回 标准库.字节切片 的句柄（用完照常 释放切片）
        m.add_function(ModuleFunction::new(
            "编码",
            "qi_pb_json_to_bytes",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        // 线格式 → JSON，收字节切片句柄
        m.add_function(ModuleFunction::new(
            "解码",
            "qi_pb_bytes_to_json",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()],
            "ptr",
        ));

        self.modules.insert("协议".to_string(), m.clone());
        self.modules.insert("标准库.协议".to_string(), m);
    }

    /// 注册 gRPC 模块（标准库.gRPC）
    ///
    /// 只有协议那一层：HTTP/2 分帧 + trailers。**循环和分发都在 qi 侧**
    /// （qi-grpc 包）。
    ///
    /// 是拉取式不是回调式：qi 把函数当值使用时会包一层闭包对象，FFI 拿到的是
    /// 那个对象的地址而不是裸代码地址，回调过去必崩（h2_ffi 里那个回调同病，
    /// 只是没人走过）。所以这里由 qi 主动 接收调用 → 处理 → 回复。
    fn register_grpc_module(&mut self) {
        let mut m = Module::new("gRPC");

        // 起监听，立刻返回；端口占用这类错误在这一步同步报（返回 -1）
        m.add_function(ModuleFunction::new(
            "监听",
            "qi_grpc_listen",
            vec!["字符串".to_string(), "整数".to_string()],
            "整数",
        ));
        // 等下一条调用，最多等 N 毫秒；超时返回 0
        // TLS 监听：ALPN 只报 h2（gRPC 只跑 HTTP/2，留 http/1.1 的口子
        // 只会让配错的客户端拿到更难懂的错）
        m.add_function(ModuleFunction::new(
            "监听TLS",
            "qi_grpc_listen_tls",
            vec![
                "字符串".to_string(),
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "接收调用",
            "qi_grpc_accept",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "方法名",
            "qi_grpc_method",
            vec!["整数".to_string()],
            "ptr",
        ));
        // 一元便利入口：第一条请求消息（会缓存，可多次调）
        m.add_function(ModuleFunction::new(
            "请求字节",
            "qi_grpc_request",
            vec!["整数".to_string()],
            "整数",
        ));
        // 流式：收一条。**0 = 这轮没有（超时），-1 = 客户端半关**，
        // 两者必须分开处理，混起来循环要么早退要么空转
        m.add_function(ModuleFunction::new(
            "收一条",
            "qi_grpc_recv",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        // 流式：发一条（不收尾）
        m.add_function(ModuleFunction::new(
            "发一条",
            "qi_grpc_send",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        // 每条调用都必须收尾，哪怕是错 —— 不收尾客户端只会等到超时
        m.add_function(ModuleFunction::new(
            "收尾",
            "qi_grpc_finish",
            vec!["整数".to_string(), "整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        // 状态码 0 才发响应体；回复后句柄立即失效
        m.add_function(ModuleFunction::new(
            "回复",
            "qi_grpc_respond",
            vec![
                "整数".to_string(),
                "整数".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
            ],
            "整数",
        ));
        // ── 元数据 ──
        // 鉴权、链路追踪、租户标识全靠它。**键按小写查**（HTTP/2 头名一律小写）
        m.add_function(ModuleFunction::new(
            "元数据",
            "qi_grpc_metadata",
            vec!["整数".to_string(), "字符串".to_string()],
            "ptr",
        ));
        m.add_function(ModuleFunction::new(
            "全部元数据",
            "qi_grpc_metadata_all",
            vec!["整数".to_string()],
            "ptr",
        ));
        // 往响应 trailers 里塞自定义元数据（grpc- 前缀不给用，那是协议的地盘）
        m.add_function(ModuleFunction::new(
            "设响应元数据",
            "qi_grpc_set_trailer",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        // 客户端：连接级默认元数据（auth token 放这儿，免得每处都记得传）
        m.add_function(ModuleFunction::new(
            "设默认元数据",
            "qi_grpc_set_metadata",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        // 客户端：带调用级元数据的调用（同名盖掉连接级默认）
        m.add_function(ModuleFunction::new(
            "调用带元数据",
            "qi_grpc_call_meta",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
                "整数".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));

        // 这条调用还剩多少毫秒预算（上游的 grpc-timeout）；没有返回 -1。
        // 长活儿动手前问一句：只剩两百毫秒就别开工了，干完也没人要
        m.add_function(ModuleFunction::new(
            "剩余预算",
            "qi_grpc_deadline_left",
            vec!["整数".to_string()],
            "整数",
        ));
        // 开了反射，grpcurl 不用带 -proto 就能 list/describe/调用
        m.add_function(ModuleFunction::new(
            "开反射",
            "qi_grpc_enable_reflection",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        // 对面还在吗。**跟「收一条返回 -1」不是一回事** —— 那个是「客户端
        // 发完了」，一元的正常路径每次都会走到；这个是「人跑了」
        m.add_function(ModuleFunction::new(
            "还活着",
            "qi_grpc_alive",
            vec!["整数".to_string()],
            "整数",
        ));
        // 优雅停机：不收新连接，等在途调用做完（最多等 N 毫秒）。
        // 返回还没做完的调用数
        m.add_function(ModuleFunction::new(
            "停止",
            "qi_grpc_stop",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));

        // ── 客户端 ──
        // 一条连接多路复用；别每次调用都重连（每次都要付握手的钱）
        m.add_function(ModuleFunction::new(
            "连接",
            "qi_grpc_dial",
            vec!["字符串".to_string()],
            "整数",
        ));
        // CA 留空走系统内置根证书。**没有「跳过校验」的开关** ——
        // 那种开关一定会有人为了联调打开，然后带到线上
        m.add_function(ModuleFunction::new(
            "连接TLS",
            "qi_grpc_dial_tls",
            vec!["字符串".to_string(), "字符串".to_string()],
            "整数",
        ));
        // 各后端的健康状况（JSON 数组）—— 排查「请求怎么都跑一台上去了」要用
        m.add_function(ModuleFunction::new(
            "后端状况",
            "qi_grpc_backends",
            vec!["整数".to_string()],
            "ptr",
        ));
        m.add_function(ModuleFunction::new(
            "断开",
            "qi_grpc_close_conn",
            vec!["整数".to_string()],
            "整数",
        ));
        // 阻塞到有结果。网络层失败也走结果句柄（状态码 UNAVAILABLE 之类），
        // 调用方只有一条错误路径
        m.add_function(ModuleFunction::new(
            "调用",
            "qi_grpc_call",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "整数".to_string(),
                "整数".to_string(),
            ],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "结果状态",
            "qi_grpc_result_status",
            vec!["整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "结果消息",
            "qi_grpc_result_message",
            vec!["整数".to_string()],
            "ptr",
        ));
        m.add_function(ModuleFunction::new(
            "结果字节",
            "qi_grpc_result_bytes",
            vec!["整数".to_string()],
            "整数",
        ));
        // 连响应字节一起释放 —— 别单独释放 结果字节 拿到的那个句柄
        m.add_function(ModuleFunction::new(
            "结果释放",
            "qi_grpc_result_free",
            vec!["整数".to_string()],
            "整数",
        ));

        // ── 客户端流式 ──
        // 三种流在这一层是同一件事：发几条、收几条由调用方决定
        m.add_function(ModuleFunction::new(
            "开流",
            "qi_grpc_open_stream",
            vec!["整数".to_string(), "字符串".to_string(), "整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "流发一条",
            "qi_grpc_stream_send",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        // 客户端流**必须**半关，否则服务端一直等下一条，两边干瞪眼
        m.add_function(ModuleFunction::new(
            "半关",
            "qi_grpc_stream_close_send",
            vec!["整数".to_string()],
            "整数",
        ));
        // 0 = 这轮没有，-1 = 服务端已收尾（去查 流状态）
        m.add_function(ModuleFunction::new(
            "流收一条",
            "qi_grpc_stream_recv",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "流状态",
            "qi_grpc_stream_status",
            vec!["整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "流消息",
            "qi_grpc_stream_message",
            vec!["整数".to_string()],
            "ptr",
        ));
        m.add_function(ModuleFunction::new(
            "关流",
            "qi_grpc_stream_free",
            vec!["整数".to_string()],
            "整数",
        ));

        self.modules.insert("gRPC".to_string(), m.clone());
        self.modules.insert("标准库.gRPC".to_string(), m);
    }

    /// 注册同步原语模块（标准库.同步）
    fn register_sync_module(&mut self) {
        let mut m = Module::new("同步");

        // ── 互斥锁 ──────────────────────────────────────────────────
        m.add_function(ModuleFunction::new(
            "创建锁",
            "qi_sync_mutex_create",
            vec![],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "加锁",
            "qi_sync_mutex_lock",
            vec!["i64".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "解锁",
            "qi_sync_mutex_unlock",
            vec!["i64".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "尝试加锁",
            "qi_sync_mutex_trylock",
            vec!["i64".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "销毁锁",
            "qi_sync_mutex_destroy",
            vec!["i64".to_string()],
            "整数",
        ));

        // ── 原子整数 ─────────────────────────────────────────────────
        m.add_function(ModuleFunction::new(
            "创建原子",
            "qi_sync_atomic_create",
            vec!["i64".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "读原子",
            "qi_sync_atomic_load",
            vec!["i64".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "写原子",
            "qi_sync_atomic_store",
            vec!["i64".to_string(), "i64".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "原子加",
            "qi_sync_atomic_add",
            vec!["i64".to_string(), "i64".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "原子比较交换",
            "qi_sync_atomic_cas",
            vec!["i64".to_string(), "i64".to_string(), "i64".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "销毁原子",
            "qi_sync_atomic_destroy",
            vec!["i64".to_string()],
            "整数",
        ));

        // ── 协程异常 ─────────────────────────────────────────────────
        // goroutine 内未捕获的 `抛出` 进全局队列（fire-and-forget `启动`）
        // 或句柄状态（启动并等待协程）。FFI 见 qi-runtime：
        // stdlib/exception_ffi.rs + async_runtime/ffi/mod.rs。
        m.add_function(ModuleFunction::new(
            "协程异常数量",
            "qi_exc_goroutine_count",
            vec![],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "获取协程异常",
            "qi_exc_goroutine_take",
            vec![],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "启动并等待协程",
            "qi_runtime_spawn_goroutine_handle",
            vec!["指针".to_string()], // 函数值（fat 闭包对象）
            "整数",                   // 协程句柄
        ));
        m.add_function(ModuleFunction::new(
            "等待协程",
            "qi_runtime_goroutine_join",
            vec!["整数".to_string()], // 句柄
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "协程有异常",
            "qi_runtime_goroutine_has_exception",
            vec!["整数".to_string()], // 句柄
            "整数",                   // 1=有 0=无 -1=未知句柄
        ));
        m.add_function(ModuleFunction::new(
            "获取协程异常句柄",
            "qi_runtime_goroutine_take_exception",
            vec!["整数".to_string()], // 句柄
            "字符串",
        ));

        self.modules.insert("同步".to_string(), m.clone());
        self.modules.insert("标准库.同步".to_string(), m);
    }

    /// Cooperative hierarchical cancellation tokens (`标准库.取消`).
    fn register_cancel_module(&mut self) {
        let mut m = Module::new("取消");
        m.add_function(ModuleFunction::new("创建", "qi_cancel_new", vec![], "整数"));
        m.add_function(ModuleFunction::new(
            "带超时",
            "qi_cancel_with_timeout",
            vec!["整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "子令牌",
            "qi_cancel_child",
            vec!["整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "带超时子令牌",
            "qi_cancel_child_with_timeout",
            vec!["整数".to_string(), "整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "触发",
            "qi_cancel_trigger",
            vec!["整数".to_string(), "字符串".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "已取消",
            "qi_cancel_is_cancelled",
            vec!["整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "原因",
            "qi_cancel_reason",
            vec!["整数".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "剩余毫秒",
            "qi_cancel_remaining_ms",
            vec!["整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "释放",
            "qi_cancel_free",
            vec!["整数".to_string()],
            "整数",
        ));

        self.modules.insert("取消".to_string(), m.clone());
        self.modules.insert("标准库.取消".to_string(), m);
    }

    /// Per-task key/value storage (`标准库.任务存储`).
    fn register_task_local_module(&mut self) {
        let mut m = Module::new("任务存储");
        let text = || "字符串".to_string();
        m.add_function(ModuleFunction::new(
            "设置",
            "qi_task_local_set",
            vec![text(), text()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "获取",
            "qi_task_local_get",
            vec![text()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "包含",
            "qi_task_local_has",
            vec![text()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "删除",
            "qi_task_local_remove",
            vec![text()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "清空",
            "qi_task_local_clear",
            vec![],
            "整数",
        ));

        self.modules.insert("任务存储".to_string(), m.clone());
        self.modules.insert("标准库.任务存储".to_string(), m);
    }

    /// 标准库.邮箱 —— 单消费者消息队列 + 定时投递。
    ///
    /// 给「长期跑的循环」一个信箱：别的线程往里投，循环自己挑时候取。
    /// WebSocket 连接循环用它接住定时器和后台任务的结果（对标 Erlang 进程邮箱）。
    /// 句柄单调递增、永不复用 —— 定时器醒来时循环可能早退出了，
    /// 那时投递查不到句柄直接返回 0，不会打进后来新建的邮箱。
    fn register_mailbox_module(&mut self) {
        let mut m = Module::new("邮箱");

        m.add_function(ModuleFunction::new(
            "创建",
            "qi_mailbox_create",
            vec![],
            "整数",
        ));
        // 投递：1 成功；邮箱已关闭或积压满返回 0
        m.add_function(ModuleFunction::new(
            "投递",
            "qi_mailbox_post",
            vec![
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        // 延迟投递（对标 Process.send_after）：排期成功返回 1，
        // 到期时邮箱若已关闭则安静丢弃
        m.add_function(ModuleFunction::new(
            "定时投递",
            "qi_mailbox_post_after",
            vec![
                "整数".to_string(),
                "整数".to_string(),
                "字符串".to_string(),
                "字符串".to_string(),
            ],
            "整数",
        ));
        // 取一条：{"m":消息名,"p":载荷}；空邮箱返回空串
        m.add_function(ModuleFunction::new(
            "取出",
            "qi_mailbox_take",
            vec!["整数".to_string()],
            "字符串",
        ));
        m.add_function(ModuleFunction::new(
            "积压数",
            "qi_mailbox_count",
            vec!["整数".to_string()],
            "整数",
        ));
        m.add_function(ModuleFunction::new(
            "关闭",
            "qi_mailbox_close",
            vec!["整数".to_string()],
            "整数",
        ));

        self.modules.insert("邮箱".to_string(), m.clone());
        self.modules.insert("标准库.邮箱".to_string(), m);
    }
}

impl Default for ModuleRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_module_registry_creation() {
        let registry = ModuleRegistry::new();
        assert!(registry.has_module("加密"));
        assert!(registry.has_module("标准库.加密"));
    }

    #[test]
    fn test_crypto_module_functions() {
        let registry = ModuleRegistry::new();

        // Test MD5哈希
        assert!(registry.has_function("加密", "MD5哈希"));
        let md5 = registry.get_function("加密", "MD5哈希").unwrap();
        assert_eq!(md5.runtime_name, "qi_crypto_md5");
        assert_eq!(md5.param_types.len(), 1);
        assert_eq!(md5.return_type, "字符串");

        // Test SHA256哈希
        assert!(registry.has_function("加密", "SHA256哈希"));
        let sha256 = registry.get_function("加密", "SHA256哈希").unwrap();
        assert_eq!(sha256.runtime_name, "qi_crypto_sha256");

        // Test HMAC_SHA256
        assert!(registry.has_function("加密", "HMAC_SHA256"));
        let hmac = registry.get_function("加密", "HMAC_SHA256").unwrap();
        assert_eq!(hmac.runtime_name, "qi_crypto_hmac_sha256");
        assert_eq!(hmac.param_types.len(), 2);
    }

    #[test]
    fn test_module_path_resolution() {
        let registry = ModuleRegistry::new();

        // Test full path
        let path = registry.resolve_module_path(&["标准库".to_string(), "加密".to_string()]);
        assert!(path.is_some());
        let path_str = path.unwrap();
        assert!(path_str == "标准库.加密" || path_str == "加密");

        // Test short path
        let path = registry.resolve_module_path(&["加密".to_string()]);
        assert!(path.is_some());

        // Test non-existent module
        let path = registry.resolve_module_path(&["不存在的模块".to_string()]);
        assert!(path.is_none());
    }

    #[test]
    fn test_module_function_listing() {
        let registry = ModuleRegistry::new();
        let crypto = registry.get_module("加密").unwrap();

        let functions = crypto.function_names();
        assert!(functions.len() >= 6); // At least 6 crypto functions

        assert!(functions.contains(&&"MD5哈希".to_string()));
        assert!(functions.contains(&&"SHA256哈希".to_string()));
        assert!(functions.contains(&&"SHA512哈希".to_string()));
        assert!(functions.contains(&&"Base64编码".to_string()));
        assert!(functions.contains(&&"Base64解码".to_string()));
        assert!(functions.contains(&&"HMAC_SHA256".to_string()));
    }

    #[test]
    fn test_json_module() {
        let registry = ModuleRegistry::new();

        // Test JSON module exists
        assert!(registry.has_module("JSON"));
        assert!(registry.has_module("标准库.JSON"));

        // Test JSON object functions
        assert!(registry.has_function("JSON", "创建对象"));
        assert!(registry.has_function("JSON", "创建数组"));
        assert!(registry.has_function("JSON", "设置字符串"));
        assert!(registry.has_function("JSON", "获取字符串"));

        // Test JSON array functions
        assert!(registry.has_function("JSON", "数组添加字符串"));
        assert!(registry.has_function("JSON", "数组获取字符串"));
        assert!(registry.has_function("JSON", "数组长度"));

        // Test utility functions
        assert!(registry.has_function("JSON", "转字符串"));
        assert!(registry.has_function("JSON", "格式化"));
        assert!(registry.has_function("JSON", "是否包含键"));
        assert!(registry.has_function("JSON", "相等"));
        assert!(registry.has_function("JSON", "删除"));

        // Test function details
        let create_obj = registry.get_function("JSON", "创建对象").unwrap();
        assert_eq!(create_obj.runtime_name, "qi_json_create_object");
        assert_eq!(create_obj.param_types.len(), 0);
        assert_eq!(create_obj.return_type, "整数");

        let set_string = registry.get_function("JSON", "设置字符串").unwrap();
        assert_eq!(set_string.runtime_name, "qi_json_set_string");
        assert_eq!(set_string.param_types.len(), 3);
        assert_eq!(set_string.return_type, "整数");
    }

    #[test]
    fn test_process_stats_module_registered() {
        let registry = ModuleRegistry::new();
        assert!(registry.has_module("进程统计"));
        assert!(registry.has_module("标准库.进程统计"));
        for f in [
            "常驻内存字节",
            "峰值内存字节",
            "CPU用户毫秒",
            "CPU系统毫秒",
            "线程数",
            "打开文件数",
            "运行毫秒",
        ] {
            assert!(registry.has_function("进程统计", f), "missing {f}");
            let func = registry.get_function("进程统计", f).unwrap();
            assert_eq!(func.return_type, "整数", "{f} should return 整数");
            assert!(func.param_types.is_empty(), "{f} takes no params");
        }
        let json = registry.get_function("进程统计", "统计JSON").unwrap();
        assert_eq!(json.return_type, "字符串");
        assert_eq!(json.runtime_name, "qi_proc_stats_json");
    }
}
