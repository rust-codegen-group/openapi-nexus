//! Hardcoded Rust runtime source files for reqwest.
//!
//! The runtime provides a reqwest-based `Client` and `Auth`
//! trait, with optional MessagePack and WebSocket extensions.

use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::sigil_quote;
use sigil_stitch::spec::annotation_spec::AnnotationSpec;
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
use crate::generators::rust::common::runtime::RuntimeOptions;
use crate::generators::{ArtifactKind, GeneratorError, type_application};

const CLIENT_RS: &str = include_str!("runtime/client.rs.txt");
const AUTH_RS: &str = include_str!("runtime/auth.rs.txt");
const MOD_RS: &str = include_str!("runtime/mod.rs.txt");
const UPLOAD_FILE_RS: &str = include_str!("runtime/upload_file.rs.txt");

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
    let mut files = vec![
        FileInfo::runtime("client.rs".to_string(), with_header(header, &client_rs)),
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
                let response = request.send().await.map_err(Error::Transport)?;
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
        .add_import(ImportSpec::named("crate::error", "Error"))
        .add_function(default_ws_client)
        .add_type(client.add_method(upgrade_get).build()?)
        .build()?
        .render(100)
}

#[cfg(test)]
mod tests {
    use super::render_websocket_client_rs;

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
}
