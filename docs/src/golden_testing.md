# Golden Testing

Golden tests are the primary correctness mechanism for openapi-nexus. They ensure that generated output is byte-for-byte reproducible and that it compiles in the target language.

## How It Works

There are two independent golden checks. Both use the
[golden case registry](../../tests/golden_cases.tsv) as their expected inventory.
Freshly generated client runtime tests are a separate check.

### Snapshot comparison (Rust)

Cargo registers one ordinary named Rust test per registry test name. Each test:
1. Reads an OpenAPI fixture from `tests/fixtures/valid/`
2. Runs it through the full pipeline (parse, lower, generate)
3. Resolves artifact paths through the same layout and preflight as the CLI writer
4. Compares each generated file byte-for-byte against a `.golden` file without writing generated files to a temporary project

```
tests/
├── fixtures/valid/                  Input OpenAPI specs
├── golden/
│   ├── typescript/typescript-fetch/  Expected TypeScript output per fixture
│   ├── go/go-http/                   Expected Go output per fixture
│   ├── rust/rust-reqwest/            Expected Rust (reqwest) output
│   ├── rust/rust-ureq/               Expected Rust (ureq) output
│   ├── rust/rust-aioduct/            Expected Rust (aioduct) output
│   ├── python/python-httpx/          Expected Python (httpx) output
│   ├── python/python-requests/       Expected Python (requests) output
│   ├── java/java-okhttp/             Expected Java output
│   └── kotlin/kotlin-okhttp/         Expected Kotlin output
```

Each golden directory contains files with a `.golden` suffix:

```
tests/golden/go/go-http/petstore/
├── README.md.golden
├── go.mod.golden
├── apis/pets_api.go.golden
├── models/pet.go.golden
├── runtime/auth.go.golden
├── runtime/client.go.golden
└── runtime/errors.go.golden
```

### Native compile check

Before invoking a compiler, the script compares the backend's full expected
project list with the checkout. A missing project, extra entry, missing build
manifest, or mismatched TypeScript marker fails preflight. The script then
materializes only the selected projects in a temporary directory, strips the
`.golden` suffix, and calls the native tool:

| Language | Command | Marker file |
|----------|---------|-------------|
| TypeScript | `vp check && vp pack && vp check` or `tsc --noEmit` and `oxfmt --check` | `tsconfig.json.golden` |
| Go | `go build ./...` | `go.mod.golden` |
| Rust | `cargo check` | `Cargo.toml.golden` |
| Python | `pyright` | `pyproject.toml.golden` |
| Java | `gradle compileJava` | `build.gradle.golden` |
| Kotlin | `gradle compileKotlin` | `build.gradle.kts.golden` |

This catches type errors that snapshot comparison alone cannot.

### TypeScript: `vp pack` vs `tsc --noEmit`

The registry selects the TypeScript toolchain and the build script verifies that
`vite.config.ts.golden` agrees. Both commands check the full expected TypeScript
inventory before compiling their respective subsets:

- **`vp`** — requires the Vite config and sets the generator's `toolchain = "vp"`.
  Runs `vp install && vp check && vp pack && vp check`. The second check verifies
  formatting after packing; the generated formatter excludes `dist/`.
- **`tsc`** (including `native` TypeScript rows) — requires no Vite config.
  Runs `tsc --noEmit`, then checks every restored `.ts` file with Oxfmt using
  single quotes and a print width of 100. Neither command rewrites the SDK.

Both paths run in CI. Install `vp`, `tsc` and `oxfmt` for local builds.

`vp pack` is library mode (uses `pack.entry` from `vite.config.ts`, emits `.mjs` + `.d.mts`).
`vp build` is app mode (expects `index.html`). Generated packages are libraries, never apps.

### Python formatting

`just golden-python::ruff-check` uses `uvx` to run Ruff 0.17.5 in isolated
check mode on both Python backends, with a 100-column line length. It runs once
in the CI format job and in `just ci`, separately from the compiler matrix.
Install `uv` for this check. Neither Python nor TypeScript generation invokes
a formatter or requires any of these development tools.

### Rust, Go, Java and Kotlin source layout

`just golden-check` checks the generated `.rs`, `.go`, `.java` and `.kt`
sources in memory before comparing them. The same assertions run under
`just test-all` in CI and **before** an `UPDATE_GOLDEN=1` refresh. They cover
whole projects and selected source files, including runtime templates. A
failure identifies the output path, line and rule. Fix the declaration,
quoted block or template that produced it; do not edit the snapshot.

- Use LF, exactly one final newline, no leading blank line, no consecutive
  blank lines and no trailing spaces or tabs. An empty comment line is `//`.
