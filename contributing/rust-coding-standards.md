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

- **One error type per crate.** A crate that defines errors has exactly one
  SNAFU error enum. Add variants for distinct failures, not separate public
  or private error types for modules, operations or entry points. A package's
  binary must reuse its library's error type.
- Name it after the owning Cargo package in UpperCamelCase plus `Error`.
  For `openapi-nexus`, the target name is `OpenApiNexusError`.
- **Use the standard `Result<T, E>` directly.** Spell out the error type in
  every signature. Never define or re-export a `Result` alias, even a private
  or renamed one such as `LoadResult<T>` or `StitchResult<T>`.
- Represent normal outcomes as domain values. Use `Option<T>` for expected
  absence when the caller needs no explanation, and `Result<T, E>` for a
  failure the caller must distinguish or handle. Invalid input, rendering
  failures and ordinary I/O errors must not panic or silently produce empty
  output. Reserve panics for tests and violated programmer invariants.
- Keep dependency failures in `source`. Use SNAFU context to identify the
  input, operation or artifact instead of flattening the error to a string.

For example, a read failure owns its path, but a successful read need not
allocate a second copy. `with_context` builds that context only on error:

```rust
use std::io;
use std::path::{Path, PathBuf};

use snafu::{ResultExt, Snafu};

#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum OpenApiNexusError {
    #[snafu(display("failed to read {}: {source}", path.display()))]
    ReadSpec { path: PathBuf, source: io::Error },
}

pub fn read_spec(path: &Path) -> Result<String, OpenApiNexusError> {
    std::fs::read_to_string(path).with_context(|_| ReadSpecSnafu {
        path: path.to_owned(),
    })
}
```

This is the target design, not an additional wrapper to introduce alongside
the [existing errors](../src/error.rs). The [current library](../src/lib.rs)
exposes several errors. Treat these and existing result aliases as migration
work, not precedent. When consolidating them, check both library and binary
targets, including private definitions and re-exports. Review public signature
changes explicitly and migrate unrelated packages separately.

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
