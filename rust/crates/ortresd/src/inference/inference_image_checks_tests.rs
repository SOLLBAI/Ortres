#![allow(clippy::type_complexity)]

//! `apps/server/src/inference/InferenceImageChecks.test.ts`: every case, and the answers given
//! before a model is asked.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _, pending, ready};
use futures::stream::{BoxStream, StreamExt as _};
use pretty_assertions::assert_eq;
use sha2::{Digest as _, Sha256};

use super::super::inference_admission::{
    AdmissionScope, InferenceAdmissionError, InferenceAdmissionErrorReason,
};
use super::super::inference_server_registry::test_support::{TestClock, respond, secrets};
use super::*;
use crate::inference_image_verdicts::layer_memory;

const BASE: &str = "http://rtx.test:8888/v1";
const MODEL: &str = "glm";

struct Registry {
    snapshots: Vec<Value>,
    refreshed: Mutex<Vec<String>>,
}

impl InferenceServerRegistry for Registry {
    fn current(&self) -> Vec<Value> {
        self.snapshots.clone()
    }

    fn stream_changes(&self) -> BoxStream<'static, Vec<Value>> {
        futures::stream::empty().boxed()
    }

    fn refresh(&self, id: Option<&str>) -> BoxFuture<'_, Vec<Value>> {
        self.refreshed.lock().unwrap().extend(id.map(str::to_owned));
        ready(self.current()).boxed()
    }

    fn publish_gateway_queue(&self, _: &str, _: Value) -> BoxFuture<'_, ()> {
        ready(()).boxed()
    }
}

struct Admission {
    refuses: bool,
}

impl InferenceAdmission for Admission {
    fn admit(
        &self,
        ticket: AdmissionTicket,
    ) -> BoxFuture<'static, Result<AdmissionScope, InferenceAdmissionError>> {
        assert_eq!(ticket.purpose, InferenceRequestPurpose::Interactive);
        ready(if self.refuses {
            Err(InferenceAdmissionError {
                reason: InferenceAdmissionErrorReason::QueueFull,
                message: "full".to_owned(),
            })
        } else {
            Ok(Box::new(()) as AdmissionScope)
        })
        .boxed()
    }
}

/// The status and body for a request that shows a colour, or `None` to never answer.
type Serve = Box<dyn Fn(Option<&str>) -> Option<(u16, Value)> + Send + Sync>;

struct World {
    config: Value,
    snapshot: Value,
    admission: Admission,
    serve: Serve,
}

fn world(serve: impl Fn(Option<&str>) -> Option<(u16, Value)> + Send + Sync + 'static) -> World {
    World {
        config: json!({ "baseUrl": BASE, "apiKey": "", "enabled": true }),
        snapshot: json!({
            "id": "rtx",
            "displayName": "rtx",
            "baseUrl": BASE,
            "enabled": true,
            "status": "ready",
            "checkedAt": null,
            "models": [{ "id": MODEL }],
            "apiProtocols": ["chat-completions"],
        }),
        admission: Admission { refuses: false },
        serve: Box::new(serve),
    }
}

struct Checked {
    result: InferenceImageCheckResult,
    recorded: Option<Value>,
    refreshed: Vec<String>,
}

async fn check(world: World) -> Checked {
    let verdicts = layer_memory();
    let registry = Arc::new(Registry {
        snapshots: vec![world.snapshot],
        refreshed: Mutex::default(),
    });
    let clock = TestClock::new();
    let servers = match world.config {
        Value::Null => json!({}),
        config => json!({ "rtx": config }),
    };
    let settings = json!({ "inferenceServers": servers });
    let serve = world.serve;
    let checks = make(InferenceImageChecksServices {
        client: Arc::new(move |request| {
            assert_eq!(request.url, format!("{BASE}/chat/completions"));
            let sent: Value = serde_json::from_slice(&request.body.unwrap()).unwrap();
            let image = sent["messages"][0]["content"][1]["image_url"]["url"].as_str();
            let colour = image.map(|image| {
                let shown = |colour: &&&str| challenge_image_url(colour).as_deref() == Some(image);
                *COLOURS.iter().find(shown).unwrap()
            });
            match serve(colour) {
                Some((status, body)) => ready(Ok(respond(status, &body.to_string()))).boxed(),
                None => pending().boxed(),
            }
        }),
        get_settings: Arc::new(move || ready(Some(settings.clone())).boxed()),
        secrets: secrets(),
        registry: registry.clone(),
        admission: Arc::new(world.admission),
        verdicts: verdicts.clone(),
        sleep: clock.sleep(),
    });
    let input = InferenceImageCheckInput {
        server_id: "rtx".to_owned(),
        model: MODEL.to_owned(),
    };
    let (result, ()) = futures::join!(checks.check(&input), clock.adjust(Duration::from_secs(120)));
    Checked {
        result,
        recorded: verdicts.for_address(BASE)(MODEL),
        refreshed: registry.refreshed.lock().unwrap().clone(),
    }
}

