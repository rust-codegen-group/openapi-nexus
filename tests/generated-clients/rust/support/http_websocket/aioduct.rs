use std::sync::Arc;

use http_websocket_fixture::runtime::auth::BearerAuth;
use http_websocket_fixture::runtime::client::Client;

mod cases;

type TestClient = Client<aioduct::runtime::TokioRuntime, aioduct::runtime::tokio_rt::TcpConnector>;

fn make_client(url: &str) -> TestClient {
    TestClient::new(url)
}

fn make_authed_client(url: &str, token: &str) -> TestClient {
    TestClient::new(url).with_auth(Arc::new(BearerAuth::new(token)))
}
