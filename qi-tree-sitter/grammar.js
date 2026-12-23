/// <reference types="tree-sitter-cli/dsl" />
// Tree-sitter grammar for Qi (奇语) — supports modern Chinese Qi syntax:
// optional semicolons, `|>` pipeline, `=>` arrow bodies, `为 类型 实现 特性`,
// `延迟`, `弱`, `@工具/@描述` annotations, `HTML { ... }`, string interpolation `${...}`.

module.exports = grammar({
  name: "qi",

  extras: $ => [
    /\s/,
    $.line_comment,
    $.block_comment,
  ],

  word: $ => $.identifier,

  conflicts: $ => [
    [$.block, $.struct_literal],
    [$.match_arm],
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
      $.enum_decl,
      $.trait_decl,
      $.impl_block,
      $.var_decl,
      $.defer_stmt,
      $.return_stmt,
      $.if_expr,
      $.while_stmt,
      $.for_stmt,
      $.match_expr,
      $.try_stmt,
      $.throw_stmt,
      $.expr_stmt,
    ),

    annotation: $ => seq(
      choice("@", "＠"),
      $.identifier,
      optional(seq("(", optional($.string_literal), ")")),
    ),

    package_decl: $ => seq("包", $.identifier, optional(choice(";", "；"))),

    import_decl: $ => seq(
      optional("公开"),
      "导入",
      $.module_path,
      optional(choice(
        seq("作为", $.identifier),
        seq("::", "{", commaSep($.identifier), "}"),
      )),
      optional(choice(";", "；")),
    ),

    module_path: $ => seq($.identifier, repeat(seq(".", $.identifier))),

    function_decl: $ => seq(
      repeat($.annotation),
      optional("公开"),
      optional("异步"),
      optional(seq("导出", optional($.string_literal))),
      "函数",
      optional(seq("(", $.identifier, $.type, ")")),
      field("name", $.identifier),
      "(",
      optional(commaSep($.parameter)),
      ")",
      optional(seq(choice(":", "："), $.type)),
      choice(
        seq("=>", $._expression),
        $.block,
      ),
    ),

    parameter: $ => seq(
      repeat($.annotation),
      field("name", $.identifier),
      choice(":", "："),
      $.type,
      optional(seq("=", $._expression)),
    ),

    struct_decl: $ => seq(
      optional("公开"),
      choice("结构体", "类型"),
      field("name", $.identifier),
      "{",
      repeat($.struct_field),
      "}",
    ),

    struct_field: $ => seq(
      repeat($.annotation),
      optional("公开"),
      optional("弱"),
      field("name", $.identifier),
      choice(":", "："),
      $.type,
      optional(seq("=", $._expression)),
      optional(choice(",", "，", ";", "；")),
    ),

    enum_decl: $ => seq(
      optional("公开"),
      "枚举",
      field("name", $.identifier),
      "{",
      commaSep($.enum_variant),
      "}",
    ),

    enum_variant: $ => seq(
      field("name", $.identifier),
      optional(seq("(", commaSep($.type), ")")),
    ),

    trait_decl: $ => seq(
      optional("公开"),
      "特性",
      field("name", $.identifier),
      "{",
      repeat($.function_decl),
      "}",
    ),

    impl_block: $ => choice(
      seq("为", $.type, "实现", $.identifier, "{", repeat($.function_decl), "}"),
      seq("实现", $.identifier, optional(seq("对于", $.type)), "{", repeat($.function_decl), "}"),
    ),

    var_decl: $ => seq(
      choice("变量", "常量"),
      field("name", $.identifier),
      optional(seq(choice(":", "："), $.type)),
      optional(seq("=", $._expression)),
      optional(choice(";", "；")),
    ),

    defer_stmt: $ => seq("延迟", choice($.block, $._expression), optional(choice(";", "；"))),
    return_stmt: $ => prec.right(seq("返回", optional($._expression), optional(choice(";", "；")))),
    throw_stmt: $ => seq("抛出", $._expression, optional(choice(";", "；"))),

    while_stmt: $ => seq("当", $._expression, $.block),
    for_stmt: $ => seq("对于", $.identifier, "在", $._expression, $.block),

    try_stmt: $ => seq(
      "尝试",
      $.block,
      repeat(seq("捕获", optional($.identifier), $.block)),
      optional(seq("最终", $.block)),
    ),

    block: $ => seq("{", repeat($._statement), "}"),

    expr_stmt: $ => seq($._expression, optional(choice(";", "；"))),

    _expression: $ => choice(
      $.if_expr,
      $.match_expr,
      $.pipeline_expr,
      $.binary_expr,
      $.unary_expr,
      $.call_expr,
      $.member_expr,
      $.struct_literal,
      $.closure_expr,
      $.array_literal,
      $.spawn_expr,
      $.await_expr,
      $.html_block,
      $.string_literal,
      $.raw_string_literal,
      $.number_literal,
      $.boolean_literal,
      $.identifier,
      seq("(", $._expression, ")"),
    ),

    if_expr: $ => prec.right(seq(
      "如果",
      $._expression,
      $.block,
      optional(seq("否则", choice($.if_expr, $.block))),
    )),

    match_expr: $ => seq("匹配", $._expression, "{", repeat($.match_arm), "}"),
    match_arm: $ => seq($._expression, "=>", choice($.block, $._expression), optional(choice(",", "，", ";", "；"))),

    pipeline_expr: $ => prec.left(1, seq($._expression, choice("|>", "｜》"), $._expression)),

    binary_expr: $ => prec.left(2, seq(
      $._expression,
      choice("+", "-", "*", "/", "%", "==", "!=", "<", "<=", ">", ">=", "且", "或", "&&", "||", "??", "..", "到", "直到", "="),
      $._expression,
    )),

    unary_expr: $ => prec.right(3, seq(choice("!", "非", "-", "<-"), $._expression)),

    call_expr: $ => prec.left(5, seq($._expression, "(", optional(commaSep($._expression)), ")")),
    member_expr: $ => prec.left(5, seq($._expression, choice(".", "::"), $.identifier)),

    struct_literal: $ => seq("新建", $.identifier, "{", optional(commaSep($.struct_field_init)), "}"),
    struct_field_init: $ => choice(
      seq("..", $._expression),
      seq($.identifier, optional(seq(choice(":", "："), $._expression))),
    ),

    closure_expr: $ => seq(
      "闭包",
      optional(seq("[", commaSep(seq(optional("弱"), $.identifier)), "]")),
      "(",
      optional(commaSep($.parameter)),
      ")",
      optional(seq(choice(":", "："), $.type)),
      choice(seq("=>", $._expression), $.block),
    ),

    array_literal: $ => seq("[", optional(commaSep($._expression)), "]"),
    spawn_expr: $ => prec.right(seq("启动", $._expression)),
    await_expr: $ => prec.right(seq("等待", $._expression)),
    html_block: _ => token(seq("HTML", /\s*/, "{", /[^}]*/, "}")),

    type: $ => seq(
      choice(
        "整数", "长整数", "短整数", "字节", "浮点数", "布尔", "字符", "字符串", "空",
        "数组", "字典", "通道", "未来", "选项", "结果", "列表", "指针",
        $.identifier,
      ),
      optional(seq("<", commaSep($.type), ">")),
    ),

    string_literal: $ => seq(
      '"',
      repeat(choice(
        $.escape_sequence,
        $.interpolation,
        /[^"\\$]+/,
        /\$(?!\{)/,
      )),
      '"',
    ),
    escape_sequence: _ => token.immediate(/\\./),
    interpolation: $ => seq("${", $._expression, "}"),
    raw_string_literal: _ => token(seq("`", /[^`]*/, "`")),
    number_literal: _ => token(/\d[\d_]*(\.\d[\d_]*)?/),
    boolean_literal: _ => choice("真", "假", "无"),
    identifier: _ => /[\u4e00-\u9fffA-Za-z_][\u4e00-\u9fffA-Za-z0-9_]*/,
  },
});

function commaSep(rule) {
  return seq(rule, repeat(seq(choice(",", "，"), rule)), optional(choice(",", "，")));
}
