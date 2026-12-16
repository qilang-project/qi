//! Type system definitions for Qi language

use crate::parser::ast::{TypeNode, BasicType};

/// Type system manager
pub struct TypeSystem {
    builtin_types: BuiltinTypes,
    custom_types: std::collections::HashMap<String, TypeNode>,
}

/// Built-in type definitions
#[derive(Debug, Clone)]
pub struct BuiltinTypes {
    pub integer_type: TypeNode,
    pub float_type: TypeNode,
    pub boolean_type: TypeNode,
    pub string_type: TypeNode,
    pub char_type: TypeNode,
    pub void_type: TypeNode,
}

impl TypeSystem {
    pub fn new() -> Self {
        Self {
            builtin_types: BuiltinTypes::new(),
            custom_types: std::collections::HashMap::new(),
        }
    }

    pub fn builtin_types(&self) -> &BuiltinTypes {
        &self.builtin_types
    }

    /// Register a custom type in the type system
    pub fn register_custom_type(&mut self, name: String, type_def: TypeNode) -> Result<(), String> {
        if self.custom_types.contains_key(&name) {
            return Err(format!("类型 '{}' 已经定义", name));
        }

        // Validate that custom types are only struct or enum types
        match &type_def {
            TypeNode::StructType(_) | TypeNode::EnumType(_) => {
                self.custom_types.insert(name, type_def);
                Ok(())
            }
            _ => Err(format!("自定义类型 '{}' 必须是结构体或枚举", name)),
        }
    }

    /// Get a custom type by name
    pub fn get_custom_type(&self, name: &str) -> Option<&TypeNode> {
        self.custom_types.get(name)
    }

    /// Get all custom types
    pub fn get_custom_types(&self) -> &std::collections::HashMap<String, TypeNode> {
        &self.custom_types
    }

    /// Check if a type name is a registered custom type
    pub fn is_custom_type(&self, name: &str) -> bool {
        self.custom_types.contains_key(name)
    }

    /// Resolve type name (check builtin first, then custom)
    pub fn resolve_type(&self, name: &str) -> Option<TypeNode> {
        // First check if it's a builtin type
        if let Some(builtin_type) = self.parse_chinese_type(name) {
            return Some(builtin_type);
        }

        // Then check custom types
        self.custom_types.get(name).cloned()
    }

    /// Check if two types are compatible
    pub fn is_compatible(&self, expected: &TypeNode, actual: &TypeNode) -> bool {
        match (expected, actual) {
            (TypeNode::BasicType(expected_basic), TypeNode::BasicType(actual_basic)) => {
                self.is_basic_type_compatible(expected_basic, actual_basic)
            }
            _ => false,
        }
    }

    /// Check if two basic types are compatible
    fn is_basic_type_compatible(&self, expected: &BasicType, actual: &BasicType) -> bool {
        match (expected, actual) {
            // Exact match
            (e, a) if e == a => true,

            // Integer and float compatibility
            (BasicType::Int, BasicType::Float) => true,
            (BasicType::Float, BasicType::Int) => true,

            // No other compatibility
            _ => false,
        }
    }

    /// Get the common type for two types
    pub fn get_common_type(&self, type1: &TypeNode, type2: &TypeNode) -> Option<TypeNode> {
        match (type1, type2) {
            (TypeNode::BasicType(basic1), TypeNode::BasicType(basic2)) => {
                self.get_common_basic_type(basic1, basic2).map(TypeNode::BasicType)
            }
            _ => None,
        }
    }

    /// Get the common basic type for two basic types
    fn get_common_basic_type(&self, type1: &BasicType, type2: &BasicType) -> Option<BasicType> {
        match (type1, type2) {
            // Same type
            (t1, t2) if t1 == t2 => Some(t1.clone()),

            // Integer + Float = Float
            (BasicType::Int, BasicType::Float) => Some(BasicType::Float),
            (BasicType::Float, BasicType::Int) => Some(BasicType::Float),

            // No common type
            _ => None,
        }
    }

    /// Convert Chinese type names to TypeNode
    pub fn parse_chinese_type(&self, name: &str) -> Option<TypeNode> {
        match name {
            "整数" => Some(TypeNode::BasicType(BasicType::Int)),
            "浮点数" => Some(TypeNode::BasicType(BasicType::Float)),
            "布尔" => Some(TypeNode::BasicType(BasicType::Bool)),
            "字符串" => Some(TypeNode::BasicType(BasicType::String)),
            "字符" => Some(TypeNode::BasicType(BasicType::Char)),
            "空" => Some(TypeNode::BasicType(BasicType::Void)),
            "长整数" => Some(TypeNode::BasicType(BasicType::Long)),
            "短整数" => Some(TypeNode::BasicType(BasicType::Short)),
            "字节" => Some(TypeNode::BasicType(BasicType::Byte)),
            _ => None,
        }
    }

    /// Convert TypeNode to Chinese name
    pub fn type_to_chinese_name(&self, type_node: &TypeNode) -> String {
        match type_node {
            TypeNode::BasicType(basic_type) => match basic_type {
                BasicType::Int => "整数".to_string(),
                BasicType::Float => "浮点数".to_string(),
                BasicType::Bool => "布尔".to_string(),
                BasicType::String => "字符串".to_string(),
                BasicType::Char => "字符".to_string(),
                BasicType::Void => "空".to_string(),
                BasicType::Long => "长整数".to_string(),
                BasicType::Short => "短整数".to_string(),
                BasicType::Byte => "字节".to_string(),
                BasicType::Array => "数组".to_string(),
                BasicType::Dict => "字典".to_string(),
                BasicType::List => "列表".to_string(),
                BasicType::Set => "集合".to_string(),
                BasicType::Pointer => "指针".to_string(),
                BasicType::Ref => "引用".to_string(),
                BasicType::MutRef => "可变引用".to_string(),
            },
            TypeNode::fn_type_val(_) => "函数".to_string(),
            TypeNode::ArrayType(_) => "数组".to_string(),
            TypeNode::StructType(_) => "类型".to_string(),
            TypeNode::EnumType(_) => "枚举".to_string(),
            TypeNode::DictType(_) => "字典".to_string(),
            TypeNode::ListType(_) => "列表".to_string(),
            TypeNode::SetType(_) => "集合".to_string(),
            TypeNode::PointerType(_) => "指针".to_string(),
            TypeNode::RefType(_) => "引用".to_string(),
            TypeNode::CustomType(_) => "类型".to_string(),
        }
    }
}

impl BuiltinTypes {
    pub fn new() -> Self {
        Self {
            integer_type: TypeNode::BasicType(BasicType::Int),
            float_type: TypeNode::BasicType(BasicType::Float),
            boolean_type: TypeNode::BasicType(BasicType::Bool),
            string_type: TypeNode::BasicType(BasicType::String),
            char_type: TypeNode::BasicType(BasicType::Char),
            void_type: TypeNode::BasicType(BasicType::Void),
        }
    }
}

impl Default for TypeSystem {
    fn default() -> Self {
        Self::new()
    }
}