//! Hardcoded Rust runtime source files for reqwest.
//!
//! The runtime provides a reqwest-based `Client`, `Error` enum, and `Auth`
//! trait, with optional MessagePack and WebSocket extensions.

use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::sigil_quote;
use sigil_stitch::spec::annotation_spec::AnnotationSpec;
use sigil_stitch::spec::enum_variant_spec::EnumVariantSpec;
use sigil_stitch::spec::field_spec::FieldSpec;
use sigil_stitch::spec::file_spec::FileSpec;
use sigil_stitch::spec::fun_spec::FunSpec;
use sigil_stitch::spec::import_spec::ImportSpec;
use sigil_stitch::spec::modifiers::{TypeKind, Visibility};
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
    .expect("baseline reqwest runtime renders")
}

/// Returns runtime files ready to write, including optional MessagePack and WebSocket extensions.
pub(super) fn runtime_files_with(
    header: &str,
    options: RuntimeOptions,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let client_rs = if !options.websocket {
        CLIENT_RS.to_string()
    } else {
        render_websocket_client_rs(options.http).map_err(|source| {
            GeneratorError::emission(ArtifactKind::Runtime, "WebSocket client runtime", source)
        })?
    };
    let mut mod_rs = MOD_RS.to_string();
    let mut error_rs = if !options.http {
        render_transport_only_error_rs().map_err(|source| {
            GeneratorError::emission(ArtifactKind::Runtime, "WebSocket error runtime", source)
        })?
    } else if options.messagepack {
        render_messagepack_error_rs().map_err(|source| {
            GeneratorError::emission(ArtifactKind::Runtime, "MessagePack error runtime", source)
        })?
    } else {
        format!("{ERROR_RS}\n{API_ERROR_RS}")
    };
    if options.api_call_error {
        error_rs.push('\n');
        error_rs.push_str(
            &render_api_call_error(TypeName::qualified("reqwest::header", "HeaderMap")).map_err(
                |source| GeneratorError::emission(ArtifactKind::Runtime, "ApiCallError", source),
            )?,
        );
    }
    let mut files = vec![
        FileInfo::runtime("client.rs".to_string(), with_header(header, &client_rs)),
        FileInfo::runtime("error.rs".to_string(), with_header(header, &error_rs)),
        FileInfo::runtime("auth.rs".to_string(), with_header(header, AUTH_RS)),
    ];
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

fn render_websocket_client_rs(has_http: bool) -> Result<String, SigilStitchError> {
    let default_ws_client = FunSpec::builder("default_ws_client")
        .returns(vec![TypeName::qualified("reqwest", "Client")])
        .body(sigil_quote!(Rust {
            reqwest::Client::builder()
                .http1_only()
                .build()
                .expect("reqwest HTTP/1.1 WebSocket client build")
        })?)
        .build()?;

    let mut client = TypeSpec::builder("Client", TypeKind::Struct)
        .doc("HTTP client wrapper around reqwest.")
        .visibility(Visibility::Public)
        .annotate(AnnotationSpec::new("derive").arg("Debug").arg("Clone"));
    if has_http {
        client = client.add_field(
            FieldSpec::builder("inner", TypeName::qualified("reqwest", "Client")).build()?,
        );
    }
    client = client
        .add_field(
            FieldSpec::builder("ws_inner", TypeName::qualified("reqwest", "Client")).build()?,
        )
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
        );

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
                $if(has_http) {
                    inner: reqwest::Client::new(),
                }
                ws_inner: default_ws_client(),
                base_url: base_url.trim_end_matches('/').to_string(),
                authenticator: None,
            }
        })?)
        .build()?;

    let with_client = FunSpec::builder("with_client")
        .doc("Create a new client with a custom `reqwest::Client`.")
        .doc("")
        .doc("For `wss://` WebSocket upgrades against HTTP/2-capable servers, configure")
        .doc("the WebSocket client with `.http1_only()`.")
        .visibility(Visibility::Public)
        .add_param(ParameterSpec::of(
            "inner",
            TypeName::qualified("reqwest", "Client"),
        ))
        .add_param(ParameterSpec::of(
            "base_url",
            TypeName::reference(TypeName::primitive("str")),
        ))
        .returns(vec![TypeName::primitive("Self")])
        .body(sigil_quote!(Rust {
            Self {
                $if(has_http) {
                    ws_inner: inner.clone(),
                    inner,
                } $else {
                    ws_inner: inner,
                }
                base_url: base_url.trim_end_matches('/').to_string(),
                authenticator: None,
            }
        })?)
        .build()?;

    let with_auth = FunSpec::builder("with_auth")
        .doc("Set the authenticator for this client.")
        .visibility(Visibility::Public)
        .add_param(ParameterSpec::of("mut self", TypeName::primitive("")))
        .add_param(ParameterSpec::of(
            "auth",
            TypeName::impl_trait(vec![
                TypeName::primitive("Authenticator"),
                TypeName::primitive("'static"),
            ]),
        ))
        .returns(vec![TypeName::primitive("Self")])
        .body(sigil_quote!(Rust {
            self.authenticator = Some(Arc::new(auth));
            self
        })?)
        .build()?;

    client = client.add_method(new_method).add_method(with_client);

    if has_http {
        let with_ws_client = FunSpec::builder("with_websocket_client")
            .doc("Override the `reqwest::Client` used for WebSocket HTTP/1.1 upgrades while")
            .doc("keeping the primary client for HTTP requests.")
            .visibility(Visibility::Public)
            .add_param(ParameterSpec::of("mut self", TypeName::primitive("")))
            .add_param(ParameterSpec::of(
                "ws_client",
                TypeName::qualified("reqwest", "Client"),
            ))
            .returns(vec![TypeName::primitive("Self")])
            .body(sigil_quote!(Rust {
                self.ws_inner = ws_client;
                self
            })?)
            .build()?;
        client = client.add_method(with_ws_client);
    }

    client = client.add_method(with_auth);

    if has_http {
        let request_method = FunSpec::builder("request")
            .doc("Build a request with authentication applied.")
            .visibility(Visibility::Public)
            .is_async()
            .add_param(ParameterSpec::of("&self", TypeName::primitive("")))
            .add_param(ParameterSpec::of(
                "method",
                TypeName::qualified("reqwest", "Method"),
            ))
            .add_param(ParameterSpec::of(
                "path",
                TypeName::reference(TypeName::primitive("str")),
            ))
            .returns(vec![type_application(
                TypeName::primitive("Result"),
                vec![
                    TypeName::qualified("reqwest", "RequestBuilder"),
                    TypeName::primitive("Error"),
                ],
            )])
            .body(sigil_quote!(Rust {
                let url = format!("{}{}", self.base_url, path);
                let mut builder = self.inner.request(method, &url);
                if let Some(auth) = &self.authenticator {
                    let mut headers = HeaderMap::new();
                    auth.authenticate(&mut headers)?;
                    builder = builder.headers(headers);
                }
                Ok(builder)
            })?)
            .build()?;
        let send_method = FunSpec::builder("send")
            .doc("Send a request and return the response.")
            .visibility(Visibility::Public)
            .is_async()
            .add_param(ParameterSpec::of("&self", TypeName::primitive("")))
            .add_param(ParameterSpec::of(
                "request",
                TypeName::qualified("reqwest", "RequestBuilder"),
            ))
            .returns(vec![type_application(
                TypeName::primitive("Result"),
                vec![
                    TypeName::qualified("reqwest", "Response"),
                    TypeName::primitive("Error"),
                ],
            )])
            .body(sigil_quote!(Rust {
                let response = request.send().await.map_err(Error::Network)?;
                Ok(response)
            })?)
            .build()?;
        client = client.add_method(request_method).add_method(send_method);
    }

    let upgrade_get = FunSpec::builder("upgrade_get")
        .doc("Build a GET request for a WebSocket upgrade, mapping `ws://` and `wss://`")
        .doc("base URLs to `http://` and `https://` so TLS is preserved.")
        .visibility(Visibility::PublicCrate)
        .add_param(ParameterSpec::of("&self", TypeName::primitive("")))
        .add_param(ParameterSpec::of(
            "path",
            TypeName::reference(TypeName::primitive("str")),
        ))
        .returns(vec![type_application(
            TypeName::primitive("Result"),
            vec![
                TypeName::qualified("reqwest", "RequestBuilder"),
                TypeName::primitive("Error"),
            ],
        )])
        .body(sigil_quote!(Rust {
            let url = match (self.base_url.get(..6), self.base_url.get(..5)) {
                (Some(prefix), _) if prefix.eq_ignore_ascii_case("wss://") => {
                    format!("https://{}{}", &self.base_url[6..], path)
                }
                (_, Some(prefix)) if prefix.eq_ignore_ascii_case("ws://") => {
                    format!("http://{}{}", &self.base_url[5..], path)
                }
                _ => format!("{}{}", self.base_url, path),
            };
            let mut builder = self.ws_inner.get(&url).version(reqwest::Version::HTTP_11);
            if let Some(auth) = &self.authenticator {
                let mut headers = HeaderMap::new();
                auth.authenticate(&mut headers)?;
                builder = builder.headers(headers);
            }
            Ok(builder)
        })?)
        .build()?;

    FileSpec::builder("client.rs")
        .add_import(ImportSpec::named("std::sync", "Arc"))
        .add_import(ImportSpec::named("reqwest::header", "HeaderMap"))
        .add_import(ImportSpec::named("crate::runtime::auth", "Authenticator"))
        .add_import(ImportSpec::named("crate::runtime::error", "Error"))
        .add_function(default_ws_client)
        .add_type(client.add_method(upgrade_get).build()?)
        .build()?
        .render(100)
}

