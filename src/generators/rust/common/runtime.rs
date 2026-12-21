//! Shared model runtime, transport module layout, and one public error per SDK.

use heck::ToPascalCase;
use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::lang::rust::Rust;
use sigil_stitch::prelude::{CodeLang, TypeName, sigil_quote};
use sigil_stitch::spec::file_spec::FileSpec;
use sigil_stitch::spec::modifiers::{DeclarationContext, Visibility};

use super::config::{RustGeneratorConfig, RustMapType};
use super::emit_api::{HttpApi, HttpFormatMode};
use super::messagepack;
use super::model_serde::has_utoipa_derive;
use super::project_files::{CrateLayout, with_header};
use super::transport::TransportPlan;
use super::{RustBackend, websocket};
use crate::codegen::traits::file_writer::FileInfo;
use crate::generators::request_inputs::RequestInputPlan;
use crate::generators::{ArtifactKind, GeneratorError};

impl RustMapType {
    /// The streaming JSON and MessagePack readers share the same allocation
    /// policy. Only hash-based dictionaries can reserve a bounded size hint.
    pub(super) fn dictionary_runtime(self) -> &'static str {
        match self {
            Self::HashMap => include_str!("runtime/dictionary_hashmap.rs.txt"),
            Self::IndexMap => include_str!("runtime/dictionary_indexmap.rs.txt"),
            Self::BTreeMap => include_str!("runtime/dictionary_btreemap.rs.txt"),
        }
    }
}

// The quote macro treats Rust doc comments in fragments as attributes.
pub(super) fn doc(text: &str) -> Result<CodeBlock, SigilStitchError> {
    CodeBlock::of(&Rust::new().render_doc_comment(&[text]), ())
}

#[derive(Clone, Copy, Debug)]
pub(in crate::generators::rust) struct RuntimeOptions {
    pub(in crate::generators::rust) http: bool,
    pub(in crate::generators::rust) upload_file: bool,
    pub(in crate::generators::rust) websocket: bool,
}

impl RuntimeOptions {
    pub(in crate::generators::rust) fn for_crate(
        layout: CrateLayout,
        inputs: &RequestInputPlan,
    ) -> Self {
        Self {
            http: layout.http,
            upload_file: layout.http && inputs.has_uploads(),
            websocket: layout.websocket,
        }
    }
}

/// A per-type derive can opt into Utoipa without enabling it for the whole SDK.
fn uses_utoipa(config: &RustGeneratorConfig) -> bool {
    if config.utoipa.as_ref().is_some_and(|cfg| cfg.enabled) {
        return true;
    }
    let Some(extra) = &config.extra_derives else {
        return false;
    };
    [
        extra.structs.as_ref(),
        extra.enums.as_ref(),
        extra.unions.as_ref(),
        extra.response_structs.as_ref(),
    ]
    .into_iter()
    .flatten()
    .chain(extra.per_type.iter().flat_map(|types| types.values()))
    .any(|cfg| has_utoipa_derive(Some(cfg)))
}

/// The model runtime is independent of the client and its dependencies. Keep
/// the shared module index here so transport-free crates export the same types.
pub(super) fn append_shared_runtime(
    files: &mut Vec<FileInfo>,
    header: &str,
    layout: CrateLayout,
    inputs: &RequestInputPlan,
    config: &RustGeneratorConfig,
) -> Result<(), GeneratorError> {
    if !layout.has_runtime_module() {
        return Ok(());
    }
    let transport = layout.needs_runtime();
    let upload = RuntimeOptions::for_crate(layout, inputs).upload_file;
    let render = || -> Result<String, SigilStitchError> {
        let rust = Rust::new();
        let internal = rust
            .render_visibility(Visibility::PublicCrate, DeclarationContext::Member)
            .trim_end();
        FileSpec::builder("mod.rs")
            .add_code(sigil_quote!(Rust {
                $if(transport) {
                    pub mod auth;
                    pub mod client;
                }
                $if(upload) {
                    mod upload_file;
                    pub use upload_file::{multipart_header_value, UploadFile};
                }
                $if(layout.nullable) {
                    mod nullable;
                    pub use nullable::{Nullable, OptionalNullable};
                }
                $if(layout.deserialize_optional) {
                    $L(internal) fn deserialize_optional<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
                    where D: serde::Deserializer<'de>, T: serde::Deserialize<'de> {
                        T::deserialize(deserializer).map(Some)
                    }
                }
            })?)
            .build()?
            .render(100)
    };
    let body = render()
        .map_err(|source| GeneratorError::emission(ArtifactKind::Runtime, "mod.rs", source))?;
    files.push(FileInfo::runtime(
        "mod.rs".into(),
        with_header(header, &body),
    ));
    if layout.nullable {
        let mut content = with_header(header, include_str!("runtime/nullable.rs.txt"));
        if uses_utoipa(config) {
            content.push('\n');
            content.push_str(include_str!("runtime/nullable_utoipa.rs.txt"));
        }
        files.push(FileInfo::runtime("nullable.rs".into(), content));
    }
    Ok(())
}

