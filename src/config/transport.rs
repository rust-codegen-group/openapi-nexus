//! Shared, target-independent transport and wire-format configuration.
//!
//! Top-level `[http]`, `[websocket]`, and `[messagepack]` tables keep protocol
//! and wire-format choices orthogonal to target language and library sections such as
//! `[rust-aioduct]`, `[rust-reqwest]`, or `[typescript-fetch]`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Supported wire payload formats across HTTP, WebSocket, and standalone MessagePack exports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WireFormat {
    /// UTF-8 JSON (`application/json`, `*/*+json`, WebSocket text frames).
    Json,
    /// Binary MessagePack (`application/msgpack`, `application/vnd.msgpack`,
    /// `application/x-msgpack`, `*/*+msgpack`, WebSocket binary frames).
    #[serde(rename = "messagepack")]
    MessagePack,
}

impl WireFormat {
    /// Canonical lowercase configuration name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::MessagePack => "messagepack",
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_json_formats() -> Vec<WireFormat> {
    vec![WireFormat::Json]
}

/// Top-level `[http]` transport configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpConfig {
    /// Whether to emit HTTP client APIs. Defaults to `true`.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Enabled HTTP payload formats. Omitting `formats` defaults to `["json"]`.
    #[serde(default = "default_json_formats")]
    pub formats: Vec<WireFormat>,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            formats: default_json_formats(),
        }
    }
}

impl HttpConfig {
    /// Whether `format` is enabled for HTTP operations.
    pub fn supports(&self, format: WireFormat) -> bool {
        self.enabled && self.formats.contains(&format)
    }
}

/// How a MessagePack decoder treats map keys not declared by the schema.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnknownFieldsPolicy {
    /// Skip undeclared keys, matching the generated JSON models.
    #[default]
    Ignore,
    /// Reject undeclared keys with `Error::UnknownField`.
    Reject,
}

/// Top-level `[messagepack]` wire-format configuration shared across standalone exports,
/// HTTP operations, and WebSocket channels.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessagePackConfig {
    /// Generate standalone codecs for every supported component schema.
    /// HTTP and WebSocket codecs are driven by their own format settings.
    #[serde(default)]
    pub enabled: bool,
    /// Policy for undeclared map keys on closed records and tagged union cases.
    #[serde(default)]
    pub unknown_fields: UnknownFieldsPolicy,
}

/// One configured WebSocket channel under `[websocket.channels.<name>]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebSocketChannelConfig {
    /// Endpoint path on the client's base URL, starting with `/`.
    pub path: String,
    /// OpenAPI component schema of messages the client sends.
    #[serde(default)]
    pub sends: Option<String>,
    /// OpenAPI component schema of messages the client receives.
    #[serde(default)]
    pub receives: Option<String>,
    /// Enabled wire formats for this channel, in handshake preference order.
    /// Omitting `formats` defaults to `["json"]`.
    #[serde(default = "default_json_formats")]
    pub formats: Vec<WireFormat>,
    /// Required `Sec-WebSocket-Protocol` token for each enabled format.
    #[serde(default)]
    pub subprotocols: BTreeMap<WireFormat, String>,
}

/// Top-level `[websocket]` transport configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebSocketConfig {
    /// Whether to emit configured WebSocket channels. Defaults to `true`
    /// (emits nothing when `channels` is empty).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Named channel bindings (`[websocket.channels.<name>]`).
    #[serde(default)]
    pub channels: BTreeMap<String, WebSocketChannelConfig>,
}

impl Default for WebSocketConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            channels: BTreeMap::new(),
        }
    }
}

/// Combined target-independent transport and wire-format settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportConfig {
    #[serde(default)]
    pub http: HttpConfig,
    #[serde(default)]
    pub websocket: WebSocketConfig,
    #[serde(default)]
    pub messagepack: MessagePackConfig,
}

impl TransportConfig {
    /// Returns the name of the first non-default top-level transport or
    /// wire-format section, or `None` when every option is at its baseline
    /// JSON-HTTP default.
    pub fn first_non_default_section(&self) -> Option<&'static str> {
        if self.http != HttpConfig::default() {
            return Some("http");
        }
        if self.websocket.enabled && !self.websocket.channels.is_empty() {
            return Some("websocket");
        }
        if self.messagepack != MessagePackConfig::default() {
            return Some("messagepack");
        }
        None
    }

    /// Whether every transport and wire-format setting matches the JSON-only HTTP default.
    pub fn is_default(&self) -> bool {
        self.first_non_default_section().is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_enabled_json_only_http_with_no_websocket_or_messagepack() {
        let cfg = TransportConfig::default();
        assert!(cfg.is_default());
        assert!(cfg.http.enabled);
        assert_eq!(cfg.http.formats, vec![WireFormat::Json]);
        assert!(cfg.websocket.enabled);
        assert!(cfg.websocket.channels.is_empty());
        assert!(!cfg.messagepack.enabled);
        assert_eq!(cfg.messagepack.unknown_fields, UnknownFieldsPolicy::Ignore);
    }

    #[test]
    fn omitting_formats_on_channel_defaults_to_json_only() {
        let ch: WebSocketChannelConfig = toml::from_str(
            r#"
            path = "/v1/ws"
            receives = "Event"
            subprotocols = { json = "app.v1.json" }
            "#,
        )
        .expect("channel parses");
        assert_eq!(ch.formats, vec![WireFormat::Json]);
        assert_eq!(
            ch.subprotocols.get(&WireFormat::Json).map(String::as_str),
            Some("app.v1.json")
        );
    }

    #[test]
    fn channel_rejects_singular_format_or_subprotocol_shorthands() {
        let err = toml::from_str::<WebSocketChannelConfig>(
            r#"
            path = "/v1/ws"
            receives = "Event"
            format = "messagepack"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("unknown field `format`"), "{err}");

        let err = toml::from_str::<WebSocketChannelConfig>(
            r#"
            path = "/v1/ws"
            receives = "Event"
            formats = ["messagepack"]
            subprotocol = "app.v1"
            "#,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("unknown field `subprotocol`"),
            "{err}"
        );
    }

    #[test]
    fn disabled_websocket_with_channels_does_not_count_as_active_transport() {
        let cfg = TransportConfig {
            websocket: WebSocketConfig {
                enabled: false,
                channels: BTreeMap::from([(
                    "events".into(),
                    WebSocketChannelConfig {
                        path: "/ws".into(),
                        sends: None,
                        receives: Some("Event".into()),
                        formats: vec![WireFormat::Json],
                        subprotocols: BTreeMap::from([(WireFormat::Json, "v1".into())]),
                    },
                )]),
            },
            ..Default::default()
        };
        assert!(cfg.is_default());
    }
}
