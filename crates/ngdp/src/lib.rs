//! NGDP/TACT network client: Blizzard's HTTP patch service and CDN access.

pub mod bpsv;
pub mod buildinfo;
pub mod cdn;
mod error;
pub mod patch;

pub use error::Error;

use std::time::Duration;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) fn build_client() -> reqwest::Client {
    reqwest::Client::builder()
        .read_timeout(REQUEST_TIMEOUT)
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent(format!("bnet-client/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("static client configuration is valid")
}

pub(crate) fn empty_to_none(cell: &str) -> Option<String> {
    if cell.is_empty() {
        None
    } else {
        Some(cell.to_string())
    }
}

#[cfg(test)]
pub(crate) fn fixture_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/agent")
        .join(name)
}

#[cfg(test)]
mod test_http;
