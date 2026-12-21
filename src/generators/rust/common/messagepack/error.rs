//! MessagePack cases for the SDK error, including locations within a payload.

use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::sigil_quote;

use super::super::runtime::doc;

pub(in crate::generators::rust) fn variants() -> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(Rust {
        $C(doc("The input bytes could not be parsed as a valid MessagePack stream.")?)
        Decode(std::io::Error),
        $C(doc("The value could not be written as MessagePack bytes.")?)
        Encode(rmp::encode::ValueWriteError),
        $C(doc("Extra bytes remained after decoding one top-level MessagePack value.")?)
        TrailingBytes,
        $C(doc("Expected a MessagePack integer value.")?)
        ExpectedInteger,
        $C(doc("An integer fell outside the interoperable safe-integer or Rust target range.")?)
        IntegerOutOfRange,
        $C(doc("Expected a MessagePack numeric (float or integer) value.")?)
        ExpectedNumber,
        $C(doc("A `NaN` or infinite floating-point value is not interoperable.")?)
        NonFiniteNumber,
        $C(doc("Expected a MessagePack UTF-8 string value.")?)
        ExpectedString,
        $C(doc("A MessagePack string contained invalid UTF-8 bytes.")?)
        InvalidUtf8(std::str::Utf8Error),
        $C(doc("A MessagePack map key contained invalid UTF-8 bytes.")?)
        InvalidKeyUtf8(std::str::Utf8Error),
        $C(doc("Expected a MessagePack boolean value.")?)
        ExpectedBoolean,
        $C(doc("Expected a MessagePack binary (`bin`) value.")?)
        ExpectedBinary,
        $C(doc("Expected a MessagePack array value.")?)
        ExpectedArray,
        $C(doc("An array element at the zero-based index failed to encode or decode.")?)
        Element { index: usize, source: Box<Self> },
        $C(doc("Expected a MessagePack map value.")?)
        ExpectedMap,
        $C(doc("Expected a valid UTF-8 string map key.")?)
        ExpectedStringKey,
        $C(doc("A dictionary entry with the given wire key failed to encode or decode.")?)
        Entry { key: String, source: Box<Self> },
        $C(doc("A required record field was absent from the map.")?)
        MissingField(&'static str),
        $C(doc("An undeclared map key was rejected by strict unknown-field handling.")?)
        UnknownField(String),
        $C(doc("A map key appeared more than once, or collided with a declared field.")?)
        DuplicateField(String),
        $C(doc("A declared record field with the given wire name failed to encode or decode.")?)
        Field { name: &'static str, source: Box<Self> },
        $C(doc("An enum or tagged union discriminator did not match any known variant.")?)
        UnknownVariant(String),
    })
}

pub(in crate::generators::rust) fn display_arms() -> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(Rust {
        Self::Decode(error) => write!(f, "invalid MessagePack: {error}"),
        Self::Encode(error) => write!(f, "cannot encode MessagePack: {error}"),
        Self::TrailingBytes => f.write_str("trailing bytes after the MessagePack value"),
        Self::ExpectedInteger => f.write_str("expected a MessagePack integer"),
        Self::IntegerOutOfRange => f.write_str("integer is outside the interoperable range"),
        Self::ExpectedNumber => f.write_str("expected a MessagePack number"),
        Self::NonFiniteNumber => f.write_str("non-finite floating-point number is not interoperable"),
        Self::ExpectedString => f.write_str("expected a MessagePack string"),
        Self::InvalidUtf8(error) => write!(f, "invalid MessagePack string: {error}"),
        Self::InvalidKeyUtf8(error) => write!(f, "invalid MessagePack map key: {error}"),
        Self::ExpectedBoolean => f.write_str("expected a MessagePack boolean"),
        Self::ExpectedBinary => f.write_str("expected MessagePack bin"),
        Self::ExpectedArray => f.write_str("expected a MessagePack array"),
        Self::Element { index, source } => write!(f, "array element {index}: {source}"),
        Self::ExpectedMap => f.write_str("expected a MessagePack map"),
        Self::ExpectedStringKey => f.write_str("expected a valid string map key"),
        Self::Entry { key, source } => write!(f, "map entry {key:?}: {source}"),
        Self::MissingField(name) => write!(f, "missing required field {name:?}"),
        Self::UnknownField(name) => write!(f, "unknown field {name:?}"),
        Self::DuplicateField(name) => write!(f, "duplicate field {name:?}"),
        Self::Field { name, source } => write!(f, "field {name:?}: {source}"),
        Self::UnknownVariant(value) => write!(f, "unknown variant {value:?}"),
    })
}

pub(in crate::generators::rust) fn source_arms() -> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(Rust {
        Self::Decode(error) => Some(error),
        Self::Encode(error) => Some(error),
        Self::InvalidUtf8(error) | Self::InvalidKeyUtf8(error) => Some(error),
        Self::Field { source, .. }
        | Self::Element { source, .. }
        | Self::Entry { source, .. } => Some(source.as_ref()),
        Self::TrailingBytes
        | Self::ExpectedInteger
        | Self::IntegerOutOfRange
        | Self::ExpectedNumber
        | Self::NonFiniteNumber
        | Self::ExpectedString
        | Self::ExpectedBoolean
        | Self::ExpectedBinary
        | Self::ExpectedArray
        | Self::ExpectedMap
        | Self::ExpectedStringKey
        | Self::MissingField(_)
        | Self::UnknownField(_)
        | Self::DuplicateField(_)
        | Self::UnknownVariant(_) => None,
    })
}

pub(in crate::generators::rust) fn conversions() -> Result<CodeBlock, SigilStitchError> {
    // Only MessagePack-specific errors convert implicitly. An arbitrary I/O
    // error does not imply a failed MessagePack decode in a multi-transport SDK.
    sigil_quote!(Rust {
        impl From<rmp::encode::ValueWriteError> for Error {
            fn from(error: rmp::encode::ValueWriteError) -> Self {
                Self::Encode(error)
            }
        }
    })
}
