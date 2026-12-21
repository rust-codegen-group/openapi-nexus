# Changing generated clients

## Choose the owner

Start from the [pipeline](../docs/src/architecture.md) and a neighboring
emitter. Trace a small input until the first point where a fact is lost.

| Decision | Owner |
| --- | --- |
| What the input declares across OpenAPI versions | [Lowering](../src/ir/lower/) and the [shared IR](../docs/src/ir_reference.md) |
| How backends interpret the same wire shape | Shared plans such as [union selection](../src/generators/union_wire.rs) and [request inputs](../src/generators/request_inputs.rs) |
| How a language represents a type, name or codec | Its generator, shared across transports when the representation is the same |
| How to call an HTTP library | The transport adapter, not a branch in lowering |
| Where a file is written or compared | The [artifact manifest](../src/codegen/artifact_manifest.rs) used by the writer and snapshots |

Inspect the [registry](../src/generators/registry.rs) and [built-in registrations](../src/generators/orchestrator.rs)
when assessing scope. Do not infer backend coverage from one fixture or one
language's implementation. A generator receives `&IrSpec`, not raw OpenAPI.

For ambiguous inputs, prefer a deterministic default that preserves the
wire value. Document when users can select strict matching or fall back to
raw or dynamically typed values through configuration or CLI options.
Test the default and the opt-in behavior. Reject generation unconditionally
only when no usable client can be produced.

### Rust SDK errors

Resolve the [SDK error name](rust-coding-standards.md#generated-rust-sdk-errors)
once from the final crate name. Reuse it in operation signatures, codecs and
the crate-root export. Vary the enum's variants with the enabled capabilities;
standalone MessagePack exports must not pull in an HTTP client. Allocate typed
HTTP body variants by operation and response case, not by schema alone. Two
statuses can use the same model and still require distinct handling.

Check that a native caller can propagate two operations with `?` in one
function. Exercise an error response whose body fails to decode and verify
the original status, headers and bytes as well as the cause. See the
[consumer interface](../docs/src/rust_config.md#generated-error-handling).

## Keep source structured until rendering

Use sigil-stitch for new and substantially changed emission. Build files and
imports with `FileSpec` and `ImportSpec`; use `TypeSpec`, `FunSpec`, `FieldSpec`,
`ParameterSpec` and `AnnotationSpec` for declarations. Compose structured
blocks with `add_code` or `sigil_quote!`. Static runtime templates may stay
static; do not add a second dynamic templating system.

Keep `TypeName` values intact. Use `primitive` for built-ins or local atoms,
`importable` or `importable_type` for collected imports, and `qualified` for
inline paths. Compose generics, nullable types, references, unions and
intersections with type constructors. Rendering to a string early loses the
information the file renderer needs to collect imports.

Use `sigil_quote!` for bodies and expressions. This example checks that a
Rust keyword is escaped in the field access but not in the JSON key:

```rust
use sigil_stitch::{assert_rendered, lang::rust::Rust, prelude::sigil_quote};

#[test]
fn keyword_field_keeps_its_wire_name() {
    let wire_name = "box";
    let field_name = "box";
    let entry = sigil_quote!(RustLang {
        map.serialize_entry($S(wire_name), &self.$N(field_name))?;
    })
    .expect("map entry builds");

    assert_rendered!(Rust::new(), entry, "map.serialize_entry(\"box\", &self.r#box)?;\n");
}
```

Pass the allocated identifier to `$N`, not a pre-escaped string.

| Value or operation | Marker |
| --- | --- |
| Type, identifier, quoted string | `$T`, `$N`, `$S` respectively |
| String with verbatim target interpolation sigils | `$V` |
| Literal value, not a formatted statement | `$L` |
| Nested block or sequence of blocks | `$C`, `$C_each` |
| Conditional or repeated emission at generation time | `$if`, `$else_if`, `$else`, `$for` with explicit separators |
| Joined types or literals | `$T_join`, `$join` |
| Comments, attributes or line continuation | `$comment`, `$attr`, `$+` |

Write target-language control flow directly in the quote. `$if` chooses
what gets emitted; it does not generate an `if` in the client. Propagate
construction failures with the [artifact context](rust-coding-standards.md#error-handling).

## When the renderer lacks a construct

Check the current API before using `TypeName::raw`, `CodeBlock::of`, raw
builder calls or `$L` for syntax. Existing formatted source is not a precedent.
Isolate only the unsupported static token or fragment, explain the renderer
limitation next to it and keep all dynamic parts structured. Never put a
dynamic statement or declaration inside `$L(format!(...))` or `add_statement`.

Pin syntax, whitespace and imports with `assert_quote!`, `assert_rendered!`
or an exact golden comparison. Register whole-package cases in the
[case registry](../tests/golden_cases.tsv) and runtime inputs in the relevant
consumer fixture plan. Review regenerated output and run the affected
[native builds and consumer tests](../CONTRIBUTING.md#verification).
