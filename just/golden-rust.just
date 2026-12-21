# Golden tests: Rust

set working-directory := '..'

# Update all Rust .golden files
update: update-reqwest update-ureq update-aioduct

# Update Rust reqwest .golden files
@update-reqwest:
    UPDATE_GOLDEN=1 cargo test --workspace --test snapshots rust_reqwest:: -- --nocapture

# Update Rust ureq .golden files
@update-ureq:
    UPDATE_GOLDEN=1 cargo test --workspace --test snapshots rust_ureq:: -- --nocapture

# Update Rust aioduct .golden files
@update-aioduct:
    UPDATE_GOLDEN=1 cargo test --workspace --test snapshots rust_aioduct:: -- --nocapture

# Compile-check all Rust goldens
build: build-reqwest build-ureq build-aioduct

# Compile-check Rust reqwest goldens
@build-reqwest:
    ./scripts/golden-build-rust.sh reqwest

# Compile-check Rust ureq goldens
@build-ureq:
    ./scripts/golden-build-rust.sh ureq

# Compile-check Rust aioduct goldens
@build-aioduct:
    ./scripts/golden-build-rust.sh aioduct

# Generate fresh clients and run their consumer test projects
test: test-reqwest test-ureq test-aioduct

# Prepare generated dependencies for direct Cargo/IDE use
@prepare BACKEND:
    bash ./scripts/generate-rust-client-fixtures.sh {{ quote(BACKEND) }}

@test-reqwest: (prepare "reqwest") (test-prepared "reqwest")

@test-ureq: (prepare "ureq") (test-prepared "ureq")

@test-aioduct: (prepare "aioduct") (test-prepared "aioduct")

# CI restores the consumer cache between preparation and testing.
@test-prepared BACKEND:
    CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/rust-clients}" cargo test --locked --manifest-path {{ quote("tests/generated-clients/rust/" + BACKEND + "/Cargo.toml") }}
    # Keep preserve_order out of the default suite's Cargo feature graph.
    CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/rust-clients}" cargo test --locked --manifest-path {{ quote("tests/generated-clients/rust/" + BACKEND + "/Cargo.toml") }} --features rust-ordered-maps --test ordered_maps
    # Check buffered numbers with sorted keys and projected records with ordered keys.
    if [ {{ quote(BACKEND) }} = aioduct ]; then \
        export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/rust-clients}"; \
        manifest={{ quote("tests/generated-clients/rust/" + BACKEND + "/Cargo.toml") }}; \
        cargo test --locked --manifest-path "$manifest" --test union_selection --test model_fields \
            --features serde_json/arbitrary_precision && \
        cargo test --locked --manifest-path "$manifest" --test tagged_union_policies --test union_policies --test ordered_maps \
            --features serde_json/arbitrary_precision,rust-ordered-maps; \
    fi
