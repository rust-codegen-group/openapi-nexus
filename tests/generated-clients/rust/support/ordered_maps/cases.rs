use std::collections::BTreeMap;

use rust_btree_maps::{
    RustBtreeMapsError as SortedError, messagepack as sorted_wire, models as sorted,
};
use rust_ordered_maps::messagepack::{
    decode_input, decode_open_record, encode_input, encode_open_record,
};
use rust_ordered_maps::models::{
    CombinedChoices, Input, InputChoice, MapChoice, NativeScores, OpenRecord, TaggedScores,
};
use rust_ordered_maps::runtime::OptionalNullable;
use rust_ordered_maps::{ErrorBody, RustOrderedMapsError as Error};
use serde_json::{from_str, to_string};
use test_server::{msgpack_wire::fixmap, spawn_capturing_server};

const REQUEST: &str = r#"{"choices":{"z":"first","a":"second","b":"third"},"when_false":null}"#;
const RECORD: &str = r#"{"name":"row","z":{"b":1,"a":2},"a":{},"b":{"z":3,"a":4}}"#;

#[tokio::test]
async fn http_dictionaries_preserve_the_request_success_and_error_key_sequences() {
    let input: Input = from_str(REQUEST).unwrap();
    let body = r#"{"b":"one","z":"two","a":"three"}"#;
    let (url, request) =
        spawn_capturing_server("200 OK", Some("application/json"), body.as_bytes().to_vec());
    let response = super::echo(&url, &input).await.unwrap();
    // ureq pretty-prints JSON. Compare the key sequence, not whitespace.
    let sent: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&request.recv().unwrap().body).unwrap();
    assert!(
        sent.keys().map(String::as_str).eq(["z", "a", "b"]),
        "{sent:?}"
    );
    assert_eq!(
        to_string(&sent).unwrap(),
        to_string(&input.choices).unwrap()
    );
    assert_eq!(to_string(&response.data.unwrap()).unwrap(), body);

    let errors = r#"{"z":3,"b":1,"a":2}"#;
    let (url, _) = spawn_capturing_server(
        "400 Bad Request",
        Some("application/json"),
        errors.as_bytes().to_vec(),
    );
    let failure = super::echo(&url, &input).await.unwrap_err();
    let Some(Ok(ErrorBody::EchoMapsBadRequest(codes))) = failure.body() else {
        panic!("expected a typed dictionary error: {failure:?}");
    };
    assert_eq!(to_string(codes).unwrap(), errors);
}

#[test]
fn typed_choices_keep_their_positions_and_explicit_null() {
    let input: Input = from_str(REQUEST).unwrap();
    assert_eq!(input.when_false, OptionalNullable::Null);
    assert!(input.choices.keys().map(String::as_str).eq(["z", "a", "b"]));
    assert_eq!(input.choices.get_index(1).unwrap().1, "second");
    // Object equality ignores ordering, so compare the serialized key sequence.
    assert_eq!(to_string(&input).unwrap(), REQUEST);
}

#[test]
fn additional_properties_keep_order_at_both_dictionary_levels() {
    let record: OpenRecord = from_str(RECORD).unwrap();
    assert_eq!(to_string(&record).unwrap(), RECORD);
}

#[test]
fn union_selection_preserves_typed_and_buffered_map_order() {
    // Even an invalid first value establishes the key's insertion position.
    for input in [
        r#"{"z":1,"a":2,"b":2,"z":2}"#,
        r#"{"z":null,"a":2,"b":2,"z":2}"#,
    ] {
        let typed: MapChoice = from_str(input).unwrap();
        assert!(matches!(typed, MapChoice::MapTwo(_)));
        assert_eq!(
            to_string(&typed).unwrap(),
            r#"{"z":2,"a":2,"b":2}"#,
            "{input}"
        );
    }

    let buffered: InputChoice = from_str(REQUEST).unwrap();
    assert!(matches!(buffered, InputChoice::Input(_)));
    assert_eq!(to_string(&buffered).unwrap(), REQUEST);
}

