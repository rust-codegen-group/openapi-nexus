//! Golden file tests for Rust ureq generator
//!
//! These tests compare generated Rust code against known-good golden files.
//! To update golden files after intentional changes, run:
//!   just golden-rust::update-ureq

use openapi_nexus::generators::rust::ureq::RustUreqCodeGenerator;

use crate::support;

type GoldenGenerator = RustUreqCodeGenerator;
include!(concat!(env!("OUT_DIR"), "/golden_cases_rust_ureq.rs"));
