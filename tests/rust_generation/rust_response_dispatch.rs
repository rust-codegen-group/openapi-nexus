//! In-process coverage of status precedence and body decoding in Rust SDKs.

use openapi_nexus::codegen::traits::CodeGenerator;
use openapi_nexus::generators::rust::aioduct::RustAioductCodeGenerator;
use openapi_nexus::generators::rust::reqwest::RustReqwestCodeGenerator;
use openapi_nexus::generators::rust::ureq::RustUreqCodeGenerator;

const SPEC: &str = r#"
openapi: 3.1.0
info: {title: Status Dispatch, version: 1.0.0}
paths:
  /response:
    get:
      tags: [responses]
      operationId: getResponse
      responses:
        '2XX':
          description: Success range.
          content:
            text/plain: {schema: {type: string}}
        '201':
          description: Exact success.
          content:
            application/xml: {schema: {type: string}}
        '4XX':
          description: Error range.
          content:
            application/octet-stream: {schema: {type: string, format: binary}}
        default:
          description: Default error.
          content:
            application/json: {schema: {type: string}}
        '404':
          description: Exact error with no body.
"#;

#[test]
fn status_dispatch_preserves_precedence_dedup_and_media_decoders() {
    let parsed = openapi_nexus::parser::parse_content_yaml(SPEC).expect("parse response fixture");
    let mut ir = openapi_nexus::ir::lower::lower(parsed).expect("lower response fixture");
    let responses = &mut ir.operations[0].responses;
    // A source response map cannot express repeated keys; exercise dedup at the IR seam.
    responses.extend(["201", "2XX", "404", "4XX", "default"].map(|status| {
        responses
            .iter()
            .find(|entry| entry.status == status)
            .unwrap()
            .clone()
    }));

    let mut lowercase_ir = ir.clone();
    for response in &mut lowercase_ir.operations[0].responses {
        if response.status == "2XX" {
            response.status.make_ascii_lowercase();
        }
    }

    for (generator, bytes, to_vec_source) in [
        (
            Box::new(RustAioductCodeGenerator::new(Default::default())) as Box<dyn CodeGenerator>,
            "&body_bytes",
            "body_bytes",
        ),
        (
            Box::new(RustReqwestCodeGenerator::new(Default::default())) as Box<dyn CodeGenerator>,
            "&body_bytes",
            "body_bytes",
        ),
        (
            Box::new(RustUreqCodeGenerator::new(Default::default())) as Box<dyn CodeGenerator>,
            "body_bytes.as_slice()",
            "body_bytes.as_slice()",
        ),
    ] {
        let backend = generator.generator_type();
        let lowercase_files = generator
            .generate(&lowercase_ir)
            .expect("generate response fixture with lowercase success range");
        let lowercase_api = &lowercase_files
            .iter()
            .find(|file| file.filename == "responses.rs")
            .expect("find generated response API")
            .content;
        assert!(
            lowercase_api
                .lines()
                .any(|line| line.trim() == "200..=299 => {"),
            "{backend}: a lowercase 2xx status must emit a Rust range"
        );
        let files = generator.generate(&ir).expect("generate response fixture");
        let api = &files
            .iter()
            .find(|file| file.filename == "responses.rs")
            .expect("find generated response API")
            .content;
        let dispatch = api.split_once("let body = match status_code {").unwrap().1;
        let (error_arms, rest) = dispatch.split_once("(Some(body_bytes").unwrap();
        let (_, success) = rest.split_once("return Err(Error::Http(").unwrap();
        assert_eq!(
            error_arms
                .lines()
                .filter_map(|line| line.trim().split_once(" => ").map(|(pattern, _)| pattern))
                .collect::<Vec<_>>(),
            ["304", "404", "400..=499", "_"],
            "{backend}"
        );
        let success_arms: Vec<_> = success
            .lines()
            .map(str::trim)
            .filter(|line| line.ends_with("=> {") || *line == "_ => {}")
            .collect();
        assert_eq!(
            success_arms,
            ["201 => {", "200..=299 => {", "_ => {}"],
            "{backend}"
        );
        for expression in [
            format!(
                "result.created = Some(serde_xml_rs::from_reader(std::io::Cursor::new({bytes})).map_err(Error::Xml)?);"
            ),
            format!(
                "result.status_2xx = Some(Ok::<String, Error>(String::from_utf8_lossy({bytes}).into_owned())?);"
            ),
            "if !(200..300).contains(&status_code) {".into(),
            "404 => Ok::<(), Error>(()).map(crate::error::ErrorBody::GetResponseNotFound),".into(),
            format!(
                "400..=499 => Ok::<Vec<u8>, Error>({to_vec_source}.to_vec()).map(crate::error::ErrorBody::GetResponseClientError),"
            ),
            format!(
                "_ => serde_json::from_slice({bytes}).map_err(Error::Deserialize).map(crate::error::ErrorBody::GetResponseDefault),"
            ),
        ] {
            assert!(
                api.lines().any(|line| line.trim() == expression),
                "{backend}: {expression}"
            );
        }
    }
}
