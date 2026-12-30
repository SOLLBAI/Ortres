//! The guest routes against `apps/server/src/guest/http.ts`, over the real service on both sides.
//! `rust/fixtures/golden/guest_pages/node.json` holds what Node answered to each request of one
//! shared thread, and what its form reader made of each body.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::sync::atomic::Ordering;

use axum::body::Bytes;
use axum::http::Request;
use futures::stream;
use pretty_assertions::assert_eq;

use super::*;
use crate::guest_share_service::tests::world::{THREAD, World};
use crate::mcp_apps::mcp_app_snapshot::create_attachment_id;

const LIMIT: Duration = Duration::from_secs(20);

fn recorded() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden/guest_pages/node.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Text with a character for each byte.
fn bytes_of(text: &str) -> Vec<u8> {
    text.chars().map(|c| u8::try_from(c).unwrap()).collect()
}

fn text_of(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// The names in the recording for what each run makes anew.
#[derive(Default)]
struct Names(BTreeMap<&'static str, String>);

impl Names {
    /// So that no value hides in another one.
    const ORDER: [&'static str; 8] = [
        "SESSION",
        "CREDENTIAL",
        "SHARE",
        "PAGE",
        "FILE_0",
        "FILE_1",
        "DIR%",
        "DIR",
    ];

    fn fill(&self, text: &str) -> String {
        let fill = |text: String, (name, value): (&&str, &String)| {
            text.replace(&format!("<{name}>"), value)
        };
        self.0.iter().fold(text.to_owned(), fill)
    }

    fn fill_json(&self, value: &Value) -> Value {
        serde_json::from_str(&self.fill(&value.to_string())).unwrap()
    }

    fn mask(&self, text: &str) -> String {
        let named = Self::ORDER
            .iter()
            .fold(text.to_owned(), |text, name| match self.0.get(name) {
                Some(value) => text.replace(value.as_str(), &format!("<{name}>")),
                None => text,
            });
        let time = Regex::new(r"\d{4}-\d\d-\d\dT[\d:.]+Z").unwrap();
        time.replace_all(&named, "<TIME>").into_owned()
    }

    fn mask_json(&self, text: &str) -> Value {
        serde_json::from_str(&self.mask(text)).unwrap()
    }

    fn body(&self, parts: &Value) -> Vec<u8> {
        let parts = parts.as_array().into_iter().flatten();
        let bytes = parts.map(|part| match part["fill"].as_u64() {
            Some(length) => vec![b'x'; usize::try_from(length).unwrap()],
            None => bytes_of(&self.fill(part.as_str().unwrap())),
        });
        bytes.collect::<Vec<_>>().concat()
    }
}

struct Page {
    world: World,
    names: Names,
}

impl Page {
    async fn step(&mut self, step: &Value) {
        let world = &self.world;
        let names = &mut self.names.0;
        let said = |name: &str| step[name].as_str().unwrap();
        match said("op") {
            // `share` below makes it.
            "thread" => {}
            "link" => {
                let credential = match names.get("SHARE").cloned() {
                    None => world.share(THREAD).await,
                    Some(share) => {
                        names.insert("OLD_SHARE", share);
                        names.insert("OLD_SESSION", names["SESSION"].clone());
                        world.link(THREAD).await
                    }
                };
                let (share, _) = credential.split_once('.').unwrap();
                names.insert("SHARE", share.to_owned());
                names.insert("CREDENTIAL", credential);
            }
            "says" => {
                let (id, text) = (said("id"), said("text"));
                world.owner_says(THREAD, id, text, json!([])).await;
            }
            "item" => {
                let fields = self.names.fill_json(&step["fields"]);
                world.write_item(said("id"), fields).await;
            }
            "page" => {
                let id = create_attachment_id(THREAD, Some("html")).unwrap();
                let path = format!("{}/{id}.html", world.attachments_dir);
                std::fs::write(path, said("text")).unwrap();
                names.insert("PAGE", id);
            }
            "file" => {
                world.file(said("name"), &bytes_of(said("bytes")));
            }
            "waiting" => {
                let waiting = world.waiting().await;
                let files = |message: &Value| -> Vec<Value> {
                    let files = message["attachments"].as_array();
                    files.cloned().unwrap_or_default()
                };
                let ids = waiting.iter().flat_map(files);
                for (name, file) in ["FILE_0", "FILE_1"].into_iter().zip(ids) {
                    names.insert(name, file["id"].as_str().unwrap().to_owned());
                }
                let shown = waiting.iter().map(|message| {
                    let files: Vec<_> = files(message)
                        .iter()
                        .map(|file| {
                            json!([
                                file["type"],
                                file["name"],
                                file["mimeType"],
                                file["sizeBytes"]
                            ])
                        })
                        .collect();
                    json!({ "text": message["text"], "status": message["status"], "files": files })
                });
                assert_eq!(shown.collect::<Value>(), step["messages"]);
            }
            "connect" => {
                let hostname = step["hostname"].as_str().map(str::to_owned);
                *world.hostname.lock().unwrap() = hostname;
            }
            "sharing" => {
                let on = step["on"].as_bool().unwrap();
                world.enabled.store(on, Ordering::SeqCst);
            }
            "close" => world.close().await,
            other => panic!("{other} is not known here"),
        }
    }

    fn request(&self, request: &Value) -> (Parts, Body) {
        let method = request["method"].as_str().unwrap_or("GET");
        let target = self.names.fill(request["target"].as_str().unwrap());
        let mut made = Request::builder().method(method).uri(target);
        for (name, value) in request["headers"].as_object().into_iter().flatten() {
            made = made.header(name, self.names.fill(value.as_str().unwrap()));
        }
        if let Some(session) = request["session"].as_str() {
            let cookie = self.names.fill(&format!("t3_guest_<SHARE>={session}"));
            made = made.header("cookie", cookie);
        }
        let body = if request["headers"]["transfer-encoding"].is_string() {
            // The first part and the last are the frame around the one chunk.
            self.names.body(&json!([request["body"][1]]))
        } else {
            let body = self.names.body(&request["body"]);
            made = made.header("content-length", body.len());
            body
        };
        made.body(Body::from(body)).unwrap().into_parts()
    }

    /// The events of a stream until its end, or until there are `wanted` and a heartbeat.
    async fn events(&self, body: Body, request: &Value) -> (Vec<Value>, bool) {
        let wanted = request["frames"].as_u64();
        let (mut body, mut events, mut pings) = (body.into_data_stream(), Vec::new(), false);
        let mut left = request["during"].as_array().cloned().unwrap_or_default();
        while let Some(frame) = body.next().await {
            let frame = String::from_utf8(frame.unwrap().to_vec()).unwrap();
            match frame.strip_prefix("data: ") {
                Some(event) => events.push(event.strip_suffix("\n\n").unwrap().to_owned()),
                None => {
                    assert_eq!(frame, ": ping\n\n");
                    pings = true;
                }
            }
            if events.len() == 2 {
                for step in left.drain(..) {
                    assert_eq!(step["op"], "close");
                    self.world.close().await;
                }
            }
            if wanted.is_some_and(|wanted| events.len() as u64 >= wanted && pings) {
                break;
            }
        }
        let is_thread = request["target"].as_str().unwrap().contains("/stream");
        let shown = events.iter().map(|event| {
            let mut event = self.names.mask_json(event);
            if !is_thread {
                return event;
            }
            if event["type"] != "thread" {
                return event["type"].take();
            }
            if event["item"]["kind"] == "event" {
                return event["item"]["event"]["type"].take();
            }
            event["item"]["kind"].take()
        });
        (shown.collect(), pings)
    }

    fn headers(&self, response: &Response<Body>, is_json: bool) -> Value {
        let is_encoded = response.headers().contains_key("content-encoding");
        let headers = response.headers().iter().map(|(name, value)| {
            let value = self.names.mask(value.to_str().unwrap());
            let value = match name.as_str() {
                "last-modified" => "<DATE>".to_owned(),
                "etag" => {
                    let modified = Regex::new("-[0-9a-f]+\"$").unwrap();
                    modified.replace(&value, "-<MODIFIED>\"").into_owned()
                }
                _ => value,
            };
            (name.as_str().to_owned(), Value::from(value))
        });
        // The length of a body with times and tokens in it, or of a compressed one, says nothing.
        let headers =
            headers.filter(|(name, _)| !(name == "content-length" && (is_json || is_encoded)));
        Value::Object(headers.collect())
    }

    async fn ask(&mut self, step: &Value) {
        let (request, expected) = (&step["request"], &step["answer"]);
        let (parts, body) = self.request(request);
        let Some(route) = GuestRoute::of(&parts.method, parts.uri.path()) else {
            let is_preflight = parts.method == Method::OPTIONS;
            assert!(expected["status"] == 404 || is_preflight, "{request}");
            return;
        };
        let response = route.respond(&self.world.guests, parts, body).await;
        if let Some(cookie) = response.headers().get("set-cookie") {
            let (_, cookie) = cookie.to_str().unwrap().split_once('=').unwrap();
            let (session, _) = cookie.split_once(';').unwrap();
            self.names.0.insert("SESSION", session.to_owned());
        }
        let is_json = expected.get("json").is_some();
        let mut answer = json!({
            "status": response.status().as_u16(),
            "headers": self.headers(&response, is_json),
        });
        let encoding = response.headers().get("content-encoding").cloned();
        let body = response.into_body();
        if expected.get("events").is_some() {
            let (events, pings) = self.events(body, request).await;
            answer["events"] = events.into();
            answer["pings"] = pings.into();
        } else {
            let mut bytes = axum::body::to_bytes(body, usize::MAX)
                .await
                .unwrap()
                .to_vec();
            if encoding.is_some() {
                let mut plain = Vec::new();
                let mut reader = flate2::read::GzDecoder::new(bytes.as_slice());
                reader.read_to_end(&mut plain).unwrap();
                bytes = plain;
            }
            if is_json {
                answer["json"] = self.names.mask_json(std::str::from_utf8(&bytes).unwrap());
            } else {
                answer["body"] = text_of(&bytes).into();
            }
        }
        assert_eq!(&answer, expected, "{request}");
    }
}

#[tokio::test]
async fn answers_a_guest_as_node_does() {
    let recorded = recorded();
    let world = World::new().await;
    let file = world.file("first", b"").replace('\\', "/");
    let directory = file.strip_suffix("/first").unwrap().to_owned();
    let mut names = Names::default();
    names.0.insert("DIR%", encode_uri_component(&directory));
    names.0.insert("DIR", directory);
    let mut page = Page { world, names };
    for step in recorded["steps"].as_array().unwrap() {
        let taken = async {
            if step["op"].is_string() {
                page.step(step).await;
            } else {
                page.ask(step).await;
            }
        };
        let taken = tokio::time::timeout(LIMIT, taken).await;
        assert!(taken.is_ok(), "no end: {step}");
    }
}

fn in_chunks(bytes: Vec<u8>, size: usize) -> Body {
    let chunks: Vec<_> = bytes.chunks(size).map(Bytes::copy_from_slice).collect();
    Body::from_stream(stream::iter(chunks).map(Ok::<_, std::convert::Infallible>))
}

async fn submission(content_type: &str, body: Body) -> Value {
    let mut headers = HeaderMap::new();
    headers.insert("content-type", content_type.parse().unwrap());
    let read = read_submission(&headers, &mut body.into_data_stream()).await;
    let submission = match read {
        Ok(Some(submission)) => submission,
        Ok(None) => return Value::Null,
        Err(error) => return json!({ "reason": error.reason() }),
    };
    let uploads = submission.uploads.iter().map(|upload| {
        let bytes = std::fs::read(&upload.path).unwrap();
        let mut shown = json!({
            "name": upload.name,
            "contentType": upload.content_type,
            "size": bytes.len(),
        });
        if bytes.len() < 200 {
            shown["text"] = text_of(&bytes).into();
        }
        shown
    });
    let uploads: Value = uploads.collect();
    let GuestSubmitRequest { share_id, text } = &submission.fields;
    json!({ "fields": { "shareId": share_id, "text": text }, "uploads": uploads })
}

#[tokio::test]
async fn reads_a_form_as_node_does_however_it_arrives() {
    for form in recorded()["forms"].as_array().unwrap() {
        let body = Names::default().body(&form["body"]);
        let sizes: &[usize] = if body.len() < 100_000 {
            &[1, 2, 7, 100_000]
        } else {
            &[65_536]
        };
        for size in sizes {
            let content_type = form["type"].as_str().unwrap();
            let read = submission(content_type, in_chunks(body.clone(), *size)).await;
            assert_eq!(read, form["read"], "{} by {size}", form["name"]);
        }
    }
}

#[tokio::test]
async fn deletes_the_uploads_with_the_message() {
    let body =
        "--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a\"\r\n\r\n1\r\n--b--";
    let mut body = Body::from(body).into_data_stream();
    let form = form::read("multipart/form-data; boundary=b", &mut body).await;
    let form = form.map_err(GuestShareAccessError::reason).unwrap();
    let path = form.uploads[0].path.clone();
    assert_eq!(std::fs::read(&path).unwrap(), b"1");
    drop(form);
    assert!(!std::path::Path::new(&path).exists());
}

/// Node takes one of any length; looking for a long one in 10 MB takes too long.
#[tokio::test]
async fn refuses_a_boundary_that_is_longer_than_its_standard_allows() {
    for (length, read) in [
        (
            70,
            json!({ "fields": { "shareId": "s", "text": "" }, "uploads": [] }),
        ),
        (71, json!({ "reason": "rejected" })),
    ] {
        let boundary = "b".repeat(length);
        let disposition = "Content-Disposition: form-data; name=\"shareId\"";
        let body = format!("--{boundary}\r\n{disposition}\r\n\r\ns\r\n--{boundary}--\r\n");
        let content_type = format!("multipart/form-data; boundary={boundary}");
        assert_eq!(submission(&content_type, Body::from(body)).await, read);
    }
}

#[test]
fn finds_the_session_in_any_cookie_header() {
    let mut headers = HeaderMap::new();
    headers.append("cookie", "t3_guest_a=1; b=2".parse().unwrap());
    headers.append("cookie", "t3_guest_c=3".parse().unwrap());
    assert_eq!(session_for(&headers, Some("a")), "1");
    assert_eq!(session_for(&headers, Some("c")), "3");
    assert_eq!(session_for(&headers, Some("b")), "");
    assert_eq!(session_for(&headers, None), "");
}

/// So that a client which is still sending gets to the answer.
#[tokio::test]
async fn reads_what_is_left_of_a_body_it_refused() {
    let world = World::new().await;
    let (left, mut read) = tokio::sync::mpsc::unbounded_channel();
    let chunks = (0..3).map(move |index| {
        left.send(index).unwrap();
        Ok::<_, std::convert::Infallible>(Bytes::from_static(b"x"))
    });
    let request = Request::post("/api/guest/messages?share=a").body(());
    let (parts, ()) = request.unwrap().into_parts();
    let body = Body::from_stream(stream::iter(chunks));
    let answer = GuestRoute::Messages.respond(&world.guests, parts, body);
    assert_eq!(answer.await.status(), 403);
    let all = async {
        for index in 0..3 {
            assert_eq!(read.recv().await, Some(index));
        }
    };
    tokio::time::timeout(LIMIT, all).await.unwrap();
}

/// The service as a server without Node makes it; only the tunnel is not there.
#[tokio::test]
async fn keeps_the_text_of_a_guests_document_beside_it() {
    let mut world = World::new().await;
    let secrets = tempfile::tempdir().unwrap();
    let sources = Sources {
        settings: Arc::new(|| {
            let settings = Arc::new(json!({ SHARING: true }));
            futures::future::ready(Some(settings)).boxed()
        }),
        providers: Arc::new(|| futures::future::ready(Vec::new()).boxed()),
        secrets: Arc::new(ServerSecretStore::open(secrets.path()).unwrap()),
        attachments_dir: world.attachments_dir.clone(),
    };
    let mut inputs = sources.inputs(
        Arc::clone(&world.orchestrator),
        world.command_outputs.clone(),
        Arc::clone(&world.clock) as _,
    );
    inputs.connect_hostname = Arc::new(|| {
        let host = crate::guest_share_service::tests::world::HOST;
        futures::future::ready(Some(host.to_owned())).boxed()
    });
    world.guests = GuestShareService::new(inputs);
    let guest = world.share_and_join(THREAD).await;

    let mut document = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    document.start_file("word/document.xml", options).unwrap();
    let body = b"<document><p><r><t>Vessel: Larkspur</t></r></p></document>";
    std::io::Write::write_all(&mut document, body).unwrap();
    let document = document.finish().unwrap().into_inner();
    let kind = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
    let upload = world.upload("survey.docx", kind, &document);
    let fields = GuestSubmitRequest {
        share_id: guest.share_id,
        text: "See the survey".to_owned(),
    };
    let submitted = world.guests.submit(&guest.session, fields, vec![upload]);
    submitted.await.unwrap();

    let [document, text] = &world.stored()[..] else {
        panic!("{:?}", world.stored());
    };
    assert_eq!(*text, format!("{document}.txt"));
    let text = std::path::Path::new(&world.attachments_dir).join(text);
    assert_eq!(std::fs::read_to_string(text).unwrap(), "Vessel: Larkspur");
}