fn api_variant() -> Result<EnumVariantSpec, SigilStitchError> {
    EnumVariantSpec::builder("Api")
        .doc("API returned a non-success status code.")
        .record_payload_field(
            FieldSpec::builder("status", TypeName::qualified("reqwest", "StatusCode")).build()?,
        )
        .record_payload_field(FieldSpec::builder("body", TypeName::primitive("String")).build()?)
        .build()
}

fn render_transport_only_error_rs() -> Result<String, SigilStitchError> {
    let error_enum = TypeSpec::builder("Error", TypeKind::Enum)
        .doc("Transport error types for the generated client.")
        .visibility(Visibility::Public)
        .annotate(AnnotationSpec::new("derive").arg("Debug"))
        .add_variant(
            EnumVariantSpec::builder("Network")
                .doc("Network-level error from reqwest.")
                .positional_payload(TypeName::qualified("reqwest", "Error"))
                .build()?,
        )
        .add_variant(api_variant()?)
        .build()?;
    FileSpec::builder("error.rs")
        .add_type(error_enum)
        .add_code(sigil_quote!(Rust {
            impl std::fmt::Display for Error {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    match self {
                        Error::Network(e) => write!(f, "network error: {e}"),
                        Error::Api { status, body } => write!(f, "API error {status}: {body}"),
                    }
                }
            }

            impl std::error::Error for Error {
                fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                    match self {
                        Error::Network(e) => Some(e),
                        Error::Api { .. } => None,
                    }
                }
            }

            impl From<reqwest::Error> for Error {
                fn from(e: reqwest::Error) -> Self {
                    Error::Network(e)
                }
            }
        })?)
        .build()?
        .render(100)
}

