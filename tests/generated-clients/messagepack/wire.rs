//! Exchange real standalone SDK messages; each producer writes its own directory.

use std::fs;

use message_pack_exports_fixture::messagepack::{
    decode_choice, decode_count, decode_envelope, decode_extensible, decode_family,
    decode_map_holder, decode_maybe_child, decode_mode, decode_named_map, decode_packet,
    decode_payload_bytes, decode_scalars, encode_choice, encode_count, encode_envelope,
    encode_extensible, encode_family, encode_map_holder, encode_maybe_child, encode_mode,
    encode_named_map, encode_packet, encode_payload_bytes, encode_scalars,
};
use message_pack_exports_fixture::models::{
    Choice, Envelope, Extensible, Family, Level, MapHolder, MaybeChildValue, Mode, NamedMap,
    Packet, Scalars,
};
use message_pack_exports_fixture::runtime::{Nullable, OptionalNullable};

const MAX: i64 = (1 << 53) - 1;
const DATA: &[u8] = &[0, 255, 128];
const ORDERED: [(&str, i64); 3] = [("z", 3), ("id", 1), ("a", 2)];

#[test]
fn exchange() {
    match std::env::var("WIRE_ACTION").as_deref() {
        Ok("write") => write_messages(),
        Ok("read") => read_messages(),
        _ => panic!("expected WIRE_ACTION=write or read"),
    }
}

fn write_messages() {
    let packet = Packet {
        count: MAX,
        raw_data: DATA.into(),
    };
    let mut envelope = Envelope {
        items: vec![Packet {
            count: -MAX,
            raw_data: vec![],
        }],
        revision: Nullable::Null,
        maybe_count: OptionalNullable::Missing,
        seq: None,
    };
    let choice = Choice::VariantA {
        value: 7,
        note: None,
        opt_note: OptionalNullable::Null,
    };
    let scalars = Scalars {
        label: "雨".into(),
        flag: true,
        ratio: -0.25,
        narrow: Some(1.5),
        small: i32::MIN,
        mode: Mode::BetaMode,
        level: Level::Neg3,
        weights: [("__proto__".into(), 42), ("a".into(), -1)].into(),
        stamp: "2026-01-01T00:00:00Z".into(),
    };
    let extra = Extensible {
        name: "ok".into(),
        additional_properties: [("bonus".into(), 8)].into(),
    };

    fs::write("wire/rust/count", encode_count(&-MAX).unwrap()).unwrap();
    fs::write("wire/rust/mode", encode_mode(&Mode::BetaMode).unwrap()).unwrap();
    fs::write(
        "wire/rust/binary",
        encode_payload_bytes(&packet.raw_data).unwrap(),
    )
    .unwrap();
    fs::write("wire/rust/packet", encode_packet(&packet).unwrap()).unwrap();
    fs::write("wire/rust/omitted", encode_envelope(&envelope).unwrap()).unwrap();
    envelope.maybe_count = OptionalNullable::Null;
    envelope.items.push(packet);
    fs::write("wire/rust/nil", encode_envelope(&envelope).unwrap()).unwrap();
    fs::write("wire/rust/choice", encode_choice(&choice).unwrap()).unwrap();
    fs::write("wire/rust/scalars", encode_scalars(&scalars).unwrap()).unwrap();
    fs::write("wire/rust/extra", encode_extensible(&extra).unwrap()).unwrap();
    let family = Family {
        child: OptionalNullable::Null,
    };
    fs::write("wire/rust/family", encode_family(&family).unwrap()).unwrap();
    let map = NamedMap {
        additional_properties: ORDERED.map(|(key, value)| (key.to_owned(), value)).into(),
    };
    fs::write("wire/rust/ordered", encode_named_map(&map).unwrap()).unwrap();
}

