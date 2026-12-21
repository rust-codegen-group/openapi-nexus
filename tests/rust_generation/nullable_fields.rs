//! Equivalent OpenAPI declarations must expose the same Rust field types.

use openapi_nexus::codegen::traits::code_generator::CodeGenerator;
use openapi_nexus::generators::rust::aioduct::RustAioductCodeGenerator;
use openapi_nexus::ir::lower::lower;
use openapi_nexus::parser::parse_content_yaml;

#[test]
fn nullability_and_presence_are_independent_across_openapi_versions() {
    for (version, nullable) in [
        ("3.0.3", "{type: string, nullable: true}"),
        ("3.1.0", "{oneOf: [{type: string}, {type: 'null'}]}"),
        ("3.2.0", "{type: [string, 'null']}"),
    ] {
        let spec = format!(
            "openapi: {version}
info: {{title: Fields, version: '1'}}
paths: {{}}
components:
  schemas:
    Record:
      type: object
      required: [name, label]
      properties:
        name: {{type: string}}
        label: {nullable}
        note: {{type: string}}
        description: {nullable}
"
        );
        let ir = lower(parse_content_yaml(&spec).unwrap()).unwrap();
        let files = RustAioductCodeGenerator::new(Default::default())
            .generate(&ir)
            .unwrap();
        let model = &files
            .iter()
            .find(|file| file.filename == "record.rs")
            .unwrap()
            .content;
        for field in [
            "pub name: String,",
            "pub label: crate::runtime::Nullable<String>,",
            "pub note: Option<String>,",
            "pub description: crate::runtime::OptionalNullable<String>,",
        ] {
            assert!(
                model.contains(field),
                "{version} missing {field} in {model}"
            );
        }
    }
}

#[test]
fn nullable_elements_in_a_union_alone_require_the_model_runtime() {
    let spec = r#"openapi: 3.1.0
info: {title: Union, version: '1'}
paths: {}
components:
  schemas:
    Choice:
      oneOf:
        - type: array
          items: {type: [string, 'null']}
        - type: integer
"#;
    let ir = lower(parse_content_yaml(spec).unwrap()).unwrap();
    let files = RustAioductCodeGenerator::new(Default::default())
        .generate(&ir)
        .unwrap();
    let model = &files
        .iter()
        .find(|file| file.filename == "choice.rs")
        .unwrap()
        .content;
    assert!(
        model.contains("Vec<crate::runtime::Nullable<String>>"),
        "{model}"
    );
    assert!(files.iter().any(|file| file.filename == "nullable.rs"));
}