- Indent Go with tabs. Use four-space levels in Rust, Java and Kotlin, with
  one extra space for the aligned `*` in Javadoc and KDoc.
- Indent Rust `&&` and `||` continuations and chained JVM method calls
  beyond the first line of the expression.
- Keep Go and JVM package declarations at the top level, separated from
  the banner and the following declarations or imports by a blank line.

These rules complement, rather than replace, byte-for-byte snapshot checks
and native builds. The renderer controls line wrapping; focused tests pin
multiline Rust union predicates and JVM Gson calls. The contract does **not**
require byte-for-byte agreement with `rustfmt`, `gofmt` or a JVM formatter.
Generating an SDK does not run any of those tools or rewrite rendered sources.

## Running Golden Tests

The root integration tests group related modules into `lowering`, `generation`,
`rendering`, `rust_generation`, and `snapshots` so Cargo links one executable per
suite rather than one per source file. Add new modules to the relevant suite's
`main.rs`.

For a focused run, use `cargo test --workspace --test <suite> <module>::`.
Keep `--workspace` so Cargo resolves the same dependency features as `just test-all`
and can reuse its builds. `--test <suite>` still selects only that integration
test target. Omitting `--workspace` can cause Cargo to rebuild shared dependencies
and link a second copy of the suite.

```bash
# Run all snapshot suites, including the selected-file comparisons
just golden-check

# Run one generator's golden tests
cargo test --workspace --test snapshots typescript_fetch::
cargo test --workspace --test snapshots go_http::
cargo test --workspace --test snapshots rust_reqwest::
cargo test --workspace --test snapshots rust_ureq::
cargo test --workspace --test snapshots rust_aioduct::
cargo test --workspace --test snapshots python_httpx::
cargo test --workspace --test snapshots python_requests::
cargo test --workspace --test snapshots java_okhttp::
cargo test --workspace --test snapshots kotlin_okhttp::

# Run a single test by name
cargo test --workspace --test snapshots go_http::test_minimal_golden -- --exact
```

## Registering Golden Cases

To add a whole-package case, add one tab-separated row to the registry:

| Field | Meaning |
| --- | --- |
| `backends` | `all` or comma-separated generator slugs, such as `rust-reqwest,rust-ureq` |
| `mode` | `native` for the default compiler, or `tsc`/`vp` for TypeScript |
| `case` | Directory basename under `tests/golden/<language>/<backend>/` |
| `test` | `-` for `test_<case_with_underscores>_golden`, or an explicit Rust test name |
| `fixture` | Input under `tests/fixtures/`, including its `valid/` prefix |
| `TOML settings` | `-` for defaults, or generator overrides with literal `\n` between TOML lines |

Multiple cases may share a test name within one backend; Cargo runs their
comparisons in registry order. Rust policy variants can use the
`@rust-union-policies\n` prefix to load the backend's
[shared policy settings](../../tests/generated-clients/rust/union-policies.toml)
before applying the overrides. Use the `mode` field, not a TOML override, to
select TypeScript's toolchain.

The `fragment` mode is reserved for explicit selected-file assertions. These
rows put a path relative to `tests/golden/` in `case`, use a fragment ID in
`test`, and put `-` in both remaining columns. Only whole packages are compiled.
The Go selected files support snapshot updates; the Python and TypeScript
selected files are read-only assertions.

## Updating Golden Files

When you intentionally change generator output:

```bash
# Update all
just golden-update

# Update one generator
just golden-typescript::update
just golden-rust::update-reqwest
```

Only the exact value `UPDATE_GOLDEN=1` enables writes. An unset variable, an
empty value, or `UPDATE_GOLDEN=0` leaves the harness in comparison mode.

Complete snapshot cases are written to a sibling staging directory before the
old case is replaced. A staging error leaves the old snapshots intact. Update
mode refuses to replace a case that contains non-snapshot files or symlinks.
Do not remove a leftover `.<case>.update` while an update is running. If an
interrupted update left its `previous` backup and the case directory is missing,
restore that backup before retrying.

After updating, verify the compile check passes:

```bash
just golden-typescript::build
just golden-go::compile
just golden-rust::build
just golden-python::compile
just golden-java::build
just golden-kotlin::build
```

The combined `golden-go::build`, `golden-python::build`, and `golden-build-all`
recipes still include their existing fresh-client checks. Use the compile-only
recipes above to validate checked-in projects without regenerating clients.

## TypeScript Client Runtime Tests

```bash
just golden-typescript-clients::test
```

The [TypeScript fixture plan](../../tests/generated-clients/typescript/fixtures.txt)
marks each case as `pack` or `source`. Packed cases get full Vite+ checks and a
bundle; consumer contracts use the packed declarations and Node loads the real
bundles. The source-only case compiles and runs just the model graph selected
by its consumer. This intentionally excludes an unrelated unsupported graph.
The preserve client supplies declaration coverage, not a second conversion path.

