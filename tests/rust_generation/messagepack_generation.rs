use openapi_nexus::CodeGenerator;
use openapi_nexus::codegen::GeneratorType;
use openapi_nexus::codegen::traits::file_writer::FileInfo;
use openapi_nexus::config::{Config, ConfigFile, GlobalConfig};
use openapi_nexus::generators::GeneratorError;
use openapi_nexus::generators::OpenApiCodeGenerator;
use openapi_nexus::generators::rust::aioduct::RustAioductCodeGenerator;
use openapi_nexus::generators::rust::reqwest::RustReqwestCodeGenerator;
use openapi_nexus::generators::rust::ureq::RustUreqCodeGenerator;
use openapi_nexus::ir::lower::lower;
use openapi_nexus::ir::types::IrSpec;
use openapi_nexus::parser::parse_content_yaml;

const STANDALONE_MESSAGEPACK: &str = "[http]\nenabled = false\n[messagepack]\nenabled = true\n";
const RUST_BACKENDS: [GeneratorType; 3] = [
    GeneratorType::RustAioduct,
    GeneratorType::RustReqwest,
    GeneratorType::RustUreq,
];

fn generate_from_toml(ir: &IrSpec, toml_src: &str) -> Result<Vec<FileInfo>, GeneratorError> {
    generate_for_backend(GeneratorType::RustAioduct, ir, toml_src)
}

fn generate_for_backend(
    backend: GeneratorType,
    ir: &IrSpec,
    toml_src: &str,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let parsed: ConfigFile = toml::from_str(toml_src).expect("valid ConfigFile TOML");
    let table = parsed.generators.get(&backend).cloned().unwrap_or_default();
    match backend {
        GeneratorType::RustAioduct => RustAioductCodeGenerator::new(table)
            .with_transport(parsed.transport)
            .generate(ir),
        GeneratorType::RustReqwest => RustReqwestCodeGenerator::new(table)
            .with_transport(parsed.transport)
            .generate(ir),
        GeneratorType::RustUreq => RustUreqCodeGenerator::new(table)
            .with_transport(parsed.transport)
            .generate(ir),
        GeneratorType::TypeScriptFetch
        | GeneratorType::GoHttp
        | GeneratorType::PythonHttpx
        | GeneratorType::PythonRequests
        | GeneratorType::KotlinOkhttp
        | GeneratorType::JavaOkhttp => panic!("unexpected Rust backend in test: {backend}"),
    }
}

#[test]
fn standalone_exports_only_depend_on_indexmap_for_reachable_dictionaries() {
    // Count keeps standalone discovery viable even if the only dictionary is skipped.
    for (extra, uses_map) in [
        ("", false),
        ("Data: {type: object, additionalProperties: true}", false),
        (
            "Data: {type: object, additionalProperties: {type: integer}}",
            true,
        ),
        (
            "Data: {type: object, properties: {weights: {type: object, additionalProperties: {type: integer}}}}",
            true,
        ),
        (
            "Data: {type: object, properties: {name: {type: string}}, additionalProperties: {type: integer}}",
            true,
        ),
    ] {
        let source = format!(
            r#"openapi: 3.1.0
info: {{title: Dictionaries, version: '1'}}
paths: {{}}
components:
  schemas:
    Count: {{type: integer}}
    {extra}
"#
        );
        let ir = lower(parse_content_yaml(&source).unwrap()).unwrap();
        for backend in RUST_BACKENDS {
            let settings = format!("{STANDALONE_MESSAGEPACK}[{backend}]\nmap_type = 'indexmap'");
            let files = generate_for_backend(backend, &ir, &settings).unwrap();
            let output = |filename| {
                files
                    .iter()
                    .find(|file| file.filename == filename)
                    .unwrap()
                    .content
                    .as_str()
            };
            let manifest: toml::Table = output("Cargo.toml").parse().unwrap();
            let deps = manifest["dependencies"].as_table().unwrap();
            assert_eq!(
                deps.contains_key("indexmap"),
                uses_map,
                "{backend}: {extra}"
            );
            assert!(!deps.contains_key("serde_json"));
            assert!(!deps.contains_key(&backend.framework()));
            assert_eq!(
                output("src/messagepack_runtime.rs").contains("indexmap::IndexMap"),
                uses_map,
                "{backend}: {extra}"
            );
            let wire = output("src/messagepack.rs");
            assert!(wire.contains("pub fn encode_count("));
            assert_eq!(
                wire.contains("pub fn encode_data("),
                uses_map,
                "{backend}: {extra}"
            );
        }
    }
}

#[test]
fn model_modules_preserve_keyword_components_and_the_barrel() {
    let source = r#"openapi: 3.1.0
info: {title: Keyword models, version: '1'}
paths: {}
components:
  schemas:
    Type: {type: string}
    Mod: {type: integer}
    Crate: {type: boolean}
"#;
    let ir = lower(parse_content_yaml(source).unwrap()).unwrap();
    let files = generate_from_toml(&ir, STANDALONE_MESSAGEPACK).unwrap();
    let modules = files.iter().find(|f| f.filename == "mod.rs").unwrap();
    for (stem, ident) in [("type", "r#type"), ("mod_", "mod_"), ("crate_", "crate_")] {
        assert!(files.iter().any(|f| f.filename == format!("{stem}.rs")));
        assert!(
            modules
                .content
                .contains(&format!("mod {ident};\npub use {ident}::*;")),
            "{}",
            modules.content
        );
    }
}

#[test]
fn string_enum_adapters_share_collision_free_names_with_the_model() {
    let source = r#"openapi: 3.1.0
info: {title: Wire names, version: '1'}
paths: {}
components:
  schemas:
    State: {type: string, enum: [in-progress, in_progress, '1x', '{}', self, 'a{{b}}']}
"#;
    let ir = lower(parse_content_yaml(source).unwrap()).unwrap();
    let files = generate_from_toml(&ir, STANDALONE_MESSAGEPACK).unwrap();
    let model = files
        .iter()
        .find(|file| file.filename == "state.rs")
        .unwrap();
    let wire = files
        .iter()
        .find(|file| file.filename == "src/messagepack.rs")
        .unwrap();
    for variant in [
        "InProgress",
        "InProgress2",
        "Variant2",
        "Variant3",
        "Variant4",
    ] {
        assert!(
            model.content.contains(&format!("{variant},")),
            "{}",
            model.content
        );
        assert_eq!(
            wire.content.matches(&format!("State::{variant} ")).count(),
            1,
            "{}",
            wire.content
        );
    }
    assert!(model.content.contains("f.write_str(\"{}\")"));
    let json = generate_from_toml(&ir, "").unwrap();
    let json_model = json
        .iter()
        .find(|file| file.filename == "state.rs")
        .unwrap();
    assert_eq!(model.content, json_model.content);
    assert!(json_model.content.contains("write!(f, \"a{{b}}\")"));
}

fn assert_string_alias_omitted(files: &[FileInfo]) {
    for file in files {
        assert_ne!(file.filename, "string.rs");
        for invalid in [
            "super::String",
            "crate::models::String",
            "pub use std::string::String;",
        ] {
            assert!(
                !file.content.contains(invalid),
                "{}: {invalid}",
                file.filename
            );
        }
    }
}

#[test]
fn standalone_dictionaries_resolve_omitted_primitive_aliases() {
    let source = r#"openapi: 3.1.0
info: {title: String reference, version: '1'}
paths: {}
components:
  schemas:
    String: {type: string}
    Labels:
      type: object
      additionalProperties: {$ref: '#/components/schemas/String'}
"#;
    let ir = lower(parse_content_yaml(source).unwrap()).unwrap();
    for backend in RUST_BACKENDS {
        for (mode, path) in [
            ("indexmap", "indexmap::IndexMap"),
            ("btreemap", "std::collections::BTreeMap"),
            ("hashmap", "std::collections::HashMap"),
        ] {
            let settings = format!("{STANDALONE_MESSAGEPACK}[{backend}]\nmap_type = '{mode}'");
            let files = generate_for_backend(backend, &ir, &settings).unwrap();
            let model = &files
                .iter()
                .find(|f| f.filename == "labels.rs")
                .unwrap()
                .content;
            assert!(
                model.contains(&format!(
                    "pub additional_properties: {path}<String, String>"
                )),
                "{backend}: {model}"
            );
            assert_string_alias_omitted(&files);
        }
    }
}

#[test]
fn suppressed_string_alias_is_available_to_sibling_models() {
    let source = r#"openapi: 3.1.0
info: {title: String reference, version: '1'}
paths: {}
components:
  schemas:
    String: {type: string}
    Titles: {type: array, items: {$ref: '#/components/schemas/String'}}
    Note:
      type: object
      required: [title]
      properties: {title: {$ref: '#/components/schemas/String'}}
"#;
    let ir = lower(parse_content_yaml(source).unwrap()).unwrap();
    for backend in RUST_BACKENDS {
        for settings in ["", STANDALONE_MESSAGEPACK] {
            let files = generate_for_backend(backend, &ir, settings).unwrap();
            let model = |filename| {
                files
                    .iter()
                    .find(|file| file.filename == filename)
                    .unwrap()
                    .content
                    .as_str()
            };
            assert!(model("titles.rs").contains("pub type Titles = Vec<String>;"));
            assert!(model("note.rs").contains("pub title: String,"));
            assert_string_alias_omitted(&files);
        }
    }
}

#[test]
fn private_adapters_yield_to_public_codecs_across_transports() {
    let source = r#"openapi: 3.1.0
info: {title: Shared names, version: '1'}
paths:
  /item:
    post:
      operationId: echo
      requestBody:
        required: true
        content:
          application/msgpack: {schema: {$ref: '#/components/schemas/Item'}}
      responses:
        '200':
          description: OK
          content:
            application/msgpack: {schema: {$ref: '#/components/schemas/Item'}}
components:
  schemas:
    ItemInto: {type: string}
    Item: {type: integer}
    ItemFrom: {type: string}
    Collection: {type: array, items: {$ref: '#/components/schemas/Item'}}
"#;
    let ir = lower(parse_content_yaml(source).unwrap()).unwrap();
    let options = r#"
        [http]
        formats = ["messagepack"]
        [messagepack]
        enabled = true
        [websocket.channels.echo]
        path = "/echo"
        sends = "Item"
        receives = "Item"
        formats = ["messagepack"]
        subprotocols = { messagepack = "echo.msgpack" }
    "#;
    for backend in RUST_BACKENDS {
        let files = generate_for_backend(backend, &ir, options).unwrap();
        let output = |filename| {
            files
                .iter()
                .find(|file| file.filename == filename)
                .unwrap()
                .content
                .as_str()
        };
        let wire = output("src/messagepack.rs");
        for public in ["encode_item_into", "decode_item_from"] {
            assert_eq!(
                wire.matches(&format!("pub fn {public}(")).count(),
                1,
                "{wire}"
            );
            assert!(
                wire.contains(&format!("pub(crate) fn _{public}(")),
                "{wire}"
            );
            for file in ["default.rs", "src/websocket.rs"] {
                assert!(
                    output(file).contains(&format!("crate::messagepack::_{public}")),
                    "{}",
                    output(file)
                );
            }
        }
        assert!(
            wire.contains("write_array(value, _encode_item_into)"),
            "{wire}"
        );
        assert!(wire.contains("read_array(_decode_item_from)"), "{wire}");
    }
}

