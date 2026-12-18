//! Crate-level transport, HTTP format, WebSocket channel, and MessagePack
//! schema planning for the `rust-aioduct` target.

use std::collections::{BTreeMap, BTreeSet};

use heck::{ToPascalCase, ToSnakeCase};
use sigil_stitch::type_name::TypeName;

use crate::config::{TransportConfig, UnknownFieldsPolicy, WireFormat};
use crate::generators::messagepack::{
    HttpFormatPolicy, HttpOperation, Plan, Shape, plan_http_with_policy,
};
use crate::generators::rust::aioduct::config::AioductRuntime;
use crate::generators::rust::common::config::RustGeneratorConfig;
use crate::generators::rust::common::emit_api::HttpFormatMode;
use crate::generators::rust::common::emit_models::{
    AliasRepresentation, alias_representation, non_native_tagged_unions, rust_qualified_type,
};
use crate::generators::websocket::{Channel, plan_channels};
use crate::generators::{ArtifactKind, GeneratorError};
use crate::ir::types::{IrOperation, IrSchemaKind, IrSpec};

/// Planned transports, HTTP format policy, WebSocket channels, and MessagePack
/// schemas for one generated `rust-aioduct` crate.
pub(super) struct TransportPlan<'a> {
    exports: BTreeSet<&'a str>,
    plan: Plan<'a>,
    unknown_fields: UnknownFieldsPolicy,
    http_format_mode: HttpFormatMode,
    http: BTreeMap<(&'a str, &'a str), HttpOperation<'a>>,
    channels: Vec<Channel<'a>>,
}

impl<'a> TransportPlan<'a> {
    pub(super) fn build(
        ir: &'a IrSpec,
        transport: &'a TransportConfig,
        config: &RustGeneratorConfig,
    ) -> Result<Self, GeneratorError> {
        let http_policy = validate_transport(transport, config)?;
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
        let http_format_mode = if !transport.http.enabled || http.is_empty() {
            HttpFormatMode::JsonOnly
        } else if http_policy.json {
            HttpFormatMode::JsonAndMessagePack
        } else {
            HttpFormatMode::MessagePackOnly
        };
        let planned = Self {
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
            if !names.insert(name.to_snake_case()) {
                return Err(unsupported(
                    origin,
                    format!("duplicate Rust MessagePack function name for schema {name:?}"),
                ));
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

    /// Whether the crate needs the MessagePack modules and `rmp` dependency.
    pub(super) fn uses_messagepack(&self) -> bool {
        !self.exports.is_empty()
            || !self.http.is_empty()
            || self
                .channels
                .iter()
                .any(|channel| channel.uses_format(WireFormat::MessagePack))
    }

    /// Whether any WebSocket channel is active.
    pub(super) fn has_websocket(&self) -> bool {
        !self.channels.is_empty()
    }

    /// Whether any WebSocket channel speaks JSON.
    pub(super) fn has_websocket_json(&self) -> bool {
        self.channels
            .iter()
            .any(|channel| channel.uses_format(WireFormat::Json))
    }

    /// Validated WebSocket channels in deterministic name order.
    pub(super) fn channels(&self) -> &[Channel<'a>] {
        &self.channels
    }

    /// Whether any HTTP operation declares an enabled MessagePack representation.
    pub(super) fn has_http_messagepack(&self) -> bool {
        !self.http.is_empty()
    }

    /// How `emit_api` selects HTTP request representations.
    pub(super) fn http_format_mode(&self) -> HttpFormatMode {
        self.http_format_mode
    }

    /// Whether any HTTP operation offers both JSON and MessagePack on a success status.
    pub(super) fn has_response_format_choice(&self) -> bool {
        self.http
            .values()
            .any(HttpOperation::has_response_format_choice)
    }

    /// The MessagePack facts of an HTTP operation that declares MessagePack.
    pub(super) fn http_operation<'s>(
        &'s self,
        op: &'a IrOperation,
    ) -> Option<&'s HttpOperation<'a>> {
        self.http.get(&(op.method.as_str(), op.path.as_str()))
    }

    pub(super) fn schema_plan(&self) -> &Plan<'a> {
        &self.plan
    }

    pub(super) fn is_export_root(&self, name: &str) -> bool {
        self.exports.contains(name)
    }

    pub(super) fn unknown_fields(&self) -> UnknownFieldsPolicy {
        self.unknown_fields
    }
}

fn validate_transport(
    transport: &TransportConfig,
    config: &RustGeneratorConfig,
) -> Result<HttpFormatPolicy, GeneratorError> {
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
    if transport.websocket.enabled && !transport.websocket.channels.is_empty() {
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

pub(super) fn schema_model_type(ir: &IrSpec, config: &RustGeneratorConfig, name: &str) -> TypeName {
    if let Some(schema) = ir.schemas.get(name)
        && let IrSchemaKind::Alias(expr) = &schema.kind
        && alias_representation(schema, expr, config) == AliasRepresentation::Suppressed
    {
        return rust_qualified_type(expr);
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

fn invalid_config(reason: impl Into<String>) -> GeneratorError {
    GeneratorError::Invalid {
        artifact: ArtifactKind::Project,
        name: "transport configuration".into(),
        reason: reason.into(),
    }
}
