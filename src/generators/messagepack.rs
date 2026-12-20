//! Shared schema facts and validation for the bounded MessagePack profile.
//!
//! The plan only covers schemas reached from a MessagePack root (a standalone export,
//! an HTTP body, or a WebSocket message). Unrelated schemas are never rejected
//! for being outside the profile. Target generators decide how each shape maps
//! to their public types.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::types::{
    IrEnumValueType, IrObject, IrOperation, IrPrimitive, IrSchemaKind, IrSpec, IrTaggedUnion,
    IrTypeExpr, TaggingStyle,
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

/// Mirror `emit_api::pick_response_content` so non-negotiated statuses only
/// advertise the one media type their generated decoder actually handles.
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
    negotiated: Option<Vec<(String, Representation<'a>)>>,
    advertised_media_types: Vec<String>,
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
        let advertised_media_types = representations
            .iter()
            .map(|(base, _)| base.clone())
            .collect();
        return Ok(PlannedResponse {
            negotiated: Some(representations),
            advertised_media_types,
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
        let advertised_media_types = representations
            .iter()
            .map(|(base, _)| base.clone())
            .collect();
        return Ok(PlannedResponse {
            negotiated: Some(representations),
            advertised_media_types,
            has_format_choice: false,
        });
    }

    Ok(PlannedResponse {
        negotiated: None,
        advertised_media_types: primary_fallback_media_type(&response.content)
            .into_iter()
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
        let push_unique = |target: &mut Vec<String>, media_types: Vec<String>| {
            for base in media_types {
                if !target.contains(&base) {
                    target.push(base);
                }
            }
        };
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
            if is_success_status(&response.status) {
                success_has_choice |= status_plan.has_format_choice;
                push_unique(&mut success_media_types, status_plan.advertised_media_types);
            } else if response.status.eq_ignore_ascii_case("default") {
                default_has_choice |= status_plan.has_format_choice;
                push_unique(&mut default_media_types, status_plan.advertised_media_types);
            } else {
                error_has_choice |= status_plan.has_format_choice;
                push_unique(&mut error_media_types, status_plan.advertised_media_types);
            }
            if let Some(representations) = status_plan.negotiated {
                responses.insert(response.status.as_str(), representations);
            }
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

pub(crate) enum Value<'a> {
    Integer,
    Number,
    String,
    Boolean,
    Binary,
    Named(&'a str),
    Array(Box<Self>),
    /// A typed dictionary with string keys.
    Map(Box<Self>),
    Nullable(Box<Self>),
}

pub(crate) struct Plan<'a> {
    ir: &'a IrSpec,
    shapes: BTreeMap<&'a str, Shape<'a>>,
    /// Tagged case schemas whose fields are inlined into a union shape.
    cases: BTreeSet<&'a str>,
    /// Additional component schemas referenced only by skipped discriminator
    /// properties on standalone tagged case models (needed under `utoipa`).
    retained_models: BTreeSet<&'a str>,
    /// First triggering export, HTTP operation, or WebSocket channel per schema.
    origins: BTreeMap<&'a str, String>,
    visiting: BTreeSet<&'a str>,
}

impl<'a> Plan<'a> {
    pub(crate) fn new(ir: &'a IrSpec) -> Self {
        Self {
            ir,
            shapes: BTreeMap::new(),
            cases: BTreeSet::new(),
            retained_models: BTreeSet::new(),
            origins: BTreeMap::new(),
            visiting: BTreeSet::new(),
        }
    }

    /// Add a named schema root while recording what triggered it.
    pub(crate) fn require_with_origin(
        &mut self,
        name: &str,
        origin: &str,
    ) -> Result<&'a str, String> {
        self.visit(name, origin)
            .map_err(|err| format!("{name}: {err}"))
    }

    /// Add an inline type root while recording what triggered it.
    pub(crate) fn require_type_with_origin(
        &mut self,
        ty: &'a IrTypeExpr,
        origin: &str,
    ) -> Result<Value<'a>, String> {
        self.value(ty, origin)
    }

    pub(crate) fn shapes(&self) -> &BTreeMap<&'a str, Shape<'a>> {
        &self.shapes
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
    fn validate_discriminator_type(&mut self, ty: &'a IrTypeExpr) -> Result<(), String> {
        self.validate_discriminator_type_inner(ty, &mut BTreeSet::new())
    }

    fn validate_discriminator_type_inner(
        &mut self,
        ty: &'a IrTypeExpr,
        seen: &mut BTreeSet<&'a str>,
    ) -> Result<(), String> {
        match ty {
            IrTypeExpr::Primitive(
                IrPrimitive::String
                | IrPrimitive::Date
                | IrPrimitive::DateTime
                | IrPrimitive::Uuid
                | IrPrimitive::StringWithFormat(_),
            )
            | IrTypeExpr::StringLiteral(_)
            | IrTypeExpr::StringEnum(_) => Ok(()),
            IrTypeExpr::Named(name) => {
                let (key, schema) = self
                    .ir
                    .schemas
                    .get_key_value(name)
                    .ok_or_else(|| format!("unresolved discriminator schema {name:?}"))?;
                if !seen.insert(key.as_str()) {
                    return Err(format!(
                        "recursive discriminator reference to {key:?} is not supported"
                    ));
                }
                match &schema.kind {
                    IrSchemaKind::Enum(en) => match en.value_type {
                        IrEnumValueType::String => {
                            self.retained_models.insert(key);
                            Ok(())
                        }
                        IrEnumValueType::Integer
                        | IrEnumValueType::Number
                        | IrEnumValueType::Mixed => Err(format!(
                            "discriminator schema {key:?} must be a string or string enum"
                        )),
                    },
                    IrSchemaKind::Alias(inner) => {
                        self.retained_models.insert(key);
                        self.validate_discriminator_type_inner(inner, seen)
                    }
                    IrSchemaKind::Object(_)
                    | IrSchemaKind::Union(_)
                    | IrSchemaKind::TaggedUnion(_)
                    | IrSchemaKind::Intersection(_) => Err(format!(
                        "discriminator schema {key:?} must be a string or string enum"
                    )),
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
            | IrTypeExpr::ScalarEnum { .. } => {
                Err("internal discriminator property must be a non-null string".into())
            }
        }
    }

    fn visit(&mut self, name: &str, origin: &str) -> Result<&'a str, String> {
        let (key, schema) = self
            .ir
            .schemas
            .get_key_value(name)
            .ok_or_else(|| format!("unresolved schema {name:?}"))?;
        if self.shapes.contains_key(key.as_str()) {
            return Ok(key);
        }
        if !self.visiting.insert(key) {
            return Err(format!("recursive reference to {key:?} is not supported"));
        }
        self.origins
            .entry(key.as_str())
            .or_insert_with(|| origin.to_owned());
        let result = match &schema.kind {
            IrSchemaKind::Alias(value) => self.value(value, origin).map(Shape::Alias),
            IrSchemaKind::Object(object) => self.record(object, origin).map(Shape::Record),
            IrSchemaKind::Enum(en) => {
                if en.values.is_empty() {
                    Err("enum has no values".into())
                } else {
                    match en.value_type {
                        IrEnumValueType::String => en
                            .values
                            .iter()
                            .map(|value| value.value.as_str().ok_or("enum value is not a string"))
                            .collect::<Result<_, _>>()
                            .map(Shape::StringEnum)
                            .map_err(str::to_owned),
                        IrEnumValueType::Integer => en
                            .values
                            .iter()
                            .map(|value| {
                                value
                                    .value
                                    .as_i64()
                                    .filter(|value| value.unsigned_abs() <= MAX_SAFE_INTEGER as u64)
                                    .ok_or("enum value is outside the interoperable integer range")
                            })
                            .collect::<Result<_, _>>()
                            .map(Shape::IntegerEnum)
                            .map_err(str::to_owned),
                        IrEnumValueType::Number | IrEnumValueType::Mixed => Err(
                            "only string and integer enums are in the MessagePack profile".into(),
                        ),
                    }
                }
            }
            IrSchemaKind::TaggedUnion(union) => self.tagged(union, origin),
            IrSchemaKind::Union(_) | IrSchemaKind::Intersection(_) => {
                Err("schema kind is outside the current MessagePack profile".into())
            }
        };
        self.visiting.remove(key.as_str());
        self.shapes.insert(key, result?);
        Ok(key)
    }

    fn record(&mut self, object: &'a IrObject, origin: &str) -> Result<Record<'a>, String> {
        let fields = self.fields(object, None, origin)?;
        let additional = object
            .additional_properties
            .as_ref()
            .map(|value| {
                self.value(value, origin)
                    .map_err(|err| format!("additionalProperties: {err}"))
            })
            .transpose()?;
        Ok(Record { fields, additional })
    }

    fn fields(
        &mut self,
        object: &'a IrObject,
        skip: Option<&str>,
        origin: &str,
    ) -> Result<Vec<Field<'a>>, String> {
        object
            .properties
            .iter()
            .filter(|(wire, _)| Some(wire.as_str()) != skip)
            .map(|(wire, property)| {
                let value = self
                    .value(&property.type_expr, origin)
                    .map_err(|err| format!("{wire}: {err}"))?;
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

    fn tagged(&mut self, union: &'a IrTaggedUnion, origin: &str) -> Result<Shape<'a>, String> {
        // Both an OpenAPI discriminator and a required single-value tag property
        // in every case (the shape utoipa emits for `#[serde(tag)]`) qualify.
        if !matches!(union.tagging, TaggingStyle::Internal) {
            return Err(
                "only discriminated unions with an internal tag are in the MessagePack profile"
                    .into(),
            );
        }
        if union.variants.is_empty() {
            return Err("tagged union has no variants".into());
        }
        let field = union.discriminator_field.as_str();
        let mut tags = BTreeSet::new();
        let cases = union
            .variants
            .iter()
            .map(|case| self.plan_tagged_case(field, case, &mut tags, origin))
            .collect::<Result<_, _>>()?;
        Ok(Shape::Tagged { field, cases })
    }

    fn plan_tagged_case(
        &mut self,
        field: &'a str,
        case: &'a crate::ir::types::IrTaggedVariant,
        tags: &mut BTreeSet<&'a str>,
        origin: &str,
    ) -> Result<TaggedCase<'a>, String> {
        let tag = case.discriminator_value.as_str();
        let context = |err: String| format!("{field}={tag:?}: {err}");
        if !case.discriminator_values.is_empty()
            || case.discriminator_optional
            || case.additional_properties.is_some()
            || !tags.insert(tag)
        {
            return Err(context(
                "the case needs exactly one required, unique tag value".into(),
            ));
        }
        let IrTypeExpr::Named(name) = &case.content_type else {
            return Err(context("the case is not a referenced object schema".into()));
        };
        let Some((name, IrSchemaKind::Object(object))) = self
            .ir
            .schemas
            .get_key_value(name)
            .map(|(name, schema)| (name, &schema.kind))
        else {
            return Err(context(format!("{name}: the case is not an object schema")));
        };
        self.cases.insert(name);
        if let Some(tag_prop) = object.properties.get(field) {
            if tag_prop.nullable {
                return Err(context(format!(
                    "{name}: {field}: internal discriminator property cannot be nullable"
                )));
            }
            self.validate_discriminator_type(&tag_prop.type_expr)
                .map_err(|err| context(format!("{name}: {field}: {err}")))?;
        }
        if object.additional_properties.is_some() {
            return Err(context(format!(
                "{name}: additionalProperties in a tagged case is not supported"
            )));
        }
        let fields = self
            .fields(object, Some(field), origin)
            .map_err(|err| context(format!("{name}: {err}")))?;
        Ok(TaggedCase {
            tag,
            schema: name,
            fields,
        })
    }

    fn value(&mut self, ty: &'a IrTypeExpr, origin: &str) -> Result<Value<'a>, String> {
        match ty {
            IrTypeExpr::Primitive(primitive) => Ok(match primitive {
                IrPrimitive::Integer | IrPrimitive::IntegerWithFormat(_) => Value::Integer,
                IrPrimitive::Number | IrPrimitive::NumberWithFormat(_) => Value::Number,
                IrPrimitive::Boolean => Value::Boolean,
                IrPrimitive::Binary => Value::Binary,
                IrPrimitive::String
                | IrPrimitive::Date
                | IrPrimitive::DateTime
                | IrPrimitive::Uuid
                | IrPrimitive::StringWithFormat(_) => Value::String,
            }),
            IrTypeExpr::Array(inner) => self
                .value(inner, origin)
                .map(|value| Value::Array(Box::new(value)))
                .map_err(|err| format!("items: {err}")),
            IrTypeExpr::Map(inner) => self
                .value(inner, origin)
                .map(|value| Value::Map(Box::new(value)))
                .map_err(|err| format!("additionalProperties: {err}")),
            IrTypeExpr::Nullable(inner) => self
                .value(inner, origin)
                .map(|value| Value::Nullable(Box::new(value))),
            IrTypeExpr::Named(name) => self
                .visit(name, origin)
                .map(Value::Named)
                .map_err(|err| format!("{name}: {err}")),
            IrTypeExpr::Union(_)
            | IrTypeExpr::Any
            | IrTypeExpr::ScalarEnum { .. }
            | IrTypeExpr::StringLiteral(_)
            | IrTypeExpr::StringEnum(_) => {
                Err("type is outside the current MessagePack profile".into())
            }
        }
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
    fn rejects_empty_ir_enum_and_empty_ir_tagged_union() {
        let empty_enum = spec_with_schema(
            "EmptyEnum",
            IrSchemaKind::Enum(IrEnum {
                value_type: IrEnumValueType::String,
                values: Vec::new(),
            }),
        );
        let mut plan = Plan::new(&empty_enum);
        let err = plan.require_with_origin("EmptyEnum", "test").unwrap_err();
        assert!(err.contains("enum has no values"), "{err}");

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
        assert!(err.contains("tagged union has no variants"), "{err}");
    }

    #[test]
    fn structured_suffix_check_handles_multibyte_utf8_without_panicking() {
        assert!(!is_messagepack_media_type("application/é1234567"));
        assert!(is_messagepack_media_type("application/é+msgpack"));
        assert!(is_json_media_type("application/é+json"));
        assert!(!is_json_media_type("application/é1234"));
    }
}
