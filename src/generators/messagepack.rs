//! Shared schema facts and validation for the bounded MessagePack profile.
//!
//! Standalone codecs cover every supported component. HTTP bodies and WebSocket
//! messages are mandatory roots: an unsupported transport payload is an error,
//! not a reason to silently drop the operation or channel.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use indexmap::IndexSet;

mod profile;
mod rejection;
pub(crate) use profile::wire_models;
use profile::{nullable_inner, permits_literals, permits_tag};
pub(crate) use rejection::ExportRejection;
use rejection::ProfileRejection as Rejection;

use crate::config::{TransportConfig, UnknownFieldsPolicy, WireFormat};
use crate::ir::types::{
    IrEnumValueType, IrJsonKind, IrObject, IrOperation, IrPrimitive, IrSchemaKind, IrSpec,
    IrTaggedUnion, IrTypeExpr, IrWireShape, TaggingStyle,
};

/// JavaScript's safe-integer bound, shared by every MessagePack target.
const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

/// The trimmed media type without parameters, preserving original case.
fn media_type_base_slice(media_type: &str) -> &str {
    media_type.split(';').next().unwrap_or(media_type).trim()
}

/// The lowercase media type without parameters, e.g. `application/json`.
fn media_type_base(media_type: &str) -> String {
    media_type_base_slice(media_type).to_ascii_lowercase()
}

/// Whether `base` is a valid `type/subtype+<suffix>` structured syntax media type.
/// `suffix` must be ASCII; comparing bytes avoids slicing inside multi-byte UTF-8 subtypes.
fn has_structured_suffix(base: &str, suffix: &str) -> bool {
    let Some((kind, subtype)) = base.split_once('/') else {
        return false;
    };
    if kind.is_empty() || subtype.contains('/') {
        return false;
    }
    let Some(prefix_len) = subtype.len().checked_sub(suffix.len()) else {
        return false;
    };
    prefix_len > 0 && subtype.as_bytes()[prefix_len..].eq_ignore_ascii_case(suffix.as_bytes())
}

/// MessagePack spellings found in OpenAPI documents. Declared names are
/// recognized as written; generators never invent a media type.
pub(crate) fn is_messagepack_media_type(media_type: &str) -> bool {
    let base = media_type_base_slice(media_type);
    base.eq_ignore_ascii_case("application/msgpack")
        || base.eq_ignore_ascii_case("application/vnd.msgpack")
        || base.eq_ignore_ascii_case("application/x-msgpack")
        || has_structured_suffix(base, "+msgpack")
}

fn is_json_media_type(media_type: &str) -> bool {
    let base = media_type_base_slice(media_type);
    base.eq_ignore_ascii_case("application/json") || has_structured_suffix(base, "+json")
}

fn is_success_status(status: &str) -> bool {
    status.eq_ignore_ascii_case("2XX")
        || status
            .parse::<u16>()
            .is_ok_and(|code| (200..300).contains(&code))
}

/// These exact statuses cannot carry a response body, even if `content` is declared.
pub(crate) fn is_bodyless_status(status: &str) -> bool {
    matches!(status, "204" | "205" | "304")
}

/// A response body format that an operation using MessagePack negotiates.
pub(crate) enum Representation<'a> {
    Json,
    MessagePack(Value<'a>),
    /// Validate the single advertised media type, then use the ordinary HTTP
    /// decoder (for example text/plain on an otherwise MessagePack operation).
    Primary,
}

/// The MessagePack facts for one HTTP operation that declares MessagePack.
pub(crate) struct HttpOperation<'a> {
    /// The MessagePack request media type and body shape, when declared.
    pub(crate) request: Option<(&'a str, Value<'a>)>,
    /// For each negotiated response status, its declared representations
    /// keyed by media type base, in declaration order.
    pub(crate) responses: BTreeMap<&'a str, Vec<(String, Representation<'a>)>>,
    /// Prefer success representations, then `default`, then typed errors.
    accept_media_types: Vec<String>,
    /// Whether a status contributing to `Accept` offers both formats.
    has_response_format_choice: bool,
}

/// Which format to list first in an HTTP `Accept` header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AcceptPreference {
    JsonFirst,
    MessagePackFirst,
}

impl HttpOperation<'_> {
    /// Media types to list in `Accept`, ordering either MessagePack or JSON first.
    pub(crate) fn accept(&self, preference: AcceptPreference) -> Vec<&str> {
        let mut media: Vec<&str> = self.accept_media_types.iter().map(String::as_str).collect();
        match preference {
            AcceptPreference::MessagePackFirst => {
                media.sort_by_key(|base| !is_messagepack_media_type(base));
            }
            AcceptPreference::JsonFirst => {
                media.sort_by_key(|base| !is_json_media_type(base));
            }
        }
        media
    }

    /// Whether a caller can meaningfully choose between JSON and MessagePack responses.
    pub(crate) fn has_response_format_choice(&self) -> bool {
        self.has_response_format_choice
    }
}

fn is_xml_media_type(media_type: &str) -> bool {
    let base = media_type_base_slice(media_type);
    base.eq_ignore_ascii_case("application/xml")
        || base.eq_ignore_ascii_case("text/xml")
        || has_structured_suffix(base, "+xml")
}

