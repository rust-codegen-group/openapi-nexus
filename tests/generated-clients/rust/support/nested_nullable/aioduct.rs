use nested_nullable_api::NestedNullableApiError;
use nested_nullable_api::apis::{GetValuesResponse, ValuesApi};
use nested_nullable_api::runtime::client::Client;

mod cases;

async fn request(
    status: &str,
    body: &'static str,
) -> Result<GetValuesResponse, NestedNullableApiError> {
    let url = test_server::spawn_one_response_server(status, body);
    let client =
        Client::<aioduct::runtime::TokioRuntime, aioduct::runtime::tokio_rt::TcpConnector>::new(
            &url,
        );
    ValuesApi::new(&client).get_values().await
}
