use utoipa_messagepack_fixture::runtime::client::Client;

mod cases;
mod contract;

const DEFAULT_ACCEPT: Option<&str> = Some("*/*");

fn make_client(url: &str) -> Client {
    Client::new(url)
}
