//! The same schemas generated with `[messagepack] unknown_fields = "reject"`.

use message_pack_exports_reject_unknown::MessagePackExportsRejectUnknownError as Error;
use message_pack_exports_reject_unknown::messagepack::{
    decode_choice, decode_extensible, decode_packet,
};

#[test]
fn rejects_undeclared_record_and_case_keys() {
    let packet = b"\x83\xa5count\x2a\xa1x\x00\xa8raw-data\xc4\x00";
    assert!(matches!(decode_packet(packet), Err(Error::UnknownField(key)) if key == "x"));
    assert_eq!(
        decode_packet(b"\x82\xa5count\x2a\xa8raw-data\xc4\x00")
            .unwrap()
            .count,
        42
    );

    let case = b"\x82\xa4kind\xa9variant-b\xa5extra\xc0";
    assert!(matches!(decode_choice(case), Err(Error::UnknownField(key)) if key == "extra"));
}

#[test]
fn additional_properties_still_accept_undeclared_keys() {
    let bytes = b"\x82\xa4name\xa1n\xa1a\x01";
    assert_eq!(
        decode_extensible(bytes).unwrap().additional_properties["a"],
        1
    );
}
