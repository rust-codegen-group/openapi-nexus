# Rust Generator Configuration

All three Rust backends support the top-level `[http]`, `[websocket]`, and
`[messagepack]` settings described in [Transports and Wire Formats](transports_and_formats.md).
HTTP and WebSocket calls are asynchronous in `rust-aioduct` and `rust-reqwest`
and synchronous in `rust-ureq`. Set `[messagepack] enabled = true` to generate
synchronous standalone codecs for every supported component schema. HTTP and
WebSocket payloads do not require this switch.

Use `[rust-aioduct.aioduct]` for aioduct-specific features.

## HTTP parameter names

An operation can use a Rust keyword as a query or header name. For example,
`type` appears as `r#type` in Rust but is sent as `type`. Query keys retain
literal quotes, backslashes and percent signs before URL encoding. Passing
`None` omits an optional parameter. For array queries, `rust-aioduct` and
`rust-reqwest` send a comma-separated value; `rust-ureq` repeats the key.

## Generated Error Handling

Import the SDK's error from the crate root. Its name is the final crate name in
PascalCase followed by `Error`. For example, `typed-error-responses-api` exports
`TypedErrorResponsesApiError`. The same non-generic type works with `?` across
HTTP operations, WebSocket channels and standalone MessagePack codecs. Only
enabled capabilities contribute variants. The SDK implements `Display` and
`std::error::Error` without an error-derive dependency.

For example, an `aioduct` client can propagate errors from two operations
without converting or discarding a decoded response body:

```rust
use typed_error_responses_api::{
    TypedErrorResponsesApiError, apis::ResourcesApi, models::CreateResourceRequest,
};

async fn run_workflow<R: aioduct::RuntimePoll, C: aioduct::ConnectorSend>(
    api: &ResourcesApi<'_, R, C>,
    request: &CreateResourceRequest,
) -> Result<(), TypedErrorResponsesApiError> {
    api.create_resource(request).await?;
    api.check_no_success_body().await?;
    Ok(())
}
```

### Inspecting an HTTP failure

For clients with HTTP operations, `operation_id()` identifies the originating
operation when known. `is_transport()` and `is_timeout()` also check failures
wrapped in `Operation { operation_id, source }`. A non-success HTTP response
uses `Http(Box<HttpFailure>)` instead. `status_code()`, `headers()` and
`raw_body()` expose its metadata and bytes. `body()` distinguishes three cases:

| `body()` | Meaning |
| --- | --- |
| `Some(Ok(body))` | Inspect the borrowed `ErrorBody` payload. Its typed variants identify the operation and response case. |
| `Some(Err(cause))` | Reading or decoding the body failed. The status and headers are still available. |
| `None` | There is no HTTP error response to inspect, for example when sending failed. |

```rust
use typed_error_responses_api::{ErrorBody, TypedErrorResponsesApiError};

fn report(error: &TypedErrorResponsesApiError) {
    match error.body() {
        Some(Ok(ErrorBody::CreateResourceServerError(server))) => {
            eprintln!("{} (retryable: {})", server.message, server.retryable);
        }
        Some(Err(cause)) => eprintln!("invalid error body: {cause}"),
        _ => eprintln!("{error}"),
    }
}
```

`raw_body()` returns `None` when the transport could not read the complete
body, `Some(&[])` for an empty response, and the original bytes even when
decoding fails. `is_transport()` and `is_timeout()` inspect the underlying
read failure too. On aioduct, `Send` retains the native `aioduct::SendError`
and its request URL. `source()` exposes the underlying `aioduct::Error` one
level further down the chain.

When no declared response matches, `body()` returns
`Some(Ok(ErrorBody::Unexpected))`. This variant carries no data. Read the
original bytes from `error.raw_body()` instead.

`ErrorBody` is response data, not a second error type. Borrow the whole
`HttpFailure` with `error.response()`. If you own the `Http` variant, call
`response.into_body()` on its payload to take the decoded body or decoding
error without cloning. This consumes the response, including the metadata.

When matching the `#[non_exhaustive]` SDK error or `ErrorBody` directly,
include a wildcard arm for future variants. Inspect underlying causes with
`std::error::Error::source()` rather than parsing messages.
See [response headers](response_headers.md) and the
[Rust error migration guide](rust_error_migration.md).

