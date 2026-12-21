//! Contracts for shared Rust error generation through the public generators.

use openapi_nexus::codegen::traits::code_generator::CodeGenerator;
use openapi_nexus::generators::rust::aioduct::RustAioductCodeGenerator;
use openapi_nexus::generators::rust::reqwest::RustReqwestCodeGenerator;
use openapi_nexus::generators::rust::ureq::RustUreqCodeGenerator;
use openapi_nexus::generators::{ArtifactKind, GeneratorError};
use openapi_nexus::ir::types::{
    IrPrimitive, IrResponse, IrSchema, IrSchemaKind, IrSpec, IrTaggedUnion, IrTaggedVariant,
    IrTypeExpr, TaggingStyle,
};
use openapi_nexus::test_utils::read_fixture;
use sigil_stitch::error::SigilStitchError;

fn generators() -> [Box<dyn CodeGenerator>; 3] {
    generators_with_config(toml::value::Table::new())
}

fn generators_with_config(config: toml::value::Table) -> [Box<dyn CodeGenerator>; 3] {
    [
        Box::new(RustAioductCodeGenerator::new(config.clone())),
        Box::new(RustReqwestCodeGenerator::new(config.clone())),
        Box::new(RustUreqCodeGenerator::new(config)),
    ]
}

fn minimal_ir() -> IrSpec {
    let parsed = openapi_nexus::parser::parse_content_yaml(&read_fixture("valid/minimal.yaml"))
        .expect("minimal fixture parses");
    openapi_nexus::ir::lower::lower(parsed).expect("minimal fixture lowers")
}

fn payload_ir() -> IrSpec {
    let fixture = read_fixture("valid/rust-error-payload-shapes.yaml");
    let parsed =
        openapi_nexus::parser::parse_content_yaml(&fixture).expect("payload fixture parses");
    openapi_nexus::ir::lower::lower(parsed).expect("payload fixture lowers")
}

// Value: protects=Rust operation errors retain payload types and exact enum spelling;
// fails_when=arrays/maps/nullability/aliases/media overrides lose their payload shape;
// why_new=existing error goldens use named models, not composite inline payloads;
// seam=CodeGenerator::generate (all Rust backends); no_claim=runtime HTTP decoding.
#[test]
fn composite_error_payloads_preserve_their_generated_types() {
    let ir = payload_ir();
    let expected_enum = r#"pub enum ErrorBody {
    GetPayloadsStatus410(Vec<crate::models::ErrorDetail>),
    GetPayloadsStatus411(crate::runtime::Nullable<Vec<crate::models::ErrorDetail>>),
    GetPayloadsStatus412(std::collections::HashMap<String, Vec<crate::models::ErrorDetail>>),
    GetPayloadsStatus413(String),
    GetPayloadsStatus414(i32),
    GetPayloadsStatus415(crate::models::ErrorAlias),
    GetPayloadsStatus416(std::collections::HashMap<String, crate::models::VeryLongErrorPayloadModelNameThatFillsTheRenderWidth>),
    GetPayloadsStatus417(()),
    GetPayloadsStatus418(String),
    GetPayloadsStatus419(Vec<u8>),
    GetPayloadsStatus420(serde_json::Value),
    GetPayloadsStatus421(String),
    GetPayloadsValidation(Vec<u8>),
    /// No declared payload applies. The original bytes remain on the HTTP response.
    Unexpected,
}"#;

    for generator in generators() {
        let backend = generator.generator_type();
        let files = generator.generate(&ir).expect("payload fixture generates");
        let api = files
            .iter()
            .find(|file| file.filename == "payloads.rs")
            .expect("payloads API is generated");
        assert!(!api.content.contains("GetPayloadsError"), "{backend}");
        assert!(
            api.content.contains("Result<GetPayloadsResponse, Error>"),
            "{backend}"
        );
        let module = files
            .iter()
            .find(|file| file.filename == "src/error.rs")
            .expect("shared error module is generated");
        let start = module
            .content
            .find("pub enum ErrorBody {")
            .expect("error body enum exists");
        let end = module.content[start..].find("\n}").expect("enum closes") + start + 2;
        assert_eq!(&module.content[start..end], expected_enum, "{backend}");
    }
}

