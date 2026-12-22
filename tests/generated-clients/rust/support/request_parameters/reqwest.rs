use std::convert::identity as into_future;

use rust_request_parameters::runtime::client::Client as TestClient;

mod cases;

const ITEMS_QUERY: &str = "id=3%2C1&unit%25Label=4%2C2";
const IDS_ONLY: &str = "id=3%2C1";