## Model fields

`required` controls whether the key must be present. Nullability controls which
values it accepts. The three Rust generators use the same field types for JSON
and [MessagePack](transports_and_formats.md), including in inline tagged variants:

| Property | Rust type | Key absent | Explicit `null` / `nil` | Non-null value |
| --- | --- | --- | --- | --- |
| Required, non-nullable | `T` | Error | Error | `v` |
| Required, nullable | `Nullable<T>` | Error | `Nullable::Null` | `Nullable::Value(v)` |
| Optional, non-nullable | `Option<T>` | `None` | Error | `Some(v)` |
| Optional, nullable | `OptionalNullable<T>` | `OptionalNullable::Missing` | `OptionalNullable::Null` | `OptionalNullable::Value(v)` |

Import `Nullable` and `OptionalNullable` from the generated crate's `runtime`
module. For an optional nullable string, these assignments produce different
requests:

```rust
use generated_sdk::runtime::OptionalNullable;

request.note = OptionalNullable::Missing; // omit the key
request.note = OptionalNullable::Null;    // "note": null
request.note = OptionalNullable::Value("ready".into()); // "note": "ready"
```

`Missing` is the default for `OptionalNullable`. It cannot be serialized as
a standalone value. A nullable array (`Nullable<Vec<T>>`) is distinct from an
array with nullable elements (`Vec<Nullable<T>>`). The same rule applies to
dictionary values. Required fields keep named aliases; an optional reference
to a nullable alias uses `OptionalNullable` around its non-null payload.
In an adjacently tagged enum, the outer tag and a payload property of the same
name are independent.

**Upgrading from 0.3.3:** Replace `None` for required nullable fields with
`Nullable::Null` and `Some(v)` with `Nullable::Value(v)`. For optional nullable
fields, choose `Missing` or `Null` explicitly and wrap supplied values in
`OptionalNullable::Value`. A present optional non-nullable field now decodes as
`T` rather than `Option<T>`: a `null` string is an error, not an omitted key.
Unconstrained JSON and explicitly raw union types can themselves hold `null`;
the field keeps this supplied value instead of silently dropping it.

In a natively tagged enum, numeric fields may precede the discriminator, even
when a dependency enables `serde_json`'s `arbitrary_precision` feature. For
example, `{"value":2.5,"kind":"a"}` and `{"kind":"a","value":2.5}` decode
identically. A typed `f64` still has ordinary floating-point precision; enabling
this feature does not turn it into an arbitrary-precision decimal.
Clients that already depend on `serde_json` use its parser for buffered numbers.
Crates without that dependency use Rust's `FromStr` when a caller supplies such
numbers through Serde, so the last bit can differ from an external parser's
rounding. This fallback rejects non-finite results at the field's own precision:
for example, `1e39` fits in `f64` but overflows `f32`. No extra dependency is
required.

When compatible `allOf` object members share a key that one member declares
required and nullable, the composed Rust record exposes its fields directly
instead of flattening competing members. This includes aliases and nested
`allOf` objects. The key must be present, but it accepts `null` only if every
declaration permits it. The base model keeps its original optionality.

Field names use Rust snake case. Keywords such as `box` and `try` become
`r#box` and `r#try`. Names that Rust cannot escape, such as `self`, get a
usable alternative. For example, `self` and `self_` become `self_` and
`self_2` in the same record. JSON keys and multipart names retain their
original spelling. Custom Rust transports can use `emit_multipart_parts` with
the complete part list to match the request model's collision handling.

## Dictionary order

`map_type` selects the Rust representation of `additionalProperties` dictionaries,
including nested maps, HTTP payloads and `additional_properties` on records.
JSON objects have no standard key order. Choose the mode that matches the API:

| `map_type` | Generated type | JSON output for keys inserted as `z, a, b` | MessagePack output |
| --- | --- | --- | --- |
| `"hashmap"` (default) | `std::collections::HashMap<String, T>` | Unspecified | `a, b, z` |
| `"indexmap"` | `indexmap::IndexMap<String, T>` | `z, a, b` | `z, a, b` |
| `"btreemap"` | `std::collections::BTreeMap<String, T>` | `a, b, z` | `a, b, z` |

