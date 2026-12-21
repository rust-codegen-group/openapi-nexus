//! Independent HTTP wire samples shared by the synchronous and async clients.

use http_message_pack_fixture::HttpMessagePackFixtureError;
use http_message_pack_fixture::models::{Kind, Record};
use http_message_pack_fixture::runtime::OptionalNullable;
use test_server::msgpack_wire::fixmap;

pub(super) fn check_conflict(error: &HttpMessagePackFixtureError, media: &str) {
    use http_message_pack_fixture::ErrorBody;
    assert_eq!(error.status_code(), Some(409));
    assert_eq!(error.raw_body(), Some(b"conflict".as_slice()));
    if media == "text/plain; charset=UTF-8" {
        assert!(
            matches!(error.body(), Some(Ok(ErrorBody::GetRecordConflict(text))) if text == "conflict")
        );
    } else {
        assert!(matches!(
            error.body(),
            Some(Err(HttpMessagePackFixtureError::UnexpectedContentType(_)))
        ));
    }
}

pub(super) fn operation_source<'a>(
    error: &'a HttpMessagePackFixtureError,
    expected: &str,
) -> &'a HttpMessagePackFixtureError {
    let HttpMessagePackFixtureError::Operation {
        operation_id,
        source,
    } = error
    else {
        panic!("expected an operation failure, got {error:?}");
    };
    assert_eq!(*operation_id, expected);
    assert!(error.response().is_none());
    source
}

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
        label: OptionalNullable::Null,
    }
}
