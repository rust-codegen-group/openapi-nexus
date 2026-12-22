//! Exact request parameter rendering through the public Rust generators.

use openapi_nexus::codegen::traits::code_generator::CodeGenerator;
use openapi_nexus::generators::rust::aioduct::RustAioductCodeGenerator;
use openapi_nexus::generators::rust::reqwest::RustReqwestCodeGenerator;
use openapi_nexus::generators::rust::ureq::RustUreqCodeGenerator;
use openapi_nexus::test_utils::read_fixture;

#[test]
fn query_and_header_variables_are_identifiers_and_wire_keys_are_literals() {
    let source = r#"openapi: 3.1.0
info: {title: Request keys, version: '1'}
paths:
  /items:
    get:
      operationId: getItems
      parameters:
        - {in: query, name: type, schema: {type: string}}
        - {in: query, name: 'filter"\name%L', required: true, schema: {type: string}}
        - {in: header, name: match, required: true, schema: {type: integer}}
        - {in: header, name: X-Rate%Limit, schema: {type: string}}
      responses: {'204': {description: No content}}
"#;
    let parsed = openapi_nexus::parser::parse_content_yaml(source).unwrap();
    let ir = openapi_nexus::ir::lower::lower(parsed).unwrap();
    let generators: [Box<dyn CodeGenerator>; 3] = [
        Box::new(RustAioductCodeGenerator::new(Default::default())),
        Box::new(RustReqwestCodeGenerator::new(Default::default())),
        Box::new(RustUreqCodeGenerator::new(Default::default())),
    ];
    for generator in generators {
        let files = generator.generate(&ir).unwrap();
        let api = files
            .iter()
            .find(|file| file.filename == "default.rs")
            .unwrap();
        let source = &api.content;
        for token in [
            "if let Some(v) = &r#type {",
            r#""filter\"\\name%L""#,
            r#""match","#,
            "r#match.to_string()",
            r#""X-Rate%Limit""#,
        ] {
            assert!(source.contains(token), "missing {token:?} in {source}");
        }
    }
}

#[test]
fn path_and_placeholders_are_rust_string_literals() {
    let source = read_fixture("valid/rust-request-path.yaml");
    let parsed = openapi_nexus::parser::parse_content_yaml(&source).expect("fixture parses");
    let ir = openapi_nexus::ir::lower::lower(parsed).expect("fixture lowers");
    let generators: [Box<dyn CodeGenerator>; 3] = [
        Box::new(RustReqwestCodeGenerator::new(Default::default())),
        Box::new(RustUreqCodeGenerator::new(Default::default())),
        Box::new(RustAioductCodeGenerator::new(Default::default())),
    ];
    let expected = [
        r#"            let mut path = "/items/\"quoted\\prefix\"/{item\"\\key}/{values}".to_string();"#,
        r#"            path = path.replace("{item\"\\key}", &item_key.to_string());"#,
        r#"            path = path.replace("{values}", &values.iter().map(ToString::to_string).collect::<Vec<_>>().join(","));"#,
    ];

    for generator in generators {
        let backend = generator.generator_type();
        let files = generator.generate(&ir).expect("fixture generates");
        let api = files
            .iter()
            .find(|file| file.filename == "paths.rs")
            .expect("paths API is generated");
        let actual: Vec<_> = api
            .content
            .lines()
            .skip_while(|line| !line.trim_start().starts_with("let mut path ="))
            .take(expected.len())
            .collect();
        assert_eq!(actual, expected, "{backend}");
    }
}