fn render_messagepack_error_rs() -> Result<String, SigilStitchError> {
    let error_enum = TypeSpec::builder("Error", TypeKind::Enum)
        .doc("Errors that can occur during API calls.")
        .visibility(Visibility::Public)
        .annotate(AnnotationSpec::new("derive").arg("Debug"))
        .add_variant(
            EnumVariantSpec::builder("Network")
                .doc("Network-level error from reqwest.")
                .positional_payload(TypeName::qualified("reqwest", "Error"))
                .build()?,
        )
        .add_variant(api_variant()?)
        .add_variant(
            EnumVariantSpec::builder("Deserialize")
                .doc("Failed to deserialize the response body.")
                .positional_payload(TypeName::qualified("serde_json", "Error"))
                .build()?,
        )
        .add_variant(
            EnumVariantSpec::builder("Xml")
                .doc("Failed to serialize the request body as XML.")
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
        .add_type(error_enum)
        .add_code(sigil_quote!(Rust {
            impl std::fmt::Display for Error {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    match self {
                        Error::Network(e) => write!(f, "network error: {e}"),
                        Error::Api { status, body } => write!(f, "API error {status}: {body}"),
                        Error::Deserialize(e) => write!(f, "deserialization error: {e}"),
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
                        Error::Network(e) => Some(e),
                        Error::Deserialize(e) => Some(e),
                        Error::Xml(e) => Some(e),
                        Error::MessagePack(e) => Some(e),
                        Error::Api { .. }
                        | Error::UnexpectedContentType(_)
                        | Error::Unsupported(_) => None,
                    }
                }
            }

            impl From<reqwest::Error> for Error {
                fn from(e: reqwest::Error) -> Self {
                    Error::Network(e)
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
    use super::{render_messagepack_error_rs, render_websocket_client_rs};

    #[test]
    fn websocket_client_renders_clean_docs_and_visibility() {
        for has_http in [true, false] {
            let rendered = render_websocket_client_rs(has_http).expect("client renders");
            assert!(
                rendered.contains("pub(crate) fn upgrade_get(&self, path: &str)"),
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
