use http_message_pack_fixture::runtime::client::Client;

mod cases;
mod fixtures;

const DEFAULT_ACCEPT: Option<&str> = Some("*/*");

fn make_client(url: &str) -> Client {
    Client::new(url)
}
