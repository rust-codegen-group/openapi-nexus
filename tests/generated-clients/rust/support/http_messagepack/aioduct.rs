use http_message_pack_fixture::runtime::client::Client;

mod cases;
mod fixtures;

const DEFAULT_ACCEPT: Option<&str> = None;

type TestClient = Client<aioduct::runtime::TokioRuntime, aioduct::runtime::tokio_rt::TcpConnector>;

fn make_client(url: &str) -> TestClient {
    TestClient::new(url)
}