/// Mirror `emit_api::pick_response_content` so fallback statuses only
/// advertise and accept the media type their generated decoder handles.
fn primary_fallback_media_type(content: &indexmap::IndexMap<String, IrTypeExpr>) -> Option<String> {
    let pick = |predicate: fn(&str) -> bool| {
        content
            .keys()
            .find(|media| predicate(media))
            .map(|media| media_type_base(media))
    };
    pick(|media| media_type_base_slice(media).eq_ignore_ascii_case("application/json"))
        .or_else(|| pick(is_json_media_type))
        .or_else(|| {
            pick(|media| {
                media_type_base_slice(media).eq_ignore_ascii_case("application/octet-stream")
            })
        })
        .or_else(|| pick(|media| media_type_base_slice(media).eq_ignore_ascii_case("text/plain")))
        .or_else(|| pick(is_xml_media_type))
        .or_else(|| content.keys().next().map(|media| media_type_base(media)))
}

fn plan_http_request<'a>(
    plan: &mut Plan<'a>,
    op: &'a IrOperation,
    op_label: &str,
) -> Result<Option<(&'a str, Value<'a>)>, String> {
    let Some(body) = &op.request_body else {
        return Ok(None);
    };
    let mut mp_entries = body
        .content
        .iter()
        .filter(|(media, _)| is_messagepack_media_type(media));
    let Some((first_media, first_ty)) = mp_entries.next() else {
        return Ok(None);
    };
    if let Some((extra_media, _)) = mp_entries.next() {
        return Err(format!(
            "{op_label} request body: multiple MessagePack request media types \
             ({first_media:?} and {extra_media:?}) on one operation are not supported"
        ));
    }
    let origin = format!("HTTP {op_label} request body {first_media}");
    let value = plan
        .require_type_with_origin(first_ty, &origin)
        .map_err(|err| format!("{op_label} request body {first_media}: {err}"))?;
    Ok(Some((first_media.as_str(), value)))
}

struct PlannedResponse<'a> {
    representations: Vec<(String, Representation<'a>)>,
    has_format_choice: bool,
}

/// Which HTTP body formats are enabled for `plan_http_with_policy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HttpFormatPolicy {
    pub(crate) json: bool,
    pub(crate) messagepack: bool,
}

fn plan_http_response<'a>(
    plan: &mut Plan<'a>,
    response: &'a crate::ir::types::IrResponse,
    op_label: &str,
    allow_json: bool,
) -> Result<PlannedResponse<'a>, String> {
    let status = &response.status;
    let messagepack_type = response
        .content
        .iter()
        .find(|(media, _)| is_messagepack_media_type(media))
        .map(|(_, ty)| ty);

    if let Some(messagepack_type) = messagepack_type {
        let mut representations: Vec<(String, Representation<'a>)> = Vec::new();
        for (media, ty) in &response.content {
            if is_messagepack_media_type(media) {
                if ty != messagepack_type {
                    return Err(format!(
                        "{op_label} response {status}: {media} and MessagePack must use the same schema"
                    ));
                }
                let base = media_type_base(media);
                if representations.iter().any(|(seen, _)| *seen == base) {
                    continue;
                }
                let origin = format!("HTTP {op_label} response {status} {media}");
                let rep = plan
                    .require_type_with_origin(ty, &origin)
                    .map(Representation::MessagePack)
                    .map_err(|err| format!("{op_label} response {status} {media}: {err}"))?;
                representations.push((base, rep));
            } else if is_json_media_type(media) {
                if !allow_json {
                    continue;
                }
                if ty != messagepack_type {
                    return Err(format!(
                        "{op_label} response {status}: {media} and MessagePack must use the same schema"
                    ));
                }
                let base = media_type_base(media);
                if representations.iter().any(|(seen, _)| *seen == base) {
                    continue;
                }
                representations.push((base, Representation::Json));
            } else if allow_json {
                return Err(format!(
                    "{op_label} response {status}: media type {media:?} cannot be negotiated \
                     alongside MessagePack on the same status; only JSON and MessagePack \
                     representations are supported together"
                ));
            }
        }
        let has_format_choice = representations
            .iter()
            .any(|(_, rep)| matches!(rep, Representation::Json))
            && representations
                .iter()
                .any(|(_, rep)| matches!(rep, Representation::MessagePack(_)));
        return Ok(PlannedResponse {
            representations,
            has_format_choice,
        });
    }

    if !allow_json {
        return Err(format!(
            "{op_label} response {status}: declares no MessagePack representation while `[http].formats` excludes \"json\""
        ));
    }

    if response
        .content
        .keys()
        .all(|media| is_json_media_type(media))
    {
        // On operations using MessagePack, JSON-only statuses also validate
        // their declared Content-Type rather than blindly attempting JSON.
        let first_ty = response
            .content
            .values()
            .next()
            .expect("non-empty response content");
        let mut representations: Vec<(String, Representation<'a>)> = Vec::new();
        for (media, ty) in &response.content {
            if ty != first_ty {
                return Err(format!(
                    "{op_label} response {status}: {media} uses a different schema from the primary JSON entry"
                ));
            }
            let base = media_type_base(media);
            if !representations.iter().any(|(seen, _)| *seen == base) {
                representations.push((base, Representation::Json));
            }
        }
        return Ok(PlannedResponse {
            representations,
            has_format_choice: false,
        });
    }

    Ok(PlannedResponse {
        representations: primary_fallback_media_type(&response.content)
            .into_iter()
            .map(|media| (media, Representation::Primary))
            .collect(),
        has_format_choice: false,
    })
}

/// Plan the MessagePack request and response bodies of every HTTP operation that declares a
/// MessagePack request or response body, allowing both JSON and MessagePack.
#[cfg(test)]
pub(crate) fn plan_http<'a>(
    plan: &mut Plan<'a>,
    operations: &'a [IrOperation],
) -> Result<BTreeMap<(&'a str, &'a str), HttpOperation<'a>>, String> {
    plan_http_with_policy(
        plan,
        operations,
        HttpFormatPolicy {
            json: true,
            messagepack: true,
        },
    )
}