#[test]
fn shared_error_payloads_and_headers_agree_across_tags() {
    let spec = r#"openapi: 3.1.0
info: {title: Store, version: '1'}
paths:
  /items:
    get:
      operationId: getItem
      tags: [catalog, items]
      responses:
        '404':
          description: Missing item
          headers:
            X-Quota: {schema: {type: integer}}
  /offers:
    get:
      operationId: get_item
      tags: [catalog]
      responses:
        '404':
          description: Missing offer
          headers:
            x-quota: {schema: {type: string}}
"#;
    let ir =
        openapi_nexus::ir::lower::lower(openapi_nexus::parser::parse_content_yaml(spec).unwrap())
            .unwrap();
    for generator in generators() {
        let backend = generator.generator_type();
        let files = generator.generate(&ir).unwrap();
        let source = |name: &str| {
            files
                .iter()
                .find(|file| file.filename == name)
                .unwrap()
                .content
                .as_str()
        };
        let error = source("src/error.rs");
        assert_eq!(error.matches("GetItemNotFound(())").count(), 1, "{backend}");
        assert_eq!(
            error.matches("GetItemNotFound2(())").count(),
            1,
            "{backend}"
        );
        // Conflicting header schemas retain the wire string, not one site's type.
        assert_eq!(
            error.matches("pub fn x_quota_header").count(),
            1,
            "{backend}"
        );
        assert!(
            error.contains("pub fn x_quota_header(&self) -> Option<&str>"),
            "{backend}"
        );
        let catalog = source("catalog.rs");
        let items = source("items.rs");
        for api in [catalog, items] {
            assert!(
                api.contains(".map(crate::error::ErrorBody::GetItemNotFound)"),
                "{backend}"
            );
            assert!(
                api.contains("error.with_operation(\"getItem\")"),
                "{backend}"
            );
        }
        assert!(
            catalog.contains(".map(crate::error::ErrorBody::GetItemNotFound2)"),
            "{backend}"
        );
        assert!(
            catalog.contains("error.with_operation(\"get_item\")"),
            "{backend}"
        );
        assert!(!items.contains("GetItemNotFound2"), "{backend}");
    }
}

// Value: protects=recursive error payload wrappers survive the IR-to-source boundary;
// fails_when=nullable named references, nested maps, or alias handling changes;
// why_new=OpenAPI lowering can normalize these combinations before generation;
// seam=CodeGenerator::generate (all Rust backends); no_claim=OpenAPI lowering correctness.
#[test]
fn nested_ir_error_payloads_preserve_nullability_and_aliases() {
    let cases = [
        (
            IrTypeExpr::Nullable(Box::new(IrTypeExpr::Named("ErrorDetail".to_string()))),
            "crate::runtime::Nullable<crate::models::ErrorDetail>",
        ),
        (
            IrTypeExpr::Map(Box::new(IrTypeExpr::Nullable(Box::new(IrTypeExpr::Array(
                Box::new(IrTypeExpr::Named("ErrorDetail".to_string())),
            ))))),
            "std::collections::HashMap<String, crate::runtime::Nullable<Vec<crate::models::ErrorDetail>>>",
        ),
        (
            IrTypeExpr::Array(Box::new(IrTypeExpr::Nullable(Box::new(IrTypeExpr::Map(
                Box::new(IrTypeExpr::Named("String".to_string())),
            ))))),
            "Vec<crate::runtime::Nullable<std::collections::HashMap<String, String>>>",
        ),
        (
            IrTypeExpr::Array(Box::new(IrTypeExpr::Named("ErrorAlias".to_string()))),
            "Vec<crate::models::ErrorAlias>",
        ),
        (IrTypeExpr::StringLiteral("expired".to_string()), "String"),
        (
            IrTypeExpr::Union(vec![
                IrTypeExpr::Primitive(IrPrimitive::Integer),
                IrTypeExpr::Primitive(IrPrimitive::Boolean),
            ]),
            "serde_json::Value",
        ),
    ];

    for (payload, expected_type) in cases {
        let mut ir = payload_ir();
        let response = ir.operations[0]
            .responses
            .iter_mut()
            .find(|response| response.status == "410")
            .expect("array error response exists");
        response
            .content
            .insert("application/json".to_string(), payload);

        for generator in generators() {
            let backend = generator.generator_type();
            let files = generator
                .generate(&ir)
                .expect("nested IR payload generates");
            let module = files
                .iter()
                .find(|file| file.filename == "src/error.rs")
                .expect("shared error module exists");
            let variant = module
                .content
                .lines()
                .find(|line| line.trim_start().starts_with("GetPayloadsStatus410("))
                .expect("410 variant exists");
            assert_eq!(
                variant,
                format!("    GetPayloadsStatus410({expected_type}),"),
                "{backend}"
            );
        }
    }
}

