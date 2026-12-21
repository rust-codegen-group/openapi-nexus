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
    ) -> Result<SaveRecordResponse, Error> {{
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
    ) -> Result<ReplaceRecordsResponse, Error> {{
"#
        );
        assert!(
            operations.contains(&replace_signature),
            "{backend}:\n{operations}"
        );
        assert!(operations.contains("use crate::error::Error;"));
        assert!(!operations.contains("pub enum SaveRecordError"));
        assert!(!operations.contains("pub enum ReplaceRecordsError"));
    }
}

#[test]
fn public_error_follows_package_override_not_the_transport_or_schema_name() {
    let ir = lower(
        parse_content_yaml(include_str!(
            "../fixtures/valid/rust-operation-signatures.yaml"
        ))
        .unwrap(),
    )
    .unwrap();
    let config: toml::Table = "crate_name = 'inventory-api'".parse().unwrap();
    let generators: [Box<dyn CodeGenerator>; 3] = [
        Box::new(RustAioductCodeGenerator::new(config.clone())),
        Box::new(RustReqwestCodeGenerator::new(config.clone())),
        Box::new(RustUreqCodeGenerator::new(config)),
    ];
    for generator in generators {
        let files = generator.generate(&ir).unwrap();
        let file = |path| &files.iter().find(|f| f.filename == path).unwrap().content;
        let root = file("src/lib.rs");
        assert!(root.contains("pub use error::InventoryApiError;"), "{root}");
        assert!(!root.contains("pub mod error;"));
        let error = file("src/error.rs");
        assert!(error.contains("pub enum InventoryApiError {"));
        assert!(error.contains("impl std::error::Error for InventoryApiError"));
        assert!(!error.contains("MessagePack") && !error.contains("WebSocket"));
        for source in &files {
            for retired in [
                "pub enum Error {",
                "pub struct ApiCallError",
                "pub struct ApiError<",
                "pub use crate::error::Error;",
            ] {
                assert!(
                    !source.content.contains(retired),
                    "{}: {retired}",
                    source.filename
                );
            }
        }
    }
}
