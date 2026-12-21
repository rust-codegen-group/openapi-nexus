use rust_model_fields::models::{
    Adjacent, Base, Derived, Extended, OpenRecord, Payload, RequiredExtended, Restricted,
    SharedItems, VariantA,
};
use rust_model_fields::runtime::{Nullable, OptionalNullable};
use serde_json::{Value, from_value, json, to_value};

#[test]
fn sorted_choices_round_trip_even_when_a_marker_key_becomes_first() {
    // This target runs without the IndexMap client's preserve_order feature.
    use rust_btree_maps::models::InputChoice;
    let input = r#"{"choices":{"z":"first","$serde_json::private::Number":"1"}}"#;
    let selected: InputChoice = serde_json::from_str(input).unwrap();
    let wire = serde_json::to_string(&selected).unwrap();
    assert_eq!(
        wire,
        r#"{"choices":{"$serde_json::private::Number":"1","z":"first"}}"#
    );
    let decoded: InputChoice = serde_json::from_str(&wire).unwrap();
    assert_eq!(serde_json::to_string(&decoded).unwrap(), wire);
    let singleton = r#"{"choices":{"$serde_json::private::Number":"1"}}"#;
    let decoded: InputChoice = serde_json::from_str(singleton).unwrap();
    assert_eq!(serde_json::to_string(&decoded).unwrap(), singleton);
    for number in ["1.5", "18446744073709551616"] {
        assert!(serde_json::from_str::<InputChoice>(number).is_err());
    }
}

#[test]
fn optional_fields_preserve_explicit_null_only_when_nullable() {
    for (wire, expected) in [
        (json!({}), OptionalNullable::Missing),
        (json!({"value": null}), OptionalNullable::Null),
        (
            json!({"value": "present"}),
            OptionalNullable::Value("present".to_string()),
        ),
    ] {
        let base: Base = from_value(wire.clone()).unwrap();
        assert_eq!(base.value, expected);
        assert_eq!(to_value(base).unwrap(), wire);

        let extended: Extended = from_value(wire.clone()).unwrap();
        assert_eq!(extended.base_alias.value, expected);
        assert_eq!(to_value(extended).unwrap(), wire);
    }
}

#[test]
fn optional_fields_reject_null_when_non_nullable() {
    assert!(from_value::<Base>(json!({"note": null})).is_err());
    assert!(from_value::<Extended>(json!({"note": null})).is_err());
    assert!(from_value::<Extended>(json!({"try": null})).is_err());
}

#[test]
fn missing_is_not_a_standalone_json_value() {
    assert!(to_value(OptionalNullable::<String>::Missing).is_err());
}

#[test]
fn borrowing_and_mapping_do_not_change_presence() {
    // A missing field does not need a default instance of its payload.
    let missing = OptionalNullable::<VariantA>::default();
    assert!(missing.as_ref().map(|v| &v.label).is_missing());
    let mut null = OptionalNullable::<String>::Null;
    assert!(null.as_mut().map(|s| s.len()).is_null());
    let mut value = Nullable::Value(String::from("a"));
    value.as_mut().map(|s| s.push('b'));
    assert_eq!(value.as_ref().map(String::as_str), Nullable::Value("ab"));
    assert_eq!(to_value(value).unwrap(), json!("ab"));
}

#[test]
fn open_record_distinguishes_missing_arrays_null_items_and_nullable_extra_values() {
    for (wire, labels) in [
        (
            json!({"revision": null, "flag": null}),
            OptionalNullable::Missing,
        ),
        (
            json!({"revision": null, "flag": null, "labels": null}),
            OptionalNullable::Null,
        ),
        (
            json!({"revision": null, "flag": null, "labels": [null, "one"]}),
            OptionalNullable::Value(vec![Nullable::Null, Nullable::Value("one".to_string())]),
        ),
    ] {
        let record: OpenRecord = from_value(wire.clone()).unwrap();
        assert_eq!(record.revision, Nullable::Null);
        assert_eq!(record.labels, labels);
        assert_eq!(record.note, None);
        assert_eq!(record.additional_properties["flag"], Nullable::Null);
        assert_eq!(to_value(record).unwrap(), wire);
    }
    assert!(from_value::<OpenRecord>(json!({"revision": 1, "note": null})).is_err());
    assert!(from_value::<OpenRecord>(json!({"flag": false})).is_err());
}

