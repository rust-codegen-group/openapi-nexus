//! Python requests code generator: IR → idiomatic Python + requests (synchronous).

use std::sync::OnceLock;

use heck::ToKebabCase as _;

use super::config::PythonRequestsConfig;
use crate::codegen::traits::code_generator::CodeGenerator;
use crate::codegen::traits::file_writer::{FileInfo, FileWriter};
use crate::codegen::{GeneratorType, Language};
use crate::config::TransportConfig;
use crate::generators::GeneratorError;
use crate::generators::python::{emit_api::Transport, generate};
use crate::ir::types::{IrInfo, IrSpec};

/// Python requests code generator (synchronous).
#[derive(Debug)]
pub struct PythonRequestsCodeGenerator {
    config: PythonRequestsConfig,
    transport: TransportConfig,
    resolved_package_name: OnceLock<String>,
}

impl Clone for PythonRequestsCodeGenerator {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            transport: self.transport.clone(),
            resolved_package_name: OnceLock::new(),
        }
    }
}

impl PythonRequestsCodeGenerator {
    pub fn new(config: toml::value::Table) -> Self {
        Self {
            config: PythonRequestsConfig::from(config),
            transport: TransportConfig::default(),
            resolved_package_name: OnceLock::new(),
        }
    }

    /// Add standalone MessagePack exports, optionally without the HTTP client.
    pub fn with_transport(mut self, transport: TransportConfig) -> Self {
        self.transport = transport;
        self
    }

    fn package_name(&self, info: &IrInfo) -> String {
        self.config
            .package_name
            .clone()
            .unwrap_or_else(|| info.title.to_kebab_case().replace('-', "_"))
    }

    fn generate_ir(&self, ir: &IrSpec) -> Result<Vec<FileInfo>, GeneratorError> {
        let package_name = self.package_name(&ir.info);
        let files = generate(
            ir,
            &package_name,
            &self.transport,
            Transport::Requests,
            self.config.untagged_union_strategy,
            self.config.tagged_union_strategy,
        )?;
        let _ = self.resolved_package_name.set(package_name);
        Ok(files)
    }
}

impl CodeGenerator for PythonRequestsCodeGenerator {
    fn language(&self) -> Language {
        Language::Python
    }

    fn generator_type(&self) -> GeneratorType {
        GeneratorType::PythonRequests
    }

    fn generate(&self, ir: &IrSpec) -> Result<Vec<FileInfo>, GeneratorError> {
        self.generate_ir(ir)
    }
}

impl FileWriter for PythonRequestsCodeGenerator {
    fn source_dir(&self) -> Option<&str> {
        self.resolved_package_name.get().map(|s| s.as_str())
    }
}
