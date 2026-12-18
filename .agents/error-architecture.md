# Error architecture for agents

Implementation and review reference for `openapi-nexus`'s value-typed error
model. Normative handwritten Rust rules live in the
[Rust coding standards](../contributing/rust-coding-standards.md#error-handling);
this document maps where each failure lives, how foreign errors convert at
crate boundaries, which legacy shapes are being retired, and what reviewers
must verify.

## Placement decision table

Choose the representation from the role of the failure:

| Role | Representation | Naming | `std::error::Error` |
| --- | --- | --- | --- |
| General or small domain failure (1–4 variants) | Direct variant on `OpenApiNexusError` (e.g., config validation, emission failure, `Io(IoError)`) | Variant on `OpenApiNexusError` | Via `OpenApiNexusError` |
| Self-contained pipeline/spec subsystem (5+ structured variants) | Public `#[non_exhaustive]` payload-only sub-enum on `OpenApiNexusError` + accessor (internal helpers within that subsystem may return `Result<T, <Subsystem>Error>`) | `pub enum <Subsystem>Error` | Yes (`snafu::Snafu`) |
| Multi-target generation report entry | Plain structured report record pairing `GeneratorType` with `OpenApiNexusError` inside `GenerationReport.failures` | `TargetFailure` / report entry struct | No |
| Domain selection or invariant control flow | Pure value-typed enum/struct (e.g., union wire selection or tag conflict checks) | `*Outcome`, `*Disposition`, `*Rejection` | No |
| External trait requiring `std::error::Error` (e.g., Serde `TryFrom` adapter) | Minimal file-private adapter marker, converted to structured `OpenApiNexusError` before leaving that file | File-private adapter type | Yes (file-local only) |

Generated target-language client code under `src/generators/*/runtime/` and
emitted client error types (`ApiCallError`, per-transport `Error`, per-operation
`<OpName>Error` in Rust, plus TypeScript/Go/Python/Java/Kotlin client errors)
follow each target language's own idioms and stay separate from the
`openapi-nexus` crate error hierarchy. `build.rs`, `build_support/`, and
`publish = false` `fixture-generators/*` packages likewise keep their own
narrow tooling boundaries.

## Target public sub-enum map

Public sub-enums stay strictly payload-only (`pub fn` returns
`Result<T, OpenApiNexusError>`) and follow the value-typed contract
(`Debug + Clone + PartialEq + Eq + snafu::Snafu`, `#[non_exhaustive]`,
`#[snafu(visibility(pub(crate)))]`) defined in the
[Rust coding standards](../contributing/rust-coding-standards.md#error-handling):

| Sub-enum | Owning domain boundary | Accessor | Notes |
| --- | --- | --- | --- |
| `ParseError` | OpenAPI 3.0 / 3.1 / 3.2 file reading, JSON/YAML parsing, format detection, and version validation (8+ variants) | `parse()` | Extract `std::io::Error`, `serde_json::Error`, and `serde_norway::Error` into value-typed payloads |
| `LowerError` | OpenAPI-to-IR lowering, `$ref` resolution, boolean component checks, cycle detection, and container normalization (5+ variants once `Other` is split) | `lower()` | Pure value-typed (`Clone + PartialEq + Eq`); split `Other` into explicit structured variants |
| `WriteError` | Artifact manifest path validation, duplicate/parent-child path conflicts, and directory/file writing (5 variants) | `write()` | Extract `std::io::Error` into `IoError` alongside `PathBuf` |

Small 1–4 variant surfaces (`ConfigError`, `GeneratorError`, `PipelineError`,
and deduplicated OpenAPI spec reference/version/email validation) belong
directly as structured variants on `OpenApiNexusError` (with shared value
carriers like `IoError { kind, os_code, message }` and `ArtifactKind`).
Per-generator failures in `GenerationReport.failures` become a plain report
struct carrying `GeneratorType` and `OpenApiNexusError` rather than a competing
`std::error::Error` enum (`GenerationFailure`).

## Foreign-error boundary extraction

Extract every policy- and diagnostic-relevant signal where a foreign error
enters `openapi-nexus` so callers and tests match structured fields directly
without `downcast_ref` or string parsing:

| Foreign source | Signals extracted at boundary | Target destination |
| --- | --- | --- |
| `std::io::Error` | Extract `kind: io::ErrorKind`, `os_code: raw_os_error()`, and `message` alongside owned `PathBuf` (allocated only on error; no lossy `String` path) | `IoError` payload on `OpenApiNexusError` / `ParseError` / `WriteError` |
| `serde_json::Error` / `serde_norway::Error` | Extract codec kind (JSON vs YAML), parse vs OpenAPI-deserialize stage, line/column location, diagnostic context lines, and message | `ParseError` structured variant |
| `toml::de::Error` | Extract file path, span/location, and message; propagate generator table parse failures instead of silently falling back to `Self::default()` | Config variant on `OpenApiNexusError` |
| `sigil_stitch::error::SigilStitchError` | Preserve emitting `ArtifactKind`, artifact `name`, and structured emission detail (embedding `SigilStitchError` directly once it converges to `Clone + PartialEq + Eq`, or extracting a value-typed emission payload until then); never flatten via `error.to_string()` into synthetic `SigilStitchError::Render` | Emission variant on `OpenApiNexusError` |
| `semver::Error` | Extract invalid version text and parse failure detail | Spec version variant on `OpenApiNexusError` / `ParseError` |
| `serde_plain::Error` | Extract invalid generator/option token into a crate-owned validation variant rather than exposing `serde_plain::Error` in `FromStr::Err` | Config override variant on `OpenApiNexusError` |

## Legacy surfaces being retired during convergence

Pre-existing modules still contain legacy shapes until convergence finishes.
Keep edits to adjacent code clean by routing new failure paths through
structured value types rather than extending these legacy items:

- **Fragmented crate error hierarchy and public SNAFU selectors (retiring):**
  19 separate `#[derive(Debug, Snafu)]` types exposing `#[snafu(visibility(pub))]`
  selectors and missing `Clone`, `PartialEq`, `Eq`, and `#[non_exhaustive]`:
  `PipelineError`, `GenerationFailure`, `ConfigError`, `ParseError`,
  `LowerError`, `GeneratorError`, `WriteError`, and 12 version-duplicated
  `spec::oas{30,31,32}::spec::{ErrorSpec, ErrorRef, ErrorSchema, ErrorInvalidEmail}`
  (including completely dead `ErrorSchema` across all three versions and dead
  `LowerError::UnsupportedVersion`).
- **Catch-all, stringly, and boxed shapes (retiring):** `LowerError::Other`
  (`src/ir/lower/error.rs`, currently shared across uninhabited boolean
  components, cyclic response header `$ref`, and empty container type sets);
  stringly `ConfigError::{ParseOverrides, Validation}` and
  `GeneratorError::{Invalid, UnsupportedSchema}`; `CallbackSerde` `TryFrom`
  boxing `serde_json::Error` into `Box<dyn StdError>`
  (`src/spec/oas{30,31,32}/spec/callback.rs`); `FromStr<Err = String>` on
  `NamingConvention` and `TypeScriptModule` and `FromStr<Err = serde_plain::Error>`
  on `GeneratorType`; `test_utils::generate_files` returning
  `Box<dyn std::error::Error + Send + Sync>` (forcing `downcast_ref::<WriteError>`
  in `tests/generation/generated_artifact_writer.rs`); and ad-hoc
  `io::Error::new` / `io::Error::other` carriers in
  `src/test_utils/golden_{update,compare}.rs`.
- **Foreign `SigilStitchError` leaks, flattening, and aliases (retiring):**
  `pub fn emit_response_struct` and `emit_error_enum` returning raw
  `SigilStitchError` (`src/generators/rust/common/emit_api.rs`), private alias
  `type StitchResult<T>` (`src/generators/go/http/sigil_emit_api.rs`), and
  manual construction of `SigilStitchError::Render { context, message }` to
  flatten real `SigilStitchError`s or report internal generator invariants
  across Rust (`emit_api.rs`, `runtime.rs`), Kotlin (`composition.rs`,
  `sigil_emit.rs`), Java (`sigil_emit.rs`), and Go (`sigil_emit.rs`,
  `sigil_emit_api.rs`).
- **Silent config fallback (retiring):** all 7 generator
  `impl From<toml::value::Table>` implementations logging a warning and falling
  back to `Self::default()` on invalid TOML instead of returning a structured
  configuration error.
- **Misnamed non-error outcome (retiring):** `union_wire::SelectionError`
  (`src/generators/union_wire.rs`, already pure value-typed without
  `std::error::Error`; target outcome naming alongside `ConflictingTag`).
- **Lossy path capture (retiring):** `ParseError::FileRead { path: String, .. }`
  converting `Path` via `to_string_lossy()` instead of storing `PathBuf`.

## Review checklist

Verify every item before approving any PR that adds, modifies, or classifies
errors in handwritten Rust:

- [ ] Every added or modified fallible library or CLI API in `openapi-nexus`
      converges on `Result<T, OpenApiNexusError>` (or `T` directly when
      infallible), keeping generated client templates, `build.rs`, and
      `fixture-generators/*` in their documented boundaries.
- [ ] Zero new `Result` type aliases (public or private, including
      `StitchResult<T>` / `LoadResult<T>`) are introduced.
- [ ] Every newly added crate error type (excluding file-private foreign-trait
      adapters)—and every error type whose convergence is complete—derives
      `Clone`, `Debug`, `PartialEq`, `Eq`, and `snafu::Snafu` with
      `#[non_exhaustive]`, `#[snafu(visibility(pub(crate)))]`, and owned
      structured fields (zero `Arc` clone wrappers, `Box<dyn std::error::Error>`,
      or raw foreign error fields). Mid-convergence edits to an unconverted
      type keep every newly added variant payload value-typed
      (`Clone + PartialEq + Eq`).
- [ ] Every public sub-enum owns a self-contained pipeline/spec domain, carries
      5+ structured variants, stays payload-only with an `OpenApiNexusError`
      accessor, and is marked `#[non_exhaustive]`.
- [ ] New failure paths use explicit domain variants with structured fields and
      direct pattern matching—zero new `Other` variants, `FromStr<Err = String>`
      impls, manual `SigilStitchError::Render` flattening/hijacking, silent
      `Self::default()` config fallbacks, or `downcast_ref` lookups.
- [ ] Pure domain selection and invariant carriers are named `*Outcome`,
      `*Disposition`, or `*Rejection` and do not implement `std::error::Error`.
- [ ] File-private foreign-trait adapters (such as Serde `TryFrom`) convert
      into structured crate errors before leaving their file.
- [ ] Owning book chapters (`docs/src/architecture.md`,
      `docs/src/adding_a_generator.md`, `docs/src/migration_*.md`, etc.) are
      updated when user-visible error contracts change, and `just book` /
      `just doc-check` remain clean.
- [ ] Unit tests cover `Clone` and `PartialEq` for every newly value-typed
      error or variant, asserting that semantically distinct failures compare
      unequal.
