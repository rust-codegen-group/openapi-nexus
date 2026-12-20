//! Hardcoded Rust runtime source files for ureq (synchronous), with optional
//! MessagePack and WebSocket extensions.

use sigil_stitch::error::SigilStitchError;
use sigil_stitch::lang::rust::Rust;
use sigil_stitch::prelude::sigil_quote;
use sigil_stitch::spec::annotation_spec::AnnotationSpec;
use sigil_stitch::spec::enum_variant_spec::EnumVariantSpec;
use sigil_stitch::spec::field_spec::FieldSpec;
use sigil_stitch::spec::file_spec::FileSpec;
use sigil_stitch::spec::fun_spec::FunSpec;
use sigil_stitch::spec::import_spec::ImportSpec;
use sigil_stitch::spec::modifiers::{DeclarationContext, TypeKind, Visibility};
use sigil_stitch::spec::parameter_spec::ParameterSpec;
use sigil_stitch::spec::type_spec::TypeSpec;
use sigil_stitch::type_name::TypeName;

use crate::codegen::traits::file_writer::FileInfo;
use crate::generators::rust::common::project_files::with_header;
use crate::generators::rust::common::runtime::{RuntimeOptions, render_api_call_error};
use crate::generators::{ArtifactKind, GeneratorError, type_application};

const CLIENT_RS: &str = include_str!("runtime/client.rs.txt");
const ERROR_RS: &str = include_str!("runtime/error.rs.txt");
const API_ERROR_RS: &str = include_str!("runtime/api_error.rs.txt");
const AUTH_RS: &str = include_str!("runtime/auth.rs.txt");
const MOD_RS: &str = include_str!("runtime/mod.rs.txt");
const UPLOAD_FILE_RS: &str = include_str!("runtime/upload_file.rs.txt");

/// Returns baseline HTTP runtime files ready to write.
pub fn runtime_files(
    header: &str,
    include_api_call_error: bool,
    include_upload_file: bool,
) -> Vec<FileInfo> {
    runtime_files_with(
        header,
        RuntimeOptions::baseline(include_api_call_error, include_upload_file),
    )
    .expect("baseline ureq runtime renders")
}

/// Returns runtime files ready to write, including optional MessagePack and WebSocket extensions.
pub(super) fn runtime_files_with(
    header: &str,
    options: RuntimeOptions,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let client_rs = if !options.http {
        render_websocket_only_client_rs().map_err(|source| {
            GeneratorError::emission(ArtifactKind::Runtime, "WebSocket client runtime", source)
        })?
    } else if options.websocket {
        let mut out = CLIENT_RS.to_string();
        out.push('\n');
        out.push_str(&render_websocket_client_helpers().map_err(|source| {
            GeneratorError::emission(ArtifactKind::Runtime, "WebSocket client helpers", source)
        })?);
        out
    } else {
        CLIENT_RS.to_string()
    };

    let mut files = vec![
        FileInfo::runtime("client.rs".to_string(), with_header(header, &client_rs)),
        FileInfo::runtime("auth.rs".to_string(), with_header(header, AUTH_RS)),
    ];

    let mut mod_rs = if options.http {
        let mut error_rs = if options.messagepack {
            render_messagepack_error_rs().map_err(|source| {
                GeneratorError::emission(ArtifactKind::Runtime, "MessagePack error runtime", source)
            })?
        } else {
            format!("{ERROR_RS}\n{API_ERROR_RS}")
        };
        if options.api_call_error {
            error_rs.push('\n');
            error_rs.push_str(
                &render_api_call_error(TypeName::qualified("ureq::http", "HeaderMap")).map_err(
                    |source| {
                        GeneratorError::emission(ArtifactKind::Runtime, "ApiCallError", source)
                    },
                )?,
            );
        }
        files.push(FileInfo::runtime(
            "error.rs".to_string(),
            with_header(header, &error_rs),
        ));
        MOD_RS.to_string()
    } else {
        "pub mod auth;\npub mod client;\n".to_string()
    };

    if options.upload_file {
        mod_rs.push_str(
            "mod upload_file;\npub use upload_file::{multipart_header_value, UploadFile};\n",
        );
        files.push(FileInfo::runtime(
            "upload_file.rs".to_string(),
            with_header(header, UPLOAD_FILE_RS),
        ));
    }
    files.push(FileInfo::runtime(
        "mod.rs".to_string(),
        with_header(header, &mod_rs),
    ));
    Ok(files)
}

