# Architecture

## Pipeline

```mermaid
flowchart TD
    A["OpenAPI YAML / JSON"] --> B

    B["Parser
    Parses YAML/JSON into ParsedSpec
    Auto-detects OAS 3.0 / 3.1 / 3.2"]

    B --> C

    C["IR Lowering
    Lowers ParsedSpec into IrSpec
    Version-agnostic IR"]

    C --> D

    D["CodeGenerator::generate()
    Each generator receives &IrSpec
    Returns Vec&lt;FileInfo&gt;"]

    D --> E

    E["FileWriter::write_files()
    Writes files to disk"]
```

Lowering happens once in the orchestrator (`src/generators/orchestrator.rs`). Generators never touch raw OpenAPI types.

## Module Layout

openapi-nexus is a single crate. All modules live under `src/`:

```
src/
├── cli/              CLI argument parsing and entry point
├── codegen/          CodeGenerator/FileWriter traits, GeneratorType, Language enums
├── config/           Configuration loading (CLI > env > TOML > defaults)
├── ir/               IrSpec types and lowering passes
│   ├── dependencies.rs  Direct schema dependency facts, separate from support policy
│   ├── schema_edges.rs  Raw schema-edge adapters with lowering/fact projections
│   └── lower/        v30.rs, v31.rs, v32.rs, names.rs, references.rs, type_set.rs
├── spec/             Raw OAS types (v30, v31, v32)
├── parser/           YAML/JSON parsing, OAS version auto-detection
└── generators/       One submodule per generator
    ├── typescript/fetch/
    ├── go/http/
    ├── rust/common/         Shared model + API emission for Rust backends
    ├── rust/reqwest/
    ├── rust/ureq/
    ├── rust/aioduct/
    ├── python/common/       Shared model + API emission for Python backends
    ├── python/httpx/
    ├── python/requests/
    ├── java/okhttp/
    ├── kotlin/okhttp/
    ├── orchestrator.rs      Orchestrates parse → lower → generate → write
    └── registry.rs          Maps GeneratorType to constructor
```

## The CodeGenerator Trait

```rust
pub trait CodeGenerator {
    fn language(&self) -> Language;
    fn generator_type(&self) -> GeneratorType;
    fn generate(&self, ir: &IrSpec) -> Result<Vec<FileInfo>, GeneratorError>;
}
```

`CombinedGenerator` is a blanket impl of `CodeGenerator + FileWriter`. The orchestrator stores generators as `Box<dyn CombinedGenerator + Send + Sync>` and calls `generate()` then `write_files()`.

## Code Emission

All generators use [sigil-stitch](https://github.com/adamcavendish/sigil-stitch), a type-safe code generation framework. sigil-stitch provides:

- Language-specific type systems (TypeScript, Go, Rust, Python, Java, Kotlin)
- Import tracking and deduplication
- Width-aware pretty printing
- The `sigil_quote!` macro for inline code templates with `$if`, `$for`, `$let` directives

Each generator's `sigil_emit*.rs` files contain the emission logic that transforms IR types into sigil-stitch AST nodes.

### HTTP parameter names

Names in an operation's public signature are not necessarily the strings sent
to the server. For example, `2fa` is a legal query key but cannot start a
parameter identifier. Generators give it a usable source name such as `arg2fa`
or `param_2fa`. If two inputs would share a name, the generator disambiguates
them in the operation's scope. This also covers collisions with a request body
or an internal request variable. The signature and method body use the same
allocated names; path placeholders, query keys and header names keep their
original spelling.
