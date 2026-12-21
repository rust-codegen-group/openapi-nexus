//! Exercise the same top-level options as the CLI through each public generator.

use openapi_nexus::CodeGenerator;
use openapi_nexus::codegen::traits::file_writer::{FileCategory, FileInfo};
use openapi_nexus::config::ConfigFile;
use openapi_nexus::generators::python::httpx::PythonHttpxCodeGenerator;
use openapi_nexus::generators::python::requests::PythonRequestsCodeGenerator;
use openapi_nexus::generators::typescript::fetch::TypeScriptFetchCodeGenerator;
use openapi_nexus::ir::lower::lower;
use openapi_nexus::parser::parse_content_yaml;

fn generators(settings: &str) -> [Box<dyn CodeGenerator>; 3] {
    let config: ConfigFile = toml::from_str(settings).unwrap();
    [
        Box::new(
            TypeScriptFetchCodeGenerator::new(Default::default())
                .with_transport(config.transport.clone()),
        ),
        Box::new(
            PythonHttpxCodeGenerator::new(Default::default())
                .with_transport(config.transport.clone()),
        ),
        Box::new(
            PythonRequestsCodeGenerator::new(Default::default()).with_transport(config.transport),
        ),
    ]
}

fn codec(files: &[FileInfo]) -> Option<&FileInfo> {
    files.iter().find(|file| {
        file.filename == "messagepack.ts" || file.filename.ends_with("/messagepack.py")
    })
}

#[test]
fn standalone_exports_are_additive_to_json_clients() {
    let ir = lower(parse_content_yaml(include_str!("../fixtures/valid/petstore.yaml")).unwrap())
        .unwrap();
    for (default, enabled) in generators("")
        .into_iter()
        .zip(generators("[messagepack]\nenabled = true"))
    {
        let json = default.generate(&ir).unwrap();
        let both = enabled.generate(&ir).unwrap();
        assert!(codec(&json).is_none());
        assert!(!json.iter().any(|f| f.content.contains("msgpack>=")));
        let module = codec(&both).expect("exports work alongside HTTP");
        assert!(module.content.contains("encodePet") || module.content.contains("encode_pet"));
        assert!(module.content.contains("photo_urls"));
        assert!(
            module.content.contains("encodeOrder") || module.content.contains("encode_order"),
            "independent components must also get codecs"
        );
        for category in [FileCategory::Models, FileCategory::Apis] {
            let mut originals = json.iter().filter(|f| f.category == category).peekable();
            assert!(
                originals.peek().is_some(),
                "no {category:?} in {}",
                default.generator_type()
            );
            for original in originals {
                let generated = both
                    .iter()
                    .find(|f| f.filename == original.filename && f.category == category)
                    .unwrap();
                assert_eq!(
                    generated.content,
                    original.content,
                    "{}: {}",
                    default.generator_type(),
                    original.filename
                );
            }
        }
    }
}

#[test]
fn colliding_export_names_fail_before_emitting_ambiguous_types() {
    let source = r#"openapi: 3.1.0
info: {title: Collisions, version: '1'}
paths: {}
components:
  schemas:
    MyItem: {type: string}
    my_item: {type: integer}
"#;
    let ir = lower(parse_content_yaml(source).unwrap()).unwrap();
    for generator in generators("[http]\nenabled = false\n[messagepack]\nenabled = true") {
        let error = generator.generate(&ir).unwrap_err().to_string();
        assert!(
            error.contains("MyItem") && error.contains("my_item") && error.contains("collides"),
            "{error}"
        );
    }
}

#[test]
fn standalone_codecs_cover_all_supported_components_without_a_list() {
    let ir = lower(
        parse_content_yaml(include_str!("../fixtures/valid/messagepack-exports.yaml")).unwrap(),
    )
    .unwrap();
    for generator in generators("[http]\nenabled = false\n[messagepack]\nenabled = true") {
        let files = generator.generate(&ir).unwrap();
        let public = &codec(&files).unwrap().content;
        assert!(public.contains("Packet") && public.contains("Envelope"));
        assert!(!public.contains("UnsupportedPacket"));
        for (ts, py) in [
            ("encodePacket(", "encode_packet("),
            ("decodePacket(", "decode_packet("),
            ("encodePayloadBytes(", "encode_payload_bytes("),
            ("decodeMode(", "decode_mode("),
            ("encodeChoice(", "encode_choice("),
            ("decodeVariantA(", "decode_variant_a("),
        ] {
            assert!(
                public.contains(ts) || public.contains(py),
                "missing {ts} / {py} in {}",
                generator.generator_type()
            );
        }
        assert!(!files.iter().any(|f| f.category == FileCategory::Apis));
        if let Some(project) = files.iter().find(|f| f.filename == "pyproject.toml") {
            let parsed: toml::Table = project.content.parse().unwrap();
            let deps = parsed["project"]["dependencies"].as_array().unwrap();
            assert!(
                deps.iter()
                    .any(|dep| dep.as_str().unwrap().starts_with("msgpack"))
            );
            for dep in deps {
                let requirement = dep.as_str().unwrap();
                assert!(!requirement.starts_with("httpx") && !requirement.starts_with("requests"));
            }
        }
    }
}

