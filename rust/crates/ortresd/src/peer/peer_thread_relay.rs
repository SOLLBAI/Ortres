#![allow(dead_code)]

//! Port of `apps/server/src/peer/PeerThreadRelay.ts`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::stream::{self, BoxStream};
use serde::Deserialize;
use serde_json::Value;

use super::peer_mcp_client::{
    LINKED_ENVIRONMENTS_OFF, PeerHttp, PeerLinkError, PeerLinkErrorReason, PeerLinks, PeerRequest,
    PeerResponse, Sleep, link_expiry, probe_timeout, with_timeout,
};

const PEER_LINK_THREAD_STREAM_ROUTE: &str = "/api/links/thread/stream";
const PEER_LINK_THREAD_HISTORY_ROUTE: &str = "/api/links/thread/history";
const PEER_LINK_THREAD_ITEM_ROUTE: &str = "/api/links/thread/item";

/// The linked environment sends a heartbeat every 20 seconds, so a stream this quiet has lost its
/// connection without closing it.
const SILENT_STREAM_TIMEOUT: Duration = Duration::from_secs(75);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerLinkThreadInput {
    pub environment_id: String,
    pub thread_id: String,
}

/// `PeerLinkThreadReadError["reason"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerLinkThreadReadReason {
    /// Linked environments is off here.
    Disabled,
    UnknownLink,
    Expired,
    /// The linked environment no longer accepts the link, or refuses the read.
    Rejected,
    Unreachable,
    ThreadNotFound,
    /// The linked environment runs a version that does not serve its threads to a link.
    Incompatible,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerLinkThreadReadError {
    pub reason: PeerLinkThreadReadReason,
    /// What this environment calls the linked one, when it still has the link.
    pub label: Option<String>,
    pub message: String,
    /// The failure underneath, when the read got as far as the link or the linked environment.
    pub cause: Option<String>,
}

/// The contract schemas the relay decodes with, whose types are not in this crate.
pub trait ThreadCodecs: Send + Sync {
    /// `decodeStreamItem`: `None` for an item this version cannot read, or can read only as an
    /// `unknown-event`, which cannot be encoded again.
    fn stream_item(&self, data: &str) -> Option<Value>;
    /// `decodeHistoryPage`.
    fn history_page(&self, body: Value) -> Result<Value, String>;
    /// `decodeItem`.
    fn item(&self, body: Value) -> Result<Value, String>;
}

fn decode_refusal(text: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Refusal {
        error: String,
    }
    serde_json::from_str::<Refusal>(text)
        .ok()
        .map(|refusal| refusal.error)
}

fn unreachable(label: &str, cause: Option<String>) -> PeerLinkThreadReadError {
    PeerLinkThreadReadError {
        reason: PeerLinkThreadReadReason::Unreachable,
        label: Some(label.to_owned()),
        message: format!("{label} did not answer."),
        cause,
    }
}

/// A link that cannot be used, as the client that asked hears it.
fn from_link_error(error: PeerLinkError, label: &str) -> PeerLinkThreadReadError {
    PeerLinkThreadReadError {
        reason: match error.reason {
            PeerLinkErrorReason::UnknownLink => PeerLinkThreadReadReason::UnknownLink,
            PeerLinkErrorReason::Expired => PeerLinkThreadReadReason::Expired,
            PeerLinkErrorReason::Incompatible => PeerLinkThreadReadReason::Incompatible,
            _ => PeerLinkThreadReadReason::Unreachable,
        },
        label: Some(label.to_owned()),
        message: error.message.clone(),
        cause: Some(error.message),
    }
}

/// The linked environment's refusal, as the client that asked hears it.
fn from_status(status: u16, code: Option<&str>, label: &str) -> PeerLinkThreadReadError {
    let (reason, message) = match status {
        404 if code == Some("thread_not_found") => (
            PeerLinkThreadReadReason::ThreadNotFound,
            format!("That thread is no longer on {label}."),
        ),
        // An address that stopped serving the route, as after a downgrade there.
        404 => (
            PeerLinkThreadReadReason::Incompatible,
            format!(
                "{label} runs an Ortres version that does not share its threads over a link. Update it to read its threads from here."
            ),
        ),
        401 | 403 => (
            PeerLinkThreadReadReason::Rejected,
            if code == Some("linked_environments_off") {
                format!(
                    "{label} has Linked environments turned off. Turn it on in its Settings → Labs."
                )
            } else {
                format!(
                    "{label} refused the read. Its link may have been revoked there; link it again."
                )
            },
        ),
        _ => return unreachable(label, Some(format!("HTTP {status}"))),
    };
    PeerLinkThreadReadError {
        reason,
        label: Some(label.to_owned()),
        message,
        cause: None,
    }
}

