use utoipa_messagepack_fixture::runtime::client::Client;

mod cases;
mod contract;

const DEFAULT_ACCEPT: Option<&str> = None;

type TestClient = Client<aioduct::runtime::TokioRuntime, aioduct::runtime::tokio_rt::TcpConnector>;

fn make_client(url: &str) -> TestClient {
    TestClient::new(url)
}
