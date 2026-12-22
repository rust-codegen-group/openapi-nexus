# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Breaking Changes

- Regenerated Rust SDKs return one non-generic error named after the crate.
  For `inventory-api`, import `inventory_api::InventoryApiError` instead of
  `runtime::error::Error`, `ApiCallError`, `ApiError<T>` or an operation's
  error enum. Match `ErrorBody` for typed HTTP responses without losing the
  status, headers or raw bytes. See the [migration guide](docs/src/rust_error_migration.md).
- Custom Rust generators can no longer emit an error enum per operation with
  `emit_error_enum`. The common `lib_rs_file` and backend `runtime_files`
  helpers are also removed. Generate the crate root and runtime together so
  they agree on the SDK error type and enabled protocols.

### Added

- Set `[messagepack] enabled = true` to generate [standalone MessagePack codecs](docs/src/transports_and_formats.md#standalone-messagepack-exports)
  for every supported component schema in Rust, TypeScript and Python, with or
  without a JSON HTTP client. ([#231](https://github.com/rust-codegen-group/openapi-nexus/issues/231))

### Fixed

- Generated Rust union predicates and nested JVM Gson calls now use indented
  continuations. Rust, Go and JVM sources avoid extra blank lines and trailing
  whitespace, including in generated banners and empty module indices.
- Go API files import models referenced only in parameters. Java HTTP responses
  box JSON scalars for nullable result slots and Gson type arguments. Kotlin
  response slots preserve nested nullable types without doubling `?`.
- TypeScript named enum aliases and companion constants now escape string
  literals consistently and retain prototype-sensitive keys and mixed scalars.
- HTTP generators disambiguate operation parameters whose names start with a
  digit, normalize to the same identifier or collide with request variables.
  Wire names are unchanged.
- Rust clients consistently escape keyword arguments when building queries and
  headers. Ureq now preserves literal quotes, backslashes and percent signs in
  parameter names instead of treating them as Rust or template syntax.
- Rust MessagePack decoders check the wire format even in ignored fields
  and reject unsafe integer markers before converting them to floats.
- Rust clients without `serde_json` reject non-finite buffered numbers at
  the destination type's precision and preserve numeric parse errors.

## [0.3.3]

### Breaking Changes

- Regenerated Rust clients reject payloads that omit a required nullable key.
  Send `null` explicitly when the value is unknown. Optional keys can still
  be omitted.
- When compatible `allOf` object members share a key that one member declares
  required and nullable, the generated Rust struct now exposes the fields
  directly. Access them on the composed struct rather than through a member.
  The standalone base model keeps its original optionality.

### Added

- Custom Rust transports can pass the complete part list to `emit_multipart_parts`
  to use the same field names as the generated request model.

### Changed

- Use utoipa 6 in fixture generators, Rust client tests and configuration
  examples. Generated clients still use the dependency requirement you supply.
- Reduce local build and test artifacts and reuse coverage data when producing
  multiple report formats in one `just` invocation.

### Fixed

- In reqwest, ureq and aioduct clients, serialize `None` as an explicit `null`
  for required nullable fields in structs and inline tagged enum variants,
  including through nullable aliases. Generated utoipa schemas also mark these
  fields as required. ([#232](https://github.com/rust-codegen-group/openapi-nexus/issues/232))
- Escape Rust keywords such as `box` and `try` as `r#box` and `r#try`. Assign
  distinct identifiers when field names collide after conversion to snake case.
  JSON keys and multipart part names keep their original spelling.
  ([#233](https://github.com/rust-codegen-group/openapi-nexus/issues/233))
- Preserve a payload field that shares its name with the outer discriminator
  of an adjacently tagged Rust enum.

## [0.3.2]

### Breaking Changes

- Go now generates a typed struct instead of `any` for inferred internal unions
  with optional tags or multiple legal labels. When regenerating, construct the
  union by setting one member pointer, or use
  `--generator-config go-http.tagged_union_strategy=dynamic` to keep `any`.
- Regenerating some inferred tagged unions changes their case constructors or
  payload types. Rust enum variants and Java/Kotlin cases can expose a separate
  discriminator and store a projected payload as JSON; Python uses named case
  dataclasses. Update consumers that construct or match these cases, and
  recompile or retest them against the regenerated SDK.
- Custom generator extensions that construct IR with struct literals must
  initialize `IrSpec::wire_schemas`, `IrUnion::authored_wire`, and
  `IrTaggedUnion::inferred_wire`. Exhaustive matches on `WriteError` must handle
  invalid, duplicate, and conflicting generated output paths.

### Added

- Add `tagged_union_strategy` for inferred tag handling in the Rust, Go, Java,
  Kotlin, Python, and TypeScript generators. `firstMatch` selects the first
  concrete match in schema order before considering opaque fallbacks; `strict`
  rejects multiple concrete matches; `raw` bypasses member selection.
  TypeScript runtime conversion uses `camelCase`; preserve mode remains
  converter-free.

### Changed

- Emit Rust operation signatures and response dispatch, and Go, Java, Kotlin,
  and Rust multipart inputs, through structured code generation without
  changing their generated interfaces.
- Share the golden case registry with native client checks and stage complete
  golden updates before replacing snapshots. Run independent CI checks in
  parallel and generate TypeScript test SDKs in one Rust process.

### Fixed

- Select inferred union members using the wire shapes declared in OpenAPI 3.0,
  3.1, and 3.2, then invoke only the selected payload codec. Preserve omitted
  tags, allowed explicit `null`, original tag labels, and required fields in
  nested or composed payloads.
- Preserve original envelope shapes when inferring unions with optional content
  or mixed wrappers. Recognize fixed tags in anonymous single-field unions.
- Honor optional discriminators and alternate labels in inferred adjacent Rust
  unions without changing the distinct fixed-label representation. Match
  ordinary Rust union branches by their declared string constants.
- Preserve scalar and array payloads and exact string tags in generated Java
  and Kotlin union codecs.
- Escape generated Rust request paths and path parameter names as string
  literals. Emit numeric Rust response ranges for accepted case-insensitive
  success keys such as `2xx`.
- Reject invalid or colliding generated output paths before writing that batch
  of files.

## [0.3.1]

### Breaking Changes

- The OpenAPI 3.1 and 3.2 Rust `Components.schemas` maps now contain `Schema`
  values rather than `ObjectOrReference<ObjectSchema>`. Update code that builds
  or reads these maps to handle both object and boolean schemas. Exhaustive
  matches on the corresponding `ErrorRef` enums must also handle `BooleanSchema`.
- Exhaustive matches on the public `IrTypeExpr` must handle `ScalarEnum`.
  It retains inline scalar enum constraints for union matching, including
  whether the representation admits null and whether its type was authored.
- Code constructing `IrTaggedVariant` must initialize `discriminator_values`
  and `discriminator_optional` for multi-valued and optional discriminator facts.
- Code constructing generator configuration structs or TypeScript `EmitFlags`
  with explicit field lists must initialize the new policy fields. Low-level
  Java and Kotlin `runtime_files` functions and TypeScript `render_readme_file`
  also take new arguments. Some low-level TypeScript model-emission helpers are
  no longer public; use `TypeScriptFetchCodeGenerator` for full generation.
- Regenerate and update consumers that used typed Go, Java, or Kotlin `allOf`
  models for unsupported intersections; these now expose raw JSON instead.
- Recompile consumers of regenerated Kotlin models with named and additional
  properties. Their data-class binary signatures changed to retain extension
  values; existing named constructor arguments remain available.

### Added

- Add `untagged_union_strategy` with `firstMatch`, `strict`, and `raw` policies
  for Rust (all three transports), Java OkHttp, Kotlin OkHttp, Python (both
  transports), and TypeScript camelCase conversion. Prefer concrete members
  over opaque fallbacks and propagate selected-member conversion errors.
- Add `all_of_strategy` to Go, Java, and Kotlin generators. Compatible object
  and dictionary members compose into flat JSON by default; unsupported
  intersections fall back to raw JSON. Use `raw` to opt out of typed composition.

### Changed

- Emit TypeScript source, runtime templates, Markdown examples, and JSON
  configuration compatible with full `vp check` without formatter rewrites.
  Generated Vite+ projects use `vite-plus` `^1.5.0` and TypeScript `^7.0.2`;
  Vite+ 1.5.0 requires Node.js `^22.18.0 || ^24.11.0 || >=26.0.0`.
- Emit Ruff-compatible Python formatting for both HTTPX and requests clients
  without post-processing generated files. Upgrade `sigil-stitch` to 0.7.7
  for structured TypeScript and Python emission.
- Use the supported `macos-15` ARM64 runner for GitHub release builds. If you
  are upgrading from the last prebuilt release, also read the
  [0.3.0 migration guide](https://github.com/rust-codegen-group/openapi-nexus/blob/main/docs/src/migration_0_3_0.md):
  the 0.3.0 crate shipped on crates.io, but its GitHub binary release did not
  complete.

### Fixed

- Parse OpenAPI 3.1 and 3.2 boolean component schemas. Lower `true` components to
  unconstrained aliases and omit unused `false` components; report a lowering
  error if a retained model or operation references a `false` component instead
  of widening it to `Any`.
- Preserve unconstrained empty array item schemas and inline mixed-type
  `additionalProperties` unions across the supported OpenAPI versions. Respect
  explicit composition and retain the nested payloads and finite constraints
  needed for union matching.
- Preserve all inline and referenced payloads, nested `allOf` sibling fields,
  and outer requiredness when inferring tagged variants across OpenAPI versions.
  TypeScript converts compatible overlapping payloads without dropping fields.
- Preserve optional and multi-valued inferred TypeScript discriminators. Match
  omitted or shared tags by payload structure, reject ambiguity, and retain the
  original wire spelling in both conversion directions. Multiline JSON converters
  also preserve reserved property names such as `function`.
- Convert selected TypeScript camelCase union members in both JSON directions,
  including nested properties, containers, multipart bodies, and responses.
  Preserve nullable and `allOf` aliases, readonly dictionaries, and models named
  `Record` or `Readonly`. Distinguish supplied JSON `null` from an omitted body.
- Convert selected Python union members into typed values in both transports,
  including nested and recursive fields, multipart and JSON request bodies,
  responses, and lazy errors. Resolve recursive model and converter imports and
  send required nullable union bodies as JSON `null` rather than omitting them.
- Preserve typed `additionalProperties` in generated Python, Java, and Kotlin
  objects. Keep extension keys verbatim and flatten them into the original JSON
  object. Generate usable Kotlin pure-dictionary models without a synthetic
  wrapper and preserve explicit null entries and precision in opaque values.
- Keep explicit null entries when Java typed unions write a selected payload
  through Gson. Qualify boxed primitive helpers so authored model names cannot
  shadow them. Preserve JSON values in Kotlin opaque aliases and containers,
  including large numbers and null entries.

## [0.3.0]

### Breaking Changes

- Replace generator and file-writer dynamic error returns with typed
  `GeneratorError` and `WriteError` interfaces. The orchestration API now returns
  `Result<GenerationReport, PipelineError>`; callers must inspect the report for
  individual generator and file-writing failures.
- Return a nonzero CLI status when parsing, lowering, generation, or writing
  fails, including partial failures in a multi-generator run.
- Generate typed Java sealed interfaces and Kotlin sealed classes for supported
  tagged and untagged unions instead of `Object`/`Any` fallbacks. Regenerate JVM
  clients and update construction, matching, and payload access to their generated
  alternatives.
- Change `ConfigError::ParseOverrides` and `ConfigError::Validation` from tuple
  variants to named `message` fields. OpenAPI 3.0 `ObjectSchema` exclusive-bound
  fields now use `Option<ExclusiveBound>` instead of `Option<serde_json::Number>`.
- Add `IrTaggedVariant.additional_properties` for external-wrapper extension
  metadata. Callers constructing IR variants must initialize this field.
- Enforce readonly TypeScript dictionary indexes, including compatible `allOf`
  aliases, while retaining precise types for declared properties.

### Added

- Generate Gson adapters for Java and Kotlin union models that retain internal,
  adjacent, external, and untagged wire shapes, with specific alternatives tried
  before raw JSON fallbacks.
- Preserve declared TypeScript additional properties in preserve-mode, ergonomic,
  and wire types, including mixed objects, typed dictionaries, recursive values,
  compatible `allOf` composition, model aliases, and open tagged variants.

### Fixed

- Retain opaque TypeScript extension keys and values through JSON conversion.
  Preserve collisions with renamed fields under enumerable symbol metadata and
  restore the original extension keys during `ToJSON` conversion.
- Convert typed additional values and model-alias chains recursively, including
  nullable aliases, arrays, nested dictionaries, and external-wrapper payloads.
- Plan compatible JSON/model `allOf` dictionaries together so declared fields do
  not leak under both wire and ergonomic names. Track imports for nested fallback
  intersection types.
- Preserve nested container, array-item, map-value, and alias nullability during
  OpenAPI 3.0, 3.1, and 3.2 lowering, with corresponding output across all nine
  generators.
- Accept and retain OpenAPI 3.0 boolean `exclusiveMinimum` and `exclusiveMaximum`
  flags while continuing to accept legacy numeric representations.
- Retain Gson union decoding behavior for nulls, typed alternatives, and raw
  fallbacks. Escape Kotlin reserved identifiers correctly.
- Propagate source-emission diagnostics with artifact context rather than losing
  the original cause or silently reporting generation success.

### Changed

- Upgrade `sigil-stitch` to 0.7.4 and `snafu` to 0.9.2. Use structured declarations,
  semantic types, and quoted source fragments throughout substantially migrated
  emitters; regenerated source may have formatting and import-layout changes.
- Generate Kotlin projects with Kotlin Gradle plugin 2.2.21 while retaining their
  JVM 17 toolchain target.
- Run native generated-client consumers and stricter fixture/golden validation on
  current toolchains. TypeScript consumers exercise packed public declarations and
  runtime conversions within the existing Vite+ job.

### Removed

- Remove the nightly release workflow and nightly installer guidance. Version-tag
  releases remain the supported prebuilt-binary publication path.

### Security

- Remove unused Swagger UI dependencies from the fixture generators, eliminating
  `zip 3.0.0` and 20 other unused packages without upgrading retained dependencies.
  This resolves the dependency behind GHSA-m665-v7pm-7grj, GHSA-q7v9-x93c-xqv3,
  and GHSA-8hxf-qr8p-62x4; GitHub has marked all three alerts fixed.

## [0.2.3]

### Added

- Add `just publish` and `just publish-dry-run` recipes for publishing the
  `openapi-nexus` crate to crates.io.

### Fixed

- Detect plain inline `oneOf` members with required single-value string enum
  tags as internally tagged unions in OpenAPI 3.0, 3.1, and 3.2. This preserves
  nested field conversion in TypeScript clients using camel-case properties.

## [0.2.2]

### Changed

- Store the private representation of generated Rust `ApiCallError` values behind
  a `Box`, making the common erased error pointer-sized. Derived `Debug` output now
  reflects the private inner wrapper.

## [0.2.1]

### Breaking Changes

- Rust generated clients now expose backend-native header maps from
  `ApiError::headers()` instead of lossy `Vec<(String, String)>` values.
  Successful Rust response structs also include a public native `headers`
  field.

### Added

- Add a common Rust `ApiCallError` with conversions from every generated
  operation error, while retaining operation-specific typed errors for callers
  that need to match individual responses.
- Preserve successful response headers across every generator. Python clients
  add `*_with_http_info()` methods while keeping existing body-only methods
  unchanged.
- Generate optional typed convenience accessors for OpenAPI-declared response
  headers on both success and error paths. Undeclared headers remain available
  through each backend's native response header collection.

### Fixed

- Resolve response-header component references during OpenAPI 3.0, 3.1, and
  3.2 lowering instead of silently dropping referenced headers.

## [0.2.0]

### Breaking Changes

- Generated clients now treat only HTTP `2xx` responses as success. Documented
  `4xx`, `5xx`, and `default` responses, plus unexpected non-`2xx` responses,
  use each language's native error path instead of returning a normal response.
- Success response types no longer contain non-success status fields such as
  `status_4xx` or `status_5xx`. Regenerate clients and move non-`2xx` handling
  to the generated operation-specific error type or exception.

### Added

- Generate operation-specific typed HTTP errors for TypeScript Fetch, Go HTTP,
  Rust reqwest, Rust ureq, Rust aioduct, Python httpx, Python requests, Java
  OkHttp, and Kotlin OkHttp.
- Preserve status, headers, and raw response bytes for HTTP errors, with typed
  response-entry details and deferred body decoding where supported.
- Distinguish exact statuses, wildcard ranges, default responses, and
  unexpected non-success responses even when entries reuse the same schema.

### Changed

- TypeScript Fetch Vite+ projects now require `"typescript": "^7.0.2"` and
  `"vite-plus": "^0.2.5"` instead of unbounded latest versions.

### Fixed

- TypeScript Fetch: keep self-referential model types and JSON converters local
  instead of generating imports from their own module.
- Python httpx and requests: keep self-referential model annotations local
  while retaining imports for other referenced models.

## [0.1.17]

### Changed

- TypeScript Fetch: emit runtime code without parameter properties so generated clients compile with `erasableSyntaxOnly`
- TypeScript Fetch: collapse API unions containing `unknown` to plain `unknown`

## [0.1.16]

### Added

- README: add a Codecov coverage badge for the `main` branch

### Changed

- Rust aioduct: support aioduct 0.2 runtime APIs with `HttpEngineSend`, `RuntimePoll`, `ConnectorSend`, and `RequestBuilderSend`
- Rust aioduct: default generated `Cargo.toml` files to the `aioduct = "0.2"` semver requirement so generated clients can pick up compatible 0.2.x releases
- Update package metadata, release links, and mdBook links to `rust-codegen-group/openapi-nexus` and the `main` branch

## [0.1.15]

### Fixed

- TypeScript Fetch: handle adjacent tagged-union payload keys correctly under camelCase property naming
- TypeScript Fetch: emit tag-only discriminated union variants without synthetic payload fields
- TypeScript Fetch: preserve nullable array and reference conversions with explicit null guards
- TypeScript Fetch: simplify redundant generated union type members

### Changed

- Bump `sigil-stitch` to 0.6.8

## [0.1.14]

### Added

- Multipart request body generation across all generated clients
  - Supports explicit per-part media types from OpenAPI `encoding.contentType`
  - Adds multipart fixtures for edge cases, nested object parts, unsupported schemas, and optional bodies
- Optional request body fixture coverage across all generators

### Fixed

- Rust: preserve `requestBody.required: false` and emit optional request bodies as `Option<&T>`
  - `reqwest` and `aioduct` omit body setup when optional bodies are absent
  - `ureq` uses the existing empty-send path for absent optional POST bodies
- Rust: align JSON, form, multipart, XML, text, and binary request body media-type emission
- TypeScript and Python: align multipart wire output with current generated clients
- Go, Java, Kotlin, Python, Rust, and TypeScript: fix SDK generation edge cases around array parameters, tagged unions, type aliases, response matching, path prefixes, and media-type selection

### Changed

- Refactor Rust request body emission around `sigil_quote!`
- Bump `sigil-stitch` to 0.6.7

## [0.1.13]

### Added

- cargo-dist support for prebuilt binary releases across 7 platforms
  - Release workflow: pushes version tags → builds + publishes to GitHub Releases
  - Nightly workflow: pushes to `master` → builds + updates `nightly` GitHub Release
  - Shell and PowerShell installers generated automatically
  - Install via: `curl .../releases/download/nightly/openapi-nexus-installer.sh | sh`

## [0.1.12]

### Added

- Dynamic/lazy auth token provider support across all generators
  - TypeScript: `accessToken` wired into `createFetchParams()`, evaluated per-request
  - Go: `BearerAuth` gains `TokenProvider func() string` field
  - Java: `BearerAuth` gains `Supplier<String>` constructor
  - Kotlin: `BearerAuth` gains `(() -> String)` secondary constructor
  - Python: `BearerAuth` accepts `str | Callable[[], str]`
  - Rust: `BearerAuth` gains `from_provider()` factory with internal `TokenSource` enum
- `ApiKeyAuth` dynamic key provider support (all generators)
  - Go: `KeyProvider func() string` field; Java: `Supplier<String>` constructor; Kotlin: `() -> String` constructor; Python: `str | Callable[[], str]`; Rust: `from_provider()` factory
- `BasicAuth` dynamic credential provider support
  - Go: `UsernameProvider` / `PasswordProvider` func fields
  - TypeScript: `username` / `password` accept `(() => string | Promise<string>)`, wired into `createFetchParams()`

## [0.1.11]

### Added

- TypeScript: `indent` config option for controlling output indentation (default `"  "`)

### Fixed

- Python: eliminated extra blank lines between if/elif blocks in tagged union `_from_dict`/`_to_dict` helpers

### Changed

- Bump sigil-stitch 0.5.3 → 0.6.6: adopt `$comment(expr)`, `$attr(expr)`, `%V` verbatim strings, structural braces, and `end_control_flow_no_newline()` across all generators

## [0.1.10]

### Changed

- Bump sigil-stitch to v0.5.3
- Use `else` for last isinstance branch in discriminated union `to_dict` helpers (pyright strict clean)

## [0.1.9]

### Added

- TypeScript: `toolchain = "vp"` config for vite-plus — generates `vite.config.ts` with type-aware linting, `vp pack` library build, and `vp check --no-fmt` type checking

### Fixed

- TypeScript: wildcard response codes (4XX, 5XX) now emit range checks instead of duplicate `status === 0` branches
- TypeScript: split import collection into request-only and response-only sets so `toJSON` is only imported for request body types
- TypeScript: empty-object `fromJSON`/`toJSON` converters use pass-through cast instead of empty destructure
- TypeScript: vp toolchain emits `.mjs`/`.d.mts` paths in `package.json` to match `vp pack` output
- Python: add `to_dict`/`from_dict` to allOf intersection dataclasses
- Python: serialize `list[Model]` request bodies with `to_dict` mapping
- Python: use comma-join for array query params instead of `str(list)`
- Python: recursively serialize Map values containing object types
- Go: populate `Status4XX`/`Status5XX` fields for wildcard response codes
- Go: emit `AdditionalProperties` field with `MarshalJSON`/`UnmarshalJSON`

### Changed

- Bumped sigil-stitch 0.5.0 → 0.5.1
- Internal: migrated raw `format!()` string building to sigil-stitch structured APIs (Go `TypeName`, `add_embedded`, Python `CodeBlock`, Rust `AnnotationSpec::args`)

## [0.1.8]

### Fixed

- TypeScript: avoid TS2783 compile error in camelCase mode by putting spread before discriminator literal in `fromJSON`/`toJSON` converters

## [0.1.7]

### Added

- Rust (aioduct): config-driven feature management via `[generators.rust-aioduct.aioduct]` section
  - `runtime` — select async runtime: `tokio` (default), `smol`, or `compio`
  - `tls` — TLS backend: `rustls-ring` (default), `rustls-aws-lc-rs`, or `"false"` to disable
  - `compression` — opt-in decompression codecs: `gzip`, `brotli`, `zstd`, `deflate`
  - `features` — pass-through feature flags (e.g. `tracing`, `http3`, `blocking`)
  - `version` — override the pinned aioduct version
- Rust (aioduct): generated client now uses `Client::with_rustls()` (or `with_http3()`) based on TLS config, fixing HTTPS support

### Changed

- Bumped aioduct dependency 0.1.6 → 0.1.8

### Fixed

- Rust: escape double quotes in Cargo.toml `description` field (fixes TOML parse errors when spec descriptions contain quotes)
- Rust: skip discriminator field in internally-tagged struct variants (fixes `serde(tag)` conflict)
- Rust: emit unit variants when all fields are the discriminator (e.g. `SetupUnspecified,` instead of `SetupUnspecified {}`)

## [0.1.6]

### Added

- TypeScript: `property_naming = "camelCase"` config generates dual-type model files with wire-format (`Name$Wire`) and ergonomic (`Name`) interfaces, plus `nameFromJSON` / `nameToJSON` converter functions
  - Covers Objects, TaggedUnions (internal, adjacent, external tagging), Intersections (allOf), and Unions (oneOf)
  - Externally-tagged unions use `if ('KEY' in json)` chains instead of switch statements
  - Barrel re-exports both types and converter functions automatically

### Fixed

- TypeScript: intersection `fromJSON` returns now use type assertion (`as Name`) for mixed object+enum allOf compositions
- TypeScript: two-pass convertible set computation correctly handles Intersection/Union schemas containing enum member refs
- TypeScript: non-convertible schemas (enums, simple aliases) no longer generate broken `$Wire` import references in camelCase mode
- TypeScript: reserved-word field names (e.g. `delete`, `class`) are correctly quoted in generated interfaces (sigil-stitch 0.5.0)

## [0.1.5]

### Added

- TypeScript: `emit_enum_constants` config for companion const objects (`export const Name = { KEY: 'val' as const, ... }`) alongside enum type aliases
- TypeScript: `emit_type_guards` config for `is*` type guard functions alongside tagged union type aliases (internal, adjacent, and external tagging)
- TypeScript: models barrel (`models/index.ts`) now emits value re-exports alongside type re-exports when features are enabled

## [0.1.4]

### Added

- Rust: native `[utoipa]` config section for automatic `utoipa::ToSchema` integration
  - Structs, string enums, integer enums, tagged unions, intersections, and aliases get `#[derive(utoipa::ToSchema)]`
  - Untagged and tagged unions (internal/adjacent) get manual `impl utoipa::PartialSchema + ToSchema` with `OneOfBuilder`
  - Adds `utoipa` to generated Cargo.toml dependencies automatically
- Rust: `[lints] workspace = true` emitted in generated Cargo.toml when `workspace_mode = true`
- Rust: `url` dependency is now conditional (only included when spec has query parameters) for reqwest and aioduct backends

### Fixed

- Rust: removed standalone `tokio` dependency from reqwest generated Cargo.toml
- Rust: variant schemas for internal/adjacent tagged unions are no longer inlined when utoipa is enabled (standalone types required for `PartialSchema` references)

## [0.1.3]

### Fixed

- Rust: API types referencing suppressed primitive aliases (e.g. schema "string") now resolve to the primitive type instead of emitting broken `crate::models::String` paths
- Rust: removed standalone `tokio` dependency from aioduct generated Cargo.toml (already pulled via aioduct's `"tokio"` feature)
- Rust: codegen warns when a qualified derive path (e.g. `utoipa::ToSchema`) has no matching `dependencies` entry

## [0.1.2]

### Added

- Rust: `workspace_deps` config with 3 modes (`explicit`, `workspace_version`, `full`) for generated Cargo.toml dependencies
- Rust: `per_type` extra derives for targeting specific schemas by name
- Rust: `package_name` accepted as alias for `crate_name` in generator config

### Fixed

- Rust: bogus `string.rs` no longer generated for schemas named "string" (was producing `pub type String = String;` that shadows std)
- Rust: multi-line operation summaries now correctly prefix every line with `///` (YAML `|-` block scalars)
- Rust: `#[serde(untagged)]` enums excluded from blanket `extra_derives.unions` (incompatible with utoipa::ToSchema)

## [0.1.1]

### Added

- Python: discriminator-aware `_from_dict()` / `_to_dict()` helpers for tagged unions (internal, adjacent, external)
- Rust: struct variants for internally/adjacently tagged enums (fields inlined into enum)

### Changed

- Rust: upgrade sigil-stitch 0.4.3 → 0.4.4 (fixes Display impl spacing)
- Rust: generated code now includes `// @generated` marker and `#![allow(clippy::all)]`
- Rust: dead standalone struct files no longer emitted for exclusively-inlined variants
- Rust: function signatures use `&[T]` instead of `&Vec<T>`
- Rust: query params URL-encoded via `url::form_urlencoded` (reqwest/aioduct)

### Fixed

- Rust: punctuation spacing in generated `Display` impls (`std:: fmt::` → `std::fmt::`)
- Rust: flaky golden tests from temp dir name collisions under parallelism
- Python: pyright strict-mode errors in generated tagged union helpers

## [0.1.0]

### Added

- Rust code generators: `rust-reqwest`, `rust-ureq`, `rust-aioduct` (three HTTP backends with shared model emission)
- Python code generators: `python-httpx`, `python-requests`
- Java OkHttp code generator: `java-okhttp`
- Kotlin OkHttp code generator: `kotlin-okhttp`
- OpenAPI 3.0 spec parsing and IR lowering
- OpenAPI 3.2 spec parsing and IR lowering
- Configurable extra derives per type-kind for Rust generators (`extra_derives` config)
- AbortSignal support in TypeScript fetch runtime (`RequestOpts`)
- Compile-check CI gates for all 6 target languages (TypeScript, Go, Rust, Python, Java, Kotlin)

### Changed

- Consolidated 15 workspace crates into a single crate with modules (`src/` replaces `crates/`)
- Replaced minijinja templates with sigil-stitch code emission across all generators
- Converted remaining `CodeBlock::builder()` sites to `sigil_quote!()` macro (sigil-stitch 0.2.1 → 0.4.3)
- Bumped MSRV to 1.90 (Rust edition 2024)
- Bumped aioduct dependency 0.1.3 → 0.1.6 (added required `rustls-ring` feature)
- Flattened Justfile layout, aligned CI with sibling projects
- TypeScript: replaced `any` with `unknown` across generated code and runtime
- TypeScript: named re-exports instead of barrel `export *`
- TypeScript: collapsed nullable+optional fields to two states
- TypeScript: unified file headers, dropped `tslint:disable`
- Go: rewrote generator on IR + sigil-stitch (no more minijinja)

### Fixed

- TypeScript: use strict equality (`===`) in required-param guards
- TypeScript: derive Content-Type from `requestBody.content` instead of hardcoding JSON
- TypeScript: use dot access for statically-known `requestParameters` keys
- TypeScript: unified `runtime.ts` indentation to 2-space

## [0.0.5]

### Added

- Justfile with build, generate, lint, and test actions
- Kind type generation for discriminated unions in TypeScript generator
- Mixed enum support in enum-repr test fixture generator

### Changed

- Added openapi-nexus-spec to published crates list

## [0.0.4]

### Added

- additional-properties fixture and generator with Go and TypeScript support
- openapi-nexus-spec: OAS 3.0 spec types and openapi-generator fixture tests
- openapi-nexus-spec: OAS 3.1 spec types
- TypeScript: query parameter enum support and improved PascalCase consistency

### Changed

- Migrated core and codegen to OAS 3.1 spec types

## [0.0.3]

### Added

- Tagged enum pattern detection and support in TypeScript generator (externally, adjacently, internally, and untagged enum patterns)
- Intersection type support with nullable references in TypeScript generator
- Enum representation test fixture generator (`openapi-nexus-examples-enum-repr`)

### Changed

- Renamed `openapi-nexus-petstore-example` package to `openapi-nexus-examples-petstore` (organizational change)

### Fixed

- PascalCase conversion handling in model imports with aliases for TypeScript

## [0.0.2]

### Added

- Go HTTP client generator (`openapi-nexus-go` crate) with comprehensive OpenAPI schema support
- Generator framework abstraction replacing the language option (--generator instead of --language)
- Go reserved keyword escaping for parameter, struct, field, and API client names
- Union type support (oneOf, anyOf, allOf) in Go type mapping
- Main SDK file generation for Go with New() function and options pattern (WithBaseURL, WithHTTPClient)
- Golden build check scripts for go-http generator
- SDK interface system with hooks package for type safety
- Request body type extraction and generation for inline schemas

### Changed

- Replaced language CLI option with generator option (--generator, OPENAPI_NEXUS_GENERATOR env var)
- Reorganized generator architecture: moved registry to main crate, organized by generator framework
- Improved Go SDK architecture: changed API client package from operations to apis, moved SDK files to sdk/ subdirectory
- Improved import organization in Go generator (separated stdlib and project imports)
- Simplified response type names by removing Response suffix
- Updated golden test file naming convention to use .golden suffix

### Fixed

- Improved TypeScript instanceOf type guard to check both original and TypeScript property names
- Fixed TypeScript instanceOf type guard with proper type checking (null/undefined handling, unknown parameter type)

## [0.0.1-alpha.4]

### Added

- Cross-compilation support with `cross.toml` configuration for multi-platform builds
- GitHub Actions CI workflow now uses `cross` tool for Linux cross-compilation targets
- Comprehensive HTTP response handling with status codes and content types
- ContentType enum for representing HTTP content types with JSON and text support
- StatusCode struct to handle exact codes, ranges (e.g., 2XX), and default responses
- HttpResponse struct to normalize OpenAPI responses with status, content types, and schemas
- OpenApiRefExt trait for resolving component references (schemas, responses, parameters)
- collect_responses() method to OperationInfo to categorize success, error, and default responses
- Type-safe response handling code generation for operations with multiple status codes and content types
- Support for response handling with different content types and optional response bodies
- Test fixtures for various response scenarios (default responses, fallback, multi-status, no response body)

### Changed

- Refactored return type generation to use HttpResponse and StatusCode for type-safe response handling
- Updated response transformer to handle different content types and response body presence
- Updated dependencies in Cargo.toml and Cargo.lock

## [0.0.1-alpha.3]

### Added

- Automatic import generation for model dependencies with proper type/value separation
- Support for duplicated parameter names and recursive JSON typings
- Extraction of nested inline objects into named interfaces
- Union type support with member extraction and improved import handling
- Support for inline objects and any type in union types
- Type discrimination helpers for union types in JSON serialization
- Script to check TypeScript build status for test directories

### Changed

- Standardized naming fields and track original schema names throughout the type system

### Fixed

- Improved array type mapping to properly resolve item types

## [0.0.1-alpha.2]

### Added

- GitHub Actions workflow for multi-platform builds
- Duplicate parameter name handling with location-based conflict resolution
- Property name conversion to camelCase while preserving original names

### Changed

- Updated default TypeScript config values and improved ts_lib handling
- Updated package.json to use dist output and enable build scripts

### Fixed

- Fixed package.json to use correct source files

## [0.0.1] - Initial Release

- Initial release of OpenAPI Nexus
- OpenAPI 3.1 specification parsing using utoipa
- CLI application with command-line argument support
- Configuration system supporting CLI, env vars, and config files
- Template-based code emission using Jinja2
- TypeScript/fetch code generation with full type safety
- Multi-file output organization