/// `Sse.Event`, without the id nobody here reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SseEvent {
    /// `message` when the stream names none.
    pub event: String,
    pub data: String,
}

/// `Sse.decode()`, from the bytes of a stream.
#[derive(Default)]
pub(crate) struct SseDecoder {
    line: Vec<u8>,
    event: String,
    data: String,
    /// String code units held in `line` and `data`.
    units: usize,
    skip_line_feed: bool,
    past_first_line: bool,
}

impl SseDecoder {
    const MAX_EVENT_SIZE: usize = 10 * 1024 * 1024;

    pub(crate) fn feed(
        &mut self,
        chunk: &[u8],
        events: &mut VecDeque<SseEvent>,
    ) -> Result<(), String> {
        for byte in chunk {
            let after_return = std::mem::take(&mut self.skip_line_feed);
            match byte {
                b'\n' if after_return => {}
                b'\r' | b'\n' => {
                    self.skip_line_feed = *byte == b'\r';
                    let line = std::mem::take(&mut self.line);
                    self.end_line(&String::from_utf8_lossy(&line), events)?;
                }
                byte => {
                    self.units += match byte {
                        0x80..=0xBF => 0,
                        0xF0.. => 2,
                        _ => 1,
                    };
                    self.line.push(*byte);
                }
            }
        }
        if self.units > Self::MAX_EVENT_SIZE {
            return Err(format!(
                "Pending SSE event exceeded the maximum size of {}",
                Self::MAX_EVENT_SIZE
            ));
        }
        Ok(())
    }

    fn end_line(&mut self, line: &str, events: &mut VecDeque<SseEvent>) -> Result<(), String> {
        let line = if std::mem::replace(&mut self.past_first_line, true) {
            line
        } else {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        };
        if line.is_empty() {
            let mut data = std::mem::take(&mut self.data);
            let mut event = std::mem::take(&mut self.event);
            if data.pop().is_some() {
                if event.is_empty() {
                    event.push_str("message");
                }
                events.push_back(SseEvent { event, data });
            }
        } else {
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            if field == "data" {
                self.data.push_str(value);
                self.data.push('\n');
            } else if field == "event" {
                value.clone_into(&mut self.event);
            } else if field == "retry"
                && !value.is_empty()
                && value.bytes().all(|byte| byte.is_ascii_digit())
            {
                // The peer asks the reader to connect again, which ends this stream.
                return Err("Retry".to_owned());
            }
        }
        self.units = self.data.encode_utf16().count();
        Ok(())
    }
}

struct Opened {
    label: String,
    response: PeerResponse,
    /// How long the peer may take over the rest of an answer that is not a stream.
    timeout: Duration,
}

/// Relays a linked environment's thread to a client of this environment, over the link this
/// environment already holds. The stream is the linked environment's own thread subscription,
/// passed on item by item; nothing is held here once the client stops listening.
#[derive(Clone)]
pub struct PeerThreadRelay {
    links: Arc<dyn PeerLinks>,
    http_client: Arc<dyn PeerHttp>,
    codecs: Arc<dyn ThreadCodecs>,
    sleep: Sleep,
}

pub fn make(
    links: Arc<dyn PeerLinks>,
    http_client: Arc<dyn PeerHttp>,
    codecs: Arc<dyn ThreadCodecs>,
    sleep: Sleep,
) -> PeerThreadRelay {
    PeerThreadRelay {
        links,
        http_client,
        codecs,
        sleep,
    }
}

struct Relayed {
    relay: PeerThreadRelay,
    label: String,
    body: BoxStream<'static, Result<Vec<u8>, String>>,
    decoder: SseDecoder,
    events: VecDeque<SseEvent>,
    /// Why the stream ends, once the events before it are passed on.
    failure: Option<PeerLinkThreadReadError>,
}