fn reply(message: Value, finish_reason: &str) -> Option<(u16, Value)> {
    let choice = json!({ "message": message, "finish_reason": finish_reason });
    Some((200, json!({ "choices": [choice] })))
}

fn answer(content: &str) -> Option<(u16, Value)> {
    reply(json!({ "content": content }), "stop")
}

use InferenceImageCheckOutcome::{Supported, Unknown, Unsupported};

// InferenceImageChecks.test.ts:92
#[tokio::test]
async fn trusts_a_model_that_names_every_colour_and_remembers_it() {
    // One answer in content, one only in reasoning, both settle on the last colour named.
    let asked = AtomicUsize::new(0);
    let checked = check(world(move |colour| {
        let colour = colour.unwrap();
        if asked.fetch_add(1, Ordering::SeqCst).is_multiple_of(2) {
            answer(&format!("Not white, it is {colour}"))
        } else {
            let reasoning = format!("Looks {colour}.");
            reply(
                json!({ "content": "", "reasoning_content": reasoning }),
                "stop",
            )
        }
    }))
    .await;
    assert_eq!(checked.result.outcome, Supported);
    assert_eq!(
        checked.result.detail,
        "glm named the colour of 4 test images."
    );
    let recorded = checked.recorded.unwrap();
    assert_eq!(recorded["supported"], true);
    assert_eq!(recorded["source"], "checked");
    assert_eq!(checked.refreshed, ["rtx"]);
}

// InferenceImageChecks.test.ts:106
#[tokio::test]
async fn calls_a_model_text_only_when_it_guesses_or_its_server_refuses_only_images() {
    let guessing = check(world(|_| answer("white"))).await;
    assert_eq!(guessing.result.outcome, Unsupported);
    assert_eq!(guessing.recorded.unwrap()["supported"], false);
    let refusing = check(world(|colour| match colour {
        None => answer("blue"),
        Some(_) => Some((400, json!({ "error": "no images" }))),
    }))
    .await;
    assert_eq!(refusing.result.outcome, Unsupported);
    assert_eq!(
        refusing.result.detail,
        "rtx refuses images for glm but answers text."
    );
}

// InferenceImageChecks.test.ts:118
#[tokio::test]
async fn records_nothing_when_the_check_cannot_tell() {
    let broken = check(world(|_| Some((500, json!({ "error": "boom" }))))).await;
    assert_eq!(broken.result.outcome, Unknown);
    assert_eq!(broken.recorded, None);
    assert_eq!(broken.refreshed, Vec::<String>::new());
    assert_eq!(
        broken.result.detail,
        r#"rtx answered 500: {"error":"boom"}"#
    );
    let cut_off = |reasoning: &'static str| {
        check(world(move |_| {
            let message = json!({ "content": "", "reasoning_content": reasoning });
            reply(message, "length")
        }))
    };
    let thinking = cut_off("Hmm, let me").await;
    assert_eq!(thinking.result.outcome, Unknown);
    assert_eq!(thinking.recorded, None);
    // A busy server is not refusing images, even when it then answers text.
    let busy = check(world(|colour| match colour {
        None => answer("blue"),
        Some(_) => Some((503, json!({ "error": "busy" }))),
    }))
    .await;
    assert_eq!(busy.result, unknown("rtx is busy (503). Try again."));
    // Reasoning cut off mid-thought names colours it was only weighing.
    let weighing = cut_off("Is it red, or maybe purple").await;
    assert_eq!(weighing.result.outcome, Unknown);
    assert_eq!(weighing.recorded, None);
}

