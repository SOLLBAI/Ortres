use std::sync::Mutex;

use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::*;
use crate::project::project_clone_node::test_node::{FakeNode, died, start};

const KEY: &str = "op://Work/Model/key";

fn golden(name: &str) -> String {
    let folder = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden/server.checkSecretSource/"
    );
    std::fs::read_to_string(format!("{folder}{name}")).unwrap()
}

/// Answers `op read` from a table a test can change, and keeps the references it was asked for.
#[derive(Clone)]
struct FakeOp {
    answers: Arc<Mutex<Value>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl FakeOp {
    fn new(answers: Value) -> Self {
        Self {
            answers: Arc::new(Mutex::new(answers)),
            asked: Arc::default(),
        }
    }

    fn answer(&self, reference: &str, stdout: &str, code: i64) {
        self.answers.lock().unwrap()[reference] = json!({ "stdout": stdout, "code": code });
    }

    fn reads(&self) -> usize {
        self.asked.lock().unwrap().len()
    }

    fn driver(&self) -> Arc<dyn SecretProviderDriver> {
        let op = self.clone();
        let spawn: one_password::SpawnFn = Arc::new(move |arguments: Vec<String>| {
            let reference = arguments.last().unwrap().clone();
            let answer = op.answers.lock().unwrap()[&reference].clone();
            op.asked.lock().unwrap().push(reference);
            let output = one_password::SpawnOutput {
                stdout: answer["stdout"].as_str().unwrap_or_default().to_owned(),
                code: answer["code"].as_i64().unwrap_or(1),
            };
            Box::pin(async move { Ok(output) })
        });
        Arc::new(one_password::driver(spawn, std::env::temp_dir()))
    }
}

fn host(node: &FakeNode, settings: Option<Value>, op: &FakeOp) -> Arc<SecretHost> {
    let read_settings: ReadSettings = Arc::new(move || settings.clone());
    let node = Arc::clone(&node.node);
    Arc::new(SecretHost::new(node, read_settings, vec![op.driver()]))
}

fn applies() -> FakeNode {
    start(|_, _| Exit::Success(Value::Null))
}

fn source(reference: &str) -> Value {
    json!({ "source": { "provider": "vault", "reference": reference } })
}

fn read(reference: &str, providers: &Value) -> Value {
    let references = json!([{ "provider": "vault", "reference": reference }]);
    json!({ "references": references, "fresh": false, "secretProviders": providers })
}

#[tokio::test]
async fn answers_as_node_does_and_tells_node_of_a_readable_secret() {
    let fixture: Value = serde_json::from_str(&golden("op.json")).unwrap();
    let node = applies();
    let op = FakeOp::new(fixture["answers"].clone());
    let host = host(&node, Some(fixture["settings"].clone()), &op);
    let mut compared = 0;
    for line in golden("node.ndjson").lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        assert!(is_valid_check(&case["payload"]));
        let ours = host.check(&case["payload"]).await.unwrap();
        assert_eq!(ours, case["exit"]["value"], "{}", case["name"]);
        compared += 1;
    }
    assert_eq!(compared, 7);
    let reference = json!({ "provider": "vault", "reference": KEY });
    let applied = json!({ "reference": reference, "value": "made-up-value" });
    let applied = (APPLY.to_owned(), applied);
    // The two cases with a readable secret.
    assert_eq!(node.asked(), [applied.clone(), applied]);
}

#[tokio::test]
async fn a_check_reaches_what_node_reads() {
    let fixture: Value = serde_json::from_str(&golden("op.json")).unwrap();
    let providers = fixture["settings"]["secretProviders"].clone();
    let node = applies();
    let op = FakeOp::new(json!({}));
    let host = host(&node, Some(fixture["settings"].clone()), &op);
    let ask =
        async |tag: &str, payload: Value| answer(Some(Arc::clone(&host)), tag, &payload).await;

    // A failed read is held, so a vault is not asked to unlock again.
    let payload = read(KEY, &providers);
    assert_eq!(ask(READ, payload.clone()).await, Ok(json!([null])));
    assert_eq!(ask(READ, payload.clone()).await, Ok(json!([null])));
    assert_eq!(op.reads(), 1);

    op.answer(KEY, "first", 0);
    host.check(&source(KEY)).await.unwrap();
    assert_eq!(ask(READ, payload.clone()).await, Ok(json!(["first"])));
    assert_eq!(op.reads(), 2);

    op.answer(KEY, "second", 0);
    assert_eq!(ask(READ, payload.clone()).await, Ok(json!(["first"])));
    let forgotten = json!({ "references": payload["references"] });
    assert_eq!(ask(INVALIDATE, forgotten).await, Ok(Value::Null));
    assert_eq!(ask(READ, payload.clone()).await, Ok(json!(["second"])));
    op.answer(KEY, "third", 0);
    let everything = json!({ "references": null });
    assert_eq!(ask(INVALIDATE, everything).await, Ok(Value::Null));
    assert_eq!(ask(READ, payload).await, Ok(json!(["third"])));

    for (tag, payload) in [
        (READ, json!({ "references": [], "fresh": false })),
        (INVALIDATE, json!({})),
        (
            INVALIDATE,
            json!({ "references": [{ "provider": "vault" }] }),
        ),
    ] {
        assert!(matches!(ask(tag, payload).await, Err(Failure::Die(_))));
    }
    assert!(answer(None, READ, &json!({})).await.is_err());
}

#[tokio::test]
async fn reads_with_the_providers_node_sent_when_only_node_can_read_the_settings() {
    let fixture: Value = serde_json::from_str(&golden("op.json")).unwrap();
    let node = applies();
    let op = FakeOp::new(fixture["answers"].clone());
    let host = host(&node, None, &op);
    let payload = read(KEY, &fixture["settings"]["secretProviders"]);
    assert_eq!(host.read(&payload).await, Some(json!(["made-up-value"])));
    // Node checks it, over this resolver.
    let handed_back = Err(hand_back_because(HandBack::Unsupported));
    assert_eq!(host.check(&source(KEY)).await, handed_back);
    assert_eq!(op.reads(), 1);
    assert!(node.asked().is_empty());
}

#[tokio::test]
async fn node_checks_again_when_it_could_not_be_told_of_the_secret() {
    let fixture: Value = serde_json::from_str(&golden("op.json")).unwrap();
    let node = start(|_, _| died());
    let op = FakeOp::new(fixture["answers"].clone());
    let host = host(&node, Some(fixture["settings"].clone()), &op);
    let handed_back = Err(hand_back_because(HandBack::NodeCall));
    assert_eq!(host.check(&source(KEY)).await, handed_back);
}

/// For the tests of other modules.
pub(crate) mod test_support {
    use super::*;

    /// A host with the provider `vault`, whose every read fails, and the count of its reads.
    pub(crate) fn counting(node: &FakeNode) -> (Arc<SecretHost>, impl Fn() -> usize + use<>) {
        let op = FakeOp::new(json!({}));
        let fixture: Value = serde_json::from_str(&golden("op.json")).unwrap();
        let host = host(node, Some(fixture["settings"].clone()), &op);
        (host, move || op.reads())
    }

    /// A host that knows only what Node sends, with `reference` readable as `value`.
    pub(crate) fn told_by_node(node: &FakeNode, reference: &str, value: &str) -> Arc<SecretHost> {
        let op = FakeOp::new(json!({}));
        op.answer(reference, value, 0);
        host(node, None, &op)
    }
}