fn websocket_url_method() -> Result<FunSpec, SigilStitchError> {
    FunSpec::builder("websocket_url")
        .doc("Map the client's base URL and channel path to `(ws_url, is_tls)`.")
        .visibility(Visibility::PublicCrate)
        .add_param(ParameterSpec::of("&self", TypeName::primitive("")))
        .add_param(ParameterSpec::of(
            "path",
            TypeName::reference(TypeName::primitive("str")),
        ))
        .returns(vec![TypeName::tuple(vec![
            TypeName::primitive("String"),
            TypeName::primitive("bool"),
        ])])
        .body(sigil_quote!(Rust {
            match (
                self.base_url.get(..8),
                self.base_url.get(..7),
                self.base_url.get(..6),
                self.base_url.get(..5),
            ) {
                (Some(prefix), _, _, _) if prefix.eq_ignore_ascii_case("https://") => {
                    (format!("wss://{}{}", &self.base_url[8..], path), true)
                }
                (_, Some(prefix), _, _) if prefix.eq_ignore_ascii_case("http://") => {
                    (format!("ws://{}{}", &self.base_url[7..], path), false)
                }
                (_, _, Some(prefix), _) if prefix.eq_ignore_ascii_case("wss://") => {
                    (format!("wss://{}{}", &self.base_url[6..], path), true)
                }
                (_, _, _, Some(prefix)) if prefix.eq_ignore_ascii_case("ws://") => {
                    (format!("ws://{}{}", &self.base_url[5..], path), false)
                }
                _ => (self.full_url(path), false),
            }
        })?)
        .build()
}

fn auth_headers_method() -> Result<FunSpec, SigilStitchError> {
    FunSpec::builder("auth_headers")
        .doc("Return authentication headers configured on this client.")
        .visibility(Visibility::PublicCrate)
        .add_param(ParameterSpec::of("&self", TypeName::primitive("")))
        .returns(vec![TypeName::array(TypeName::tuple(vec![
            TypeName::reference(TypeName::primitive("str")),
            TypeName::primitive("String"),
        ]))])
        .body(sigil_quote!(Rust {
            match &self.authenticator {
                Some(auth) => auth.auth_headers(),
                None => Vec::new(),
            }
        })?)
        .build()
}

fn render_websocket_client_helpers() -> Result<String, SigilStitchError> {
    let lang = Rust::new();
    let ws_url = websocket_url_method()?.emit(&lang, DeclarationContext::Member)?;
    let auth_headers = auth_headers_method()?.emit(&lang, DeclarationContext::Member)?;
    FileSpec::builder("client.rs")
        .add_code(sigil_quote!(Rust {
            impl Client {
                $C(ws_url)

                $C(auth_headers)
            }
        })?)
        .build()?
        .render(100)
}