// Value: protects=public Rust generators return rendering errors without panicking;
// fails_when=file rendering uses expect or loses API/source context;
// why_new=successful goldens never exercise rejected sigil-stitch types;
// seam=CodeGenerator::generate (all Rust backends); no_claim=valid OpenAPI input rejection.
#[test]
fn invalid_error_payload_returns_a_contextual_emission_error() {
    let mut ir = minimal_ir();
    ir.operations[0].responses.push(IrResponse {
        status: "400".to_string(),
        description: "Invalid lowered type reference".to_string(),
        content: indexmap::IndexMap::from([(
            "application/json".to_string(),
            IrTypeExpr::Named(String::new()),
        )]),
        item_content: indexmap::IndexMap::new(),
        headers: indexmap::IndexMap::new(),
    });

    for generator in generators() {
        let backend = generator.generator_type();
        let error = generator
            .generate(&ir)
            .expect_err("an empty qualified type name must be rejected, not rendered");
        match error {
            GeneratorError::Emission {
                artifact,
                name,
                source,
            } => {
                assert!(
                    matches!(artifact, ArtifactKind::Runtime),
                    "{backend}: {artifact}"
                );
                assert_eq!(name, "MinimalApiError", "{backend}");
                match *source {
                    SigilStitchError::InvalidTypeName { context, reason } => {
                        assert!(!context.is_empty(), "{backend}: missing render context");
                        assert_eq!(reason, "imported name must not be blank", "{backend}");
                    }
                    other => panic!("{backend}: original type diagnostic was lost: {other:?}"),
                }
            }
            other => panic!("{backend}: expected a typed emission error, got {other:?}"),
        }
    }
}

#[test]
fn invalid_tagged_schema_returns_a_contextual_emission_error_instead_of_omitting_the_model() {
    let mut ir = minimal_ir();
    ir.schemas.insert(
        "TaggedChoice".into(),
        IrSchema {
            name: "TaggedChoice".into(),
            description: None,
            deprecated: false,
            is_component: true,
            kind: IrSchemaKind::TaggedUnion(IrTaggedUnion {
                discriminator_field: "kind".into(),
                tagging: TaggingStyle::External,
                inferred_wire: None,
                variants: vec![IrTaggedVariant {
                    discriminator_value: "payload".into(),
                    discriminator_values: Vec::new(),
                    discriminator_optional: false,
                    content_type: IrTypeExpr::Named(String::new()),
                    description: None,
                    additional_properties: None,
                }],
            }),
        },
    );
    let config = toml::from_str("[utoipa]\nenabled = true").unwrap();
    for generator in generators_with_config(config) {
        let backend = generator.generator_type();
        let error = generator
            .generate(&ir)
            .expect_err("invalid model must not be skipped");
        match error {
            GeneratorError::Emission {
                artifact,
                name,
                source,
            } => {
                assert!(
                    matches!(artifact, ArtifactKind::Model),
                    "{backend}: {artifact}"
                );
                assert_eq!(name, "TaggedChoice", "{backend}");
                assert!(
                    matches!(*source, SigilStitchError::InvalidTypeName { .. }),
                    "{backend}: {source}"
                );
            }
            other => panic!("{backend}: expected a typed model emission error, got {other:?}"),
        }
    }
}