fn nullable_payload() -> Value {
    json!({
        "kind": "a",
        "value": null,
        "label": null,
        "items": null,
        "box": "first",
        "try": "second",
        "self": "third",
        "self_": "fourth"
    })
}

#[test]
fn required_nulls_are_serialized_but_absent_optional_fields_are_omitted() {
    let wire = nullable_payload();
    let object: VariantA = from_value(wire.clone()).unwrap();
    assert_eq!(object.value, Nullable::Null);
    assert_eq!(object.label, Nullable::Null);
    assert_eq!(object.items, Nullable::Null);
    assert_eq!(object.note, None);
    assert_eq!(object.when_false, OptionalNullable::Missing);
    assert_eq!(object.other_items, OptionalNullable::Missing);
    assert_eq!(to_value(object).unwrap(), wire);

    let tagged: Payload = from_value(wire.clone()).unwrap();
    assert!(matches!(
        tagged,
        Payload::A {
            value: Nullable::Null,
            label: Nullable::Null,
            items: Nullable::Null,
            note: None,
            when_false: OptionalNullable::Missing,
            other_items: OptionalNullable::Missing,
            ..
        }
    ));
    assert_eq!(to_value(tagged).unwrap(), wire);
}

#[test]
fn explicit_nulls_in_optional_one_of_and_alias_survive_plain_and_tagged_decoding() {
    let mut wire = nullable_payload();
    wire["when_false"] = Value::Null;
    wire["other_items"] = Value::Null;
    let object: VariantA = from_value(wire.clone()).unwrap();
    assert_eq!(object.when_false, OptionalNullable::Null);
    assert_eq!(object.other_items, OptionalNullable::Null);
    assert_eq!(to_value(object).unwrap(), wire);

    let tagged: Payload = from_value(wire.clone()).unwrap();
    assert!(matches!(
        tagged,
        Payload::A {
            when_false: OptionalNullable::Null,
            other_items: OptionalNullable::Null,
            ..
        }
    ));
    assert_eq!(to_value(tagged).unwrap(), wire);
}

#[test]
fn plain_and_tagged_fields_enforce_non_nullable_and_required_constraints() {
    let mut missing = nullable_payload();
    missing.as_object_mut().unwrap().remove("box").unwrap();
    assert!(from_value::<VariantA>(missing.clone()).is_err());
    assert!(from_value::<Payload>(missing).is_err());

    for (key, invalid) in [
        ("box", Value::Null),
        ("note", Value::Null),
        ("when_false", json!(false)),
        ("other_items", json!([null])),
    ] {
        let mut wire = nullable_payload();
        wire[key] = invalid;
        assert!(from_value::<VariantA>(wire.clone()).is_err(), "{key}");
        assert!(from_value::<Payload>(wire).is_err(), "{key}");
    }
}

#[test]
fn missing_required_nullable_keys_are_rejected_by_name() {
    for key in ["value", "label", "items"] {
        let mut wire = nullable_payload();
        wire.as_object_mut().unwrap().remove(key).unwrap();
        let expected = format!("missing field `{key}`");
        for error in [
            from_value::<VariantA>(wire.clone()).unwrap_err(),
            from_value::<Payload>(wire).unwrap_err(),
        ] {
            assert!(error.to_string().contains(&expected), "{error}");
        }
    }
}