For example, if the server assigns columns in the order it receives choices,
preserve insertion order:

```toml
[rust-aioduct]
map_type = "indexmap"
```

For deterministic ascending string keys instead, set `map_type = "btreemap"`
or pass `--generator-config rust-aioduct.map_type=btreemap`. `BTreeMap` needs
no additional crate. The same settings work under `[rust-reqwest]` and
`[rust-ureq]`.

Changing modes changes public Rust types. Use `Default::default()` for an empty
dictionary or collect entries from an ordered iterator. Converting an existing
`HashMap` cannot recover its original insertion order. Ordering applies within
each dictionary, not to the placement of declared struct fields relative to
extra keys or to arbitrary JSON values.

If you construct `RustGeneratorConfig` directly in Rust, add
`map_type: Default::default()` to exhaustive struct literals to keep `HashMap`.
Omitting `map_type` keeps the default `HashMap`.

Standalone MessagePack codecs use the same setting. With HTTP disabled,
`[messagepack] enabled = true` discovers all supported components; no
`indexmap` dependency is added if none of the emitted types uses a dictionary.

In `indexmap` mode the generated crate uses `indexmap` 2 with `serde` and
`std` (for the default hasher). JSON clients use `serde_json` 1.0.113 or newer
with `preserve_order` so that selecting a union member and removing its tag
keep the remaining keys in order. That feature alone does not order a
`HashMap`. If you set `workspace_deps = "full"`, enable
these features at the workspace root, and enable `utoipa/indexmap` if using
utoipa schemas.

## Untagged Union Deserialization

Untagged unions keep their existing typed variants and untagged serialization.
Deserialization selects members using the shared IR's JSON shapes, required wire
keys, finite scalar values (including numeric and boolean enums), nested arrays
and maps, and productive recursive references. This prevents an earlier member
with an unconstrained Rust integer field from swallowing a later member's payload.
Repeated recursive checks reuse results within one member-selection pass, without
changing candidate order or sharing cached results across decoded values.

### `untagged_union_strategy`

| Value | Generated API and behavior |
| --- | --- |
| `"firstMatch"` (default) | Keep typed variants; select the first structural match in schema order, preferring concrete members to opaque fallbacks. |
| `"strict"` | Keep the same typed API; reject multiple concrete matches before deserializing any member. Use an opaque fallback only when no concrete member matches. |
| `"raw"` | Explicitly replace each untagged union with an untagged enum containing only `Raw(serde_json::Value)`. Preserve known, ambiguous, unmatched, and null JSON without typed selection. |

Both typed policies reject unmatched values. After selection, the chosen member
is deserialized once; its errors (including nested strict-union errors) propagate
instead of being hidden by another member or an opaque fallback. Structural
matching is not a full JSON Schema validator: formats, bounds, and other validation
keywords are not selection rules, and native Serde decoding can still reject a
selected payload. Serialization does not add schema validation.

The typed enum does not gain synthetic `Raw` or `Null` variants. Explicitly nullable
use-site expressions use `Nullable<Union>`; decode a standalone nullable
union through `Nullable<Union>` as well. As before, a named union's root nullable
flag alone does not change its Rust enum or automatically wrap references to it.
Explicit `raw` changes the union's Rust API, so callers
construct and match `Union::Raw(value)` rather than typed variants. It does not
change tagged unions or turn ordinary models into raw JSON.

```toml
[rust-reqwest]
untagged_union_strategy = "strict"
```

The same setting works for `rust-ureq` and `rust-aioduct`, or as a CLI override:

```sh
openapi-nexus generate --input api.yaml --output sdk --generators rust-reqwest \
  --generator-config rust-reqwest.untagged_union_strategy=raw
```

Typed decoding retains the selected member's declared payload, not arbitrary
unknown fields. Dictionary/additional-property representation and multi-member
`allOf` behavior are unchanged. Choose `raw` when the full JSON must be retained.

For small unions of named records with a fixed set of fields, the decoder can
match fields in bounded slots rather than allocating a JSON object and copying
its keys. It still checks all relevant fields before decoding one member.
Nested values may need buffering. Repeated JSON keys use the final value, just
as in the general object matcher.

