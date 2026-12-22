mod additional_properties;
mod emit_api;
mod emit_api_values;
mod emit_models;
pub mod httpx;
mod messagepack;
mod operation_names;
mod project_files;
pub mod requests;
mod response_headers;
mod tagged_wire;
mod type_names;
mod value;
mod wire_matching;

use crate::codegen::traits::file_writer::FileInfo;
use crate::config::TransportConfig;
use crate::generators::GeneratorError;
use crate::generators::messagepack::ExportPlan;
use crate::generators::request_inputs::plan_multipart_request_inputs;
use crate::ir::types::IrSpec;

use self::emit_api::Transport;
use self::tagged_wire::TaggedUnionStrategy;
use self::value::{UntaggedUnionStrategy, ValuePlan};

const PYTHON_LINE_LENGTH: usize = 100;

fn generate(
    ir: &IrSpec,
    package_name: &str,
    transport: &TransportConfig,
    backend: Transport,
    untagged: UntaggedUnionStrategy,
    tagged: TaggedUnionStrategy,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let wire_ir = crate::generators::messagepack::wire_models(ir, transport);
    let plan = ExportPlan::build(&wire_ir, transport)?;
    let header = project_files::render_file_header(&ir.info);
    let mut files = Vec::new();
    let mut dependencies = Vec::new();
    if let Some(plan) = plan {
        files.extend(messagepack::files(&plan, package_name, &header)?);
        dependencies.extend(messagepack::dependencies(&plan));
    }
    if !transport.http.enabled {
        files.extend(project_files::package_files(
            &ir.info,
            package_name,
            &header,
            &dependencies,
            std::iter::empty(),
        ));
        return Ok(files);
    }

    let request_inputs = plan_multipart_request_inputs(ir);
    let values = ValuePlan::with_strategies(ir, untagged, tagged);
    files.extend(emit_models::generate_model_files_with_plan(
        ir,
        &header,
        &request_inputs,
        &values,
    )?);
    files.extend(emit_api::generate_api_files_with_plan(
        ir,
        &header,
        &request_inputs,
        &values,
        backend,
    )?);
    let uploads = request_inputs.has_uploads();
    match backend {
        Transport::Httpx => {
            files.extend(httpx::runtime::runtime_files(&header, uploads));
            dependencies.push("httpx>=0.27");
        }
        Transport::Requests => {
            files.extend(requests::runtime::runtime_files(&header, uploads));
            dependencies.push("requests>=2.32");
        }
    }
    files.extend(project_files::generate_project_files(
        &ir.info,
        package_name,
        &header,
        &ir.schemas,
        &ir.operations,
        request_inputs.models(),
        uploads,
        &dependencies,
        values.tagged.exports(),
    ));
    Ok(files)
}