// The rest is not in the TypeScript tests.
#[tokio::test]
async fn says_why_it_did_not_ask() {
    let change = |change: fn(&mut World)| {
        let mut world = world(|_| panic!("the model was asked"));
        change(&mut world);
        check(world)
    };
    let cases: [(fn(&mut World), &str); 8] = [
        (
            |world| world.config = Value::Null,
            "This model server is no longer registered.",
        ),
        (
            |world| world.config["enabled"] = json!(false),
            "rtx is turned off.",
        ),
        (
            |world| world.snapshot["status"] = json!("checking"),
            "rtx is not ready.",
        ),
        (
            |world| world.snapshot["models"] = json!([]),
            "rtx does not serve glm any more.",
        ),
        (
            |world| world.snapshot["apiProtocols"] = json!(["responses"]),
            "rtx does not serve the Chat Completions API the check uses.",
        ),
        (
            |world| world.config["baseUrl"] = json!("ftp://rtx.test"),
            "The base URL must start with http:// or https://.",
        ),
        (
            |world| {
                world.config["apiKey"] = json!({ "provider": "vault", "reference": "missing#key" });
            },
            "Could not read the API key from its secret provider.",
        ),
        (|world| world.admission.refuses = true, "full"),
    ];
    for (case, detail) in cases {
        assert_eq!(change(case).await.result, unknown(detail));
    }
}

#[tokio::test]
async fn gives_up_on_a_model_that_does_not_answer() {
    let silent = check(world(|_| None)).await;
    let detail = "rtx did not finish the check within 2 minutes.";
    assert_eq!(silent.result, unknown(detail));
    let garbled = check(world(|_| Some((200, json!({ "choices": [] }))))).await;
    assert_eq!(garbled.result, unknown("rtx did not answer the check."));
}

#[test]
fn reads_the_parts_of_an_answer_and_refuses_another_shape() {
    let read = |message: Value| {
        let body = json!({ "choices": [{ "message": message }] });
        read_chat_reply(200, body.to_string())
    };
    let answered = |answer: &str, reasoning: &str| Reply::Answered {
        answer: answer.to_owned(),
        reasoning: reasoning.to_owned(),
        truncated: false,
    };
    let parts = json!([{ "text": "dark " }, { "type": "other" }, { "text": "red" }]);
    assert_eq!(read(json!({ "content": parts })), answered("dark red", ""));
    assert_eq!(
        read(json!({ "content": null, "reasoning_content": null, "reasoning": "blue" })),
        answered("", "blue")
    );
    assert_eq!(read(json!({ "content": 4 })), Reply::Failed);
    assert_eq!(
        read(json!({ "content": [{ "text": null }] })),
        Reply::Failed
    );
    assert_eq!(read_chat_reply(200, "no".to_owned()), Reply::Failed);
}

#[test]
fn names_only_whole_colour_words() {
    assert_eq!(last_colour("Bored, RED."), Some("red".to_owned()));
    assert_eq!(last_colour("reddish"), None);
    assert_eq!(quote(" a\n\tb "), "a b");
    assert_eq!(quote(&"x".repeat(61)), format!("{}…", "x".repeat(60)));
}

#[test]
fn shuffles_four_distinct_colours() {
    for _ in 0..50 {
        let mut colours = shuffled_colours().to_vec();
        assert!(colours.iter().all(|colour| COLOURS.contains(colour)));
        colours.sort_unstable();
        colours.dedup();
        assert_eq!(colours.len(), CHALLENGES);
    }
}

// The hashes are of images that zlib inflates to the right pixels and Pillow opens as 128 by 128
// pixels of one colour.
#[test]
fn draws_a_png_of_one_colour() {
    for (rgb, hash) in [
        (
            [230, 30, 30],
            "783230f212e97161c9ce53cd557d1db7b118771718377a44d0115425389d6954",
        ),
        (
            [255, 255, 255],
            "a3f798b9e034372e4273aac3e4a913b60ed821695088593a311604c4ce60a322",
        ),
        (
            [0, 0, 0],
            "d86687ff17c105f0e75cf393f56d6a4fce992dbdcf236a18e5bb870b7c6408f0",
        ),
    ] {
        assert_eq!(hex::encode(Sha256::digest(solid_colour_png(rgb))), hash);
    }
    assert_eq!(PALETTE.map(|(name, _)| name), COLOURS);
    let url = challenge_image_url("red").unwrap();
    assert!(url.starts_with("data:image/png;base64,iVBORw0KGgo"));
    assert_eq!(challenge_image_url("grey"), None);
}