#[test]
fn standalone_messagepack_discovers_all_supported_components() {
    let ir = lower(
        parse_content_yaml(include_str!("../fixtures/valid/messagepack-exports.yaml")).unwrap(),
    )
    .unwrap();
    let files = generate_from_toml(&ir, STANDALONE_MESSAGEPACK).unwrap();
    let file = |name| {
        files
            .iter()
            .find(|file| file.filename == name)
            .unwrap_or_else(|| panic!("missing generated file {name}"))
            .content
            .as_str()
    };
    let manifest: toml::Table = file("Cargo.toml").parse().unwrap();
    let dependencies = manifest["dependencies"].as_table().unwrap();
    assert!(dependencies.contains_key("rmp"));
    assert!(!dependencies.contains_key("rmpv"));
    assert!(!dependencies.contains_key("aioduct"));
    assert!(!dependencies.contains_key("serde_json"));
    assert!(!file("src/lib.rs").contains("pub mod apis;"));
    assert!(file("src/lib.rs").contains("pub mod runtime;"));
    assert!(file("nullable.rs").contains("pub enum OptionalNullable<T>"));
    assert!(
        !files
            .iter()
            .any(|file| matches!(file.filename.as_str(), "client.rs" | "auth.rs"))
    );
    let envelope = file("envelope.rs");
    assert!(
        envelope.contains("pub maybe_count: crate::runtime::OptionalNullable<i64>"),
        "{envelope}"
    );
    assert!(
        envelope.contains("pub revision: crate::runtime::Nullable<i64>"),
        "{envelope}"
    );
    assert!(envelope.contains("pub seq: Option<i64>"), "{envelope}");
    let mp = file("src/messagepack.rs");
    for stem in [
        "count",
        "payload_bytes",
        "packet",
        "envelope",
        "mode",
        "level",
        "scalars",
        "extensible",
        "variant_a",
        "variant_b",
        "choice",
    ] {
        for direction in ["encode", "decode"] {
            let signature = format!("pub fn {direction}_{stem}(");
            assert_eq!(mp.matches(&signature).count(), 1, "{signature}");
        }
    }
    assert!(files.iter().any(|file| file.filename == "payload_bytes.rs"));
    // Named case objects have standalone codecs even when inlined into a union.
    assert!(files.iter().any(|file| file.filename == "variant_a.rs"));
    for skipped in ["unused", "unsupported_packet"] {
        assert!(!mp.contains(&format!("encode_{skipped}(")));
        assert!(!mp.contains(&format!("decode_{skipped}(")));
        assert!(
            !files
                .iter()
                .any(|file| file.filename == format!("{skipped}.rs"))
        );
    }
    assert!(!mp.contains("UnknownField"));
}

#[test]
fn rejecting_unknown_fields_is_a_top_level_messagepack_option() {
    let ir = lower(
        parse_content_yaml(include_str!("../fixtures/valid/messagepack-exports.yaml")).unwrap(),
    )
    .unwrap();
    let files = generate_from_toml(
        &ir,
        r#"
        [http]
        enabled = false

        [messagepack]
        enabled = true
        unknown_fields = "reject"
        "#,
    )
    .unwrap();
    let mp = files
        .iter()
        .find(|file| file.filename == "src/messagepack.rs")
        .unwrap();
    assert!(mp.content.contains("Error::UnknownField"), "{}", mp.content);
    let err = toml::from_str::<ConfigFile>(
        r#"
        [messagepack]
        enabled = true
        unknown_fields = "sometimes"
        "#,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("unknown_fields"), "{err}");
}

#[test]
fn no_supported_messagepack_components_reports_failed_roots_and_field_paths() {
    let mut ir = lower(
        parse_content_yaml(include_str!("../fixtures/valid/messagepack-exports.yaml")).unwrap(),
    )
    .unwrap();
    ir.schemas
        .retain(|name, _| matches!(name.as_str(), "UnsupportedPacket" | "Unused"));
    let error = generate_from_toml(&ir, STANDALONE_MESSAGEPACK)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("no supported component schemas for MessagePack"),
        "{error}"
    );
    assert!(
        error.contains("UnsupportedPacket: opaque: Unused:"),
        "{error}"
    );
    assert_eq!(error.matches("Unused:").count(), 2, "{error}");

    ir.schemas.clear();
    let error = generate_from_toml(&ir, STANDALONE_MESSAGEPACK)
        .unwrap_err()
        .to_string();
    assert!(error.contains("components.schemas is empty"), "{error}");
}

#[test]
fn discovery_does_not_skip_a_required_http_schema() {
    let source = r#"
openapi: 3.1.0
info: {title: Required Wire Type, version: '1'}
paths:
  /packets:
    get:
      operationId: read_packet
      responses:
        '200':
          description: OK
          content:
            application/msgpack:
              schema: {$ref: '#/components/schemas/Packet'}
components:
  schemas:
    Count: {type: integer}
    Packet:
      type: object
      properties:
        opaque: {}
"#;
    let ir = lower(parse_content_yaml(source).unwrap()).unwrap();
    let error = generate_from_toml(
        &ir,
        r#"
        [http]
        formats = ["messagepack"]

        [messagepack]
        enabled = true
        "#,
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("response 200 application/msgpack: Packet: opaque:"),
        "{error}"
    );
}

#[test]
fn disabling_or_removing_websocket_removes_all_websocket_artifacts_and_dependencies() {
    let ir =
        lower(parse_content_yaml(include_str!("../fixtures/valid/http-messagepack.yaml")).unwrap())
            .unwrap();

    let ws_files = generate_from_toml(
        &ir,
        r#"
        [http]
        formats = ["json", "messagepack"]

        [messagepack]
        enabled = true

        [websocket]
        enabled = true

        [websocket.channels.records]
        path = "/ws/records"
        sends = "Record"
        receives = "Record"
        formats = ["messagepack"]
        subprotocols = { messagepack = "nexus.records.v1" }
        "#,
    )
    .unwrap();
    let ws_manifest: toml::Table = ws_files
        .iter()
        .find(|file| file.filename == "Cargo.toml")
        .unwrap()
        .content
        .parse()
        .unwrap();
    let ws_deps = ws_manifest["dependencies"].as_table().unwrap();
    assert!(ws_deps.contains_key("rmp"));
    assert!(ws_deps.contains_key("tokio-tungstenite"));
    assert!(ws_deps.contains_key("futures-util"));
    assert!(ws_files.iter().any(|f| f.filename == "src/websocket.rs"));
    assert!(
        ws_files
            .iter()
            .any(|f| f.filename == "src/websocket_runtime.rs")
    );
    assert!(
        ws_files
            .iter()
            .find(|f| f.filename == "src/lib.rs")
            .unwrap()
            .content
            .contains("pub mod websocket;")
    );

    // Setting `websocket.enabled = false` suppresses WS even when channel blocks remain in TOML.
    let disabled_ws = generate_from_toml(
        &ir,
        r#"
        [http]
        formats = ["json", "messagepack"]

        [messagepack]
        enabled = true

        [websocket]
        enabled = false

        [websocket.channels.records]
        path = "/ws/records"
        sends = "Record"
        receives = "Record"
        formats = ["messagepack"]
        subprotocols = { messagepack = "nexus.records.v1" }
        "#,
    )
    .unwrap();
    let plain_manifest: toml::Table = disabled_ws
        .iter()
        .find(|file| file.filename == "Cargo.toml")
        .unwrap()
        .content
        .parse()
        .unwrap();
    let plain_deps = plain_manifest["dependencies"].as_table().unwrap();
    assert!(plain_deps.contains_key("rmp"));
    assert!(!plain_deps.contains_key("tokio-tungstenite"));
    assert!(!plain_deps.contains_key("futures-util"));
    assert!(!disabled_ws.iter().any(|f| f.filename == "src/websocket.rs"));
    assert!(
        !disabled_ws
            .iter()
            .any(|f| f.filename == "src/websocket_runtime.rs")
    );
    assert!(
        !disabled_ws
            .iter()
            .find(|f| f.filename == "src/lib.rs")
            .unwrap()
            .content
            .contains("websocket")
    );
}

#[test]
fn websocket_channel_diagnostics_name_channel_direction_and_strict_subprotocols() {
    let ir = lower(
        parse_content_yaml(include_str!("../fixtures/valid/messagepack-exports.yaml")).unwrap(),
    )
    .unwrap();

    for (label, cfg_toml, needles) in [
        (
            "unknown schema",
            r#"
            [websocket.channels.updates]
            path = "/ws/updates"
            sends = "DoesNotExist"
            formats = ["messagepack"]
            subprotocols = { messagepack = "v1" }
            "#,
            &["WebSocket channel \"updates\": sends: unknown component schema \"DoesNotExist\""][..],
        ),
        (
            "unsupported MessagePack schema",
            r#"
            [messagepack]
            enabled = true

            [websocket.channels.updates]
            path = "/ws/updates"
            receives = "UnsupportedPacket"
            formats = ["messagepack"]
            subprotocols = { messagepack = "v1" }
            "#,
            &["WebSocket channel \"updates\": receives: UnsupportedPacket: opaque: Unused:"][..],
        ),
        (
            "no directions",
            r#"
            [websocket.channels.empty]
            path = "/ws/empty"
            formats = ["messagepack"]
            subprotocols = { messagepack = "v1" }
            "#,
            &["WebSocket channel \"empty\"", "sends"][..],
        ),
        (
            "relative path",
            r#"
            [websocket.channels.relative]
            path = "ws/relative"
            sends = "Packet"
            formats = ["messagepack"]
            subprotocols = { messagepack = "v1" }
            "#,
            &["WebSocket channel \"relative\"", "must start with '/'"][..],
        ),
        (
            "empty formats",
            r#"
            [websocket.channels.empty_fmt]
            path = "/ws/empty"
            sends = "Packet"
            formats = []
            "#,
            &[
                "WebSocket channel \"empty_fmt\"",
                "`formats` must not be empty",
            ][..],
        ),
        (
            "duplicate format",
            r#"
            [websocket.channels.dup_fmt]
            path = "/ws/dup"
            sends = "Packet"
            formats = ["json", "json"]
            subprotocols = { json = "v1" }
            "#,
            &["WebSocket channel \"dup_fmt\"", "duplicate format"][..],
        ),
        (
            "missing required subprotocol for default json format",
            r#"
            [websocket.channels.missing_proto]
            path = "/ws/missing"
            sends = "Packet"
            "#,
            &[
                "WebSocket channel \"missing_proto\"",
                "missing required `subprotocols`",
            ][..],
        ),
        (
            "missing required subprotocol for one of dual formats",
            r#"
            [websocket.channels.half_proto]
            path = "/ws/half"
            sends = "Packet"
            formats = ["messagepack", "json"]
            subprotocols = { messagepack = "v1.mp" }
            "#,
            &[
                "WebSocket channel \"half_proto\"",
                "missing required `subprotocols`",
                "\"json\"",
            ][..],
        ),
        (
            "extra subprotocol not in formats",
            r#"
            [websocket.channels.extra_proto]
            path = "/ws/extra"
            sends = "Packet"
            formats = ["json"]
            subprotocols = { json = "v1.json", messagepack = "v1.mp" }
            "#,
            &[
                "WebSocket channel \"extra_proto\"",
                "not listed in `formats`",
            ][..],
        ),
        (
            "duplicate subprotocol token across formats",
            r#"
            [websocket.channels.same_proto]
            path = "/ws/same"
            sends = "Packet"
            formats = ["json", "messagepack"]
            subprotocols = { json = "v1.shared", messagepack = "v1.shared" }
            "#,
            &["WebSocket channel \"same_proto\"", "duplicate subprotocol"][..],
        ),
    ] {
        let err = generate_from_toml(&ir, cfg_toml)
            .expect_err(&format!("{label} should fail"))
            .to_string();
        for needle in needles {
            assert!(
                err.contains(needle),
                "{label}: expected {needle:?} in {err}"
            );
        }
    }
}

