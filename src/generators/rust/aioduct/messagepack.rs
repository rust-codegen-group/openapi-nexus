//! MessagePack wire-format and HTTP media-type emission for the `rust-aioduct`
//! target.

mod http;
mod wire;

use sigil_stitch::type_name::TypeName;

pub(super) use http::{
    http_accept_for_operation, http_content_type, http_request_body, http_response_body,
};
pub(super) use wire::emit_files;

use crate::generators::type_application;

fn result(value: TypeName) -> TypeName {
    type_application(
        TypeName::primitive("Result"),
        vec![value, TypeName::primitive("Error")],
    )
}