/// Use the final Cargo package name (including `crate_name` overrides), not
/// a tag or backend name. Models live in their own namespace.
fn error_name(crate_name: &str) -> String {
    let mut name = crate_name.to_pascal_case();
    if !name.starts_with(char::is_alphabetic) {
        name.insert_str(0, "Sdk");
    }
    name.push_str("Error");
    name
}

pub(in crate::generators::rust) struct SdkError<'a> {
    pub(super) name: String,
    pub(super) api: Option<&'a HttpApi<'a>>,
    backend: RustBackend,
    layout: CrateLayout,
    http_json: bool,
    http_messagepack: bool,
}

impl<'a> SdkError<'a> {
    pub(in crate::generators::rust) fn new(
        crate_name: &str,
        backend: RustBackend,
        layout: CrateLayout,
        api: Option<&'a HttpApi<'a>>,
        plan: &TransportPlan<'_>,
    ) -> Self {
        Self {
            name: error_name(crate_name),
            api: api.filter(|api| api.has_operations()),
            backend,
            layout,
            http_json: layout.http && plan.http_format_mode() != HttpFormatMode::MessagePackOnly,
            http_messagepack: plan.has_http_messagepack(),
        }
    }

    pub(in crate::generators::rust) fn file(
        &self,
        header: &str,
    ) -> Result<FileInfo, GeneratorError> {
        let content = self.render().map_err(|source| {
            GeneratorError::emission(ArtifactKind::Runtime, &self.name, source)
        })?;
        Ok(FileInfo::project(
            "src/error.rs".into(),
            with_header(header, &content),
        ))
    }