#[test]
fn omitting_http_formats_defaults_to_json_only_generation() {
    let ir =
        lower(parse_content_yaml(include_str!("../fixtures/valid/http-messagepack.yaml")).unwrap())
            .unwrap();
    // Default config (no `[http].formats`) keeps JSON-only HTTP even on specs declaring msgpack.
    let files = generate_from_toml(&ir, "").unwrap();
    let manifest: toml::Table = files
        .iter()
        .find(|file| file.filename == "Cargo.toml")
        .unwrap()
        .content
        .parse()
        .unwrap();
    assert!(
        !manifest["dependencies"]
            .as_table()
            .unwrap()
            .contains_key("rmp")
    );
    assert!(!files.iter().any(|f| f.filename == "src/messagepack.rs"));
    let api = files
        .iter()
        .find(|f| f.filename == "default.rs")
        .unwrap()
        .content
        .as_str();
    assert!(!api.contains("create_record_msgpack"));

    // Explicit `formats = ["json"]` behaves identically.
    let explicit_json = generate_from_toml(&ir, "[http]\nformats = [\"json\"]\n").unwrap();
    assert!(
        !explicit_json
            .iter()
            .any(|f| f.filename == "src/messagepack.rs")
    );
}

#[test]
fn http_formats_messagepack_only_and_orthogonal_combinations() {
    // 1. MessagePack-only HTTP: uses MessagePack directly on primary method with no `_msgpack` sibling.
    let mp_spec = r#"
openapi: 3.1.0
info:
  title: MsgPack Only HTTP
  version: 1.0.0
paths:
  /records:
    post:
      operationId: create_record
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/Item'
          application/msgpack:
            schema:
              $ref: '#/components/schemas/Item'
      responses:
        '200':
          description: OK
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Item'
            application/msgpack:
              schema:
                $ref: '#/components/schemas/Item'
components:
  schemas:
    Item:
      type: object
      required: [id]
      properties:
        id:
          type: integer
"#;
    let mp_ir = lower(parse_content_yaml(mp_spec).unwrap()).unwrap();
    let files = generate_from_toml(&mp_ir, "[http]\nformats = [\"messagepack\"]\n").unwrap();
    let api = files
        .iter()
        .find(|f| f.filename == "default.rs")
        .unwrap()
        .content
        .as_str();
    assert!(api.contains("pub async fn create_record("), "{api}");
    assert!(!api.contains("create_record_msgpack"), "{api}");
    assert!(!api.contains("with_response_format"), "{api}");
    assert!(
        api.contains(r#""Content-Type", "application/msgpack""#),
        "{api}"
    );
    assert!(
        api.contains(r#"header_str("Accept", "application/msgpack")"#),
        "{api}"
    );
    assert!(!api.contains("application/json"), "{api}");

    // 2. HTTP disabled + WebSocket-only (MessagePack) omits apis/, serde_json, and serde-xml-rs.
    let ws_mp_only = generate_from_toml(
        &mp_ir,
        r#"
        [http]
        enabled = false

        [websocket.channels.items]
        path = "/ws/items"
        sends = "Item"
        receives = "Item"
        formats = ["messagepack"]
        subprotocols = { messagepack = "items.v1.mp" }
        "#,
    )
    .unwrap();
    assert!(!ws_mp_only.iter().any(|f| f.filename == "default.rs"));
    let manifest: toml::Table = ws_mp_only
        .iter()
        .find(|f| f.filename == "Cargo.toml")
        .unwrap()
        .content
        .parse()
        .unwrap();
    let deps = manifest["dependencies"].as_table().unwrap();
    assert!(deps.contains_key("aioduct"));
    assert!(deps.contains_key("rmp"));
    assert!(deps.contains_key("tokio-tungstenite"));
    assert!(!deps.contains_key("serde_json"));
    assert!(!deps.contains_key("serde-xml-rs"));
    assert!(!deps.contains_key("serde_repr"));

    // 3. HTTP disabled + JSON-only WebSocket (omitted `formats` -> default JSON) omits rmp & messagepack.rs.
    let ws_json_only = generate_from_toml(
        &mp_ir,
        r#"
        [http]
        enabled = false

        [websocket.channels.items]
        path = "/ws/items"
        sends = "Item"
        receives = "Item"
        subprotocols = { json = "items.v1.json" }
        "#,
    )
    .unwrap();
    let manifest: toml::Table = ws_json_only
        .iter()
        .find(|f| f.filename == "Cargo.toml")
        .unwrap()
        .content
        .parse()
        .unwrap();
    let deps = manifest["dependencies"].as_table().unwrap();
    assert!(deps.contains_key("aioduct"));
    assert!(deps.contains_key("serde_json"));
    assert!(deps.contains_key("tokio-tungstenite"));
    assert!(!deps.contains_key("rmp"));
    assert!(!deps.contains_key("serde-xml-rs"));
    assert!(
        !ws_json_only
            .iter()
            .any(|f| f.filename == "src/messagepack.rs")
    );

    // 4. HTTP disabled + no WS + no standalone codecs -> pure models crate.
    let models_only = generate_from_toml(&mp_ir, "[http]\nenabled = false\n").unwrap();
    let manifest: toml::Table = models_only
        .iter()
        .find(|f| f.filename == "Cargo.toml")
        .unwrap()
        .content
        .parse()
        .unwrap();
    let deps = manifest["dependencies"].as_table().unwrap();
    assert!(deps.contains_key("serde"));
    assert!(!deps.contains_key("aioduct"));
    assert!(!deps.contains_key("rmp"));
    assert!(!deps.contains_key("tokio-tungstenite"));
    let lib = models_only
        .iter()
        .find(|f| f.filename == "src/lib.rs")
        .unwrap()
        .content
        .as_str();
    assert!(lib.contains("pub mod models;"), "{lib}");
    assert!(!lib.contains("pub mod apis;"), "{lib}");
    assert!(!lib.contains("pub mod runtime;"), "{lib}");
    assert!(!lib.contains("pub mod messagepack;"), "{lib}");
    assert!(!lib.contains("pub mod websocket;"), "{lib}");
    let error = &models_only
        .iter()
        .find(|f| f.filename == "src/error.rs")
        .unwrap()
        .content;
    assert!(
        !error.contains(" as Error;"),
        "unused internal alias: {error}"
    );
    assert!(!error.contains("NoTransport"), "{error}");
    assert!(error.contains("impl std::error::Error for "), "{error}");
}

#[test]
fn newtype_aliases_under_utoipa_and_extra_derives_unwrap_and_wrap_inner_values() {
    let ir = lower(
        parse_content_yaml(include_str!("../fixtures/valid/messagepack-exports.yaml")).unwrap(),
    )
    .unwrap();
    let files = generate_from_toml(
        &ir,
        r#"
        [http]
        enabled = false

        [messagepack]
        enabled = true

        [rust-aioduct.utoipa]
        enabled = true
        dependency = '"6"'

        [rust-aioduct.extra_derives.structs]
        derives = ["PartialEq"]
        "#,
    )
    .unwrap();
    let count_model = files
        .iter()
        .find(|f| f.filename == "count.rs")
        .unwrap()
        .content
        .as_str();
    assert!(
        count_model.contains("pub struct Count(pub i64);"),
        "{count_model}"
    );
    let mp = files
        .iter()
        .find(|f| f.filename == "src/messagepack.rs")
        .unwrap()
        .content
        .as_str();
    assert!(
        mp.contains("writer.write_integer(&value.0)"),
        "newtype encode must borrow inner field:\n{mp}"
    );
    assert!(
        mp.contains(".map(crate::models::Count)"),
        "newtype decode must wrap inner value:\n{mp}"
    );
    assert!(
        mp.contains("writer.write_binary(&value.0)"),
        "newtype binary alias must borrow inner field:\n{mp}"
    );
    assert!(
        mp.contains(".map(crate::models::PayloadBytes)"),
        "newtype binary alias decode must wrap inner value:\n{mp}"
    );
}

#[test]
fn workspace_deps_modes_emit_expected_messagepack_and_websocket_manifests() {
    let ir =
        lower(parse_content_yaml(include_str!("../fixtures/valid/http-messagepack.yaml")).unwrap())
            .unwrap();

    for (mode, expect_rmp, expect_ws, expect_futures) in [
        (
            "full",
            "rmp.workspace = true",
            "tokio-tungstenite.workspace = true",
            "futures-util.workspace = true",
        ),
        (
            "workspace_version",
            "rmp.workspace = true",
            r#"tokio-tungstenite = { workspace = true, features = ["handshake"] }"#,
            r#"futures-util = { workspace = true, features = ["sink"] }"#,
        ),
        (
            "explicit",
            r#"rmp = "0.8""#,
            r#"tokio-tungstenite = { version = "0.29", default-features = false, features = ["handshake"] }"#,
            r#"futures-util = { version = "0.3", default-features = false, features = ["sink"] }"#,
        ),
    ] {
        let files = generate_from_toml(
            &ir,
            &format!(
                r#"
                [http]
                formats = ["json", "messagepack"]

                [websocket.channels.records]
                path = "/ws/records"
                sends = "Record"
                formats = ["messagepack"]
                subprotocols = {{ messagepack = "records.v1" }}

                [rust-aioduct]
                workspace_mode = true
                workspace_deps = "{mode}"
                "#
            ),
        )
        .unwrap();
        let manifest = files
            .iter()
            .find(|f| f.filename == "Cargo.toml")
            .unwrap()
            .content
            .as_str();
        assert!(manifest.contains("version.workspace = true"), "{manifest}");
        assert!(manifest.contains("[lints]\nworkspace = true"), "{manifest}");
        assert!(manifest.contains(expect_rmp), "{mode}:\n{manifest}");
        assert!(manifest.contains(expect_ws), "{mode}:\n{manifest}");
        assert!(manifest.contains(expect_futures), "{mode}:\n{manifest}");
    }
}

#[test]
fn msgpack_sibling_method_avoids_colliding_with_existing_operation_id() {
    let spec = r#"
openapi: 3.1.0
info:
  title: Method Collision Fixture
  version: 1.0.0
paths:
  /items:
    post:
      operationId: create_item
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/Item'
          application/msgpack:
            schema:
              $ref: '#/components/schemas/Item'
      responses:
        '200':
          description: OK
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Item'
  /items-binary:
    post:
      operationId: create_item_msgpack
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/Item'
      responses:
        '200':
          description: OK
components:
  schemas:
    Item:
      type: object
      required: [id]
      properties:
        id:
          type: integer
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    let files = generate_from_toml(&ir, "[http]\nformats = [\"json\", \"messagepack\"]\n").unwrap();
    let api = files
        .iter()
        .find(|f| f.filename == "default.rs")
        .unwrap()
        .content
        .as_str();
    assert_eq!(api.matches("pub async fn create_item(").count(), 1, "{api}");
    assert_eq!(
        api.matches("pub async fn create_item_msgpack(").count(),
        1,
        "{api}"
    );
    assert_eq!(
        api.matches("pub async fn create_item_msgpack_2(").count(),
        1,
        "{api}"
    );
}

#[test]
fn keyword_and_colliding_fields_match_between_models_and_messagepack() {
    let spec = r#"
openapi: 3.1.0
info:
  title: Keyword Fields Fixture
  version: 1.0.0
paths: {}
components:
  schemas:
    Tricky:
      type: object
      required: [box, self, self_, '42', a-b, a_b]
      properties:
        box:
          type: integer
        self:
          type: string
        self_:
          type: string
        '42':
          type: boolean
        a-b:
          type: integer
        a_b:
          type: integer
    CaseAlpha:
      type: object
      required: [kind, kind_, type]
      properties:
        kind:
          type: string
        kind_:
          type: string
        type:
          type: integer
    TrickyChoice:
      oneOf:
        - $ref: '#/components/schemas/CaseAlpha'
      discriminator:
        propertyName: kind
        mapping:
          alpha: '#/components/schemas/CaseAlpha'
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    let files = generate_from_toml(&ir, STANDALONE_MESSAGEPACK).unwrap();
    let mp = files
        .iter()
        .find(|f| f.filename == "src/messagepack.rs")
        .unwrap()
        .content
        .as_str();
    for expected in [
        "&value.r#box",
        "&value.self_",
        "&value.self_2",
        "&value.field_42",
        "&value.a_b",
        "&value.a_b_2",
        "kind_2: field_0",
        "r#type: field_1",
        "kind_2: decoded_0",
        "r#type: decoded_1",
    ] {
        assert!(mp.contains(expected), "missing {expected} in:\n{mp}");
    }
}

#[test]
fn websocket_only_spec_and_send_only_channel_emit_cleanly() {
    let ir = lower(
        parse_content_yaml(include_str!("../fixtures/valid/messagepack-exports.yaml")).unwrap(),
    )
    .unwrap();
    let files = generate_from_toml(
        &ir,
        r#"
        [websocket.channels.ingest]
        path = "/ws/ingest"
        sends = "Packet"
        formats = ["messagepack"]
        subprotocols = { messagepack = "ingest.v1.mp" }
        "#,
    )
    .unwrap();
    let ws = files
        .iter()
        .find(|f| f.filename == "src/websocket.rs")
        .unwrap()
        .content
        .as_str();
    assert!(ws.contains("pub struct IngestChannel"), "{ws}");
    assert!(ws.contains("pub async fn send("), "{ws}");
    assert!(!ws.contains("pub async fn receive("), "{ws}");
    let runtime_error = files
        .iter()
        .find(|f| f.filename == "src/error.rs")
        .unwrap()
        .content
        .as_str();
    // Only HTTP operations with MessagePack responses need content-type errors.
    assert!(runtime_error.contains("WebSocket("));
    assert!(runtime_error.contains("IntegerOutOfRange,"));
    assert!(!runtime_error.contains("UnexpectedContentType"));
}

#[test]
fn mixed_http_request_schemas_optional_body_and_vendor_media_types() {
    let spec = r#"
openapi: 3.1.0
info:
  title: Mixed HTTP Matrix
  version: 1.0.0
paths:
  /convert:
    post:
      operationId: convert_payload
      parameters:
        - name: Accept
          in: header
          required: false
          schema:
            type: string
      requestBody:
        required: false
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/JsonInput'
          application/vnd.example+msgpack; version=1:
            schema:
              $ref: '#/components/schemas/BinaryInput'
      responses:
        '2XX':
          description: Converted
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/BinaryInput'
            application/vnd.msgpack:
              schema:
                $ref: '#/components/schemas/BinaryInput'
        default:
          description: Error
          content:
            application/x-msgpack:
              schema:
                $ref: '#/components/schemas/BinaryInput'
components:
  schemas:
    JsonInput:
      type: object
      required: [text]
      properties:
        text:
          type: string
    BinaryInput:
      type: object
      required: [data]
      properties:
        data:
          type: string
          format: binary
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    let files = generate_from_toml(&ir, "[http]\nformats = [\"json\", \"messagepack\"]\n").unwrap();
    let api = files
        .iter()
        .find(|f| f.filename == "default.rs")
        .unwrap()
        .content
        .as_str();
    // Default JSON method binds JsonInput; sibling binds BinaryInput.
    assert!(
        api.contains("body: Option<&crate::models::JsonInput>"),
        "{api}"
    );
    assert!(
        api.contains("pub async fn convert_payload_msgpack("),
        "{api}"
    );
    assert!(
        api.contains("body: Option<&crate::models::BinaryInput>"),
        "{api}"
    );
    assert!(
        api.contains(r#""Content-Type", "application/vnd.example+msgpack; version=1""#),
        "{api}"
    );
    assert!(api.contains(r#"Some("application/vnd.msgpack")"#), "{api}");
    assert!(api.contains(r#"Some("application/x-msgpack")"#), "{api}");
    // Success Accept does NOT advertise error-only application/x-msgpack,
    // supports decoupled ResponseFormat selection, and runs BEFORE explicit Accept header params.
    assert!(
        api.contains(r#""application/json, application/vnd.msgpack""#),
        "{api}"
    );
    assert!(
        api.contains(r#""application/vnd.msgpack, application/json""#),
        "{api}"
    );
    assert!(
        !api.contains(r#"application/vnd.msgpack, application/x-msgpack"#),
        "error-only media type must not leak into Accept:\n{api}"
    );
    // 2XX skips bodyless 204/205 and default skips bodyless 304.
    assert!(api.contains("204 | 205 => {}"), "{api}");
    assert!(
        api.contains("304 => Ok(crate::error::ErrorBody::Unexpected"),
        "{api}"
    );
    let accept_default = api.find(r#"header_str("Accept", __nexus_accept)"#).unwrap();
    let accept_param = api.find(r#"if let Some(v) = &accept"#).unwrap();
    assert_eq!(api.matches("if accept.is_none() {").count(), 2, "{api}");
    assert!(accept_default < accept_param, "{api}");
}

#[test]
fn rejects_incompatible_sibling_response_media_types_and_empty_tagged_unions() {
    let mixed_status = r#"
openapi: 3.1.0
info:
  title: Mixed Status
  version: 1.0.0
paths:
  /item:
    get:
      responses:
        '200':
          description: OK
          content:
            application/octet-stream:
              schema:
                type: string
                format: binary
            application/msgpack:
              schema:
                $ref: '#/components/schemas/Item'
components:
  schemas:
    Item:
      type: object
      required: [id]
      properties:
        id:
          type: integer
"#;
    let ir = lower(parse_content_yaml(mixed_status).unwrap()).unwrap();
    let err = generate_from_toml(&ir, "[http]\nformats = [\"json\", \"messagepack\"]\n")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("application/octet-stream") && err.contains("200"),
        "{err}"
    );

    let empty_tagged = r#"
openapi: 3.1.0
info:
  title: Empty Tagged
  version: 1.0.0
paths: {}
components:
  schemas:
    EmptyUnion:
      oneOf: []
      discriminator:
        propertyName: kind
        mapping: {}
"#;
    let ir = lower(parse_content_yaml(empty_tagged).unwrap()).unwrap();
    let err = generate_from_toml(&ir, STANDALONE_MESSAGEPACK)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("EmptyUnion") && err.contains("outside the current MessagePack profile"),
        "{err}"
    );

    let inline_const = r#"
openapi: 3.1.0
info:
  title: Inline Const
  version: 1.0.0
paths: {}
components:
  schemas:
    Fixed:
      type: object
      required: [version]
      properties:
        version:
          type: integer
          enum: [1, 2]
"#;
    let ir = lower(parse_content_yaml(inline_const).unwrap()).unwrap();
    let err = generate_from_toml(&ir, STANDALONE_MESSAGEPACK)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("Fixed: version:") && err.contains("outside the current MessagePack profile"),
        "{err}"
    );
}

#[test]
fn rejects_invalid_websocket_channel_names_subprotocols_and_non_tokio_runtime() {
    let ir = lower(
        parse_content_yaml(include_str!("../fixtures/valid/messagepack-exports.yaml")).unwrap(),
    )
    .unwrap();

    for (label, cfg_toml, needle) in [
        (
            "digit-leading channel name",
            r#"
            [websocket.channels."2fa"]
            path = "/ws/2fa"
            sends = "Packet"
            formats = ["messagepack"]
            subprotocols = { messagepack = "v1" }
            "#,
            "ASCII identifier",
        ),
        (
            "non-ASCII alphanumeric channel name",
            r#"
            [websocket.channels."v²"]
            path = "/ws/v2"
            sends = "Packet"
            formats = ["messagepack"]
            subprotocols = { messagepack = "v1" }
            "#,
            "ASCII identifier",
        ),
        (
            "empty subprotocol",
            r#"
            [websocket.channels.events]
            path = "/ws/events"
            sends = "Packet"
            formats = ["messagepack"]
            subprotocols = { messagepack = "" }
            "#,
            "HTTP token",
        ),
        (
            "comma-separated subprotocol",
            r#"
            [websocket.channels.events]
            path = "/ws/events"
            sends = "Packet"
            formats = ["messagepack"]
            subprotocols = { messagepack = "v1, v2" }
            "#,
            "HTTP token",
        ),
        (
            "smol runtime with websocket",
            r#"
            [websocket.channels.events]
            path = "/ws/events"
            sends = "Packet"
            formats = ["messagepack"]
            subprotocols = { messagepack = "v1" }

            [rust-aioduct.aioduct]
            runtime = "smol"
            "#,
            "tokio",
        ),
    ] {
        let err = generate_from_toml(&ir, cfg_toml).unwrap_err().to_string();
        assert!(err.contains(needle), "{label}: {err}");
    }
}

#[test]
fn retains_discriminator_ref_under_standalone_utoipa_and_supports_tagged_optional_nullable() {
    let spec = r#"
openapi: 3.1.0
info:
  title: Tagged Presence And Alias
  version: 1.0.0
paths: {}
components:
  schemas:
    KindTag:
      type: string
      enum: [first]
    MaybeText:
      type: [string, 'null']
    MaybeTextAlias:
      $ref: '#/components/schemas/MaybeText'
    Item1:
      type: object
      required: [val]
      properties:
        val:
          type: integer
    item_1:
      $ref: '#/components/schemas/Item1'
    CaseOne:
      type: object
      required: [kind, required_note, nested]
      properties:
        kind:
          $ref: '#/components/schemas/KindTag'
        note:
          type: [string, 'null']
        alias_note:
          $ref: '#/components/schemas/MaybeTextAlias'
        required_note:
          $ref: '#/components/schemas/MaybeText'
        nested:
          type: array
          items:
            $ref: '#/components/schemas/MaybeText'
        item:
          $ref: '#/components/schemas/item_1'
    TaggedChoice:
      oneOf:
        - $ref: '#/components/schemas/CaseOne'
      discriminator:
        propertyName: kind
        mapping:
          first: '#/components/schemas/CaseOne'
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    let files = generate_from_toml(
        &ir,
        r#"
        [http]
        enabled = false

        [messagepack]
        enabled = true

        [rust-aioduct.utoipa]
        enabled = true
        "#,
    )
    .unwrap();
    // Discriminator $ref model must be retained for standalone CaseOne under utoipa.
    assert!(files.iter().any(|f| f.filename == "kind_tag.rs"));
    // Tagged union variant preserves absence-vs-null for both direct nullable and nullable alias.
    let tagged_model = files
        .iter()
        .find(|f| f.filename == "tagged_choice.rs")
        .unwrap()
        .content
        .as_str();
    for expected in [
        "note: crate::runtime::OptionalNullable<String>",
        "alias_note: crate::runtime::OptionalNullable<String>",
        "required_note: super::MaybeText",
        "nested: Vec<super::MaybeText>",
    ] {
        assert!(
            tagged_model
                .lines()
                .any(|line| line.trim_start().starts_with(expected)),
            "missing {expected}: {tagged_model}"
        );
    }
    assert!(
        tagged_model.contains("impl<'de> serde::Deserialize<'de> for TaggedChoice"),
        "{tagged_model}"
    );
    // Suppressed case-only named alias (`item_1 -> Item1`) stays qualified with `crate::models::`.
    let mp = files
        .iter()
        .find(|f| f.filename == "src/messagepack.rs")
        .unwrap()
        .content
        .as_str();
    assert!(mp.contains("value: &crate::models::Item1"), "{mp}");
    // Both the standalone case and its inlined union variant have two optional
    // nullable fields. Required and nested aliases still use the named adapter.
    for schema in ["case_one", "tagged_choice"] {
        let adapters = mp
            .split_once(&format!("pub fn encode_{schema}("))
            .unwrap()
            .1
            .split("pub fn encode_")
            .next()
            .unwrap();
        assert_eq!(
            adapters.matches("write_optional_nullable_field(").count(),
            2,
            "{schema}: {adapters}"
        );
        assert_eq!(
            adapters.matches("read_optional_nullable(").count(),
            2,
            "{schema}: {adapters}"
        );
        assert!(
            adapters.contains("reader.read_array(decode_maybe_text_from)"),
            "{schema}: {adapters}"
        );
        assert!(
            adapters.contains("decode_maybe_text_from(reader)"),
            "{schema}: {adapters}"
        );
    }
}

#[test]
fn validates_json_only_statuses_and_preserves_success_accept_on_mixed_operations() {
    let spec = r#"
openapi: 3.1.0
info:
  title: Mixed Status Negotiation
  version: 1.0.0
paths:
  /probe:
    get:
      operationId: get_probe
      responses:
        '200':
          description: OK
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Status'
        '400':
          description: Error
          content:
            application/msgpack:
              schema:
                $ref: '#/components/schemas/Status'
    head:
      operationId: head_probe
      responses:
        '200':
          description: OK
          content:
            application/msgpack:
              schema:
                $ref: '#/components/schemas/Status'
components:
  schemas:
    Status:
      type: object
      required: [ok]
      properties:
        ok:
          type: boolean
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    let files = generate_from_toml(&ir, "[http]\nformats = [\"json\", \"messagepack\"]\n").unwrap();
    let api = files
        .iter()
        .find(|f| f.filename == "default.rs")
        .unwrap()
        .content
        .as_str();
    // GET /probe sends Accept: application/json (from 200), NOT application/msgpack (from 400).
    assert!(
        api.contains(r#"header_str("Accept", "application/json")"#),
        "{api}"
    );
    // JSON-only 200 status on a MessagePack operation still validates Content-Type.
    assert!(
        api.contains(r#"Some("application/json") | None => serde_json::from_slice"#),
        "{api}"
    );
    // HEAD /probe skips decoding response body bytes.
    let head_fn = api.split("pub async fn head_probe").nth(1).unwrap();
    assert!(!head_fn.contains("decode_status_from"), "{head_fn}");
}

#[test]
fn response_format_scoping_and_json_first_accept_ordering() {
    let spec = r#"
openapi: 3.1.0
info:
  title: Scoped Response Format
  version: 1.0.0
paths:
  /mixed:
    get:
      tags: [mixed]
      operationId: get_mixed
      responses:
        '200':
          description: OK
          content:
            application/msgpack:
              schema:
                $ref: '#/components/schemas/Item'
            application/json:
              schema:
                $ref: '#/components/schemas/Item'
  /plain:
    get:
      tags: [plain]
      operationId: get_plain
      responses:
        '200':
          description: OK
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Item'
components:
  schemas:
    Item:
      type: object
      required: [id]
      properties:
        id:
          type: integer
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    let files = generate_from_toml(&ir, "[http]\nformats = [\"json\", \"messagepack\"]\n").unwrap();
    let file = |name| {
        files
            .iter()
            .find(|f| f.filename == name)
            .unwrap_or_else(|| panic!("missing {name}"))
            .content
            .as_str()
    };
    let mixed = file("mixed.rs");
    assert!(
        mixed.contains(
            r#"crate::messagepack::ResponseFormat::Json => "application/json, application/msgpack""#
        ),
        "{mixed}"
    );
    assert!(
        mixed.contains(
            r#"crate::messagepack::ResponseFormat::MessagePack => "application/msgpack, application/json""#
        ),
        "{mixed}"
    );
    assert!(
        mixed.contains("pub fn with_response_format(mut self, format: crate::messagepack::ResponseFormat) -> Self"),
        "{mixed}"
    );
    let plain = file("plain.rs");
    assert!(!plain.contains("response_format"), "{plain}");
    assert!(!plain.contains("with_response_format"), "{plain}");
    assert!(
        file("src/messagepack.rs").contains("pub use crate::messagepack_runtime::ResponseFormat;"),
        "{}",
        file("src/messagepack.rs")
    );

    // Disjoint 200 (json) + 201 (msgpack) must NOT expose ResponseFormat anywhere.
    let disjoint = r#"
openapi: 3.1.0
info:
  title: Disjoint Formats
  version: 1.0.0
paths:
  /disjoint:
    post:
      operationId: create_disjoint
      responses:
        '200':
          description: Existing
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Item'
        '201':
          description: Created
          content:
            application/msgpack:
              schema:
                $ref: '#/components/schemas/Item'
components:
  schemas:
    Item:
      type: object
      required: [id]
      properties:
        id:
          type: integer
"#;
    let ir = lower(parse_content_yaml(disjoint).unwrap()).unwrap();
    let files = generate_from_toml(&ir, "[http]\nformats = [\"json\", \"messagepack\"]\n").unwrap();
    let api = files
        .iter()
        .find(|f| f.filename == "default.rs")
        .unwrap()
        .content
        .as_str();
    let mp = files
        .iter()
        .find(|f| f.filename == "src/messagepack.rs")
        .unwrap()
        .content
        .as_str();
    assert!(!api.contains("with_response_format"), "{api}");
    assert!(!api.contains("response_format"), "{api}");
    assert!(!mp.contains("ResponseFormat"), "{mp}");
}

#[test]
fn standalone_messagepack_rejects_untyped_discriminator_and_omits_unused_serde_repr() {
    let no_int_enum = r#"
openapi: 3.1.0
info:
  title: Simple MessagePack
  version: 1.0.0
paths: {}
components:
  schemas:
    KindTag:
      type: string
      enum: [first]
    CaseOne:
      type: object
      required: [kind, label]
      properties:
        kind:
          $ref: '#/components/schemas/KindTag'
        label:
          type: string
    Tagged:
      oneOf:
        - $ref: '#/components/schemas/CaseOne'
      discriminator:
        propertyName: kind
        mapping:
          first: '#/components/schemas/CaseOne'
"#;
    let ir = lower(parse_content_yaml(no_int_enum).unwrap()).unwrap();
    let files = generate_from_toml(&ir, STANDALONE_MESSAGEPACK).unwrap();
    let manifest: toml::Table = files
        .iter()
        .find(|f| f.filename == "Cargo.toml")
        .unwrap()
        .content
        .parse()
        .unwrap();
    let deps = manifest["dependencies"].as_table().unwrap();
    assert!(
        !deps.contains_key("serde_repr"),
        "standalone MessagePack without integer enums should omit serde_repr: {deps:?}"
    );
    assert!(files.iter().any(|f| f.filename == "kind_tag.rs"));
    let transport_only = generate_from_toml(
        &ir,
        r#"
        [http]
        enabled = false

        [websocket.channels.events]
        path = "/ws"
        sends = "Tagged"
        formats = ["messagepack"]
        subprotocols = { messagepack = "events.v1" }
    "#,
    )
    .unwrap();
    assert!(
        !transport_only.iter().any(|f| f.filename == "kind_tag.rs"),
        "a transport-only union has no use for the standalone discriminator model"
    );

    let untyped_disc = r#"
openapi: 3.1.0
info:
  title: Untyped Discriminator
  version: 1.0.0
paths: {}
components:
  schemas:
    CaseOne:
      type: object
      required: [kind]
      properties:
        kind: {}
    Tagged:
      oneOf:
        - $ref: '#/components/schemas/CaseOne'
      discriminator:
        propertyName: kind
        mapping:
          first: '#/components/schemas/CaseOne'
"#;
    let ir = lower(parse_content_yaml(untyped_disc).unwrap()).unwrap();
    let err = generate_from_toml(&ir, STANDALONE_MESSAGEPACK)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("discriminator") && err.contains("kind"),
        "{err}"
    );

    let int_disc = r#"
openapi: 3.1.0
info:
  title: Int Discriminator
  version: 1.0.0
paths: {}
components:
  schemas:
    CaseOne:
      type: object
      required: [kind]
      properties:
        kind:
          type: integer
    Tagged:
      oneOf:
        - $ref: '#/components/schemas/CaseOne'
      discriminator:
        propertyName: kind
        mapping:
          '1': '#/components/schemas/CaseOne'
"#;
    let mut ir = lower(parse_content_yaml(int_disc).unwrap()).unwrap();
    let files = generate_from_toml(&ir, STANDALONE_MESSAGEPACK).unwrap();
    let mp = &files
        .iter()
        .find(|f| f.filename == "src/messagepack.rs")
        .unwrap()
        .content;
    assert!(mp.contains("pub fn encode_case_one("));
    assert!(!mp.contains("pub fn encode_tagged("));
    // When only the union is a component, the case remains available for validation.
    ir.schemas["CaseOne"].is_component = false;
    let err = generate_from_toml(&ir, STANDALONE_MESSAGEPACK)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("discriminator") && err.contains("kind"),
        "{err}"
    );
}

#[test]
fn messagepack_only_selects_enabled_payload_types_for_success_and_error() {
    let spec = r#"
openapi: 3.1.0
info: {title: Distinct representations, version: 1.0.0}
paths:
  /records:
    get:
      operationId: list_records
      responses:
        '200':
          description: OK
          content:
            application/json: {schema: {type: string}}
            application/msgpack: {schema: {$ref: '#/components/schemas/Record'}}
        '400':
          description: Bad Request
          content:
            application/json: {schema: {type: boolean}}
            application/problem+msgpack: {schema: {$ref: '#/components/schemas/Issue'}}
components:
  schemas:
    Record: {type: object, properties: {id: {type: integer}}}
    Issue: {type: object, properties: {reason: {type: string}}}
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    for backend in [
        GeneratorType::RustAioduct,
        GeneratorType::RustReqwest,
        GeneratorType::RustUreq,
    ] {
        let files =
            generate_for_backend(backend, &ir, "[http]\nformats = [\"messagepack\"]").unwrap();
        let api = &files
            .iter()
            .find(|f| f.filename == "default.rs")
            .unwrap()
            .content;
        for expected in [
            "pub data: Option<crate::models::Record>",
            "crate::error::ErrorBody::ListRecordsBadRequest",
            "crate::messagepack::decode_record_from",
            "crate::messagepack::decode_issue_from",
        ] {
            assert!(
                api.contains(expected),
                "{backend}: missing {expected}\n{api}"
            );
        }
        let error = &files
            .iter()
            .find(|f| f.filename == "src/error.rs")
            .unwrap()
            .content;
        assert!(
            error.contains("ListRecordsBadRequest(crate::models::Issue)"),
            "{backend}: {error}"
        );
        for disabled in [
            "serde_json::Error",
            "serde_xml_rs::Error",
            "UnsupportedMultipart",
        ] {
            assert!(!error.contains(disabled), "{backend}: {error}");
        }
        assert!(!api.contains("application/json"), "{backend}: {api}");
    }
}

#[test]
fn exact_bodyless_statuses_ignore_content_and_preempt_range_decoders() {
    let spec = r#"
openapi: 3.1.0
info: {title: Bodyless responses, version: 1.0.0}
paths:
  /records:
    get:
      operationId: list_records
      responses:
        '204':
          description: No content
          content:
            application/msgpack: {schema: {type: string}}
        '205':
          description: Reset content
          content:
            application/json: {schema: {type: boolean}}
        '304':
          description: Not modified
          content:
            application/msgpack: {schema: {type: integer}}
        '2XX':
          description: Success
          content:
            application/msgpack: {schema: {type: integer}}
        default:
          description: Error
          content:
            application/msgpack: {schema: {type: string}}
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    for backend in [
        GeneratorType::RustAioduct,
        GeneratorType::RustReqwest,
        GeneratorType::RustUreq,
    ] {
        for formats in [r#"["messagepack"]"#, r#"["json", "messagepack"]"#] {
            let files = generate_for_backend(backend, &ir, &format!("[http]\nformats = {formats}"))
                .unwrap();
            let api = &files
                .iter()
                .find(|f| f.filename == "default.rs")
                .unwrap()
                .content;
            assert!(!api.contains("pub no_content:"), "{backend}: {api}");
            assert!(!api.contains("pub status_205:"), "{backend}: {api}");
            assert!(
                api.find("204 | 205 => {}").unwrap() < api.find("200..=299 =>").unwrap(),
                "{backend}: {api}"
            );
            let not_modified = api
                .split_once("304 =>")
                .unwrap()
                .1
                .split_once("_ =>")
                .unwrap()
                .0;
            assert!(
                not_modified.contains("Ok::<(), Error>(())"),
                "{backend}: {api}"
            );
            assert_eq!(
                api.matches("crate::messagepack_runtime::decode(").count(),
                2,
                "{backend}: {api}"
            );
        }
    }
}

#[test]
fn bodyless_errors_preserve_exact_statuses_across_http_formats() {
    let spec = r#"
openapi: 3.1.0
info: {title: Bodyless errors, version: 1.0.0}
paths:
  /items:
    head:
      operationId: probe
      responses:
        '200':
          description: Metadata for a GET representation
          content:
            application/json: {schema: {type: string}}
            application/msgpack: {schema: {type: string}}
        '4XX': {description: Other client errors}
        '404':
          description: Missing
          content:
            application/json: {schema: {type: string}}
            application/msgpack: {schema: {type: string}}
        default: {description: Other errors}
    get:
      operationId: fetch
      responses:
        '304':
          description: Not modified
          content:
            application/json: {schema: {type: integer}}
            application/msgpack: {schema: {type: integer}}
        default:
          description: Other errors
          content:
            application/json: {schema: {type: string}}
            application/msgpack: {schema: {type: string}}
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    for backend in [
        GeneratorType::RustAioduct,
        GeneratorType::RustReqwest,
        GeneratorType::RustUreq,
    ] {
        for formats in [
            r#"["json"]"#,
            r#"["messagepack"]"#,
            r#"["json", "messagepack"]"#,
        ] {
            let files = generate_for_backend(backend, &ir, &format!("[http]\nformats = {formats}"))
                .unwrap();
            let source = |name: &str| {
                files
                    .iter()
                    .find(|f| f.filename == name)
                    .unwrap()
                    .content
                    .as_str()
            };
            let api = source("default.rs");
            let error = source("src/error.rs");
            assert!(
                api.contains("let result = ProbeResponse"),
                "{backend} {formats}: {api}"
            );
            assert!(
                !api.contains("result.data = Some("),
                "{backend} {formats}: {api}"
            );
            for (status, variant) in [("404", "ProbeNotFound"), ("304", "FetchStatus304")] {
                assert!(
                    error.contains(&format!("{variant}(())")),
                    "{backend} {formats}: {error}"
                );
                let arm = format!(
                    "{status} => Ok::<(), Error>(()).map(crate::error::ErrorBody::{variant})"
                );
                assert!(api.contains(&arm), "{backend} {formats}: {api}");
            }
            assert!(api.find("404 =>").unwrap() < api.find("400..=499 =>").unwrap());
            assert!(
                error.contains("FetchDefault(String)"),
                "{backend} {formats}: {error}"
            );
        }
    }
}

#[test]
fn bodyless_only_http_keeps_the_format_policy_without_codec_dependencies() {
    let spec = r#"
openapi: 3.1.0
info: {title: Bodyless only, version: 1.0.0}
paths:
  /records:
    head:
      operationId: probe
      responses:
        '200':
          description: Metadata
          content:
            application/json: {schema: {type: string}}
    get:
      operationId: list_records
      responses:
        '204':
          description: No content
          content:
            application/json: {schema: {type: string}}
        '304':
          description: Not modified
          content:
            application/msgpack: {schema: {type: integer}}
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    for backend in [
        GeneratorType::RustAioduct,
        GeneratorType::RustReqwest,
        GeneratorType::RustUreq,
    ] {
        let files =
            generate_for_backend(backend, &ir, "[http]\nformats = [\"messagepack\"]").unwrap();
        let manifest: toml::Table = files
            .iter()
            .find(|file| file.filename == "Cargo.toml")
            .unwrap()
            .content
            .parse()
            .unwrap();
        assert!(manifest["dependencies"].get("rmp").is_none(), "{backend}");
        assert!(
            !files
                .iter()
                .any(|file| file.filename == "src/messagepack_runtime.rs"),
            "{backend}"
        );
        let api = &files
            .iter()
            .find(|f| f.filename == "default.rs")
            .unwrap()
            .content;
        assert!(!api.contains("pub no_content:"), "{backend}: {api}");
        assert!(!api.contains("serde_json::from_slice"), "{backend}: {api}");
        assert!(!api.contains("crate::messagepack"), "{backend}: {api}");
        assert!(api.contains("Ok::<(), Error>(())"), "{backend}: {api}");
    }
}

#[test]
fn bodyless_policy_does_not_require_a_messagepack_codec_root() {
    let spec = r#"
openapi: 3.1.0
info: {title: Metadata, version: 1.0.0}
paths:
  /items:
    get:
      operationId: get_items
      responses:
        '204':
          description: No content
          content:
            application/msgpack: {schema: {type: integer}}
        '2XX':
          description: Success
          content:
            application/json: {schema: {type: integer}}
    head:
      operationId: head_items
      responses:
        '200':
          description: Metadata
          content:
            application/json: {schema: {type: integer}}
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    for backend in [
        GeneratorType::RustAioduct,
        GeneratorType::RustReqwest,
        GeneratorType::RustUreq,
    ] {
        let files = generate_for_backend(
            backend,
            &ir,
            "[http]\nformats = [\"json\", \"messagepack\"]",
        )
        .unwrap();
        let api = &files
            .iter()
            .find(|file| file.filename == "default.rs")
            .unwrap()
            .content;
        assert!(api.contains("204 | 205 => {}"), "{backend}: {api}");
        assert_eq!(
            api.matches("serde_json::from_slice").count(),
            1,
            "{backend}: {api}"
        );
        assert!(!api.contains("messagepack_runtime"), "{backend}: {api}");
    }
}

#[test]
fn response_preference_falls_back_to_errors_after_bodyless_success() {
    let spec = r#"
openapi: 3.1.0
info: {title: Errors, version: 1.0.0}
paths:
  /items:
    delete:
      operationId: delete_items
      responses:
        '204': {description: No content}
        '400':
          description: Bad Request
          content:
            application/json: {schema: {type: string}}
            application/msgpack: {schema: {type: string}}
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    let files = generate_from_toml(&ir, "[http]\nformats = [\"json\", \"messagepack\"]").unwrap();
    let api = &files
        .iter()
        .find(|file| file.filename == "default.rs")
        .unwrap()
        .content;
    assert!(api.contains("pub fn with_response_format("), "{api}");
    assert!(
        api.contains("application/msgpack, application/json"),
        "{api}"
    );
    assert!(
        api.contains("application/json, application/msgpack"),
        "{api}"
    );
}

#[test]
fn json_websocket_retains_directly_bound_tagged_cases() {
    let spec = r#"
openapi: 3.1.0
info: {title: Events, version: 1.0.0}
paths: {}
components:
  schemas:
    Event:
      oneOf:
        - $ref: '#/components/schemas/Ping'
        - $ref: '#/components/schemas/Pong'
      discriminator:
        propertyName: kind
        mapping:
          ping: '#/components/schemas/Ping'
          pong: '#/components/schemas/Pong'
    Ping:
      type: object
      required: [kind]
      properties:
        kind: {type: string, const: ping}
    Pong:
      type: object
      required: [kind]
      properties:
        kind: {type: string, const: pong}
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    let config = r#"
        [http]
        enabled = false
        [websocket.channels.events]
        path = "/events"
        sends = "Ping"
        receives = "Pong"
        subprotocols = { json = "events.v1" }
    "#;
    for backend in [
        GeneratorType::RustAioduct,
        GeneratorType::RustReqwest,
        GeneratorType::RustUreq,
    ] {
        let files = generate_for_backend(backend, &ir, config).unwrap();
        for filename in ["ping.rs", "pong.rs", "event.rs"] {
            assert!(
                files.iter().any(|file| file.filename == filename),
                "{backend}: missing {filename}"
            );
        }
    }
}

#[test]
fn ureq_sends_required_and_optional_messagepack_delete_bodies() {
    let spec = r#"
openapi: 3.1.0
info: {title: Delete requests, version: 1.0.0}
paths:
  /records:
    delete:
      operationId: remove_records
      requestBody:
        required: true
        content:
          application/msgpack: {schema: {type: integer}}
      responses:
        '204': {description: Deleted}
  /drafts:
    delete:
      operationId: remove_drafts
      requestBody:
        content:
          application/json: {schema: {type: integer}}
          application/msgpack: {schema: {type: integer}}
      responses:
        '204': {description: Deleted}
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    let files = generate_for_backend(
        GeneratorType::RustUreq,
        &ir,
        "[http]\nformats = [\"json\", \"messagepack\"]",
    )
    .unwrap();
    let api = &files
        .iter()
        .find(|f| f.filename == "default.rs")
        .unwrap()
        .content;
    assert_eq!(
        api.matches("self.client.delete(&path).force_send_body()")
            .count(),
        3,
        "{api}"
    );
    assert!(
        api.contains("let resp = req.send(request_payload).map_err(Error::Transport)?;"),
        "{api}"
    );
    assert_eq!(
        api.matches("resp = req.send(request_payload)").count(),
        2,
        "{api}"
    );
    assert!(api.contains("resp = req.send_json(&body)"), "{api}");
    assert_eq!(api.matches("resp = req.send_empty()").count(), 2, "{api}");
    assert!(!api.contains("req.call()"), "{api}");
}

#[test]
fn head_and_wildcard_response_dispatch_details() {
    let spec = r#"
openapi: 3.1.0
info:
  title: Head And Wildcards
  version: 1.0.0
paths:
  /probe:
    head:
      operationId: head_item
      responses:
        '200':
          description: OK
          content:
            application/msgpack:
              schema:
                $ref: '#/components/schemas/Item'
        '400':
          description: Bad Request
          content:
            application/msgpack:
              schema:
                $ref: '#/components/schemas/Item'
        '404':
          description: Missing
    get:
      operationId: get_item
      responses:
        '2XX':
          description: Success
          content:
            application/msgpack:
              schema:
                $ref: '#/components/schemas/Item'
        '204':
          description: Empty
        '3XX':
          description: Redirect
          content:
            application/msgpack:
              schema:
                $ref: '#/components/schemas/Item'
        '4xx':
          description: Client error
components:
  schemas:
    Item:
      type: object
      required: [id]
      properties:
        id:
          type: integer
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    let files = generate_from_toml(&ir, "[http]\nformats = [\"json\", \"messagepack\"]\n").unwrap();
    let api = files
        .iter()
        .find(|f| f.filename == "default.rs")
        .unwrap()
        .content
        .as_str();
    let head_fn = api.split("pub async fn head_item").nth(1).unwrap();
    assert!(
        head_fn.contains("let result = HeadItemResponse"),
        "{head_fn}"
    );
    assert!(!head_fn.contains("let mut result"), "{head_fn}");
    assert!(
        head_fn
            .contains("404 => Ok::<(), Error>(()).map(crate::error::ErrorBody::HeadItemNotFound)"),
        "{head_fn}"
    );
    assert!(
        head_fn.contains(
            "400 => Ok::<(), Error>(()).map(crate::error::ErrorBody::HeadItemBadRequest)"
        ),
        "{head_fn}"
    );
    assert!(!head_fn.contains("304 =>"), "{head_fn}");

    let get_fn = api
        .split("pub async fn get_item")
        .nth(1)
        .unwrap()
        .split("pub async fn head_item")
        .next()
        .unwrap();
    assert!(get_fn.contains("204 | 205 => {}"), "{get_fn}");
    assert!(
        get_fn.contains("304 => Ok(crate::error::ErrorBody::Unexpected"),
        "{get_fn}"
    );
    assert!(get_fn.contains("400..=499 =>"), "{get_fn}");
}

#[test]
fn rejects_conflicting_media_type_schemas_and_multiple_msgpack_requests() {
    let dup_base = r#"
openapi: 3.1.0
info:
  title: Duplicate Base
  version: 1.0.0
paths:
  /item:
    get:
      responses:
        '200':
          description: OK
          content:
            application/msgpack; version=1:
              schema:
                $ref: '#/components/schemas/ItemA'
            application/msgpack; version=2:
              schema:
                $ref: '#/components/schemas/ItemB'
components:
  schemas:
    ItemA:
      type: object
      required: [a]
      properties:
        a: { type: integer }
    ItemB:
      type: object
      required: [b]
      properties:
        b: { type: string }
"#;
    let ir = lower(parse_content_yaml(dup_base).unwrap()).unwrap();
    let err = generate_from_toml(&ir, "[http]\nformats = [\"json\", \"messagepack\"]\n")
        .unwrap_err()
        .to_string();
    assert!(err.contains("application/msgpack"), "{err}");

    let multi_json = r#"
openapi: 3.1.0
info:
  title: Multi JSON
  version: 1.0.0
paths:
  /item:
    get:
      responses:
        '200':
          description: OK
          content:
            application/msgpack:
              schema:
                $ref: '#/components/schemas/ItemA'
        '400':
          description: Error
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/ItemA'
            application/problem+json:
              schema:
                $ref: '#/components/schemas/ItemB'
components:
  schemas:
    ItemA:
      type: object
      required: [a]
      properties:
        a: { type: integer }
    ItemB:
      type: object
      required: [b]
      properties:
        b: { type: string }
"#;
    let ir = lower(parse_content_yaml(multi_json).unwrap()).unwrap();
    let err = generate_from_toml(&ir, "[http]\nformats = [\"json\", \"messagepack\"]\n")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("400") && err.contains("different schema"),
        "{err}"
    );

    let multi_mp_req = r#"
openapi: 3.1.0
info:
  title: Multi Msgpack Request
  version: 1.0.0
paths:
  /item:
    post:
      requestBody:
        required: true
        content:
          application/msgpack:
            schema:
              $ref: '#/components/schemas/ItemA'
          application/vnd.msgpack:
            schema:
              $ref: '#/components/schemas/ItemB'
      responses:
        '204':
          description: Done
components:
  schemas:
    ItemA:
      type: object
      required: [a]
      properties:
        a: { type: integer }
    ItemB:
      type: object
      required: [b]
      properties:
        b: { type: string }
"#;
    let ir = lower(parse_content_yaml(multi_mp_req).unwrap()).unwrap();
    let err = generate_from_toml(&ir, "[http]\nformats = [\"json\", \"messagepack\"]\n")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("multiple MessagePack request media types"),
        "{err}"
    );
}

#[test]
fn orchestrator_rejects_non_default_transport_config_on_unadopted_generators() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/valid/http-messagepack.yaml");
    for (section, toml_src) in [
        ("http", "[http]\nformats = [\"json\", \"messagepack\"]\n"),
        ("http", "[http]\nenabled = false\n"),
        ("messagepack", "[messagepack]\nenabled = true\n"),
        (
            "websocket",
            "[websocket.channels.records]\npath = \"/ws\"\nreceives = \"Record\"\nsubprotocols = { json = \"v1\" }\n",
        ),
    ] {
        let parsed: ConfigFile = toml::from_str(toml_src).unwrap();
        for generator in [
            GeneratorType::GoHttp,
            GeneratorType::JavaOkhttp,
            GeneratorType::KotlinOkhttp,
        ] {
            let config = Config {
                input: fixture.to_string_lossy().into_owned(),
                global: GlobalConfig {
                    output: Some("target/unused-test-output".into()),
                    generators: Some(vec![generator]),
                },
                transport: parsed.transport.clone(),
                generators: Default::default(),
            };
            let report = OpenApiCodeGenerator::new(&config)
                .generate(&config)
                .expect("pipeline parses and lowers");
            assert_eq!(report.succeeded.len(), 0);
            assert_eq!(report.failures.len(), 1);
            let msg = report.failures[0].to_string();
            assert!(
                msg.contains(&format!("[{section}]"))
                    && msg.contains("rust-aioduct")
                    && msg.contains("rust-reqwest")
                    && msg.contains("rust-ureq"),
                "{generator} / {section}: {msg}"
            );
        }
    }
}

#[test]
fn reqwest_and_ureq_support_orthogonal_http_websocket_and_messagepack_layouts() {
    let mp_ir =
        lower(parse_content_yaml(include_str!("../fixtures/valid/http-messagepack.yaml")).unwrap())
            .unwrap();

    // 1. Standalone MessagePack drops HTTP client deps on both.
    for backend in [GeneratorType::RustReqwest, GeneratorType::RustUreq] {
        let files = generate_for_backend(backend, &mp_ir, STANDALONE_MESSAGEPACK).unwrap();
        let manifest: toml::Table = files
            .iter()
            .find(|f| f.filename == "Cargo.toml")
            .unwrap()
            .content
            .parse()
            .unwrap();
        let deps = manifest["dependencies"].as_table().unwrap();
        assert!(deps.contains_key("serde"), "{backend}: {deps:?}");
        assert!(deps.contains_key("rmp"), "{backend}: {deps:?}");
        assert!(!deps.contains_key("reqwest"), "{backend}: {deps:?}");
        assert!(!deps.contains_key("ureq"), "{backend}: {deps:?}");
        assert!(!deps.contains_key("serde_json"), "{backend}: {deps:?}");
        assert!(files.iter().any(|f| f.filename == "src/messagepack.rs"));
        assert!(!files.iter().any(|f| f.filename == "default.rs"));
    }

    // 2. HTTP MessagePack-only mode uses MessagePack directly on the primary method for both.
    let mp_only_spec = r#"
openapi: 3.1.0
info:
  title: MsgPack Only HTTP
  version: 1.0.0
paths:
  /records:
    post:
      operationId: create_record
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/Item'
          application/msgpack:
            schema:
              $ref: '#/components/schemas/Item'
      responses:
        '200':
          description: OK
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Item'
            application/msgpack:
              schema:
                $ref: '#/components/schemas/Item'
components:
  schemas:
    Item:
      type: object
      required: [id]
      properties:
        id:
          type: integer
"#;
    let mp_only_ir = lower(parse_content_yaml(mp_only_spec).unwrap()).unwrap();
    for (backend, expected_fn) in [
        (GeneratorType::RustReqwest, "pub async fn create_record("),
        (GeneratorType::RustUreq, "pub fn create_record("),
    ] {
        let files = generate_for_backend(
            backend,
            &mp_only_ir,
            "[http]\nformats = [\"messagepack\"]\n",
        )
        .unwrap();
        let api = files
            .iter()
            .find(|f| f.filename == "default.rs")
            .unwrap()
            .content
            .as_str();
        assert!(api.contains(expected_fn), "{backend}:\n{api}");
        assert!(!api.contains("create_record_msgpack"), "{backend}:\n{api}");
        assert!(!api.contains("with_response_format"), "{backend}:\n{api}");
        assert!(
            api.contains(r#"req = req.header("Content-Type", "application/msgpack");"#),
            "{backend}:\n{api}"
        );
        assert!(
            api.contains(r#"req = req.header("Accept", "application/msgpack");"#),
            "{backend}:\n{api}"
        );
    }

    // 3. HTTP JSON+MessagePack + WebSocket: async on reqwest, sync on ureq.
    let full_toml = r#"
        [http]
        formats = ["json", "messagepack"]

        [messagepack]
        enabled = true

        [websocket]
        enabled = true

        [websocket.channels.hybrid]
        path = "/ws/hybrid"
        sends = "Record"
        receives = "Record"
        formats = ["messagepack", "json"]
        subprotocols = { messagepack = "nexus.hybrid.mp.v1", json = "nexus.hybrid.json.v1" }
    "#;
    let reqwest_full = generate_for_backend(GeneratorType::RustReqwest, &mp_ir, full_toml).unwrap();
    let reqwest_ws = reqwest_full
        .iter()
        .find(|f| f.filename == "src/websocket.rs")
        .unwrap()
        .content
        .as_str();
    assert!(
        reqwest_ws.contains("pub async fn connect(client: &Client)"),
        "{reqwest_ws}"
    );
    assert!(
        reqwest_ws.contains("pub async fn connect_with_format("),
        "{reqwest_ws}"
    );
    let reqwest_client = reqwest_full
        .iter()
        .find(|f| f.filename == "client.rs")
        .unwrap()
        .content
        .as_str();
    assert!(reqwest_client.contains("http1_only()"), "{reqwest_client}");
    assert!(
        reqwest_client.contains("pub fn with_websocket_client("),
        "{reqwest_client}"
    );

    let ureq_full = generate_for_backend(GeneratorType::RustUreq, &mp_ir, full_toml).unwrap();
    let ureq_ws = ureq_full
        .iter()
        .find(|f| f.filename == "src/websocket.rs")
        .unwrap()
        .content
        .as_str();
    assert!(
        ureq_ws.contains("pub fn connect(client: &Client)"),
        "{ureq_ws}"
    );
    assert!(!ureq_ws.contains("async fn"), "{ureq_ws}");
    assert!(!ureq_ws.contains(".await"), "{ureq_ws}");
    let ureq_manifest: toml::Table = ureq_full
        .iter()
        .find(|f| f.filename == "Cargo.toml")
        .unwrap()
        .content
        .parse()
        .unwrap();
    let ureq_deps = ureq_manifest["dependencies"].as_table().unwrap();
    assert!(ureq_deps.contains_key("ureq"));
    assert!(ureq_deps.contains_key("tungstenite"));
    assert!(ureq_deps.contains_key("rustls"));
    assert!(ureq_deps.contains_key("webpki-roots"));
    assert!(!ureq_deps.contains_key("tokio-tungstenite"));

    // 4. WebSocket-only (`[http] enabled = false`) strips HTTP-only deps cleanly on both.
    let ws_only_toml = r#"
        [http]
        enabled = false

        [websocket.channels.records]
        path = "/ws/records"
        sends = "Record"
        receives = "Record"
        formats = ["messagepack"]
        subprotocols = { messagepack = "records.v1" }
    "#;
    let reqwest_ws_only =
        generate_for_backend(GeneratorType::RustReqwest, &mp_ir, ws_only_toml).unwrap();
    let reqwest_ws_manifest = reqwest_ws_only
        .iter()
        .find(|f| f.filename == "Cargo.toml")
        .unwrap()
        .content
        .as_str();
    assert!(
        reqwest_ws_manifest.contains(r#"reqwest = "0.12""#),
        "{reqwest_ws_manifest}"
    );
    assert!(
        !reqwest_ws_manifest.contains("serde_json"),
        "{reqwest_ws_manifest}"
    );
    assert!(
        !reqwest_ws_manifest.contains("serde-xml-rs"),
        "{reqwest_ws_manifest}"
    );

    let ureq_ws_only = generate_for_backend(GeneratorType::RustUreq, &mp_ir, ws_only_toml).unwrap();
    let ureq_ws_manifest: toml::Table = ureq_ws_only
        .iter()
        .find(|f| f.filename == "Cargo.toml")
        .unwrap()
        .content
        .parse()
        .unwrap();
    let ureq_ws_deps = ureq_ws_manifest["dependencies"].as_table().unwrap();
    assert!(!ureq_ws_deps.contains_key("ureq"), "{ureq_ws_deps:?}");
    assert!(ureq_ws_deps.contains_key("tungstenite"));
    assert!(ureq_ws_deps.contains_key("rustls"));
    assert!(ureq_ws_deps.contains_key("webpki-roots"));
    assert!(!ureq_ws_deps.contains_key("serde_json"));
    let error = &ureq_ws_only
        .iter()
        .find(|f| f.filename == "src/error.rs")
        .unwrap()
        .content;
    assert!(!error.contains("ureq::"), "{error}");
    assert!(!error.contains("serde_json::"), "{error}");
    assert!(error.contains("WebSocket("), "{error}");
}

#[test]
fn workspace_deps_modes_emit_expected_manifests_for_reqwest_and_ureq() {
    let ir =
        lower(parse_content_yaml(include_str!("../fixtures/valid/http-messagepack.yaml")).unwrap())
            .unwrap();

    for (mode, expect_rmp, expect_ws, expect_futures) in [
        (
            "full",
            "rmp.workspace = true",
            "tokio-tungstenite.workspace = true",
            "futures-util.workspace = true",
        ),
        (
            "workspace_version",
            "rmp.workspace = true",
            r#"tokio-tungstenite = { workspace = true, features = ["handshake"] }"#,
            r#"futures-util = { workspace = true, features = ["sink"] }"#,
        ),
        (
            "explicit",
            r#"rmp = "0.8""#,
            r#"tokio-tungstenite = { version = "0.29", default-features = false, features = ["handshake"] }"#,
            r#"futures-util = { version = "0.3", default-features = false, features = ["sink"] }"#,
        ),
    ] {
        let files = generate_for_backend(
            GeneratorType::RustReqwest,
            &ir,
            &format!(
                r#"
                [http]
                formats = ["json", "messagepack"]

                [websocket.channels.records]
                path = "/ws/records"
                sends = "Record"
                formats = ["messagepack"]
                subprotocols = {{ messagepack = "records.v1" }}

                [rust-reqwest]
                workspace_mode = true
                workspace_deps = "{mode}"
                "#
            ),
        )
        .unwrap();
        let manifest = files
            .iter()
            .find(|f| f.filename == "Cargo.toml")
            .unwrap()
            .content
            .as_str();
        assert!(manifest.contains(expect_rmp), "reqwest {mode}:\n{manifest}");
        assert!(manifest.contains(expect_ws), "reqwest {mode}:\n{manifest}");
        assert!(
            manifest.contains(expect_futures),
            "reqwest {mode}:\n{manifest}"
        );
    }

    for (mode, expect_rmp, expect_tungstenite, expect_rustls, expect_roots) in [
        (
            "full",
            "rmp.workspace = true",
            "tungstenite.workspace = true",
            "rustls.workspace = true",
            "webpki-roots.workspace = true",
        ),
        (
            "workspace_version",
            "rmp.workspace = true",
            r#"tungstenite = { workspace = true, features = ["handshake", "rustls-tls-webpki-roots"] }"#,
            r#"rustls = { workspace = true, features = ["ring", "std", "tls12"] }"#,
            "webpki-roots.workspace = true",
        ),
        (
            "explicit",
            r#"rmp = "0.8""#,
            r#"tungstenite = { version = "0.29", default-features = false, features = ["handshake", "rustls-tls-webpki-roots"] }"#,
            r#"rustls = { version = "0.23", default-features = false, features = ["ring", "std", "tls12"] }"#,
            r#"webpki-roots = "1""#,
        ),
    ] {
        let files = generate_for_backend(
            GeneratorType::RustUreq,
            &ir,
            &format!(
                r#"
                [http]
                formats = ["json", "messagepack"]

                [websocket.channels.records]
                path = "/ws/records"
                sends = "Record"
                formats = ["messagepack"]
                subprotocols = {{ messagepack = "records.v1" }}

                [rust-ureq]
                workspace_mode = true
                workspace_deps = "{mode}"
                "#
            ),
        )
        .unwrap();
        let manifest = files
            .iter()
            .find(|f| f.filename == "Cargo.toml")
            .unwrap()
            .content
            .as_str();
        assert!(manifest.contains(expect_rmp), "ureq {mode}:\n{manifest}");
        assert!(
            manifest.contains(expect_tungstenite),
            "ureq {mode}:\n{manifest}"
        );
        assert!(manifest.contains(expect_rustls), "ureq {mode}:\n{manifest}");
        assert!(manifest.contains(expect_roots), "ureq {mode}:\n{manifest}");
    }
}

#[test]
fn non_negotiated_mixed_success_status_only_advertises_decodable_media_type() {
    let spec = r#"
openapi: 3.1.0
info:
  title: Fallback Accept Filter
  version: 1.0.0
paths:
  /report:
    get:
      operationId: get_report
      responses:
        '200':
          description: OK
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Item'
            text/plain:
              schema:
                type: string
        '400':
          description: Error
          content:
            application/msgpack:
              schema:
                $ref: '#/components/schemas/Item'
components:
  schemas:
    Item:
      type: object
      required: [id]
      properties:
        id:
          type: integer
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    let files = generate_from_toml(&ir, "[http]\nformats = [\"json\", \"messagepack\"]\n").unwrap();
    let api = files
        .iter()
        .find(|f| f.filename == "default.rs")
        .unwrap()
        .content
        .as_str();
    assert!(
        api.contains(r#"header_str("Accept", "application/json")"#),
        "{api}"
    );
    assert!(
        !api.contains("text/plain"),
        "Accept must not advertise undecodable text/plain alongside JSON:\n{api}"
    );
}

#[test]
fn rejects_unsupported_profile_shapes_and_config_edges() {
    let profile_spec = r#"
openapi: 3.1.0
info:
  title: Unsupported Profile Matrix
  version: 1.0.0
paths: {}
components:
  schemas:
    Item:
      type: object
      required: [id]
      properties:
        id: { type: integer }
    Node:
      type: object
      properties:
        next:
          $ref: '#/components/schemas/Node'
    HugeIntEnum:
      type: integer
      enum: [9007199254740992]
    FloatEnum:
      type: number
      enum: [1.5, 2.5]
    Untagged:
      oneOf:
        - type: string
        - type: integer
    Combined:
      allOf:
        - $ref: '#/components/schemas/Item'
        - type: object
          properties:
            extra: { type: string }
    OpenCase:
      type: object
      required: [kind]
      properties:
        kind: { type: string }
      additionalProperties:
        type: integer
    OpenTagged:
      oneOf:
        - $ref: '#/components/schemas/OpenCase'
      discriminator:
        propertyName: kind
        mapping:
          open: '#/components/schemas/OpenCase'
    InferredTagged:
      type: object
      properties:
        shared:
          type: string
      oneOf:
        - type: object
          required: [kind, x]
          properties:
            kind:
              type: string
              enum: [first]
            x:
              type: integer
        - type: object
          required: [kind, y]
          properties:
            kind:
              type: string
              enum: [second]
            y:
              type: string
    MyItem:
      type: object
      properties:
        id: { type: integer }
    my_item:
      type: object
      properties:
        id: { type: integer }
"#;
    let mut ir = lower(parse_content_yaml(profile_spec).unwrap()).unwrap();

    // Model the named roots and their non-component dependencies separately.
    // Each failing shape must keep its own diagnostic instead of falling back
    // to an unrelated supported component in this shared fixture.
    for (root, reason) in [
        ("Node", "recursive reference to \"Node\""),
        ("HugeIntEnum", "interoperable integer range"),
        ("FloatEnum", "only string and integer enums"),
        ("Untagged", "outside the current MessagePack profile"),
        ("Combined", "outside the current MessagePack profile"),
        (
            "OpenTagged",
            "additionalProperties in a tagged case is not supported",
        ),
        (
            "InferredTagged",
            "tagged wire adapter, which is outside the MessagePack profile",
        ),
    ] {
        for schema in ir.schemas.values_mut() {
            schema.is_component = schema.name == root;
        }
        let error = generate_from_toml(&ir, STANDALONE_MESSAGEPACK)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(root) && error.contains(reason),
            "{root}: expected {reason:?} in {error}"
        );
    }

    // Conflicting public entry points are not unsupported schemas. Report the
    // collision rather than silently choosing the first matching component.
    for schema in ir.schemas.values_mut() {
        schema.is_component = matches!(schema.name.as_str(), "MyItem" | "my_item");
    }
    let error = generate_from_toml(&ir, STANDALONE_MESSAGEPACK)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("duplicate Rust MessagePack function name"),
        "{error}"
    );

    ir.schemas.retain(|name, _| name == "Item");
    ir.schemas["Item"].is_component = true;

    for (label, cfg_toml, expected) in [
        (
            "empty http.formats when enabled",
            "[http]\nformats = []\n",
            "`[http].formats` must not be empty",
        ),
        (
            "duplicate http.formats",
            "[http]\nformats = [\"json\", \"json\"]\n",
            "duplicate format",
        ),
        (
            "duplicate PascalCase WebSocket channel name",
            r#"
            [websocket.channels.my-events]
            path = "/ws/a"
            receives = "Item"
            formats = ["messagepack"]
            subprotocols = { messagepack = "a.v1" }
            [websocket.channels.my_events]
            path = "/ws/b"
            receives = "Item"
            formats = ["messagepack"]
            subprotocols = { messagepack = "b.v1" }
            "#,
            "unique ASCII identifier",
        ),
    ] {
        let err = generate_from_toml(&ir, cfg_toml)
            .expect_err(&format!("{label} should fail"))
            .to_string();
        assert!(
            err.contains(expected),
            "{label}: expected {expected:?} in {err:?}"
        );
    }

    // Unknown fields on top-level sections fail at TOML deserialization (`deny_unknown_fields`).
    for (label, bad_toml, needle) in [
        (
            "unknown field in websocket channel table",
            "[websocket.channels.events]\npath = \"/ws/a\"\nreceives = \"Item\"\nsubprotocols = { json = \"v1\" }\nextra = true\n",
            "unknown field `extra`",
        ),
        (
            "singular format shorthand on websocket channel",
            "[websocket.channels.events]\npath = \"/ws/a\"\nreceives = \"Item\"\nformat = \"messagepack\"\n",
            "unknown field `format`",
        ),
        (
            "singular subprotocol shorthand on websocket channel",
            "[websocket.channels.events]\npath = \"/ws/a\"\nreceives = \"Item\"\nformats = [\"json\"]\nsubprotocol = \"v1\"\n",
            "unknown field `subprotocol`",
        ),
        (
            "unknown field in http table",
            "[http]\nmessagepack = true\n",
            "unknown field `messagepack`",
        ),
        (
            "unknown field in messagepack table",
            "[messagepack]\nexport = [\"Item\"]\n",
            "unknown field `export`",
        ),
        (
            "explicit MessagePack schema lists are not supported",
            "[messagepack]\nexports = [\"Item\"]\n",
            "unknown field `exports`",
        ),
    ] {
        let err = toml::from_str::<ConfigFile>(bad_toml)
            .expect_err(&format!("{label} should fail TOML parse"))
            .to_string();
        assert!(err.contains(needle), "{label}: {err}");
    }

    // Externally tagged union (inferred non-internal tagging) is also rejected.
    let external_tagged = r#"
openapi: 3.1.0
info:
  title: External Tagged
  version: 1.0.0
paths: {}
components:
  schemas:
    WrapA:
      type: object
      required: [a]
      properties:
        a: { type: integer }
    WrapB:
      type: object
      required: [b]
      properties:
        b: { type: string }
    ExternalChoice:
      oneOf:
        - $ref: '#/components/schemas/WrapA'
        - $ref: '#/components/schemas/WrapB'
"#;
    let mut ext_ir = lower(parse_content_yaml(external_tagged).unwrap()).unwrap();
    ext_ir.schemas["WrapA"].is_component = false;
    ext_ir.schemas["WrapB"].is_component = false;
    let err = generate_from_toml(&ext_ir, STANDALONE_MESSAGEPACK)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("internal tag") || err.contains("outside the current MessagePack profile"),
        "{err}"
    );
}