#[test]
fn unsupported_exports_and_transport_requests_are_not_silently_ignored() {
    let ir = lower(
        parse_content_yaml(include_str!("../fixtures/valid/messagepack-exports.yaml")).unwrap(),
    )
    .unwrap();
    for (config, expected) in [
        ("[http]\nenabled = false", "[messagepack].enabled"),
        (
            "[http]\nformats = ['json', 'messagepack']\n[messagepack]\nenabled = true",
            "[http].formats",
        ),
        (
            "[websocket.channels.feed]\npath = '/ws'\nreceives = 'Count'\nsubprotocols = { json = 'feed' }",
            "[websocket]",
        ),
    ] {
        for generator in generators(config) {
            let error = generator.generate(&ir).unwrap_err();
            assert!(
                error.to_string().contains(expected),
                "{} / {config}: {error}",
                generator.generator_type()
            );
        }
    }
}

#[test]
fn promoted_helpers_do_not_turn_a_failed_component_into_a_public_codec() {
    let source = r#"openapi: 3.1.0
info: {title: Root discovery, version: '1'}
paths: {}
components:
  schemas:
    Broken:
      type: object
      properties:
        detail:
          type: object
          properties: {name: {type: string}}
        opaque: {}
"#;
    let ir = lower(parse_content_yaml(source).unwrap()).unwrap();
    assert!(ir.schemas.len() > ir.wire_schemas.len());
    for generator in generators("[messagepack]\nenabled = true") {
        let error = generator.generate(&ir).unwrap_err().to_string();
        assert!(error.contains("Broken: opaque:"), "{error}");
    }
}

#[test]
fn union_codecs_cannot_discard_tag_constraints_or_outer_properties() {
    let source = r#"openapi: 3.1.0
info: {title: Tags, version: '1'}
paths: {}
components:
  schemas:
    Kind: {type: string, enum: [cat]}
    Cat:
      type: object
      required: [kind]
      properties: {kind: {$ref: '#/components/schemas/Kind'}}
    FixedCat:
      type: object
      required: [kind]
      properties: {kind: {type: string, const: cat}}
    GoodConst:
      oneOf: [{$ref: '#/components/schemas/FixedCat'}]
      discriminator: {propertyName: kind, mapping: {cat: '#/components/schemas/FixedCat'}}
    BadConst:
      oneOf: [{$ref: '#/components/schemas/FixedCat'}]
      discriminator: {propertyName: kind, mapping: {dog: '#/components/schemas/FixedCat'}}
    FixedKind: {type: string, const: cat}
    RefCat:
      type: object
      required: [kind]
      properties: {kind: {$ref: '#/components/schemas/FixedKind'}}
    RefMismatch:
      oneOf: [{$ref: '#/components/schemas/RefCat'}]
      discriminator: {propertyName: kind, mapping: {dog: '#/components/schemas/RefCat'}}
    MissingKey:
      type: object
      required: [kind, other]
      properties: {kind: {type: string}}
    MissingKeyUnion:
      oneOf: [{$ref: '#/components/schemas/MissingKey'}]
      discriminator: {propertyName: kind, mapping: {missing: '#/components/schemas/MissingKey'}}
    ConflictingEnum: {type: string, enum: [earth, mars], const: earth}
    UnconstrainedWrapper:
      type: object
      properties:
        pet: {anyOf: [{type: 'null'}, {$ref: '#/components/schemas/GoodConst'}]}
    OuterFields:
      type: object
      properties:
        pet:
          required: [shared]
          properties: {shared: {type: string}}
          anyOf: [{type: 'null'}, {$ref: '#/components/schemas/GoodConst'}]
    WrongMapping:
      oneOf: [{$ref: '#/components/schemas/Cat'}]
      discriminator: {propertyName: kind, mapping: {dog: '#/components/schemas/Cat'}}
    ExplicitSiblings:
      type: object
      required: [shared]
      properties: {shared: {type: string}}
      oneOf: [{$ref: '#/components/schemas/Cat'}]
      discriminator: {propertyName: kind, mapping: {cat: '#/components/schemas/Cat'}}
    Redundant:
      type: object
      required: [kind]
      properties: {kind: {type: string}}
      oneOf: [{$ref: '#/components/schemas/Cat'}]
      discriminator: {propertyName: kind, mapping: {cat: '#/components/schemas/Cat'}}
    OtherAlternatives:
      anyOf: [{type: object, required: [shared], properties: {shared: {type: string}}}]
      oneOf: [{$ref: '#/components/schemas/Cat'}]
      discriminator: {propertyName: kind, mapping: {cat: '#/components/schemas/Cat'}}
    NestedEvent:
      type: object
      properties:
        pet: &constrained
          type: object
          required: [shared]
          properties: {shared: {type: string}}
          oneOf: [{$ref: '#/components/schemas/Cat'}]
          discriminator: {propertyName: kind, mapping: {cat: '#/components/schemas/Cat'}}
    WrappedEvent:
      type: object
      properties:
        pet: {anyOf: [{type: 'null'}, *constrained]}
    WrappedArray:
      type: array
      items: {oneOf: [*constrained, {type: 'null'}]}
    WithSiblings:
      type: object
      required: [shared]
      properties: {shared: {type: string}}
      oneOf:
        - type: object
          required: [kind, x]
          properties: {kind: {type: string, enum: [first]}, x: {type: integer}}
        - type: object
          required: [kind, y]
          properties: {kind: {type: string, enum: [second]}, y: {type: integer}}
"#;
    let ir = lower(parse_content_yaml(source).unwrap()).unwrap();
    for generator in generators("[http]\nenabled = false\n[messagepack]\nenabled = true") {
        let files = generator.generate(&ir).unwrap();
        let module = &codec(&files).unwrap().content;
        assert!(module.contains("encodeCat(") || module.contains("encode_cat("));
        assert!(module.contains("encodeRedundant(") || module.contains("encode_redundant("));
        assert!(module.contains("encodeGoodConst(") || module.contains("encode_good_const("));
        assert!(
            module.contains("encodeUnconstrainedWrapper(")
                || module.contains("encode_unconstrained_wrapper(")
        );
        for rejected in [
            "BadConst",
            "RefMismatch",
            "MissingKeyUnion",
            "OuterFields",
            "ConflictingEnum",
            "WrappedEvent",
            "WrappedArray",
            "WrongMapping",
            "WithSiblings",
            "ExplicitSiblings",
            "NestedEvent",
            "OtherAlternatives",
        ] {
            assert!(
                !module.contains(rejected),
                "unexpected {rejected} in {module}"
            );
        }
    }
}

