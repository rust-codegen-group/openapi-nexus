use rust_ordered_maps::RustOrderedMapsError;
use rust_ordered_maps::apis::{EchoMapsResponse, MapsApi};
use rust_ordered_maps::models::Input;
use rust_ordered_maps::runtime::client::Client;

mod cases;

async fn echo(url: &str, input: &Input) -> Result<EchoMapsResponse, RustOrderedMapsError> {
    let client =
        Client::<aioduct::runtime::TokioRuntime, aioduct::runtime::tokio_rt::TcpConnector>::new(
            url,
        );
    MapsApi::new(&client).echo_maps(&input.choices).await
}