fn render_websocket_only_client_rs() -> Result<String, SigilStitchError> {
    let new_method = FunSpec::builder("new")
        .doc("Create a new client with the given base URL.")
        .visibility(Visibility::Public)
        .add_param(ParameterSpec::of(
            "base_url",
            TypeName::reference(TypeName::primitive("str")),
        ))
        .returns(vec![TypeName::primitive("Self")])
        .body(sigil_quote!(Rust {
            Self {
                base_url: base_url.trim_end_matches('/').to_string(),
                authenticator: None,
            }
        })?)
        .build()?;
    let with_auth = FunSpec::builder("with_auth")
        .doc("Attach an authenticator to the client.")
        .visibility(Visibility::Public)
        .add_param(ParameterSpec::of("mut self", TypeName::primitive("")))
        .add_param(ParameterSpec::of(
            "auth",
            type_application(
                TypeName::primitive("Arc"),
                vec![TypeName::dyn_trait(vec![TypeName::primitive(
                    "Authenticator",
                )])],
            ),
        ))
        .returns(vec![TypeName::primitive("Self")])
        .body(sigil_quote!(Rust {
            self.authenticator = Some(auth);
            self
        })?)
        .build()?;
    let full_url = FunSpec::builder("full_url")
        .add_param(ParameterSpec::of("&self", TypeName::primitive("")))
        .add_param(ParameterSpec::of(
            "path",
            TypeName::reference(TypeName::primitive("str")),
        ))
        .returns(vec![TypeName::primitive("String")])
        .body(sigil_quote!(Rust {
            format!("{}{}", self.base_url, path)
        })?)
        .build()?;

    let client = TypeSpec::builder("Client", TypeKind::Struct)
        .doc("Synchronous client configuration for WebSocket channels.")
        .visibility(Visibility::Public)
        .add_field(FieldSpec::builder("base_url", TypeName::primitive("String")).build()?)
        .add_field(
            FieldSpec::builder(
                "authenticator",
                TypeName::optional(type_application(
                    TypeName::primitive("Arc"),
                    vec![TypeName::dyn_trait(vec![TypeName::primitive(
                        "Authenticator",
                    )])],
                )),
            )
            .build()?,
        )
        .add_method(new_method)
        .add_method(with_auth)
        .add_method(full_url)
        .add_method(websocket_url_method()?)
        .add_method(auth_headers_method()?)
        .build()?;

    FileSpec::builder("client.rs")
        .add_import(ImportSpec::named("std", "fmt"))
        .add_import(ImportSpec::named("std::sync", "Arc"))
        .add_import(ImportSpec::named("crate::runtime::auth", "Authenticator"))
        .add_type(client)
        .add_code(sigil_quote!(Rust {
            impl fmt::Debug for Client {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.debug_struct("Client")
                        .field("base_url", &self.base_url)
                        .finish()
                }
            }
        })?)
        .build()?
        .render(100)
}