fn read_messages() {
    let mut map = NamedMap {
        additional_properties: Default::default(),
    };
    assert!(encode_named_map(&map).is_err());
    assert!(decode_named_map(&[0x80]).is_err());
    map.additional_properties.insert("id".into(), 0);
    map.additional_properties.insert("bonus".into(), 42);
    let decoded = decode_named_map(&encode_named_map(&map).unwrap()).unwrap();
    assert_eq!(decoded.additional_properties, map.additional_properties);
    let mut holder = MapHolder {
        values: Default::default(),
    };
    assert!(encode_map_holder(&holder).is_err());
    assert!(decode_map_holder(b"\x81\xa6values\x80").is_err());
    holder.values.insert("id".into(), 7);
    assert_eq!(
        decode_map_holder(&encode_map_holder(&holder).unwrap())
            .unwrap()
            .values,
        holder.values
    );

    assert!(matches!(
        decode_maybe_child(&[0xc0]).unwrap(),
        Nullable::Null
    ));
    assert_eq!(encode_maybe_child(&Nullable::Null).unwrap(), [0xc0]);
    let missing = Family {
        child: OptionalNullable::Missing,
    };
    assert_eq!(encode_family(&missing).unwrap(), [0x80]);
    assert!(matches!(
        decode_family(&[0x80]).unwrap().child,
        OptionalNullable::Missing
    ));
    let present = Family {
        child: OptionalNullable::Value(MaybeChildValue { id: 1 }),
    };
    assert!(matches!(
        decode_family(&encode_family(&present).unwrap())
            .unwrap()
            .child,
        OptionalNullable::Value(MaybeChildValue { id: 1 })
    ));
    for producer in ["typescript", "httpx", "requests"] {
        let read = |name: &str| fs::read(format!("wire/{producer}/{name}")).unwrap();
        let ordered = decode_named_map(&read("ordered")).unwrap();
        assert!(
            ordered
                .additional_properties
                .iter()
                .map(|(key, value)| (key.as_str(), *value))
                .eq(ORDERED),
            "{producer}: dictionary order or values changed"
        );
        assert!(matches!(
            decode_family(&read("family")).unwrap().child,
            OptionalNullable::Null
        ));
        assert_eq!(decode_count(&read("count")).unwrap(), -MAX);
        assert_eq!(decode_mode(&read("mode")).unwrap(), Mode::BetaMode);
        assert_eq!(decode_payload_bytes(&read("binary")).unwrap(), DATA);
        let packet = decode_packet(&read("packet")).unwrap();
        assert_eq!((packet.count, packet.raw_data.as_slice()), (MAX, DATA));
        for (name, expected, count) in [
            ("omitted", OptionalNullable::Missing, 1),
            ("nil", OptionalNullable::Null, 2),
        ] {
            let envelope = decode_envelope(&read(name)).unwrap();
            assert_eq!(envelope.maybe_count, expected);
            assert_eq!(envelope.revision, Nullable::Null);
            assert_eq!(envelope.seq, None);
            assert_eq!(envelope.items.len(), count);
            assert_eq!(envelope.items[0].count, -MAX);
            assert!(envelope.items[0].raw_data.is_empty());
            if let Some(second) = envelope.items.get(1) {
                assert_eq!((second.count, second.raw_data.as_slice()), (MAX, DATA));
            }
        }
        assert!(matches!(
            decode_choice(&read("choice")).unwrap(),
            Choice::VariantA {
                value: 7,
                note: None,
                opt_note: OptionalNullable::Null,
            }
        ));
        let scalars = decode_scalars(&read("scalars")).unwrap();
        assert_eq!(scalars.label, "雨");
        assert!(scalars.flag);
        assert_eq!(scalars.stamp, "2026-01-01T00:00:00Z");
        assert_eq!((scalars.level, scalars.mode), (Level::Neg3, Mode::BetaMode));
        assert_eq!(
            (scalars.small, scalars.ratio, scalars.narrow),
            (i32::MIN, -0.25, Some(1.5))
        );
        assert_eq!(scalars.weights.len(), 2);
        assert_eq!(scalars.weights["__proto__"], 42);
        assert_eq!(scalars.weights["a"], -1);
        let extra = decode_extensible(&read("extra")).unwrap();
        assert_eq!(extra.name, "ok");
        assert_eq!(extra.additional_properties.len(), 1);
        assert_eq!(extra.additional_properties["bonus"], 8);
    }
    let exact = fs::read("wire/httpx/exact").unwrap();
    assert_eq!(decode_scalars(&exact).unwrap().narrow, Some(16_777_218.0));
    assert!(decode_scalars(&fs::read("wire/httpx/rounded").unwrap()).is_err());
    let unsafe_number = fs::read("wire/httpx/unsafe-number").unwrap();
    assert!(decode_scalars(&unsafe_number).is_err());

    // Run the same named wire counterexamples in all three languages.
    for line in fs::read_to_string("invalid.txt").unwrap().lines() {
        let (schema, rest) = line.split_once(' ').unwrap();
        let (hex, _) = rest.split_once(' ').unwrap();
        let bytes: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let rejected = match schema {
            "Count" => decode_count(&bytes).is_err(),
            "Packet" => decode_packet(&bytes).is_err(),
            "Envelope" => decode_envelope(&bytes).is_err(),
            "Choice" => decode_choice(&bytes).is_err(),
            "Extensible" => decode_extensible(&bytes).is_err(),
            other => panic!("unknown schema: {other}"),
        };
        assert!(rejected, "unexpectedly accepted {line}");
    }
}
