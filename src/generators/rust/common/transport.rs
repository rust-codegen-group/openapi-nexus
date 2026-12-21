//! Crate-level transport, HTTP format, WebSocket channel, and MessagePack
//! schema planning shared by all Rust code generators.

use std::collections::{BTreeMap, BTreeSet};

use heck::{ToPascalCase, ToSnakeCase};
use sigil_stitch::type_name::TypeName;

use super::config::{RustGeneratorConfig, RustMapType};
use super::emit_api::HttpFormatMode;
use super::emit_models::{
    AliasRepresentation, ModelScope, alias_representation, generate_model_files_with_messagepack,
    non_native_tagged_unions,
};
use super::project_files::CrateLayout;
use super::runtime::append_shared_runtime;
use crate::codegen::traits::file_writer::FileInfo;
use crate::config::{TransportConfig, UnknownFieldsPolicy, WireFormat};
use crate::generators::messagepack::{
    HttpFormatPolicy, HttpOperation, Plan, Shape, plan_http_with_policy,
};
use crate::generators::request_inputs::{RequestInputPlan, plan_multipart_request_inputs};
use crate::generators::websocket::{Channel, plan_channels};
use crate::generators::{ArtifactKind, GeneratorError};
use crate::ir::types::{IrEnumValueType, IrOperation, IrSchemaKind, IrSpec};

/// Planned transports, HTTP format policy, WebSocket channels, and MessagePack
/// schemas for one generated Rust crate.
pub(in crate::generators::rust) struct TransportPlan<'a> {
    map_type: RustMapType,
    exports: BTreeSet<&'a str>,
    plan: Plan<'a>,
    unknown_fields: UnknownFieldsPolicy,
    http_format_mode: HttpFormatMode,
    http: BTreeMap<(&'a str, &'a str), HttpOperation<'a>>,
    channels: Vec<Channel<'a>>,
}

impl<'a> TransportPlan<'a> {
    pub(in crate::generators::rust) fn build(
        ir: &'a IrSpec,
        transport: &'a TransportConfig,
        config: &RustGeneratorConfig,
    ) -> Result<Self, GeneratorError> {
        let http_policy = validate_http_formats(transport)?;
        let mut plan = Plan::new(ir);
        let exports = plan_exports(ir, &mut plan, &transport.messagepack.exports)?;
        let http = if transport.http.enabled {
            plan_http_with_policy(&mut plan, &ir.operations, http_policy).map_err(|reason| {
                GeneratorError::Invalid {
                    artifact: ArtifactKind::Api,
                    name: "MessagePack HTTP body".into(),
                    reason,
                }
            })?
        } else {
            BTreeMap::new()
        };
        let channels = plan_channels(&mut plan, ir, &transport.websocket).map_err(|reason| {
            GeneratorError::Invalid {
                artifact: ArtifactKind::Api,
                name: "WebSocket channel".into(),
                reason,
            }
        })?;
        // A bodyless-only API can have no codec roots and still exclude JSON.
        let http_format_mode = if !http_policy.messagepack {
            HttpFormatMode::JsonOnly
        } else if http_policy.json {
            HttpFormatMode::JsonAndMessagePack
        } else {
            HttpFormatMode::MessagePackOnly
        };
        let planned = Self {
            map_type: config.map_type,
            exports,
            plan,
            unknown_fields: transport.messagepack.unknown_fields,
            http_format_mode,
            http,
            channels,
        };
        planned.check_rust_representation(ir, config)?;
        Ok(planned)
    }

