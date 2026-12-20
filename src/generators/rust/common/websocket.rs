//! Emits typed WebSocket channels and their connection runtime shared across
//! all Rust backends (`rust-aioduct`, `rust-reqwest`, `rust-ureq`).

use heck::{ToPascalCase, ToSnakeCase};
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
use super::transport::schema_model_type;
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

/// Target Rust backend shaping async/sync signatures, `Client` generics, and
/// WebSocket connection runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::generators::rust) enum WebsocketBackend {
    Aioduct,
    Reqwest,
    Ureq,
}

impl WebsocketBackend {
    fn is_async(self) -> bool {
        match self {
            Self::Aioduct | Self::Reqwest => true,
            Self::Ureq => false,
        }
    }

    fn has_http_error(self) -> bool {
        match self {
            Self::Aioduct | Self::Reqwest => true,
            Self::Ureq => false,
        }
    }
}

/// `src/websocket.rs` with one typed client per channel, plus `src/websocket_runtime.rs`.
pub(in crate::generators::rust) fn files(
    backend: WebsocketBackend,
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    channels: &[Channel<'_>],
    header: &str,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let any_json = channels
        .iter()
        .any(|channel| channel.uses_format(WireFormat::Json));
    let any_messagepack = channels
        .iter()
        .any(|channel| channel.uses_format(WireFormat::MessagePack));
    let any_multi = channels.iter().any(Channel::is_multi_format);

    let render_channels = || -> Result<String, SigilStitchError> {
        let mut file = FileSpec::builder("websocket.rs");
        file = file.add_code(sigil_quote!(Rust {
            pub use crate::websocket_runtime::Error;
        })?);
        if any_multi {
            file = file.add_type(wire_format_enum()?);
        }
        for channel in channels {
            file = file.add_type(channel_client(backend, ir, config, channel)?);
        }
        file.build()?.render(100)
    };
    let channels_body = render_channels().map_err(|source| {
        GeneratorError::emission(ArtifactKind::Runtime, "WebSocket channels", source)
    })?;
    let runtime_body =
        render_websocket_runtime(backend, any_json, any_messagepack).map_err(|source| {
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

fn render_websocket_runtime(
    backend: WebsocketBackend,
    has_json: bool,
    has_messagepack: bool,
) -> Result<String, SigilStitchError> {
    let has_http = backend.has_http_error();
    let mut error_builder = TypeSpec::builder("Error", TypeKind::Enum)
        .visibility(Visibility::Public)
        .doc("Why a WebSocket channel could not connect, send, or receive.")
        .annotate(AnnotationSpec::new("derive").arg("Debug"))
        .annotate(AnnotationSpec::new("non_exhaustive"));
    if has_http {
        error_builder = error_builder.add_variant(
            EnumVariantSpec::builder("Http")
                .doc("Building or sending the HTTP upgrade request failed.")
                .positional_payload(TypeName::qualified("crate::runtime::error", "Error"))
                .build()?,
        );
    }
    error_builder = error_builder
        .add_variant(
            EnumVariantSpec::builder("Handshake")
                .doc("The server did not complete the WebSocket handshake as requested.")
                .positional_payload(TypeName::primitive("String"))
                .build()?,
        )
        .add_variant(
            EnumVariantSpec::builder("WebSocket")
                .doc("The WebSocket connection failed.")
                .positional_payload(TypeName::qualified("tungstenite", "Error"))
                .build()?,
        );
    if has_json {
        error_builder = error_builder.add_variant(
            EnumVariantSpec::builder("Json")
                .doc("A JSON message payload could not be encoded or decoded.")
                .positional_payload(TypeName::qualified("serde_json", "Error"))
                .build()?,
        );
    }
    if has_messagepack {
        error_builder = error_builder.add_variant(
            EnumVariantSpec::builder("MessagePack")
                .doc("A MessagePack message payload could not be encoded or decoded.")
                .positional_payload(TypeName::qualified("crate::messagepack", "Error"))
                .build()?,
        );
    }
    let error_enum = error_builder
        .add_variant(
            EnumVariantSpec::builder("UnexpectedText")
                .doc("The server sent a text frame on a binary WebSocket channel.")
                .build()?,
        )
        .add_variant(
            EnumVariantSpec::builder("UnexpectedBinary")
                .doc("The server sent a binary frame on a text WebSocket channel.")
                .build()?,
        )
        .build()?;

    let header_module = match backend {
        WebsocketBackend::Aioduct => "aioduct",
        WebsocketBackend::Reqwest => "reqwest::header",
        WebsocketBackend::Ureq => "tungstenite::http",
    };
    let mut file = FileSpec::builder("websocket_runtime.rs")
        .header(sigil_quote!(Rust { #![allow(dead_code)] })?)
        .add_import(ImportSpec::named("std", "fmt"))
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
        .add_import(ImportSpec::named("tungstenite::handshake", "derive_accept_key"))
        .add_type(error_enum)
        .add_code(sigil_quote!(Rust {
            impl fmt::Display for Error {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    match self {
                        $if(has_http) {
                            Error::Http(e) => write!(f, "WebSocket upgrade request failed: {e}"),
                        }
                        Error::Handshake(e) => write!(f, "WebSocket handshake failed: {e}"),
                        Error::WebSocket(e) => write!(f, "WebSocket error: {e}"),
                        $if(has_json) {
                            Error::Json(e) => write!(f, "JSON message error: {e}"),
                        }
                        $if(has_messagepack) {
                            Error::MessagePack(e) => write!(f, "MessagePack message error: {e}"),
                        }
                        Error::UnexpectedText => {
                            f.write_str("unexpected text message on a binary WebSocket channel")
                        }
                        Error::UnexpectedBinary => {
                            f.write_str("unexpected binary message on a text WebSocket channel")
                        }
                    }
                }
            }

            impl std::error::Error for Error {
                fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                    match self {
                        $if(has_http) {
                            Error::Http(e) => Some(e),
                        }
                        Error::WebSocket(e) => Some(e),
                        $if(has_json) {
                            Error::Json(e) => Some(e),
                        }
                        $if(has_messagepack) {
                            Error::MessagePack(e) => Some(e),
                        }
                        Error::Handshake(_) | Error::UnexpectedText | Error::UnexpectedBinary => None,
                    }
                }
            }

            $if(has_json) {
                impl From<serde_json::Error> for Error {
                    fn from(e: serde_json::Error) -> Self {
                        Error::Json(e)
                    }
                }
            }

            $if(has_messagepack) {
                impl From<crate::messagepack::Error> for Error {
                    fn from(e: crate::messagepack::Error) -> Self {
                        Error::MessagePack(e)
                    }
                }
            }
        })?)
        .build()?
        .render(100)?;
    rendered.push('\n');
    rendered.push_str(HANDSHAKE_RS);
    rendered.push('\n');
    match backend {
        WebsocketBackend::Aioduct => {
            rendered.push_str(ASYNC_SOCKET_RUNTIME_RS);
            rendered.push('\n');
            rendered.push_str(AIODUCT_CONNECT_RS);
        }
        WebsocketBackend::Reqwest => {
            rendered.push_str(ASYNC_SOCKET_RUNTIME_RS);
            rendered.push('\n');
            rendered.push_str(REQWEST_CONNECT_RS);
        }
        WebsocketBackend::Ureq => {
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
    backend: WebsocketBackend,
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    channel: &Channel<'_>,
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
        builder = builder.add_method(send_method(backend, ir, config, channel, schema)?);
    }
    if let Some(schema) = channel.receives {
        builder = builder.add_method(receive_method(backend, ir, config, channel, schema)?);
    }

    builder.add_method(close_method(backend)?).build()
}

fn client_param(backend: WebsocketBackend) -> ParameterSpec {
    let ty = match backend {
        WebsocketBackend::Aioduct => TypeName::reference(type_application(
            TypeName::importable("crate::runtime::client", "Client"),
            vec![TypeName::primitive("R"), TypeName::primitive("C")],
        )),
        WebsocketBackend::Reqwest | WebsocketBackend::Ureq => {
            TypeName::reference(TypeName::importable("crate::runtime::client", "Client"))
        }
    };
    ParameterSpec::of("client", ty)
}

fn apply_connect_generics(
    backend: WebsocketBackend,
    mut builder: sigil_stitch::spec::fun_spec::FunSpecBuilder,
) -> Result<sigil_stitch::spec::fun_spec::FunSpecBuilder, SigilStitchError> {
    if backend.is_async() {
        builder = builder.is_async();
    }
    if backend == WebsocketBackend::Aioduct {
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
    backend: WebsocketBackend,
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
    backend: WebsocketBackend,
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
    schema: &str,
) -> Result<CodeBlock, SigilStitchError> {
    match format {
        WireFormat::MessagePack => {
            let encode = format!("encode_{}_into", schema.to_snake_case());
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
            let payload = serde_json::to_string(message)?;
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
    schema: &str,
) -> Result<CodeBlock, SigilStitchError> {
    match format {
        WireFormat::MessagePack => {
            let decode = format!("decode_{}_from", schema.to_snake_case());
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
                let decoded = crate::messagepack_runtime::decode(&payload, crate::messagepack::$N(decode))
                    .map_err(Error::from);
                Some(decoded)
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
            Some(serde_json::from_str(&payload).map_err(Error::from))
        }),
    }
}

fn send_method(
    backend: WebsocketBackend,
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    channel: &Channel<'_>,
    schema: &str,
) -> Result<FunSpec, SigilStitchError> {
    let is_async = backend.is_async();
    let model = schema_model_type(ir, config, schema);
    let body = if channel.is_multi_format() {
        let arms: Vec<CodeBlock> = channel
            .formats
            .iter()
            .map(|entry| {
                let variant = format_variant(entry.format);
                let expr = send_expr(is_async, entry.format, schema)?;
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
        send_expr(is_async, channel.formats[0].format, schema)?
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
    backend: WebsocketBackend,
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    channel: &Channel<'_>,
    schema: &str,
) -> Result<FunSpec, SigilStitchError> {
    let is_async = backend.is_async();
    let model = schema_model_type(ir, config, schema);
    let body = if channel.is_multi_format() {
        let arms: Vec<CodeBlock> = channel
            .formats
            .iter()
            .map(|entry| {
                let variant = format_variant(entry.format);
                let expr = receive_expr(is_async, entry.format, schema)?;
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
        receive_expr(is_async, channel.formats[0].format, schema)?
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

fn close_method(backend: WebsocketBackend) -> Result<FunSpec, SigilStitchError> {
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
    fn renders_typed_websocket_channel_client_for_all_rust_backends() {
        let channel = sample_channel();
        let ir = empty_ir();
        let config = RustGeneratorConfig::default();

        let aioduct = FileSpec::builder("websocket.rs")
            .add_type(
                channel_client(WebsocketBackend::Aioduct, &ir, &config, &channel)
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
                channel_client(WebsocketBackend::Reqwest, &ir, &config, &channel)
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
                channel_client(WebsocketBackend::Ureq, &ir, &config, &channel)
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