`build` and `test` generate into fresh temporary trees so Vite+ does not skip
gitignored sources. Only explicit `prepare` refreshes the checkout-local IDE
output. Generated manifests and source files are not patched or reformatted.
Full `vp check` runs before and after packing, and the consumer type checks use
an installed generated package's local compiler rather than the global `tsc`.
The global Vite+ CLI also needs TypeScript installed alongside it for packing
(`npm install -g typescript@7.0.2 vite-plus@1.6.0`). CI reuses that bootstrap and
the generator cache in the existing TypeScript/Vite+ golden-build job; `just ci`
includes these checks too. See the
[TypeScript consumer guide](../../tests/generated-clients/typescript/README.md).

The `tagged-allof-payloads` fixture has recurring golden compile coverage for
TypeScript, Go, all three Rust transports, Java and Kotlin. Native TypeScript
consumers also check both conversion directions, nested sibling fields and outer
requiredness. Kotlin's allOf golden and JVM consumer cases additionally verify
compatible named/map compositions serialize to one flat object while retaining
The tagged-allof cases are included because their generated intersection payloads
use the same flat codec and are reachable through containing unions; their matcher
facts must therefore change with the emitted wire representation rather than
retain the removed wrapper shape.
arrays/maps, null/optional values, opaque JSON and authored-name collisions. The
retained recursive Python fixture still exposes a separately tracked unresolved-
symbol defect and is not registered as a passing Python compile case; its render
coverage and existing Python golden/consumer suites remain distinct checks.

The `optional-discriminator-union` fixture covers inferred internal discriminators
whose constraint is optional on one branch and a referenced string enum with
multiple legal values on another. Its TypeScript consumer checks omitted and
explicit neutral variant tags plus both referenced enum values in both JSON
directions, including strict declaration and type-guard checks. The shared IR
preserves these facts for all OpenAPI versions; the current runtime regression is
intentionally scoped to the TypeScript target.

## Go Client Runtime Tests

`just golden-go::test` reads the [Go fixture plan](../../tests/generated-clients/go/fixtures.txt)
to generate fresh SDKs and select the native Go modules to test. Each module's
`go.mod` must link to its own generated SDK. Tests run in a disposable tree;
`just golden-go::prepare` refreshes the checkout-local IDE output.

## Rust Client Runtime Tests

Generated Rust clients also have standalone consumer test projects under
`tests/generated-clients/rust/`. Unlike golden comparison, these tests call real
generated clients over local HTTP and check decoding, error metadata, response
dispatch, and strict non-nullable controls.

```bash
just golden-rust::test          # reqwest, ureq, and aioduct
just golden-rust::test-reqwest  # one backend
```

Preparation runs the public generator CLI using the
[Rust fixture plan](../../tests/generated-clients/rust/fixtures.txt). Each consumer
project has its own checked-in manifest, lockfile, and ordinary Rust test files;
generated clients are unmodified path dependencies in an ignored directory. An
in-process registration check compares the planned directories with those Cargo
path dependencies. One Cargo invocation runs all cases for a backend. The
consumer tests and Rust golden checks share `target/rust-clients/` so Cargo can
reuse compatible dependencies across backends without merging the workspaces.

These projects are intentionally outside the generator workspace. `just test-all`
and generator coverage do not recursively build client crates. CI has a separate
Rust Client Tests matrix, and `just ci` includes these tests. They complement,
rather than replace, snapshot comparison and the all-golden compile checks.

See the [Rust consumer guide](../../tests/generated-clients/rust/README.md)
for direct Cargo/IDE use and the retained coverage per fixture.

## JVM Client Runtime Tests

Java and Kotlin runtime checks are standalone Gradle consumer builds under
`tests/generated-clients/jvm/`. `just golden-jvm::test` prepares fresh generated
dependencies and runs normal JUnit tests, one Gradle invocation per backend.
The generator and Gradle project discovery use the same
[shared JVM fixture plan](../../tests/generated-clients/jvm/fixtures.txt), with
backend-specific entries only where needed. Generated manifests are never
patched. Each fixture has an isolated consumer classpath. Both backends assert
union precedence and complete payload round-trips, not only wrapper identity or
discriminator substrings.

There are no JVM build subprocesses or global directory locks in the Rust test
suite. The independent JVM Client Tests CI matrix and `just ci` run these checks.

## Native Python Union Consumers

