//! WebSocket-specific cases of the crate's SDK error. Transport and payload
//! codecs propagate their own variants directly, without protocol wrappers.

use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::sigil_quote;
use sigil_stitch::type_name::TypeName;

use super::RustBackend;

pub(in crate::generators::rust) fn variants(
    backend: RustBackend,
) -> Result<CodeBlock, SigilStitchError> {
    let tungstenite = match backend {
        RustBackend::Aioduct | RustBackend::Reqwest => "tokio_tungstenite::tungstenite",
        RustBackend::Ureq => "tungstenite",
    };
    let socket_error = TypeName::qualified(tungstenite, "Error");
    let sync = backend == RustBackend::Ureq;
    sigil_quote!(Rust {
        $C(super::super::runtime::doc("The server did not return HTTP 101 Switching Protocols.")?)
        HandshakeStatus { status: u16 },
        $C(super::super::runtime::doc("A required WebSocket handshake header was missing or invalid, or the server sent unsolicited extensions.")?)
        HandshakeHeader { name: &'static str },
        $C(super::super::runtime::doc("The server must select exactly one offered subprotocol. A non-text header is recorded as None.")?)
        HandshakeSubprotocol { offered: Vec<String>, selected: Vec<Option<String>> },
        $C(super::super::runtime::doc("The WebSocket connection failed.")?)
        WebSocket($T(socket_error)),
        $C(super::super::runtime::doc("The server sent a text frame on a binary WebSocket channel.")?)
        UnexpectedText,
        $C(super::super::runtime::doc("The server sent a binary frame on a text WebSocket channel.")?)
        UnexpectedBinary,
        $if(sync) {
            WebSocketTlsConfiguration(rustls::Error),
            WebSocketTlsServerName(rustls::pki_types::InvalidDnsNameError),
            WebSocketTlsConnection(rustls::Error),
            WebSocketScheme,
            WebSocketMissingHost,
            WebSocketAuthHeaderName(tungstenite::http::header::InvalidHeaderName),
            WebSocketAuthHeaderValue(tungstenite::http::header::InvalidHeaderValue),
            WebSocketSubprotocolHeader(tungstenite::http::header::InvalidHeaderValue),
            WebSocketHandshakeInterrupted,
        }
    })
}

pub(in crate::generators::rust) fn display_arms(
    backend: RustBackend,
) -> Result<CodeBlock, SigilStitchError> {
    let sync = backend == RustBackend::Ureq;
    sigil_quote!(Rust {
        Self::HandshakeStatus { status } => write!(f, "WebSocket handshake failed: expected status 101, got {status}"),
        Self::HandshakeHeader { name } => write!(f, "WebSocket handshake failed: invalid, missing or unsolicited {name} header"),
        Self::HandshakeSubprotocol { offered, selected } => {
            write!(f, "WebSocket handshake failed: expected subprotocol in {offered:?}, server selected ")?;
            if selected.is_empty() {
                f.write_str("none")?;
            }
            for (index, value) in selected.iter().enumerate() {
                if index != 0 {
                    f.write_str(", ")?;
                }
                match value {
                    Some(protocol) => write!(f, "{protocol:?}")?,
                    None => f.write_str("<non-utf8>")?,
                }
            }
            Ok(())
        },
        Self::WebSocket(e) => write!(f, "WebSocket error: {e}"),
        Self::UnexpectedText => f.write_str("unexpected text message on a binary WebSocket channel"),
        Self::UnexpectedBinary => f.write_str("unexpected binary message on a text WebSocket channel"),
        $if(sync) {
            Self::WebSocketTlsConfiguration(e) => write!(f, "WebSocket TLS configuration failed: {e}"),
            Self::WebSocketTlsServerName(e) => write!(f, "invalid WebSocket TLS server name: {e}"),
            Self::WebSocketTlsConnection(e) => write!(f, "WebSocket TLS connection failed: {e}"),
            Self::WebSocketScheme => f.write_str("unsupported WebSocket URL scheme"),
            Self::WebSocketMissingHost => f.write_str("WebSocket URL is missing a host"),
            Self::WebSocketAuthHeaderName(e) => write!(f, "invalid WebSocket auth header name: {e}"),
            Self::WebSocketAuthHeaderValue(e) => write!(f, "invalid WebSocket auth header value: {e}"),
            Self::WebSocketSubprotocolHeader(e) => write!(f, "invalid WebSocket subprotocol header: {e}"),
            Self::WebSocketHandshakeInterrupted => f.write_str("WebSocket handshake interrupted"),
        }
    })
}

pub(in crate::generators::rust) fn source_arms(
    backend: RustBackend,
) -> Result<CodeBlock, SigilStitchError> {
    let sync = backend == RustBackend::Ureq;
    sigil_quote!(Rust {
        Self::WebSocket(e) => Some(e),
        Self::HandshakeStatus { .. } | Self::HandshakeHeader { .. } | Self::HandshakeSubprotocol { .. }
        | Self::UnexpectedText | Self::UnexpectedBinary => None,
        $if(sync) {
            Self::WebSocketTlsConfiguration(e) | Self::WebSocketTlsConnection(e) => Some(e),
            Self::WebSocketTlsServerName(e) => Some(e),
            Self::WebSocketAuthHeaderName(e) => Some(e),
            Self::WebSocketAuthHeaderValue(e) | Self::WebSocketSubprotocolHeader(e) => Some(e),
            Self::WebSocketScheme | Self::WebSocketMissingHost | Self::WebSocketHandshakeInterrupted => None,
        }
    })
}
