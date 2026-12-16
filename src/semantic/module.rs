//! Module and package management for Qi language

use crate::parser::ast::{AstNode, Program, Visibility};
use std::collections::HashMap;
use std::path::PathBuf;

/// Module information
#[derive(Debug, Clone)]
pub struct Module {
    pub name: String,
    pub path: PathBuf,
    pub package_name: Option<String>,
    pub exports: HashMap<String, Symbol>,
    pub imports: Vec<Import>,
}

/// Import information
#[derive(Debug, Clone)]
pub struct Import {
    pub module_path: Vec<String>,
    pub items: Option<Vec<String>>,
    pub alias: Option<String>,
}

/// Symbol information for exported items
#[derive(Debug, Clone)]
pub struct Symbol {
    pub name: String,
    pub visibility: Visibility,
    pub kind: SymbolKind,
    pub function_signature: Option<FunctionSignature>,
}

/// Function signature for external declarations
#[derive(Debug, Clone)]
pub struct FunctionSignature {
    pub parameters: Vec<(String, String)>, // (param_name, type)
    pub return_type: String,
    pub is_async: bool,
}

/// Symbol kinds
#[derive(Debug, Clone, PartialEq)]
pub enum SymbolKind {
    Function,
    Struct,
    Enum,
    Variable,
}

/// Module registry for tracking all modules in a compilation
pub struct ModuleRegistry {
    modules: HashMap<String, Module>, // Key: normalized file path
    modules_by_name: HashMap<String, String>, // Module name -> file path
    modules_by_package: HashMap<String, Vec<String>>, // Package name -> file paths
    current_module: Option<String>,
}

impl ModuleRegistry {
    pub fn new() -> Self {
        Self {
            modules: HashMap::new(),
            modules_by_name: HashMap::new(),
            modules_by_package: HashMap::new(),
            current_module: None,
        }
    }

    /// Register a new module
    pub fn register_module(&mut self, module: Module) {
        // Normalize path for consistent lookup
        let path_key = module
            .path
            .canonicalize()
            .unwrap_or_else(|_| module.path.clone())
            .to_string_lossy()
            .to_string();

        // Track by module name for lookup
        self.modules_by_name
            .insert(module.name.clone(), path_key.clone());
        if let Some(package_name) = &module.package_name {
            let qualified_name = format!("{}.{}", package_name, module.name);
            self.modules_by_name
                .insert(qualified_name, path_key.clone());
        }

        // Track by package name for lookup
        if let Some(package_name) = &module.package_name {
            self.modules_by_package
                .entry(package_name.clone())
                .or_insert_with(Vec::new)
                .push(path_key.clone());
        }

        self.modules.insert(path_key.clone(), module);
        self.current_module = Some(path_key);
    }

    /// Get a module by name or file path
    pub fn get_module(&self, name: &str) -> Option<&Module> {
        // Try to find by module name first
        if let Some(path) = self.modules_by_name.get(name) {
            return self.modules.get(path);
        }
        // Fall back to direct path lookup
        self.modules.get(name)
    }

    /// Get a module by package name (returns first match if multiple)
    pub fn get_module_by_package(&self, package_name: &str) -> Option<&Module> {
        self.modules_by_package
            .get(package_name)
            .and_then(|paths| paths.first())
            .and_then(|path| self.modules.get(path))
    }

    /// Get all modules with a given package name
    pub fn get_modules_by_package(&self, package_name: &str) -> Vec<&Module> {
        self.modules_by_package
            .get(package_name)
            .map(|paths| paths.iter().filter_map(|p| self.modules.get(p)).collect())
            .unwrap_or_default()
    }

    /// Get the current module
    pub fn current_module(&self) -> Option<&Module> {
        self.current_module
            .as_ref()
            .and_then(|name| self.modules.get(name))
    }

    /// Add re-exported symbols to a module
    pub fn add_reexports(&mut self, module_path: &str, exports: Vec<(String, Symbol)>) {
        if let Some(module) = self.modules.get_mut(module_path) {
            for (name, symbol) in exports {
                module.exports.insert(name, symbol);
            }
        }
    }

    /// Check if a symbol is visible in the current module
    pub fn is_symbol_visible(&self, module_name: &str, symbol_name: &str) -> Result<bool, String> {
        let module = self
            .get_module(module_name)
            .ok_or_else(|| format!("模块 '{}' 未找到", module_name))?;

        let symbol = module
            .exports
            .get(symbol_name)
            .ok_or_else(|| format!("符号 '{}' 在模块 '{}' 中未找到", symbol_name, module_name))?;

        // Public symbols are always visible
        if symbol.visibility == Visibility::Public {
            return Ok(true);
        }

        // Private symbols are only visible within the same module
        if let Some(current_path) = &self.current_module {
            // Get the path of the module we're checking
            let target_path = if let Some(path) = self.modules_by_name.get(module_name) {
                path
            } else {
                module_name // Fall back to treating it as a path
            };
            Ok(current_path == target_path)
        } else {
            Ok(false)
        }
    }