/// Plan HTTP MessagePack operations according to the enabled `[http].formats`.
pub(crate) fn plan_http_with_policy<'a>(
    plan: &mut Plan<'a>,
    operations: &'a [IrOperation],
    policy: HttpFormatPolicy,
) -> Result<BTreeMap<(&'a str, &'a str), HttpOperation<'a>>, String> {
    if !policy.messagepack {
        return Ok(BTreeMap::new());
    }
    let mut planned = BTreeMap::new();
    for op in operations {
        let is_head = op.method.eq_ignore_ascii_case("head");
        let has_messagepack_request = op
            .request_body
            .iter()
            .flat_map(|body| body.content.keys())
            .any(|media| is_messagepack_media_type(media));
        let has_messagepack_response = op
            .responses
            .iter()
            .filter(|response| !is_bodyless_status(&response.status))
            .flat_map(|response| response.content.keys())
            .any(|media| is_messagepack_media_type(media));
        let has_any_request = op
            .request_body
            .as_ref()
            .is_some_and(|body| !body.content.is_empty());
        let has_any_response = op
            .responses
            .iter()
            .any(|response| !response.content.is_empty() && !is_bodyless_status(&response.status));
        if !policy.json {
            let op_label = format!("{} {}", op.method.to_uppercase(), op.path);
            if has_any_request && !has_messagepack_request {
                return Err(format!(
                    "{op_label} request body: declares no MessagePack representation while `[http].formats` excludes \"json\""
                ));
            }
            if !has_messagepack_request && !has_messagepack_response {
                if has_any_response && !is_head {
                    return Err(format!(
                        "{op_label}: declares no MessagePack representation while `[http].formats` excludes \"json\""
                    ));
                }
                continue;
            }
        } else if !has_messagepack_request && !has_messagepack_response {
            continue;
        }
        let op_label = format!("{} {}", op.method.to_uppercase(), op.path);
        let request = plan_http_request(plan, op, &op_label)?;
        let mut responses = BTreeMap::new();
        let mut success_media_types: Vec<String> = Vec::new();
        let mut default_media_types: Vec<String> = Vec::new();
        let mut error_media_types: Vec<String> = Vec::new();
        let mut success_has_choice = false;
        let mut default_has_choice = false;
        let mut error_has_choice = false;
        for response in &op.responses {
            if response.content.is_empty() || is_bodyless_status(&response.status) {
                continue;
            }
            // HEAD may describe the corresponding GET representation without
            // requiring a response decoder for a disabled format.
            if is_head
                && !policy.json
                && !response
                    .content
                    .keys()
                    .any(|m| is_messagepack_media_type(m))
            {
                continue;
            }
            let status_plan = plan_http_response(plan, response, &op_label, policy.json)?;
            let advertised = if is_success_status(&response.status) {
                success_has_choice |= status_plan.has_format_choice;
                &mut success_media_types
            } else if response.status.eq_ignore_ascii_case("default") {
                default_has_choice |= status_plan.has_format_choice;
                &mut default_media_types
            } else {
                error_has_choice |= status_plan.has_format_choice;
                &mut error_media_types
            };
            for (media, _) in &status_plan.representations {
                if !advertised.contains(media) {
                    advertised.push(media.clone());
                }
            }
            responses.insert(response.status.as_str(), status_plan.representations);
        }
        let (accept_media_types, has_response_format_choice) = if !success_media_types.is_empty() {
            (success_media_types, success_has_choice)
        } else if !default_media_types.is_empty() {
            (default_media_types, default_has_choice)
        } else {
            (error_media_types, error_has_choice)
        };
        planned.insert(
            (op.method.as_str(), op.path.as_str()),
            HttpOperation {
                request,
                responses,
                accept_media_types,
                has_response_format_choice,
            },
        );
    }
    Ok(planned)
}

pub(crate) enum Shape<'a> {
    Alias(Value<'a>),
    Record(Record<'a>),
    StringEnum(Vec<&'a str>),
    IntegerEnum(Vec<i64>),
    /// A union whose tag is a string property inside each case's map.
    Tagged {
        field: &'a str,
        cases: Vec<TaggedCase<'a>>,
    },
}

pub(crate) struct Record<'a> {
    pub(crate) fields: Vec<Field<'a>>,
    /// Values for keys outside `fields`, keyed by their string map key.
    pub(crate) additional: Option<Value<'a>>,
    /// Keys mandated by `required` but typed by `additionalProperties`.
    pub(crate) required_extra: Vec<&'a str>,
}

pub(crate) struct TaggedCase<'a> {
    pub(crate) tag: &'a str,
    /// The referenced case object schema name in `IrSpec.schemas`.
    pub(crate) schema: &'a str,
    /// The case's own properties, without the tag property.
    pub(crate) fields: Vec<Field<'a>>,
}

pub(crate) struct Field<'a> {
    pub(crate) wire: &'a str,
    pub(crate) required: bool,
    pub(crate) value: Value<'a>,
}

