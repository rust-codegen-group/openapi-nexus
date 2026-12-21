use rust_ordered_maps::RustOrderedMapsError;
use rust_ordered_maps::apis::{EchoMapsResponse, MapsApi};
use rust_ordered_maps::models::Input;
use rust_ordered_maps::runtime::client::Client;

mod cases;

async fn echo(url: &str, input: &Input) -> Result<EchoMapsResponse, RustOrderedMapsError> {
    MapsApi::new(&Client::new(url))
        .echo_maps(&input.choices)
        .await
}
