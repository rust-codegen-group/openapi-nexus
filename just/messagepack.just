# Native exchange of freshly generated standalone MessagePack codecs.

set working-directory := '..'

# Build the SDKs once, then have every reader check every other writer.
test:
    #!/usr/bin/env bash
    set -euo pipefail
    project=tests/generated-clients/messagepack
    python="$(command -v "${PYTHON:-python3}")" || { echo 'Python 3.12+ is required' >&2; exit 2; }
    [[ "$python" = /* ]] || python="$(pwd -P)/$python"
    if command -v uv >/dev/null; then
        install=(uv pip install --python "$python")
    else
        install=("$python" -m pip install --disable-pip-version-check)
    fi
    tsc="${TSC:-}"
    if [[ -z "$tsc" ]]; then
        tsc="$(command -v tsc || npm exec --yes --prefer-offline --package=typescript@7.0.2 -- which tsc)"
    fi
    parent="$(cd "${TMPDIR:-/tmp}" && pwd -P)"
    [[ "$parent" != *:* ]] || { echo 'TMPDIR cannot contain a colon in PYTHONPATH' >&2; exit 2; }
    run="$(mktemp -d "$parent/.nexus-messagepack.XXXXXX")"
    cleanup() {
        if [[ -d "$run" && ! -L "$run" && "$(cd "$run" && pwd -P)" == "$run" ]]; then
            rm -rf -- "$run"
        fi
    }
    trap cleanup EXIT
    cp -- "$project"/{Cargo.toml,Cargo.lock,wire.rs,wire.test.mjs,typecheck.ts,test_wire.py,invalid.txt} "$run/"
    mkdir -p "$run"/wire/{rust,typescript,httpx,requests}

    # Reuse one native build for both policies and every backend.
    cli="$(cargo build --quiet --locked --bin openapi-nexus --message-format=json-render-diagnostics \
        | jq -er 'select(.target.name == "openapi-nexus" and .executable != null).executable')"
    generate() {
        local backend="$1" output="$2" profile="$3"
        shift 3
        "$cli" generate --input tests/fixtures/valid/messagepack-exports.yaml \
            --config "tests/generated-clients/rust/$profile.toml" --generators "$backend" \
            --output "$run/$output" "$@"
    }
    generate rust-aioduct rust-aioduct messagepack-exports --generator-config rust-aioduct.map_type=indexmap
    generate typescript-fetch typescript messagepack-exports
    generate typescript-fetch typescript-strict messagepack-exports-reject-unknown
    for backend in httpx requests; do
        generate "python-$backend" "$backend/normal" messagepack-exports \
            --generator-config "python-$backend.package_name=interop"
        generate "python-$backend" "$backend/strict" messagepack-exports-reject-unknown \
            --generator-config "python-$backend.package_name=strict"
        # Install exactly the dependencies declared by each pair of generated packages.
        "${install[@]}" --quiet --target "$run/$backend/site" "$run/$backend/normal" "$run/$backend/strict"
    done

    "$tsc" --project "$run/typescript"
    "$tsc" --project "$run/typescript-strict"
    # Resolve public subpaths through package.json, not a private dist path.
    mkdir "$run/node_modules"
    ln -s ../typescript "$run/node_modules/message-pack-exports-fixture"
    ln -s ../typescript-strict "$run/node_modules/message-pack-exports-strict"
    "$tsc" --noEmit --strict --exactOptionalPropertyTypes --module es2020 \
        --target es2020 --moduleResolution bundler "$run/typecheck.ts"

    export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/rust-clients}"
    exchange() {
        local action="$1" suite="$2" backend
        printf '\nMessagePack: %s peer messages\n' "$action"
        WIRE_ACTION="$action" cargo test --quiet --locked --manifest-path "$run/Cargo.toml" --test wire
        (cd "$run" && WIRE_ACTION="$action" node --test wire.test.mjs)
        for backend in httpx requests; do
            (cd "$run" && BACKEND="$backend" PYTHONPATH="$run/$backend/site" \
                "$python" -S -m unittest -v "test_wire.$suite")
        done
    }
    exchange write Write
    exchange read Read