/// Preserve the target width even in languages with a single numeric type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IntegerKind {
    Int32,
    Int64,
    Uint32,
    Uint64,
}

impl IntegerKind {
    fn from_format(format: Option<&str>) -> Self {
        match format {
            Some("int32") => Self::Int32,
            Some("uint32") => Self::Uint32,
            Some("uint64") => Self::Uint64,
            _ => Self::Int64,
        }
    }

    fn enum_value(self, value: &serde_json::Value) -> Result<i64, Rejection> {
        let value = value
            .as_i64()
            .filter(|n| n.unsigned_abs() <= MAX_SAFE_INTEGER as u64)
            .ok_or(Rejection::UnsafeInteger)?;
        let fits = match self {
            Self::Int32 => i32::try_from(value).is_ok(),
            Self::Uint32 => u32::try_from(value).is_ok(),
            Self::Uint64 => value >= 0,
            Self::Int64 => true,
        };
        if !fits {
            return Err(Rejection::IntegerWidth {
                value,
                format: self.wire_name(),
            });
        }
        Ok(value)
    }

    pub(crate) fn wire_name(self) -> &'static str {
        match self {
            Self::Int32 => "int32",
            Self::Int64 => "int64",
            Self::Uint32 => "uint32",
            Self::Uint64 => "uint64",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FloatKind {
    Float32,
    Float64,
}

impl FloatKind {
    pub(crate) fn wire_name(self) -> &'static str {
        match self {
            Self::Float32 => "float32",
            Self::Float64 => "float64",
        }
    }
}

pub(crate) enum Value<'a> {
    Integer(IntegerKind),
    Number(FloatKind),
    String,
    Boolean,
    Binary,
    Named(&'a str),
    Array(Box<Self>),
    /// A typed dictionary and the keys it must contain, including inline maps.
    Map(Box<Self>, Vec<&'a str>),
    Nullable(Box<Self>),
}

/// Public codecs for component schemas, with private adapters for inline types.
pub(crate) struct ExportPlan<'a> {
    pub(crate) schema: Plan<'a>,
    pub(crate) exports: BTreeSet<&'a str>,
    pub(crate) unknown_fields: UnknownFieldsPolicy,
}

impl<'a> ExportPlan<'a> {
    /// Targets with standalone codecs keep their existing JSON-only transport.
    pub(crate) fn build(
        ir: &'a IrSpec,
        config: &TransportConfig,
    ) -> Result<Option<Self>, ExportRejection> {
        if config.http.enabled && config.http.formats != [WireFormat::Json] {
            return Err(ExportRejection::NonJsonHttp);
        }
        if config.websocket.enabled && !config.websocket.channels.is_empty() {
            return Err(ExportRejection::WebSocketChannels);
        }
        if !config.messagepack.enabled {
            if !config.http.enabled {
                return Err(ExportRejection::NoOutput);
            }
            return Ok(None);
        }
        let mut schema = Plan::new(ir);
        let exports = schema.discover_components()?;
        Ok(Some(Self {
            schema,
            exports,
            unknown_fields: config.messagepack.unknown_fields,
        }))
    }
}

pub(crate) struct Plan<'a> {
    ir: &'a IrSpec,
    /// Target-specific representations that need a JSON projection adapter.
    tagged_adapters: HashSet<&'a str>,
    shapes: BTreeMap<&'a str, Shape<'a>>,
    /// Successful visits, with dependencies before the first schema using them.
    declaration_order: Vec<&'a str>,
    /// Tagged case schemas whose fields are inlined into a union shape.
    cases: IndexSet<&'a str>,
    /// Additional component schemas referenced only by skipped discriminator
    /// properties on standalone tagged case models (needed under `utoipa`).
    retained_models: IndexSet<&'a str>,
    /// First triggering export, HTTP operation, or WebSocket channel per schema.
    origins: BTreeMap<&'a str, String>,
    visiting: BTreeSet<&'a str>,
}

impl<'a> Plan<'a> {
    pub(crate) fn new(ir: &'a IrSpec) -> Self {
        Self {
            ir,
            tagged_adapters: HashSet::new(),
            shapes: BTreeMap::new(),
            declaration_order: Vec::new(),
            cases: IndexSet::new(),
            retained_models: IndexSet::new(),
            origins: BTreeMap::new(),
            visiting: BTreeSet::new(),
        }
    }

    pub(crate) fn with_tagged_adapters(mut self, adapters: HashSet<&'a str>) -> Self {
        self.tagged_adapters = adapters;
        self
    }

