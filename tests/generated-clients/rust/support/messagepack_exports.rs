use std::collections::HashMap;
use std::error::Error as StdError;

use message_pack_exports_fixture::MessagePackExportsFixtureError as Error;
use message_pack_exports_fixture::messagepack::{
    decode_choice, decode_count, decode_envelope, decode_extensible, decode_packet, decode_scalars,
    encode_choice, encode_count, encode_envelope, encode_extensible, encode_packet, encode_scalars,
};
use message_pack_exports_fixture::models::{
    Choice, Envelope, Extensible, Level, Mode, Packet, Scalars,
};
use message_pack_exports_fixture::runtime::{Nullable, OptionalNullable};
use test_server::msgpack_wire::{contains, fixmap, fixstr};

#[test]
fn encodes_and_decodes_the_messagepack_integer_wire_type() {
    // Positive fixint 42 and uint8 200, as specified by MessagePack.
    assert_eq!(encode_count(&42).unwrap(), [0x2a]);
    assert_eq!(decode_count(&[0xcc, 200]).unwrap(), 200);
    for value in [-((1 << 53) - 1), (1 << 53) - 1] {
        assert_eq!(decode_count(&encode_count(&value).unwrap()).unwrap(), value);
    }
    assert!(matches!(
        encode_count(&(1 << 53)),
        Err(Error::IntegerOutOfRange)
    ));
    assert!(matches!(
        decode_count(&[0xcf, 0, 0x20, 0, 0, 0, 0, 0, 0]),
        Err(Error::IntegerOutOfRange)
    ));
}

#[test]
fn rejects_truncated_wrong_type_and_trailing_values() {
    assert!(matches!(decode_count(&[0xcc]), Err(Error::Decode(_))));
    assert!(matches!(decode_count(&[0xc3]), Err(Error::ExpectedInteger)));
    assert!(matches!(
        decode_count(&[0x2a, 0x00]),
        Err(Error::TrailingBytes)
    ));
}

#[test]
fn preserves_wire_field_names_and_native_binary() {
    let value = Packet {
        count: 42,
        raw_data: vec![0x00, 0xff],
    };
    let bytes = encode_packet(&value).unwrap();
    assert_eq!(bytes[0], 0x82, "record is a map with two fields");
    assert!(bytes.windows(7).any(|part| part == b"\xa5count\x2a"));
    assert!(
        bytes
            .windows(13)
            .any(|part| part == b"\xa8raw-data\xc4\x02\x00\xff")
    );

    // The peer can pick a different field order, including for empty bin.
    let decoded = decode_packet(b"\x82\xa8raw-data\xc4\x00\xa5count\x2a").unwrap();
    assert!(decoded.raw_data.is_empty());
    assert_eq!(decoded.count, 42);
    let decoded = decode_packet(&bytes).unwrap();
    assert_eq!(decoded.raw_data, [0x00, 0xff]);
}

#[test]
fn rejects_wrong_binary_type_and_invalid_record_keys() {
    let wrong_bin = b"\x82\xa5count\x2a\xa8raw-data\x90";
    assert!(
        matches!(decode_packet(wrong_bin), Err(Error::Field { name: "raw-data", source }) if matches!(*source, Error::ExpectedBinary))
    );
    assert!(matches!(
        decode_packet(b"\x81\xa5count\x00"),
        Err(Error::MissingField("raw-data"))
    ));
    assert!(
        matches!(decode_packet(b"\x82\xa5count\x00\xa5count\x01"), Err(Error::DuplicateField(key)) if key == "count")
    );
    // Undeclared keys are skipped by default, like the generated JSON models.
    let extra = b"\x83\xa5count\x2a\xa1x\x00\xa8raw-data\xc4\x00";
    assert_eq!(decode_packet(extra).unwrap().count, 42);
    assert!(matches!(
        decode_packet(b"\x81\x01\x00"),
        Err(Error::ExpectedStringKey)
    ));
}

#[test]
fn distinguishes_absent_nil_and_value_and_encodes_nested_arrays() {
    let omitted = b"\x82\xa5items\x90\xa8revision\xc0";
    let explicit_nil = b"\x83\xa5items\x90\xabmaybe-count\xc0\xa8revision\xc0";
    let present = b"\x84\xa5items\x91\x82\xa5count\x01\xa8raw-data\xc4\x01\xc1\xabmaybe-count\x02\xa8revision\x03\xa3seq\x04";
    for (bytes, expected, revision, json_count) in [
        (
            omitted.as_slice(),
            OptionalNullable::Missing,
            Nullable::Null,
            None,
        ),
        (
            explicit_nil.as_slice(),
            OptionalNullable::Null,
            Nullable::Null,
            Some(serde_json::Value::Null),
        ),
        (
            present.as_slice(),
            OptionalNullable::Value(2),
            Nullable::Value(3),
            Some(serde_json::json!(2)),
        ),
    ] {
        let decoded = decode_envelope(bytes).unwrap();
        assert_eq!(decoded.maybe_count, expected);
        assert_eq!(decoded.revision, revision);
        assert_eq!(
            decoded.items.len(),
            usize::from(expected == OptionalNullable::Value(2))
        );
        if let Some(packet) = decoded.items.first() {
            assert_eq!(packet.raw_data, [0xc1]);
        }
        let encoded = encode_envelope(&decoded).unwrap();
        assert_eq!(encoded, bytes);
        assert_eq!(decode_envelope(&encoded).unwrap().maybe_count, expected);
        let actual = serde_json::to_value(&decoded).unwrap();
        assert_eq!(actual.get("maybe-count"), json_count.as_ref());
        let from_json: Envelope = serde_json::from_value(actual).unwrap();
        assert_eq!(from_json.maybe_count, expected);
        assert_eq!(from_json.revision, revision);
    }
}

