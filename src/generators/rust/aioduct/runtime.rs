//! Hardcoded Rust runtime source files for aioduct.

use sigil_stitch::error::SigilStitchError;
use sigil_stitch::lang::rust::Rust;
use sigil_stitch::prelude::sigil_quote;
use sigil_stitch::spec::file_spec::FileSpec;
use sigil_stitch::spec::fun_spec::FunSpec;
use sigil_stitch::spec::modifiers::{DeclarationContext, Visibility};
use sigil_stitch::spec::parameter_spec::ParameterSpec;
use sigil_stitch::type_name::TypeName;

use crate::codegen::traits::file_writer::FileInfo;
use crate::generators::rust::aioduct::config::{AioductFeatureConfig, AioductTls};
use crate::generators::rust::common::project_files::with_header;
use crate::generators::rust::common::runtime::RuntimeOptions;
use crate::generators::{ArtifactKind, GeneratorError, type_application};

const CLIENT_RS_TEMPLATE: &str = include_str!("runtime/client.rs.txt");
const AUTH_RS: &str = include_str!("runtime/auth.rs.txt");
const MOD_RS: &str = include_str!("runtime/mod.rs.txt");
const UPLOAD_FILE_RS: &str = include_str!("runtime/upload_file.rs.txt");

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
    use super::render_websocket_upgrade_impl;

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
}
