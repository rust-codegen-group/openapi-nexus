# Transports and Wire Formats

OpenAPI Nexus generates a JSON HTTP SDK by default. Top-level `[http]`,
`[websocket]`, and `[messagepack]` sections in `openapi-nexus-config.toml` let
you enable MessagePack over HTTP, configure typed WebSocket channels (JSON,
MessagePack, or both on one endpoint), or export standalone MessagePack
`encode_*` / `decode_*` functions — independently of target-specific sections
such as `[rust-reqwest]`, `[rust-ureq]`, or `[rust-aioduct]`.

Every section composes orthogonally, and the generated crate includes only the
modules and dependencies needed by your active configuration.

The Rust examples use async calls (`rust-aioduct` or `rust-reqwest`). With
`rust-ureq`, omit `.await` on HTTP operations and WebSocket methods. For
example, `let mut records = RecordsChannel::connect(&client)?;` opens a
synchronous channel.

## Configuration

Declare transport and wire-format settings at the top level of
`openapi-nexus-config.toml`:

```toml
[global]
generators = ["rust-aioduct"]

[http]
enabled = true
formats = ["json", "messagepack"]

[messagepack]
exports = ["Record"]
unknown_fields = "ignore"

[websocket]
enabled = true

[websocket.channels.records]
path = "/ws/records"
sends = "Record"
receives = "Record"
formats = ["messagepack"]
subprotocols = { messagepack = "nexus.records.msgpack.v1" }

[websocket.channels.notifications]
path = "/ws/notifications"
sends = "Status"
receives = "Status"
# Omitting `formats` defaults to `["json"]`.
subprotocols = { json = "nexus.status.json.v1" }

[websocket.channels.hybrid]
path = "/ws/hybrid"
sends = "Record"
receives = "Record"
formats = ["messagepack", "json"]
subprotocols = { messagepack = "nexus.hybrid.msgpack.v1", json = "nexus.hybrid.json.v1" }

[rust-aioduct]
crate_name = "my-sdk"
```

