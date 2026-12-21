# OpenAPI Nexus

> OpenAPI 3.0 / 3.1 / 3.2 to multi-language code generator

[![CI](https://github.com/rust-codegen-group/openapi-nexus/actions/workflows/ci.yml/badge.svg)](https://github.com/rust-codegen-group/openapi-nexus/actions/workflows/ci.yml)
[![codecov](https://codecov.io/gh/rust-codegen-group/openapi-nexus/branch/main/graph/badge.svg)](https://codecov.io/gh/rust-codegen-group/openapi-nexus)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)
[![Rust](https://img.shields.io/badge/rust-1.90+-orange.svg)](https://www.rust-lang.org/)

OpenAPI Nexus transforms OpenAPI specifications into type-safe client libraries. Generated output is deterministic, compile-checked in CI, and tested byte-for-byte via golden tests.

## Language Support

| Language | Generator | HTTP Client | Status |
|----------|-----------|-------------|--------|
| TypeScript | `typescript-fetch` | fetch | Beta |
| Go | `go-http` | net/http | Beta |
| Rust | `rust-aioduct` | aioduct | Beta |
| Rust | `rust-reqwest` | reqwest | Beta |
| Rust | `rust-ureq` | ureq | Beta |
| Python | `python-httpx` | httpx | Beta |
| Python | `python-requests` | requests | Beta |
| Java | `java-okhttp` | OkHttp | Beta |
| Kotlin | `kotlin-okhttp` | OkHttp | Beta |

## Quick Start

### Install

**Shell installer (no Rust toolchain needed):**

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/rust-codegen-group/openapi-nexus/releases/download/0.3.3/openapi-nexus-installer.sh | sh
```

**Build from source:**

```bash
cargo install openapi-nexus
```

Requires Rust 1.90+.

### Generate

```bash
# TypeScript client
openapi-nexus generate -i spec.yaml -o output --generators typescript-fetch

# Go client
openapi-nexus generate -i spec.yaml -o output --generators go-http

# Rust client (aioduct)
openapi-nexus generate -i spec.yaml -o output --generators rust-aioduct

# Python client (httpx)
openapi-nexus generate -i spec.yaml -o output --generators python-httpx

# Java client
openapi-nexus generate -i spec.yaml -o output --generators java-okhttp

# Generate another target into its own directory
openapi-nexus generate -i spec.yaml -o output/go --generators go-http
openapi-nexus generate -i spec.yaml -o output/rust --generators rust-aioduct
```

Regenerating a Rust SDK from `main`? All operations now use one error named
after the generated crate, such as `inventory_api::InventoryApiError`.
See the [Rust error migration guide](docs/src/rust_error_migration.md) for
typed HTTP error bodies and application error conversions.

## Configuration

Configuration resolves in order: CLI args > environment variables (`OPENAPI_NEXUS_*`) > config file (`openapi-nexus-config.toml`) > defaults.

```bash
# Environment variables
export OPENAPI_NEXUS_INPUT="spec.yaml"
export OPENAPI_NEXUS_OUTPUT="generated"
export OPENAPI_NEXUS_GENERATORS="typescript-fetch"
```

Generator-specific options go in the config file:

```toml
[go-http]
module_path = "github.com/myorg/myproject/sdk"

[rust-aioduct]
crate_name = "inventory-api"
workspace_mode = true
workspace_deps = "workspace_version"

[rust-aioduct.extra_derives.structs]
derives = ["PartialEq"]

[rust-aioduct.extra_derives.enums]
derives = ["Hash"]

[rust-aioduct.utoipa]
enabled = true
dependency = '{ version = "6" }'

[rust-aioduct.aioduct]
compression = ["gzip", "zstd"]
features = ["tracing"]

[typescript-fetch]
emit_enum_constants = true
emit_type_guards = true
property_naming = "camelCase"
```

## How It Works

```
OpenAPI YAML/JSON → parse → lower to IR → CodeGenerator::generate(&IrSpec) → write
```

Parsing auto-detects OAS version (3.0, 3.1, 3.2). Lowering produces a version-agnostic `IrSpec`. Each generator receives the pre-lowered IR and uses [sigil-stitch](https://github.com/adamcavendish/sigil-stitch) for type-safe code emission.

## Documentation

Full documentation is available at the [project docs site](https://adamcavendish.github.io/openapi-nexus/).

Examples live under [`examples/`](examples/), including multipart file upload and raw binary body usage in [`examples/multipart-binary`](examples/multipart-binary/).

## Development

See [Contributing](CONTRIBUTING.md) for coding standards, a focused regression
test, and the native build and consumer checks for each generator.

```bash
# Run the Rust workspace tests (generated clients have separate suites)
cargo test --workspace

# Clippy (required before commit)
cargo clippy --workspace --all-targets --all-features -- -D warnings

# Update golden files after intentional output changes
just golden-update

# Compile-check generated output for all languages
just golden-build-all
```

### Workspace coverage

Run `just coverage` for a fresh summary, `just coverage-html` to generate and open
HTML, or `just coverage-lcov` for the same LCOV export as CI. Request multiple
formats in one invocation to run the workspace tests only once.

```bash
just coverage coverage-lcov    # Collect once, show the summary and write coverage/lcov.info
just coverage-report-html      # Write coverage/html/index.html without opening a browser
just coverage-report           # Show the summary again
just coverage-report-lcov      # Regenerate coverage/lcov.info
```

The `coverage-report*` commands reuse local profiles. They do not rebuild or run
tests. Run `just coverage` again after changing code or cleaning the profiles.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) at your option.
