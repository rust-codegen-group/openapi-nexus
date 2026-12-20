//! Independent HTTP wire samples shared by the synchronous and async clients.

use http_message_pack_fixture::models::{Kind, Record};
use test_server::msgpack_wire::fixmap;

pub(super) fn record_bytes() -> Vec<u8> {
    fixmap(&[
        ("id", b"\x07"),
        ("kind", b"\xa5first"),
        ("payload", b"\xc4\x02\x00\xff"),
        ("label", b"\xc0"),
    ])
}

pub(super) fn problem_bytes() -> Vec<u8> {
    fixmap(&[("code", b"\x2a"), ("detail", b"\xa4gone")])
}

pub(super) fn record() -> Record {
    Record {
        id: 7,
        kind: Kind::Second,
        payload: vec![0x00, 0xff],
        label: Some(None),
    }
}