#[test]
fn projecting_a_tag_does_not_swap_the_last_key_into_its_position() {
    let scores: TaggedScores = from_str(r#"{"kind":"ratings","z":1,"a":2,"b":3}"#).unwrap();
    let output = serde_json::to_value(&scores).unwrap();
    assert_eq!(output["kind"], "ratings");
    let keys = output.as_object().unwrap().keys().map(String::as_str);
    assert!(
        keys.filter(|&key| key != "kind").eq(["z", "a", "b"]),
        "{output}"
    );
}

#[test]
fn native_tags_keep_extras_from_both_sides_of_the_discriminator() {
    let input = r#"{"z":1,"a":2,"kind":"scores","total":6,"b":3}"#;
    let scores: NativeScores = from_str(input).unwrap();
    assert_eq!(
        to_string(&scores).unwrap(),
        r#"{"kind":"scores","total":6,"z":1,"a":2,"b":3}"#
    );
    let scores: sorted::NativeScores = from_str(input).unwrap();
    assert_eq!(
        to_string(&scores).unwrap(),
        r#"{"kind":"scores","total":6,"a":2,"b":3,"z":1}"#
    );
}

#[test]
fn overlapping_record_members_sort_shared_dictionary_fields() {
    let mut value: sorted::CombinedInputs = from_str(REQUEST).unwrap();
    value.input.choices.retain(|key, _| key == "z");
    assert_eq!(
        to_string(&value).unwrap(),
        r#"{"choices":{"a":"second","b":"third","z":"first"},"when_false":null}"#
    );
}

#[test]
fn combining_dictionaries_orders_the_merged_keys_and_rejects_conflicts() {
    let input = r#"{"z":{"z":"first","a":"second"},"a":{},"b":{}}"#;
    let mut ordered: CombinedChoices = from_str(input).unwrap();
    ordered.member_0.retain(|key, _| key == "z");
    ordered.member_0["z"].retain(|key, _| key == "z");
    assert_eq!(to_string(&ordered).unwrap(), input);
    let mut value: sorted::CombinedViews = from_str(input).unwrap();
    let views = &mut value.combined_choices;
    for map in [&mut views.member_0, &mut views.member_1] {
        map.retain(|key, _| key == "z");
        map.get_mut("z").unwrap().retain(|key, _| key == "z");
    }
    assert_eq!(
        to_string(&value).unwrap(),
        r#"{"a":{},"b":{},"z":{"a":"second","z":"first"}}"#
    );
    value
        .member_1
        .get_mut("z")
        .unwrap()
        .insert("z".into(), "conflict".into());
    assert!(to_string(&value).is_err());
}

#[test]
fn sorted_integer_union_round_trips_literal_marker_keys() {
    let input = r#"{"z":2,"$serde_json::private::Number":2}"#;
    let value: sorted::MapChoice = from_str(input).unwrap();
    let wire = to_string(&value).unwrap();
    assert_eq!(wire, r#"{"$serde_json::private::Number":2,"z":2}"#);
    let decoded: sorted::MapChoice = from_str(&wire).unwrap();
    assert_eq!(to_string(&decoded).unwrap(), wire);
}

#[test]
fn tagged_dictionary_round_trips_literal_marker_keys() {
    let input = r#"{"kind":"ratings","$serde_json::private::Number":2,"z":1}"#;
    let scores: TaggedScores = from_str(input).unwrap();
    let wire = to_string(&scores).unwrap();
    let decoded: TaggedScores = from_str(&wire).unwrap();
    assert_eq!(to_string(&decoded).unwrap(), wire);
}

#[test]
fn messagepack_dictionaries_follow_the_same_order_as_json() {
    let input: Input = from_str(REQUEST).unwrap();
    let bytes = rmp_serde::to_vec_named(&input).unwrap();
    assert_eq!(encode_input(&input).unwrap(), bytes);
    assert_eq!(to_string(&decode_input(&bytes).unwrap()).unwrap(), REQUEST);

    let record: OpenRecord = from_str(RECORD).unwrap();
    let bytes = rmp_serde::to_vec_named(&record).unwrap();
    assert_eq!(encode_open_record(&record).unwrap(), bytes);
    assert_eq!(
        to_string(&decode_open_record(&bytes).unwrap()).unwrap(),
        RECORD
    );
}

#[test]
fn messagepack_requires_inline_dictionary_keys_in_both_modes() {
    let choices = fixmap(&[("a", b"\xa1x")]);
    let missing = fixmap(&[("choices", &choices)]);
    let mut input: Input = from_str(REQUEST).unwrap();
    input.choices.retain(|key, _| key != "z");
    for error in [
        decode_input(&missing).unwrap_err(),
        encode_input(&input).unwrap_err(),
    ] {
        assert!(matches!(error, Error::Field { name: "choices", source }
            if matches!(source.as_ref(), Error::MissingField("z"))));
    }

    let mut input: sorted::Input = from_str(REQUEST).unwrap();
    input.choices.retain(|key, _| key != "z");
    for error in [
        sorted_wire::decode_input(&missing).unwrap_err(),
        sorted_wire::encode_input(&input).unwrap_err(),
    ] {
        assert!(
            matches!(error, SortedError::Field { name: "choices", source }
            if matches!(source.as_ref(), SortedError::MissingField("z")))
        );
    }
}

#[test]
fn messagepack_requires_named_record_extras_in_both_modes() {
    // A nested "a" is not the required top-level additional property.
    let nested = fixmap(&[("a", b"\x01")]);
    let missing = fixmap(&[("name", b"\xa3row"), ("z", &nested)]);
    let mut record: OpenRecord = from_str(RECORD).unwrap();
    record.additional_properties.retain(|key, _| key != "a");
    assert!(matches!(
        decode_open_record(&missing),
        Err(Error::MissingField("a"))
    ));
    assert!(matches!(
        encode_open_record(&record),
        Err(Error::MissingField("a"))
    ));

    let mut record: sorted::OpenRecord = from_str(RECORD).unwrap();
    record.additional_properties.retain(|key, _| key != "a");
    assert!(matches!(
        sorted_wire::decode_open_record(&missing),
        Err(SortedError::MissingField("a"))
    ));
    assert!(matches!(
        sorted_wire::encode_open_record(&record),
        Err(SortedError::MissingField("a"))
    ));
}

#[test]
fn messagepack_preserves_duplicate_key_errors_in_both_modes() {
    let duplicate = fixmap(&[("z", b"\xa1x"), ("a", b"\xa1y"), ("z", b"\xa1z")]);
    let request = fixmap(&[("choices", &duplicate)]);
    assert!(
        matches!(decode_input(&request), Err(Error::Field { name: "choices", source })
        if matches!(source.as_ref(), Error::DuplicateField(key) if key == "z"))
    );
    assert!(
        matches!(sorted_wire::decode_input(&request), Err(SortedError::Field { name: "choices", source })
        if matches!(source.as_ref(), SortedError::DuplicateField(key) if key == "z"))
    );

    let extras = fixmap(&[
        ("name", b"\xa3row"),
        ("a", b"\x80"),
        ("z", b"\x80"),
        ("z", b"\x80"),
    ]);
    assert!(matches!(decode_open_record(&extras), Err(Error::DuplicateField(key)) if key == "z"));
    assert!(
        matches!(sorted_wire::decode_open_record(&extras), Err(SortedError::DuplicateField(key)) if key == "z")
    );
}

#[test]
fn btree_dictionaries_sort_keys_even_when_the_input_preserves_insertion_order() {
    let expected = r#"{"choices":{"a":"second","b":"third","z":"first"},"when_false":null}"#;
    let input: sorted::Input = from_str(REQUEST).unwrap();
    let choices: &BTreeMap<String, String> = &input.choices;
    assert!(choices.keys().map(String::as_str).eq(["a", "b", "z"]));
    assert_eq!(to_string(&input).unwrap(), expected);

    // Feed the BTreeMap reader a real, unsorted MessagePack dictionary.
    let unsorted = encode_input(&from_str(REQUEST).unwrap()).unwrap();
    let decoded = sorted_wire::decode_input(&unsorted).unwrap();
    assert_eq!(to_string(&decoded).unwrap(), expected);
    assert_eq!(
        sorted_wire::encode_input(&decoded).unwrap(),
        rmp_serde::to_vec_named(&input).unwrap()
    );
}

#[test]
fn btree_order_applies_to_nested_extras_and_union_payloads() {
    let expected = r#"{"name":"row","a":{},"b":{"a":4,"z":3},"z":{"a":2,"b":1}}"#;
    let record: sorted::OpenRecord = from_str(RECORD).unwrap();
    assert_eq!(to_string(&record).unwrap(), expected);
    let unsorted = encode_open_record(&from_str(RECORD).unwrap()).unwrap();
    let decoded = sorted_wire::decode_open_record(&unsorted).unwrap();
    assert_eq!(to_string(&decoded).unwrap(), expected);
    assert_eq!(
        sorted_wire::encode_open_record(&decoded).unwrap(),
        rmp_serde::to_vec_named(&record).unwrap()
    );

    let typed: sorted::MapChoice = from_str(r#"{"z":1,"a":2,"b":2,"z":2}"#).unwrap();
    assert!(matches!(typed, sorted::MapChoice::MapTwo(_)));
    assert_eq!(to_string(&typed).unwrap(), r#"{"a":2,"b":2,"z":2}"#);
    let tagged: sorted::TaggedScores = from_str(r#"{"kind":"ratings","z":1,"a":2,"b":3}"#).unwrap();
    let sorted::TaggedScores::Scores { payload, .. } = tagged else {
        panic!("expected scores")
    };
    assert_eq!(to_string(&payload).unwrap(), r#"{"a":2,"b":3,"z":1}"#);
}

#[test]
fn utoipa_describes_the_dictionary_value_type() {
    for schema in [
        <Input as utoipa::PartialSchema>::schema(),
        <sorted::Input as utoipa::PartialSchema>::schema(),
    ] {
        let schema = serde_json::to_value(schema).unwrap();
        let choices = &schema["properties"]["choices"];
        assert_eq!(choices["type"], "object", "{choices}");
        assert_eq!(
            choices["additionalProperties"]["type"], "string",
            "{choices}"
        );
    }
}