    /// Plan authored components, sharing completed dependencies. A failed root
    /// must not leave anonymous helpers, tag cases or model imports behind.
    pub(crate) fn discover_components(&mut self) -> Result<BTreeSet<&'a str>, ExportRejection> {
        let mut roots = BTreeSet::new();
        let mut failures = Vec::new();
        // A false schema has no inhabitants and hence no lowered model.
        for (name, wire) in &self.ir.wire_schemas {
            if matches!(wire, IrWireShape::Never) && !self.ir.schemas.contains_key(name) {
                let reason = Rejection::Never.at(name);
                tracing::warn!("Skipping unsupported MessagePack component {reason}");
                failures.push(reason);
            }
        }
        for (name, schema) in &self.ir.schemas {
            // Lowering can promote nested types during the component pass.
            // Only authored roots are present in the original wire inventory.
            if !schema.is_component || !self.ir.wire_schemas.contains_key(name) {
                continue;
            }
            let start = self.declaration_order.len();
            let cases = self.cases.len();
            let retained = self.retained_models.len();
            let origin = format!("MessagePack component {name:?}");
            match self.require_with_origin(name, &origin) {
                Ok(root) => {
                    roots.insert(root);
                }
                Err(reason) => {
                    for added in self.declaration_order.drain(start..) {
                        self.shapes.remove(added);
                        self.origins.remove(added);
                    }
                    self.cases.truncate(cases);
                    self.retained_models.truncate(retained);
                    tracing::warn!("Skipping unsupported MessagePack component {reason}");
                    if roots.is_empty() {
                        failures.push(reason);
                    }
                }
            }
        }
        if roots.is_empty() {
            return Err(ExportRejection::NoComponents(failures));
        }
        Ok(roots)
    }

    /// Add a named schema root while recording what triggered it.
    pub(crate) fn require_with_origin(
        &mut self,
        name: &str,
        origin: &str,
    ) -> Result<&'a str, Rejection> {
        self.visit(name, origin, None).map_err(|err| err.at(name))
    }

    /// Add an inline type root while recording what triggered it.
    pub(crate) fn require_type_with_origin(
        &mut self,
        ty: &'a IrTypeExpr,
        origin: &str,
    ) -> Result<Value<'a>, Rejection> {
        self.value(ty, origin, None)
    }

    pub(crate) fn shapes(&self) -> &BTreeMap<&'a str, Shape<'a>> {
        &self.shapes
    }

    /// For targets that evaluate model declarations and validators at import time.
    pub(crate) fn declarations(&self) -> impl Iterator<Item = (&'a str, &Shape<'a>)> {
        self.declaration_order
            .iter()
            .map(|&name| (name, &self.shapes[name]))
    }

    /// The first export, HTTP operation, or WebSocket channel that reached `name`.
    pub(crate) fn origin_of(&self, name: &str) -> Option<&str> {
        self.origins.get(name).map(String::as_str)
    }

    /// Whether a target must keep this schema to describe the planned shapes.
    /// `include_discriminator_models` should be true only when standalone case
    /// models are emitted (e.g. under `utoipa`).
    pub(crate) fn uses_schema(&self, name: &str, include_discriminator_models: bool) -> bool {
        self.shapes.contains_key(name)
            || self.cases.contains(name)
            || (include_discriminator_models && self.retained_models.contains(name))
    }

    /// Whether any planned schema is an integer enum.
    pub(crate) fn has_integer_enum(&self) -> bool {
        self.shapes
            .values()
            .any(|shape| matches!(shape, Shape::IntegerEnum(_)))
    }

    /// Validate that a tagged union's internal discriminator property is string-typed
    /// (so standalone MessagePack crates never introduce an untyped `serde_json::Value` model).
    fn validate_discriminator_type(
        &mut self,
        ty: &'a IrTypeExpr,
        tag: &str,
    ) -> Result<(), Rejection> {
        self.validate_discriminator_type_inner(ty, tag, &mut BTreeSet::new())
    }

    fn validate_discriminator_type_inner(
        &mut self,
        ty: &'a IrTypeExpr,
        tag: &str,
        seen: &mut BTreeSet<&'a str>,
    ) -> Result<(), Rejection> {
        match ty {
            IrTypeExpr::Primitive(
                IrPrimitive::String
                | IrPrimitive::Date
                | IrPrimitive::DateTime
                | IrPrimitive::Uuid
                | IrPrimitive::StringWithFormat(_),
            ) => Ok(()),
            IrTypeExpr::StringLiteral(value) if value == tag => Ok(()),
            IrTypeExpr::StringEnum(values) if values.iter().any(|value| value == tag) => Ok(()),
            IrTypeExpr::StringLiteral(_) | IrTypeExpr::StringEnum(_) => {
                Err(Rejection::TagConflict(tag.into()))
            }
            IrTypeExpr::Named(name) => {
                let (key, schema) = self
                    .ir
                    .schemas
                    .get_key_value(name)
                    .ok_or_else(|| Rejection::Unresolved(name.clone()))?;
                if !seen.insert(key.as_str()) {
                    return Err(Rejection::Recursive(key.clone()));
                }
                if self
                    .ir
                    .wire_schemas
                    .get(key)
                    .is_some_and(|s| !permits_tag(s, tag))
                {
                    return Err(Rejection::TagConflict(tag.into()).at(key));
                }
                match &schema.kind {
                    IrSchemaKind::Enum(en) => match en.value_type {
                        IrEnumValueType::String => {
                            if !en
                                .values
                                .iter()
                                .any(|entry| entry.value.as_str() == Some(tag))
                            {
                                return Err(Rejection::TagConflict(tag.into()).at(key));
                            }
                            self.retained_models.insert(key);
                            Ok(())
                        }
                        IrEnumValueType::Integer
                        | IrEnumValueType::Number
                        | IrEnumValueType::Mixed => Err(Rejection::NonStringTagSchema(key.clone())),
                    },
                    IrSchemaKind::Alias(inner) => {
                        self.retained_models.insert(key);
                        self.validate_discriminator_type_inner(inner, tag, seen)
                    }
                    IrSchemaKind::Object(_)
                    | IrSchemaKind::Union(_)
                    | IrSchemaKind::TaggedUnion(_)
                    | IrSchemaKind::Intersection(_) => {
                        Err(Rejection::NonStringTagSchema(key.clone()))
                    }
                }
            }
            IrTypeExpr::Primitive(
                IrPrimitive::Integer
                | IrPrimitive::IntegerWithFormat(_)
                | IrPrimitive::Number
                | IrPrimitive::NumberWithFormat(_)
                | IrPrimitive::Boolean
                | IrPrimitive::Binary,
            )
            | IrTypeExpr::Array(_)
            | IrTypeExpr::Map(_)
            | IrTypeExpr::Nullable(_)
            | IrTypeExpr::Union(_)
            | IrTypeExpr::Any
            | IrTypeExpr::ScalarEnum { .. } => Err(Rejection::NonStringTag),
        }
    }

    fn visit(
        &mut self,
        name: &str,
        origin: &str,
        inline: Option<&'a IrWireShape>,
    ) -> Result<&'a str, Rejection> {
        let (key, schema) = self
            .ir
            .schemas
            .get_key_value(name)
            .ok_or_else(|| Rejection::Unresolved(name.into()))?;
        if self.shapes.contains_key(key.as_str()) {
            return Ok(key);
        }
        if !self.visiting.insert(key) {
            return Err(Rejection::Recursive(key.clone()));
        }
        // Lowering promotes inline types into the model graph, not the wire
        // inventory. Follow the original property/item down to those types.
        let wire = self.ir.wire_schemas.get(name).or(inline);
        let result = match &schema.kind {
            IrSchemaKind::Alias(value) => self.value(value, origin, wire).map(Shape::Alias),
            IrSchemaKind::Object(object) => {
                self.record(object, None, origin, wire).map(Shape::Record)
            }
            IrSchemaKind::Enum(en) => {
                if en.values.is_empty() {
                    Err(Rejection::EmptyEnum)
                } else if wire.is_some_and(|shape| !permits_literals(shape, Some(en))) {
                    Err(Rejection::ConflictingEnum)
                } else {
                    match en.value_type {
                        IrEnumValueType::String => en
                            .values
                            .iter()
                            .map(|value| value.value.as_str().ok_or(Rejection::NonStringEnumValue))
                            .collect::<Result<_, _>>()
                            .map(Shape::StringEnum),
                        IrEnumValueType::Integer => {
                            let kind = IntegerKind::from_format(en.format.as_deref());
                            en.values
                                .iter()
                                .map(|entry| kind.enum_value(&entry.value))
                                .collect::<Result<_, _>>()
                                .map(Shape::IntegerEnum)
                        }
                        IrEnumValueType::Number | IrEnumValueType::Mixed => {
                            Err(Rejection::UnsupportedEnum)
                        }
                    }
                }
            }
            IrSchemaKind::TaggedUnion(_) if self.tagged_adapters.contains(key.as_str()) => {
                Err(Rejection::TaggedAdapter)
            }
            IrSchemaKind::TaggedUnion(union) => self.tagged(wire, union, origin),
            IrSchemaKind::Union(_) | IrSchemaKind::Intersection(_) => {
                Err(Rejection::UnsupportedSchema)
            }
        };
        self.visiting.remove(key.as_str());
        self.shapes.insert(key, result?);
        self.origins.insert(key, origin.to_owned());
        self.declaration_order.push(key);
        Ok(key)
    }

    fn record(
        &mut self,
        object: &'a IrObject,
        discriminator: Option<&str>,
        origin: &str,
        wire: Option<&'a IrWireShape>,
    ) -> Result<Record<'a>, Rejection> {
        if wire.is_some_and(|shape| !permits_literals(shape, None)) {
            return Err(Rejection::InlineLiteral);
        }
        let fields = self.fields(object, discriminator, origin, wire)?;
        let additional = object
            .additional_properties
            .as_ref()
            .map(|value| {
                self.value(value, origin, additional_shape(wire))
                    .map_err(|err| err.at("additionalProperties"))
            })
            .transpose()?;
        let mut required_extra = Vec::new();
        if let Some(IrWireShape::Object(authored)) = wire {
            for key in &authored.required {
                // The discriminator can be supplied by the union itself.
                if Some(key.as_str()) != discriminator && !object.properties.contains_key(key) {
                    if additional.is_none() {
                        return Err(Rejection::UntypedKey(key.clone()));
                    }
                    required_extra.push(key.as_str());
                }
            }
        }
        Ok(Record {
            fields,
            additional,
            required_extra,
        })
    }

    fn fields(
        &mut self,
        object: &'a IrObject,
        skip: Option<&str>,
        origin: &str,
        authored: Option<&'a IrWireShape>,
    ) -> Result<Vec<Field<'a>>, Rejection> {
        object
            .properties
            .iter()
            .filter(|(wire, _)| Some(wire.as_str()) != skip)
            .map(|(wire, property)| {
                let nested = match authored {
                    Some(IrWireShape::Object(shape)) => shape.properties.get(wire),
                    _ => None,
                };
                let nested = if property.nullable {
                    nested
                        .map(nullable_inner)
                        .transpose()
                        .map_err(|err| err.at(wire))?
                } else {
                    nested
                };
                let value = self
                    .value(&property.type_expr, origin, nested)
                    .map_err(|err| err.at(wire))?;
                Ok(Field {
                    wire,
                    required: property.required,
                    value: if property.nullable {
                        Value::Nullable(Box::new(value))
                    } else {
                        value
                    },
                })
            })
            .collect()
    }

    fn tagged(
        &mut self,
        authored: Option<&'a IrWireShape>,
        union: &'a IrTaggedUnion,
        origin: &str,
    ) -> Result<Shape<'a>, Rejection> {
        // Both an OpenAPI discriminator and a required single-value tag property
        // in every case (the shape utoipa emits for `#[serde(tag)]`) qualify.
        if !matches!(union.tagging, TaggingStyle::Internal) {
            return Err(Rejection::ExternalTag);
        }
        if union.variants.is_empty() {
            return Err(Rejection::EmptyUnion);
        }
        // Explicit discriminator mappings have no inferred wire plan. In the
        // authored shape, constraints adjacent to the alternatives form AllOf.
        let plain = |shape: &IrWireShape| {
            matches!(
                shape,
                IrWireShape::Any | IrWireShape::Kind(IrJsonKind::Object)
            )
        };
        let field = union.discriminator_field.as_str();
        let has_siblings = match (&union.inferred_wire, authored) {
            (Some(wire), _) => !plain(&wire.common),
            (None, Some(IrWireShape::AllOf(parts))) => parts.iter().any(|part| {
                // An explicit discriminator selects the oneOf. An outer object
                // may repeat that required string tag, but add no other rules.
                if let IrWireShape::Object(record) = part {
                    return !matches!(*record.additional_properties, IrWireShape::Any)
                        || record.required.iter().any(|key| key != field)
                        || record.properties.iter().any(|(key, shape)| {
                            key != field
                                || !matches!(
                                    shape,
                                    IrWireShape::Any | IrWireShape::Kind(IrJsonKind::String)
                                )
                        });
                }
                !plain(part) && !matches!(part, IrWireShape::OneOf(_))
            }),
            _ => false,
        };
        if has_siblings {
            return Err(Rejection::UnionConstraints);
        }
        let mut tags = BTreeSet::new();
        let cases = union
            .variants
            .iter()
            .enumerate()
            .map(|(index, case)| {
                let inline = union
                    .inferred_wire
                    .as_ref()
                    .and_then(|wire| wire.branches.get(index));
                self.plan_tagged_case(field, case, inline, &mut tags, origin)
            })
            .collect::<Result<_, _>>()?;
        Ok(Shape::Tagged { field, cases })
    }

    fn plan_tagged_case(
        &mut self,
        field: &'a str,
        case: &'a crate::ir::types::IrTaggedVariant,
        inline: Option<&'a IrWireShape>,
        tags: &mut BTreeSet<&'a str>,
        origin: &str,
    ) -> Result<TaggedCase<'a>, Rejection> {
        let tag = case.discriminator_value.as_str();
        let context = |err: Rejection| err.at(format!("{field}={tag:?}"));
        if !case.discriminator_values.is_empty()
            || case.discriminator_optional
            || case.additional_properties.is_some()
            || !tags.insert(tag)
        {
            return Err(context(Rejection::AmbiguousTag));
        }
        let IrTypeExpr::Named(name) = &case.content_type else {
            return Err(context(Rejection::UnnamedCase));
        };
        let Some((name, IrSchemaKind::Object(object))) = self
            .ir
            .schemas
            .get_key_value(name)
            .map(|(name, schema)| (name, &schema.kind))
        else {
            return Err(context(Rejection::NonObjectCase.at(name)));
        };
        self.cases.insert(name);
        let case_wire = self.ir.wire_schemas.get(name).or(inline);
        if let Some(IrWireShape::Object(record)) = case_wire
            && let Some(constraint) = record.properties.get(field)
            && !permits_tag(constraint, tag)
        {
            return Err(context(
                Rejection::TagConflict(tag.into()).at(field).at(name),
            ));
        }
        if let Some(tag_prop) = object.properties.get(field) {
            if tag_prop.nullable {
                return Err(context(Rejection::NullableTag.at(field).at(name)));
            }
            self.validate_discriminator_type(&tag_prop.type_expr, tag)
                .map_err(|err| context(err.at(field).at(name)))?;
        }
        if object.additional_properties.is_some() {
            return Err(context(Rejection::OpenCase.at(name)));
        }
        let record = self
            .record(object, Some(field), origin, case_wire)
            .map_err(|err| context(err.at(name)))?;
        Ok(TaggedCase {
            tag,
            schema: name,
            fields: record.fields,
        })
    }

    fn value(
        &mut self,
        ty: &'a IrTypeExpr,
        origin: &str,
        wire: Option<&'a IrWireShape>,
    ) -> Result<Value<'a>, Rejection> {
        if !matches!(ty, IrTypeExpr::Named(_))
            && wire.is_some_and(|shape| !permits_literals(shape, None))
        {
            return Err(Rejection::InlineLiteral);
        }
        match ty {
            IrTypeExpr::Primitive(primitive) => Ok(match primitive {
                IrPrimitive::Integer => Value::Integer(IntegerKind::Int64),
                IrPrimitive::IntegerWithFormat(format) => {
                    Value::Integer(IntegerKind::from_format(Some(format)))
                }
                IrPrimitive::NumberWithFormat(format) if format == "float" => {
                    Value::Number(FloatKind::Float32)
                }
                IrPrimitive::Number | IrPrimitive::NumberWithFormat(_) => {
                    Value::Number(FloatKind::Float64)
                }
                IrPrimitive::Boolean => Value::Boolean,
                IrPrimitive::Binary => Value::Binary,
                IrPrimitive::String
                | IrPrimitive::Date
                | IrPrimitive::DateTime
                | IrPrimitive::Uuid
                | IrPrimitive::StringWithFormat(_) => Value::String,
            }),
            IrTypeExpr::Array(inner) => self
                .value(
                    inner,
                    origin,
                    match wire {
                        Some(IrWireShape::Array(item)) => Some(item.as_ref()),
                        _ => None,
                    },
                )
                .map(|value| Value::Array(Box::new(value)))
                .map_err(|err| err.at("items")),
            IrTypeExpr::Map(inner) => self
                .value(inner, origin, additional_shape(wire))
                .map(|value| {
                    let required = match wire {
                        Some(IrWireShape::Object(object)) => {
                            object.required.iter().map(String::as_str).collect()
                        }
                        _ => Vec::new(),
                    };
                    Value::Map(Box::new(value), required)
                })
                .map_err(|err| err.at("additionalProperties")),
            IrTypeExpr::Nullable(inner) => self
                .value(inner, origin, wire.map(nullable_inner).transpose()?)
                .map(|value| Value::Nullable(Box::new(value))),
            IrTypeExpr::Named(name) => self
                .visit(name, origin, wire)
                .map(Value::Named)
                .map_err(|err| err.at(name)),
            IrTypeExpr::ScalarEnum { .. }
            | IrTypeExpr::StringLiteral(_)
            | IrTypeExpr::StringEnum(_) => Err(Rejection::InlineLiteral),
            IrTypeExpr::Union(_) | IrTypeExpr::Any => Err(Rejection::UnsupportedType),
        }
    }
}