#[test]
fn rejects_missing_required_nullable_and_nil_for_optional_nonnullable() {
    assert!(matches!(
        decode_envelope(b"\x81\xa5items\x90"),
        Err(Error::MissingField("revision"))
    ));
    assert!(serde_json::from_str::<Envelope>(r#"{"items":[]}"#).is_err());
    let duplicate = fixmap(&[("maybe-count", b"\xc0"), ("maybe-count", b"\x01")]);
    assert!(
        matches!(decode_envelope(&duplicate), Err(Error::DuplicateField(key)) if key == "maybe-count")
    );
    let bad = b"\x83\xa5items\x90\xa8revision\xc0\xa3seq\xc0";
    assert!(
        matches!(decode_envelope(bad), Err(Error::Field { name: "seq", source }) if matches!(*source, Error::ExpectedInteger))
    );
    assert!(rmp_serde::from_slice::<Envelope>(bad).is_err());
    assert!(
        serde_json::from_str::<Envelope>(r#"{"items":[],"revision":null,"seq":null}"#).is_err()
    );
    let bad_arr = b"\x82\xa5items\x91\x00\xa8revision\xc0";
    let error = decode_envelope(bad_arr).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("field \"items\": array element 0: expected a MessagePack map")
    );
}

fn scalars_with(field: &str, replacement: &[u8]) -> Vec<u8> {
    let weights = fixmap(&[("b", b"\x01"), ("a", b"\x02")]);
    let entries: [(&str, &[u8]); 8] = [
        ("flag", b"\xc3"),
        ("label", b"\xa1x"),
        ("level", b"\x02"),
        ("mode", b"\xa9beta-mode"),
        ("ratio", b"\x02"),
        ("small", b"\xff"),
        ("stamp", b"\xa1t"),
        ("weights", &weights),
    ];
    let entries: Vec<(&str, &[u8])> = entries
        .into_iter()
        .map(|(key, value)| (key, if key == field { replacement } else { value }))
        .collect();
    fixmap(&entries)
}

fn field_error(error: Error, expected: &str) -> Error {
    match error {
        Error::Field { name, source } if name == expected => *source,
        other => panic!("expected an error in field {expected:?}, got {other:?}"),
    }
}

#[test]
fn scalars_keep_their_messagepack_wire_types() {
    // An integral number may arrive with an integer format from any peer.
    let decoded = decode_scalars(&scalars_with("", b"")).unwrap();
    assert!(decoded.flag);
    assert_eq!(decoded.label, "x");
    assert_eq!(decoded.level, Level::N2);
    assert_eq!(decoded.mode, Mode::BetaMode);
    assert_eq!(decoded.ratio, 2.0);
    assert_eq!(decoded.small, -1);
    assert_eq!(decoded.narrow, None);
    assert_eq!(
        decoded.weights,
        HashMap::from([("a".into(), 2), ("b".into(), 1)])
    );

    let value = Scalars {
        narrow: Some(0.5),
        ..decoded
    };
    let bytes = encode_scalars(&value).unwrap();
    assert_eq!(bytes[0], 0x89, "every present field is a map entry");
    assert!(contains(&bytes, b"\xa4flag\xc3"));
    assert!(contains(&bytes, b"\xa5level\x02"));
    assert!(contains(&bytes, b"\xa4mode\xa9beta-mode"));
    assert!(contains(
        &bytes,
        b"\xa5ratio\xcb\x40\x00\x00\x00\x00\x00\x00\x00"
    ));
    assert!(contains(&bytes, b"\xa6narrow\xca\x3f\x00\x00\x00"));
    assert!(contains(&bytes, b"\xa5small\xff"));
    // Dictionary keys are sorted so equal values always encode identically.
    assert!(contains(&bytes, b"\xa7weights\x82\xa1a\x02\xa1b\x01"));
    let round_trip = decode_scalars(&bytes).unwrap();
    assert_eq!(round_trip.narrow, Some(0.5));
    assert_eq!(round_trip.weights, value.weights);

    // Negative integer enum variant (`Level::Neg3 = -3`).
    let neg_level = Scalars {
        level: Level::Neg3,
        ..value
    };
    let neg_bytes = encode_scalars(&neg_level).unwrap();
    assert!(contains(&neg_bytes, b"\xa5level\xfd"));
    assert_eq!(decode_scalars(&neg_bytes).unwrap().level, Level::Neg3);
}

#[test]
fn scalars_reject_values_outside_their_schema() {
    let error = |field: &str, bytes: &[u8]| {
        field_error(
            decode_scalars(&scalars_with(field, bytes)).unwrap_err(),
            field,
        )
    };
    assert!(matches!(
        error("small", b"\xce\x80\x00\x00\x00"),
        Error::IntegerOutOfRange
    ));
    assert!(matches!(error("ratio", b"\xa1x"), Error::ExpectedNumber));
    assert!(matches!(error("flag", b"\x01"), Error::ExpectedBoolean));
    let invalid_string = error("label", b"\xa2a\xff");
    let invalid_key = error("weights", b"\x81\xa2a\xff\x02");
    assert!(matches!(invalid_string, Error::InvalidUtf8(_)));
    assert!(matches!(invalid_key, Error::InvalidKeyUtf8(_)));
    for error in [invalid_string, invalid_key] {
        let cause = error
            .source()
            .unwrap()
            .downcast_ref::<std::str::Utf8Error>()
            .unwrap();
        assert_eq!(cause.valid_up_to(), 1);
    }
    assert!(matches!(error("label", b"\xc4\x00"), Error::ExpectedString));
    assert!(
        matches!(error("mode", b"\xa5gamma"), Error::UnknownVariant(value) if value == "gamma")
    );
    assert!(matches!(error("level", b"\x05"), Error::UnknownVariant(value) if value == "5"));
    assert!(matches!(
        error("weights", b"\x81\x01\x02"),
        Error::ExpectedStringKey
    ));
    let message = error("weights", b"\x81\xa1a\xc2").to_string();
    assert_eq!(message, "map entry \"a\": expected a MessagePack integer");
}

#[test]
fn additional_properties_follow_the_declared_fields() {
    let bytes = fixmap(&[("a", b"\x01"), ("name", b"\xa1n"), ("b", b"\x02")]);
    let decoded = decode_extensible(&bytes).unwrap();
    assert_eq!(decoded.name, "n");
    assert_eq!(
        decoded.additional_properties,
        HashMap::from([("a".into(), 1), ("b".into(), 2)])
    );

    let value = Extensible {
        name: "n".into(),
        additional_properties: HashMap::from([("z".into(), 3), ("m".into(), 4)]),
    };
    let expected = fixmap(&[("name", b"\xa1n"), ("m", b"\x04"), ("z", b"\x03")]);
    assert_eq!(encode_extensible(&value).unwrap(), expected);

    let clash = Extensible {
        name: "n".into(),
        additional_properties: HashMap::from([("name".into(), 1)]),
    };
    assert!(matches!(encode_extensible(&clash), Err(Error::DuplicateField(key)) if key == "name"));
    let wrong = fixmap(&[("name", b"\xa1n"), ("a", b"\xa1x")]);
    assert!(matches!(decode_extensible(&wrong), Err(Error::Entry { key, .. }) if key == "a"));
}

#[test]
fn tagged_unions_dispatch_on_the_internal_tag() {
    let first = fixmap(&[("value", b"\x07"), ("kind", b"\xa9variant-a")]);
    let Choice::VariantA {
        value,
        note,
        opt_note,
    } = decode_choice(&first).unwrap()
    else {
        panic!("expected the first case");
    };
    assert_eq!(
        (value, note, opt_note),
        (7, None, OptionalNullable::Missing)
    );
    let second = fixmap(&[("kind", b"\xa9variant-b"), ("extra", b"\xc0")]);
    assert!(matches!(decode_choice(&second).unwrap(), Choice::VariantB));

    let value = Choice::VariantA {
        value: 7,
        note: Some("n".into()),
        opt_note: OptionalNullable::Missing,
    };
    let bytes = encode_choice(&value).unwrap();
    assert_eq!(
        bytes,
        fixmap(&[
            ("kind", b"\xa9variant-a"),
            ("note", b"\xa1n"),
            ("value", b"\x07")
        ])
    );

    // Optional nullable field inside an inline tagged variant preserves absent vs explicit nil vs value.
    for (opt_note, expected_wire) in [
        (
            OptionalNullable::Missing,
            fixmap(&[("kind", b"\xa9variant-a"), ("value", b"\x07")]),
        ),
        (
            OptionalNullable::Null,
            fixmap(&[
                ("kind", b"\xa9variant-a"),
                ("opt-note", b"\xc0"),
                ("value", b"\x07"),
            ]),
        ),
        (
            OptionalNullable::Value("hi".to_owned()),
            fixmap(&[
                ("kind", b"\xa9variant-a"),
                ("opt-note", b"\xa2hi"),
                ("value", b"\x07"),
            ]),
        ),
    ] {
        let variant = Choice::VariantA {
            value: 7,
            note: None,
            opt_note: opt_note.clone(),
        };
        let encoded = encode_choice(&variant).unwrap();
        assert_eq!(encoded, expected_wire);
        let Choice::VariantA {
            opt_note: decoded_opt_note,
            ..
        } = decode_choice(&encoded).unwrap()
        else {
            panic!("expected VariantA");
        };
        assert_eq!(decoded_opt_note, opt_note);
        // Same three-state distinction survives JSON serialization and deserialization.
        let json = serde_json::to_string(&variant).unwrap();
        let Choice::VariantA {
            opt_note: json_opt_note,
            ..
        } = serde_json::from_str(&json).unwrap()
        else {
            panic!("expected VariantA from JSON");
        };
        assert_eq!(json_opt_note, opt_note);
    }

    assert_eq!(
        encode_choice(&Choice::VariantB).unwrap(),
        fixmap(&[("kind", b"\xa9variant-b")])
    );
    // The same model keeps its JSON wire contract.
    assert_eq!(serde_json::to_value(&value).unwrap()["kind"], "variant-a");

    let unknown = fixmap(&[("kind", b"\xa9variant-c")]);
    let unknown_err = decode_choice(&unknown).unwrap_err();
    assert!(
        matches!(unknown_err, Error::UnknownVariant(ref tag) if tag == "variant-c"),
        "{unknown_err:?}"
    );
    assert!(unknown_err.to_string().contains("\"variant-c\""));
    assert!(unknown_err.source().is_none());
    assert!(matches!(
        decode_choice(&fixmap(&[("value", b"\x07")])),
        Err(Error::MissingField("kind"))
    ));
    let error = decode_choice(&fixmap(&[("kind", b"\x01")])).unwrap_err();
    assert!(error.source().is_some(), "Error::Field must chain source()");
    assert!(matches!(field_error(error, "kind"), Error::ExpectedString));
    let missing = fixmap(&[("kind", b"\xa9variant-a")]);
    assert!(matches!(
        decode_choice(&missing),
        Err(Error::MissingField("value"))
    ));
}

#[test]
fn decodes_all_messagepack_integer_and_length_wire_encodings() {
    // Every MessagePack integer wire format (including non-minimal encodings)
    // must decode to the exact integer value.
    let cases: &[(&[u8], i64)] = &[
        (&[0x2a], 42),                             // positive fixint
        (&[0xff], -1),                             // negative fixint
        (&[0xe0], -32),                            // min negative fixint
        (&[0xcc, 0x07], 7),                        // non-minimal uint8
        (&[0xcc, 0xff], 255),                      // max uint8
        (&[0xcd, 0x00, 0x07], 7),                  // non-minimal uint16
        (&[0xcd, 0x01, 0x00], 256),                // uint16
        (&[0xce, 0x00, 0x00, 0x00, 0x07], 7),      // non-minimal uint32
        (&[0xce, 0x00, 0x01, 0x00, 0x00], 65_536), // uint32
        (&[0xcf, 0, 0, 0, 0, 0, 0, 0, 7], 7),      // non-minimal uint64
        (
            &[0xcf, 0, 0x1f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            (1 << 53) - 1,
        ),
        (&[0xd0, 0x07], 7),                                     // non-minimal int8
        (&[0xd0, 0x80], -128),                                  // min int8
        (&[0xd1, 0x00, 0x07], 7),                               // non-minimal int16
        (&[0xd1, 0x80, 0x00], -32_768),                         // min int16
        (&[0xd2, 0x00, 0x00, 0x00, 0x07], 7),                   // non-minimal int32
        (&[0xd2, 0x80, 0x00, 0x00, 0x00], i64::from(i32::MIN)), // min int32
        (&[0xd3, 0, 0, 0, 0, 0, 0, 0, 7], 7),                   // non-minimal int64
    ];
    for &(wire, expected) in cases {
        assert_eq!(decode_count(wire).unwrap(), expected, "wire={wire:02x?}");
    }

    // Negative safe integer boundary via int64, and out-of-range boundaries.
    let mut min_safe = vec![0xd3];
    min_safe.extend_from_slice(&(-((1_i64 << 53) - 1)).to_be_bytes());
    assert_eq!(decode_count(&min_safe).unwrap(), -((1 << 53) - 1));

    let mut below_min_safe = vec![0xd3];
    below_min_safe.extend_from_slice(&(-(1_i64 << 53)).to_be_bytes());
    assert!(matches!(
        decode_count(&below_min_safe),
        Err(Error::IntegerOutOfRange)
    ));
    assert!(matches!(
        encode_count(&(-(1 << 53))),
        Err(Error::IntegerOutOfRange)
    ));
    assert!(matches!(
        decode_count(&[0xcf, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]),
        Err(Error::IntegerOutOfRange)
    ));

    // An integer marker still has to be interoperable when the schema says `number`.
    for (marker, n) in [(0xcf, (1_i64 << 53) + 1), (0xd3, -(1_i64 << 53) - 1)] {
        let mut bytes = vec![marker];
        bytes.extend_from_slice(&n.to_be_bytes());
        assert!(matches!(
            field_error(
                decode_scalars(&scalars_with("ratio", &bytes)).unwrap_err(),
                "ratio"
            ),
            Error::IntegerOutOfRange
        ));
    }

    // i32 boundaries (`small` field).
    let mut min_i32 = vec![0xd2];
    min_i32.extend_from_slice(&i32::MIN.to_be_bytes());
    assert_eq!(
        decode_scalars(&scalars_with("small", &min_i32))
            .unwrap()
            .small,
        i32::MIN
    );
    let mut max_i32 = vec![0xd2];
    max_i32.extend_from_slice(&i32::MAX.to_be_bytes());
    assert_eq!(
        decode_scalars(&scalars_with("small", &max_i32))
            .unwrap()
            .small,
        i32::MAX
    );
    let mut below_i32 = vec![0xd3];
    below_i32.extend_from_slice(&(i64::from(i32::MIN) - 1).to_be_bytes());
    assert!(matches!(
        field_error(
            decode_scalars(&scalars_with("small", &below_i32)).unwrap_err(),
            "small"
        ),
        Error::IntegerOutOfRange
    ));
    let mut above_i32 = vec![0xd3];
    above_i32.extend_from_slice(&(i64::from(i32::MAX) + 1).to_be_bytes());
    assert!(matches!(
        field_error(
            decode_scalars(&scalars_with("small", &above_i32)).unwrap_err(),
            "small"
        ),
        Error::IntegerOutOfRange
    ));

    // bin16 (300 bytes) and bin32 (70_000 bytes).
    for (len, expected_marker) in [(300_usize, 0xc5_u8), (70_000_usize, 0xc6_u8)] {
        let raw_data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let packet = Packet {
            count: len as i64,
            raw_data: raw_data.clone(),
        };
        let encoded = encode_packet(&packet).unwrap();
        assert!(
            contains(&encoded, &[b'a', expected_marker]),
            "expected marker 0x{expected_marker:02x} for {len}-byte payload"
        );
        let decoded = decode_packet(&encoded).unwrap();
        assert_eq!(decoded.raw_data, raw_data);
        assert_eq!(decoded.count, len as i64);
    }

    // str8 (40 bytes), str16 (300+ multi-byte UTF-8 chars), and map16 (20 entries).
    let long_label = "你好🌍-".repeat(40);
    assert!(long_label.len() > 256);
    let weights: HashMap<String, i64> = (0..20).map(|i| (format!("k{i:02}"), i)).collect();
    let scalars = Scalars {
        flag: false,
        label: long_label.clone(),
        level: Level::N1,
        mode: Mode::Alpha,
        narrow: Some(1.25),
        ratio: -3.5,
        small: 42,
        stamp: "t".repeat(40),
        weights: weights.clone(),
    };
    let encoded = encode_scalars(&scalars).unwrap();
    assert!(contains(&encoded, b"\xa5label\xda"), "str16 marker");
    assert!(contains(&encoded, b"\xa5stamp\xd9"), "str8 marker");
    assert!(
        contains(&encoded, b"\xa7weights\xde\x00\x14"),
        "map16 marker"
    );
    let decoded = decode_scalars(&encoded).unwrap();
    assert_eq!(decoded.label, long_label);
    assert_eq!(decoded.stamp.len(), 40);
    assert_eq!(decoded.weights, weights);

    // array16 (20 items).
    let items: Vec<Packet> = (0..20)
        .map(|i| Packet {
            count: i,
            raw_data: vec![i as u8],
        })
        .collect();
    let envelope = Envelope {
        items,
        maybe_count: OptionalNullable::Missing,
        revision: Nullable::Value(1),
        seq: None,
    };
    let encoded = encode_envelope(&envelope).unwrap();
    assert!(
        contains(&encoded, b"\xa5items\xdc\x00\x14"),
        "array16 marker"
    );
    let decoded = decode_envelope(&encoded).unwrap();
    assert_eq!(decoded.items.len(), 20);
    assert_eq!(decoded.items[19].count, 19);
}

#[test]
fn rejects_non_finite_floats_and_f32_overflow_on_encode_and_decode() {
    let base = decode_scalars(&scalars_with("", b"")).unwrap();

    for non_finite in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let bad = Scalars {
            ratio: non_finite,
            ..base.clone()
        };
        assert!(matches!(
            field_error(encode_scalars(&bad).unwrap_err(), "ratio"),
            Error::NonFiniteNumber
        ));

        let mut wire64 = vec![0xcb];
        wire64.extend_from_slice(&non_finite.to_be_bytes());
        assert!(matches!(
            field_error(
                decode_scalars(&scalars_with("ratio", &wire64)).unwrap_err(),
                "ratio"
            ),
            Error::NonFiniteNumber
        ));
    }

    for non_finite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let bad = Scalars {
            narrow: Some(non_finite),
            ..base.clone()
        };
        assert!(matches!(
            field_error(encode_scalars(&bad).unwrap_err(), "narrow"),
            Error::NonFiniteNumber
        ));

        let mut wire32 = vec![0xca];
        wire32.extend_from_slice(&non_finite.to_be_bytes());
        assert!(matches!(
            field_error(
                decode_scalars(&scalars_with("ratio", &wire32)).unwrap_err(),
                "ratio"
            ),
            Error::NonFiniteNumber
        ));
    }

    // Finite f64 that overflows f32 must be rejected when decoding into `narrow: Option<f32>`.
    let mut huge_f64 = vec![0xcb];
    huge_f64.extend_from_slice(&1e300_f64.to_be_bytes());
    let mut entries = scalars_with("", b"");
    // Replace fixmap header 0x88 with 0x89 and append ("narrow", huge_f64).
    entries[0] = 0x89;
    entries.extend(fixstr(b"narrow"));
    entries.extend_from_slice(&huge_f64);
    assert!(matches!(
        field_error(decode_scalars(&entries).unwrap_err(), "narrow"),
        Error::NonFiniteNumber
    ));

    // A finite f64 value within f32 range decodes cleanly into `narrow`.
    let mut ok_f64 = vec![0xcb];
    ok_f64.extend_from_slice(&0.5_f64.to_be_bytes());
    let mut entries = scalars_with("", b"");
    entries[0] = 0x89;
    entries.extend(fixstr(b"narrow"));
    entries.extend_from_slice(&ok_f64);
    assert_eq!(decode_scalars(&entries).unwrap().narrow, Some(0.5));
}

#[test]
fn rejects_malformed_inputs_depth_limits_and_length_bombs_without_panicking() {
    // Empty input and reserved MessagePack marker 0xc1 are always rejected,
    // including inside nullable fields and ignored unknown fields.
    assert!(matches!(decode_count(b""), Err(Error::Decode(_))));
    assert!(matches!(decode_packet(b""), Err(Error::Decode(_))));
    assert!(matches!(decode_count(b"\xc1"), Err(Error::Decode(_))));
    assert!(matches!(decode_packet(b"\xc1"), Err(Error::Decode(_))));
    assert!(matches!(
        field_error(
            decode_envelope(b"\x82\xa5items\x90\xa8revision\xc1").unwrap_err(),
            "revision"
        ),
        Error::Decode(_)
    ));
    assert!(matches!(
        decode_packet(b"\x83\xa5count\x01\xa8raw-data\xc4\x00\xa1x\xc1"),
        Err(Error::Decode(_))
    ));
    // Byte 0xc1 inside a bin payload is data, not a marker, and decodes cleanly.
    assert_eq!(
        decode_packet(b"\x82\xa5count\x01\xa8raw-data\xc4\x01\xc1")
            .unwrap()
            .raw_data,
        [0xc1]
    );

    // MessagePack ext types are not part of the typed OpenAPI model.
    assert!(matches!(
        decode_count(b"\xd4\x01\x00"),
        Err(Error::ExpectedInteger)
    ));
    assert!(matches!(
        decode_packet(b"\xd4\x01\x00"),
        Err(Error::ExpectedMap)
    ));

    // 4 GiB length-prefix memory bombs must fail immediately without OOM:
    // matching-type bombs fail bounds checks with Error::Decode, mismatched
    // markers fail immediately on byte 0, and skipped unknown fields reject
    // every bomb shape with Error::Decode.
    let bin_bomb = b"\xc6\xff\xff\xff\xff";
    let str_bomb = b"\xdb\xff\xff\xff\xff";
    let array_bomb = b"\xdd\xff\xff\xff\xff";
    let map_bomb = b"\xdf\xff\xff\xff\xff";
    let ext_bomb = b"\xc9\xff\xff\xff\xff\x01";

    assert!(matches!(decode_packet(map_bomb), Err(Error::Decode(_))));
    assert!(matches!(decode_packet(bin_bomb), Err(Error::ExpectedMap)));
    assert!(matches!(
        field_error(
            decode_packet(&fixmap(&[("count", b"\x01"), ("raw-data", bin_bomb)])).unwrap_err(),
            "raw-data"
        ),
        Error::Decode(_)
    ));
    assert!(matches!(
        field_error(
            decode_envelope(&fixmap(&[("items", array_bomb), ("revision", b"\xc0")])).unwrap_err(),
            "items"
        ),
        Error::Decode(_)
    ));
    assert!(matches!(
        field_error(
            decode_scalars(&scalars_with("label", str_bomb)).unwrap_err(),
            "label"
        ),
        Error::Decode(_)
    ));
    for bomb in [
        bin_bomb.as_slice(),
        str_bomb,
        array_bomb,
        map_bomb,
        ext_bomb,
    ] {
        assert!(matches!(decode_count(bomb), Err(Error::ExpectedInteger)));
        let skipped = fixmap(&[
            ("count", b"\x01"),
            ("raw-data", b"\xc4\x00"),
            ("extra", bomb),
        ]);
        assert!(matches!(decode_packet(&skipped), Err(Error::Decode(_))));
    }

    // Nesting depth boundary: MAX_DEPTH = 64 in the streaming runtime
    // (1 for the outer Packet map + up to 63 nested arrays in ignored `extra`).
    let nested_packet = |array_depth: usize| {
        let mut nested_array = vec![0x91; array_depth];
        nested_array.push(0x00);
        fixmap(&[
            ("count", b"\x01"),
            ("raw-data", b"\xc4\x00"),
            ("extra", &nested_array),
        ])
    };
    assert_eq!(decode_packet(&nested_packet(63)).unwrap().count, 1);
    for too_deep in [64, 128] {
        let err = decode_packet(&nested_packet(too_deep)).unwrap_err();
        assert!(
            matches!(
                err,
                Error::Decode(ref io_err)
                    if io_err.kind() == std::io::ErrorKind::InvalidData
                        && io_err.to_string().contains("depth")
            ),
            "array_depth={too_deep} must hit depth limit, got {err:?}"
        );
    }
}

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_bytes(&mut self, max_len: usize) -> Vec<u8> {
        let len = (self.next_u64() as usize) % (max_len + 1);
        (0..len).map(|_| self.next_u64() as u8).collect()
    }

    fn next_safe_i64(&mut self) -> i64 {
        let limit = (1_i64 << 53) - 1;
        let raw = self.next_u64();
        let magnitude = (raw & ((1 << 53) - 1)) as i64;
        if raw & (1 << 63) != 0 {
            -magnitude.min(limit)
        } else {
            magnitude.min(limit)
        }
    }

    fn next_string(&mut self, max_chars: usize) -> String {
        const ALPHABET: &[char] = &['a', 'z', '0', '-', '_', ' ', '中', '🌍'];
        let len = (self.next_u64() as usize) % (max_chars + 1);
        (0..len)
            .map(|_| ALPHABET[(self.next_u64() as usize) % ALPHABET.len()])
            .collect()
    }
}

