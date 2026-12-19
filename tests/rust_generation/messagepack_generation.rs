use openapi_nexus::CodeGenerator;
use openapi_nexus::codegen::GeneratorType;
use openapi_nexus::codegen::traits::file_writer::FileInfo;
use openapi_nexus::config::{Config, ConfigFile, GlobalConfig};
use openapi_nexus::generators::GeneratorError;
use openapi_nexus::generators::OpenApiCodeGenerator;
use openapi_nexus::generators::rust::aioduct::RustAioductCodeGenerator;
use openapi_nexus::ir::lower::lower;
use openapi_nexus::ir::types::IrSpec;
use openapi_nexus::parser::parse_content_yaml;

fn generate_from_toml(ir: &IrSpec, toml_src: &str) -> Result<Vec<FileInfo>, GeneratorError> {
    let parsed: ConfigFile = toml::from_str(toml_src).expect("valid ConfigFile TOML");
    let table = parsed
        .generators
        .get(&GeneratorType::RustAioduct)
        .cloned()
        .unwrap_or_default();
    RustAioductCodeGenerator::new(table)
        .with_transport(parsed.transport)
        .generate(ir)
}

#[test]
fn exports_selected_messagepack_without_a_transport() {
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
        exports = ["Count", "Packet", "Envelope", "Scalars", "Extensible", "Choice"]
        "#,
    )
    .unwrap();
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
    assert!(!file("src/lib.rs").contains("pub mod runtime;"));
    let mp = file("src/messagepack.rs");
    assert!(mp.contains("pub fn encode_count("));
    assert!(mp.contains("pub fn decode_count("));
    assert!(mp.contains("pub fn decode_packet("));
    assert!(!mp.contains("pub fn decode_payload_bytes("));
    assert!(files.iter().any(|file| file.filename == "payload_bytes.rs"));
    assert!(!files.iter().any(|file| file.filename == "unused.rs"));
    // Tagged cases are inlined into the union and need no standalone model.
    assert!(!files.iter().any(|file| file.filename == "variant_a.rs"));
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
        exports = ["Packet"]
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
        exports = ["Packet"]
        unknown_fields = "sometimes"
        "#,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("unknown_fields"), "{err}");
}