impl Relayed {
    async fn next(&mut self) -> Result<Value, PeerLinkThreadReadError> {
        loop {
            // An item this version cannot read is skipped, as the owner's own client skips it.
            while let Some(event) = self.events.pop_front() {
                if let Some(item) = self.relay.codecs.stream_item(&event.data) {
                    return Ok(item);
                }
            }
            if let Some(failure) = self.failure.take() {
                return Err(failure);
            }
            let chunk =
                with_timeout(&self.relay.sleep, SILENT_STREAM_TIMEOUT, self.body.next()).await;
            self.failure = match chunk {
                Ok(Some(Ok(chunk))) => self
                    .decoder
                    .feed(&chunk, &mut self.events)
                    .err()
                    .map(|cause| unreachable(&self.label, Some(cause))),
                Ok(Some(Err(cause))) => Some(unreachable(&self.label, Some(cause))),
                // The peer closed the stream, or lost it: the client hears it and asks again.
                Ok(None) | Err(_) => Some(unreachable(&self.label, None)),
            };
        }
    }
}

impl PeerThreadRelay {
    /// Asks the linked environment for `route` of the thread. Dropping the response is what ends a
    /// stream the client stopped listening to.
    async fn open(
        &self,
        input: &PeerLinkThreadInput,
        route: &str,
        params: &[(&str, &str)],
    ) -> Result<Opened, PeerLinkThreadReadError> {
        let without_label = |reason, message: &str, cause| PeerLinkThreadReadError {
            reason,
            label: None,
            message: message.to_owned(),
            cause,
        };
        if !self.links.enabled().await {
            return Err(without_label(
                PeerLinkThreadReadReason::Disabled,
                LINKED_ENVIRONMENTS_OFF,
                None,
            ));
        }
        let environment_id = input.environment_id.as_str();
        let link = self.links.get(environment_id).await.map_err(|error| {
            without_label(
                PeerLinkThreadReadReason::Unreachable,
                "This environment could not read its links.",
                Some(error.message),
            )
        })?;
        let Some(link) = link else {
            return Err(without_label(
                PeerLinkThreadReadReason::UnknownLink,
                "This environment is no longer linked to the one this thread is on.",
                None,
            ));
        };
        let label = link.label;
        let resolved = self
            .links
            .resolve(environment_id)
            .await
            .map_err(|error| from_link_error(error, &label))?;
        if !resolved.link_thread_stream {
            return Err(from_status(404, None, &label));
        }
        let timeout = probe_timeout(&resolved.url);
        let mut url = reqwest::Url::parse(&format!("{}{route}", resolved.url))
            .map_err(|error| unreachable(&label, Some(error.to_string())))?;
        url.query_pairs_mut()
            .append_pair("thread", &input.thread_id)
            .extend_pairs(params);
        let request = self.http_client.execute(PeerRequest {
            method: reqwest::Method::GET,
            url: url.into(),
            headers: vec![("authorization", format!("Bearer {}", resolved.token))],
            body: None,
        });
        // Bounds the headers only: an open stream stays quiet for as long as the thread does.
        let answered = with_timeout(&self.sleep, timeout, request)
            .await
            .and_then(|answered| answered);
        let response = match answered {
            Ok(response) => response,
            Err(cause) => {
                let failure = unreachable(&label, Some(cause));
                self.links
                    .record_outcome(environment_id, Some(&failure.message))
                    .await;
                return Err(failure);
            }
        };
        if response.status != 200 {
            let status = response.status;
            // A refusal whose body never arrives is still the refusal its status names.
            let refusal = with_timeout(&self.sleep, timeout, response.text())
                .await
                .and_then(|text| text)
                .ok()
                .and_then(|text| decode_refusal(&text));
            let failure = from_status(status, refusal.as_deref(), &label);
            // A refusal is still an answer: the link reached the peer, except where it was turned
            // away.
            let outcome = (failure.reason != PeerLinkThreadReadReason::ThreadNotFound)
                .then_some(failure.message.as_str());
            self.links.record_outcome(environment_id, outcome).await;
            return Err(failure);
        }
        self.links.record_outcome(environment_id, None).await;
        // A peer renews a link each time it is used, and says when it now ends.
        if let Some(renewed) = link_expiry(&response.headers) {
            self.links.record_expiry(environment_id, renewed).await;
        }
        Ok(Opened {
            label,
            response,
            timeout,
        })
    }

