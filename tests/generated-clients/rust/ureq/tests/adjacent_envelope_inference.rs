use rust_adjacent_envelopes::models::{
    AdjacentWithRevision, AdjacentWithUnit, MixedEnvelopes, MixedEnvelopesSameKey, MultipleKinds,
    OptionalContent, OptionalKind,
};
use serde_json::{from_value, json, to_value};

#[test]
fn optional_content_can_be_omitted_or_present() {
    for wire in [
        json!({"kind":"text"}),
        json!({"kind":"text","payload":"value"}),
        json!({"kind":"number"}),
        json!({"kind":"number","payload":2}),
    ] {
        let value: OptionalContent = from_value(wire.clone()).unwrap();
        assert_eq!(to_value(value).unwrap(), wire);
    }
    for wire in [
        json!({}),
        json!({"kind":"other"}),
        json!({"kind":"text","payload":2}),
    ] {
        assert!(
            from_value::<OptionalContent>(wire.clone()).is_err(),
            "{wire}"
        );
    }
}

#[test]
fn mixed_wrappers_keep_their_original_fields() {
    let legacy = json!({"legacy":{"size":2}});
    let adjacent = json!({"kind":"new","payload":{"size":3}});
    for wire in [legacy, adjacent.clone()] {
        let value: MixedEnvelopes = from_value(wire.clone()).unwrap();
        assert_eq!(to_value(value).unwrap(), wire);
    }
    for wire in [json!({"kind":{"size":2}}), adjacent] {
        let value: MixedEnvelopesSameKey = from_value(wire.clone()).unwrap();
        assert_eq!(to_value(value).unwrap(), wire);
    }
}

#[test]
fn a_true_adjacent_payload_and_its_tag_only_sibling_still_round_trip() {
    for wire in [
        json!({"kind":"empty"}),
        json!({"kind":"new","payload":{"size":3}}),
    ] {
        let value: AdjacentWithUnit = from_value(wire.clone()).unwrap();
        assert_eq!(to_value(value).unwrap(), wire);
    }
    assert!(from_value::<AdjacentWithUnit>(json!({"kind":"new"})).is_err());
}

#[test]
fn an_optional_adjacent_tag_round_trips_when_absent_or_present() {
    for wire in [
        json!({"payload":"value"}),
        json!({"kind":"text","payload":"value"}),
        json!({"kind":"number","payload":2}),
    ] {
        let value: OptionalKind =
            from_value(wire.clone()).unwrap_or_else(|error| panic!("{wire}: {error}"));
        assert_eq!(to_value(value).unwrap(), wire);
    }
}

#[test]
fn each_authored_adjacent_tag_spelling_round_trips() {
    for wire in [
        json!({"kind":"text","payload":"value"}),
        json!({"kind":"text_alt","payload":"value"}),
        json!({"kind":"number","payload":2}),
        json!({"kind":"empty"}),
    ] {
        let value: MultipleKinds =
            from_value(wire.clone()).unwrap_or_else(|error| panic!("{wire}: {error}"));
        assert_eq!(to_value(value).unwrap(), wire);
    }
}

#[test]
fn generalized_adjacent_envelopes_reject_invalid_tags_or_missing_content() {
    for wire in [
        json!({"kind":"unknown","payload":"value"}),
        json!({"kind":null,"payload":"value"}),
        json!({"kind":"text"}),
        json!({}),
    ] {
        assert!(from_value::<OptionalKind>(wire.clone()).is_err(), "{wire}");
        assert!(from_value::<MultipleKinds>(wire.clone()).is_err(), "{wire}");
    }
    assert!(from_value::<MultipleKinds>(json!({"kind":"text_alt"})).is_err());
    assert!(from_value::<MultipleKinds>(json!({"payload":"value"})).is_err());
    assert!(from_value::<OptionalKind>(json!({"payload":2})).is_err());
}

#[test]
fn adjacent_codec_preserves_required_envelope_fields_outside_the_payload() {
    for wire in [
        json!({"revision":1,"payload":{"size":2}}),
        json!({"kind":"packet_alt","revision":1,"payload":{"size":2}}),
    ] {
        let value: AdjacentWithRevision =
            from_value(wire.clone()).unwrap_or_else(|error| panic!("{wire}: {error}"));
        assert_eq!(to_value(value).unwrap(), wire);
    }
    assert!(from_value::<AdjacentWithRevision>(json!({"payload":{"size":2}})).is_err());
}
