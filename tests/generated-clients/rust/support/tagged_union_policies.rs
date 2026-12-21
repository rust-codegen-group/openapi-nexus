use serde_json::{Value, json};

macro_rules! typed_cases {
    ($module:ident, $client:ident) => {
        mod $module {
            use super::*;
            use $client::models::*;
            use $client::runtime::Nullable;

            #[test]
            fn option_model_keeps_boolean_fields_and_label_aliases() {
                for input in [
                    r#"{"enabled":false,"kind":"toggle"}"#,
                    r#"{"kind":"flag","enabled":true}"#,
                    r#"{"kind":"limit","count":-1}"#,
                ] {
                    let model: $client::models::Option = serde_json::from_str(input).unwrap();
                    let wire: Value = serde_json::from_str(input).unwrap();
                    assert_eq!(serde_json::to_value(model).unwrap(), wire);
                }
                for input in [
                    r#"{"kind":"flag","enabled":0}"#,
                    r#"{"kind":"limit","count":2147483648}"#,
                ] {
                    assert!(serde_json::from_str::<$client::models::Option>(input).is_err());
                }
            }

            #[test]
            fn composed_selection_checks_the_whole_object_in_any_key_order() {
                for input in [
                    r#"{"count":1,"label":"a","kind":"alpha"}"#,
                    r#"{"kind":"alpha_alt","kind":"alpha","label":"a","count":1}"#,
                    r#"{"kind":"alpha","label":false,"label":"a","count":1,"extra":[1]}"#,
                ] {
                    let selected = serde_json::from_str::<ComposedTagged>(input).unwrap();
                    assert!(matches!(selected, ComposedTagged::Alpha(_)));
                    assert_eq!(serde_json::to_value(selected).unwrap(),json!({"kind":"alpha","label":"a","count":1}));
                }
                let other = r#"{"kind":"alpha","kind":"beta","label":"b","count_extra":2}"#;
                let selected = serde_json::from_str::<ComposedTagged>(other).unwrap();
                assert!(matches!(selected, ComposedTagged::Beta { .. }));
                assert_eq!(serde_json::to_value(selected).unwrap(), json!({"kind":"beta","label":"b","count_extra":2}));
                // Projection must not move an extension ahead of the original
                // first key when serde_json preserves insertion order.
                for input in [
                    r#"{"label":"a","count":1,"kind":"alpha_alt","extra":0}"#,
                    r#"{"label":"a","count":1,"kind":"alpha_alt"}"#,
                    r#"{"label":"a","count":0,"extra":1,"count":1,"kind":"alpha_alt"}"#,
                ] {
                    let mut wire: Value = serde_json::from_str(input).unwrap();
                    wire.as_object_mut().unwrap().remove("kind");
                    let selected = serde_json::from_str::<ComposedTagged>(input).unwrap();
                    let ComposedTagged::AlphaAlt { payload, .. } = selected else {
                        panic!("expected the projected branch");
                    };
                    assert_eq!(payload.to_string(), wire.to_string());
                }
                for invalid in [
                    r#"{"kind":"alpha","count":1}"#,
                    r#"{"kind":"alpha","count":1,"label":null}"#,
                    r#"{"kind":"alpha","count":18446744073709551615,"label":"a"}"#,
                    r#"{"kind":"alpha","count":1,"label":"a","kind":"alpha_other"}"#,
                ] {
                    assert!(serde_json::from_str::<ComposedTagged>(invalid).is_err(), "{invalid}");
                }
            }

            #[test]
            fn inferred_tagged_union_preserves_original_tag_spelling_and_presence() {
                for wire in [
                    json!({"label": "a"}),
                    json!({"type": "variant_a", "label": "a"}),
                    json!({"type": "variant_b_v1", "label": "b"}),
                    json!({"type": "variant_b_v2", "label": "b"}),
                ] {
                    let model: TaggedChoice = serde_json::from_value(wire.clone())
                        .unwrap_or_else(|error| panic!("{wire}: {error}"));
                    assert_eq!(serde_json::to_value(model).unwrap(), wire);
                }
            }

            #[test]
            fn tagged_selection_keeps_composed_owner_and_validates_local_dictionary_keys() {
                for wire in [
                    json!({"kind": "alpha", "label": "a", "count": 1}),
                    json!({"kind": "alpha_alt", "label": "a", "count": 1}),
                    json!({"kind": "beta", "label": "b", "count_extra": 2}),
                    json!({"kind": null, "label": "b", "count_extra": 2}),
                ] {
                    let composed: ComposedTagged = serde_json::from_value(wire.clone()).unwrap();
                    if wire["kind"].is_null() {
                        assert!(matches!(composed, ComposedTagged::Beta { discriminator: Nullable::Null, .. }));
                    }
                    assert_eq!(serde_json::to_string(&composed).unwrap().matches("\"kind\"").count(), 1);
                    assert_eq!(serde_json::to_value(composed).unwrap(), wire);
                    let nested: NestedTagged = serde_json::from_value(wire.clone()).unwrap();
                    assert!(matches!(nested, NestedTagged::ComposedTagged(_)));
                    assert_eq!(serde_json::to_value(nested).unwrap(), wire);
                }
                for wire in [
                    json!({"label": "a", "count": 1}),
                    json!({"kind": "alpha_other", "label": "a", "count": 1}),
                    json!({"kind": "beta", "label": "b", "count_extra": "wrong"}),
                ] {
                    assert!(serde_json::from_value::<ComposedTagged>(wire.clone()).is_err(), "{wire}");
                    assert!(serde_json::from_value::<NestedTagged>(wire.clone()).is_err(), "{wire}");
                }
            }

            #[test]
            fn serialization_rejects_a_payload_owned_tag_outside_its_composed_domain() {
                let value = ComposedTagged::Alpha(ComposedTaggedAlpha {
                    tagged_base: TaggedBase { kind: "alpha_alt".into(), label: "value".into() },
                    tagged_extra: TaggedExtra { count: 1 },
                });
                let error = serde_json::to_value(value).unwrap_err();
                assert!(error.to_string().contains("does not match inferred tagged union branch Alpha"), "{error}");
            }

            #[test]
            fn promoted_inline_tagged_union_keeps_nested_wire_eligibility() {
                for wire in [json!({"label": "beta", "scope": "s"}), json!({"kind": "a", "label": "alpha", "scope": "s"})] {
                    let model: InlineTagged = serde_json::from_value(wire.clone()).unwrap();
                    assert_eq!(serde_json::to_value(model).unwrap(), wire);
                }
                for invalid in [json!({"kind": "a", "label": "beta", "scope": "s"}), json!({"label": "beta"})] {
                    assert!(serde_json::from_value::<InlineTagged>(invalid).is_err());
                }
            }

            #[test]
            fn required_nullable_payload_property_survives_selected_codec() {
                for (wire, expected) in [
                    (json!({"kind": "alpha_alt", "label": "a", "nullable_count": null}), Nullable::Null),
                    (json!({"kind": "alpha", "label": "a", "nullable_count": 3}), Nullable::Value(3)),
                ] {
                    let model: NullableTagged = serde_json::from_value(wire.clone()).unwrap();
                    let NullableTagged::Alpha { payload, .. } = &model else {
                        panic!("expected the typed Alpha branch");
                    };
                    assert_eq!(payload.nullable_count, expected);
                    assert_eq!(serde_json::to_value(model).unwrap(), wire);
                }
                assert!(serde_json::from_value::<NullableTagged>(json!({
                    "kind": "alpha", "label": "a"
                })).is_err());
            }

            #[test]
            fn nested_same_tag_reaches_selected_payload_codec_once() {
                for wire in [
                    json!({"kind": "alpha_alt", "label": "a"}),
                    json!({"kind": "beta", "count": 2}),
                    json!({"kind": "gamma", "text": "g"}),
                ] {
                    let model: NestedOuter = serde_json::from_value(wire.clone()).unwrap();
                    if wire["kind"] != "gamma" {
                        let NestedOuter::Alpha(inner) = &model else {
                            panic!("expected the typed nested union branch");
                        };
                        assert!(match &wire["kind"] {
                            Value::String(tag) if tag == "beta" => matches!(inner, NestedInner::Beta { .. }),
                            _ => matches!(inner, NestedInner::Alpha { .. }),
                        });
                    }
                    let encoded = serde_json::to_string(&model).unwrap();
                    assert_eq!(encoded.matches("\"kind\"").count(), 1);
                    assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap(), wire);
                }
            }

            #[test]
            fn absent_tag_selects_using_finite_payload_constraints() {
                let wire = json!({"label": "b"});
                let value: AmbiguousTagged = serde_json::from_value(wire.clone()).unwrap();
                assert!(matches!(value, AmbiguousTagged::Beta { .. }));
                assert_eq!(serde_json::to_value(value).unwrap(), wire);
            }

        }
    };
}

typed_cases!(first_match, rust_tagged_first_match);
typed_cases!(strict, rust_tagged_strict);

#[test]
fn tagged_union_strategy_is_independent_and_preserves_a_raw_escape_hatch() {
    let wire = json!({"label": "both"});
    let first: rust_tagged_first_match::models::AmbiguousTagged =
        serde_json::from_value(wire.clone()).unwrap();
    assert!(matches!(
        first,
        rust_tagged_first_match::models::AmbiguousTagged::Alpha { .. }
    ));
    assert_eq!(serde_json::to_value(first).unwrap(), wire);
    let error = serde_json::from_value::<rust_tagged_strict::models::AmbiguousTagged>(wire.clone())
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("ambiguous inferred tagged union"),
        "{error}"
    );
    for wire in [wire, json!({"kind": "unknown"}), Value::Null] {
        let value: rust_tagged_raw::models::AmbiguousTagged =
            serde_json::from_value(wire.clone()).unwrap();
        let rust_tagged_raw::models::AmbiguousTagged::Raw(raw) = &value;
        assert_eq!(raw, &wire);
        assert_eq!(serde_json::to_value(value).unwrap(), wire);
    }
}
