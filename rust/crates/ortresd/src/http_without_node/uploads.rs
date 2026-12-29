//! `layerAttachmentUploadRoute` of `apps/server/src/http.ts`: the files of the composer. The link
//! itself is the credential.

use axum::body::Body;
use futures::StreamExt as _;

use super::{Answer, Request, failed};
use crate::assets::asset_access::AssetAccess;
use crate::assets::asset_response::{AssetBody, AssetResponse};
use crate::assets::asset_route::request_header;
use crate::assets::attachment_upload::{
    AttachmentUploadBody, StoreAttachmentUploadResult, store_attachment_upload,
    validate_attachment_upload_token,
};
use crate::provider::document_text;

/// `ATTACHMENT_UPLOAD_ROUTE_PREFIX`, with its slash.
pub(super) const PREFIX: &str = "/api/attachments/upload/";

/// The body up to the chunk that goes past `size_bytes`; `None` when the client left.
async fn chunks(body: Body, size_bytes: u64) -> Option<Vec<Vec<u8>>> {
    let mut stream = body.into_data_stream();
    let mut chunks = Vec::new();
    let mut received = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.ok()?;
        received += chunk.len() as u64;
        chunks.push(chunk.to_vec());
        if received > size_bytes {
            break;
        }
    }
    Some(chunks)
}

pub(super) async fn store(assets: Option<&AssetAccess>, request: &Request, body: Body) -> Answer {
    let assets = assets.ok_or_else(failed)?;
    let token = request.url.path().strip_prefix(PREFIX).unwrap_or_default();
    let now = u64::try_from((assets.now_ms)()).unwrap_or_default();
    let Some(claims) = validate_attachment_upload_token(token, &assets.signer, now) else {
        return Ok(AssetResponse::text(404, "Not Found"));
    };
    let stated = request_header(&request.parts.headers, "content-length");
    if stated.is_some_and(|stated| stated.trim().parse::<u64>() != Ok(claims.size_bytes)) {
        let refusal = "Content-Length must match the upload size.";
        return Ok(AssetResponse::text(400, refusal));
    }
    let Some(chunks) = chunks(body, claims.size_bytes).await else {
        return Ok(AssetResponse::text(500, "Failed to persist upload."));
    };
    let documents = document_text::stored_only();
    let stored = store_attachment_upload(
        &claims,
        AttachmentUploadBody::Chunks(chunks),
        &assets.attachments_dir,
        &documents,
    );
    Ok(match stored.await {
        StoreAttachmentUploadResult::Ok => AssetResponse {
            status: 204,
            headers: Vec::new(),
            body: AssetBody::Empty,
        },
        StoreAttachmentUploadResult::Failed { status, detail } => {
            AssetResponse::text(status, &detail)
        }
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_no_further_than_the_chunk_past_the_size() {
        let read = async |size_bytes| {
            let parts = ["abc", "def", "ghi"].map(|part| Ok::<_, std::io::Error>(part));
            let body = Body::from_stream(futures::stream::iter(parts));
            chunks(body, size_bytes).await.unwrap().concat()
        };
        assert_eq!(read(9).await, b"abcdefghi");
        assert_eq!(read(4).await, b"abcdef");
    }

    #[tokio::test]
    async fn a_client_that_left_stores_nothing() {
        let broken = [Ok("abc"), Err(std::io::Error::other("left"))];
        let body = Body::from_stream(futures::stream::iter(broken));
        assert_eq!(chunks(body, 9).await, None);
    }
}