    /// Extract exports from an AST program
    pub fn extract_exports(&self, program: &Program) -> HashMap<String, Symbol> {
        let mut exports = HashMap::new();

        for statement in &program.statements {
            match statement {
                AstNode::FnDecl(func) => {
                    if func.visibility == Visibility::Public {
                        // Extract function signature
                        let signature = Some(FunctionSignature {
                            parameters: func
                                .parameters
                                .iter()
                                .map(|p| {
                                    let type_str = Self::type_node_to_llvm_type(&p.type_annotation);
                                    (p.name.clone(), type_str)
                                })
                                .collect(),
                            return_type: Self::type_node_to_llvm_type(&func.return_type),
                            is_async: false,
                        });

                        exports.insert(
                            func.name.clone(),
                            Symbol {
                                name: func.name.clone(),
                                visibility: func.visibility,
                                kind: SymbolKind::Function,
                                function_signature: signature,
                            },
                        );
                    }
                }
                AstNode::StructDecl(struct_decl) => {
                    if struct_decl.visibility == Visibility::Public {
                        exports.insert(
                            struct_decl.name.clone(),
                            Symbol {
                                name: struct_decl.name.clone(),
                                visibility: struct_decl.visibility,
                                kind: SymbolKind::Struct,
                                function_signature: None,
                            },
                        );
                    }
                }
                AstNode::EnumDecl(enum_decl) => {
                    if enum_decl.visibility == Visibility::Public {
                        exports.insert(
                            enum_decl.name.clone(),
                            Symbol {
                                name: enum_decl.name.clone(),
                                visibility: enum_decl.visibility,
                                kind: SymbolKind::Enum,
                                function_signature: None,
                            },
                        );
                    }
                }
                _ => {}
            }
        }

        exports
    }

    /// Convert TypeNode to LLVM type string
    pub fn type_node_to_llvm_type(
        type_annotation: &Option<crate::parser::ast::TypeNode>,
    ) -> String {
        use crate::parser::ast::{BasicType, TypeNode};
        match type_annotation {
            Some(TypeNode::BasicType(basic_type)) => match basic_type {
                BasicType::Int => "i64".to_string(),
                BasicType::Long => "i64".to_string(),
                BasicType::Short => "i16".to_string(),
                BasicType::Byte => "i8".to_string(),
                BasicType::Float => "double".to_string(),
                BasicType::Bool => "i1".to_string(),
                BasicType::Char => "i8".to_string(),
                BasicType::String => "ptr".to_string(),
                BasicType::Void => "void".to_string(),
                BasicType::Array => "ptr".to_string(),
                BasicType::Dict => "ptr".to_string(),
                BasicType::List => "ptr".to_string(),
                BasicType::Set => "ptr".to_string(),
                BasicType::Pointer => "ptr".to_string(),
                BasicType::Ref => "ptr".to_string(),
                BasicType::MutRef => "ptr".to_string(),
            },
            Some(crate::parser::ast::TypeNode::StructType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::CustomType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::PointerType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::FnType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::ArrayType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::ListType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::DictType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::SetType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::ChannelType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::RefType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::FutureType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::ResultType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::OptionType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::GenericType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::UnionType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::TupleType(_)) => "ptr".to_string(),
            Some(crate::parser::ast::TypeNode::EnumType(_)) => "i64".to_string(),
            None => "i64".to_string(),
        }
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
    fn test_module_registry() {
        let mut registry = ModuleRegistry::new();

        let module = Module {
            name: "测试模块".to_string(),
            path: PathBuf::from("测试.qi"),
            package_name: Some("测试包".to_string()),
            exports: HashMap::new(),
            imports: vec![],
        };

        registry.register_module(module);
        assert!(registry.get_module("测试模块").is_some());
    }

    #[test]
    fn test_symbol_visibility() {
        let mut registry = ModuleRegistry::new();

        let mut exports = HashMap::new();
        exports.insert(
            "公开函数".to_string(),
            Symbol {
                name: "公开函数".to_string(),
                visibility: Visibility::Public,
                kind: SymbolKind::Function,
                function_signature: None,
            },
        );
        exports.insert(
            "私有函数".to_string(),
            Symbol {
                name: "私有函数".to_string(),
                visibility: Visibility::Private,
                kind: SymbolKind::Function,
                function_signature: None,
            },
        );

        let module = Module {
            name: "测试模块".to_string(),
            path: PathBuf::from("测试.qi"),
            package_name: Some("测试包".to_string()),
            exports,
            imports: vec![],
        };

        registry.register_module(module);

        // Public symbols are always visible
        assert!(registry.is_symbol_visible("测试模块", "公开函数").unwrap());

        // Private symbols are only visible from within the same module
        assert!(registry.is_symbol_visible("测试模块", "私有函数").unwrap());
    }
}
