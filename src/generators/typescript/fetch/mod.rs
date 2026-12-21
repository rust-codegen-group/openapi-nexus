pub mod codegen;
mod composition;
pub mod config;
mod layout;
mod matching;
mod messagepack;
mod plan;
pub mod project_files;
pub mod sigil_emit;
pub mod sigil_emit_api;
mod tagged;
mod tagged_fields;
mod wire_matching;

pub use codegen::TypeScriptFetchCodeGenerator;
pub use config::{TypeScriptFetchConfig, TypeScriptModule};
