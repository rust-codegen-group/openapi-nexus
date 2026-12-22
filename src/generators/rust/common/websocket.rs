//! Emits typed WebSocket channels and their connection runtime shared across
//! all Rust backends (`rust-aioduct`, `rust-reqwest`, `rust-ureq`).

pub(in crate::generators::rust) mod error;

use heck::ToPascalCase;
use sigil_stitch::code_block::CodeBlock;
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
use sigil_stitch::spec::where_spec::GenericParamSpec;
use sigil_stitch::type_name::TypeName;

use super::config::RustGeneratorConfig;
use super::project_files::with_header;
use super::transport::{AdapterNames, schema_model_type};
use crate::codegen::traits::file_writer::FileInfo;
use crate::config::WireFormat;
use crate::generators::websocket::Channel;
use crate::generators::{ArtifactKind, GeneratorError, type_application};
use crate::ir::types::IrSpec;

const HANDSHAKE_RS: &str = include_str!("runtime/websocket_handshake.rs.txt");
const ASYNC_SOCKET_RUNTIME_RS: &str = include_str!("runtime/websocket_async.rs.txt");
const AIODUCT_CONNECT_RS: &str = include_str!("../aioduct/runtime/websocket.rs.txt");
const REQWEST_CONNECT_RS: &str = include_str!("../reqwest/runtime/websocket.rs.txt");
const UREQ_SOCKET_RUNTIME_RS: &str = include_str!("../ureq/runtime/websocket.rs.txt");

use super::RustBackend;

impl RustBackend {
    fn is_async(self) -> bool {
        match self {
            Self::Aioduct | Self::Reqwest => true,
            Self::Ureq => false,
        }
    }
}

