use rust_union_first_match::apis::{GetChoiceError, GetChoiceResponse, SelectionApi};
use rust_union_first_match::runtime::client::Client;

mod cases;

async fn request(status: &str, body: &'static str) -> Result<GetChoiceResponse, GetChoiceError> {
    let url = test_server::spawn_one_response_server(status, body);
    let client =
        Client::<aioduct::runtime::TokioRuntime, aioduct::runtime::tokio_rt::TcpConnector>::new(
            &url,
        );
    SelectionApi::new(&client).get_choice().await
}
