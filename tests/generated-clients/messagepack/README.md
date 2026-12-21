# Standalone MessagePack exchange

Run `just messagepack::test` from the repository root with Rust, `jq`, Node.js
LTS and Python 3.12+. The recipe honors `TSC` and `PYTHON`. It builds the CLI
once, reads its executable path from Cargo, and resolves `tsc` once (using
`npm exec` if needed). It installs each backend's generated Python packages
and their declared dependencies into a separate temporary directory using
`uv` or `pip`. No global Python packages are needed or modified.

The recipe generates fresh SDKs from the [same fixture](../../fixtures/valid/messagepack-exports.yaml)
in a temporary directory. The [standalone profile](../rust/messagepack-exports.toml)
enables automatic discovery of all supported component schemas.
The Rust, TypeScript and two Python consumers first write independent binary
messages. Each then reads the other producers' files with its own generated
decoder. Python also checks each writer's raw named maps and binary values
with `msgpack.unpackb`. The Rust peer uses `map_type = "indexmap"`. For the
`ordered` dictionary, every peer checks the key sequence `z, id, a`, with the
required key in the middle. These are non-index string keys: JavaScript
enumerates array-index keys in numeric order. Other messages compare values,
not key order or integer marker width.
The consumers also exercise omitted, nil and populated nullable object
references, required dictionary keys on named and inline maps, and exact
integer inputs on either side of the `float32` precision boundary.

[Invalid messages](invalid.txt) use one `Schema hex-bytes reason` per line.
All readers reject the same corpus. The Python tests also provide a raw `uint64`
above the safe range in a floating-point field to catch rounding before validation.
TypeScript and Python compare the default and [strict](../rust/messagepack-exports-reject-unknown.toml)
unknown-field policies; the Rust consumers cover both separately.
