//! Golden file tests for Python httpx generator
//!
//! These tests compare generated Python code against known-good golden files.
//! To update golden files after intentional changes, run:
//!   just golden-python::update-httpx

use openapi_nexus::generators::python::httpx::PythonHttpxCodeGenerator;

use crate::support;

type GoldenGenerator = PythonHttpxCodeGenerator;
include!(concat!(env!("OUT_DIR"), "/golden_cases_python_httpx.rs"));
