//! Hardcoded Rust runtime source files for aioduct.

use sigil_stitch::error::SigilStitchError;
use sigil_stitch::lang::rust::Rust;
use sigil_stitch::prelude::sigil_quote;
use sigil_stitch::spec::annotation_spec::AnnotationSpec;
use sigil_stitch::spec::enum_variant_spec::EnumVariantSpec;
use sigil_stitch::spec::file_spec::FileSpec;
use sigil_stitch::spec::fun_spec::FunSpec;
use sigil_stitch::spec::import_spec::ImportSpec;
use sigil_stitch::spec::modifiers::{DeclarationContext, TypeKind, Visibility};
use sigil_stitch::spec::parameter_spec::ParameterSpec;
use sigil_stitch::spec::type_spec::TypeSpec;
use sigil_stitch::type_name::TypeName;

use crate::codegen::traits::file_writer::FileInfo;
use crate::generators::rust::aioduct::config::{AioductFeatureConfig, AioductTls};
use crate::generators::rust::common::project_files::with_header;
use crate::generators::rust::common::runtime::render_api_call_error;
use crate::generators::{ArtifactKind, GeneratorError, type_application};

const CLIENT_RS_TEMPLATE: &str = include_str!("runtime/client.rs.txt");
const ERROR_RS: &str = include_str!("runtime/error.rs.txt");
const API_ERROR_RS: &str = include_str!("runtime/api_error.rs.txt");
const AUTH_RS: &str = include_str!("runtime/auth.rs.txt");
const MOD_RS: &str = include_str!("runtime/mod.rs.txt");
const UPLOAD_FILE_RS: &str = include_str!("runtime/upload_file.rs.txt");

/// Optional runtime extensions selected for one generated crate.
#[derive(Clone, Copy, Debug)]
pub(super) struct RuntimeOptions {
    pub(super) http: bool,
    pub(super) api_call_error: bool,
    pub(super) upload_file: bool,
    pub(super) messagepack: bool,
    pub(super) websocket: bool,
}

/// Returns baseline HTTP runtime files ready to write.
pub fn runtime_files(
    header: &str,
    aioduct_cfg: &AioductFeatureConfig,
    include_api_call_error: bool,
    include_upload_file: bool,
) -> Vec<FileInfo> {
    runtime_files_with(
        header,
        aioduct_cfg,
        RuntimeOptions {
            http: true,
            api_call_error: include_api_call_error,
            upload_file: include_upload_file,
            messagepack: false,
            websocket: false,
        },
    )
    .expect("baseline aioduct runtime renders")
}

