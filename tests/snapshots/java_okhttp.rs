//! Golden file tests for Java OkHttp generator
//!
//! These tests compare generated Java code against known-good golden files.
//! To update golden files after intentional changes, run:
//!   just golden-java::update

use openapi_nexus::generators::java::okhttp::JavaOkhttpCodeGenerator;

use crate::support;

type GoldenGenerator = JavaOkhttpCodeGenerator;
include!(concat!(env!("OUT_DIR"), "/golden_cases_java_okhttp.rs"));
