//! Rust aioduct code generator: IR → idiomatic Rust + aioduct (hyper 1.x).

use super::config::{AioductFeatureConfig, AioductRuntime, default_aioduct_features};
use super::runtime::runtime_files_with;
use super::sigil_emit_api::{aioduct_backend_config, emit_method_body_with};
use crate::codegen::traits::code_generator::CodeGenerator;
use crate::codegen::traits::file_writer::{FileInfo, FileWriter};
use crate::codegen::{GeneratorType, Language};
use crate::config::TransportConfig;
use crate::generators::GeneratorError;
use crate::generators::rust::common::{
    RustBackend,
    config::{MapTypeRejection, RustGeneratorConfig},
    emit_api, messagepack,
    project_files::{
        self, CrateLayout, append_common_manifest_tail, cargo_package_header, crate_lib_file,
        push_dep,
    },
    runtime::{RuntimeOptions, SdkError},
    transport::{TransportPlan, invalid_config},
    websocket,
};
use crate::ir::types::IrSpec;

/// Rust aioduct code generator (async, generic runtime).
#[derive(Debug, Clone)]
pub struct RustAioductCodeGenerator {
    config: Result<RustGeneratorConfig, MapTypeRejection>,
    transport: TransportConfig,
}

impl RustAioductCodeGenerator {
    pub fn new(config: toml::value::Table) -> Self {
        Self {
            config: RustGeneratorConfig::for_generator(config),
            transport: TransportConfig::default(),
        }
    }

    /// Attach target-independent `[http]`, `[websocket]`, and `[messagepack]`
    /// configuration.
    pub fn with_transport(mut self, transport: TransportConfig) -> Self {
        self.transport = transport;
        self
    }

    fn generate_ir(&self, ir: &IrSpec) -> Result<Vec<FileInfo>, GeneratorError> {
        let config = self.config.as_ref().map_err(MapTypeRejection::error)?;
        let wire_ir = crate::generators::messagepack::wire_models(ir, &self.transport);
        let ir = wire_ir.as_ref();
        let header = project_files::render_file_header(&ir.info);
        let crate_name = project_files::crate_name(config, &ir.info);
        if self.transport.websocket.enabled && !self.transport.websocket.channels.is_empty() {
            let runtime = config
                .aioduct
                .as_ref()
                .and_then(|cfg| cfg.runtime.as_ref())
                .unwrap_or(&AioductRuntime::Tokio);
            if *runtime != AioductRuntime::Tokio {
                return Err(invalid_config(format!(
                    "`[websocket]` channels require `aioduct.runtime = \"tokio\"` (configured: {runtime:?})"
                )));
            }
        }
        let plan = TransportPlan::build(ir, &self.transport, config)?;
        let (mut files, request_inputs, layout) =
            plan.emit_models_and_layout(ir, &self.transport, config, &header)?;

        let api = layout
            .http
            .then(|| emit_api::HttpApi::new(ir, &request_inputs, Some(&plan)));
        if let Some(api) = &api {
            let backend_config = aioduct_backend_config();
            let response_extra = config
                .extra_derives
                .as_ref()
                .and_then(|e| e.response_structs.as_ref());
            files.extend(api.files(
                &header,
                &backend_config,
                response_extra,
                &emit_method_body_with,
            )?);
        }

        if layout.needs_runtime() {
            let default_cfg = default_aioduct_features();
            let aioduct_cfg: &AioductFeatureConfig =
                config.aioduct.as_ref().unwrap_or(&default_cfg);
            files.extend(runtime_files_with(
                &header,
                aioduct_cfg,
                RuntimeOptions::for_crate(layout, &request_inputs),
            )?);
        }

        if layout.messagepack {
            files.extend(messagepack::emit_files(
                &plan,
                ir,
                config,
                &header,
                layout.map_type,
            )?);
        }
        let backend = RustBackend::Aioduct;
        if layout.websocket {
            files.extend(websocket::files(
                backend,
                ir,
                config,
                plan.channels(),
                &plan.adapters,
                &header,
            )?);
        }

        files.push(cargo_toml_file(&crate_name, ir, config, layout)?);
        let errors = SdkError::new(&crate_name, backend, layout, api.as_ref(), &plan);
        files.push(errors.file(&header)?);
        files.push(crate_lib_file(&header, layout, &errors)?);
        files.push(project_files::readme_file(&ir.info));

        Ok(files)
    }
}

impl CodeGenerator for RustAioductCodeGenerator {
    fn language(&self) -> Language {
        Language::Rust
    }

    fn generator_type(&self) -> GeneratorType {
        GeneratorType::RustAioduct
    }

    fn generate(&self, ir: &IrSpec) -> Result<Vec<FileInfo>, GeneratorError> {
        self.generate_ir(ir)
    }
}

impl FileWriter for RustAioductCodeGenerator {
    fn source_dir(&self) -> Option<&str> {
        Some("src")
    }
}

fn cargo_toml_file(
    crate_name: &str,
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    layout: CrateLayout,
) -> Result<FileInfo, GeneratorError> {
    use crate::ir::types::ParameterLocation;

    let default_cfg = default_aioduct_features();
    let aioduct_cfg = config.aioduct.as_ref().unwrap_or(&default_cfg);
    let aioduct_version = aioduct_cfg.version();
    let aioduct_features = aioduct_cfg.features_toml_array();
    let deps_mode = config.workspace_deps.as_ref().cloned().unwrap_or_default();
    let needs_url = layout.http
        && ir.operations.iter().any(|op| {
            op.parameters
                .iter()
                .any(|p| p.location == ParameterLocation::Query)
        });

    let mut content = cargo_package_header(crate_name, &ir.info, config, layout);
    if layout.needs_runtime() {
        let aioduct_explicit =
            format!(r#"{{ version = "{aioduct_version}", features = {aioduct_features} }}"#);
        let aioduct_ws = format!(r#"{{ workspace = true, features = {aioduct_features} }}"#);
        push_dep(
            &mut content,
            &deps_mode,
            "aioduct",
            &aioduct_explicit,
            Some(&aioduct_ws),
        );
    }
    let extra = project_files::append_model_deps(&mut content, &deps_mode, config, layout)?;
    if layout.http {
        push_dep(&mut content, &deps_mode, "serde-xml-rs", r#""0.8.2""#, None);
    }
    if layout.needs_serde_repr {
        push_dep(&mut content, &deps_mode, "serde_repr", r#""0.1""#, None);
    }
    if needs_url {
        push_dep(&mut content, &deps_mode, "url", r#""2""#, None);
    }
    if layout.messagepack {
        push_dep(&mut content, &deps_mode, "rmp", r#""0.8""#, None);
    }
    if layout.websocket {
        project_files::append_async_websocket_deps(&mut content, &deps_mode);
    }

    append_common_manifest_tail(&mut content, config, &deps_mode, layout, extra)?;

    Ok(FileInfo::project("Cargo.toml".to_string(), content))
}