#[test]
fn deterministic_fuzz_round_trip_truncation_and_bit_flips() {
    let mut rng = Rng(0x5eed_cafe_1234_5678);

    for _ in 0..100 {
        let item_count = (rng.next_u64() as usize) % 5;
        let items: Vec<Packet> = (0..item_count)
            .map(|_| Packet {
                count: rng.next_safe_i64(),
                raw_data: rng.next_bytes(48),
            })
            .collect();
        let maybe_count = match rng.next_u64() % 3 {
            0 => OptionalNullable::Missing,
            1 => OptionalNullable::Null,
            _ => OptionalNullable::Value(rng.next_safe_i64()),
        };
        let revision = if rng.next_u64().is_multiple_of(2) {
            Nullable::Value(rng.next_safe_i64())
        } else {
            Nullable::Null
        };
        let seq = rng
            .next_u64()
            .is_multiple_of(2)
            .then(|| rng.next_safe_i64());
        let envelope = Envelope {
            items,
            maybe_count,
            revision,
            seq,
        };
        let encoded = encode_envelope(&envelope).unwrap();
        let decoded = decode_envelope(&encoded).unwrap();
        assert_eq!(decoded.maybe_count, envelope.maybe_count);
        assert_eq!(decoded.revision, envelope.revision);
        assert_eq!(decoded.seq, envelope.seq);
        assert_eq!(decoded.items.len(), envelope.items.len());
        for (actual, expected) in decoded.items.iter().zip(envelope.items.iter()) {
            assert_eq!(actual.count, expected.count);
            assert_eq!(actual.raw_data, expected.raw_data);
        }

        // Every strict prefix must fail with a root Error::Decode without panicking.
        fn is_decode_root(err: &Error) -> bool {
            match err {
                Error::Decode(_) => true,
                Error::Field { source, .. }
                | Error::Element { source, .. }
                | Error::Entry { source, .. } => is_decode_root(source),
                _ => false,
            }
        }
        for cut in 0..encoded.len() {
            let err = decode_envelope(&encoded[..cut]).unwrap_err();
            assert!(
                is_decode_root(&err),
                "cut={cut} should fail with a root Error::Decode, got {err:?}"
            );
        }
        // Single-byte corruptions must never panic.
        for idx in (0..encoded.len()).step_by(3) {
            let mut mutated = encoded.clone();
            mutated[idx] ^= 0xff;
            let _ = decode_envelope(&mutated);
        }

        // Extensible map encoding must be byte-deterministic regardless of insertion order.
        let entry_count = (rng.next_u64() as usize) % 8;
        let mut pairs: Vec<(String, i64)> = (0..entry_count)
            .map(|i| (format!("k{i}_{}", rng.next_string(4)), rng.next_safe_i64()))
            .collect();
        let forward = Extensible {
            name: rng.next_string(12),
            additional_properties: pairs.iter().cloned().collect(),
        };
        pairs.reverse();
        let reversed = Extensible {
            name: forward.name.clone(),
            additional_properties: pairs.into_iter().collect(),
        };
        let enc_fwd = encode_extensible(&forward).unwrap();
        let enc_rev = encode_extensible(&reversed).unwrap();
        assert_eq!(enc_fwd, enc_rev, "map encoding must be deterministic");
        let dec = decode_extensible(&enc_fwd).unwrap();
        assert_eq!(dec.name, forward.name);
        assert_eq!(dec.additional_properties, forward.additional_properties);

        // Tagged union round-trip.
        let choice = if rng.next_u64().is_multiple_of(2) {
            let opt_note = match rng.next_u64() % 3 {
                0 => OptionalNullable::Missing,
                1 => OptionalNullable::Null,
                _ => OptionalNullable::Value(rng.next_string(8)),
            };
            Choice::VariantA {
                value: rng.next_safe_i64(),
                note: rng
                    .next_u64()
                    .is_multiple_of(2)
                    .then(|| rng.next_string(16)),
                opt_note,
            }
        } else {
            Choice::VariantB
        };
        let choice_bytes = encode_choice(&choice).unwrap();
        let decoded_choice = decode_choice(&choice_bytes).unwrap();
        assert_eq!(encode_choice(&decoded_choice).unwrap(), choice_bytes);
    }

    // Pure pseudo-random garbage inputs must never panic any decoder.
    for _ in 0..500 {
        let garbage = rng.next_bytes(64);
        let _ = decode_count(&garbage);
        let _ = decode_packet(&garbage);
        let _ = decode_envelope(&garbage);
        let _ = decode_scalars(&garbage);
        let _ = decode_extensible(&garbage);
        let _ = decode_choice(&garbage);
    }
}