fn additional_shape(wire: Option<&IrWireShape>) -> Option<&IrWireShape> {
    match wire {
        Some(IrWireShape::Object(object)) => Some(&object.additional_properties),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::types::{IrEnum, IrInfo, IrSchema, IrTaggedUnion};

    fn spec_with_schema(name: &str, kind: IrSchemaKind) -> IrSpec {
        let mut schemas = indexmap::IndexMap::new();
        schemas.insert(
            name.to_owned(),
            IrSchema {
                name: name.to_owned(),
                description: None,
                deprecated: false,
                is_component: true,
                kind,
            },
        );
        IrSpec {
            info: IrInfo {
                title: "Test".into(),
                version: "1.0.0".into(),
                description: None,
                terms_of_service: None,
                contact: None,
                license: None,
            },
            servers: Vec::new(),
            schemas,
            wire_schemas: Default::default(),
            operations: Vec::new(),
            security_schemes: indexmap::IndexMap::new(),
            security: Vec::new(),
        }
    }

    #[test]
    fn discovery_isolates_failed_dependencies_and_keeps_reused_components() {
        use crate::ir::lower::lower;
        use crate::parser::parse_content_yaml;

        let source = r#"openapi: 3.1.0
info: {title: Discovery, version: '1'}
paths: {}
components:
  schemas:
    Broken:
      type: object
      properties:
        first: {$ref: '#/components/schemas/Private'}
        second: {$ref: '#/components/schemas/Shared'}
        third: {}
    Good:
      type: object
      properties:
        item: {$ref: '#/components/schemas/Shared'}
    Private: {type: string}
    Shared: {type: integer}
"#;
        let mut ir = lower(parse_content_yaml(source).unwrap()).unwrap();
        // Simulate a helper introduced by lowering rather than a named component.
        ir.schemas["Private"].is_component = false;
        let mut plan = Plan::new(&ir);
        let roots = plan.discover_components().unwrap();
        assert_eq!(roots, BTreeSet::from(["Good", "Shared"]));
        assert_eq!(
            plan.declarations()
                .map(|(name, _)| name)
                .collect::<Vec<_>>(),
            ["Shared", "Good"]
        );
        assert!(!plan.uses_schema("Private", true));
        assert!(plan.origin_of("Private").is_none());
        assert!(!plan.origin_of("Shared").unwrap().contains("Broken"));
    }

    #[test]
    fn rejects_empty_ir_enum_and_empty_ir_tagged_union() {
        let empty_enum = spec_with_schema(
            "EmptyEnum",
            IrSchemaKind::Enum(IrEnum {
                value_type: IrEnumValueType::String,
                format: None,
                values: Vec::new(),
            }),
        );
        let mut plan = Plan::new(&empty_enum);
        let err = plan.require_with_origin("EmptyEnum", "test").unwrap_err();
        assert_eq!(err, Rejection::EmptyEnum.at("EmptyEnum"));

        let empty_tagged = spec_with_schema(
            "EmptyUnion",
            IrSchemaKind::TaggedUnion(IrTaggedUnion {
                discriminator_field: "kind".into(),
                tagging: TaggingStyle::Internal,
                variants: Vec::new(),
                inferred_wire: None,
            }),
        );
        let mut plan = Plan::new(&empty_tagged);
        let err = plan.require_with_origin("EmptyUnion", "test").unwrap_err();
        assert_eq!(err, Rejection::EmptyUnion.at("EmptyUnion"));
    }

    #[test]
    fn structured_suffix_check_handles_multibyte_utf8_without_panicking() {
        assert!(!is_messagepack_media_type("application/é1234567"));
        assert!(is_messagepack_media_type("application/é+msgpack"));
        assert!(is_json_media_type("application/é+json"));
        assert!(!is_json_media_type("application/é1234"));
    }
}
