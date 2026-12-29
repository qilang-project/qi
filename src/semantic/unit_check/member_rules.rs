//! Checks that mirror codegen's own rejections, so `qi check` reports them with a location:
//! - calls to methods that do not exist on arrays, dictionaries, strings or structs;
//! - `匹配` on an enum with unknown or uncovered variants.
//!
//! The method tables must stay in step with codegen: `try_array_method` (array/grow.rs),
//! `try_dict_method` (dict.rs) and `try_string_method` (expr/mod.rs). As everywhere in this
//! checker, anything not certain to be wrong stays silent.

use super::*;

const ARRAY_METHODS: &[&str] = &["添加", "弹出", "映射", "过滤", "归约"];
const DICT_METHODS: &[&str] = &["包含", "存在", "获取", "删除", "清空", "键", "值"];
const STRING_METHODS: &[&str] = &[
    "包含",
    "开头是",
    "结尾是",
    "查找",
    "字节查找",
    "替换",
    "去空白",
    "转大写",
    "转小写",
    "取字",
    "切分",
    "字符数组",
    "长度",
    "字节数",
    "字数",
    "为空",
];
/// Codegen accepts these on any receiver (`emit_print_method`).
const PRINT_METHODS: &[&str] = &["打印行", "打印", "println", "print", "printf"];

impl UnitChecker {
    /// Reports a call to a method the receiver type certainly does not have.
    pub(super) fn check_method_exists(
        &mut self,
        mc: &MethodCallExpression,
        receiver: &TypeNode,
        method: &str,
    ) {
        // A variable that shares its name with a module may still be dispatched as the module.
        if let AstNode::IdentExpr(id) = mc.object.as_ref() {
            if self.mod_alias.contains_key(&id.name) || self.opaque_aliases.contains(&id.name) {
                return;
            }
        }
        let (kind, methods) = match receiver {
            TypeNode::ArrayType(_) => ("数组", ARRAY_METHODS),
            TypeNode::DictType(_) => ("字典", DICT_METHODS),
            TypeNode::BasicType(BasicType::String) => ("字符串", STRING_METHODS),
            TypeNode::CustomType(name) => return self.check_struct_method_exists(mc, name, method),
            _ => return,
        };
        if methods.contains(&method) || PRINT_METHODS.contains(&method) {
            return;
        }
        let message = if method == "长度" {
            format!("{kind} 的 `长度` 是属性，不是方法：去掉括号，写 `.长度`")
        } else {
            let property = if kind == "字符串" {
                ""
            } else {
                "；另有属性 `长度`"
            };
            format!(
                "{kind} 没有方法 `{method}`（支持：{}{property}）",
                methods.join("、")
            )
        };
        self.report(TypeError::General {
            message,
            span: mc.span,
        });
    }

    fn check_struct_method_exists(&mut self, mc: &MethodCallExpression, name: &str, method: &str) {
        if self.struct_ambiguous.contains(name)
            || self.enum_table.contains_key(name)
            || self.trait_methods.contains(method)
        {
            return;
        }
        let Some(info) = self.struct_table.get(name) else {
            return;
        };
        // Embedded and generic structs can gain members we do not track; a field of the same
        // name may hold a function value, which is callable with method syntax.
        if info.has_embedded
            || !info.type_params.is_empty()
            || info.field.iter().any(|f| f.name == method)
        {
            return;
        }
        // The method may be attached through a qualified type name (`为 包.类型 实现 …`)
        // or through a type alias (`类型 别名 = 原类型; 实现 别名 { ... }`).
        let attached = self.type_methods.keys().any(|(ty, m)| {
            if m != method {
                return false;
            }
            if ty.rsplit(['.', ':']).next() == Some(name) {
                return true;
            }
            matches!(
                self.resolve_type_node(&TypeNode::CustomType(ty.clone())),
                Some(TypeNode::CustomType(resolved))
                    if resolved.rsplit(['.', ':']).next() == Some(name)
            )
        });
        if attached {
            return;
        }
        self.report(TypeError::General {
            message: format!("结构体 `{name}` 没有方法 `{method}`"),
            span: mc.span,
        });
    }

    /// Reports unknown variants and missing arms when matching on an enum.
    pub(super) fn check_enum_match(&mut self, m: &MatchExpression, scrutinee: &TypeNode) {
        let (name, variants): (&str, Vec<String>) = match scrutinee {
            TypeNode::OptionType(_) => ("选项", vec!["有".into(), "没有".into()]),
            TypeNode::ResultType(_) => ("结果", vec!["成功".into(), "失败".into()]),
            TypeNode::CustomType(n) => match self.known_enum_variants(n) {
                Some(v) => (n, v),
                None => return,
            },
            TypeNode::GenericType(g) => match self.known_enum_variants(&g.base_type) {
                Some(v) => (&g.base_type, v),
                None => return,
            },
            _ => return,
        };

        let mut covered: HashSet<&str> = HashSet::new();
        for arm in &m.arms {
            let alternatives = match &arm.pattern {
                MatchPattern::OrPattern(subs) => subs.as_slice(),
                single => std::slice::from_ref(single),
            };
            for pattern in alternatives {
                match pattern {
                    MatchPattern::Wildcard if arm.guard.is_none() => return,
                    MatchPattern::Wildcard => {}
                    MatchPattern::Binding(n) => {
                        if arm.guard.is_some() {
                            continue;
                        }
                        if !variants.contains(n) {
                            return; // binds the whole value: a catch-all arm
                        }
                        covered.insert(n);
                    }
                    MatchPattern::EnumVariantPattern {
                        enum_name,
                        variant_name,
                        bindings,
                    } => {
                        if let Some(q) = enum_name {
                            if q != name {
                                self.report(TypeError::General {
                                    message: format!(
                                        "匹配：期望枚举 {name} 的变体，但写成了 {q}.{variant_name}"
                                    ),
                                    span: arm.span,
                                });
                                return;
                            }
                        }
                        if !variants.contains(variant_name) {
                            self.report(TypeError::General {
                                message: format!(
                                    "匹配：枚举 {name} 没有变体 {variant_name}（有：{}）",
                                    variants.join("、")
                                ),
                                span: arm.span,
                            });
                            return;
                        }
                        let payload_irrefutable = bindings.iter().all(|b| {
                            matches!(b, MatchPattern::Wildcard | MatchPattern::Binding(_))
                        });
                        if arm.guard.is_none() && payload_irrefutable {
                            covered.insert(variant_name);
                        }
                    }
                    _ => return, // other patterns: left to codegen
                }
            }
        }
        let missing: Vec<&str> = variants
            .iter()
            .map(String::as_str)
            .filter(|v| !covered.contains(v))
            .collect();
        if !missing.is_empty() {
            self.report(TypeError::General {
                message: format!(
                    "匹配：未覆盖枚举 {name} 的全部变体，缺少 [{}]。补齐这些分支，或加 `_ =>` 兜底",
                    missing.join("、")
                ),
                span: m.span,
            });
        }
    }

    /// Variants in declaration order, or `None` if the name could mean another type.
    fn known_enum_variants(&self, name: &str) -> Option<Vec<String>> {
        if self.ambiguous_enums.contains(name) || self.struct_table.contains_key(name) {
            return None;
        }
        self.enum_variants.get(name).cloned()
    }
}
