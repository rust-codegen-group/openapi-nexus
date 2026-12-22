# List available recipes
default:
    @just --list --list-submodules

mod golden-typescript 'just/golden-typescript.just'
mod golden-typescript-clients 'just/golden-typescript-clients.just'
mod golden-go 'just/golden-go.just'
mod golden-rust 'just/golden-rust.just'
mod golden-python 'just/golden-python.just'
mod golden-python-clients 'just/golden-python-clients.just'
mod golden-java 'just/golden-java.just'
mod golden-kotlin 'just/golden-kotlin.just'
mod golden-jvm 'just/golden-jvm.just'
mod messagepack 'just/messagepack.just'

# ---------- Build ----------

# Build the project
build:
    cargo build

# Build release
build-release:
    cargo build --release

# Check (compile without running)
check:
    cargo check

# Check all targets
check-all:
    cargo check --all-targets --all-features

# Check MSRV (1.90)
msrv:
    cargo +1.90.0 check

# ---------- Lint ----------

# Apply formatting
fmt:
    cargo fmt --all
    rustfmt --edition 2024 tests/generated-clients/rust/support/*.rs tests/generated-clients/rust/support/*/*.rs tests/generated-clients/rust/*/tests/*.rs tests/generated-clients/messagepack/wire.rs

# Check formatting
fmt-check:
    cargo fmt --all -- --check
    rustfmt --edition 2024 --check tests/generated-clients/rust/support/*.rs tests/generated-clients/rust/support/*/*.rs tests/generated-clients/rust/*/tests/*.rs tests/generated-clients/messagepack/wire.rs

# Run clippy with warnings as errors
clippy:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# Run all lint checks (fmt-check + clippy)
lint: fmt-check clippy

# ---------- Test ----------

# Run tests with nextest
test:
    cargo nextest run --workspace

# Run doctests only
test-doc:
    cargo test --doc --workspace

# Run all tests (nextest + doctests)
test-all: test test-doc

# Lint native validation entrypoints
script-check:
    shellcheck scripts/golden-build-*.sh scripts/generate-*-client-fixtures.sh

# Filter workspace tests by name
test-specific TEST_NAME:
    cargo test --workspace {{ TEST_NAME }}

# ---------- Coverage ----------

# Pool four profiles per binary instead of writing one per nextest process.
coverage_profile := env('LLVM_PROFILE_FILE_NAME', 'openapi-nexus-%4m.profraw')

# Start fresh even though --no-report permits accumulating multiple runs.
[env('LLVM_PROFILE_FILE_NAME', coverage_profile)]
_coverage-collect:
    cargo llvm-cov clean --workspace
    cargo llvm-cov nextest --workspace --no-report

# Run workspace tests and show the coverage summary
coverage: _coverage-collect && coverage-report

# Run workspace tests and open the HTML coverage report
coverage-html: _coverage-collect && coverage-report-html _coverage-open

# Run workspace tests and export LCOV for CI/editors
coverage-lcov: _coverage-collect && coverage-report-lcov

# `report` needs a quoted package wildcard to include the whole workspace.

# Show the last coverage summary without rerunning tests
coverage-report:
    cargo llvm-cov report -p '*' --summary-only

# Export HTML from existing profiles without rerunning tests or opening a browser
coverage-report-html:
    cargo llvm-cov report -p '*' --html --output-dir coverage

# Export LCOV from existing profiles without rerunning tests
coverage-report-lcov:
    mkdir -p coverage
    cargo llvm-cov report -p '*' --lcov --output-path coverage/lcov.info

_coverage-open:
    open coverage/html/index.html 2>/dev/null || xdg-open coverage/html/index.html 2>/dev/null || true

# ---------- Docs ----------

# Build and open rustdoc
doc:
    cargo doc --no-deps --open

# Build rustdoc without opening (CI mode)
doc-check:
    RUSTDOCFLAGS="-Dwarnings" cargo doc --workspace --no-deps

# Build the mdbook
book:
    mdbook build docs

# Serve the mdbook with live reload
book-serve:
    mdbook serve docs --open

# ---------- Generate ----------

# Generate TypeScript from a spec file
generate-typescript INPUT OUTPUT:
    cargo run --bin openapi-nexus -- generate --input {{ INPUT }} --output {{ OUTPUT }} --generators typescript-fetch

# Generate Go from a spec file
generate-go INPUT OUTPUT:
    cargo run --bin openapi-nexus -- generate --input {{ INPUT }} --output {{ OUTPUT }} --generators go-http

# Generate Java from a spec file
generate-java INPUT OUTPUT:
    cargo run --bin openapi-nexus -- generate --input {{ INPUT }} --output {{ OUTPUT }} --generators java-okhttp

# Generate Kotlin from a spec file
generate-kotlin INPUT OUTPUT:
    cargo run --bin openapi-nexus -- generate --input {{ INPUT }} --output {{ OUTPUT }} --generators kotlin-okhttp

# Generate all languages from a spec file
generate-all INPUT OUTPUT:
    cargo run --bin openapi-nexus -- generate --input {{ INPUT }} --output {{ OUTPUT }} --generators typescript-fetch,go-http,java-okhttp,kotlin-okhttp

# Check TypeScript compilation in output directory
check-ts OUTPUT_DIR:
    cd {{ OUTPUT_DIR }} && npx tsc --noEmit

# ---------- Golden (top-level convenience) ----------

# Check Rust, Go and JVM source layout and compare all snapshots (no native builds)
golden-check:
    cargo test --workspace --test snapshots

# Update .golden files for all generators
golden-update: golden-typescript::update golden-go::update golden-rust::update golden-python::update golden-java::update golden-kotlin::update

# Validate all goldens and their integrated consumer contracts
golden-build-all: golden-typescript::build golden-go::build golden-rust::build golden-python::build golden-java::build golden-kotlin::build

# ---------- Publish ----------

# Dry-run publish to verify packaging
publish-dry-run:
    cargo publish --dry-run -p openapi-nexus

# Publish openapi-nexus to crates.io
publish:
    cargo publish -p openapi-nexus

# ---------- CI (run everything locally) ----------

# Run the full CI pipeline locally
ci: fmt-check golden-python::ruff-check clippy doc-check book msrv script-check test-all coverage-lcov golden-build-all golden-typescript-clients::test golden-rust::test golden-jvm::test messagepack::test
