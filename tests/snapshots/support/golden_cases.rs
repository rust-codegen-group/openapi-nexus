//! Execute whole-package snapshot cases registered by the build script.

use std::path::Path;
use std::str::FromStr;

use openapi_nexus::codegen::GeneratorType;
use openapi_nexus::codegen::traits::{CodeGenerator, FileWriter};
use openapi_nexus::config::{ConfigLoader, TransportConfig};
use openapi_nexus::generators::go::http::GoHttpCodeGenerator;
use openapi_nexus::generators::java::okhttp::JavaOkhttpCodeGenerator;
use openapi_nexus::generators::kotlin::okhttp::KotlinOkhttpCodeGenerator;
use openapi_nexus::generators::python::httpx::PythonHttpxCodeGenerator;
use openapi_nexus::generators::python::requests::PythonRequestsCodeGenerator;
use openapi_nexus::generators::rust::aioduct::RustAioductCodeGenerator;
use openapi_nexus::generators::rust::reqwest::RustReqwestCodeGenerator;
use openapi_nexus::generators::rust::ureq::RustUreqCodeGenerator;
use openapi_nexus::generators::typescript::fetch::TypeScriptFetchCodeGenerator;
use openapi_nexus::test_utils::run_golden_test;
use toml::Table;

pub trait GoldenGeneratorFactory: CodeGenerator + FileWriter + Sized {
    fn from_golden(config: Table, transport: TransportConfig) -> Self;
}

macro_rules! impl_default_transport_factory {
    ($($ty:ty),* $(,)?) => {
        $(
            impl GoldenGeneratorFactory for $ty {
                fn from_golden(config: Table, transport: TransportConfig) -> Self {
                    assert!(
                        transport.is_default(),
                        "{} does not yet support non-default top-level transport config",
                        std::any::type_name::<$ty>()
                    );
                    Self::new(config)
                }
            }
        )*
    };
}

impl_default_transport_factory!(
    GoHttpCodeGenerator,
    JavaOkhttpCodeGenerator,
    KotlinOkhttpCodeGenerator,
    PythonHttpxCodeGenerator,
    PythonRequestsCodeGenerator,
    TypeScriptFetchCodeGenerator,
);

macro_rules! impl_transport_factory {
    ($($ty:ty),* $(,)?) => {
        $(
            impl GoldenGeneratorFactory for $ty {
                fn from_golden(config: Table, transport: TransportConfig) -> Self {
                    Self::new(config).with_transport(transport)
                }
            }
        )*
    };
}

impl_transport_factory!(
    RustAioductCodeGenerator,
    RustReqwestCodeGenerator,
    RustUreqCodeGenerator,
);

pub fn run<G: GoldenGeneratorFactory>(backend: &str, cases: &[(&str, &str, bool, &str)]) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let generator_type =
        GeneratorType::from_str(backend).expect("registered backend maps to GeneratorType");
    let (language, _) = backend
        .split_once('-')
        .expect("registered backend has a language");
    let golden_dir = Path::new("tests/golden").join(language).join(backend);
    let update_hint = format!(
        "UPDATE_GOLDEN=1 cargo test --workspace --test snapshots {}::",
        backend.replace('-', "_")
    );
    for &(name, fixture, use_vp, settings) in cases {
        let (mut config, transport) = if let Some(rel_path) = settings.strip_prefix("@file:") {
            let profile = root.join(rel_path);
            let parsed = ConfigLoader::load_from_file(&profile)
                .unwrap_or_else(|error| panic!("could not load {}: {error}", profile.display()));
            (
                parsed
                    .generators
                    .get(&generator_type)
                    .cloned()
                    .unwrap_or_default(),
                parsed.transport,
            )
        } else {
            let (mut config, overrides) =
                if let Some(overrides) = settings.strip_prefix("@rust-union-policies\n") {
                    let profile = root.join("tests/generated-clients/rust/union-policies.toml");
                    let text = std::fs::read_to_string(&profile).unwrap_or_else(|error| {
                        panic!("could not read {}: {error}", profile.display())
                    });
                    let table = text
                        .parse::<Table>()
                        .expect("valid Rust union policy profile");
                    (
                        table[backend]
                            .as_table()
                            .expect("Rust union policy profile for backend")
                            .clone(),
                        overrides,
                    )
                } else {
                    (Table::new(), settings)
                };
            let overrides = overrides.parse::<Table>().unwrap_or_else(|error| {
                panic!("invalid generator settings for {backend}/{name}: {error}")
            });
            assert!(
                !overrides.contains_key("toolchain"),
                "declare the toolchain in the mode column: {backend}/{name}"
            );
            config.extend(overrides);
            (config, TransportConfig::default())
        };
        if use_vp {
            config.insert("toolchain".into(), "vp".into());
        }
        run_golden_test(
            &G::from_golden(config, transport),
            &golden_dir,
            name,
            fixture,
            &update_hint,
        );
    }
}
