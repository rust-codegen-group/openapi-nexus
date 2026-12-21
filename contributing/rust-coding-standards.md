# Rust coding standards

These conventions apply to handwritten Rust in the generator, fixture tools
and tests. The [workspace manifest](../Cargo.toml) sets edition 2024 and MSRV
1.90. Work on [stable](../rust-toolchain.toml); use `just msrv` to check the
minimum separately when changing language features or dependencies.

## Modules and imports

- Use normal Rust module resolution. **Do not use `#[path]`** or substitute
  `include!` to share handwritten source. Place a module beside its parent or
  expose a library. For shared integration test roots, use Cargo `[[test]]`
  targets as in the [Rust consumers](../tests/generated-clients/rust/README.md).
- Name imports and re-exports explicitly, including in integration tests.
  Glob imports such as `use super::*` are allowed only in unit tests.
- Keep helpers private to the owning module. Widen to `pub(super)` or
  `pub(crate)` before adding a public API.
- Document public behavior, errors and configuration defaults in English.
  Review changes to public structs, enum variants and trait signatures from
  the caller's side. Generated client APIs need the same scrutiny.

## Ownership and borrowing

- **Move or borrow instead of cloning.** Move a value to its last consumer.
  Borrow it when the owner still needs it. Do not use `.clone()`, `.to_owned()`
  or `.to_vec()` just to satisfy the borrow checker. For example, inspect an
  optional name with `name.as_deref()` instead of cloning an `Option<String>`.
- Deep-copy only when the new value must be independent or borrowing would
  make the design disproportionately complex. Explain why, especially inside
  per-schema and per-operation loops. Borrow `&IrSpec` and its schemas; build a
  local plan for a different use site rather than copying the graph.
- Prefer one owner over `Rc` or `Arc`. Use reference counting only for genuine
  shared ownership and explain the lifetime trade-off in review. Cloning a
  handle increments its reference count; it does not copy the payload.

## Function inputs and outputs

- **Borrow the data, not the container.** Prefer `&T`, `&[T]`, `&str` and
  `Option<&T>` over `&Box<T>`, `&Vec<T>`, `&String` and `&Option<T>` unless
  the function needs the container itself.
- Accept an iterator or `impl IntoIterator` for traversal-only library inputs.
  Use a slice for indexing or when it makes the interface simpler. Return an
  iterator for lazy consumption; return `Vec<T>` when it is already built or
  callers need ownership or random access.
- Prefer concrete inputs for internal helpers. Use `impl Into<T>` when several
  common caller types justify the added generic signature and inference cost.
- Use a named enum when a boolean literal hides a policy. For instance,
  `Strategy::Strict` tells the reader more than `true` and leaves room for
  [other selection strategies](../src/generators/union_wire.rs).

## Public enums and matching

- Mark extensible public enums `#[non_exhaustive]`. Keep an enum exhaustive
  when its variants form a closed set or all callers evolve together. Adding
  `#[non_exhaustive]` to an existing public enum can break downstream matches;
  review that as a compatibility change.
- **Match known variants by name**, including intentionally ignored variants.
  Group cases with `|` when they have the same behavior. Inside the defining
  crate, let the compiler flag new variants. Outside it, keep the required `_`
  arm for future variants of a non-exhaustive enum.
- For a single case, prefer `if let` or `let ... else` when the other variants
  genuinely do not matter. For dispatch, follow the explicit mapping in
  [GeneratorType::language](../src/codegen/generator_type.rs): a new backend
  should require a deliberate choice of language.

## Error handling

- **Choose the return type by caller contract.** Return `Option<T>` for
  expected absence when the caller needs no explanation, `T` directly when an
  operation is infallible by construction, and `Result<T, OpenApiNexusError>`
  for fallible operations in the `openapi-nexus` library and CLI binary.
  Generated target-language client code under `src/generators/*/runtime/` and
  emitted client error types follow each target language's own idioms;
  compile-time `build.rs` scripts and synthetic `fixture-generators/*` packages
  keep their own narrow boundaries.
