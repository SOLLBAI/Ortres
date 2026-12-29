//! `layerAssetRoute` of `apps/server/src/http.ts`, with the CORS and compression middleware Node
//! puts around every route. `None` leaves the request to Node, before a byte is answered.

use std::collections::HashMap;
use std::io::{self, Write};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Response, StatusCode};
use flate2::Compression;
use flate2::write::{GzEncoder, ZlibEncoder};
use futures::Stream;
use ortres_shared::js_text::js_trim;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use super::asset_access::resolve_asset::ResolvedAsset;
use super::asset_access::{ASSET_ROUTE_PREFIX, AssetAccess};
use super::asset_response::{
    AssetBody, AssetResponse, Chunks, asset_file_response, bytes_response,
};
use super::source_control_media::{self, MediaAsset, MediaRange, SourceControlMedia};

const CHUNK_BYTES: usize = 64 * 1024;
/// `minSize` of `HttpMiddleware.compression`.
const COMPRESSION_MIN_BYTES: u64 = 1024;
/// `defaultLevels` of the same, for gzip and deflate.
const COMPRESSION_LEVEL: u32 = 6;

/// The path's two parts after the prefix, only when `new URL` leaves the path as it is. Node
/// matches the rewritten path, so a path it would rewrite is Node's to read.
fn asset_suffix(path: &str) -> Option<&str> {
    let suffix = path.strip_prefix(ASSET_ROUTE_PREFIX)?.strip_prefix('/')?;
    let kept = suffix
        .bytes()
        .all(|byte| byte.is_ascii_graphic() && !b"\\\"#<>?^`{}".contains(&byte));
    let dot_segment = suffix.split('/').any(|segment| {
        matches!(
            segment.to_ascii_lowercase().as_str(),
            "." | ".." | "%2e" | ".%2e" | "%2e." | "%2e%2e"
        )
    });
    (kept && !dot_segment).then_some(suffix)
}

