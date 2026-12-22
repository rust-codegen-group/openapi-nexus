# Rust generated-client tests

These are standalone consumer test projects, not tests of the generator crate.
Their ordinary Cargo manifests depend on freshly generated clients through path
dependencies. Test source is checked in as Rust files; no Rust test invokes Cargo,
assembles another test program, or changes a generated manifest.

Register shared suites as Cargo `[[test]]` targets in each backend manifest.
For HTTP suites, place the backend entry points beside the shared `cases.rs`
so they can use `mod cases;` with normal Rust module resolution. Import local
HTTP fixtures from the `test_server` library. Do not override module paths
with Rust attributes or include source files as text.

## Run

From the repository root:

```bash
just golden-rust::test          # all three backends
just golden-rust::test-aioduct  # one backend
```

The recipe uses the public CLI to generate fixture crates into the backend's
ignored `generated/` directory, then runs `cargo test --locked` for that
consumer project. The `ordered_maps` target runs separately with the
`rust-ordered-maps` feature so that its `serde_json/preserve_order` dependency
does not change the default suite. The aioduct project also checks JSON feature combinations.
Each run inherits the active toolchain, `RUSTFLAGS`, Cargo settings,
and test concurrency settings. Generated client files are never edited.

The recipes share `target/rust-clients/` with Rust golden builds across all
three backends, unless `CARGO_TARGET_DIR` is set. The generator itself still
uses the root workspace's normal target directory. Each consumer keeps its own
manifest and lockfile. To rerun tests after preparation without regenerating
clients, use `just golden-rust::test-prepared aioduct`.

After generation, the project can be used directly from Cargo or an IDE:

```bash
just golden-rust::prepare aioduct
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/rust-clients}" \
  cargo test --locked --manifest-path tests/generated-clients/rust/aioduct/Cargo.toml --test nested_nullable
```

Add or change generation cases in the [Rust fixture plan](fixtures.txt). The
plan selects each output's backends, input, config profile, and overrides. The
in-process registration check (`cargo test --workspace --test rust_generation rust_client_fixture_plan::`
from the repository root) requires the planned paths to match the generated path
dependencies in each checked-in Cargo manifest. Cargo itself validates dependency
package names and the lockfiles when running the native consumers.

Regenerate after changing the generator or a fixture. Preparation generates into
a sibling staging directory and replaces the managed `generated/` tree only
once all of that backend's crates are ready. Do not edit ignored generated
clients to make a test pass.

## Coverage

| Fixture | Checks |
| --- | --- |
| `typed-error-responses` | SDK error propagation, operation IDs, HTTP metadata, distinct typed response bodies for shared schemas, error sources, success dispatch and layout |
| `nested-nullable` | Seven shared HTTP decoding cases per backend, including strict controls and invalid-body preservation |
| `rust-model-fields` | Required nullable keys, keyword and colliding field names in structs and inline variants, and multipart field access |
| `rust-request-parameters` | Captured request targets and headers for keywords, quotes, backslashes, percent signs, optional parameters and repeated versus comma-separated arrays |
| `rust-ordered-maps` & `rust-btree-maps` | Key sequences in JSON requests, responses and typed errors, tagged and buffered unions, nested `allOf` dictionaries, MessagePack ordering, required and duplicate keys, and utoipa dictionary schemas |
| `rust-error-payload-shapes` | Compiles as a dev-dependency of every consumer project, retaining the previous composite-payload compile checks |
| `rust-union-policies` | Structural member selection, recursive and opaque branches, and raw untagged unions |
| `rust-inferred-tagged-wire` | Wire-preserving discriminator state, composed tag ownership, nested unions, and independent first-match, strict, and raw tagged policies |
| `messagepack-exports` & `messagepack-exports-reject-unknown` | Standalone codecs for all supported components (`[messagepack] enabled = true`, `[http] enabled = false`), streaming `rmp` encodings, both `unknown_fields` policies, non-finite floats, length bombs, depth limits and fuzzing across all three Rust backends |
| `http-messagepack` | JSON/MessagePack HTTP content negotiation (`[http] formats = ["json", "messagepack"]`), `<method>_msgpack` siblings, response-format preference, and typed error decoding across `rust-aioduct`, `rust-reqwest`, and `rust-ureq` |
| `http-websocket` | Same schema shared across standalone codecs, HTTP, and strict `Sec-WebSocket-Protocol` channels (MessagePack, JSON-only default, and dual-format negotiated channels) across `rust-aioduct`, `rust-reqwest`, and `rust-ureq` |
| `utoipa-messagepack` | Authentic `utoipa 6` OpenAPI export paired with an independent `rmp-serde` oracle across exports, HTTP, and WebSocket transports across `rust-aioduct`, `rust-reqwest`, and `rust-ureq` |

The clients propagate `TypedErrorResponsesApiError` across operations with `?`.
The reqwest project also checks integration with thiserror and Snafu. The
`http-websocket` tests use one `HttpWebsocketFixtureError` return type for
standalone MessagePack, WebSocket and HTTP calls in the same function.

The root `just test-all` and `just coverage-lcov` cover the generator workspace,
not these projects. CI runs a separate Rust Client Tests matrix, and `just ci`
includes `just golden-rust::test`. Golden comparison and all-golden compilation
remain separate checks. JVM consumer tests have their own Gradle projects under
`tests/generated-clients/jvm/` and run through `just golden-jvm::test`.