- **Spell `Result<T, E>` directly.** Never define or re-export a `Result`
  alias, even a private or renamed one such as `LoadResult<T>` or
  `StitchResult<T>`.
- **Keep `OpenApiNexusError` value-typed (`Clone + Debug + PartialEq + Eq`).**
  Every public error type in `openapi-nexus` (`OpenApiNexusError` and its
  payload sub-enums) derives `Debug`, `Clone`, `PartialEq`, `Eq`, and
  `snafu::Snafu`, carries `#[non_exhaustive]`, and scopes SNAFU selectors to
  `#[snafu(visibility(pub(crate)))]` so selectors do not leak into the public
  API. Represent failures with owned structured payloads rather than string-only
  messages, opaque catch-alls (`Other`), erased `Box<dyn std::error::Error>`
  wrappers, or `Arc` wrappers added solely to imitate `Clone`; callers avoiding
  clones borrow `&OpenApiNexusError`. Use `PartialEq` to keep the taxonomy
  honest: if two semantically distinct failures compare equal, refine the
  structured taxonomy.
- **Extract foreign errors at crate boundaries.** Convert dependency errors
  (`std::io::Error`, `serde_json::Error`, `serde_norway::Error`,
  `toml::de::Error`, `sigil_stitch::error::SigilStitchError`, `semver::Error`,
  `serde_plain::Error`) into crate-owned value-typed payloads where they enter
  `openapi-nexus` so third-party error types stay out of public error
  signatures and downstream callers never rely on `downcast_ref`. Attach input,
  artifact, or path context lazily on failure without cloning on the success
  path.
- **Keep public subsystem sub-enums rare, self-contained, and payload-only.**
  Introduce `pub enum <Subsystem>Error` only when a subsystem (1) owns a
  self-contained pipeline or specification domain, (2) requires 5 or more
  distinct structured variants (1–4 variant failures live directly on
  `OpenApiNexusError`), and (3) stays strictly payload-only—reachable through
  an `OpenApiNexusError` variant and accessor, never as a standalone `pub fn`
  return type—while following the same value-typed contract.
- **Use the same error hierarchy internally, and separate control-flow
  outcomes.** Internal fallible functions return
  `Result<T, OpenApiNexusError>` (or `Result<T, <PublicSubEnum>>` within a
  subsystem). Name pure domain or control-flow outcomes (such as union wire
  selection or tag-conflict checks) `*Outcome`, `*Disposition`, or
  `*Rejection`—never `*Error` and never `impl std::error::Error`—embedding
  `OpenApiNexusError` when carrying a crate failure. Only when a foreign trait
  signature requires `std::error::Error` (such as a Serde `TryFrom` adapter),
  keep a minimal file-private adapter and convert it to a structured
  `OpenApiNexusError` before leaving that file.
- **Use `snafu` consistently across handwritten non-test Rust.** Derive
  `snafu::Snafu` instead of hand-writing `Display` and `std::error::Error` or
  returning `Result<_, String>` from `FromStr` and helper parsers.
- **Never panic on user input or I/O.** Invalid specifications, rendering
  failures, configuration errors, and ordinary I/O errors return `Result`
  rather than panicking or silently falling back to defaults. Reserve panics
  for tests and violated programmer invariants.

For example, a read failure extracts structured I/O metadata and owns its path
only on the error path, keeping `OpenApiNexusError` `Clone + PartialEq + Eq`
without copying `path` when reading succeeds:

