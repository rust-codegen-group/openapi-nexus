//! Rust reqwest code generator: IR → idiomatic Rust + reqwest.
//!
//! Receives a lowered `IrSpec` and emits:
//! 1. Models via shared `emit_models`.
//! 2. APIs via shared `emit_api` with reqwest-specific method bodies.
//! 3. Runtime (`client.rs`, `error.rs`, `auth.rs`), optional MessagePack exports
//!    and HTTP negotiation, and optional WebSocket channels.
//! 4. `Cargo.toml`, `lib.rs`, and `README.md`.

use super::runtime::runtime_files_with;
use super::sigil_emit_api::{emit_method_body_with, reqwest_backend_config};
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
    transport::TransportPlan,
    websocket,
};
use crate::ir::types::IrSpec;

/// Rust reqwest code generator.
#[derive(Debug, Clone)]
pub struct RustReqwestCodeGenerator {
    config: Result<RustGeneratorConfig, MapTypeRejection>,
    transport: TransportConfig,
}

impl RustReqwestCodeGenerator {
    /// Create a new Rust reqwest generator from a TOML config fragment.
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
        let plan = TransportPlan::build(ir, &self.transport, config)?;
        let (mut files, request_inputs, layout) =
            plan.emit_models_and_layout(ir, &self.transport, config, &header)?;

        let api = layout
            .http
            .then(|| emit_api::HttpApi::new(ir, &request_inputs, Some(&plan)));
        if let Some(api) = &api {
            let backend_config = reqwest_backend_config();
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
            files.extend(runtime_files_with(
                &header,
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
        let backend = RustBackend::Reqwest;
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

impl CodeGenerator for RustReqwestCodeGenerator {
    fn language(&self) -> Language {
        Language::Rust
    }

    fn generator_type(&self) -> GeneratorType {
        GeneratorType::RustReqwest
    }

    fn generate(&self, ir: &IrSpec) -> Result<Vec<FileInfo>, GeneratorError> {
        self.generate_ir(ir)
    }
}

impl FileWriter for RustReqwestCodeGenerator {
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

    let deps_mode = config.workspace_deps.as_ref().cloned().unwrap_or_default();
    let needs_url = layout.http
        && ir.operations.iter().any(|op| {
            op.parameters
                .iter()
                .any(|p| p.location == ParameterLocation::Query)
        });

    let mut content = cargo_package_header(crate_name, &ir.info, config, layout);
    if layout.http {
        push_dep(
            &mut content,
            &deps_mode,
            "reqwest",
            r#"{ version = "0.12", features = ["json", "multipart"] }"#,
            Some(r#"{ workspace = true, features = ["json", "multipart"] }"#),
        );
    } else if layout.websocket {
        push_dep(&mut content, &deps_mode, "reqwest", r#""0.12""#, None);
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
