//! Operation signature contracts through the public Rust generators.

use openapi_nexus::codegen::traits::code_generator::CodeGenerator;
use openapi_nexus::generators::rust::aioduct::RustAioductCodeGenerator;
use openapi_nexus::generators::rust::reqwest::RustReqwestCodeGenerator;
use openapi_nexus::generators::rust::ureq::RustUreqCodeGenerator;
use openapi_nexus::ir::lower::lower;
use openapi_nexus::parser::parse_content_yaml;

#[test]
fn operation_signatures_preserve_borrowing_and_parameter_order() {
    let fixture = include_str!("../fixtures/valid/rust-operation-signatures.yaml");
    let ir = lower(parse_content_yaml(fixture).unwrap()).unwrap();
    let reqwest = RustReqwestCodeGenerator::new(Default::default());
    let ureq = RustUreqCodeGenerator::new(Default::default());
    let aioduct = RustAioductCodeGenerator::new(Default::default());
    let generators: [(&dyn CodeGenerator, &str); 3] =
        [(&reqwest, "async "), (&ureq, ""), (&aioduct, "async ")];

    for (generator, async_prefix) in generators {
        let backend = generator.generator_type();
        let files = generator.generate(&ir).expect("request fixture generates");
        let operations = &files
            .iter()
            .find(|file| file.filename == "records.rs")
            .expect("records API is generated")
            .content;
        let save_signature = format!(
            r#"    pub {async_prefix}fn save_record(
        &self,
        record_id: i64,
        slug: &str,
        parts: &[i64],
        limit: Option<i64>,
        label: &Option<String>,
        x_mode: &str,
        body: Option<&crate::models::Record>,
    ) -> Result<SaveRecordResponse, SaveRecordError> {{
"#
        );
        assert!(
            operations.contains(&save_signature),
            "{backend}:\n{operations}"
        );
        let replace_signature = format!(
            r#"    pub {async_prefix}fn replace_records(
        &self,
        body: &std::collections::HashMap<String, crate::models::Record>,
    ) -> Result<ReplaceRecordsResponse, ReplaceRecordsError> {{
"#
        );
        assert!(
            operations.contains(&replace_signature),
            "{backend}:\n{operations}"
        );
    }
}
