//! Source-name stems for operation parameters. The original key never passes
//! through this conversion. Each backend owns its keywords and method scope.

use heck::{ToLowerCamelCase, ToSnakeCase};
use unicode_ident::{is_xid_continue, is_xid_start};
use unicode_normalization::UnicodeNormalization;

pub(crate) fn camel_stem(wire: &str) -> String {
    stem(wire, str::to_lower_camel_case, "arg", "arg")
}

pub(crate) fn snake_stem(wire: &str) -> String {
    stem(wire, str::to_snake_case, "param", "param_")
}

fn stem(wire: &str, case: fn(&str) -> String, fallback: &str, prefix: &str) -> String {
    // Normalize before word splitting: a decomposed accent is not a separator.
    let name = if wire.is_ascii() {
        case(wire)
    } else {
        case(&wire.nfc().collect::<String>())
    };
    if name.is_empty() || !name.chars().all(is_xid_continue) {
        fallback.to_owned()
    } else if name.starts_with(is_xid_start) {
        name
    } else {
        format!("{prefix}{name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems_are_identifiers_before_keyword_and_collision_handling() {
        for (wire, camel, snake) in [
            ("record-key", "recordKey", "record_key"),
            ("2fa", "arg2fa", "param_2fa"),
            ("!!!", "arg", "param"),
            ("cafe\u{301}", "café", "café"),
            ("type", "type", "type"),
        ] {
            assert_eq!(camel_stem(wire), camel);
            assert_eq!(snake_stem(wire), snake);
        }
    }
}
