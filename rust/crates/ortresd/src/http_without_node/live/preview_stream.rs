//! `/api/preview-stream/*`: the picture, the downloads and the uploads of a preview tab whose
//! browser runs in the server. That needs Node, so there is no such tab here: whoever may ask gets
//! the code that Node gives for a tab that is gone, with the reason.

use axum::body::Body;
use axum::http::{Method, StatusCode};
use futures::StreamExt as _;
use reqwest::Url;

use super::super::Request;
use super::{Answer, Doors, Rest, access, close, text};
use crate::socket::direct::choose_protocol;

pub(super) const PREFIX: &str = "/api/preview-stream";
pub(super) const UPLOAD: &str = "/api/preview-stream/upload";
const READ: &str = "orchestration:read";
/// `TAB_GONE_CODE`.
const TAB_GONE: u16 = 4404;
/// `UPLOAD_MAX_FILE_BYTES`, for all files together.
const MAX_UPLOAD_BYTES: usize = 100 * 1024 * 1024;

fn names(url: &Url, name: &str) -> bool {
    let value = url.query_pairs().find(|(key, _)| key == name);
    value.is_some_and(|(_, value)| !value.is_empty())
}

pub(super) async fn answer(doors: &Doors, request: &Request, rest: Rest) -> Answer {
    let not_found = || Ok(text(StatusCode::NOT_FOUND, "Not Found"));
    let admit = |scope| access::admit(&doors.sign_in, &request.read, scope);
    match (request.url.path(), rest) {
        ("/api/preview-stream/download", _) => {
            admit(READ).await?;
            not_found()
        }
        (UPLOAD, Rest::Body(body)) if request.parts.method == Method::POST => {
            admit("preview:operate").await?;
            if !is_taken(body).await {
                return Ok(text(StatusCode::PAYLOAD_TOO_LARGE, ""));
            }
            let message =
                "Browser tabs on the server need Node, and this Ortres server runs without it.";
            Ok(text(StatusCode::CONFLICT, message))
        }
        (UPLOAD, _) => Ok(text(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")),
        ("/api/preview-stream/ws", Rest::Socket(upgrade)) => {
            admit(READ).await?;
            if !names(&request.url, "threadId") || !names(&request.url, "tabId") {
                return not_found();
            }
            // A refused upgrade reads as a failed sign-in to clients, so it is a close code.
            let upgrade = choose_protocol(&request.parts.headers, *upgrade);
            Ok(upgrade.on_upgrade(|client| {
                close(client, TAB_GONE, "Browser tabs on the server need Node")
            }))
        }
        _ => not_found(),
    }
}

/// Reads an upload to its end, as a client that is answered earlier can miss the answer.
async fn is_taken(body: Body) -> bool {
    let mut left = MAX_UPLOAD_BYTES;
    let mut chunks = body.into_data_stream();
    while let Some(Ok(chunk)) = chunks.next().await {
        match left.checked_sub(chunk.len()) {
            Some(rest) => left = rest,
            None => return false,
        }
    }
    true
}
