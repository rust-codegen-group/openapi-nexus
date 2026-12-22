//! Check the actual request line before any URL decoding or query normalization.

use super::{IDS_ONLY, ITEMS_QUERY, TestClient, into_future};
use rust_request_parameters::apis::DefaultApi;
use test_server::spawn_capturing_server;

#[tokio::test]
async fn query_keys_and_header_names_are_wire_strings_not_rust_identifiers() {
    let (url, requests) = spawn_capturing_server("204 No Content", None, vec![]);
    let client = TestClient::new(&url);
    let api = DefaultApi::new(&client);
    into_future(api.search(
        Some(false),
        "a&b",
        &Some("v+1".into()),
        17,
        &Some("exact".into()),
    ))
    .await
    .unwrap();

    let sent = requests.recv().unwrap();
    // A literal backslash followed by 'n' must not become a newline (%0A).
    assert_eq!(
        sent.head.lines().next(),
        Some("GET /search?type=false&record%22key=a%26b&part%5Cnumber=v%2B1 HTTP/1.1")
    );
    assert_eq!(sent.header("X-Rate%Limit"), Some("17"));
    assert_eq!(sent.header("match"), Some("exact"));
}

#[tokio::test]
async fn omitted_parameters_leave_only_required_query_and_header_values() {
    let (url, requests) = spawn_capturing_server("204 No Content", None, vec![]);
    let client = TestClient::new(&url);
    let api = DefaultApi::new(&client);
    into_future(api.search(None, "key", &None, 0, &None))
        .await
        .unwrap();

    let sent = requests.recv().unwrap();
    assert_eq!(
        sent.head.lines().next(),
        Some("GET /search?record%22key=key HTTP/1.1")
    );
    assert_eq!(sent.header("X-Rate%Limit"), Some("0"));
    assert_eq!(sent.header("match"), None);
}

#[tokio::test]
async fn colliding_arguments_keep_distinct_values_and_original_wire_keys() {
    let (url, requests) = spawn_capturing_server("204 No Content", None, vec![]);
    let client = TestClient::new(&url);
    let api = DefaultApi::new(&client);
    into_future(api.lookup("a", "b", "c", "d", "e", "f", "g", "h"))
        .await
        .unwrap();

    let sent = requests.recv().unwrap();
    assert_eq!(
        sent.head.lines().next(),
        Some("GET /lookup/a?2fa=b&param_2fa=c&path=d&query-parts=e&self=f HTTP/1.1")
    );
    assert_eq!(sent.header("req"), Some("g"));
    assert_eq!(sent.header("crate"), Some("h"));
}

#[tokio::test]
async fn arrays_preserve_backend_query_encoding_and_comma_separated_headers() {
    for (labels, tags, query, tag_header) in [
        (Some(vec![4, 2]), Some(vec![8, 6]), ITEMS_QUERY, Some("8,6")),
        (None, None, IDS_ONLY, None),
    ] {
        let (url, requests) = spawn_capturing_server("204 No Content", None, vec![]);
        let client = TestClient::new(&url);
        let api = DefaultApi::new(&client);
        into_future(api.list_items(&[3, 1], &labels, &[7, 5], &tags))
            .await
            .unwrap();

        let sent = requests.recv().unwrap();
        assert_eq!(
            sent.head.lines().next().unwrap(),
            format!("GET /items?{query} HTTP/1.1")
        );
        assert_eq!(sent.header("X-Ids"), Some("7,5"));
        assert_eq!(sent.header("X-Tags"), tag_header);
    }
}
