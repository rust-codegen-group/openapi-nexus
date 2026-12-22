//! Keep OpenAPI names as data and Rust parameter references as identifiers.

use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::sigil_quote;

use super::{ParamBinding, parameter_value};
use crate::ir::types::IrTypeExpr;

impl ParamBinding<'_> {
    pub(in crate::generators::rust) fn is_array(&self) -> bool {
        matches!(
            parameter_value(self.param).representation(),
            IrTypeExpr::Array(_)
        )
    }

    /// Use the same comma-separated representation for paths, form queries and headers.
    pub(in crate::generators::rust) fn text(
        &self,
        name: &str,
    ) -> Result<CodeBlock, SigilStitchError> {
        if self.is_array() {
            sigil_quote!(RustLang {
                $N(name).iter().map(ToString::to_string).collect::<Vec<_>>().join(",")
            })
        } else {
            sigil_quote!(RustLang { $N(name).to_string() })
        }
    }

    pub(in crate::generators::rust) fn when_present(
        &self,
        local: &str,
        emit: impl FnOnce(&str) -> Result<CodeBlock, SigilStitchError>,
    ) -> Result<CodeBlock, SigilStitchError> {
        let name = self.var_name.as_str();
        if !self.is_optional {
            return emit(name);
        }
        let body = emit(local)?;
        sigil_quote!(RustLang {
            if let Some($N(local)) = &$N(name) {
                $C(body)
            }
        })
    }
}

/// Append a form-encoded query before constructing the async request. An entirely
/// omitted query must not introduce a trailing question mark.
pub(in crate::generators::rust) fn append_query(
    params: &[ParamBinding<'_>],
) -> Result<CodeBlock, SigilStitchError> {
    let mut block = CodeBlock::builder();
    if params.is_empty() {
        return block.build();
    }
    block.add_code(sigil_quote!(RustLang {
        let mut query_parts: Vec<(&str, String)> = Vec::new();
    })?);
    for param in params {
        let key = param.param.name.as_str();
        block.add_code(param.when_present("v", |name| {
            let value = param.text(name)?;
            sigil_quote!(RustLang { query_parts.push(($S(key), $C(value))); })
        })?);
    }
    let has_query = sigil_quote!(Rust { !query_parts.is_empty() })?;
    block.add_code(sigil_quote!(Rust {
        if $C(has_query) {
            let qs = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(query_parts).finish();
            path = format!("{}?{}", path, qs);
        }
    })?);
    block.build()
}

/// The transport owns the header setter, including borrowing and fallibility.
pub(in crate::generators::rust) fn headers(
    params: &[ParamBinding<'_>],
    set: impl Fn(&str, CodeBlock) -> Result<CodeBlock, SigilStitchError>,
) -> Result<CodeBlock, SigilStitchError> {
    let mut block = CodeBlock::builder();
    for param in params {
        block.add_code(param.when_present("v", |name| set(&param.param.name, param.text(name)?))?);
    }
    block.build()
}