`just golden-python-clients::test httpx` and
`just golden-python-clients::test requests` generate fresh clients for
`firstMatch`, `strict`, and `raw`, run strict pyright on the unchanged files, then
run ordinary `unittest` consumers. The same contracts cover dataclasses, nested
containers, aliases, finite values, recursion, JSON/multipart transport encoding,
legacy tagged payloads, and authored tagged cases (missing/null/alternate labels,
ambiguity, projected properties, and raw JSON). In-process HTTP transports also
exercise lazy error decoding without bypassing each library's request encoder.
Native tests do not launch generation, type checkers, or other runners.

The same `just golden-python::build-httpx` / `build-requests` entrypoints run all
golden checks, fresh public-declaration checks and native consumers, both locally
and in CI. `golden-build-all` and `just ci` inherit this complete validation; CI
does not append a Python-specific test step. Dependencies are installed once in
a temporary environment created with the active Python (locally 3.15.2, CI `3.x`),
and the same checker (locally Pyright 1.1.414) and interpreter are used
throughout the backend's checks.
The generated SDK's minimum and explicit pyright target remain 3.12, a static contract,
not a claim that the native tests execute on the minimum runtime. See the
[Python configuration](python_config.md) for selection-policy semantics.

## Validation Contracts and Toolchains

- Missing fixture files fail their parser tests. Nested fixture paths are relative
  to the fixture tree exactly once; an empty discovery produces a failing test,
  not a green placeholder. Known malformed upstream documents are executed as
  explicit expected parse failures in `test_fixture_rejections.txt`. Missing
  files or read errors cannot satisfy those rejection expectations.
- Every golden directory must have its build manifest. Native validators reject
  empty selections and missing manifests instead of reporting `0/0 passed`.
- Rust golden builds and consumer test recipes honor `CARGO_TARGET_DIR` when set.
  Otherwise they share `target/rust-clients/` locally. CI caches that path with
  separate keys for its independent backend jobs.
- Python prepares dependencies and resolves pyright once per backend, sharing
  that environment across goldens, declaration checks and runtime consumers.
  [The native fixture plan](../../tests/generated-clients/python/fixtures.txt)
  supplies both the Pyright inputs and native import roots. Each validation uses
  a fresh tree; [`prepare` for IDE use](../../tests/generated-clients/python/README.md)
  refreshes a separate checkout-local tree. `PYTHON` selects the interpreter used
  to create the temporary environment; the active `pyright` is used when
  available, otherwise npm resolves it once.
- Development and ordinary CI validation select current Rust `stable` (locally
  validated with Rust 1.100.1). MSRV checks explicitly select Rust 1.90.0; they do
  not substitute for stable validation.
- Local TypeScript validation uses TypeScript 7.0.2 and project-local Vite+
  1.11.1 on Node 26.15.1, resolving Vite 8.4.4, Rolldown 1.5.1 and Oxfmt 0.83.0.
  `npm exec --package=typescript@7.0.2 --package=oxfmt@0.83.0 -- just
  golden-typescript::build-tsc` supplies both tools without changing generated packages.
- Current local JVM validation uses Homebrew JDK 27.0.1.1 with Gradle 9.9.4,
  respecting `JAVA_HOME` or the active JVM. CI validates on JDK 27. Generated
  libraries may declare a Java 17 compile target independently of the consumer JVM.

Fixture discovery is tested in-process through the same build-support module
used by `build.rs`. Cargo compiles and executes the registered parser tests
normally; no test harness launches a compiler, build tool, or validation script.
`just script-check` lints the native build entrypoints. Tool orchestration belongs
to just/CI, which directly run the golden builds and ordinary consumer projects.

`just ci` includes generator tests and coverage, all nine generators' native
golden builds, and TypeScript/Python/Rust/JVM consumer tests. Golden comparison is already included
in `test-all`, so the full recipe does not repeat it as another standalone step.

## Artifact Paths and Snapshot Differences

The CLI writer and snapshot tests resolve paths with the same artifact manifest.
Paths are relative to the output root and use `/` separators. Invalid relative
paths, duplicate destinations, and file paths that would also have to be
directories fail before the writer creates or overwrites generated files.

A whole-case comparison reports added, stale, and changed files together, in
path order. Changed files include a unified diff; line endings and terminal
newlines are significant. If the differences are intentional, rerun the case
with `UPDATE_GOLDEN=1`. Selected-file snapshots still compare only those files.

## Fixture Generators

The `fixture-generators/` crates generate OpenAPI specs from Rust code using utoipa annotations. This ensures fixtures are type-checked and valid:

```bash
cargo run --bin fixture-generator-petstore-spec-generator
cargo run --bin fixture-generator-enum-repr-spec-generator
cargo run --bin fixture-generator-additional-properties-spec-generator
```

Output goes to `tests/fixtures/valid/`.
