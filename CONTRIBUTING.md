# Contributing to OpenAPI Nexus

Use stable Rust with rustfmt and Clippy, `just`, and `cargo-nextest` for the
workspace. Run commands from the repository root. Read the
[Rust coding standards](contributing/rust-coding-standards.md) for Rust changes and the
[code generation guide](contributing/code-generation.md) for generated output.

## Reproduce a generator bug

Reduce the input to a small, synthetic OpenAPI document. Keep the schema
relationships that trigger the bug; remove identifying names, URLs, examples
and metadata. Check the generated package names and comments as well.

For example, a required nullable field must accept `null` but reject a missing
key. Follow the [input](tests/fixtures/valid/rust-model-fields.yaml) through the
[snapshot registry](tests/golden_cases.tsv) to the [Rust consumer assertions](tests/generated-clients/rust/support/model_fields.rs).
These commands check different parts of that change:

```sh
cargo test --workspace --test snapshots rust_reqwest::test_rust_model_fields_golden -- --exact
just golden-rust::test-reqwest
```

The first compares generated files byte for byte. The second generates fresh
crates and runs the reqwest consumer. For shared Rust behavior, run all three
transports, not just reqwest.

## Verification

For Rust changes, run `just fmt-check`, `just clippy` and `just test-all`
(nextest plus doctests). Workspace tests do not run the standalone clients.
For changes to generated output, run `just golden-check` and both checks in
each affected row. Follow the language links for setup and fixture registration.
The snapshot suite checks [Rust, Go and JVM source layout](docs/src/golden_testing.md#rust-go-java-and-kotlin-source-layout)
even in update mode. `just fmt-check` checks the generator sources, not the SDKs.

| Consumer guide | Build or type-check snapshots | Test fresh clients |
| --- | --- | --- |
| [Rust](tests/generated-clients/rust/README.md) | `just golden-rust::build` | `just golden-rust::test` |
| [TypeScript](tests/generated-clients/typescript/README.md) | `just golden-typescript::build` | `just golden-typescript-clients::test` |
| [Go](tests/generated-clients/go/README.md) | `just golden-go::compile` | `just golden-go::test` |
| [Python](tests/generated-clients/python/README.md) | `just golden-python::ruff-check` and `just golden-python::compile` | `just golden-python-clients::test httpx` and `just golden-python-clients::test requests` |
| [Java](tests/generated-clients/jvm/README.md) | `just golden-java::build` | `just golden-jvm::test-java` |
| [Kotlin](tests/generated-clients/jvm/README.md) | `just golden-kotlin::build` | `just golden-jvm::test-kotlin` |

`just golden-build-all` covers the build column **and** the Go and Python
consumers. It does not run the other consumer suites. See the [Justfile](Justfile)
and [CI matrix](.github/workflows/ci.yml) for the full set of checks.

For MessagePack changes, also run [`just messagepack::test`](tests/generated-clients/messagepack/README.md).
It exchanges real messages between newly generated Rust, TypeScript and Python packages.

## Before opening a pull request

- Explain the observable change, including any difference between the generated
  API and the wire format. Mention affected backends and any unverified ones.
- For intentional output changes, [regenerate the affected snapshots](docs/src/golden_testing.md#updating-golden-files),
  review the diff and rerun comparison with `UPDATE_GOLDEN` unset.
- Update the relevant [book chapter](docs/src/SUMMARY.md) for user-visible
  behavior. Run `just book` for book edits (mdBook and `mdbook-mermaid-mmdr`)
  and `just doc-check` for Rust API documentation.
