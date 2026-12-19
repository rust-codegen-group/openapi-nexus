//! Rust aioduct code generator: IR → idiomatic Rust + aioduct (hyper 1.x).

use std::fmt::Write as _;

use heck::ToKebabCase as _;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::sigil_quote;
use sigil_stitch::spec::file_spec::FileSpec;

use super::messagepack;
use super::runtime::{RuntimeOptions, runtime_files_with};
use super::sigil_emit_api::{aioduct_backend_config, emit_method_body_with};
use super::transport::TransportPlan;
use super::websocket;
use crate::codegen::traits::code_generator::CodeGenerator;
use crate::codegen::traits::file_writer::{FileInfo, FileWriter};
use crate::codegen::{GeneratorType, Language};
use crate::config::TransportConfig;
use crate::generators::messagepack::HttpOperation;
use crate::generators::request_inputs::{RequestInputPlan, plan_multipart_request_inputs};
use crate::generators::rust::common::emit_models::ModelScope;
use crate::generators::rust::common::{
    config::{RustGeneratorConfig, WorkspaceDepsMode},
    emit_api, emit_models, model_serde,
    project_files::{self, with_header},
};
use crate::generators::{ArtifactKind, GeneratorError};
use crate::ir::types::{IrEnumValueType, IrInfo, IrSchemaKind, IrSpec};

/// Orthogonal generated crate layout derived from `[http]`, `[websocket]`, and
/// `[messagepack]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CrateLayout {
    http: bool,
    websocket: bool,
    websocket_json: bool,
    messagepack: bool,
    serde_runtime: bool,
    needs_serde_repr: bool,
    needs_serde_json_in_models: bool,
}

impl CrateLayout {
    fn needs_runtime(self) -> bool {
        self.http || self.websocket
    }

    fn is_baseline_http_only(self) -> bool {
        self.http && !self.websocket && !self.messagepack
    }
}

/// Rust aioduct code generator (async, generic runtime).
#[derive(Debug, Clone)]
pub struct RustAioductCodeGenerator {
    config: RustGeneratorConfig,
    transport: TransportConfig,
}

impl RustAioductCodeGenerator {
    pub fn new(config: toml::value::Table) -> Self {
        Self {
            config: RustGeneratorConfig::from(config),
            transport: TransportConfig::default(),
        }
    }

    /// Attach target-independent `[http]`, `[websocket]`, and `[messagepack]`
    /// configuration.
    pub fn with_transport(mut self, transport: TransportConfig) -> Self {
        self.transport = transport;
        self
    }

    fn crate_name(&self, info: &IrInfo) -> String {
        self.config
            .crate_name
            .clone()
            .unwrap_or_else(|| info.title.to_kebab_case())
    }

