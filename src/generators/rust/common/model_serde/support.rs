//! Crate-local Serde runtime module emitted at `src/serde_runtime.rs`
//! only when at least one model needs cold-path buffering, prefix replay,
//! overlapping-intersection map merging or specialized union storage.

use super::super::config::RustMapType;
use crate::codegen::traits::file_writer::FileInfo;
use crate::ir::types::{IrObject, IrOperation, IrProperty, IrTypeExpr};

/// Relative path of the private crate-local Serde support module.
pub(crate) const SERDE_RUNTIME_PATH: &str = "src/serde_runtime.rs";

const BUF_CORE: &str = include_str!("buf_core.rs.txt");
const BUF_JSON_NUMBER: &str = include_str!("buf_json_number.rs.txt");
const BUF_PURE_NUMBER: &str = include_str!("buf_pure_number.rs.txt");
const BUF_INTERNAL_TAG: &str = include_str!("buf_internal_tag.rs.txt");
const BUF_REJECT_TAG: &str = include_str!("buf_reject_tag.rs.txt");
const BUF_MERGE: &str = include_str!("buf_merge.rs.txt");
const UNION_FIRST_KEY: &str = include_str!("union_first_key.rs.txt");
const UNION_FIELDS: &str = include_str!("union_fields.rs.txt");
const UNION_MAP: &str = include_str!("union_map.rs.txt");

/// Tracks dependencies and private runtime helpers used by emitted models.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SerdeSupportUsage {
    pub(crate) dictionary: bool,
    pub(crate) nullable: bool,
    pub(crate) deserialize_optional: bool,
    pub(crate) needs_serde_json: bool,
    pub(crate) buf_value: bool,
    pub(crate) internal_tag: bool,
    pub(crate) reject_tag: bool,
    pub(crate) buf_merge: bool,
    pub(crate) union_fields: bool,
    pub(crate) union_map: bool,
    pub(crate) ordered_union_value: bool,
}

impl SerdeSupportUsage {
    /// Named types account for their own dependencies when emitted. Only inline
    /// `Any` and union representations lower to `serde_json::Value` directly.
    pub(crate) fn note_type(&mut self, expr: &IrTypeExpr) {
        match expr {
            IrTypeExpr::Any | IrTypeExpr::Union(_) => self.needs_serde_json = true,
            IrTypeExpr::Nullable(inner) => {
                self.nullable = true;
                self.note_type(inner);
            }
            IrTypeExpr::Map(inner) => {
                self.dictionary = true;
                self.note_type(inner);
            }
            IrTypeExpr::Array(inner)
            | IrTypeExpr::ScalarEnum {
                representation: inner,
                ..
            } => self.note_type(inner),
            IrTypeExpr::Named(_)
            | IrTypeExpr::Primitive(_)
            | IrTypeExpr::StringLiteral(_)
            | IrTypeExpr::StringEnum(_) => {}
        }
    }

    pub(crate) fn note_property(&mut self, property: &IrProperty) {
        self.nullable |= property.nullable;
        self.note_type(&property.type_expr);
    }

    pub(crate) fn note_record(&mut self, object: &IrObject) {
        for property in object.properties.values() {
            self.note_property(property);
        }
        if let Some(additional) = &object.additional_properties {
            self.dictionary = true;
            self.note_type(additional);
        }
    }

    /// Inline HTTP types can need the public wrapper without any model file.
    pub(crate) fn note_operation(&mut self, op: &IrOperation) {
        for param in &op.parameters {
            self.note_type(&param.type_expr);
        }
        if let Some(body) = &op.request_body {
            for expr in body.content.values() {
                self.note_type(expr);
            }
        }
        for response in &op.responses {
            for expr in response
                .content
                .values()
                .chain(response.item_content.values())
            {
                self.note_type(expr);
            }
            for header in response.headers.values() {
                self.note_type(&header.type_expr);
            }
        }
    }

    pub(crate) fn need_buf_value(&mut self) {
        self.buf_value = true;
    }

    pub(crate) fn need_internal_tag(&mut self) {
        self.buf_value = true;
        self.internal_tag = true;
    }

    pub(crate) fn need_reject_tag(&mut self) {
        self.need_internal_tag();
        self.reject_tag = true;
    }

    pub(crate) fn need_buf_merge(&mut self) {
        self.buf_value = true;
        self.buf_merge = true;
    }

    pub(crate) fn needs_runtime(&self) -> bool {
        self.buf_value || self.union_fields || self.union_map || self.ordered_union_value
    }

    /// The error variants and parser must agree without adding a JSON dependency.
    pub(crate) fn pure_number_replay(&self, transport_uses_json: bool) -> bool {
        self.buf_value && !transport_uses_json && !self.needs_serde_json
    }

    /// Render `src/serde_runtime.rs` if any helper was requested.
    pub(crate) fn build_file(
        &self,
        header: &str,
        transport_uses_json: bool,
        map_type: RustMapType,
    ) -> Option<FileInfo> {
        if !self.needs_runtime() {
            return None;
        }
        let mut content = String::from(header);
        if self.buf_value {
            // Use the same float parser as a streaming JSON field whenever the
            // crate already depends on serde_json. Never add it just for replay.
            content.push_str(if self.pure_number_replay(transport_uses_json) {
                BUF_PURE_NUMBER
            } else {
                BUF_JSON_NUMBER
            });
            content.push('\n');
            content.push_str(BUF_CORE);
        }
        if self.internal_tag {
            content.push('\n');
            content.push_str(BUF_INTERNAL_TAG);
        }
        if self.reject_tag {
            content.push('\n');
            content.push_str(BUF_REJECT_TAG);
        }
        if self.buf_merge {
            content.push('\n');
            content.push_str(if self.dictionary && map_type == RustMapType::BTreeMap {
                "const SORT_MERGED_KEYS: bool = true;\n\n"
            } else {
                "const SORT_MERGED_KEYS: bool = false;\n\n"
            });
            content.push_str(BUF_MERGE);
        }
        if self.union_fields || self.union_map || self.ordered_union_value {
            if self.buf_value {
                content.push('\n');
            }
            content.push_str(UNION_FIRST_KEY);
            content.push('\n');
            content.push_str(match map_type {
                RustMapType::HashMap => "const UNION_VALUE: std::marker::PhantomData<serde_json::Value> = std::marker::PhantomData;\n",
                RustMapType::IndexMap | RustMapType::BTreeMap => include_str!("union_value.rs.txt"),
            });
        }
        if self.union_fields {
            content.push('\n');
            content.push_str(UNION_FIELDS);
        }
        if self.union_map {
            content.push('\n');
            content.push_str(map_type.dictionary_runtime());
            content.push('\n');
            content.push_str(UNION_MAP);
        }
        Some(FileInfo::project(SERDE_RUNTIME_PATH.to_owned(), content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn union_only_runtime_starts_directly_after_the_header() {
        let usage = SerdeSupportUsage {
            union_fields: true,
            ..Default::default()
        };
        for header in ["", "// SDK\n\n"] {
            let file = usage
                .build_file(header, true, RustMapType::HashMap)
                .unwrap();
            let (prefix, _) = file.content.split_once(UNION_FIRST_KEY).unwrap();
            assert_eq!(prefix, header);
        }
    }
}