#[test]
fn populated_fields_keep_keyword_and_colliding_wire_keys_distinct() {
    let mut wire = nullable_payload();
    wire["value"] = json!(1.25);
    wire["label"] = json!("text");
    wire["items"] = json!(["one"]);
    wire["note"] = json!("optional");
    wire["when_false"] = json!("no");
    wire["other_items"] = json!(["two"]);

    let object: VariantA = from_value(wire.clone()).unwrap();
    assert_eq!(object.value, Nullable::Value(1.25));
    assert_eq!(object.label, Nullable::Value("text".to_string()));
    assert_eq!(object.items, Nullable::Value(vec!["one".to_string()]));
    assert_eq!(object.note.as_deref(), Some("optional"));
    assert_eq!(object.when_false, OptionalNullable::Value("no".to_string()));
    assert_eq!(
        object.other_items,
        OptionalNullable::Value(vec!["two".to_string()])
    );
    assert_eq!(object.r#box, "first");
    assert_eq!(object.r#try, "second");
    assert_eq!(object.self_, "third");
    assert_eq!(object.self_2, "fourth");
    assert_eq!(to_value(object).unwrap(), wire);

    let tagged: Payload = from_value(wire.clone()).unwrap();
    let Payload::A {
        r#box,
        r#try,
        self_,
        self_2,
        when_false: OptionalNullable::Value(description),
        other_items: OptionalNullable::Value(other_items),
        ..
    } = &tagged
    else {
        panic!("expected the inline A variant");
    };
    assert_eq!(r#box, "first");
    assert_eq!(r#try, "second");
    assert_eq!(self_, "third");
    assert_eq!(self_2, "fourth");
    assert_eq!(description, "no");
    assert_eq!(other_items, &["two"]);
    assert_eq!(to_value(tagged).unwrap(), wire);
}

#[test]
fn all_of_can_require_a_nullable_key_without_changing_the_base() {
    for (value, expected) in [
        (Value::Null, Nullable::Null),
        (json!("present"), Nullable::Value("present".to_string())),
    ] {
        let wire = json!({"value": value, "note": "retained"});
        let derived: Derived = from_value(wire.clone()).unwrap();
        assert_eq!(derived.value, expected);
        assert_eq!(to_value(derived).unwrap(), wire);

        let wire = json!({"value": value, "note": "retained", "try": 7});
        let record: RequiredExtended = from_value(wire.clone()).unwrap();
        assert_eq!(record.value, expected);
        assert_eq!(record.r#try, Some(7));
        assert_eq!(to_value(record).unwrap(), wire);
    }
    for error in [
        from_value::<Derived>(json!({})).unwrap_err(),
        from_value::<RequiredExtended>(json!({})).unwrap_err(),
    ] {
        assert!(
            error.to_string().contains("missing field `value`"),
            "{error}"
        );
    }
}

#[test]
fn all_of_recognizes_the_same_type_through_different_aliases() {
    for value in [Value::Null, json!(["present"])] {
        let wire = json!({"items": value});
        let record: SharedItems = from_value(wire.clone()).unwrap();
        assert_eq!(matches!(record.items, Nullable::Null), value.is_null());
        assert_eq!(to_value(record).unwrap(), wire);
    }
    let error = from_value::<SharedItems>(json!({})).unwrap_err();
    assert!(
        error.to_string().contains("missing field `items`"),
        "{error}"
    );
}

#[test]
fn all_of_does_not_relax_a_non_nullable_member() {
    let wire = json!({"value": "present"});
    let record: Restricted = from_value(wire.clone()).unwrap();
    assert_eq!(to_value(record).unwrap(), wire);
    assert!(from_value::<Restricted>(json!({"value": null})).is_err());
    assert!(from_value::<Restricted>(json!({})).is_err());
}

#[test]
fn adjacent_payload_can_reuse_the_outer_tag_name() {
    for kind in [Value::Null, json!("inner")] {
        let wire = json!({"kind": "record", "payload": {"kind": kind, "box": "value"}});
        let decoded: Adjacent = from_value(wire.clone()).unwrap();
        let Adjacent::Record { kind: inner, .. } = &decoded else {
            panic!("expected the record variant");
        };
        assert_eq!(matches!(inner, Nullable::Null), kind.is_null());
        assert_eq!(to_value(decoded).unwrap(), wire);
    }
    let missing = json!({"kind": "record", "payload": {"box": "value"}});
    let error = from_value::<Adjacent>(missing).unwrap_err();
    assert!(
        error.to_string().contains("missing field `kind`"),
        "{error}"
    );
}

#[test]
fn internally_tagged_fast_path_and_cold_prefix_replay_match_wire_semantics() {
    use serde_json::{from_str, to_string};

    // Fast path: discriminator appears first.
    let tag_first = r#"{"kind":"a","value":2.5,"label":"ok","items":["x"],"note":"n","box":"b1","try":"t1","self":"s1","self_":"s2"}"#;
    // Cold path: discriminator appears in the middle (prefix + streaming tail).
    let tag_middle = r#"{"box":"b1","value":2.5,"kind":"a","label":"ok","items":["x"],"note":"n","try":"t1","self":"s1","self_":"s2"}"#;
    // Cold path: discriminator appears last (full prefix buffer).
    let tag_last = r#"{"value":2.5,"label":"ok","items":["x"],"note":"n","box":"b1","try":"t1","self":"s1","self_":"s2","kind":"a"}"#;

    let expected: Value = from_str(tag_first).unwrap();
    for raw in [tag_first, tag_middle, tag_last] {
        let decoded: Payload = from_str(raw).unwrap();
        let encoded: Value = from_str(&to_string(&decoded).unwrap()).unwrap();
        assert_eq!(encoded, expected, "input: {raw}");
    }

    // Unit variant accepts leading and trailing unknown keys and rejects duplicate tag.
    for raw in [
        r#"{"kind":"b"}"#,
        r#"{"kind":"b","extra":{"nested":[1,2,3]}}"#,
        r#"{"extra":"before","kind":"b","after":true}"#,
        r#"{"extra":{"$serde_json::private::Number":"not a number"},"kind":"b"}"#,
    ] {
        let decoded: Payload = from_str(raw).unwrap();
        assert!(matches!(decoded, Payload::B), "input: {raw}");
        assert_eq!(to_value(&decoded).unwrap(), json!({"kind": "b"}));
    }

    // Duplicate discriminator or duplicate field across prefix and tail must error.
    for invalid in [
        r#"{"kind":"b","kind":"b"}"#,
        r#"{"kind":"a","value":1.0,"label":"x","items":[],"box":"b","try":"t","self":"s","self_":"s2","kind":"a"}"#,
        r#"{"box":"b1","kind":"a","box":"b2","value":1.0,"label":"x","items":[],"try":"t","self":"s","self_":"s2"}"#,
        r#"{"value":1.0}"#,
        r#"{"kind":"unknown"}"#,
    ] {
        assert!(
            from_str::<Payload>(invalid).is_err(),
            "expected error for {invalid}"
        );
    }
}

#[test]
fn internally_tagged_numbers_before_the_tag_decode_like_direct_fields() {
    use serde_json::{from_reader, from_str};

    let payload = |value: &str| {
        format!(
            r#"{{"value":{value},"kind":"a","label":null,"items":null,"box":"","try":"","self":"","self_":""}}"#
        )
    };
    for literal in [
        "2.5",
        "-0.0",
        "971.12345678901234567e-1",
        "18446744073709551616",
    ] {
        let raw = payload(literal);
        let Nullable::Value(expected) = from_str::<VariantA>(&raw).unwrap().value else {
            panic!("expected a non-null number for {raw}");
        };
        for decoded in [
            from_str(&raw).unwrap(),
            from_reader(raw.as_bytes()).unwrap(),
        ] {
            let Payload::A {
                value: Nullable::Value(value),
                ..
            } = decoded
            else {
                panic!("expected numeric variant for {raw}");
            };
            assert_eq!(value.to_bits(), expected.to_bits(), "{raw}");
        }
    }

    for invalid in [
        r#""2.5""#,
        r#"{"$serde_json::private::Number":"2.5"}"#,
        "1e999",
    ] {
        let raw = payload(invalid);
        assert!(from_str::<VariantA>(&raw).is_err(), "{raw}");
        assert!(from_str::<Payload>(&raw).is_err(), "{raw}");
        assert!(from_reader::<_, Payload>(raw.as_bytes()).is_err(), "{raw}");
    }
}

#[test]
fn internally_tagged_binary_prefix_distinguishes_floats_from_maps() {
    #[derive(serde::Serialize)]
    struct Prefix<T> {
        value: T,
        #[serde(flatten)]
        rest: Value,
    }

    fn encode(value: impl serde::Serialize) -> Vec<u8> {
        let mut rest = nullable_payload();
        rest.as_object_mut().unwrap().remove("value");
        rmp_serde::to_vec_named(&Prefix { value, rest }).unwrap()
    }

    let decoded: Payload = rmp_serde::from_slice(&encode(2.5)).unwrap();
    assert!(matches!(
        decoded,
        Payload::A {
            value: Nullable::Value(2.5),
            ..
        }
    ));
    let object = json!({"$serde_json::private::Number": "2.5"});
    assert!(rmp_serde::from_slice::<Payload>(&encode(object)).is_err());
}

#[test]
fn adjacently_tagged_handles_tag_first_content_first_seq_and_error_cases() {
    use serde_json::{from_str, to_string};

    let tag_first = r#"{"kind":"record","payload":{"box":"v","kind":"inner"}}"#;
    let content_first = r#"{"payload":{"kind":"inner","box":"v"},"kind":"record"}"#;
    let positional_seq = r#"["record",["v","inner"]]"#;

    let expected: Value = from_str(tag_first).unwrap();
    for raw in [tag_first, content_first, positional_seq] {
        let decoded: Adjacent = from_str(raw).unwrap();
        let encoded: Value = from_str(&to_string(&decoded).unwrap()).unwrap();
        assert_eq!(encoded, expected, "input: {raw}");
    }

    // Tuple variant with content before tag and positional sequence form.
    for raw in [
        r#"{"payload":"hello","kind":"text"}"#,
        r#"["text","hello"]"#,
    ] {
        let text: Adjacent = from_str(raw).unwrap();
        assert_eq!(
            to_value(&text).unwrap(),
            json!({"kind": "text", "payload": "hello"})
        );
    }

    // Reject unknown outer keys, duplicate tag, duplicate content, missing tag, and missing content.
    for invalid in [
        r#"{"extra":1,"payload":{"box":"v","kind":"inner"},"kind":"record"}"#,
        r#"{"kind":"record","payload":{"box":"v","kind":"inner"},"after":true}"#,
        r#"{"kind":"text","kind":"text","payload":"a"}"#,
        r#"{"kind":"text","payload":"a","payload":"b"}"#,
        r#"{"payload":"a"}"#,
        r#"{"kind":"text"}"#,
    ] {
        assert!(
            from_str::<Adjacent>(invalid).is_err(),
            "expected error for {invalid}"
        );
    }
}

#[test]
fn disjoint_all_of_with_alias_round_trips_and_rejects_duplicate_fields() {
    use serde_json::{from_str, to_string};

    for raw in [
        r#"{}"#,
        r#"{"note":"n","value":"v","try":9}"#,
        r#"{"try":4,"unknown":true,"note":"only"}"#,
    ] {
        let decoded: Extended = from_str(raw).unwrap();
        let round_trip: Extended = from_str(&to_string(&decoded).unwrap()).unwrap();
        assert_eq!(to_value(&decoded).unwrap(), to_value(&round_trip).unwrap());
    }

    // Positional sequence deserialization (for compact binary formats like rmp_serde::to_vec).
    let from_seq: Extended = from_str(r#"["n","v",9]"#).unwrap();
    assert_eq!(
        to_value(&from_seq).unwrap(),
        json!({"note": "n", "value": "v", "try": 9})
    );

    assert!(from_str::<Extended>(r#"{"note":"a","note":"b"}"#).is_err());
    assert!(from_str::<Extended>(r#"{"value":null,"value":"b"}"#).is_err());
}
