//! `apps/server/src/eventStreamResponse.ts`: server-sent events with a heartbeat, never cached or
//! buffered on the way.

use std::convert::Infallible;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderValue, Response, header};
use futures::future::ready;
use futures::stream::{self, BoxStream};
use futures::{Stream, StreamExt as _};

/// Cloudflare closes idle streams after about 100 seconds.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);

fn heartbeats() -> impl Stream<Item = String> + Send {
    let interval = tokio::time::interval(HEARTBEAT_INTERVAL);
    stream::unfold(interval, |mut interval| async move {
        interval.tick().await;
        Some((": ping\n\n".to_owned(), interval))
    })
}

/// `events` are encoded already. The answer ends with them.
pub(super) fn event_stream(events: BoxStream<'static, String>, head: bool) -> Response<Body> {
    let body = if head {
        Body::from_stream(stream::empty::<Result<Bytes, Infallible>>())
    } else {
        let data = events.map(|event| Some(format!("data: {event}\n\n")));
        // `None` closes the stream, which the heartbeats alone would keep open.
        let data = data.chain(stream::iter([None]));
        let sent = stream::select(data, heartbeats().map(Some))
            .take_while(|event| ready(event.is_some()))
            .filter_map(ready);
        Body::from_stream(sent.map(|event| Ok::<_, Infallible>(Bytes::from(event))))
    };
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_TYPE, "text/event-stream"),
        // `no-transform` keeps proxies from buffering the stream to compress it.
        (header::CACHE_CONTROL, "no-store, no-transform"),
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}
