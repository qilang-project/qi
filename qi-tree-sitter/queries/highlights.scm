; Tree-sitter highlights for Qi (奇语) — Neovim / Zed / Helix / GitHub

(line_comment) @comment
(block_comment) @comment

(annotation) @attribute

[
  "包" "导入" "导出" "公开" "作为" "外部" "为" "实现" "特性"
  "函数" "变量" "常量" "结构体" "类型" "枚举" "闭包" "新建" "弱"
] @keyword

[
  "如果" "否则" "当" "对于" "在" "直到" "到" "跳出" "继续" "返回"
  "匹配" "尝试" "捕获" "抛出" "最终" "延迟" "选择" "情况" "默认"
  "异步" "启动" "等待" "超时"
] @keyword.control

[
  "且" "或" "非" "|>" "｜》" "=>" "??" ".." "<-"
] @operator

(boolean_literal) @constant.builtin
(number_literal) @number
(string_literal) @string
(raw_string_literal) @string
(escape_sequence) @string.escape
(interpolation "${" @punctuation.special "}" @punctuation.special)

(type) @type
(function_decl name: (identifier) @function)
(struct_decl name: (identifier) @type.definition)
(enum_decl name: (identifier) @type.definition)
(trait_decl name: (identifier) @type.definition)
(parameter name: (identifier) @variable.parameter)
(struct_field name: (identifier) @property)
(html_block) @embedded
