//! Schema types — the core of the IR's type system.

use indexmap::IndexMap;
use serde::Serialize;

use super::type_expr::{IrTypeExpr, IrValidation};

/// A named schema in the IR. Every schema has a name (its key in `IrSpec.schemas`),
/// optional metadata, and a classified kind.
#[derive(Debug, Clone, Serialize)]
pub struct IrSchema {
    pub name: String,
    pub description: Option<String>,
    pub deprecated: bool,
    pub kind: IrSchemaKind,
    /// Whether this schema originated from `components/schemas` (true) or was
    /// promoted from an inline definition in operations/responses (false).
    pub is_component: bool,
}

/// Pre-classified schema kind. The lowering pass determines this once;
/// generators match on it directly instead of re-interpreting raw spec fields.
#[derive(Debug, Clone, Serialize)]
pub enum IrSchemaKind {
    /// An object with named properties and optional additional properties.
    Object(IrObject),
    /// A typed enumeration.
    Enum(IrEnum),
    /// A discriminated union (oneOf with a discriminator field).
    TaggedUnion(IrTaggedUnion),
    /// An untagged union (oneOf/anyOf without a discriminator).
    Union(IrUnion),
    /// An intersection type (allOf).
    Intersection(IrIntersection),
    /// A type alias — wraps a single type expression.
    Alias(IrTypeExpr),
}

// ---------------------------------------------------------------------------
// Object
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct IrObject {
    pub properties: IndexMap<String, IrProperty>,
    pub additional_properties: Option<IrTypeExpr>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IrProperty {
    pub name: String,
    pub type_expr: IrTypeExpr,
    pub required: bool,
    pub nullable: bool,
    pub description: Option<String>,
    pub default_value: Option<serde_json::Value>,
    pub format: Option<String>,
    pub validation: Option<IrValidation>,
}

// ---------------------------------------------------------------------------
// Enum
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct IrEnum {
    pub value_type: IrEnumValueType,
    /// The authored scalar format, independent of the inferred enum value type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    pub values: Vec<IrEnumValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum IrEnumValueType {
    String,
    Integer,
    Number,
    /// Mixed types (e.g. string + integer).
    Mixed,
}

#[derive(Debug, Clone, Serialize)]
pub struct IrEnumValue {
    pub value: serde_json::Value,
    pub description: Option<String>,
}

// ---------------------------------------------------------------------------
// Tagged Union (discriminated)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct IrTaggedUnion {
    pub discriminator_field: String,
    pub tagging: TaggingStyle,
    pub variants: Vec<IrTaggedVariant>,
    /// Authored shapes for inferred branches; explicit mapping is separate.
    /// The branch index is the corresponding entry in `variants`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inferred_wire: Option<super::wire::IrUnionWire>,
}

#[derive(Debug, Clone, Serialize)]
pub enum TaggingStyle {
    /// Tag is a property inside the object itself (`allOf[$ref, { tag: enum }]`).
    Internal,
    /// Tag and content are separate fields.
    Adjacent { content_field: String },
    /// The key in a wrapping object determines the variant.
    External,
}

#[derive(Debug, Clone, Serialize)]
pub struct IrTaggedVariant {
    pub discriminator_value: String,
    /// Legal values for this variant's discriminator when it has more than one
    /// wire spelling. An empty vector keeps the historical single-value
    /// representation in `discriminator_value`.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub discriminator_values: Vec<String>,
    /// Whether the discriminator property may be absent for this variant.
    #[serde(default, skip_serializing_if = "is_false")]
    pub discriminator_optional: bool,
    pub content_type: IrTypeExpr,
    pub description: Option<String>,
    /// Additional values on an external wrapper, outside its variant key.
    /// Internal variants retain their dictionaries in `content_type` instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_properties: Option<IrTypeExpr>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

// ---------------------------------------------------------------------------
// Union (untagged)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct IrUnion {
    pub members: Vec<IrTypeExpr>,
    /// Whether the union also includes null (e.g., `anyOf: [string, number, null]`).
    pub nullable: bool,
    /// Authored alternatives before model promotion or removal of null members.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authored_wire: Option<super::wire::IrUnionWire>,
}

// ---------------------------------------------------------------------------
// Intersection (allOf)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct IrIntersection {
    pub members: Vec<IrTypeExpr>,
}
