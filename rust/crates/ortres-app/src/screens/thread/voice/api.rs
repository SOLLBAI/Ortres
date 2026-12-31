//! The server's voice routes (`/api/voice`).

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::data::{Data, DataError};

const TIMEOUT: Duration = Duration::from_secs(30);
/// A model download answers when the file is there.
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// A request to `/api/voice/…` of the environment `environment`: a POST when it has a body.
pub async fn ask(
    data: Arc<Data>,
    environment: String,
    route: &'static [&'static str],
    body: Option<Value>,
    timeout: Option<Duration>,
) -> Result<Value, DataError> {
    let session = data.environment(Some(&environment))?.session();
    let session = session.ok_or(DataError::NotConnected)?;
    let route: Vec<&str> = ["api", "voice"].iter().chain(route).copied().collect();
    let timeout = timeout.unwrap_or(TIMEOUT);
    let answer = match body {
        Some(body) => session.http().post(&route, &body, timeout).await,
        None => session.http().get(&route, &[], timeout).await,
    };
    answer.map_err(|error| DataError::Failed(error.to_string()))
}
