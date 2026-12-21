use rust_model_fields::RustModelFieldsError;
use rust_model_fields::apis::{DefaultApi, SubmitItemResponse};
use rust_model_fields::models::SubmitItemMultipartRequestBody;
use rust_model_fields::runtime::UploadFile;
use rust_model_fields::runtime::client::Client;

mod cases;

async fn remove(
    url: &str,
    body: &rust_model_fields::models::RemoveItemMultipartRequestBody,
) -> Result<u16, RustModelFieldsError> {
    let client =
        Client::<aioduct::runtime::TokioRuntime, aioduct::runtime::tokio_rt::TcpConnector>::new(
            url,
        );
    Ok(DefaultApi::new(&client)
        .remove_item(body)
        .await?
        .status_code)
}

fn sample_request() -> SubmitItemMultipartRequestBody {
    SubmitItemMultipartRequestBody {
        r#box: UploadFile::new(b"hello".to_vec(), "box.bin"),
        self_: "self-value".to_owned(),
        self_2: None,
        r#try: Some("try-value".to_owned()),
    }
}

async fn submit(
    status: &str,
    body: &'static str,
) -> Result<SubmitItemResponse, RustModelFieldsError> {
    let url = test_server::spawn_one_response_server(status, body);
    let client =
        Client::<aioduct::runtime::TokioRuntime, aioduct::runtime::tokio_rt::TcpConnector>::new(
            &url,
        );
    DefaultApi::new(&client)
        .submit_item(&sample_request())
        .await
}