    fn render(&self) -> Result<String, SigilStitchError> {
        let backend = self.backend;
        let http = self.layout.http;
        let operations = self.api.is_some();
        let mp = self.layout.messagepack;
        let ws = self.layout.websocket;
        let json = self.http_json || self.layout.websocket_json;
        let numbers = self.layout.pure_number_replay;
        let has_failures = http || ws || mp || numbers;
        let transport = http || (ws && backend != RustBackend::Ureq);
        let reqwest = transport && backend == RustBackend::Reqwest;
        let aioduct = transport && backend == RustBackend::Aioduct;
        let transport_type = TypeName::qualified(
            match backend {
                RustBackend::Aioduct => "aioduct",
                RustBackend::Reqwest => "reqwest",
                RustBackend::Ureq => "ureq",
            },
            "Error",
        );
        let name = self.name.as_str();
        let rust = Rust::new();
        let internal = rust
            .render_visibility(Visibility::PublicCrate, DeclarationContext::Member)
            .trim_end();
        let variants = sigil_quote!(Rust {
            $C(doc("Failures from this SDK's enabled operations and wire formats.")?)
            #[derive(Debug)]
            #[non_exhaustive]
            pub enum $N(name) {
                $if(operations) {
                    $C(doc("An unsuccessful HTTP response with its raw bytes and decoded payload.")?)
                    Http(Box<HttpFailure>),
                    $C(doc("A request or codec failure with the originating operation identifier.")?)
                    Operation { operation_id: &'static str, source: Box<Self> },
                }
                $if(transport) {
                    Transport($T(transport_type.clone())),
                }
                $if(aioduct) { Send(Box<aioduct::SendError>), }
                $if(reqwest) {
                    InvalidHeaderName(reqwest::header::InvalidHeaderName),
                    InvalidHeaderValue(reqwest::header::InvalidHeaderValue),
                }
                $if(json) {
                    Serialize(serde_json::Error),
                    Deserialize(serde_json::Error),
                }
                $if(self.http_json) {
                    Xml(serde_xml_rs::Error),
                    UnsupportedMultipartBody,
                    UnsupportedMultipartPart { name: &'static str, media_type: &'static str },
                    UnsupportedRequestMediaType(&'static str),
                }
                $if(self.http_messagepack) {
                    UnexpectedContentType(Option<String>),
                }
                $if(numbers) {
                    InvalidInteger(std::num::ParseIntError),
                    InvalidFloat(std::num::ParseFloatError),
                    NumberOutOfRange,
                }
                $if(mp) { $C(messagepack::error::variants()?) }
                $if(ws) { $C(websocket::error::variants(backend)?) }
            }
            $if(has_failures) { $L(internal) use self::$N(name) as Error; }
        })?;
        // Models alone have no fallible SDK methods. Keep the named type but
        // don't invent an error case or import an unused runtime alias.
        if !has_failures {
            let traits = sigil_quote!(Rust {
                impl std::fmt::Display for $N(name) {
                    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        match *self {}
                    }
                }
                impl std::error::Error for $N(name) {}
            })?;
            return FileSpec::builder("error.rs")
                .add_code(variants)
                .add_code(traits)
                .build()?
                .render(100);
        }
        let traits = sigil_quote!(Rust {
            impl std::fmt::Display for $N(name) {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    match self {
                        $if(operations) {
                            Self::Http(response) => write!(f, "operation {} failed with HTTP status {}", response.operation_id, response.status_code),
                            Self::Operation { operation_id, source } => write!(f, "operation {operation_id} failed: {source}"),
                        }
                        $if(transport) { Self::Transport(e) => write!(f, "transport error: {e}"), }
                        $if(aioduct) { Self::Send(e) => write!(f, "request failed: {e}"), }
                        $if(reqwest) {
                            Self::InvalidHeaderName(e) => write!(f, "invalid header name: {e}"),
                            Self::InvalidHeaderValue(e) => write!(f, "invalid header value: {e}"),
                        }
                        $if(json) {
                            Self::Serialize(e) => write!(f, "JSON serialization error: {e}"),
                            Self::Deserialize(e) => write!(f, "JSON deserialization error: {e}"),
                        }
                        $if(self.http_json) {
                            Self::Xml(e) => write!(f, "XML error: {e}"),
                            Self::UnsupportedMultipartBody => f.write_str("multipart/form-data request bodies must be object schemas"),
                            Self::UnsupportedMultipartPart { name, media_type } => write!(f, "unsupported content type {media_type} for multipart field {name:?}"),
                            Self::UnsupportedRequestMediaType(media) => write!(f, "unsupported request body media type: {media}"),
                        }
                        $if(self.http_messagepack) {
                            Self::UnexpectedContentType(Some(media)) => write!(f, "unexpected Content-Type: {media}"),
                            Self::UnexpectedContentType(None) => f.write_str("missing Content-Type"),
                        }
                        $if(numbers) {
                            Self::InvalidInteger(e) => write!(f, "invalid integer: {e}"),
                            Self::InvalidFloat(e) => write!(f, "invalid float: {e}"),
                            Self::NumberOutOfRange => f.write_str("number out of range"),
                        }
                        $if(mp) { $C(messagepack::error::display_arms()?) }
                        $if(ws) { $C(websocket::error::display_arms(backend)?) }
                    }
                }
            }
            impl std::error::Error for $N(name) {
                fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                    match self {
                        $if(operations) {
                            Self::Http(response) => match response.body() {
                                Ok(_) => None,
                                Err(error) => Some(error),
                            },
                            Self::Operation { source, .. } => Some(source.as_ref()),
                        }
                        $if(transport) { Self::Transport(e) => Some(e), }
                        $if(aioduct) { Self::Send(e) => Some(e.as_ref()), }
                        $if(reqwest) {
                            Self::InvalidHeaderName(e) => Some(e),
                            Self::InvalidHeaderValue(e) => Some(e),
                        }
                        $if(json) { Self::Serialize(e) | Self::Deserialize(e) => Some(e), }
                        $if(self.http_json) {
                            Self::Xml(e) => Some(e),
                            Self::UnsupportedMultipartBody | Self::UnsupportedMultipartPart { .. } | Self::UnsupportedRequestMediaType(_) => None,
                        }
                        $if(self.http_messagepack) { Self::UnexpectedContentType(_) => None, }
                        $if(numbers) {
                            Self::InvalidInteger(e) => Some(e),
                            Self::InvalidFloat(e) => Some(e),
                            Self::NumberOutOfRange => None,
                        }
                        $if(mp) { $C(messagepack::error::source_arms()?) }
                        $if(ws) { $C(websocket::error::source_arms(backend)?) }
                    }
                }
            }
        })?;
        let conversions = sigil_quote!(Rust {
            $if(transport) {
                impl From<$T(transport_type.clone())> for Error {
                    fn from(e: $T(transport_type.clone())) -> Self { Self::Transport(e) }
                }
            }
            $if(aioduct) {
                impl From<aioduct::SendError> for Error {
                    fn from(e: aioduct::SendError) -> Self { Self::Send(Box::new(e)) }
                }
            }
            $if(json) {
                impl From<serde_json::Error> for Error {
                    fn from(e: serde_json::Error) -> Self { Self::Deserialize(e) }
                }
            }
            $if(self.http_json) {
                impl From<serde_xml_rs::Error> for Error {
                    fn from(e: serde_xml_rs::Error) -> Self { Self::Xml(e) }
                }
            }
            $if(numbers) {
                impl From<std::num::ParseIntError> for Error {
                    fn from(e: std::num::ParseIntError) -> Self { Self::InvalidInteger(e) }
                }
                impl From<std::num::ParseFloatError> for Error {
                    fn from(e: std::num::ParseFloatError) -> Self { Self::InvalidFloat(e) }
                }
            }
            $if(mp) { $C(messagepack::error::conversions()?) }
        })?;
        let mut file = FileSpec::builder("error.rs")
            .add_code(variants)
            .add_code(traits)
            .add_code(conversions);
        if let Some(api) = self.api {
            file = file
                .add_code(api.error_body()?)
                .add_code(self.http_response()?);
        }
        file.build()?.render(100)
    }

    fn http_response(&self) -> Result<CodeBlock, SigilStitchError> {
        let headers = TypeName::qualified(
            match self.backend {
                RustBackend::Aioduct => "aioduct",
                RustBackend::Reqwest => "reqwest::header",
                RustBackend::Ureq => "ureq::http",
            },
            "HeaderMap",
        );
        let ureq = self.backend == RustBackend::Ureq;
        let aioduct = self.backend == RustBackend::Aioduct;
        let rust = Rust::new();
        let internal = rust
            .render_visibility(Visibility::PublicCrate, DeclarationContext::Member)
            .trim_end();
        sigil_quote!(Rust {
            $C(doc("Metadata and typed payload of an unsuccessful HTTP response.")?)
            #[derive(Debug)]
            pub struct HttpFailure {
                $L(internal) operation_id: &'static str,
                $L(internal) status_code: u16,
                $L(internal) headers: $T(headers.clone()),
                $L(internal) raw_body: Option<Vec<u8>>,
                $L(internal) body: Result<ErrorBody, Error>,
            }
            impl HttpFailure {
                pub fn operation_id(&self) -> &'static str { self.operation_id }
                pub fn status_code(&self) -> u16 { self.status_code }
                pub fn headers(&self) -> &$T(headers.clone()) { &self.headers }
                $C(doc("None if the body could not be read; an empty response is Some(&[]).")?)
                pub fn raw_body(&self) -> Option<&[u8]> { self.raw_body.as_deref() }
                $C(doc("A malformed body does not discard the HTTP metadata or original bytes.")?)
                pub fn body(&self) -> Result<&ErrorBody, &Error> { self.body.as_ref() }
                pub fn into_body(self) -> Result<ErrorBody, Error> { self.body }
            }
            impl Error {
                $L(internal) fn with_operation(self, operation_id: &'static str) -> Self {
                    match self {
                        Self::Http(_) | Self::Operation { .. } => self,
                        source => Self::Operation { operation_id, source: Box::new(source) },
                    }
                }
                pub fn operation_id(&self) -> Option<&'static str> {
                    match self {
                        Self::Http(response) => Some(response.operation_id()),
                        Self::Operation { operation_id, .. } => Some(*operation_id),
                        _ => None,
                    }
                }
                pub fn response(&self) -> Option<&HttpFailure> {
                    match self { Self::Http(response) => Some(response), _ => None }
                }
                pub fn status_code(&self) -> Option<u16> { self.response().map(HttpFailure::status_code) }
                pub fn headers(&self) -> Option<&$T(headers.clone())> { self.response().map(HttpFailure::headers) }
                pub fn raw_body(&self) -> Option<&[u8]> { self.response()?.raw_body() }
                pub fn body(&self) -> Option<Result<&ErrorBody, &Self>> { self.response().map(HttpFailure::body) }
                pub fn is_transport(&self) -> bool {
                    match self {
                        Self::Operation { source, .. } => source.is_transport(),
                        Self::Http(response) => response.body().is_err_and(Self::is_transport),
                        $if(aioduct) { Self::Send(_) => true, }
                        Self::Transport(_) => true,
                        _ => false,
                    }
                }
                pub fn is_timeout(&self) -> bool {
                    match self {
                        Self::Operation { source, .. } => source.is_timeout(),
                        Self::Http(response) => response.body().is_err_and(Self::is_timeout),
                        $if(aioduct) { Self::Send(e) => e.is_timeout(), }
                        $if(ureq) { Self::Transport(ureq::Error::Timeout(_)) => true, }
                        $else { Self::Transport(e) => e.is_timeout(), }
                        _ => false,
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::error_name;

    #[test]
    fn sdk_error_uses_the_final_package_name() {
        assert_eq!(error_name("petstore-api"), "PetstoreApiError");
        assert_eq!(error_name("payment_gateway"), "PaymentGatewayError");
        assert_eq!(error_name("order-service-v2"), "OrderServiceV2Error");
        assert_eq!(error_name("42-pets"), "Sdk42PetsError");
        assert_eq!(error_name("---"), "SdkError");
    }
}