HTTP operations, channel methods and exported codecs in this configuration
return the same [SDK error](rust_config.md#generated-error-handling),
`my_sdk::MySdkError`. Match protocol failures directly on that type; a
standalone codec does not require a transport error conversion.

### Options reference

| Section | Key | Default | Description |
| --- | --- | --- | --- |
| `[http]` | `enabled` | `true` | Emit HTTP API operations and client runtime |
| `[http]` | `formats` | `["json"]` | Enabled HTTP wire formats: `["json"]`, `["json", "messagepack"]`, or `["messagepack"]` |
| `[websocket]` | `enabled` | `true` | Emit typed WebSocket channel clients for configured channels |
| `[websocket.channels.<name>]` | `path` | required | WebSocket upgrade path starting with `/` |
| `[websocket.channels.<name>]` | `sends` / `receives` | optional (at least one) | OpenAPI component schema names for outbound and inbound messages |
| `[websocket.channels.<name>]` | `formats` | `["json"]` | Ordered list of wire formats offered during the handshake |
| `[websocket.channels.<name>]` | `subprotocols` | required | Map from every enabled format to a unique RFC 9110 `Sec-WebSocket-Protocol` token |
| `[messagepack]` | `exports` | `[]` | OpenAPI component schemas exported as public `encode_<schema>` / `decode_<schema>` functions |
| `[messagepack]` | `unknown_fields` | `"ignore"` | Policy for undeclared map keys on closed objects and tagged union cases: `"ignore"` or `"reject"` |

`formats` always uses array syntax (`formats = [...]`), and every WebSocket
channel explicitly maps each enabled format in `subprotocols = { ... }` to a
distinct `Sec-WebSocket-Protocol` token so client and server negotiate the wire
format unambiguously on shared paths.

### Common setups

| Setup | Configuration | Generated output |
| --- | --- | --- |
| JSON HTTP SDK (default) | Default `[http]` (`enabled = true`, `formats = ["json"]`) | Standard HTTP APIs and models |
| JSON + MessagePack HTTP SDK | `[http] formats = ["json", "messagepack"]` | HTTP APIs with JSON and MessagePack negotiation, plus shared models |
| MessagePack-only HTTP SDK | `[http] formats = ["messagepack"]` | MessagePack HTTP APIs and models |
| Standalone MessagePack exports | `[http] enabled = false` + `[messagepack] exports = [...]` | Selected models and public `encode_*` / `decode_*` functions with minimal dependencies |
| WebSocket-only client | `[http] enabled = false` + `[websocket.channels.*]` | Transport client, typed WebSocket channels, and models |
| Full multi-transport SDK | `[http]` + `[websocket]` + `[messagepack]` | Shared models served by HTTP APIs, WebSocket channels, and standalone exports |

## HTTP Content Negotiation

When `[http] formats` includes `"messagepack"`, operations declaring
`application/msgpack`, `application/vnd.msgpack`, `application/x-msgpack`, or
`*/*+msgpack` in OpenAPI `requestBody` or `responses` gain typed MessagePack
support:

- **Request body selection:**
  - When an operation accepts only MessagePack, the primary method encodes
    MessagePack directly.
  - When an operation accepts both JSON and MessagePack, the primary method
    sends JSON and a typed `<method>_msgpack` sibling sends MessagePack if
    both formats are enabled. With `formats = ["messagepack"]`, the primary
    method uses the MessagePack schema for both requests and responses.
- **Response preference and dispatch:**
  - `Accept` lists the success representations. If no success response
    declares content, it uses `default`, then typed error responses as a
    last resort. When a contributing status offers both formats, use
    `with_response_format(ResponseFormat::...)` to change their order
    independently of the request body. A colliding operation name receives
    a numeric suffix, starting with `with_response_format_2`.
  - A caller-supplied `Accept` header parameter overrides the generated
    preference rather than adding a second `Accept` value.
  - On operations using MessagePack, both success and typed error bodies
    check the response `Content-Type`, including statuses that declare only
    `text/plain` or another single format. Repeated or mismatched fields are
    rejected. A missing field selects JSON when declared, otherwise the sole
    declared format. A rejected error response retains its status, headers and
    bytes, with `UnexpectedContentType` as the body error. Bodyless
    responses (`204`, `205`, `304`, `HEAD`) skip decoding, as do exact
    success statuses without content even when `2XX` declares a body.

```rust
use my_sdk::apis::DefaultApi;
use my_sdk::messagepack::ResponseFormat;
use my_sdk::runtime::client::Client;

// Send JSON (primary method) and accept JSON or MessagePack back.
let resp = DefaultApi::new(&client).create_record(&record).await?;

// Send MessagePack via the typed sibling.
let resp = DefaultApi::new(&client).create_record_msgpack(&record).await?;

// Send JSON while preferring a MessagePack response via `Accept`.
let resp = DefaultApi::new(&client)
    .with_response_format(ResponseFormat::MessagePack)
    .create_record(&record)
    .await?;
```

## WebSocket Channels

Each `[websocket.channels.<name>]` entry generates a typed channel client
(`<Name>Channel` in `crate::websocket` for Rust) with `connect`, `subprotocol`,
direction-scoped `send` / `receive` methods matching `sends` and `receives`,
and `close`.

- **Strict subprotocol handshake:** `connect` sends `Sec-WebSocket-Protocol` in
  `formats` order and verifies HTTP `101`, `Upgrade`, `Connection`,
  `Sec-WebSocket-Accept`, and that the server selects one of the offered
  tokens. No extensions are offered, so any server-selected extension fails
  the handshake.
- **Frame types and lifecycle:** JSON travels in UTF-8 text frames and
  MessagePack travels in binary frames; mismatched frame kinds return
  `MySdkError::UnexpectedText` or `MySdkError::UnexpectedBinary`. Fragmented RFC 6455
  frames, automatic `Ping`/`Pong` replies, closing handshakes, and TLS
  preservation across `http://`, `https://`, `ws://`, and `wss://` base URLs
  are handled by the generated runtime.
- **Client-initiated close:** `close()` sends the close frame without waiting
  for the peer. On channels with `receive()`, continue reading until `None`
  to observe the peer's reply or detect an abrupt disconnect.

```rust
use my_sdk::websocket::{HybridChannel, NotificationsChannel, RecordsChannel, WireFormat};

// Single-format MessagePack channel (binary frames).
let mut records = RecordsChannel::connect(&client).await?;
assert_eq!(records.subprotocol(), "nexus.records.msgpack.v1");
records.send(&record).await?;
if let Some(reply) = records.receive().await {
    let reply = reply?;
}
records.close().await?;

// Default JSON channel (`formats` omitted -> `["json"]`, text frames).
let mut notifications = NotificationsChannel::connect(&client).await?;
notifications.send(&status).await?;

// Multi-format channel: offer all configured subprotocols, or pin one format.
let mut hybrid = HybridChannel::connect(&client).await?;
match hybrid.format() {
    WireFormat::MessagePack => { /* server selected nexus.hybrid.msgpack.v1 */ }
    WireFormat::Json => { /* server selected nexus.hybrid.json.v1 */ }
}

let mut json_only = HybridChannel::connect_with_format(&client, WireFormat::Json).await?;
```

### Custom HTTP clients and TLS

`rust-reqwest` uses HTTP/1.1 for WebSocket upgrades. `Client::new` creates a
separate HTTP/1.1 client so normal HTTP requests can still use HTTP/2.
`Client::with_client` reuses your custom client for both transports. If your
server negotiates HTTP/2 over TLS, configure a separate client for upgrades
with the same trust and proxy settings:

```rust
let upgrades = reqwest::Client::builder().http1_only().build()?;
let client = Client::with_client(http_client, base_url).with_websocket_client(upgrades);
```

For a WebSocket-only crate, pass the HTTP/1.1 client directly to
`Client::with_client`. With `rust-ureq`, WebSocket connections use the base URL
and authenticator but not the HTTP agent. Secure connections use rustls with
WebPKI roots and do not change the process-wide crypto provider.

## Standalone MessagePack Exports

Disable HTTP and list component schema names under `[messagepack] exports` to
generate a lightweight crate containing only the reached models and their
`encode_<schema>` / `decode_<schema>` functions:

```toml
[http]
enabled = false

[messagepack]
exports = ["Record"]
unknown_fields = "ignore" # or "reject"

[rust-aioduct]
crate_name = "my-wire-types"
```

```rust
use my_wire_types::messagepack::{decode_record, encode_record};

let bytes = encode_record(&record)?;
let decoded = decode_record(&bytes)?;
```

- `unknown_fields = "ignore"` (default) skips undeclared map keys on closed
  objects and tagged union cases while still validating markers and nesting
  depth.
- `unknown_fields = "reject"` fails with `MyWireTypesError::UnknownField` on
  undeclared keys for closed objects and tagged union cases. Import the error
  from `my_wire_types`, not from its `messagepack` module.
- Objects with typed `additionalProperties` store extra keys in
  `additional_properties` under both settings.

## MessagePack Schema and Wire Rules

MessagePack encoding and decoding apply the following contract to every schema
reached by `[messagepack] exports`, MessagePack HTTP operations, or
MessagePack WebSocket channels:

- **Objects:** Encoded as named-key UTF-8 maps. The same [Rust field types](rust_config.md#model-fields)
  apply to JSON and MessagePack. `Nullable::Null` writes `nil` for a required
  nullable field. `OptionalNullable::Missing` omits the key, whereas
  `OptionalNullable::Null` writes the key with `nil`. A non-nullable typed
  field rejects `nil` even when the key may be omitted. Typed
  `additionalProperties` entries reject collisions with declared fields. Rust
  writes dictionary entries in ascending key order with `hashmap` (default)
  or `btreemap`, and in insertion order with `indexmap`. See the Rust
  [dictionary order settings](rust_config.md#dictionary-order).
- **Scalars and containers:** Typed arrays, string-keyed maps, booleans, UTF-8
  strings, finite floating-point numbers (`f32`/`f64`), native MessagePack
  binary (`bin` for `type: string, format: binary`), and interoperable safe
  integers (`[-(2^53 - 1), 2^53 - 1]` intersected with the target integer
  width).
- **Enums, aliases, and unions:** String and safe-integer enums, local `$ref`
  aliases, and internally tagged discriminated unions with unique required
  string tags and closed case objects.
- **Wire safety:** Single-pass streaming over `rmp` in Rust with bounded
  nesting depth (`64`), bounds-checked length prefixes, reserved marker
  (`0xc1`) rejection, duplicate map-key rejection, and trailing-byte rejection.

## Generator Support

| Generator | `[http] formats` | `[websocket]` | `[messagepack] exports` | Notes |
| --- | --- | --- | --- | --- |
| `rust-aioduct` | `["json"]`, `["json", "messagepack"]`, `["messagepack"]` | Async JSON, MessagePack, and multi-format channels | Supported | WebSocket upgrades run over `aioduct` with `aioduct.runtime = "tokio"` (default); streaming MessagePack uses `rmp` |
| `rust-reqwest` | `["json"]`, `["json", "messagepack"]`, `["messagepack"]` | Async JSON, MessagePack, and multi-format channels | Supported | WebSocket upgrades run over `reqwest` HTTP/1.1 (`Client::new` configures an HTTP/1.1 WebSocket client; custom clients can override via `with_websocket_client`); streaming MessagePack uses `rmp` |
| `rust-ureq` | `["json"]`, `["json", "messagepack"]`, `["messagepack"]` | Synchronous JSON, MessagePack, and multi-format channels | Supported | WebSocket channels run synchronously over `tungstenite` + `rustls` (reusing `Client` base URL and `Authenticator`, without requiring `ureq` when `[http] enabled = false`); streaming MessagePack uses `rmp` |
| Other generators | `["json"]` (default) | — | — | Shared top-level `[http]`, `[websocket]`, and `[messagepack]` config contract for upcoming backend and language adoption |