/// `src/websocket.rs` with one typed client per channel, plus `src/websocket_runtime.rs`.
pub(in crate::generators::rust) fn files(
    backend: RustBackend,
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    channels: &[Channel<'_>],
    adapters: &AdapterNames,
    header: &str,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let any_multi = channels.iter().any(Channel::is_multi_format);

    let render_channels = || -> Result<String, SigilStitchError> {
        let mut file = FileSpec::builder("websocket.rs")
            .add_import(ImportSpec::named("crate::error", "Error"));
        if any_multi {
            file = file.add_type(wire_format_enum()?);
        }
        for channel in channels {
            file = file.add_type(channel_client(backend, ir, config, channel, adapters)?);
        }
        file.build()?.render(100)
    };
    let channels_body = render_channels().map_err(|source| {
        GeneratorError::emission(ArtifactKind::Runtime, "WebSocket channels", source)
    })?;
    let runtime_body = render_websocket_runtime(backend).map_err(|source| {
        GeneratorError::emission(ArtifactKind::Runtime, "WebSocket runtime", source)
    })?;
    Ok(vec![
        FileInfo::project(
            "src/websocket.rs".into(),
            with_header(header, &channels_body),
        ),
        FileInfo::project(
            "src/websocket_runtime.rs".into(),
            with_header(header, &runtime_body),
        ),
    ])
}

fn wire_format_enum() -> Result<TypeSpec, SigilStitchError> {
    TypeSpec::builder("WireFormat", TypeKind::Enum)
        .visibility(Visibility::Public)
        .doc("Negotiated wire payload format for a multi-format WebSocket channel.")
        .annotate(
            AnnotationSpec::new("derive")
                .arg("Clone")
                .arg("Copy")
                .arg("Debug")
                .arg("PartialEq")
                .arg("Eq"),
        )
        .add_variant(
            EnumVariantSpec::builder("Json")
                .doc("UTF-8 JSON carried in WebSocket text frames.")
                .build()?,
        )
        .add_variant(
            EnumVariantSpec::builder("MessagePack")
                .doc("Binary MessagePack carried in WebSocket binary frames.")
                .build()?,
        )
        .build()
}

fn render_websocket_runtime(backend: RustBackend) -> Result<String, SigilStitchError> {
    let header_module = match backend {
        RustBackend::Aioduct => "aioduct",
        RustBackend::Reqwest => "reqwest::header",
        RustBackend::Ureq => "tungstenite::http",
    };
    let mut file = FileSpec::builder("websocket_runtime.rs")
        .header(sigil_quote!(Rust { #![allow(dead_code)] })?)
        .add_import(ImportSpec::named("std", "fmt"))
        .add_import(ImportSpec::named("crate::error", "Error"))
        .add_import(ImportSpec::named("crate::runtime::client", "Client"))
        .add_import(ImportSpec::named(header_module, "HeaderMap"));
    if backend.is_async() {
        file = file
            .add_import(ImportSpec::named("futures_util", "Sink"))
            .add_import(ImportSpec::named("futures_util", "SinkExt"))
            .add_import(ImportSpec::named("futures_util", "Stream"))
            .add_import(ImportSpec::named("futures_util", "StreamExt"))
            .add_import(ImportSpec::named("tokio_tungstenite", "WebSocketStream"))
            .add_import(ImportSpec::named("tokio_tungstenite", "tungstenite"))
            .add_import(ImportSpec::named(
                "tokio_tungstenite::tungstenite::handshake::client",
                "generate_key",
            ));
    } else {
        file = file
            .add_import(ImportSpec::named("std::net", "TcpStream"))
            .add_import(ImportSpec::named("std::sync", "Arc"))
            .add_import(ImportSpec::named(
                "tungstenite::client",
                "IntoClientRequest",
            ))
            .add_import(ImportSpec::named("tungstenite::http", "HeaderName"))
            .add_import(ImportSpec::named("tungstenite::http", "HeaderValue"))
            .add_import(ImportSpec::named("tungstenite::stream", "MaybeTlsStream"))
            .add_import(ImportSpec::named("tungstenite", "WebSocket"))
            .add_import(ImportSpec::named(
                "tungstenite::handshake::client",
                "generate_request",
            ))
            .add_import(ImportSpec::named(
                "tungstenite::handshake::client",
                "Response",
            ));
        for name in ["HandshakeMachine", "RoundResult", "StageResult"] {
            file = file.add_import(ImportSpec::named("tungstenite::handshake::machine", name));
        }
    }
    let mut rendered = file
        .add_import(ImportSpec::named("tungstenite", "Message"))
        .add_import(ImportSpec::named("tungstenite::protocol", "Role"))
        .add_import(ImportSpec::named(
            "tungstenite::handshake",
            "derive_accept_key",
        ))
        .build()?
        .render(100)?;
    rendered.push_str(HANDSHAKE_RS);
    rendered.push('\n');
    match backend {
        RustBackend::Aioduct => {
            rendered.push_str(ASYNC_SOCKET_RUNTIME_RS);
            rendered.push('\n');
            rendered.push_str(AIODUCT_CONNECT_RS);
        }
        RustBackend::Reqwest => {
            rendered.push_str(ASYNC_SOCKET_RUNTIME_RS);
            rendered.push('\n');
            rendered.push_str(REQWEST_CONNECT_RS);
        }
        RustBackend::Ureq => {
            rendered.push_str(UREQ_SOCKET_RUNTIME_RS);
        }
    }
    Ok(rendered)
}

fn format_variant(format: WireFormat) -> &'static str {
    match format {
        WireFormat::Json => "Json",
        WireFormat::MessagePack => "MessagePack",
    }
}

fn channel_client(
    backend: RustBackend,
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    channel: &Channel<'_>,
    adapters: &AdapterNames,
) -> Result<TypeSpec, SigilStitchError> {
    let client_type = format!("{}Channel", channel.name.to_pascal_case());
    let protocols_summary = channel
        .formats
        .iter()
        .map(|entry| format!("{} (`{}`)", entry.format.as_str(), entry.subprotocol))
        .collect::<Vec<_>>()
        .join(", ");
    let summary = format!(
        "WebSocket channel `{}` at `{}` ({protocols_summary}).",
        channel.name, channel.path
    );

    let mut builder = TypeSpec::builder(&client_type, TypeKind::Struct)
        .visibility(Visibility::Public)
        .doc(&summary)
        .annotate(AnnotationSpec::new("derive").arg("Debug"))
        .add_field(
            FieldSpec::builder(
                "socket",
                TypeName::qualified("crate::websocket_runtime", "Socket"),
            )
            .build()?,
        );
    if channel.is_multi_format() {
        builder = builder
            .add_field(FieldSpec::builder("format", TypeName::primitive("WireFormat")).build()?);
    }

    builder = builder.add_method(connect_method(backend, channel)?);
    if channel.is_multi_format() {
        builder = builder
            .add_method(connect_with_format_method(backend, channel)?)
            .add_method(format_getter()?);
    }
    builder = builder.add_method(subprotocol_getter(channel)?);

    if let Some(schema) = channel.sends {
        builder = builder.add_method(send_method(
            backend,
            ir,
            config,
            channel,
            schema,
            &adapters.encoder(schema),
        )?);
    }
    if let Some(schema) = channel.receives {
        builder = builder.add_method(receive_method(
            backend,
            ir,
            config,
            channel,
            schema,
            &adapters.decoder(schema),
        )?);
    }

    builder.add_method(close_method(backend)?).build()
}

fn client_param(backend: RustBackend) -> ParameterSpec {
    let ty = match backend {
        RustBackend::Aioduct => TypeName::reference(type_application(
            TypeName::importable("crate::runtime::client", "Client"),
            vec![TypeName::primitive("R"), TypeName::primitive("C")],
        )),
        RustBackend::Reqwest | RustBackend::Ureq => {
            TypeName::reference(TypeName::importable("crate::runtime::client", "Client"))
        }
    };
    ParameterSpec::of("client", ty)
}

fn apply_connect_generics(
    backend: RustBackend,
    mut builder: sigil_stitch::spec::fun_spec::FunSpecBuilder,
) -> Result<sigil_stitch::spec::fun_spec::FunSpecBuilder, SigilStitchError> {
    if backend.is_async() {
        builder = builder.is_async();
    }
    if backend == RustBackend::Aioduct {
        builder = builder
            .add_generic_param(GenericParamSpec::single("R")?)
            .add_generic_param(GenericParamSpec::single("C")?)
            .add_where_constraint(
                TypeName::primitive("R"),
                vec![TypeName::qualified("aioduct", "RuntimePoll")],
            )
            .add_where_constraint(
                TypeName::primitive("C"),
                vec![TypeName::qualified("aioduct", "ConnectorSend")],
            );
    }
    Ok(builder)
}

fn connect_method(
    backend: RustBackend,
    channel: &Channel<'_>,
) -> Result<FunSpec, SigilStitchError> {
    let is_async = backend.is_async();
    let subprotocols: Vec<&str> = channel
        .formats
        .iter()
        .map(|entry| entry.subprotocol)
        .collect();
    let body = if channel.is_multi_format() {
        let arms: Vec<CodeBlock> = channel
            .formats
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let idx_lit = index.to_string();
                let variant = format_variant(entry.format);
                sigil_quote!(Rust {
                    $L(idx_lit.as_str()) => WireFormat::$N(variant),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        sigil_quote!(Rust {
            $if(is_async) {
                let (socket, selected) = crate::websocket_runtime::Socket::connect(client, $S(channel.path), &[$for(proto in &subprotocols; separator = ", ") { $S(*proto) }]).await?;
            } $else {
                let (socket, selected) = crate::websocket_runtime::Socket::connect(client, $S(channel.path), &[$for(proto in &subprotocols; separator = ", ") { $S(*proto) }])?;
            }
            let format = match selected {
                $C_each(arms)
                _ => unreachable!("handshake verified subprotocol index"),
            };
            Ok(Self { socket, format })
        })?
    } else {
        sigil_quote!(Rust {
            $if(is_async) {
                let (socket, _) = crate::websocket_runtime::Socket::connect(client, $S(channel.path), &[$for(proto in &subprotocols; separator = ", ") { $S(*proto) }]).await?;
            } $else {
                let (socket, _) = crate::websocket_runtime::Socket::connect(client, $S(channel.path), &[$for(proto in &subprotocols; separator = ", ") { $S(*proto) }])?;
            }
            Ok(Self { socket })
        })?
    };

    let builder = apply_connect_generics(
        backend,
        FunSpec::builder("connect")
            .visibility(Visibility::Public)
            .doc("Upgrade a connection on the client's base URL and authenticator."),
    )?;
    builder
        .add_param(client_param(backend))
        .returns(vec![ws_result(TypeName::primitive("Self"))])
        .body(body)
        .build()
}

fn connect_with_format_method(
    backend: RustBackend,
    channel: &Channel<'_>,
) -> Result<FunSpec, SigilStitchError> {
    let is_async = backend.is_async();
    let arms: Vec<CodeBlock> = channel
        .formats
        .iter()
        .map(|entry| {
            let variant = format_variant(entry.format);
            sigil_quote!(Rust {
                WireFormat::$N(variant) => $S(entry.subprotocol),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let builder = apply_connect_generics(
        backend,
        FunSpec::builder("connect_with_format")
            .visibility(Visibility::Public)
            .doc("Upgrade a connection offering only the subprotocol for `format`."),
    )?;
    builder
        .add_param(client_param(backend))
        .add_param(ParameterSpec::of("format", TypeName::primitive("WireFormat")))
        .returns(vec![ws_result(TypeName::primitive("Self"))])
        .body(sigil_quote!(Rust {
            let subprotocol = match format {
                $C_each(arms)
            };
            $if(is_async) {
                let (socket, _) = crate::websocket_runtime::Socket::connect(client, $S(channel.path), &[subprotocol]).await?;
            } $else {
                let (socket, _) = crate::websocket_runtime::Socket::connect(client, $S(channel.path), &[subprotocol])?;
            }
            Ok(Self { socket, format })
        })?)
        .build()
}

fn format_getter() -> Result<FunSpec, SigilStitchError> {
    FunSpec::builder("format")
        .visibility(Visibility::Public)
        .doc("Wire format negotiated via `Sec-WebSocket-Protocol` during the handshake.")
        .add_param(ParameterSpec::of("&self", TypeName::primitive("")))
        .returns(vec![TypeName::primitive("WireFormat")])
        .body(sigil_quote!(Rust {
            self.format
        })?)
        .build()
}

fn subprotocol_getter(channel: &Channel<'_>) -> Result<FunSpec, SigilStitchError> {
    let body = if channel.is_multi_format() {
        let arms: Vec<CodeBlock> = channel
            .formats
            .iter()
            .map(|entry| {
                let variant = format_variant(entry.format);
                sigil_quote!(Rust {
                    WireFormat::$N(variant) => $S(entry.subprotocol),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        sigil_quote!(Rust {
            match self.format {
                $C_each(arms)
            }
        })?
    } else {
        let proto = channel.formats[0].subprotocol;
        sigil_quote!(Rust {
            $S(proto)
        })?
    };
    FunSpec::builder("subprotocol")
        .visibility(Visibility::Public)
        .doc("Negotiated `Sec-WebSocket-Protocol` token for this connection.")
        .add_param(ParameterSpec::of("&self", TypeName::primitive("")))
        .returns(vec![TypeName::reference_with_lifetime(
            TypeName::primitive("str"),
            "'static",
        )])
        .body(body)
        .build()
}

fn send_expr(
    is_async: bool,
    format: WireFormat,
    encode: &str,
) -> Result<CodeBlock, SigilStitchError> {
    match format {
        WireFormat::MessagePack => {
            sigil_quote!(Rust {
                let payload = crate::messagepack_runtime::encode(message, crate::messagepack::$N(encode))?;
                $if(is_async) {
                    self.socket.send_binary(payload).await
                } $else {
                    self.socket.send_binary(payload)
                }
            })
        }
        WireFormat::Json => sigil_quote!(Rust {
            let payload = serde_json::to_string(message).map_err(Error::Serialize)?;
            $if(is_async) {
                self.socket.send_text(payload).await
            } $else {
                self.socket.send_text(payload)
            }
        }),
    }
}

fn receive_expr(
    is_async: bool,
    format: WireFormat,
    decode: &str,
) -> Result<CodeBlock, SigilStitchError> {
    match format {
        WireFormat::MessagePack => {
            sigil_quote!(Rust {
                $if(is_async) {
                    let payload = match self.socket.receive_binary().await? {
                        Ok(payload) => payload,
                        Err(error) => return Some(Err(error)),
                    };
                } $else {
                    let payload = match self.socket.receive_binary()? {
                        Ok(payload) => payload,
                        Err(error) => return Some(Err(error)),
                    };
                }
                Some(crate::messagepack_runtime::decode(&payload, crate::messagepack::$N(decode)))
            })
        }
        WireFormat::Json => sigil_quote!(Rust {
            $if(is_async) {
                let payload = match self.socket.receive_text().await? {
                    Ok(payload) => payload,
                    Err(error) => return Some(Err(error)),
                };
            } $else {
                let payload = match self.socket.receive_text()? {
                    Ok(payload) => payload,
                    Err(error) => return Some(Err(error)),
                };
            }
            Some(serde_json::from_str(&payload).map_err(Error::Deserialize))
        }),
    }
}

fn send_method(
    backend: RustBackend,
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    channel: &Channel<'_>,
    schema: &str,
    encode: &str,
) -> Result<FunSpec, SigilStitchError> {
    let is_async = backend.is_async();
    let model = schema_model_type(ir, config, schema);
    let body = if channel.is_multi_format() {
        let arms: Vec<CodeBlock> = channel
            .formats
            .iter()
            .map(|entry| {
                let variant = format_variant(entry.format);
                let expr = send_expr(is_async, entry.format, encode)?;
                sigil_quote!(Rust {
                    WireFormat::$N(variant) => {
                        $C(expr)
                    }
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        sigil_quote!(Rust {
            match self.format {
                $C_each(arms)
            }
        })?
    } else {
        send_expr(is_async, channel.formats[0].format, encode)?
    };
    let doc = format!("Send one `{}` over the channel.", schema.to_pascal_case());
    let mut builder = FunSpec::builder("send").visibility(Visibility::Public);
    if is_async {
        builder = builder.is_async();
    }
    builder
        .doc(&doc)
        .add_param(ParameterSpec::of("&mut self", TypeName::primitive("")))
        .add_param(ParameterSpec::of("message", TypeName::reference(model)))
        .returns(vec![ws_result(TypeName::primitive("()"))])
        .body(body)
        .build()
}

fn receive_method(
    backend: RustBackend,
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    channel: &Channel<'_>,
    schema: &str,
    decode: &str,
) -> Result<FunSpec, SigilStitchError> {
    let is_async = backend.is_async();
    let model = schema_model_type(ir, config, schema);
    let body = if channel.is_multi_format() {
        let arms: Vec<CodeBlock> = channel
            .formats
            .iter()
            .map(|entry| {
                let variant = format_variant(entry.format);
                let expr = receive_expr(is_async, entry.format, decode)?;
                sigil_quote!(Rust {
                    WireFormat::$N(variant) => {
                        $C(expr)
                    }
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        sigil_quote!(Rust {
            match self.format {
                $C_each(arms)
            }
        })?
    } else {
        receive_expr(is_async, channel.formats[0].format, decode)?
    };
    let doc = format!(
        "Receive the next `{}`, or `None` once the server closes the channel.",
        schema.to_pascal_case()
    );
    let mut builder = FunSpec::builder("receive").visibility(Visibility::Public);
    if is_async {
        builder = builder.is_async();
    }
    builder
        .doc(&doc)
        .add_param(ParameterSpec::of("&mut self", TypeName::primitive("")))
        .returns(vec![TypeName::optional(ws_result(model))])
        .body(body)
        .build()
}

fn close_method(backend: RustBackend) -> Result<FunSpec, SigilStitchError> {
    let is_async = backend.is_async();
    let mut builder = FunSpec::builder("close").visibility(Visibility::Public);
    if is_async {
        builder = builder.is_async();
    }
    builder
        .doc("Start the closing handshake.")
        .add_param(ParameterSpec::of("&mut self", TypeName::primitive("")))
        .returns(vec![ws_result(TypeName::primitive("()"))])
        .body(sigil_quote!(Rust {
            $if(is_async) {
                self.socket.close().await
            } $else {
                self.socket.close()
            }
        })?)
        .build()
}

fn ws_result(value: TypeName) -> TypeName {
    type_application(
        TypeName::primitive("Result"),
        vec![value, TypeName::primitive("Error")],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generators::websocket::ChannelFormat;

    fn sample_channel() -> Channel<'static> {
        Channel {
            name: "records",
            path: "/ws/records",
            formats: vec![ChannelFormat {
                format: WireFormat::MessagePack,
                subprotocol: "nexus.v1",
            }],
            sends: Some("Record"),
            receives: Some("Record"),
        }
    }

    fn empty_ir() -> IrSpec {
        IrSpec {
            info: crate::ir::types::IrInfo {
                title: "Test".into(),
                version: "1.0.0".into(),
                description: None,
                terms_of_service: None,
                contact: None,
                license: None,
            },
            servers: Vec::new(),
            schemas: Default::default(),
            wire_schemas: Default::default(),
            operations: Vec::new(),
            security_schemes: Default::default(),
            security: Vec::new(),
        }
    }

    #[test]
    fn channel_and_socket_share_sdk_failures_across_wire_formats() {
        let mut channel = sample_channel();
        channel.formats.push(ChannelFormat {
            format: WireFormat::Json,
            subprotocol: "nexus.json.v1",
        });
        let ir = empty_ir();
        let config = RustGeneratorConfig::default();
        for backend in [
            RustBackend::Aioduct,
            RustBackend::Reqwest,
            RustBackend::Ureq,
        ] {
            let output = files(
                backend,
                &ir,
                &config,
                std::slice::from_ref(&channel),
                &AdapterNames::default(),
                "",
            )
            .expect("WebSocket files render");
            for file in &output {
                assert!(
                    file.content.contains("use crate::error::Error;"),
                    "{file:?}"
                );
                assert!(!file.content.contains("pub enum Error"), "{file:?}");
                assert!(!file.content.contains("pub use"), "{file:?}");
                assert!(!file.content.contains("\n\n\n"), "{file:?}");
            }
            let client = &output
                .iter()
                .find(|file| file.filename == "src/websocket.rs")
                .expect("channel client")
                .content;
            assert!(client.contains("Error::Serialize"), "{client}");
            assert!(client.contains("Error::Deserialize"), "{client}");
            assert!(!client.contains("Error::MessagePack"), "{client}");
            assert!(!client.contains("map_err(Error::from)"), "{client}");
        }
    }

    #[test]
    fn renders_typed_websocket_channel_client_for_all_rust_backends() {
        let channel = sample_channel();
        let ir = empty_ir();
        let config = RustGeneratorConfig::default();

        let aioduct = FileSpec::builder("websocket.rs")
            .add_type(
                channel_client(
                    RustBackend::Aioduct,
                    &ir,
                    &config,
                    &channel,
                    &AdapterNames::default(),
                )
                .expect("aioduct channel client builds"),
            )
            .build()
            .expect("file builds")
            .render(100)
            .expect("file renders");
        assert!(aioduct.contains("pub struct RecordsChannel"), "{aioduct}");
        assert!(aioduct.contains("pub async fn connect<R, C>("), "{aioduct}");
        assert!(
            aioduct.contains("self.socket.send_binary(payload).await"),
            "{aioduct}"
        );
        assert!(
            aioduct.contains("self.socket.receive_binary().await?"),
            "{aioduct}"
        );

        let reqwest = FileSpec::builder("websocket.rs")
            .add_type(
                channel_client(
                    RustBackend::Reqwest,
                    &ir,
                    &config,
                    &channel,
                    &AdapterNames::default(),
                )
                .expect("reqwest channel client builds"),
            )
            .build()
            .expect("file builds")
            .render(100)
            .expect("file renders");
        assert!(
            reqwest.contains("pub async fn connect(client: &Client)"),
            "{reqwest}"
        );
        assert!(
            reqwest.contains("self.socket.send_binary(payload).await"),
            "{reqwest}"
        );

        let ureq = FileSpec::builder("websocket.rs")
            .add_type(
                channel_client(
                    RustBackend::Ureq,
                    &ir,
                    &config,
                    &channel,
                    &AdapterNames::default(),
                )
                .expect("ureq channel client builds"),
            )
            .build()
            .expect("file builds")
            .render(100)
            .expect("file renders");
        assert!(ureq.contains("pub fn connect(client: &Client)"), "{ureq}");
        assert!(!ureq.contains("async fn"), "{ureq}");
        assert!(!ureq.contains(".await"), "{ureq}");
        assert!(ureq.contains("self.socket.send_binary(payload)"), "{ureq}");
        assert!(ureq.contains("self.socket.receive_binary()?"), "{ureq}");
    }
}