    async fn read_json(
        &self,
        opened: Opened,
        decode: impl FnOnce(Value) -> Result<Value, String>,
    ) -> Result<Value, PeerLinkThreadReadError> {
        // A peer that sends headers and then stalls must not leave the read waiting.
        with_timeout(&self.sleep, opened.timeout, opened.response.text())
            .await
            .and_then(|text| text)
            .and_then(|text| serde_json::from_str(&text).map_err(|error| error.to_string()))
            .and_then(decode)
            .map_err(|cause| unreachable(&opened.label, Some(cause)))
    }

    /// A snapshot of the thread, then its live items, until the client or the peer ends it. The
    /// stream ends with its first error.
    pub fn subscribe(
        &self,
        input: PeerLinkThreadInput,
    ) -> BoxStream<'static, Result<Value, PeerLinkThreadReadError>> {
        enum State {
            Closed(PeerThreadRelay, PeerLinkThreadInput),
            Open(Box<Relayed>),
            Ended,
        }
        stream::unfold(State::Closed(self.clone(), input), |state| async move {
            let mut relayed = match state {
                State::Ended => return None,
                State::Open(relayed) => relayed,
                State::Closed(relay, input) => {
                    match relay.open(&input, PEER_LINK_THREAD_STREAM_ROUTE, &[]).await {
                        Ok(opened) => Box::new(Relayed {
                            relay,
                            label: opened.label,
                            body: opened.response.body,
                            decoder: SseDecoder::default(),
                            events: VecDeque::new(),
                            failure: None,
                        }),
                        Err(error) => return Some((Err(error), State::Ended)),
                    }
                }
            };
            Some(match relayed.next().await {
                Ok(item) => (Ok(item), State::Open(relayed)),
                Err(error) => (Err(error), State::Ended),
            })
        })
        .boxed()
    }

    /// The turns before a snapshot's window, as the owner's client pages them.
    pub async fn history_page(
        &self,
        input: &PeerLinkThreadInput,
        cursor: &str,
    ) -> Result<Value, PeerLinkThreadReadError> {
        let opened = self
            .open(input, PEER_LINK_THREAD_HISTORY_ROUTE, &[("cursor", cursor)])
            .await?;
        self.read_json(opened, |body| self.codecs.history_page(body))
            .await
    }

    /// One item in full, for a row the reader opens.
    pub async fn item(
        &self,
        input: &PeerLinkThreadInput,
        item_id: &str,
    ) -> Result<Value, PeerLinkThreadReadError> {
        let opened = self
            .open(input, PEER_LINK_THREAD_ITEM_ROUTE, &[("item", item_id)])
            .await?;
        self.read_json(opened, |body| self.codecs.item(body)).await
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use futures::FutureExt;
    use serde_json::json;
    use tokio::sync::mpsc;

    use super::super::peer_mcp_client::tests::{
        FakeHttp, FakeLinks, header, manual_sleep, respond,
    };
    use super::*;

    const URL: &str = "https://box.example";
    const LATER: i64 = 1_000_000;

    /// Reads items by shape alone: an event type it does not list came from a newer version.
    struct Codecs;

    impl ThreadCodecs for Codecs {
        fn stream_item(&self, data: &str) -> Option<Value> {
            let item: Value = serde_json::from_str(data).ok()?;
            match item["kind"].as_str()? {
                "snapshot" => Some(item),
                "event" if item["event"]["type"] == "thread.archived" => Some(item),
                _ => None,
            }
        }

        fn history_page(&self, body: Value) -> Result<Value, String> {
            if body.get("nextCursor").is_some() {
                Ok(body)
            } else {
                Err("not a history page".to_owned())
            }
        }

        fn item(&self, body: Value) -> Result<Value, String> {
            if body.get("item").is_some() {
                Ok(body)
            } else {
                Err("not an item".to_owned())
            }
        }
    }

    fn input() -> PeerLinkThreadInput {
        PeerLinkThreadInput {
            environment_id: "environment-box".to_owned(),
            thread_id: "thread:box".to_owned(),
        }
    }

    fn snapshot() -> Value {
        json!({ "kind": "snapshot", "snapshotSequence": 7,
            "projection": { "thread": { "id": "thread:box", "title": "On the box" } } })
    }

    fn archived(sequence: i64) -> Value {
        json!({ "kind": "event", "sequence": sequence,
            "event": { "type": "thread.archived", "threadId": "thread:box" } })
    }

    fn frame(item: &Value) -> Result<Vec<u8>, String> {
        Ok(format!("data: {item}\n\n").into_bytes())
    }

    type Chunk = Result<Vec<u8>, String>;

    fn from_receiver(receiver: mpsc::UnboundedReceiver<Chunk>) -> BoxStream<'static, Chunk> {
        stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|chunk| (chunk, receiver))
        })
        .boxed()
    }

    fn streaming(status: u16, body: BoxStream<'static, Chunk>) -> PeerResponse {
        PeerResponse {
            body,
            ..respond(status, &[], "")
        }
    }

    /// Answers each request in turn.
    fn serve(responses: Vec<PeerResponse>) -> Arc<FakeHttp> {
        let responses = Mutex::new(VecDeque::from(responses));
        FakeHttp::new(move |_, _| {
            let response = responses.lock().unwrap().pop_front().unwrap();
            async move { Ok(response) }.boxed()
        })
    }

    fn relay_over(links: &Arc<FakeLinks>, http: &Arc<FakeHttp>) -> PeerThreadRelay {
        make(
            links.clone(),
            http.clone(),
            Arc::new(Codecs),
            manual_sleep().0,
        )
    }

    #[tokio::test]
    async fn relays_a_linked_threads_snapshot_and_live_items_and_stops_when_the_client_does() {
        let (live, receiver) = mpsc::unbounded_channel();
        let page = json!({ "snapshotSequence": 7, "items": [], "hasMoreHistory": false,
            "nextCursor": "cursor-1" });
        let http = serve(vec![
            streaming(200, from_receiver(receiver)),
            respond(200, &[], &page.to_string()),
            respond(200, &[], r#"{"item":null}"#),
        ]);
        let links = FakeLinks::new(URL, true, LATER);
        let relay = relay_over(&links, &http);
        let mut subscription = relay.subscribe(input());
        live.send(frame(&snapshot())).unwrap();
        assert_eq!(subscription.next().await, Some(Ok(snapshot())));
        live.send(frame(&archived(8))).unwrap();
        assert_eq!(subscription.next().await, Some(Ok(archived(8))));

        // The client unsubscribing ends B's stream, not only A's relay of it.
        assert!(!live.is_closed());
        drop(subscription);
        assert!(live.is_closed());

        assert_eq!(relay.history_page(&input(), "cursor-1").await, Ok(page));
        assert_eq!(
            relay.item(&input(), "item:box").await,
            Ok(json!({ "item": null }))
        );
        let requests = http.requests.lock().unwrap();
        let urls: Vec<&str> = requests
            .iter()
            .map(|request| request.url.as_str())
            .collect();
        assert_eq!(
            urls,
            [
                "https://box.example/api/links/thread/stream?thread=thread%3Abox",
                "https://box.example/api/links/thread/history?thread=thread%3Abox&cursor=cursor-1",
                "https://box.example/api/links/thread/item?thread=thread%3Abox&item=item%3Abox",
            ]
        );
        assert!(
            requests
                .iter()
                .all(|request| header(request, "authorization") == Some("Bearer fixture"))
        );
    }

    #[tokio::test]
    async fn tells_the_client_when_the_linked_environment_closes_the_stream() {
        let http = serve(vec![streaming(200, stream::empty().boxed())]);
        let links = FakeLinks::new(URL, true, LATER);
        let ended: Vec<_> = relay_over(&links, &http).subscribe(input()).collect().await;
        assert_eq!(ended, [Err(unreachable("Box", None))]);
        assert_eq!(*links.outcomes.lock().unwrap(), [None]);
    }

    #[tokio::test]
    async fn gives_up_on_a_stream_that_went_silent_or_broke() {
        let links = FakeLinks::new(URL, true, LATER);
        let (sleep, mut sleeps) = manual_sleep();
        let relay = make(
            links.clone(),
            serve(vec![streaming(200, stream::pending().boxed())]),
            Arc::new(Codecs),
            sleep,
        );
        let mut subscription = relay.subscribe(input());
        assert!(futures::poll!(subscription.next()).is_pending());
        // The first limit was on the headers.
        assert_eq!(sleeps.recv().await.unwrap().0, Duration::from_secs(10));
        let (duration, wake) = sleeps.recv().await.unwrap();
        assert_eq!(duration, SILENT_STREAM_TIMEOUT);
        drop(subscription);
        assert!(wake.is_closed());

        let relay = make(
            links.clone(),
            serve(vec![
                streaming(200, stream::pending().boxed()),
                streaming(200, stream::iter([Err("reset".to_owned())]).boxed()),
            ]),
            Arc::new(Codecs),
            Arc::new(|duration| {
                if duration == SILENT_STREAM_TIMEOUT {
                    async {}.boxed()
                } else {
                    futures::future::pending().boxed()
                }
            }),
        );
        let silent: Vec<_> = relay.subscribe(input()).collect().await;
        assert_eq!(silent, [Err(unreachable("Box", None))]);
        let broken: Vec<_> = relay.subscribe(input()).collect().await;
        assert_eq!(broken, [Err(unreachable("Box", Some("reset".to_owned())))]);
    }

    #[tokio::test]
    async fn tells_a_client_why_a_linked_environments_thread_cannot_be_read() {
        let http = serve(vec![
            respond(404, &[], r#"{"error":"thread_not_found"}"#),
            respond(401, &[], ""),
            respond(403, &[], r#"{"error":"linked_environments_off"}"#),
            respond(404, &[], ""),
            respond(500, &[], ""),
        ]);
        let links = FakeLinks::new(URL, true, LATER);
        let relay = relay_over(&links, &http);
        let error_of = async |target: PeerLinkThreadInput| {
            relay.subscribe(target).next().await.unwrap().unwrap_err()
        };
        let asked = || http.requests.lock().unwrap().len();
        let last_outcome = || links.outcomes.lock().unwrap().last().cloned().unwrap();
        let labelled = Some("Box".to_owned());

        let gone = error_of(PeerLinkThreadInput {
            thread_id: "thread:box-gone".to_owned(),
            ..input()
        })
        .await;
        assert_eq!(gone.reason, PeerLinkThreadReadReason::ThreadNotFound);
        assert_eq!(gone.label, labelled);
        assert_eq!(gone.message, "That thread is no longer on Box.");
        assert_eq!(last_outcome(), None);
        assert_eq!(asked(), 1);

        let elsewhere = error_of(PeerLinkThreadInput {
            environment_id: "environment-elsewhere".to_owned(),
            ..input()
        })
        .await;
        assert_eq!(elsewhere.reason, PeerLinkThreadReadReason::UnknownLink);
        assert_eq!(elsewhere.label, None);
        *links.enabled.lock().unwrap() = false;
        let disabled = error_of(input()).await;
        assert_eq!(disabled.reason, PeerLinkThreadReadReason::Disabled);
        assert_eq!(disabled.label, None);
        *links.enabled.lock().unwrap() = true;
        // A box from before it served threads to links is never asked for one.
        links.resolved.lock().unwrap().link_thread_stream = false;
        let old = error_of(input()).await;
        assert_eq!(old.reason, PeerLinkThreadReadReason::Incompatible);
        assert_eq!(old.label, labelled);
        assert_eq!(asked(), 1);
        links.resolved.lock().unwrap().link_thread_stream = true;

        let revoked = error_of(input()).await;
        assert_eq!(revoked.reason, PeerLinkThreadReadReason::Rejected);
        assert_eq!(revoked.label, labelled);
        assert_eq!(
            last_outcome().as_deref(),
            Some("Box refused the read. Its link may have been revoked there; link it again.")
        );
        let off = error_of(input()).await;
        assert_eq!(
            off.message,
            "Box has Linked environments turned off. Turn it on in its Settings → Labs."
        );
        assert_eq!(
            error_of(input()).await.reason,
            PeerLinkThreadReadReason::Incompatible
        );
        assert_eq!(
            error_of(input()).await,
            unreachable("Box", Some("HTTP 500".to_owned()))
        );
        assert_eq!(asked(), 5);

        *links.now.lock().unwrap() = LATER;
        let expired = error_of(input()).await;
        assert_eq!(expired.reason, PeerLinkThreadReadReason::Expired);
        assert_eq!(expired.label, labelled);
        assert_eq!(asked(), 5);
    }

    #[tokio::test]
    async fn keeps_the_expiry_the_peer_answers_with() {
        let http = serve(vec![respond(
            200,
            &[("t3-link-expires-at", "1970-01-02T00:00:00.000Z")],
            r#"{"item":null}"#,
        )]);
        let links = FakeLinks::new(URL, true, LATER);
        relay_over(&links, &http)
            .item(&input(), "item:box")
            .await
            .unwrap();
        assert_eq!(*links.expiries.lock().unwrap(), [86_400_000]);
    }

    #[tokio::test]
    async fn leaves_out_what_a_newer_linked_environment_sends_that_this_one_cannot_pass_on() {
        let newer =
            json!({ "kind": "event", "sequence": 8, "event": { "type": "thread.teleported" } });
        let frames = [frame(&snapshot()), frame(&newer), frame(&archived(9))];
        let http = serve(vec![streaming(
            200,
            stream::iter(frames).chain(stream::pending()).boxed(),
        )]);
        let links = FakeLinks::new(URL, true, LATER);
        let relayed: Vec<_> = relay_over(&links, &http)
            .subscribe(input())
            .take(2)
            .collect()
            .await;
        assert_eq!(relayed, [Ok(snapshot()), Ok(archived(9))]);
    }

    #[tokio::test]
    async fn gives_up_on_an_answer_whose_body_never_arrives() {
        let stalled = |status| {
            streaming(
                status,
                stream::iter([Ok(b"{".to_vec())])
                    .chain(stream::pending())
                    .boxed(),
            )
        };
        let http = serve(vec![stalled(200), stalled(403)]);
        let links = FakeLinks::new(URL, true, LATER);
        let (sleep, mut sleeps) = manual_sleep();
        let relay = make(links.clone(), http, Arc::new(Codecs), sleep);

        let reader = relay.clone();
        let item = tokio::spawn(async move { reader.item(&input(), "item:box").await });
        // The first limit went with the headers; the second is on the body.
        let (_, headers) = sleeps.recv().await.unwrap();
        let (duration, body) = sleeps.recv().await.unwrap();
        assert!(headers.is_closed());
        assert_eq!(duration, Duration::from_secs(10));
        body.send(()).unwrap();
        let error = item.await.unwrap().unwrap_err();
        assert_eq!(error.reason, PeerLinkThreadReadReason::Unreachable);
        assert_eq!(error.label.as_deref(), Some("Box"));

        // A refusal is known by its status, so its body is not waited for either.
        let page = tokio::spawn(async move { relay.history_page(&input(), "cursor-1").await });
        sleeps.recv().await.unwrap();
        sleeps.recv().await.unwrap().1.send(()).unwrap();
        let error = page.await.unwrap().unwrap_err();
        assert_eq!(error.reason, PeerLinkThreadReadReason::Rejected);
        assert_eq!(error.label.as_deref(), Some("Box"));
    }

    #[test]
    fn decodes_server_sent_events_split_anywhere() {
        let text = "\u{feff}: heartbeat\r\nevent: greeting\r\ndata: xin chào\r\ndata:hai\r\n\r\nevent: ping\n\nid: 1\rdata: 🧵\r\rdata: unfinished";
        let event = |event: &str, data: &str| SseEvent {
            event: event.to_owned(),
            data: data.to_owned(),
        };
        for size in 1..=text.len() {
            let mut decoder = SseDecoder::default();
            let mut events = VecDeque::new();
            for chunk in text.as_bytes().chunks(size) {
                decoder.feed(chunk, &mut events).unwrap();
            }
            let expected = [event("greeting", "xin chào\nhai"), event("message", "🧵")];
            assert_eq!(events, expected, "chunks of {size}");
        }
        let mut decoder = SseDecoder::default();
        let mut events = VecDeque::new();
        assert!(
            decoder
                .feed(b"data: a\n\nretry: 10\n", &mut events)
                .is_err()
        );
        assert_eq!(events, [event("message", "a")]);
        let mut decoder = SseDecoder::default();
        assert_eq!(
            decoder.feed(&vec![b'a'; SseDecoder::MAX_EVENT_SIZE + 1], &mut events),
            Err("Pending SSE event exceeded the maximum size of 10485760".to_owned())
        );
    }
}
