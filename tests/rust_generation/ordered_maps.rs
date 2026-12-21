//! Dictionary configuration must reach generated types and dependency features together.

use openapi_nexus::CodeGenerator;
use openapi_nexus::codegen::traits::file_writer::FileInfo;
use openapi_nexus::generators::rust::aioduct::RustAioductCodeGenerator;
use openapi_nexus::generators::rust::reqwest::RustReqwestCodeGenerator;
use openapi_nexus::generators::rust::ureq::RustUreqCodeGenerator;
use openapi_nexus::generators::{ArtifactKind, GeneratorError};
use openapi_nexus::ir::lower::lower;
use openapi_nexus::parser::parse_content_yaml;

fn generators(options: &str) -> [Box<dyn CodeGenerator>; 3] {
    [
        Box::new(RustAioductCodeGenerator::new(options.parse().unwrap())),
        Box::new(RustReqwestCodeGenerator::new(options.parse().unwrap())),
        Box::new(RustUreqCodeGenerator::new(options.parse().unwrap())),
    ]
}

fn file<'a>(files: &'a [FileInfo], name: &str) -> &'a str {
    &files
        .iter()
        .find(|f| f.filename == name)
        .unwrap_or_else(|| panic!("missing {name}"))
        .content
}

#[test]
fn dictionaries_are_opt_in_across_models_and_http_payloads() {
    let ir = lower(
        parse_content_yaml(include_str!("../fixtures/valid/rust-ordered-maps.yaml")).unwrap(),
    )
    .unwrap();
    for (options, path, uses_indexmap) in [
        ("", "std::collections::HashMap", false),
        ("map_type = 'hashmap'", "std::collections::HashMap", false),
        ("map_type = 'indexmap'", "indexmap::IndexMap", true),
        ("map_type = 'btreemap'", "std::collections::BTreeMap", false),
    ] {
        for generator in generators(options) {
            let files = generator.generate(&ir).unwrap();
            let manifest: toml::Table = file(&files, "Cargo.toml").parse().unwrap();
            let deps = manifest["dependencies"].as_table().unwrap();
            assert_eq!(deps.contains_key("indexmap"), uses_indexmap);
            if uses_indexmap {
                assert_eq!(deps["serde_json"]["version"].as_str(), Some("1.0.113"));
                assert_eq!(
                    deps["indexmap"]["features"],
                    toml::Value::from(vec!["serde", "std"])
                );
                assert_eq!(
                    deps["serde_json"]["features"][0].as_str(),
                    Some("preserve_order")
                );
            } else {
                assert_eq!(deps["serde_json"].as_str(), Some("1"));
            }
            let dictionary = format!("{path}<String, String>");
            assert!(file(&files, "input.rs").contains(&format!("pub choices: {dictionary},")));
            // The longer standard-library paths wrap at the renderer's line limit.
            let record: String = file(&files, "open_record.rs").split_whitespace().collect();
            assert!(
                record.contains(&format!(
                    "additional_properties:{path}<String,{path}<String,i64>>"
                )),
                "{record}"
            );
            let api = file(&files, "maps.rs");
            assert!(api.contains(&format!("body: &{dictionary}")), "{api}");
            assert!(
                api.contains(&format!("pub data: Option<{dictionary}>")),
                "{api}"
            );
            let errors = file(&files, "src/error.rs");
            assert!(errors.contains(&format!("{path}<String, i64>")), "{errors}");
        }
    }
}

#[test]
fn switching_map_types_keeps_one_custom_json_dependency() {
    let ir = lower(
        parse_content_yaml(include_str!("../fixtures/valid/rust-ordered-maps.yaml")).unwrap(),
    )
    .unwrap();
    for kind in ["btreemap", "hashmap", "indexmap"] {
        let options = format!(
            r#"map_type = "{kind}"
            [extra_derives.structs.dependencies]
            serde = '{{ version = "1", features = ["rc"] }}'
            serde_json = '{{ version = "1", features = ["arbitrary_precision"] }}'
            "#
        );
        for generator in generators(&options) {
            let files = generator.generate(&ir).unwrap();
            let manifest: toml::Table = file(&files, "Cargo.toml").parse().unwrap();
            let json = &manifest["dependencies"]["serde_json"];
            assert_eq!(
                manifest["dependencies"]["serde"]["features"],
                toml::Value::from(vec!["rc", "derive"])
            );
            let mut features = vec!["arbitrary_precision"];
            if kind == "indexmap" {
                features.push("preserve_order");
            }
            assert_eq!(json["features"], toml::Value::from(features));
        }
    }
}

#[test]
fn invalid_dictionary_settings_do_not_silently_select_hashmap() {
    let ir =
        lower(parse_content_yaml(include_str!("../fixtures/valid/minimal.yaml")).unwrap()).unwrap();
    for generator in generators("map_type = 'sorted'") {
        assert!(matches!(
            generator.generate(&ir),
            Err(GeneratorError::Invalid { artifact: ArtifactKind::Project, name, reason })
                if name == "map_type" && reason.contains("sorted")
        ));
    }
}
