pub mod auth;
pub mod mpris;
pub mod music;
pub mod plan;
pub mod web;

use std::time::Duration;

/// HTTP timeout for every Spotify call.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

/// A client with the 5 s timeout, for both the accounts and the Web API hosts.
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .expect("reqwest client builds with static config")
}
