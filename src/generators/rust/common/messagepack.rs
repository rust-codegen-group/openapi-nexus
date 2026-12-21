//! MessagePack wire-format and HTTP media-type emission shared by all Rust
//! generators (`rust-aioduct`, `rust-reqwest`, `rust-ureq`).

pub(in crate::generators::rust) mod error;
mod http;
mod wire;

use sigil_stitch::type_name::TypeName;

pub(in crate::generators::rust) use http::{
    HttpHeaderStyle, http_accept_header, http_content_type, http_request_body,
    http_request_payload, http_response_body,
};
pub(in crate::generators::rust) use wire::emit_files;

use crate::generators::type_application;

fn result(value: TypeName) -> TypeName {
    type_application(
        TypeName::primitive("Result"),
        vec![value, TypeName::primitive("Error")],
    )
}
