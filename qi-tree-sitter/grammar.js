/// <reference types="tree-sitter-cli/dsl" />
// Tree-sitter grammar for Qi (奇语) v3 — unified canonical syntax:
// - `遍历 <target> 取 <bind> { ... }` (incl. tuple destructuring `(k, v)`)
// - `只要 <cond> { ... }` & `循环 { ... }`
// - `选择 { 变量 x = <-ch => ..., ch <- v => ..., 超时(ms) => ..., 默认 => ... }`
// - `类型 <name> = <type>` type aliases & `结构体 <name> { 字段: 类型 }`
// - Block-level `实现 T { ... }` & `为 T 实现 Trait { ... }` with implicit `自身`
// - Arbitrarily nested `${...}` / `￥{...}` string interpolation
// - `成功` / `失败` / `有` / `没有` Option/Result constructors
// - Unified `.` module/member access (`::` only for `::<T>` and `导入 X::{...}`)
// - Optional semicolons (ASI), Chinese/ASCII punctuation, `|>` pipeline, `=>` arrow bodies,
//   `延迟`, `弱`, `@工具/@描述` annotations, and LiveView `HTML { ... }` blocks.

const SEMI = choice(";", "；");
const COMMA = choice(",", "，");
const COLON = choice(":", "：");
const COLONCOLON = choice("::", "：：");
const DOT = choice(".", "。");
const DOTDOT = choice("..", "。。");
const DOTDOTDOT = choice("...", "。。。");
const LPAREN = choice("(", "（");
const RPAREN = choice(")", "）");
const LBRACE = choice("{", "｛", "【");
const RBRACE = choice("}", "｝", "】");
const LBRACK = choice("[", "［", "「");
const RBRACK = choice("]", "］", "」");
const LT = choice("<", "《");
const GT = choice(">", "》");
const ARROW = choice("=>", "=》");
const LARROW = choice("<-", "《-");
const PIPE = choice("|>", "｜》");
const BAR = choice("|", "｜");
const QUESTION = choice("?", "？");
const QQUESTION = choice("??", "？？");