For unions of named dictionaries with finite integer values that all fit the
same `i64` or `u64` type, the decoder can build one typed map and move it into
the selected variant. Selection checks the final value of every key. An empty
map matches every such dictionary, so `firstMatch` chooses the first and
`strict` rejects ambiguity. Mixed types and potentially out-of-range values
keep the general matcher so a selected decoder's errors still propagate.

## Inferred Tagged Unions

For inferred internal or adjacent tags that can be absent, have multiple
spellings, or otherwise cannot be represented by a fixed Serde tag, the Rust
generators select a member using the shared [Union Wire Contract](union_wire_contract.md).
They check the full JSON object before decoding the selected member once. For
an adjacent tag, the payload codec sees only the value under the content key.
On write, the selected member keeps its explicit label; an omitted label
remains omitted, and a schema-permitted `null` remains a supplied value.

`tagged_union_strategy` controls these generalized inferred unions, separately
from `untagged_union_strategy`:

| Value | Behavior |
| --- | --- |
| `firstMatch` (default) | Use the first structurally matching concrete member in schema order. An opaque fallback is considered only if no concrete member matches. |
| `strict` | Error if more than one concrete member matches. |
| `raw` | Generate `Raw(serde_json::Value)` and bypass member selection and conversion. |

For example, pass `--generator-config rust-aioduct.tagged_union_strategy=strict`
to `generate`, or set `tagged_union_strategy = "strict"` under `[rust-aioduct]`.
The same setting works with `rust-reqwest` and `rust-ureq`. The existing
compatibility path still handles distinct fixed required adjacent tags and
internal tags where the native codec can own the discriminator. Those paths
do not claim full authored-shape checks. Explicit discriminator mappings and
external tags keep their existing codecs.

Generalized unions may expose the discriminator on the enum variant and the
remaining object as a separate payload. If the native payload already owns the
tag and retains its full state, it remains the owner. A composed payload that
cannot carry the tag faithfully without duplication or loss keeps its
projected object as `serde_json::Value`. Both the assembled union and the
standalone payload preserve explicit `null` for required nullable fields.
Additional-property restrictions are checked
independently in each authored object, before projection. These checks are
structural selection rules, not full JSON Schema validation.

For an inferred internal tag, the generator can dispatch directly when a
required string label excludes every other branch and the complete object
shape is proven from the required scalar fields. This works in any key order.
Extra keys or unproven constraints use the general matcher; a tag by itself
never overrides the structural checks. No configuration change is needed.

## Full Example

```toml
[rust-reqwest]
crate_name = "my-api-client"
workspace_mode = true
workspace_deps = "workspace_version"
untagged_union_strategy = "firstMatch"

[rust-reqwest.extra_derives.structs]
derives = ["PartialEq", "Eq"]

[rust-reqwest.extra_derives.enums]
derives = ["Hash"]

[rust-reqwest.extra_derives.unions]
derives = ["PartialEq"]

[rust-reqwest.extra_derives.response_structs]
derives = ["PartialEq"]

[rust-reqwest.extra_derives.per_type.MySpecialSchema]
derives = ["Default"]

[rust-reqwest.utoipa]
enabled = true
dependency = '{ version = "6" }'
```

## Options Reference

### `crate_name` / `package_name`

Override the generated crate name. It defaults to the spec title converted to
kebab-case. The example below also names the SDK error `MyApiClientError`.
Set this explicitly to keep imports stable if the spec title changes.

```toml
crate_name = "my-api-client"
```

### `workspace_mode`

When `true`, the generated `Cargo.toml` uses `version.workspace = true` and `edition.workspace = true` instead of inline values. Also emits `[lints] workspace = true`.

```toml
workspace_mode = true
```

### `workspace_deps`

Controls how dependencies are declared in the generated `Cargo.toml`.

| Mode | Behavior |
|------|----------|
| `"explicit"` (default) | Inline version specs: `serde = { version = "1", features = ["derive"] }` |
| `"workspace_version"` | Workspace with features: `serde = { workspace = true, features = ["derive"] }` |
| `"full"` | Fully delegated: `serde.workspace = true` |

```toml
workspace_deps = "workspace_version"
```

