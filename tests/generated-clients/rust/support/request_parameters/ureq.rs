use std::future::ready as into_future;

use rust_request_parameters::runtime::client::Client as TestClient;

mod cases;

// ureq emits one query pair per element instead of joining values with commas.
const ITEMS_QUERY: &str = "id=3&id=1&unit%25Label=4&unit%25Label=2";
const IDS_ONLY: &str = "id=3&id=1";
