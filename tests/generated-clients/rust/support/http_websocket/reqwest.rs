use http_websocket_fixture::runtime::auth::BearerAuth;
use http_websocket_fixture::runtime::client::Client;

mod cases;

fn make_client(url: &str) -> Client {
    Client::new(url)
}

fn make_authed_client(url: &str, token: &str) -> Client {
    Client::new(url).with_auth(BearerAuth::new(token))
}

#[tokio::test]
async fn custom_reqwest_client_and_dedicated_websocket_client_connect_cleanly() {
    use http_websocket_fixture::websocket::NotificationsChannel;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_hdr_async(stream, |_req: &Request, mut resp: Response| {
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                "nexus.status.json.v1".parse().unwrap(),
            );
            Ok(resp)
        })
        .await
        .unwrap();
        let _ = ws.close(None).await;
    });

    let http_client = reqwest::Client::new();
    let ws_client = reqwest::Client::builder().http1_only().build().unwrap();
    let client = Client::with_client(http_client, &format!("http://{addr}"))
        .with_websocket_client(ws_client);
    let mut channel = NotificationsChannel::connect(&client).await.unwrap();
    assert_eq!(channel.subprotocol(), "nexus.status.json.v1");
    assert!(channel.receive().await.is_none());
    server.await.unwrap();
}
