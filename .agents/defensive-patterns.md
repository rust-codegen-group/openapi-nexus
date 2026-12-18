# Failure modes to check during implementation and review

Use the section that matches the diff. These cases can pass `cargo check`
and still change the client a user receives.

## Rust APIs and ownership

- For a clone inside a loop, identify the two owners that need independent
  values. If one side only reads, borrow. If the source is consumed, move.
  Watch for the same copy hidden by `to_owned`, `to_vec` or `cloned`.
- When adding an enum variant, inspect existing wildcard arms. Would a new
  backend, schema kind or policy silently take another variant's behavior?
- When adding an error path, check the crate's library and binary together.
  Route handwritten Rust failures through value-typed SNAFU payloads instead of
  competing error enums, `Result` aliases, `Other` catch-alls or synthetic
  `SigilStitchError::Render` wrappers; separate pure selection outcomes from
  errors. Check [error-architecture.md](error-architecture.md) for the taxonomy
  map, boundary extractions and review checklist (generated client error
  templates remain covered under `HTTP dispatch and errors` below).

## Lowering, references and composition

- Compare equivalent 3.0, 3.1 and 3.2 inputs when changing a shared IR fact.
  In particular, distinguish an absent property, a present `null` and a
  concrete value. A nullable array is not an array of nullable items.
- Follow aliases with a cycle guard. Exercise both a repeated reference and
  a recursive one: a global visited set can suppress a valid sibling use.
- For `allOf`, test the composed object **and** the standalone base. If one
  member requires a shared key, a flattened decoder must not consume it twice.
  Null must satisfy every applicable constraint. See the [Rust record plan](../src/generators/rust/common/record_shape.rs).

## Unions and wire names

- Check [union selection](../docs/src/union_wire_contract.md) before changing
  a codec. Match the complete wire value before projecting the payload. Try
  absent, unknown and alternate legal tags, and an adjacent payload with a
  same-named field. Check decode **and** re-encode, not just the chosen type.
- For identifier changes, try a keyword, a pair that normalizes to one name
  and a collision with a generated helper. Allocate names once per record in
  declaration order. Check that JSON keys and multipart names stay verbatim
  and that every access uses the [same allocation](../src/generators/rust/common/field_names.rs).

## HTTP dispatch and errors

- Try an exact status, a matching range and `default` together. Verify the
  [precedence](../src/generators/response_names.rs) even when two responses
  share a payload type. Changing the schema name must not reclassify a status.
- Distinguish failure to send, failure to read a body and failure to decode a
  complete body. Assert the status, headers and raw data the documented API
  promises, not only a formatted error string. Use a local peer when the
  transport itself is under test.

## Output and test coverage

- If a snapshot passes but the client fails, inspect tracked imports, target
  escaping and the generated package manifest. Fix the emitter, not the
  generated source or consumer's copy. TypeScript has both `tsc` and `vp`
  cases; a passing check for one toolchain does not cover the other.
- For new files, compare writer and snapshot paths through the same
  [manifest](../src/codegen/artifact_manifest.rs). Try duplicate paths and a
  file that is also another file's parent. Do not normalize away `..`.
- For a reduced report, scan the input, generated comments, package metadata
  and test names for identifying text before staging. Keep only synthetic
  data needed to reproduce the behavior.
- After moving a suite, compare test discovery before and after for each
  affected backend. A successful filtered run with zero cases proves nothing.
  Check the [snapshot registry](../tests/golden_cases.tsv) and the native
  fixture plan separately; neither registration implies the other.