    fn check_rust_representation(
        &self,
        ir: &IrSpec,
        config: &RustGeneratorConfig,
    ) -> Result<(), GeneratorError> {
        let mut names = BTreeSet::new();
        let non_native = non_native_tagged_unions(ir, config);
        for (name, shape) in self.plan.shapes() {
            let origin = self.plan.origin_of(name).unwrap_or("MessagePack schema");
            let stem = name.to_snake_case();
            let adapters = [format!("encode_{stem}_into"), format!("decode_{stem}_from")];
            let exports = self
                .is_export_root(name)
                .then(|| [format!("encode_{stem}"), format!("decode_{stem}")]);
            for function in adapters.into_iter().chain(exports.into_iter().flatten()) {
                if !names.insert(function.clone()) {
                    return Err(unsupported(
                        origin,
                        format!(
                            "duplicate Rust MessagePack function name {function:?} for schema {name:?}"
                        ),
                    ));
                }
            }
            if matches!(shape, Shape::Tagged { .. }) && non_native.contains(*name) {
                return Err(unsupported(
                    origin,
                    format!(
                        "{name}: the Rust model for this tagged union uses the tagged wire \
                         adapter, which is outside the MessagePack profile"
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Emit models and derive the crate layout and multipart request input plan
    /// shared across all Rust backends.
    pub(in crate::generators::rust) fn emit_models_and_layout(
        &self,
        ir: &IrSpec,
        transport: &TransportConfig,
        config: &RustGeneratorConfig,
        header: &str,
    ) -> Result<(Vec<FileInfo>, RequestInputPlan, CrateLayout), GeneratorError> {
        let http_enabled = transport.http.enabled;
        let has_websocket = self.has_websocket();
        let has_websocket_json = self.has_websocket_json();
        let uses_messagepack = self.uses_messagepack();

        let scoped_to_messagepack = !http_enabled && !has_websocket_json && uses_messagepack;
        let model_scope = if scoped_to_messagepack {
            ModelScope::Selected(self.schema_plan())
        } else {
            ModelScope::All {
                messagepack: uses_messagepack.then_some(self.schema_plan()),
                channels: self.channels(),
                transport_uses_json: http_enabled || has_websocket_json,
            }
        };

        let request_inputs = if http_enabled {
            plan_multipart_request_inputs(ir)
        } else {
            RequestInputPlan::empty()
        };

        let models = generate_model_files_with_messagepack(
            ir,
            header,
            config,
            &request_inputs,
            model_scope,
        )?;

        let needs_serde_repr = if http_enabled {
            true
        } else if scoped_to_messagepack {
            self.schema_plan().has_integer_enum()
        } else {
            ir.schemas.values().any(|schema| {
                matches!(
                    &schema.kind,
                    IrSchemaKind::Enum(enum_schema)
                        if enum_schema.value_type == IrEnumValueType::Integer
                )
            })
        };

        let layout = CrateLayout {
            // A scoped export may exclude every dictionary in the source spec.
            map_type: if models.serde.dictionary {
                self.map_type
            } else {
                RustMapType::HashMap
            },
            http: http_enabled,
            websocket: has_websocket,
            websocket_json: has_websocket_json,
            messagepack: uses_messagepack,
            nullable: models.serde.nullable,
            deserialize_optional: models.serde.deserialize_optional,
            serde_runtime: models.serde.needs_runtime(),
            pure_number_replay: models
                .serde
                .pure_number_replay(http_enabled || has_websocket_json),
            needs_serde_repr,
            needs_serde_json_in_models: models.serde.needs_serde_json,
        };
        let mut files = models.files;
        append_shared_runtime(&mut files, header, layout, &request_inputs, config)?;
        Ok((files, request_inputs, layout))
    }

    pub(super) fn map_type(&self) -> RustMapType {
        self.map_type
    }

    /// Whether the crate needs the MessagePack modules and `rmp` dependency.
    pub(in crate::generators::rust) fn uses_messagepack(&self) -> bool {
        !self.exports.is_empty()
            || !self.http.is_empty()
            || self
                .channels
                .iter()
                .any(|channel| channel.uses_format(WireFormat::MessagePack))
    }

    /// Whether any WebSocket channel is active.
    pub(in crate::generators::rust) fn has_websocket(&self) -> bool {
        !self.channels.is_empty()
    }

    /// Whether any WebSocket channel speaks JSON.
    pub(in crate::generators::rust) fn has_websocket_json(&self) -> bool {
        self.channels
            .iter()
            .any(|channel| channel.uses_format(WireFormat::Json))
    }

    /// Validated WebSocket channels in deterministic name order.
    pub(in crate::generators::rust) fn channels(&self) -> &[Channel<'a>] {
        &self.channels
    }

    /// Whether any HTTP operation declares an enabled MessagePack representation.
    pub(in crate::generators::rust) fn has_http_messagepack(&self) -> bool {
        !self.http.is_empty()
    }

    /// How `emit_api` selects HTTP request representations.
    pub(in crate::generators::rust) fn http_format_mode(&self) -> HttpFormatMode {
        self.http_format_mode
    }

    /// Whether any HTTP operation has a selectable response preference.
    pub(in crate::generators::rust) fn has_response_format_choice(&self) -> bool {
        self.http
            .values()
            .any(HttpOperation::has_response_format_choice)
    }

    /// The MessagePack facts of an HTTP operation that declares MessagePack.
    pub(in crate::generators::rust) fn http_operation<'s>(
        &'s self,
        op: &'a IrOperation,
    ) -> Option<&'s HttpOperation<'a>> {
        self.http.get(&(op.method.as_str(), op.path.as_str()))
    }

    pub(in crate::generators::rust) fn schema_plan(&self) -> &Plan<'a> {
        &self.plan
    }

    pub(in crate::generators::rust) fn is_export_root(&self, name: &str) -> bool {
        self.exports.contains(name)
    }

    pub(in crate::generators::rust) fn unknown_fields(&self) -> UnknownFieldsPolicy {
        self.unknown_fields
    }
}

fn validate_http_formats(transport: &TransportConfig) -> Result<HttpFormatPolicy, GeneratorError> {
    let mut http_policy = HttpFormatPolicy {
        json: false,
        messagepack: false,
    };
    if transport.http.enabled {
        if transport.http.formats.is_empty() {
            return Err(invalid_config(
                "`[http].formats` must not be empty when `[http].enabled = true`",
            ));
        }
        let mut seen = BTreeSet::new();
        for &format in &transport.http.formats {
            if !seen.insert(format) {
                return Err(invalid_config(format!(
                    "duplicate format {:?} in `[http].formats`",
                    format.as_str()
                )));
            }
            match format {
                WireFormat::Json => http_policy.json = true,
                WireFormat::MessagePack => http_policy.messagepack = true,
            }
        }
    }
    Ok(http_policy)
}

fn plan_exports<'a>(
    ir: &'a IrSpec,
    plan: &mut Plan<'a>,
    exports: &[String],
) -> Result<BTreeSet<&'a str>, GeneratorError> {
    let mut roots = BTreeSet::new();
    for name in exports {
        if !ir
            .schemas
            .get(name)
            .is_some_and(|schema| schema.is_component)
        {
            return Err(invalid_config(format!("unknown component schema {name:?}")));
        }
        let origin = format!("MessagePack export {name:?}");
        let root = plan
            .require_with_origin(name, &origin)
            .map_err(|reason| unsupported(&origin, reason))?;
        if !roots.insert(root) {
            return Err(invalid_config(format!(
                "duplicate MessagePack export {name:?}"
            )));
        }
    }
    Ok(roots)
}

pub(in crate::generators::rust) fn schema_model_type(
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    name: &str,
) -> TypeName {
    if let Some(schema) = ir.schemas.get(name)
        && let IrSchemaKind::Alias(expr) = &schema.kind
        && alias_representation(schema, expr, config) == AliasRepresentation::Suppressed
    {
        return config.map_type.qualified_type(expr, ir);
    }
    TypeName::qualified("crate::models", &name.to_pascal_case())
}

fn unsupported(origin: &str, reason: String) -> GeneratorError {
    GeneratorError::Invalid {
        artifact: ArtifactKind::Model,
        name: origin.to_owned(),
        reason,
    }
}

pub(in crate::generators::rust) fn invalid_config(reason: impl Into<String>) -> GeneratorError {
    GeneratorError::Invalid {
        artifact: ArtifactKind::Project,
        name: "transport configuration".into(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generators::rust::common::project_files::render_file_header;
    use crate::ir::lower::lower;
    use crate::parser::parse_content_yaml;

    fn model_layout(spec: &str, exports: &[&str]) -> CrateLayout {
        let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
        let mut transport = TransportConfig::default();
        transport.http.enabled = false;
        transport.messagepack.exports = exports.iter().map(|name| (*name).to_owned()).collect();
        let config = RustGeneratorConfig::default();
        let plan = TransportPlan::build(&ir, &transport, &config).unwrap();
        let (_, _, layout) = plan
            .emit_models_and_layout(&ir, &transport, &config, &render_file_header(&ir.info))
            .unwrap();
        layout
    }

    #[test]
    fn model_dependencies_ignore_comments_wire_names_and_unselected_schemas() {
        let spec = r#"openapi: 3.1.0
info: {title: serde_json, version: '1'}
paths: {}
components:
  schemas:
    Record:
      description: No serde_json dependency
      type: object
      properties:
        serde_json: {type: string}
    Unused:
      type: array
      items: {}
"#;
        let selected = model_layout(spec, &["Record"]);
        assert!(!selected.needs_serde_json_in_models);
        assert!(!selected.serde_runtime);
        assert!(model_layout(spec, &[]).needs_serde_json_in_models);
    }

    #[test]
    fn inlined_tagged_fields_contribute_their_own_dependencies() {
        for (payload, needs_json) in [("{type: integer}", false), ("{}", true)] {
            let spec = format!(
                r#"openapi: 3.1.0
info: {{title: Events, version: '1'}}
paths: {{}}
components:
  schemas:
    Event:
      oneOf:
        - $ref: '#/components/schemas/Ping'
      discriminator:
        propertyName: kind
        mapping:
          ping: '#/components/schemas/Ping'
    Ping:
      type: object
      required: [kind, payload]
      properties:
        kind: {{type: string, const: ping}}
        payload: {payload}
"#
            );
            let layout = model_layout(&spec, &[]);
            assert!(layout.serde_runtime);
            assert_eq!(layout.needs_serde_json_in_models, needs_json, "{payload}");
        }
    }

    #[test]
    fn dynamic_types_and_union_codecs_require_json_even_without_http() {
        for schema in [
            "{type: array, items: {type: object, additionalProperties: true}}",
            "{type: number, enum: [1.5, 2.5]}",
            "{oneOf: [{type: string}, {type: integer}]}",
        ] {
            let spec = format!(
                "openapi: 3.1.0\ninfo: {{title: Models, version: '1'}}\npaths: {{}}\ncomponents:\n  schemas:\n    Item: {schema}\n"
            );
            let layout = model_layout(&spec, &[]);
            assert!(layout.needs_serde_json_in_models, "{schema}");
            assert!(!layout.serde_runtime, "{schema}");
        }
    }
}
