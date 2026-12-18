# Working on OpenAPI Nexus

OpenAPI 3.0, 3.1 and 3.2 lower to one `IrSpec`. Generators consume that IR,
build sigil-stitch specifications and return files to the writer. Test the
client a user receives, not just the Rust that produced it.

## Before editing or reviewing

- For Rust, follow the [coding standards](contributing/rust-coding-standards.md)
  for borrowing, enum matches and module layout. Never use `#[path]`, even in
  tests. Follow the [error rules](contributing/rust-coding-standards.md#error-handling):
  one value-typed SNAFU error hierarchy per crate, no `Result` aliases.
- Before adding, changing or reviewing error types, foreign-error boundary
  conversions or failure-recovery control flow, read
  [error-architecture.md](.agents/error-architecture.md).
- For generator changes, follow the [emission rules](contributing/code-generation.md)
  and check the [built-in registrations](src/generators/orchestrator.rs).
  Account for every registered backend affected by a shared change.
- Check the relevant [failure modes](.agents/defensive-patterns.md) before
  implementing a fix or reviewing a diff.
- Never close a pull request.

## Where to start

| Changing | Read first |
| --- | --- |
| Parsing, `$ref` resolution, lowering | [Architecture](docs/src/architecture.md), [IR reference](docs/src/ir_reference.md), [lowering passes](src/ir/lower/) |
| Union selection, tags, aliases or composition | [Union wire contract](docs/src/union_wire_contract.md), [shared planner](src/generators/union_wire.rs) |
| Authentication, request bodies or responses | [Auth](docs/src/auth.md), [multipart and binary](docs/src/multipart_and_binary.md), [response headers](docs/src/response_headers.md) |
| CLI and generator options | [Configuration](src/config/) and the relevant [generator chapter](docs/src/SUMMARY.md) |
| New backend, file layout or imports | [Adding a generator](docs/src/adding_a_generator.md), [generator registry](src/generators/registry.rs), [output paths](src/codegen/artifact_manifest.rs) |
| Fixtures, expected output or client tests | [Golden testing](docs/src/golden_testing.md), [case registry](tests/golden_cases.tsv), [consumer projects](tests/generated-clients/) |

## Verification

Run the focused test first. Use the [verification table](CONTRIBUTING.md#verification)
to select the affected builds and fresh-client tests. Update the owning book
chapter in the same change when users can observe a difference.

Keep tests in process or in native consumer projects. Only `just` and CI
entry points orchestrate generation, compilation and runners. Never add a
subprocess test harness or Python tooling script. If a test seems to require
one, stop and discuss the boundary before implementing it.