/// Returns runtime files ready to write, including optional MessagePack and WebSocket extensions.
pub(super) fn runtime_files_with(
    header: &str,
    aioduct_cfg: &AioductFeatureConfig,
    options: RuntimeOptions,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let mut client_rs = render_client_rs(aioduct_cfg);
    if options.websocket {
        client_rs.push('\n');
        client_rs.push_str(&render_websocket_upgrade_impl().map_err(|source| {
            GeneratorError::emission(ArtifactKind::Runtime, "WebSocket client upgrade", source)
        })?);
    }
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
            &render_api_call_error(TypeName::qualified("aioduct", "HeaderMap")).map_err(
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

fn render_websocket_upgrade_impl() -> Result<String, SigilStitchError> {
    let builder_return = type_application(
        TypeName::primitive("Result"),
        vec![
            type_application(
                TypeName::qualified("aioduct", "RequestBuilderSend"),
                vec![
                    TypeName::primitive("'_"),
                    TypeName::primitive("R"),
                    TypeName::primitive("C"),
                ],
            ),
            TypeName::primitive("Error"),
        ],
    );
    let upgrade_get = FunSpec::builder("upgrade_get")
        .doc("Build a GET request for a WebSocket upgrade, mapping `ws://` and")
        .doc("`wss://` base URLs to `http://` and `https://` so TLS is preserved.")
        .visibility(Visibility::PublicCrate)
        .add_param(ParameterSpec::of("&self", TypeName::primitive("")))
        .add_param(ParameterSpec::of(
            "path",
            TypeName::reference(TypeName::primitive("str")),
        ))
        .returns(vec![builder_return])
        .body(sigil_quote!(Rust {
            let url = match (self.base_url.get(..6), self.base_url.get(..5)) {
                (Some(prefix), _) if prefix.eq_ignore_ascii_case("wss://") => {
                    format!("https://{}{}", &self.base_url[6..], path)
                }
                (_, Some(prefix)) if prefix.eq_ignore_ascii_case("ws://") => {
                    format!("http://{}{}", &self.base_url[5..], path)
                }
                _ => self.full_url(path),
            };
            let mut req = self.inner.get(&url)?;
            if let Some(auth) = &self.authenticator {
                req = auth.authenticate(req)?;
            }
            Ok(req)
        })?)
        .build()?;
    let method_block = upgrade_get.emit(&Rust::new(), DeclarationContext::Member)?;
    FileSpec::builder("client.rs")
        .add_code(sigil_quote!(Rust {
            impl<R: aioduct::RuntimePoll, C: aioduct::ConnectorSend> Client<R, C> {
                $C(method_block)
            }
        })?)
        .build()?
        .render(100)
}

fn render_transport_only_error_rs() -> Result<String, SigilStitchError> {
    let error_enum = TypeSpec::builder("Error", TypeKind::Enum)
        .doc("Transport error types for the generated client.")
        .visibility(Visibility::Public)
        .annotate(AnnotationSpec::new("derive").arg("Debug"))
        .add_variant(
            EnumVariantSpec::builder("Http")
                .doc("HTTP/transport error from aioduct.")
                .positional_payload(TypeName::qualified("aioduct", "Error"))
                .build()?,
        )
        .build()?;
    FileSpec::builder("error.rs")
        .add_import(ImportSpec::named("std", "fmt"))
        .add_type(error_enum)
        .add_code(sigil_quote!(Rust {
            impl fmt::Display for Error {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    match self {
                        Error::Http(e) => write!(f, "HTTP error: {e}"),
                    }
                }
            }

            impl std::error::Error for Error {
                fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                    match self {
                        Error::Http(e) => Some(e),
                    }
                }
            }

            impl From<aioduct::Error> for Error {
                fn from(e: aioduct::Error) -> Self {
                    Error::Http(e)
                }
            }

            impl From<aioduct::SendError> for Error {
                fn from(e: aioduct::SendError) -> Self {
                    Error::Http(e.into())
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
                .doc("HTTP/transport error from aioduct.")
                .positional_payload(TypeName::qualified("aioduct", "Error"))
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
                        Error::Deserialize(e) => Some(e),
                        Error::Xml(e) => Some(e),
                        Error::MessagePack(e) => Some(e),
                        Error::UnexpectedContentType(_) | Error::Unsupported(_) => None,
                    }
                }
            }

            impl From<aioduct::Error> for Error {
                fn from(e: aioduct::Error) -> Self {
                    Error::Http(e)
                }
            }

            impl From<aioduct::SendError> for Error {
                fn from(e: aioduct::SendError) -> Self {
                    Error::Http(e.into())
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

fn render_client_rs(cfg: &AioductFeatureConfig) -> String {
    let has_http3 = cfg
        .features
        .as_ref()
        .is_some_and(|f| f.contains(&"http3".to_string()));
    let tls = cfg.tls.as_ref().unwrap_or(&AioductTls::RustlsRing);

    let constructor = match (tls, has_http3) {
        (AioductTls::RustlsRing | AioductTls::RustlsAwsLcRs, true) => {
            "aioduct::HttpEngineSend::<R, C>::with_http3().expect(\"aioduct HTTP/3 client build\")"
        }
        (AioductTls::RustlsRing | AioductTls::RustlsAwsLcRs, false) => {
            "aioduct::HttpEngineSend::<R, C>::with_rustls()"
        }
        (AioductTls::Disabled, _) => "aioduct::HttpEngineSend::<R, C>::new()",
    };

    CLIENT_RS_TEMPLATE.replace("{{CLIENT_CONSTRUCTOR}}", constructor)
}

#[cfg(test)]
mod tests {
    use super::{render_messagepack_error_rs, render_websocket_upgrade_impl};

    #[test]
    fn websocket_upgrade_impl_renders_clean_funspec_without_doc_attributes() {
        let rendered = render_websocket_upgrade_impl().expect("upgrade impl renders");
        assert!(
            rendered.contains("/// Build a GET request for a WebSocket upgrade"),
            "{rendered}"
        );
        assert!(
            rendered.contains("pub(crate) fn upgrade_get(&self, path: &str)"),
            "{rendered}"
        );
        assert!(!rendered.contains("#[doc ="), "{rendered}");
        assert!(!rendered.contains("pub (crate)"), "{rendered}");
        assert!(!rendered.contains("| prefix |"), "{rendered}");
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
        assert!(
            rendered.contains("impl From<crate::messagepack::Error> for Error"),
            "{rendered}"
        );
        assert!(rendered.contains("pub struct ApiError<T>"), "{rendered}");
    }
}
