pub mod config;
pub mod emit_api;
pub mod emit_models;
pub(super) mod field_names;
mod matching;
pub(super) mod messagepack;
pub(crate) mod model_serde;
pub mod project_files;
mod record_shape;
pub(crate) mod runtime;
mod tagged_wire;
pub(super) mod transport;
mod union;
pub(super) mod websocket;
mod wire_matching;

/// Concrete transport implementation used by the SDK and its error sources.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RustBackend {
    Aioduct,
    Reqwest,
    Ureq,
}