    fn generate_ir(&self, ir: &IrSpec) -> Result<Vec<FileInfo>, GeneratorError> {
        use super::config::{AioductFeatureConfig, default_aioduct_features};

        let header = project_files::render_file_header(&ir.info);
        let crate_name = self.crate_name(&ir.info);
        let plan = TransportPlan::build(ir, &self.transport, &self.config)?;

        let http_enabled = self.transport.http.enabled;
        let has_websocket = plan.has_websocket();
        let has_websocket_json = plan.has_websocket_json();
        let uses_messagepack = plan.uses_messagepack();

        let scoped_to_messagepack = !http_enabled && !has_websocket_json && uses_messagepack;
        let model_scope = if scoped_to_messagepack {
            ModelScope::Selected(plan.schema_plan())
        } else {
            ModelScope::All {
                messagepack: uses_messagepack.then_some(plan.schema_plan()),
            }
        };

        let request_inputs = if http_enabled {
            plan_multipart_request_inputs(ir)
        } else {
            RequestInputPlan::empty()
        };

        let mut files = emit_models::generate_model_files_with_messagepack(
            ir,
            &header,
            &self.config,
            &request_inputs,
            model_scope,
        )?;

        let needs_serde_json_in_models =
            !http_enabled && files.iter().any(|f| f.content.contains("serde_json"));
        let needs_serde_repr = if http_enabled {
            true
        } else if scoped_to_messagepack {
            plan.schema_plan().has_integer_enum()
        } else {
            ir.schemas.values().any(|schema| {
                matches!(
                    &schema.kind,
                    IrSchemaKind::Enum(enum_schema)
                        if enum_schema.value_type == IrEnumValueType::Integer
                )
            })
        };

        let serde_runtime = model_serde::has_serde_runtime(&files);
        let layout = CrateLayout {
            http: http_enabled,
            websocket: has_websocket,
            websocket_json: has_websocket_json,
            messagepack: uses_messagepack,
            serde_runtime,
            needs_serde_repr,
            needs_serde_json_in_models,
        };

        if http_enabled {
            let backend_config = aioduct_backend_config();
            let response_extra = self
                .config
                .extra_derives
                .as_ref()
                .and_then(|e| e.response_structs.as_ref());
            files.extend(emit_api::generate_api_files_fallible(
                ir,
                &header,
                &backend_config,
                response_extra,
                &request_inputs,
                plan.http_format_mode(),
                &|op| {
                    plan.http_operation(op)
                        .is_some_and(HttpOperation::has_response_format_choice)
                },
                &|op_plan, body_override| {
                    emit_method_body_with(op_plan, body_override, plan.http_operation(op_plan.op))
                },
            )?);
        }

        if layout.needs_runtime() {
            let default_cfg = default_aioduct_features();
            let aioduct_cfg: &AioductFeatureConfig =
                self.config.aioduct.as_ref().unwrap_or(&default_cfg);
            files.extend(runtime_files_with(
                &header,
                aioduct_cfg,
                RuntimeOptions {
                    http: http_enabled,
                    api_call_error: http_enabled && !ir.operations.is_empty(),
                    upload_file: http_enabled && request_inputs.has_uploads(),
                    messagepack: plan.has_http_messagepack(),
                    websocket: has_websocket,
                },
            )?);
        }

        if uses_messagepack {
            files.extend(messagepack::emit_files(&plan, ir, &self.config, &header)?);
        }
        if has_websocket {
            files.extend(websocket::files(
                ir,
                &self.config,
                plan.channels(),
                &header,
            )?);
        }

        files.push(cargo_toml_file(&crate_name, ir, &self.config, layout));
        if layout.is_baseline_http_only() {
            files.push(project_files::lib_rs_file(&header, layout.serde_runtime));
        } else {
            files.push(lib_file(&header, layout)?);
        }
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

fn lib_file(header: &str, layout: CrateLayout) -> Result<FileInfo, GeneratorError> {
    let has_apis = layout.http;
    let has_runtime = layout.needs_runtime();
    let has_serde_runtime = layout.serde_runtime;
    let has_messagepack = layout.messagepack;
    let has_websocket = layout.websocket;
    let render = || -> Result<String, SigilStitchError> {
        FileSpec::builder("lib.rs")
            .add_code(sigil_quote!(Rust {
                #![allow(clippy::all)]
                #![allow(unused_imports)]

                $if(has_apis) {
                    pub mod apis;
                }
                pub mod models;
                $if(has_runtime) {
                    pub mod runtime;
                }
                $if(has_serde_runtime) {
                    mod serde_runtime;
                }
                $if(has_messagepack) {
                    pub mod messagepack;
                    mod messagepack_runtime;
                }
                $if(has_websocket) {
                    pub mod websocket;
                    mod websocket_runtime;
                }
            })?)
            .build()?
            .render(100)
    };
    let body = render()
        .map_err(|source| GeneratorError::emission(ArtifactKind::Project, "crate root", source))?;
    Ok(FileInfo::project(
        "src/lib.rs".into(),
        with_header(header, &body),
    ))
}

fn push_dep(
    content: &mut String,
    mode: &WorkspaceDepsMode,
    name: &str,
    explicit_spec: &str,
    workspace_version_spec: Option<&str>,
) {
    match mode {
        WorkspaceDepsMode::Full => {
            let _ = writeln!(content, "{name}.workspace = true");
        }
        WorkspaceDepsMode::WorkspaceVersion => match workspace_version_spec {
            Some(spec) => {
                let _ = writeln!(content, "{name} = {spec}");
            }
            None => {
                let _ = writeln!(content, "{name}.workspace = true");
            }
        },
        WorkspaceDepsMode::Explicit => {
            let _ = writeln!(content, "{name} = {explicit_spec}");
        }
    }
}

fn cargo_toml_file(
    crate_name: &str,
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    layout: CrateLayout,
) -> FileInfo {
    use crate::generators::rust::aioduct::config::default_aioduct_features;
    use crate::ir::types::ParameterLocation;

    let default_cfg = default_aioduct_features();
    let aioduct_cfg = config.aioduct.as_ref().unwrap_or(&default_cfg);
    let aioduct_version = aioduct_cfg.version();
    let aioduct_features = aioduct_cfg.features_toml_array();

    let default_desc = if layout.needs_runtime() {
        "Generated Rust SDK."
    } else if layout.messagepack {
        "Generated Rust MessagePack models."
    } else {
        "Generated Rust models."
    };
    let description = ir
        .info
        .description
        .as_deref()
        .unwrap_or(default_desc)
        .lines()
        .next()
        .unwrap_or(default_desc)
        .replace('"', r#"\""#);
    let workspace = config.workspace_mode.unwrap_or(false);
    let deps_mode = config.workspace_deps.as_ref().cloned().unwrap_or_default();
    let needs_url = layout.http
        && ir.operations.iter().any(|op| {
            op.parameters
                .iter()
                .any(|p| p.location == ParameterLocation::Query)
        });

    let pkg_section = if workspace {
        format!(
            r#"[package]
name = "{crate_name}"
version.workspace = true
edition.workspace = true
description = "{description}"
"#,
        )
    } else {
        format!(
            r#"[package]
name = "{crate_name}"
version = "0.1.0"
edition = "2024"
description = "{description}"
"#,
        )
    };

    let mut content = format!("{pkg_section}\n[dependencies]\n");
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
    push_dep(
        &mut content,
        &deps_mode,
        "serde",
        r#"{ version = "1", features = ["derive"] }"#,
        Some(r#"{ workspace = true, features = ["derive"] }"#),
    );
    if layout.http || layout.websocket_json || layout.needs_serde_json_in_models {
        push_dep(&mut content, &deps_mode, "serde_json", r#""1""#, None);
    }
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
        push_dep(
            &mut content,
            &deps_mode,
            "tokio-tungstenite",
            r#"{ version = "0.29", default-features = false, features = ["handshake"] }"#,
            Some(r#"{ workspace = true, default-features = false, features = ["handshake"] }"#),
        );
        push_dep(
            &mut content,
            &deps_mode,
            "futures-util",
            r#"{ version = "0.3", default-features = false, features = ["sink"] }"#,
            Some(r#"{ workspace = true, default-features = false, features = ["sink"] }"#),
        );
    }

    if let Some(extra) = &config.extra_derives {
        extra.warn_missing_dependencies();
        for (name, spec) in extra.all_dependencies() {
            push_dep(&mut content, &deps_mode, &name, &spec, None);
        }
    }

    if let Some(utoipa_cfg) = &config.utoipa
        && utoipa_cfg.enabled
    {
        let spec = utoipa_cfg.dependency.as_deref().unwrap_or("\"*\"");
        push_dep(&mut content, &deps_mode, "utoipa", spec, None);
    }

    if workspace {
        content.push_str("\n[lints]\nworkspace = true\n");
    }

    FileInfo::project("Cargo.toml".to_string(), content)
}
