//! Reuse a single dictionary when every candidate is a transparent map wrapper
//! and structural selection proves its integer payload can be decoded exactly.

use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::{CodeBlock, TypeName, sigil_quote};

use super::super::emit_models::rust_model_type;
use crate::generators::union_match::{JsonShape, UnionMemberMatch};
use crate::ir::types::{IrSchemaKind, IrSpec, IrTypeExpr};

pub(in super::super) struct IntegerMap<'a> {
    accessor: &'static str,
    domains: Vec<Vec<&'a serde_json::Number>>,
}

impl<'a> IntegerMap<'a> {
    pub(in super::super) fn plan(
        members: &'a [UnionMemberMatch],
        count: usize,
        ir: &IrSpec,
    ) -> Option<Self> {
        if members.len() != count {
            return None;
        }
        let mut accessor = None;
        let mut domains = Vec::with_capacity(count);
        for (index, member) in members.iter().enumerate() {
            let (IrTypeExpr::Named(name), JsonShape::Map(inner)) =
                (&member.type_expr, &member.shape)
            else {
                return None;
            };
            let IrSchemaKind::Object(object) = &ir.schemas.get(name)?.kind else {
                return None;
            };
            if member.fallback || member.source_index != index || !object.properties.is_empty() {
                return None;
            }
            // A finite literal alone would also match an integral float. The
            // ordinary integer guard must exclude it before we can use as_i64.
            let JsonShape::AllOf(parts) = inner.as_ref() else {
                return None;
            };
            let [JsonShape::Number { integer: true }, finite] = parts.as_slice() else {
                return None;
            };
            let literals = if let JsonShape::AnyOf(values) = finite {
                values.as_slice()
            } else {
                std::slice::from_ref(finite)
            };
            let numbers = literals
                .iter()
                .map(|literal| {
                    let JsonShape::Literal(serde_json::Value::Number(number)) = literal else {
                        return None;
                    };
                    Some(number)
                })
                .collect::<Option<Vec<_>>>()?;
            // Out-of-range matches must still run the selected member decoder
            // and surface its error, not turn into a failed structural match.
            let ty = rust_model_type(object.additional_properties.as_ref()?);
            let method = if ty == TypeName::primitive("i64") && numbers.iter().all(|n| n.is_i64()) {
                "as_i64"
            } else if ty == TypeName::primitive("u64") && numbers.iter().all(|n| n.is_u64()) {
                "as_u64"
            } else {
                return None;
            };
            if numbers.is_empty() || *accessor.get_or_insert(method) != method {
                return None;
            }
            domains.push(numbers);
        }
        Some(Self {
            accessor: accessor?,
            domains,
        })
    }

    pub(in super::super) fn read(&self, unmatched: &str) -> Result<CodeBlock, SigilStitchError> {
        sigil_quote!(RustLang {
            let additional_properties = crate::serde_runtime::read_union_map(
                deserializer, $S(unmatched),
                |value| if let serde_json::Value::Object(map) = value { Some(map) } else { None },
                |value| value.$N(self.accessor)(),
            )?;
        })
    }

    pub(in super::super) fn condition(&self, index: usize) -> Result<CodeBlock, SigilStitchError> {
        let numbers = &self.domains[index];
        sigil_quote!(RustLang {
            additional_properties.values().all(|item| matches!(*item, $for(number in numbers; separator = " | ") { $L(number.to_string()) }))
        })
    }
}