/// A header as Node reads it: repeats are joined.
pub fn request_header(headers: &HeaderMap, name: &str) -> Option<String> {
    let values: Vec<_> = headers
        .get_all(name)
        .iter()
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
        .collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// Who opens what `AssetAccess::served_by_node` names.
#[derive(Clone, Copy)]
pub enum Rest<'a> {
    Node,
    /// There is no Node. Without `SourceControlMedia` this server can ask no host.
    Here(Option<&'a SourceControlMedia>),
}

/// Answers `GET` and `HEAD` under `/api/assets/`; `path` is the request's, still encoded.
pub async fn serve(
    access: &AssetAccess,
    rest: Rest<'_>,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
) -> Option<Response<Body>> {
    let head = *method == Method::HEAD;
    if !head && *method != Method::GET {
        return None;
    }
    let suffix = asset_suffix(path)?;
    let response = match suffix
        .split_once('/')
        .filter(|(token, _)| !token.is_empty())
    {
        None => AssetResponse::text(404, "Not Found"),
        Some((token, relative_path)) => {
            if matches!(rest, Rest::Node) && access.served_by_node(token).await {
                return None;
            }
            match access.resolve_asset(token, relative_path).await {
                None => AssetResponse::text(404, "Not Found"),
                Some(ResolvedAsset::Bytes { bytes, mime_type }) => bytes_response(bytes, mime_type),
                Some(ResolvedAsset::SourceControlMedia {
                    url,
                    cwd,
                    repository,
                    expires_at,
                }) => {
                    // `served_by_node` keeps these from here.
                    let Rest::Here(media) = rest else {
                        return None;
                    };
                    let asset = MediaAsset {
                        url,
                        cwd,
                        repository,
                        remaining_ms: expires_at.saturating_sub((access.now_ms)()),
                    };
                    let range = MediaRange {
                        range: request_header(headers, "range"),
                        if_range: request_header(headers, "if-range"),
                    };
                    let definitions = &access.source_control_definitions;
                    source_control_media::respond(media, definitions, asset, range).await
                }
                Some(ResolvedAsset::File(file)) => {
                    let range = request_header(headers, "range");
                    let if_range = request_header(headers, "if-range");
                    asset_file_response(file, head, range.as_deref(), if_range.as_deref()).await
                }
            }
        }
    };
    let accept_encoding = request_header(headers, "accept-encoding");
    Some(send(response, head, accept_encoding.as_deref()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Algorithm {
    Gzip,
    Deflate,
}

impl Algorithm {
    fn name(self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::Deflate => "deflate",
        }
    }
}

/// `negotiate` of effect's compression, over what ortresd can write: Node also has `br`, which it
/// prefers.
fn negotiate(header: &str) -> Option<Algorithm> {
    let mut accepted = HashMap::new();
    for part in header.split(',') {
        let member = js_trim(part).to_lowercase();
        let (name, quality) = match member.split_once(';') {
            None => (member.as_str(), None),
            Some((name, quality)) => (
                name.trim_end_matches([' ', '\t']),
                Some(quality.trim_start_matches([' ', '\t'])),
            ),
        };
        if member.is_empty() {
            continue;
        }
        let token = |byte: u8| byte.is_ascii_alphanumeric() || b"!#$%&'*+.^_`|~-".contains(&byte);
        if name.is_empty() || !name.bytes().all(token) {
            return None;
        }
        let quality = match quality {
            None => 1.0,
            Some(quality) => quality_of(quality.strip_prefix("q=")?)?,
        };
        accepted.insert(name.to_owned(), quality);
    }
    [Algorithm::Gzip, Algorithm::Deflate]
        .into_iter()
        .find(|algorithm| {
            let quality = accepted.get(algorithm.name()).or_else(|| accepted.get("*"));
            quality.is_some_and(|quality| *quality > 0.0)
        })
}

/// `0(\.[0-9]{0,3})?|1(\.0{0,3})?`.
fn quality_of(text: &str) -> Option<f64> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let fits = fraction.len() <= 3
        && match whole {
            "0" => fraction.bytes().all(|byte| byte.is_ascii_digit()),
            "1" => fraction.bytes().all(|byte| byte == b'0'),
            _ => false,
        };
    if fits { text.parse().ok() } else { None }
}

/// `defaultCompressible`.
fn compressible(content_type: &str) -> bool {
    let kind = content_type.split(';').next().unwrap_or(content_type);
    let kind = js_trim(kind).to_lowercase();
    kind.starts_with("text/")
        || matches!(
            kind.as_str(),
            "application/json"
                | "application/javascript"
                | "application/xml"
                | "image/svg+xml"
                | "application/wasm"
        )
        || kind.ends_with("+json")
        || kind.ends_with("+xml")
}

fn add_vary(response: &mut AssetResponse) {
    response.set("vary", "Accept-Encoding");
}

/// Whether to compress, after setting the headers that go with the choice.
fn compression(response: &mut AssetResponse, accept_encoding: Option<&str>) -> Option<Algorithm> {
    let length = match &response.body {
        AssetBody::Empty => return None,
        AssetBody::Bytes(bytes) => u64::try_from(bytes.len()).ok()?,
        AssetBody::File { length, .. } => *length,
        AssetBody::Stream(_) => response
            .header("content-length")
            .and_then(|length| length.parse().ok())
            .unwrap_or(u64::MAX),
    };
    if matches!(response.status, 0..200 | 204 | 206 | 304) {
        return None;
    }
    let no_transform = response.header("cache-control").is_some_and(|value| {
        value
            .split([',', ' ', ';'])
            .any(|word| word.eq_ignore_ascii_case("no-transform"))
    });
    if no_transform || !response.header("content-type").is_some_and(compressible) {
        return None;
    }
    let algorithm = accept_encoding.and_then(negotiate);
    add_vary(response);
    let algorithm = algorithm.filter(|_| length >= COMPRESSION_MIN_BYTES)?;
    response.set("content-encoding", algorithm.name());
    response.remove("content-length");
    if let Some(etag) = response
        .header("etag")
        .filter(|etag| !etag.starts_with("W/"))
    {
        response.set("etag", format!("W/{etag}"));
    }
    Some(algorithm)
}

enum Encoder {
    Gzip(GzEncoder<Vec<u8>>),
    Deflate(ZlibEncoder<Vec<u8>>),
}

impl Encoder {
    fn new(algorithm: Algorithm) -> Self {
        let level = Compression::new(COMPRESSION_LEVEL);
        match algorithm {
            Algorithm::Gzip => Self::Gzip(GzEncoder::new(Vec::new(), level)),
            Algorithm::Deflate => Self::Deflate(ZlibEncoder::new(Vec::new(), level)),
        }
    }

    /// What `chunk` turns into so far.
    fn write(&mut self, chunk: &[u8]) -> io::Result<Vec<u8>> {
        match self {
            Self::Gzip(encoder) => {
                encoder.write_all(chunk)?;
                Ok(std::mem::take(encoder.get_mut()))
            }
            Self::Deflate(encoder) => {
                encoder.write_all(chunk)?;
                Ok(std::mem::take(encoder.get_mut()))
            }
        }
    }

    fn finish(self) -> io::Result<Vec<u8>> {
        match self {
            Self::Gzip(encoder) => encoder.finish(),
            Self::Deflate(encoder) => encoder.finish(),
        }
    }
}

/// `length` bytes of the file from `offset`. A file that shrank ends the response with an error, as
/// Node's `strictContentLength` does; one that grew is cut.
fn file_chunks(
    file: tokio::fs::File,
    offset: u64,
    length: u64,
) -> impl Stream<Item = io::Result<Bytes>> + Send {
    futures::stream::try_unfold(
        (file, Some(offset), length),
        |(mut file, seek, remaining)| async move {
            if remaining == 0 {
                return Ok(None);
            }
            if let Some(offset) = seek {
                file.seek(io::SeekFrom::Start(offset)).await?;
            }
            let size = usize::try_from(remaining).map_or(CHUNK_BYTES, |left| left.min(CHUNK_BYTES));
            let mut chunk = vec![0; size];
            let read = file.read(&mut chunk).await?;
            if read == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            chunk.truncate(read);
            let remaining = remaining.saturating_sub(u64::try_from(read).unwrap_or(remaining));
            Ok(Some((Bytes::from(chunk), (file, None, remaining))))
        },
    )
}

fn compressed_chunks(
    chunks: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
    algorithm: Algorithm,
) -> impl Stream<Item = io::Result<Bytes>> + Send {
    use futures::StreamExt;
    futures::stream::try_unfold(
        (Box::pin(chunks), Some(Encoder::new(algorithm))),
        |(mut chunks, encoder)| async move {
            let Some(mut encoder) = encoder else {
                return Ok(None);
            };
            // The encoder holds input back; an empty frame would end a chunked body.
            loop {
                let Some(chunk) = chunks.next().await else {
                    let rest = Bytes::from(encoder.finish()?);
                    return Ok(Some((rest, (chunks, None))));
                };
                let out = encoder.write(&chunk?)?;
                if !out.is_empty() {
                    return Ok(Some((Bytes::from(out), (chunks, Some(encoder)))));
                }
            }
        },
    )
}

/// `bytes` as the same middleware sends a compressible body, with its `content-encoding`. `None`
/// sends them as they are. Node does not know the length of a `streamed` body.
pub fn encoded_body(
    bytes: &[u8],
    streamed: bool,
    accept_encoding: Option<&str>,
) -> Option<(Vec<u8>, &'static str)> {
    let small = u64::try_from(bytes.len()).is_ok_and(|length| length < COMPRESSION_MIN_BYTES);
    if small && !streamed {
        return None;
    }
    let algorithm = negotiate(accept_encoding?)?;
    let bytes = compressed_bytes(bytes, algorithm).ok()?;
    Some((bytes, algorithm.name()))
}

fn compressed_bytes(bytes: &[u8], algorithm: Algorithm) -> io::Result<Vec<u8>> {
    let mut encoder = Encoder::new(algorithm);
    let mut out = encoder.write(bytes)?;
    out.extend(encoder.finish()?);
    Ok(out)
}

/// The answer on the wire.
pub fn send(
    mut response: AssetResponse,
    head: bool,
    accept_encoding: Option<&str>,
) -> Response<Body> {
    let algorithm = compression(&mut response, accept_encoding);
    response.set("access-control-allow-origin", "*");
    let body = std::mem::replace(&mut response.body, AssetBody::Empty);
    // A `HEAD` answers no byte; an empty stream keeps the server from stating a length of its own.
    let body = if head {
        Body::from_stream(futures::stream::empty::<io::Result<Bytes>>())
    } else {
        match (body, algorithm) {
            (AssetBody::Empty, _) => Body::empty(),
            (AssetBody::Bytes(bytes), None) => Body::from(bytes),
            (AssetBody::Bytes(bytes), Some(algorithm)) => {
                match compressed_bytes(&bytes, algorithm) {
                    Ok(bytes) => {
                        response.set("content-length", bytes.len().to_string());
                        Body::from(bytes)
                    }
                    Err(_) => return failed(),
                }
            }
            (
                AssetBody::File {
                    file,
                    offset,
                    length,
                },
                None,
            ) => Body::from_stream(file_chunks(file, offset, length)),
            (
                AssetBody::File {
                    file,
                    offset,
                    length,
                },
                Some(algorithm),
            ) => Body::from_stream(compressed_chunks(
                file_chunks(file, offset, length),
                algorithm,
            )),
            (AssetBody::Stream(Chunks(chunks)), None) => Body::from_stream(chunks),
            (AssetBody::Stream(Chunks(chunks)), Some(algorithm)) => {
                Body::from_stream(compressed_chunks(chunks, algorithm))
            }
        }
    };
    let mut answer = Response::builder().status(response.status);
    for (name, value) in &response.headers {
        answer = answer.header(*name, value.as_bytes());
    }
    // A stored content type with a line break in it, which Node refuses to write too.
    answer.body(body).unwrap_or_else(|_| failed())
}

fn failed() -> Response<Body> {
    let mut answer = Response::new(Body::from("Internal Server Error"));
    *answer.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
    answer
}

#[cfg(test)]
#[path = "asset_route_tests.rs"]
mod tests;