#[test]
fn enum_widths_are_checked_before_exporting_the_schema() {
    let source = r#"openapi: 3.1.0
info: {title: Widths, version: '1'}
paths: {}
components:
  schemas:
    Wide: {type: integer, format: int32, enum: [0, 2147483648]}
    Negative: {type: integer, format: uint32, enum: [-1, 0]}
    Unsigned: {type: integer, format: uint64, enum: [-1]}
"#;
    let ir = lower(parse_content_yaml(source).unwrap()).unwrap();
    for generator in generators("[http]\nenabled = false\n[messagepack]\nenabled = true") {
        let err = generator.generate(&ir).unwrap_err().to_string();
        for reason in [
            "2147483648 is outside the int32",
            "-1 is outside the uint32",
            "-1 is outside the uint64",
        ] {
            assert!(err.contains(reason), "{err}");
        }
    }
}

#[test]
fn unrepresentable_required_keys_do_not_produce_permissive_codecs() {
    let source = r#"openapi: 3.1.0
info: {title: Required extras, version: '1'}
paths: {}
components:
  schemas:
    Broken:
      type: object
      required: [id]
      properties: {name: {type: string}}
"#;
    let ir = lower(parse_content_yaml(source).unwrap()).unwrap();
    for generator in generators("[http]\nenabled = false\n[messagepack]\nenabled = true") {
        let error = generator.generate(&ir).unwrap_err().to_string();
        assert!(error.contains("Broken: required key \"id\""), "{error}");
    }
}

#[test]
fn enabled_without_any_compatible_component_is_actionable() {
    let source = r#"openapi: 3.1.0
info: {title: No standalone codecs, version: '1'}
paths: {}
components:
  schemas:
    UnsupportedPacket:
      type: object
      properties:
        opaque: {$ref: '#/components/schemas/Unused'}
    Unused: {}
    Never: false
"#;
    let ir = lower(parse_content_yaml(source).unwrap()).unwrap();
    for generator in generators("[messagepack]\nenabled = true") {
        let error = generator.generate(&ir).unwrap_err().to_string();
        assert!(error.contains("Never: boolean schema false"), "{error}");
        assert!(
            error.contains("UnsupportedPacket: opaque: Unused:"),
            "{error}"
        );
    }
}

#[test]
fn python_packages_escape_metadata_and_cannot_shadow_their_codec() {
    let mut ir = lower(
        parse_content_yaml(include_str!("../fixtures/valid/messagepack-exports.yaml")).unwrap(),
    )
    .unwrap();
    ir.info.description = Some(r#"A "binary" SDK with \ in its description"#.into());
    let [_, httpx, requests] = generators("[http]\nenabled = false\n[messagepack]\nenabled = true");
    for generator in [httpx, requests] {
        let files = generator.generate(&ir).unwrap();
        let metadata = files
            .iter()
            .find(|f| f.filename == "pyproject.toml")
            .unwrap();
        let project: toml::Table = metadata.content.parse().unwrap();
        assert_eq!(
            project["project"]["description"].as_str(),
            ir.info.description.as_deref()
        );
    }
    for title in ["Msgpack", "Typing Extensions"] {
        ir.info.title = title.into();
        let [_, httpx, requests] = generators("[messagepack]\nenabled = true");
        for generator in [httpx, requests] {
            let error = generator.generate(&ir).unwrap_err().to_string();
            assert!(error.contains("package_name shadows"), "{error}");
        }
    }
}
