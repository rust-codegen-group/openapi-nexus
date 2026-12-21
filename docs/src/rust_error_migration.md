# Migrating to a single Rust SDK error

Regenerate your Rust client and recompile its callers. The breaking change is
in the generated Rust interface, not the OpenAPI document or the HTTP wire
format. The same migration applies to `rust-aioduct`, `rust-reqwest` and
`rust-ureq`.

## Import the error by crate name

Each SDK exposes one non-generic error at the crate root. Convert the generated
crate name to PascalCase and append `Error`. For example:

```toml
[rust-aioduct]
crate_name = "inventory-api"
```

```rust
use inventory_api::InventoryApiError;
```

The generator uses the final package name, not the HTTP backend. If the
converted name does not start with a letter, it prepends `Sdk` (for example,
`42-pets` becomes `Sdk42PetsError`). If you rely on the default name derived
from the OpenAPI title, changing that title can also change the error type.
Pin `crate_name` to keep both names stable.

| Previous code | Replacement |
| --- | --- |
| `Result<T, GetItemError>` or `Result<T, ApiCallError>` | `Result<T, InventoryApiError>` |
| `use inventory_api::runtime::error::Error` | `use inventory_api::InventoryApiError` |
| Converting each operation error with `.into()` | Propagate with `?` or return the SDK error directly. |
| `ApiError<T>` inside an operation-specific status variant | Inspect `InventoryApiError::Http(response)` or borrow the payload with `error.body()`. |
| `GetItemError::Unexpected(response)` | Match `Some(Ok(ErrorBody::Unexpected))` on `error.body()` and read bytes from `error.raw_body()`. |
| `impl<E: Into<ApiCallError>> From<E> for AppError` | Implement `From<InventoryApiError>` once in the application. |

If an application calls several SDKs, give each one a separate application
error variant. For instance, `InventoryApiError` and `PaymentsApiError` can
be imported together without renaming either one. Generated SDKs do not
require `thiserror` or SNAFU.

## Match responses without erasing the body

In an SDK generated from the typed error responses example, the old
`CreateResourceError::Conflict` match becomes a match on the decoded payload:

```rust
use typed_error_responses_api::{ErrorBody, TypedErrorResponsesApiError};

fn is_create_conflict(error: &TypedErrorResponsesApiError) -> bool {
    matches!(error.body(), Some(Ok(ErrorBody::CreateResourceConflict(_))))
}
```

Use `error.status_code() == Some(409)` instead if any HTTP 409 should count,
even with a malformed body. `Some(Err(cause))` from `body()` means reading or
decoding the error response failed. You can still inspect the status and
headers. `raw_body()` returns `None` for an incomplete read, not an empty
slice. A transport failure without an HTTP error response returns `None`
from `body()`.

If distinct operation IDs normalize to the same Rust name (for example,
`getItem` and `get_item`), later response structs and error payload variants
receive numeric suffixes. This also applies across tags, so check explicit
response type imports when migrating such schemas.

`operation_id()` now returns `Option<&'static str>`. An `Operation` variant
adds the HTTP operation identifier to a failure such as a send error. Inspect
its `source` rather than matching the old per-operation `Transport` variant,
or call `is_transport()` and `is_timeout()` to check through that wrapper.
Include a wildcard arm when matching the non-exhaustive root error. See
[Generated Error Handling](rust_config.md#generated-error-handling) for a
complete multi-operation example.

## Optional transports and codecs

HTTP still defaults to JSON. If you enabled WebSocket channels or MessagePack
exports using a development build, replace `websocket::Error` and
`messagepack::Error` with the crate-root error too. For example, an
`inventory-api` SDK with MessagePack exports reports integer overflow as
`InventoryApiError::IntegerOutOfRange`. Only match variants for the protocols
your SDK enables. See [Transports and Wire Formats](transports_and_formats.md).

## Generator library users

Custom Rust backends using `generators::rust::common` must stop relying on
`emit_api::emit_error_enum`, `OpPlan::error_type`, `OpPlan::error_headers`,
`project_files::lib_rs_file` and the backend `runtime::runtime_files` helpers.
The SDK error, HTTP error header methods and response body variants now
belong to the whole crate. Use a built-in Rust generator for complete SDKs;
if maintaining a custom emitter, plan these names across all operations
before rendering individual API modules.