fn render_messagepack_error_rs() -> Result<String, SigilStitchError> {
    let error_enum = TypeSpec::builder("Error", TypeKind::Enum)
        .doc("Error types for the generated SDK.")
        .visibility(Visibility::Public)
        .annotate(AnnotationSpec::new("derive").arg("Debug"))
        .add_variant(
            EnumVariantSpec::builder("Http")
                .doc("HTTP transport error.")
                .positional_payload(TypeName::qualified("ureq", "Error"))
                .build()?,
        )
        .add_variant(
            EnumVariantSpec::builder("Io")
                .doc("I/O error while reading response body.")
                .positional_payload(TypeName::qualified("std::io", "Error"))
                .build()?,
        )
        .add_variant(
            EnumVariantSpec::builder("Deserialize")
                .doc("JSON deserialization error.")
                .positional_payload(TypeName::qualified("serde_json", "Error"))
                .build()?,
        )
        .add_variant(
            EnumVariantSpec::builder("Xml")
                .doc("XML serialization error.")
                .positional_payload(TypeName::qualified("serde_xml_rs", "Error"))
                .build()?,
        )
        .add_variant(
            EnumVariantSpec::builder("MessagePack")
                .doc("MessagePack encoding or decoding error.")
                .positional_payload(TypeName::qualified("crate::messagepack", "Error"))
                .build()?,
        )
        .add_variant(
            EnumVariantSpec::builder("UnexpectedContentType")
                .doc("Response `Content-Type` does not match any representation declared for this status.")
                .positional_payload(TypeName::optional(TypeName::primitive("String")))
                .build()?,
        )
        .add_variant(
            EnumVariantSpec::builder("Unsupported")
                .doc("Unsupported generated operation.")
                .positional_payload(TypeName::reference_with_lifetime(
                    TypeName::primitive("str"),
                    "'static",
                ))
                .build()?,
        )
        .build()?;
    let mut rendered = FileSpec::builder("error.rs")
        .add_import(ImportSpec::named("std", "fmt"))
        .add_type(error_enum)
        .add_code(sigil_quote!(Rust {
            impl fmt::Display for Error {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    match self {
                        Error::Http(e) => write!(f, "HTTP error: {e}"),
                        Error::Io(e) => write!(f, "IO error: {e}"),
                        Error::Deserialize(e) => write!(f, "Deserialization error: {e}"),
                        Error::Xml(e) => write!(f, "XML serialization error: {e}"),
                        Error::MessagePack(e) => write!(f, "MessagePack error: {e}"),
                        Error::UnexpectedContentType(Some(media)) => {
                            write!(f, "Unexpected response Content-Type: {media}")
                        }
                        Error::UnexpectedContentType(None) => {
                            write!(f, "Missing response Content-Type")
                        }
                        Error::Unsupported(e) => write!(f, "Unsupported operation: {e}"),
                    }
                }
            }

            impl std::error::Error for Error {
                fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                    match self {
                        Error::Http(e) => Some(e),
                        Error::Io(e) => Some(e),
                        Error::Deserialize(e) => Some(e),
                        Error::Xml(e) => Some(e),
                        Error::MessagePack(e) => Some(e),
                        Error::UnexpectedContentType(_) | Error::Unsupported(_) => None,
                    }
                }
            }

            impl From<ureq::Error> for Error {
                fn from(e: ureq::Error) -> Self {
                    Error::Http(e)
                }
            }

            impl From<serde_json::Error> for Error {
                fn from(e: serde_json::Error) -> Self {
                    Error::Deserialize(e)
                }
            }

            impl From<serde_xml_rs::Error> for Error {
                fn from(e: serde_xml_rs::Error) -> Self {
                    Error::Xml(e)
                }
            }

            impl From<crate::messagepack::Error> for Error {
                fn from(e: crate::messagepack::Error) -> Self {
                    Error::MessagePack(e)
                }
            }
        })?)
        .build()?
        .render(100)?;
    rendered.push('\n');
    rendered.push_str(API_ERROR_RS);
    Ok(rendered)
}

#[cfg(test)]
mod tests {
    use super::{
        render_messagepack_error_rs, render_websocket_client_helpers,
        render_websocket_only_client_rs,
    };

    #[test]
    fn websocket_client_renders_clean_docs_and_visibility() {
        for rendered in [
            render_websocket_client_helpers().expect("helpers render"),
            render_websocket_only_client_rs().expect("ws-only client renders"),
        ] {
            assert!(
                rendered.contains("pub(crate) fn websocket_url(&self, path: &str)"),
                "{rendered}"
            );
            assert!(
                rendered.contains("pub(crate) fn auth_headers(&self)"),
                "{rendered}"
            );
            assert!(!rendered.contains("#[doc ="), "{rendered}");
            assert!(!rendered.contains("pub (crate)"), "{rendered}");
        }
    }

    #[test]
    fn messagepack_error_runtime_renders_variants_and_reuses_api_error() {
        let rendered = render_messagepack_error_rs().expect("messagepack error renders");
        assert!(
            rendered.contains("MessagePack(crate::messagepack::Error),"),
            "{rendered}"
        );
        assert!(
            rendered.contains("UnexpectedContentType(Option<String>),"),
            "{rendered}"
        );
        assert!(rendered.contains("pub struct ApiError<T>"), "{rendered}");
    }
}
