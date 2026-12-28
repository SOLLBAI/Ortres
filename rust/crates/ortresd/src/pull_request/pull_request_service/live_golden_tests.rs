//! Node's recorded answers over a fake GitHub (`rust/fixtures/golden/pullRequests/record.mjs`),
//! asked of ortresd over the same replies.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::*;

#[path = "live_reads_golden_tests.rs"]
mod reads;

const METHODS: [&str; 4] = [
    "diffFileContents",
    "filesViewed",
    "setThreadResolution",
    "stack",
];

pub(super) fn fixture(method: &str, file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden")
        .join(format!("pullRequests.{method}"))
        .join(file);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// What a fake was asked, in the shape of one entry of `host.json` without its answer.
fn request_of(request: &HttpRequest) -> Value {
    let mut asked = json!({
        "method": request.method.to_string(),
        "path": request.url.trim_start_matches("https://api.github.com/"),
        "body": request
            .body
            .as_deref()
            .map(|body| serde_json::from_slice::<Value>(body).expect("a JSON body")),
    });
    if request
        .headers
        .iter()
        .any(|(name, value)| name == "accept" && value.contains("diff"))
    {
        asked["diff"] = json!(true);
    }
    asked
}

/// The recorded exchanges of the method being asked, and what ortresd asked meanwhile.
#[derive(Default)]
pub(super) struct Replay {
    pub(super) recorded: Vec<Value>,
    pub(super) asked: Vec<Value>,
}

pub(super) fn replaying(replay: Arc<Mutex<Replay>>) -> HttpClient {
    Arc::new(move |request| {
        let asked = request_of(&request);
        let mut replay = lock(&replay);
        let answer = replay
            .recorded
            .iter()
            .find(|exchange| {
                ["method", "path", "diff", "body"]
                    .iter()
                    .all(|key| exchange[key] == asked[key])
            })
            .map(|exchange| exchange["answer"].clone());
        replay.asked.push(asked);
        let answer = answer.unwrap_or_else(|| json!({ "status": 404, "body": "not recorded" }));
        let body = answer["body"].as_str().expect("a body").to_owned();
        std::future::ready(Ok(HttpResponse {
            status: u16::try_from(answer["status"].as_u64().expect("a status")).unwrap(),
            headers: HashMap::from([("content-type".to_owned(), "application/json".to_owned())]),
            body: futures::stream::iter([Ok(body.into_bytes())]).boxed(),
        }))
        .boxed()
    })
}

#[tokio::test]
async fn answers_like_node_in_the_recorded_cases() {
    let replay = Arc::new(Mutex::new(Replay::default()));
    // One server for all four, as Node had when recording: what it holds carries over.
    let server = server_over(
        "https://github.com/acme/web.git",
        None,
        replaying(Arc::clone(&replay)),
        Asked::default(),
    )
    .await;
    let mut compared = 0;
    for method in METHODS {
        let cases: Vec<Value> = serde_json::from_str(&fixture(method, "cases.json")).unwrap();
        let recorded: Vec<Value> = serde_json::from_str(&fixture(method, "host.json")).unwrap();
        let answers = fixture(method, "node.ndjson");
        assert_eq!(cases.len(), answers.lines().count(), "{method}");
        let requests: Vec<Value> = recorded
            .iter()
            .map(|exchange| {
                let mut request = exchange.clone();
                request.as_object_mut().unwrap().remove("answer");
                request
            })
            .collect();
        *lock(&replay) = Replay {
            recorded,
            asked: Vec::new(),
        };
        for (case, line) in cases.iter().zip(answers.lines()) {
            let name = case["name"].as_str().unwrap();
            let line: Value = serde_json::from_str(line).unwrap();
            assert_eq!(line["name"], case["name"]);
            let call = Arc::clone(&server.live)
                .call(case["method"].as_str().unwrap(), case["payload"].clone());
            let answer = within(call).await;
            // A success without a value has no `ok` in the recording.
            let actual = match answer {
                Ok(Value::Null) if line["exit"].get("ok").is_none() => json!({}),
                Ok(value) => json!({ "ok": value }),
                Err(Failure::Fail(error)) => json!({
                    "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] },
                }),
                Err(other) => panic!("{method} {name}: {other:?}"),
            };
            assert_eq!(actual, line["exit"], "{method} {name}");
            compared += 1;
        }
        assert_eq!(lock(&replay).asked, requests, "{method}");
    }
    assert_eq!(compared, 14);
    let told: Vec<(Value, Value)> = lock(&server.told)
        .iter()
        .map(|told| {
            let told: Value = serde_json::from_str(told).unwrap();
            (told["number"].clone(), told["succeeded"].clone())
        })
        .collect();
    // Resolve, unresolve, a viewer who may not, a thread the host does not find.
    assert_eq!(
        told,
        [(7, true), (7, true), (8, false), (7, false)]
            .map(|(number, succeeded)| (json!(number), json!(succeeded)))
    );
}
