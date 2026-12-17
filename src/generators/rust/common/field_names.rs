//! Allocate unescaped field identifiers in declaration order. `FieldSpec` and
//! `$N` own the final Rust spelling, including raw identifiers such as `r#box`.

use std::collections::HashSet;

use heck::ToSnakeCase;
use sigil_stitch::lang::rust::Rust;
use unicode_normalization::UnicodeNormalization;

#[derive(Default)]
pub(crate) struct FieldNames {
    lang: Rust,
    used: HashSet<String>,
}

impl FieldNames {
    pub(crate) fn for_record(has_additional_properties: bool) -> Self {
        let mut names = Self::default();
        if has_additional_properties {
            names.used.insert("additional_properties".into());
        }
        names
    }

    pub(crate) fn allocate(&mut self, wire: &str) -> String {
        let mut stem: String = wire.to_snake_case().nfc().collect();
        if !self.lang.is_usable_field_name(&stem) {
            // Some keywords cannot be raw identifiers. Empty, numeric and
            // other invalid stems also need a valid, deterministic fallback.
            stem = [format!("{stem}_"), format!("field_{stem}")]
                .into_iter()
                .find(|name| self.lang.is_usable_field_name(name))
                .unwrap_or_else(|| "field".into());
        }
        if self.used.insert(stem.clone()) {
            return stem;
        }
        let base = stem.trim_end_matches('_');
        for i in 2.. {
            let name = format!("{base}_{i}");
            if self.used.insert(name.clone()) {
                return name;
            }
        }
        unreachable!()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocates_usable_distinct_names_before_keyword_escaping() {
        let mut names = FieldNames::for_record(true);
        let fields = [
            "box",
            "try",
            "self",
            "self_",
            "self-2",
            "additionalProperties",
            "42",
            "_",
            "a-b",
            "a_b",
        ];
        let allocated = fields.map(|wire| names.allocate(wire));
        assert_eq!(
            allocated,
            [
                "box",
                "try",
                "self_",
                "self_2",
                "self_2_2",
                "additional_properties_2",
                "field_42",
                "field_",
                "a_b",
                "a_b_2"
            ]
        );
        assert!(
            allocated
                .iter()
                .all(|s| Rust::new().is_usable_field_name(s))
        );
    }
}