#[test]
fn reports_the_path_to_an_unsupported_messagepack_field() {
    let ir = lower(
        parse_content_yaml(include_str!("../fixtures/valid/messagepack-exports.yaml")).unwrap(),
    )
    .unwrap();
    let error = generate_from_toml(
        &ir,
        r#"
        [messagepack]
        exports = ["UnsupportedPacket"]
        "#,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("UnsupportedPacket: opaque: Unused:"),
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
        exports = ["Record"]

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
        exports = ["Record"]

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

    // 4. HTTP disabled + no WS + no exports -> pure models crate.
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
        exports = ["Count", "Packet"]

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
            r#"tokio-tungstenite = { workspace = true, default-features = false, features = ["handshake"] }"#,
            r#"futures-util = { workspace = true, default-features = false, features = ["sink"] }"#,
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
    let files = generate_from_toml(
        &ir,
        r#"
        [http]
        enabled = false

        [messagepack]
        exports = ["Tricky", "TrickyChoice"]
        "#,
    )
    .unwrap();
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
        .find(|f| f.filename == "error.rs")
        .unwrap()
        .content
        .as_str();
    // No HTTP MessagePack operations -> HTTP Error keeps its baseline variants.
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
    assert!(api.contains("304 => {"), "{api}");
    let accept_default = api.find(r#"header_str("Accept", __nexus_accept)"#).unwrap();
    let accept_param = api.find(r#"if let Some(v) = &accept"#).unwrap();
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
    let err = generate_from_toml(&ir, "[messagepack]\nexports = [\"EmptyUnion\"]\n")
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
    let err = generate_from_toml(&ir, "[messagepack]\nexports = [\"Fixed\"]\n")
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
      required: [kind]
      properties:
        kind:
          $ref: '#/components/schemas/KindTag'
        note:
          type: [string, 'null']
        alias_note:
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
        exports = ["TaggedChoice"]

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
    assert!(
        tagged_model.contains("Option<Option<String>>"),
        "{tagged_model}"
    );
    assert!(
        tagged_model.contains("alias_note: Option<super::MaybeText>"),
        "{tagged_model}"
    );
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
    let files = generate_from_toml(
        &ir,
        r#"
        [http]
        enabled = false

        [messagepack]
        exports = ["Tagged"]
        "#,
    )
    .unwrap();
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
    assert!(
        !files.iter().any(|f| f.filename == "kind_tag.rs"),
        "KindTag should only be retained under utoipa"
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
    let err = generate_from_toml(
        &ir,
        "[http]\nenabled = false\n[messagepack]\nexports = [\"Tagged\"]\n",
    )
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
    let ir = lower(parse_content_yaml(int_disc).unwrap()).unwrap();
    let err = generate_from_toml(
        &ir,
        "[http]\nenabled = false\n[messagepack]\nexports = [\"Tagged\"]\n",
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("discriminator") && err.contains("kind"),
        "{err}"
    );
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
    assert!(head_fn.contains("404 => {"), "{head_fn}");
    assert!(head_fn.contains("HeadItemError::NotFound"), "{head_fn}");
    assert!(!head_fn.contains("400 =>"), "{head_fn}");
    assert!(!head_fn.contains("304 =>"), "{head_fn}");

    let get_fn = api
        .split("pub async fn get_item")
        .nth(1)
        .unwrap()
        .split("pub async fn head_item")
        .next()
        .unwrap();
    assert!(get_fn.contains("204 | 205 => {}"), "{get_fn}");
    assert!(get_fn.contains("304 => {"), "{get_fn}");
    assert!(get_fn.contains("400..=499 => {"), "{get_fn}");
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
        ("messagepack", "[messagepack]\nexports = [\"Record\"]\n"),
        (
            "websocket",
            "[websocket.channels.records]\npath = \"/ws\"\nreceives = \"Record\"\nsubprotocols = { json = \"v1\" }\n",
        ),
    ] {
        let parsed: ConfigFile = toml::from_str(toml_src).unwrap();
        for generator in [
            GeneratorType::RustReqwest,
            GeneratorType::RustUreq,
            GeneratorType::TypeScriptFetch,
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
                msg.contains(&format!("[{section}]")) && msg.contains("rust-aioduct"),
                "{generator} / {section}: {msg}"
            );
        }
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
    let ir = lower(parse_content_yaml(profile_spec).unwrap()).unwrap();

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
            "unknown export",
            "[messagepack]\nexports = [\"DoesNotExist\"]\n",
            "unknown component schema \"DoesNotExist\"",
        ),
        (
            "duplicate export",
            "[messagepack]\nexports = [\"Item\", \"Item\"]\n",
            "duplicate MessagePack export \"Item\"",
        ),
        (
            "recursive schema",
            "[messagepack]\nexports = [\"Node\"]\n",
            "recursive reference to \"Node\"",
        ),
        (
            "out-of-range integer enum",
            "[messagepack]\nexports = [\"HugeIntEnum\"]\n",
            "interoperable integer range",
        ),
        (
            "number enum",
            "[messagepack]\nexports = [\"FloatEnum\"]\n",
            "only string and integer enums",
        ),
        (
            "untagged union",
            "[messagepack]\nexports = [\"Untagged\"]\n",
            "outside the current MessagePack profile",
        ),
        (
            "intersection",
            "[messagepack]\nexports = [\"Combined\"]\n",
            "outside the current MessagePack profile",
        ),
        (
            "additionalProperties inside tagged case",
            "[messagepack]\nexports = [\"OpenTagged\"]\n",
            "additionalProperties in a tagged case is not supported",
        ),
        (
            "non-native tagged wire union (shared outer properties)",
            "[messagepack]\nexports = [\"InferredTagged\"]\n",
            "tagged wire adapter, which is outside the MessagePack profile",
        ),
        (
            "duplicate snake_case MessagePack function name",
            "[messagepack]\nexports = [\"MyItem\", \"my_item\"]\n",
            "duplicate Rust MessagePack function name",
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
    let ext_ir = lower(parse_content_yaml(external_tagged).unwrap()).unwrap();
    let err = generate_from_toml(&ext_ir, "[messagepack]\nexports = [\"ExternalChoice\"]\n")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("internal tag") || err.contains("outside the current MessagePack profile"),
        "{err}"
    );
}
