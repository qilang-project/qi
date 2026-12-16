//! Command-line interface module

pub mod commands;
pub mod doctor;
pub mod get;
pub mod pkg;

// rustc 不接受非 ASCII 模块名自动映射文件名（E0754），要显式 #[path]。
pub mod bindgen;
pub mod mcp_server;