In `workspace_version` mode, the generated crate adds the features it needs
but inherits each dependency's default features from `[workspace.dependencies]`.
To disable defaults, set `default-features = false` in the workspace root.
Cargo rejects that setting in a Rust 2024 member if the workspace enables
defaults or specifies only a version. For example, for async WebSocket clients:

```toml
[workspace.dependencies]
tokio-tungstenite = { version = "0.29", default-features = false }
futures-util = { version = "0.3", default-features = false }
```

### `extra_derives`

Add custom derive macros to generated types. Each category targets a different schema kind:

- `structs` — object schemas
- `enums` — string and integer enums
- `unions` — tagged and untagged unions (including explicit raw wrappers)
- `response_structs` — per-operation response type wrappers

```toml
[rust-reqwest.extra_derives.structs]
derives = ["PartialEq", "Eq"]
dependencies = { fake = '"2"' }
```

The `dependencies` field adds entries to the generated `Cargo.toml`.
For untagged unions, the emitter owns Serde implementations and, when enabled,
utoipa implementations. Equivalent short, crate-qualified, and absolute derive
paths (such as `Deserialize`, `serde::Deserialize`, and `::serde::Deserialize`)
do not add conflicting implementations.

### `extra_derives.per_type`

Target a specific schema by name:

```toml
[rust-reqwest.extra_derives.per_type.UserProfile]
derives = ["Default", "Hash"]
```

### `utoipa`

Native [utoipa](https://github.com/juhaku/utoipa) integration for OpenAPI schema generation at runtime.

```toml
[rust-reqwest.utoipa]
enabled = true
dependency = '{ version = "6" }'
```

When enabled:

- Structs, string enums, integer enums, intersections, and aliases get `#[derive(utoipa::ToSchema)]`
- Tagged unions (internal/adjacent) and untagged unions get manual `impl utoipa::PartialSchema + ToSchema` using `OneOfBuilder` (the derive macro doesn't support these patterns)
- The `utoipa` crate is added to generated `Cargo.toml` using the `dependency` spec
- Variant schemas for internal/adjacent tagged unions are emitted as standalone files (not inlined) so they can be referenced by `PartialSchema`

The `dependency` field accepts any valid TOML inline table or string that would appear after `utoipa = ` in Cargo.toml. If omitted, defaults to `"*"`.

You do NOT need to add `utoipa::ToSchema` to `extra_derives` when using this config. The `[utoipa]` section handles everything, including the cases where the derive macro cannot be used.

### `aioduct` (rust-aioduct only)

Configure aioduct-specific dependency features for the generated crate. This section only applies to the `rust-aioduct` generator.

```toml
[rust-aioduct.aioduct]
version = "0.2"
runtime = "tokio"
tls = "rustls-ring"
compression = ["gzip", "brotli", "zstd"]
features = ["tracing", "http3"]
```

All fields are optional. Defaults: `runtime = "tokio"`, `tls = "rustls-ring"`, no compression, no extra features. The `json` feature is always included.

#### `version`

Override the aioduct version requirement. Defaults to `"0.2"`.

#### `runtime`

Which async runtime to use. One of:

| Value | Description |
|-------|-------------|
| `"tokio"` (default) | Tokio runtime |
| `"smol"` | smol runtime |
| `"compio"` | compio (io_uring) runtime |

#### `tls`

TLS backend selection:

| Value | Description |
|-------|-------------|
| `"rustls-ring"` (default) | rustls with ring crypto |
| `"rustls-aws-lc-rs"` | rustls with AWS-LC crypto |
| `"false"` | Disable TLS (HTTP-only) |

#### `compression`

List of decompression codecs to enable. Valid values: `"gzip"`, `"brotli"`, `"zstd"`, `"deflate"`.

```toml
compression = ["gzip", "zstd"]
```

#### `features`

Pass-through feature flags appended to the aioduct dependency. Use this for features not covered by the structured fields above (e.g., `"tracing"`, `"otel"`, `"http3"`, `"hickory-dns"`, `"doh"`, `"dot"`, `"blocking"`, `"tower"`).

```toml
features = ["tracing", "http3", "blocking"]
```

When top-level `[websocket]` channels are configured, `rust-aioduct` uses `runtime = "tokio"` (the default) to drive upgraded WebSocket connections.
