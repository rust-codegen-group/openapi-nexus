//! Configuration file structure for TOML deserialization

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use serde::Deserialize;

use super::global_config::GlobalConfig;
use super::transport::{HttpConfig, MessagePackConfig, TransportConfig, WebSocketConfig};
use crate::codegen::GeneratorType;

/// Configuration file structure (for deserialization from TOML)
#[derive(Debug, Clone, Default)]
pub struct ConfigFile {
    /// Global settings
    pub global: GlobalConfig,
    /// Target-independent transport and wire-format settings (`[http]`, `[websocket]`, `[messagepack]`)
    pub transport: TransportConfig,
    /// Generator-specific configurations stored as TOML tables
    pub generators: HashMap<GeneratorType, toml::value::Table>,
}

impl<'de> Deserialize<'de> for ConfigFile {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{Error, MapAccess, Visitor};

        struct ConfigFileVisitor;

        impl<'de> Visitor<'de> for ConfigFileVisitor {
            type Value = ConfigFile;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a TOML table")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut global = None;
                let mut http: Option<HttpConfig> = None;
                let mut websocket: Option<WebSocketConfig> = None;
                let mut messagepack: Option<MessagePackConfig> = None;
                let mut generators = HashMap::new();

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "global" => {
                            if global.is_some() {
                                return Err(A::Error::duplicate_field("global"));
                            }
                            global = Some(map.next_value()?);
                        }
                        "http" => {
                            if http.is_some() {
                                return Err(A::Error::duplicate_field("http"));
                            }
                            http = Some(map.next_value()?);
                        }
                        "websocket" => {
                            if websocket.is_some() {
                                return Err(A::Error::duplicate_field("websocket"));
                            }
                            websocket = Some(map.next_value()?);
                        }
                        "messagepack" => {
                            if messagepack.is_some() {
                                return Err(A::Error::duplicate_field("messagepack"));
                            }
                            messagepack = Some(map.next_value()?);
                        }
                        _ => {
                            // All other keys are treated as generator configs
                            let generator = GeneratorType::from_str(&key).map_err(|e| {
                                A::Error::custom(format!("Invalid generator name '{}': {}", key, e))
                            })?;
                            let table = map.next_value::<toml::value::Table>()?;
                            generators.insert(generator, table);
                        }
                    }
                }

                Ok(ConfigFile {
                    global: global.unwrap_or_default(),
                    transport: TransportConfig {
                        http: http.unwrap_or_default(),
                        websocket: websocket.unwrap_or_default(),
                        messagepack: messagepack.unwrap_or_default(),
                    },
                    generators,
                })
            }
        }

        deserializer.deserialize_map(ConfigFileVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{UnknownFieldsPolicy, WireFormat};

    #[test]
    fn deserializes_orthogonal_top_level_transport_sections() {
        let cfg: ConfigFile = toml::from_str(
            r#"
            [global]
            generators = ["rust-aioduct"]

            [http]
            enabled = true
            formats = ["json", "messagepack"]

            [websocket]
            enabled = true

            [websocket.channels.my_records0]
            path = "/v1/ws0"
            sends = "Record"
            receives = "Record"
            formats = ["messagepack"]
            subprotocols = { messagepack = "records.v1.msgpack" }

            [websocket.channels.my_records1]
            path = "/v1/ws1"
            receives = "Record"
            subprotocols = { json = "records.v1.json" }

            [messagepack]
            exports = ["Record"]
            unknown_fields = "reject"

            [rust-aioduct]
            crate_name = "my-sdk"
            "#,
        )
        .expect("config file parses");

        assert!(cfg.transport.http.enabled);
        assert_eq!(
            cfg.transport.http.formats,
            vec![WireFormat::Json, WireFormat::MessagePack]
        );
        assert!(cfg.transport.websocket.enabled);
        assert_eq!(cfg.transport.websocket.channels.len(), 2);
        assert_eq!(
            cfg.transport.websocket.channels["my_records1"].formats,
            vec![WireFormat::Json]
        );
        assert_eq!(cfg.transport.messagepack.exports, vec!["Record"]);
        assert_eq!(
            cfg.transport.messagepack.unknown_fields,
            UnknownFieldsPolicy::Reject
        );
        assert_eq!(
            cfg.generators[&GeneratorType::RustAioduct]["crate_name"].as_str(),
            Some("my-sdk")
        );
    }
}
