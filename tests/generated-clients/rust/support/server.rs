//! Local HTTP fixtures shared by the generated-client integration tests.

mod capturing_server;
mod incomplete_body_server;
pub mod msgpack_wire;
mod one_response_server;

pub use capturing_server::{CapturedRequest, spawn_capturing_server};
pub use incomplete_body_server::{
    spawn_incomplete_body_server, spawn_incomplete_success_body_server,
};
pub use one_response_server::spawn_one_response_server;