#[test]
fn standalone_sdk_preserves_buffered_number_parse_errors() {
    let integer = Error::from("-1".parse::<u128>().unwrap_err());
    assert!(matches!(integer, Error::InvalidInteger(_)));
    assert!(integer.source().unwrap().is::<std::num::ParseIntError>());

    let float = Error::from("invalid".parse::<f32>().unwrap_err());
    assert!(matches!(float, Error::InvalidFloat(_)));
    assert!(float.source().unwrap().is::<std::num::ParseFloatError>());
    assert!(Error::NumberOutOfRange.source().is_none());
}

#[test]
fn messagepack_error_display_and_source_chains_are_complete() {
    let decode_err = decode_count(&[0xcc]).unwrap_err();
    assert!(matches!(decode_err, Error::Decode(_)));
    assert!(decode_err.source().is_some());
    assert!(decode_err.to_string().contains("invalid MessagePack"));

    let trailing_err = decode_count(&[0x2a, 0x00]).unwrap_err();
    assert!(matches!(trailing_err, Error::TrailingBytes));
    assert!(trailing_err.source().is_none());
    assert!(trailing_err.to_string().contains("trailing bytes"));

    let element_err = decode_envelope(b"\x82\xa5items\x91\x00\xa8revision\xc0").unwrap_err();
    let inner = element_err
        .source()
        .expect("Field must expose Element source");
    assert!(
        inner.source().is_some(),
        "Element must expose ExpectedMap source"
    );

    let entry_err = decode_extensible(&fixmap(&[("name", b"\xa1n"), ("a", b"\xa1x")])).unwrap_err();
    assert!(matches!(entry_err, Error::Entry { .. }));
    assert!(
        entry_err.source().is_some(),
        "Entry must expose inner source"
    );
    assert!(entry_err.to_string().contains("map entry \"a\""));
}

