//! How the gateway reaches an inference server.

use std::io;
use std::sync::Arc;

use axum::body::Bytes;
use axum::http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, USER_AGENT};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _};
use reqwest::Url;

use crate::fetch_client::StreamingClient;

/// No `Debug`: the headers hold the server's key.
pub struct UpstreamRequest {
    pub method: Method,
    pub url: String,
    pub headers: HeaderMap,
    pub body: Option<Bytes>,
}

pub type UpstreamBody = BoxStream<'static, io::Result<Bytes>>;

/// Dropping the body gives the request up.
pub struct UpstreamReply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: UpstreamBody,
}

/// Follows no redirect, so the key never reaches another origin. A request that got no answer fails
/// with Node's error code when there is one.
pub type SendUpstream =
    Arc<dyn Fn(UpstreamRequest) -> BoxFuture<'static, Result<UpstreamReply, String>> + Send + Sync>;

pub fn send_upstream() -> SendUpstream {
    let client = Arc::new(StreamingClient::default());
    Arc::new(move |request| {
        let client = Arc::clone(&client);
        async move { send(&client, request).await }.boxed()
    })
}

async fn send(client: &StreamingClient, sent: UpstreamRequest) -> Result<UpstreamReply, String> {
    let url = Url::parse(&sent.url).map_err(|_| "Invalid URL".to_owned())?;
    let mut request = reqwest::Request::new(sent.method, url);
    let headers = request.headers_mut();
    *headers = sent.headers;
    headers.insert(USER_AGENT, HeaderValue::from_static("node"));
    // Nothing here can decode another one.
    headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    *request.body_mut() = sent.body.map(reqwest::Body::from);
    let reply = client.send(request).await?;
    let encoding = reply.headers().get(CONTENT_ENCODING);
    if encoding.is_some_and(|encoding| encoding != "identity") {
        return Err("the reply is encoded although it was not to be".to_owned());
    }
    Ok(UpstreamReply {
        status: reply.status(),
        headers: reply.headers().clone(),
        body: (reply.bytes_stream())
            .map(|chunk| chunk.map_err(|_| broken()))
            .boxed(),
    })
}

/// Without the cause, which can name the server.
pub fn broken() -> io::Error {
    io::Error::other("the inference server's reply broke off")
}

pub async fn read_whole(mut body: UpstreamBody) -> io::Result<Bytes> {
    let mut whole = Vec::new();
    while let Some(chunk) = body.next().await {
        whole.extend_from_slice(&chunk?);
    }
    Ok(whole.into())
}