module.exports = grammar({
  name: "qi",

  extras: $ => [
    /\s/,
    $.line_comment,
    $.block_comment,
  ],

  word: $ => $.identifier,

  conflicts: $ => [
    [$.match_arm],
    [$.select_arm],
    [$.tuple_expr, $.parenthesized_expr],
    [$.dict_entry, $.struct_field_init],
    [$.type, $._expression],
    [$.generic_type, $.binary_expr],
  ],

  rules: {
    source_file: $ => repeat($._statement),

    line_comment: _ => token(seq("//", /[^\n]*/)),
    block_comment: _ => token(seq("/*", /[^*]*\*+([^/*][^*]*\*+)*/, "/")),

    _statement: $ => choice(
      $.package_decl,
      $.import_decl,
      $.function_decl,
      $.struct_decl,
      $.type_alias_decl,
      $.enum_decl,
      $.trait_decl,
      $.impl_block,
      $.extern_block,
      $.var_decl,
      $.defer_stmt,
      $.return_stmt,
      $.break_stmt,
      $.continue_stmt,
      $.if_expr,
      $.while_stmt,
      $.loop_stmt,
      $.for_stmt,
      $.match_expr,
      $.select_stmt,
      $.try_stmt,
      $.throw_stmt,
      $.expr_stmt,
    ),

    annotation: $ => seq(
      choice("@", "＠"),
      $.identifier,
      optional(seq(LPAREN, optional($.string_literal), RPAREN)),
    ),

    package_decl: $ => seq("包", $.module_path, optional(SEMI)),

    import_decl: $ => seq(
      optional("公开"),
      "导入",
      $.module_path,
      optional(choice(
        seq("作为", $.identifier),
        seq(COLONCOLON, LBRACE, commaSep1($.module_identifier), RBRACE),
      )),
      optional(SEMI),
    ),

    module_path: $ => choice(
      seq(
        choice(DOT, DOTDOT),
        repeat(seq(choice(DOT, "/"), choice(DOT, DOTDOT, $.module_identifier))),
      ),
      seq($.module_identifier, repeat(seq(DOT, $.module_identifier))),
    ),

    module_identifier: $ => choice($.identifier, "数组", "通道"),

    type_parameters: $ => seq(
      LT,
      commaSep1($.type_parameter),
      GT,
    ),

    type_parameter: $ => seq(
      $.identifier,
      optional(seq(COLON, $.identifier)),
    ),

    function_decl: $ => seq(
      repeat($.annotation),
      optional("公开"),
      optional("异步"),
      optional(seq("导出", optional($.string_literal))),
      "函数",
      field("name", $.identifier),
      optional($.type_parameters),
      LPAREN,
      commaSep($.parameter),
      RPAREN,
      optional(seq(COLON, $.type)),
      choice(
        seq(ARROW, $._expression, optional(SEMI)),
        $.block,
      ),
    ),

    parameter: $ => seq(
      repeat($.annotation),
      field("name", $.identifier),
      optional(DOTDOTDOT),
      optional(seq(
        COLON,
        $.type,
        optional(seq("=", $._expression)),
      )),
    ),

    type_alias_decl: $ => seq(
      optional("公开"),
      "类型",
      field("name", $.identifier),
      "=",
      field("target", $.type),
      optional(SEMI),
    ),

    struct_decl: $ => seq(
      optional("公开"),
      "结构体",
      field("name", $.identifier),
      optional($.type_parameters),
      LBRACE,
      repeat($.struct_field),
      RBRACE,
    ),

    struct_field: $ => seq(
      repeat($.annotation),
      optional("公开"),
      optional("弱"),
      field("name", $.identifier),
      COLON,
      $.type,
      optional(seq("=", $._expression)),
      optional(choice(COMMA, SEMI)),
    ),

    enum_decl: $ => seq(
      optional("公开"),
      "枚举",
      field("name", $.identifier),
      optional($.type_parameters),
      LBRACE,
      commaSep($.enum_variant),
      RBRACE,
    ),

    enum_variant: $ => seq(
      field("name", $.identifier),
      optional(seq(LPAREN, commaSep1($.type), RPAREN)),
    ),

    trait_decl: $ => seq(
      optional("公开"),
      "特性",
      field("name", $.identifier),
      LBRACE,
      repeat($.trait_method),
      RBRACE,
    ),

    trait_method: $ => seq(
      "函数",
      field("name", $.identifier),
      LPAREN,
      commaSep($.parameter),
      RPAREN,
      optional(seq(COLON, $.type)),
      optional(choice(
        seq(ARROW, $._expression),
        $.block,
      )),
      optional(SEMI),
    ),

    impl_block: $ => choice(
      seq(
        "为",
        field("type", $.type),
        "实现",
        field("trait", $.identifier),
        LBRACE,
        repeat($.function_decl),
        RBRACE,
      ),
      seq(
        "实现",
        field("type", $.type),
        LBRACE,
        repeat($.function_decl),
        RBRACE,
      ),
    ),

    extern_block: $ => seq(
      "外部",
      $.string_literal,
      LBRACE,
      repeat($.extern_fn),
      RBRACE,
    ),

    extern_fn: $ => seq(
      "函数",
      field("name", $.identifier),
      LPAREN,
      commaSep($.parameter),
      RPAREN,
      optional(seq(COLON, $.type)),
      optional(SEMI),
    ),

    _bind_name: $ => choice($.identifier, "_"),

    tuple_binding: $ => seq(
      LPAREN,
      $._bind_name,
      COMMA,
      commaSep1($._bind_name),
      RPAREN,
    ),

    var_decl: $ => seq(
      choice("变量", "常量"),
      choice(
        seq(
          field("name", $._bind_name),
          optional(seq(COLON, $.type)),
        ),
        $.tuple_binding,
      ),
      optional(seq("=", $._expression)),
      optional(SEMI),
    ),

    defer_stmt: $ => seq("延迟", choice($.block, $._expression), optional(SEMI)),
    return_stmt: $ => prec.right(seq("返回", optional($._expression), optional(SEMI))),
    break_stmt: _ => seq("跳出", optional(SEMI)),
    continue_stmt: _ => seq("继续", optional(SEMI)),
    throw_stmt: $ => seq("抛出", $._expression, optional(SEMI)),

    while_stmt: $ => seq("只要", $._expression, $.block),
    loop_stmt: $ => seq("循环", $.block),

    for_stmt: $ => seq(
      "遍历",
      $._for_target,
      "取",
      choice($._bind_name, $.tuple_binding),
      $.block,
    ),

    _for_target: $ => choice(
      $.range_expr,
      $._expression,
    ),

    range_expr: $ => prec.left(2, seq(
      $._expression,
      choice(DOTDOT, "直到", "到"),
      $._expression,
    )),

    select_stmt: $ => seq(
      "选择",
      LBRACE,
      repeat($.select_arm),
      RBRACE,
    ),

    select_arm: $ => seq(
      $._select_case,
      ARROW,
      choice($.block, $._expression),
      optional(choice(COMMA, SEMI)),
    ),

    _select_case: $ => choice(
      $.select_recv_case,
      $.select_send_case,
      $.select_timeout_case,
      $.select_default_case,
    ),

    select_recv_case: $ => choice(
      seq("变量", field("name", $._bind_name), "=", LARROW, $._expression),
      seq(LARROW, $._expression),
    ),

    select_send_case: $ => seq(
      field("channel", choice($.identifier, $.member_expr, $.subscript_expr)),
      LARROW,
      $._expression,
    ),

    select_timeout_case: $ => seq("超时", LPAREN, $._expression, RPAREN),
    select_default_case: _ => "默认",

    try_stmt: $ => seq(
      "尝试",
      $.block,
      repeat(seq(
        "捕获",
        optional(seq($.identifier, optional(seq(COLON, $.type)))),
        $.block,
      )),
      optional(seq("最终", $.block)),
    ),

    block: $ => seq(LBRACE, repeat($._statement), RBRACE),

    expr_stmt: $ => seq($._expression, optional(SEMI)),

    _expression: $ => choice(
      $.if_expr,
      $.match_expr,
      $.pipeline_expr,
      $.cast_expr,
      $.binary_expr,
      $.unary_expr,
      $.try_propagate_expr,
      $.call_expr,
      $.member_expr,
      $.subscript_expr,
      $.slice_expr,
      $.new_expr,
      $.collection_constructor_expr,
      $.closure_expr,
      $.array_literal,
      $.tuple_expr,
      $.parenthesized_expr,
      $.spawn_expr,
      $.await_expr,
      $.html_block,
      $.string_literal,
      $.raw_string_literal,
      $.char_literal,
      $.number_literal,
      $.boolean_literal,
      $.builtin_constructor,
      $.self_expr,
      $.identifier,
    ),

    else_clause: $ => choice(
      seq("否则", choice($.if_expr, $.block)),
      seq("否则如果", $._expression, $.block, optional($.else_clause)),
    ),

    if_expr: $ => prec.right(seq(
      "如果",
      $._expression,
      $.block,
      optional($.else_clause),
    )),

    match_expr: $ => seq("匹配", $._expression, LBRACE, repeat($.match_arm), RBRACE),

    match_arm: $ => seq(
      $._match_pattern,
      optional(seq("如果", $._expression)),
      ARROW,
      choice($.block, $._expression),
      optional(choice(COMMA, SEMI)),
    ),

    _match_pattern: $ => choice(
      $.or_pattern,
      $._match_pattern_atom,
    ),

    or_pattern: $ => prec.left(1, seq(
      $._match_pattern_atom,
      repeat1(seq(BAR, $._match_pattern_atom)),
    )),

    _match_pattern_atom: $ => choice(
      "_",
      $.range_pattern,
      $.variant_pattern,
      $.boolean_literal,
      $.builtin_constructor,
      $.number_literal,
      seq("-", $.number_literal),
      $.string_literal,
      $.identifier,
    ),

    range_pattern: $ => seq(
      choice($.number_literal, seq("-", $.number_literal)),
      choice(DOTDOT, "直到", "到"),
      choice($.number_literal, seq("-", $.number_literal)),
    ),

    variant_pattern: $ => seq(
      choice($.builtin_constructor, $.identifier),
      LPAREN,
      commaSep1($._match_pattern_atom),
      RPAREN,
    ),

    pipeline_expr: $ => prec.left(1, seq($._expression, PIPE, $._expression)),

    cast_expr: $ => prec.left(4, seq($._expression, "作为", $.type)),

    binary_expr: $ => prec.left(2, seq(
      $._expression,
      choice(
        "+", "-", "*", "/", "%",
        "==", "!=", "！=",
        LT, "<=", "《=", GT, ">=", "》=",
        "且", "或", "&&", "||", "｜｜",
        "<<", "《《", ">>", "》》",
        "&", BAR, "^",
        QQUESTION,
        "=", "+=", "-=", "*=", "/=", "%=",
        LARROW,
      ),
      $._expression,
    )),

    unary_expr: $ => prec.right(3, seq(
      choice("!", "！", "非", "-", "+", LARROW, "&", "*"),
      $._expression,
    )),

    try_propagate_expr: $ => prec.left(5, seq($._expression, QUESTION)),

    call_expr: $ => prec.left(5, seq(
      $._expression,
      optional(seq(COLONCOLON, LT, commaSep1($.type), GT)),
      LPAREN,
      commaSep($._expression),
      RPAREN,
    )),

    member_expr: $ => prec.left(5, seq(
      $._expression,
      DOT,
      choice($.identifier, $.number_literal),
    )),

    subscript_expr: $ => prec.left(5, seq(
      $._expression,
      LBRACK,
      $._expression,
      RBRACK,
    )),

    slice_expr: $ => prec.left(5, seq(
      $._expression,
      LBRACK,
      optional($._expression),
      choice(DOTDOT, "直到", "到"),
      optional($._expression),
      RBRACK,
    )),

    new_expr: $ => choice(
      seq(
        "新建",
        $.type,
        LBRACE,
        commaSep(choice($.dict_entry, $.struct_field_init)),
        RBRACE,
      ),
      seq(
        "新建",
        $.type,
        LPAREN,
        commaSep($._expression),
        RPAREN,
      ),
    ),

    collection_constructor_expr: $ => seq(
      choice("数组", "通道"),
      LT,
      $.type,
      GT,
      LPAREN,
      optional($._expression),
      RPAREN,
    ),

    dict_entry: $ => seq($._expression, ARROW, $._expression),

    struct_field_init: $ => choice(
      seq(DOTDOT, $._expression),
      seq($.identifier, optional(seq(COLON, $._expression))),
    ),

    closure_expr: $ => seq(
      "闭包",
      optional(seq(
        LBRACK,
        commaSep1(seq(optional("弱"), choice($.self_expr, $.identifier))),
        RBRACK,
      )),
      optional(seq(
        LPAREN,
        commaSep($.parameter),
        RPAREN,
        optional(seq(COLON, $.type)),
      )),
      choice(seq(ARROW, $._expression), $.block),
    ),

    array_literal: $ => seq(LBRACK, commaSep($._expression), RBRACK),

    tuple_expr: $ => seq(
      LPAREN,
      $._expression,
      COMMA,
      commaSep1($._expression),
      RPAREN,
    ),

    parenthesized_expr: $ => seq(LPAREN, $._expression, RPAREN),

    spawn_expr: $ => prec.right(3, seq("启动", $._expression)),
    await_expr: $ => prec.right(3, seq("等待", $._expression)),

    html_block: _ => token(seq(
      "HTML",
      /\s*/,
      "{",
      repeat(choice(
        /[^{}]+/,
        seq("{", repeat(choice(/[^{}]+/, seq("{", /[^{}]*/, "}"))), "}"),
      )),
      "}",
    )),

    type: $ => choice(
      $.function_type,
      $.tuple_type,
      $.generic_type,
      $.qualified_type,
      $.primitive_type,
      $.collection_type,
      $.identifier,
    ),

    primitive_type: _ => choice(
      "整数", "长整数", "短整数", "字节", "浮点数", "布尔", "字符", "字符串", "空",
    ),

    collection_type: _ => choice(
      "数组", "字典", "通道", "未来", "选项", "结果", "列表", "指针",
    ),

    qualified_type: $ => seq($.identifier, DOT, $.identifier),

    generic_type: $ => seq(
      choice($.collection_type, $.qualified_type, $.identifier),
      LT,
      commaSep1($.type),
      GT,
    ),

    tuple_type: $ => seq(LPAREN, $.type, COMMA, commaSep1($.type), RPAREN),

    function_type: $ => prec.right(seq(
      "函数",
      LPAREN,
      commaSep($.type),
      RPAREN,
      optional(seq(COLON, $.type)),
    )),

    string_literal: $ => choice(
      seq(
        '"',
        repeat(choice(
          $.escape_sequence,
          $.interpolation,
          alias(token.immediate(prec(1, /[^"\\$￥¥]+/)), $.string_content),
          alias(token.immediate(/[$￥¥]/), $.string_content),
        )),
        '"',
      ),
      seq(
        "“",
        repeat(choice(
          $.escape_sequence,
          $.interpolation,
          alias(token.immediate(prec(1, /[^”\\$￥¥]+/)), $.string_content),
          alias(token.immediate(/[$￥¥]/), $.string_content),
        )),
        "”",
      ),
    ),

    escape_sequence: _ => token.immediate(/\\./),

    interpolation: $ => seq(
      choice("${", "$｛", "$【", "￥{", "￥｛", "￥【", "¥{", "¥｛", "¥【"),
      $._expression,
      choice("}", "｝", "】"),
    ),

    raw_string_literal: _ => token(seq("`", /[^`]*/, "`")),

    char_literal: _ => token(choice(
      seq("'", choice(/[^'\\]/, /\\./), "'"),
      seq("‘", choice(/[^’\\]/, /\\./), "’"),
    )),

    number_literal: _ => token(choice(
      /0[xX][0-9a-fA-F][0-9a-fA-F_]*/,
      /0[bB][01][01_]*/,
      /\d[\d_]*\.\d[\d_]*([eE][+-]?\d[\d_]*)?/,
      /\d[\d_]*[eE][+-]?\d[\d_]*/,
      /\d[\d_]*/,
    )),

    boolean_literal: _ => choice("真", "假"),
    builtin_constructor: _ => choice("成功", "失败", "有", "没有"),
    self_expr: _ => "自身",

    identifier: _ => /[\u4e00-\u9fffA-Za-z_][\u4e00-\u9fffA-Za-z0-9_]*/,
  },
});

function commaSep1(rule) {
  return seq(rule, repeat(seq(COMMA, rule)), optional(COMMA));
}

function commaSep(rule) {
  return optional(commaSep1(rule));
}
