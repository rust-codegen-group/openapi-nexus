//! A rejected standalone root is a normal discovery outcome. Only the caller
//! knows whether this schema is optional or required by a transport.

use derive_more::Display;

use crate::generators::{ArtifactKind, GeneratorError};

/// Keep selection and name allocation typed until the generator trait boundary.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExportRejection {
    NonJsonHttp,
    WebSocketChannels,
    NoOutput,
    NoComponents(Vec<ProfileRejection>),
    PythonPackageShadow(String),
    InvalidPythonIdentifier(String),
    PythonCollision { schema: String, previous: String },
    TypeScriptCollision { schema: String, previous: String },
    RustCollision { origin: String, schema: String },
}

impl From<ExportRejection> for GeneratorError {
    fn from(rejection: ExportRejection) -> Self {
        use ArtifactKind::{Model, Project};
        use ExportRejection as Export;

        let config = |reason: &str| (Project, "transport configuration".into(), reason.to_owned());
        let (artifact, name, reason) = match rejection {
            Export::NonJsonHttp => config(
                "`[http].formats` must be [\"json\"] for this target; set `[messagepack].enabled = true` for standalone codecs",
            ),
            Export::WebSocketChannels => config(
                "`[websocket]` channels are not supported by standalone codec targets",
            ),
            Export::NoOutput => config(
                "disabling `[http]` requires `[messagepack].enabled = true` for this target",
            ),
            Export::NoComponents(failures) => {
                let details = if failures.is_empty() {
                    "components.schemas is empty".into()
                } else {
                    failures.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
                };
                (
                    Model,
                    "standalone MessagePack codecs".into(),
                    format!("no supported component schemas for MessagePack: {details}"),
                )
            }
            Export::PythonPackageShadow(package) => (
                Project, package,
                "Python package_name shadows a MessagePack dependency; choose a different package_name".into(),
            ),
            Export::InvalidPythonIdentifier(schema) => (
                Model, schema, "cannot form a Python MessagePack identifier".into(),
            ),
            Export::PythonCollision { schema, previous } => (
                Model, schema, format!("Python MessagePack name collides with {previous:?}"),
            ),
            Export::TypeScriptCollision { schema, previous } => (
                Model, schema, format!("MessagePack type name collides with {previous:?} in TypeScript"),
            ),
            Export::RustCollision { origin, schema } => (
                Model, origin, format!("duplicate Rust MessagePack function name for schema {schema:?}"),
            ),
        };
        Self::Invalid {
            artifact,
            name,
            reason,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Display)]
pub(crate) enum ProfileRejection {
    #[display("{segment}: {reason}")]
    At { segment: String, reason: Box<Self> },
    #[display("unresolved schema {_0:?}")]
    Unresolved(String),
    #[display("recursive reference to {_0:?} is not supported")]
    Recursive(String),
    #[display("boolean schema false rejects every value")]
    Never,
    #[display("enum has no values")]
    EmptyEnum,
    #[display("enum members conflict with an additional enum or const constraint")]
    ConflictingEnum,
    #[display("enum value is not a string")]
    NonStringEnumValue,
    #[display("enum value is outside the interoperable integer range")]
    UnsafeInteger,
    #[display("enum value {value} is outside the {format} range")]
    IntegerWidth { value: i64, format: &'static str },
    #[display("only string and integer enums are in the MessagePack profile")]
    UnsupportedEnum,
    #[display(
        "inline enum or literal is outside the current MessagePack profile; use a named component enum and $ref"
    )]
    InlineLiteral,
    #[display("type is outside the current MessagePack profile")]
    UnsupportedType,
    #[display("schema kind is outside the current MessagePack profile")]
    UnsupportedSchema,
    #[display("required key {_0:?} has no supported property type")]
    UntypedKey(String),
    #[display("the model uses a tagged wire adapter, which is outside the MessagePack profile")]
    TaggedAdapter,
    #[display(
        "union-level constraints require a tagged wire adapter, which is outside the MessagePack profile"
    )]
    UnionConstraints,
    #[display("only discriminated unions with an internal tag are in the MessagePack profile")]
    ExternalTag,
    #[display("tagged union has no variants")]
    EmptyUnion,
    #[display("the case needs exactly one required, unique tag value")]
    AmbiguousTag,
    #[display("the case is not a referenced object schema")]
    UnnamedCase,
    #[display("the case is not an object schema")]
    NonObjectCase,
    #[display("additionalProperties in a tagged case is not supported")]
    OpenCase,
    #[display("internal discriminator property cannot be nullable")]
    NullableTag,
    #[display("internal discriminator property must be a non-null string")]
    NonStringTag,
    #[display("discriminator does not allow {_0:?}")]
    TagConflict(String),
    #[display("discriminator schema {_0:?} must be a string or string enum")]
    NonStringTagSchema(String),
}

impl ProfileRejection {
    pub(super) fn at(self, segment: impl Into<String>) -> Self {
        Self::At {
            segment: segment.into(),
            reason: Box::new(self),
        }
    }
}
