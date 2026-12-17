use rust_model_fields::models::{
    Adjacent, Base, Derived, Payload, RequiredExtended, Restricted, SharedItems, VariantA,
};
use serde_json::{Value, from_value, json, to_value};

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
    assert_eq!(object.value, None);
    assert_eq!(object.label, None);
    assert_eq!(object.items, None);
    assert_eq!(object.note, None);
    assert_eq!(to_value(object).unwrap(), wire);

    let tagged: Payload = from_value(wire.clone()).unwrap();
    assert!(matches!(
        tagged,
        Payload::A {
            value: None,
            label: None,
            items: None,
            note: None,
            ..
        }
    ));
    assert_eq!(to_value(tagged).unwrap(), wire);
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

    let object: VariantA = from_value(wire.clone()).unwrap();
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
        ..
    } = &tagged
    else {
        panic!("expected the inline A variant");
    };
    assert_eq!(r#box, "first");
    assert_eq!(r#try, "second");
    assert_eq!(self_, "third");
    assert_eq!(self_2, "fourth");
    assert_eq!(to_value(tagged).unwrap(), wire);
}

#[test]
fn all_of_can_require_a_nullable_key_without_changing_the_base() {
    let base: Base = from_value(json!({})).unwrap();
    assert_eq!(to_value(base).unwrap(), json!({}));
    for value in [Value::Null, json!("present")] {
        let wire = json!({"value": value, "note": "retained"});
        let derived: Derived = from_value(wire.clone()).unwrap();
        assert_eq!(derived.value.as_deref(), value.as_str());
        assert_eq!(to_value(derived).unwrap(), wire);
    }
    for value in [Value::Null, json!("present")] {
        let wire = json!({"value": value, "note": "retained", "try": 7});
        let record: RequiredExtended = from_value(wire.clone()).unwrap();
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
        assert_eq!(record.items.is_none(), value.is_null());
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
        assert_eq!(to_value(decoded).unwrap(), wire);
    }
    let missing = json!({"kind": "record", "payload": {"box": "value"}});
    let error = from_value::<Adjacent>(missing).unwrap_err();
    assert!(
        error.to_string().contains("missing field `kind`"),
        "{error}"
    );
}