#[test]
fn single_pass_serde_handles_extensible_and_tagged_choice_over_rmp_serde_and_json() {
    // Fixed-length single-pass Serde on Extensible (additionalProperties) works over rmp-serde & JSON.
    for extra in [
        HashMap::new(),
        HashMap::from([("alpha".to_owned(), 10_i64), ("beta".to_owned(), -5_i64)]),
    ] {
        let value = Extensible {
            name: "record-1".to_owned(),
            additional_properties: extra.clone(),
        };
        let mp = rmp_serde::to_vec_named(&value).unwrap();
        let decoded_mp: Extensible = rmp_serde::from_slice(&mp).unwrap();
        assert_eq!(decoded_mp.name, value.name);
        assert_eq!(decoded_mp.additional_properties, extra);
        // Must also match the dedicated MessagePack encoder's wire format!
        assert_eq!(decode_extensible(&mp).unwrap().additional_properties, extra);

        let json_bytes = serde_json::to_vec(&value).unwrap();
        let decoded_json: Extensible = serde_json::from_slice(&json_bytes).unwrap();
        assert_eq!(decoded_json.name, value.name);
        assert_eq!(decoded_json.additional_properties, extra);
    }

    // Colliding declared key in additional_properties must be rejected before writing any bytes.
    let clash = Extensible {
        name: "record-1".to_owned(),
        additional_properties: HashMap::from([("name".to_owned(), 99)]),
    };
    let mut partial_json = Vec::new();
    assert!(serde_json::to_writer(&mut partial_json, &clash).is_err());
    assert!(
        partial_json.is_empty(),
        "collision error must not write partial JSON bytes"
    );
    let mut partial_mp = Vec::new();
    assert!(rmp_serde::encode::write_named(&mut partial_mp, &clash).is_err());
    assert!(
        partial_mp.is_empty(),
        "collision error must not write partial MessagePack bytes"
    );
    assert!(serde_json::from_str::<Extensible>(r#"{"name":"a","name":"b"}"#).is_err());
    assert!(serde_json::from_str::<Extensible>(r#"{"extra":1}"#).is_err());

    // The tagged union rejects null on a non-nullable optional field, regardless of tag order.
    for raw in [
        r#"{"kind":"variant-a","value":7,"note":null}"#,
        r#"{"note":null,"value":7,"kind":"variant-a"}"#,
    ] {
        assert!(serde_json::from_str::<Choice>(raw).is_err(), "{raw}");
    }
    // Choice preserves all three states on fast and cold paths.
    for (label, json_fast, json_cold, expected_opt_note) in [
        (
            "absent",
            r#"{"kind":"variant-a","value":7}"#,
            r#"{"value":7,"kind":"variant-a"}"#,
            OptionalNullable::Missing,
        ),
        (
            "explicit-null",
            r#"{"kind":"variant-a","opt-note":null,"value":7}"#,
            r#"{"opt-note":null,"value":7,"kind":"variant-a"}"#,
            OptionalNullable::Null,
        ),
        (
            "present-value",
            r#"{"kind":"variant-a","opt-note":"hi","value":7}"#,
            r#"{"value":7,"opt-note":"hi","kind":"variant-a"}"#,
            OptionalNullable::Value("hi".to_owned()),
        ),
    ] {
        for raw in [json_fast, json_cold] {
            let decoded: Choice = serde_json::from_str(raw).unwrap();
            let Choice::VariantA {
                value,
                note,
                opt_note,
            } = decoded
            else {
                panic!("{label}: expected VariantA");
            };
            assert_eq!(value, 7, "{label}");
            assert_eq!(note, None, "{label}");
            assert_eq!(opt_note, expected_opt_note, "{label}");

            let mp = rmp_serde::to_vec_named(&Choice::VariantA {
                value,
                note,
                opt_note,
            })
            .unwrap();
            let round_trip: Choice = rmp_serde::from_slice(&mp).unwrap();
            let Choice::VariantA {
                opt_note: rt_opt_note,
                ..
            } = round_trip
            else {
                panic!("{label}: expected VariantA on MsgPack round-trip");
            };
            assert_eq!(rt_opt_note, expected_opt_note, "{label}");
        }
    }
}