```rust
use std::io;
use std::path::{Path, PathBuf};

use snafu::Snafu;

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct IoError {
    pub kind: io::ErrorKind,
    pub os_code: Option<i32>,
    pub message: String,
}

impl IoError {
    pub(crate) fn from_io(source: io::Error) -> Self {
        Self {
            kind: source.kind(),
            os_code: source.raw_os_error(),
            message: source.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Snafu)]
#[snafu(visibility(pub(crate)))]
#[non_exhaustive]
pub enum OpenApiNexusError {
    #[snafu(display("failed to read {}: {}", path.display(), io.message))]
    ReadSpec { path: PathBuf, io: IoError },
}

pub fn read_spec(path: &Path) -> Result<String, OpenApiNexusError> {
    std::fs::read_to_string(path).map_err(|source| OpenApiNexusError::ReadSpec {
        path: path.to_owned(),
        io: IoError::from_io(source),
    })
}
```

*Transitional note:* This is the target design, not an additional wrapper to
introduce alongside the [existing errors](../src/error.rs). While the
[current library](../src/lib.rs) converges onto the single value-typed
`OpenApiNexusError` model, legacy module error enums (`PipelineError`,
`GenerationFailure`, `ConfigError`, `ParseError`, `LowerError`,
`GeneratorError`, `WriteError`, and versioned `oas{30,31,32}` errors),
embedded foreign error fields, `LowerError::Other`, and `StitchResult` still
exist. New error types, variants, and call sites must follow the value-typed
rules above without adding competing error enums, new foreign error fields,
`Other` catch-alls, `SigilStitchError::Render` abuse, or `Result` aliases.
Review public signature consolidations explicitly and migrate unrelated
packages separately.

### Generated Rust SDK errors

The generator's own SNAFU hierarchy does not ship in generated SDKs. For each
Rust SDK, expose one non-generic, `#[non_exhaustive]` error enum at the crate
root. Use the final crate name in PascalCase plus `Error` (`orders-api` →
`OrdersApiError`). Use that same type across enabled transports and codecs;
do not export an `Error` alias or separate per-operation error types.

- Implement `Debug`, `Display` and `std::error::Error` without adding an
  error-derive dependency. Preserve underlying causes through `source()`.
  Keep failures structured, including in private helpers: neither `&str` nor
  `String` is an error type. Format messages only for diagnostics.
- Keep response payloads such as `ErrorBody` and `HttpFailure` as data, not
  additional implementations of `std::error::Error`. Preserve typed bodies
  and allow callers to inspect status, headers and raw bytes if decoding fails.
- Honor external trait signatures. For example, Serde implementations return
  `D::Error` or `S::Error`; SDK-owned operations return the named SDK error.

## Deterministic output and configuration

- Preserve declaration order when it affects selection or suffix allocation.
  Use a set for membership, not as the source of emission order. Where order
  is not semantic, choose a stable traversal for reproducible output.
- Keep keys, generated names and rendered syntax distinct. Pass typed facts
  between helpers rather than parsing generated text to recover a decision.
  See [code generation](code-generation.md) for the rendering boundary.
- Test configuration defaults and overrides without mutating process-wide
  environment variables. Respect the active toolchain and explicit settings
  such as `JAVA_HOME`. Do not pin a local installation path in a test. Update
  setup notes with any change to CI or local toolchain requirements.

## Test boundaries

Keep unit tests near the code. Extend an existing integration suite through
its `main.rs` rather than linking a new binary for every case:
[lowering](../tests/lowering/main.rs), [generation](../tests/generation/main.rs),
[rendering](../tests/rendering/main.rs), [Rust generation](../tests/rust_generation/main.rs)
or [snapshots](../tests/snapshots/main.rs). Keep `--workspace` on focused runs
so Cargo resolves the same features as the full suite.

Test parser, CLI configuration, fixture discovery and build logic in process.
For example, Cargo tests the [fixture discovery code](../build_support/fixture_discovery.rs)
directly; it does not need a test that starts a nested build.

For runtime behavior, use the [native consumer projects](../tests/generated-clients/)
against unmodified generated packages. Tests and helpers must not launch a
generator, compiler, shell script, build tool or another runner. Moving the
launcher to another language or crate does not change that boundary. Keep
orchestration in `just` and CI. Do not add Python scripts for repository
tooling or validation; native Python client tests remain supported.
