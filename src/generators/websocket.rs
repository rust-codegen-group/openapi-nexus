//! Shared planning for WebSocket channel bindings declared in top-level
//! `[websocket]` configuration. Each channel specifies an endpoint path,
//! message schemas, enabled wire formats, and one `Sec-WebSocket-Protocol`
//! token per enabled format.

use std::collections::BTreeSet;

use heck::ToPascalCase;

use crate::config::{WebSocketChannelConfig, WebSocketConfig, WireFormat};
use crate::generators::messagepack::Plan;
use crate::ir::types::IrSpec;

/// One enabled wire format and its required `Sec-WebSocket-Protocol` token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChannelFormat<'a> {
    pub(crate) format: WireFormat,
    pub(crate) subprotocol: &'a str,
}

/// A validated channel whose MessagePack-enabled schemas are planned MessagePack roots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Channel<'a> {
    pub(crate) name: &'a str,
    pub(crate) path: &'a str,
    /// Enabled formats in handshake preference order (always non-empty).
    pub(crate) formats: Vec<ChannelFormat<'a>>,
    pub(crate) sends: Option<&'a str>,
    pub(crate) receives: Option<&'a str>,
}

impl Channel<'_> {
    pub(crate) fn uses_format(&self, format: WireFormat) -> bool {
        self.formats.iter().any(|entry| entry.format == format)
    }

    pub(crate) fn is_multi_format(&self) -> bool {
        self.formats.len() > 1
    }
}

fn is_valid_subprotocol_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// Validate each configured channel and plan any MessagePack message schemas.
/// Diagnostics name the channel and, for schemas, the direction.
pub(crate) fn plan_channels<'a>(
    plan: &mut Plan<'a>,
    ir: &'a IrSpec,
    config: &'a WebSocketConfig,
) -> Result<Vec<Channel<'a>>, String> {
    if !config.enabled {
        return Ok(Vec::new());
    }
    let mut identifiers = BTreeSet::new();
    config
        .channels
        .iter()
        .map(|(name, binding)| plan_channel(plan, ir, name, binding, &mut identifiers))
        .collect()
}

fn plan_channel<'a>(
    plan: &mut Plan<'a>,
    ir: &'a IrSpec,
    name: &'a str,
    binding: &'a WebSocketChannelConfig,
    identifiers: &mut BTreeSet<String>,
) -> Result<Channel<'a>, String> {
    let context = |err: String| format!("WebSocket channel {name:?}: {err}");
    let type_stem = name.to_pascal_case();
    if type_stem.is_empty()
        || !type_stem.starts_with(|c: char| c.is_ascii_alphabetic())
        || !type_stem.bytes().all(|b| b.is_ascii_alphanumeric())
        || !identifiers.insert(type_stem)
    {
        return Err(context(
            "the name must map to a unique ASCII identifier starting with a letter".into(),
        ));
    }
    if !binding.path.starts_with('/') {
        return Err(context(format!(
            "path {:?} must start with '/'",
            binding.path
        )));
    }
    if binding.sends.is_none() && binding.receives.is_none() {
        return Err(context(
            "declare at least one of `sends` or `receives`".into(),
        ));
    }
    if binding.formats.is_empty() {
        return Err(context("`formats` must not be empty".into()));
    }

    let mut seen_formats = BTreeSet::new();
    let mut seen_tokens = BTreeSet::new();
    let mut formats = Vec::with_capacity(binding.formats.len());
    for &format in &binding.formats {
        if !seen_formats.insert(format) {
            return Err(context(format!(
                "duplicate format {:?} in `formats`",
                format.as_str()
            )));
        }
        let Some(subprotocol) = binding.subprotocols.get(&format).map(String::as_str) else {
            return Err(context(format!(
                "missing required `subprotocols` entry for format {:?}",
                format.as_str()
            )));
        };
        if !is_valid_subprotocol_token(subprotocol) {
            return Err(context(format!(
                "subprotocol {subprotocol:?} for format {:?} must be a single non-empty HTTP token",
                format.as_str()
            )));
        }
        if !seen_tokens.insert(subprotocol) {
            return Err(context(format!(
                "duplicate subprotocol {subprotocol:?}; each format on a channel must use a distinct Sec-WebSocket-Protocol token"
            )));
        }
        formats.push(ChannelFormat {
            format,
            subprotocol,
        });
    }
    for &extra_format in binding.subprotocols.keys() {
        if !seen_formats.contains(&extra_format) {
            return Err(context(format!(
                "subprotocol declared for format {:?}, which is not listed in `formats`",
                extra_format.as_str()
            )));
        }
    }

    let uses_messagepack = seen_formats.contains(&WireFormat::MessagePack);
    let mut plan_direction =
        |direction: &str, schema: Option<&'a str>| -> Result<Option<&'a str>, String> {
            let Some(schema) = schema else {
                return Ok(None);
            };
            let Some((key, found)) = ir.schemas.get_key_value(schema) else {
                return Err(context(format!(
                    "{direction}: unknown component schema {schema:?}"
                )));
            };
            if !found.is_component {
                return Err(context(format!(
                    "{direction}: unknown component schema {schema:?}"
                )));
            }
            if uses_messagepack {
                let origin = format!("WebSocket channel {name:?} ({direction})");
                let planned = plan
                    .require_with_origin(schema, &origin)
                    .map_err(|err| context(format!("{direction}: {err}")))?;
                Ok(Some(planned))
            } else {
                Ok(Some(key.as_str()))
            }
        };
    let sends = plan_direction("sends", binding.sends.as_deref())?;
    let receives = plan_direction("receives", binding.receives.as_deref())?;
    Ok(Channel {
        name,
        path: &binding.path,
        formats,
        sends,
        receives,
    })
}
