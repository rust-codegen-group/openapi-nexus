use std::convert::identity as into_future;

use rust_request_parameters::runtime::client::Client;

mod cases;

type TestClient = Client<aioduct::runtime::TokioRuntime, aioduct::runtime::tokio_rt::TcpConnector>;

const ITEMS_QUERY: &str = "id=3%2C1&unit%25Label=4%2C2";
const IDS_ONLY: &str = "id=3%2C1";
