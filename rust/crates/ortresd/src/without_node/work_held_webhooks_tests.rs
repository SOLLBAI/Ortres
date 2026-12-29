use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use futures::{FutureExt as _, stream};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::*;
use crate::cloud::config::{RELAY_ENVIRONMENT_CREDENTIAL_SECRET, RELAY_URL_SECRET};
use crate::forge::source_control_github::server_git_hub_rest::{HttpRequest, HttpResponse};

const LINKED: [(&str, &str); 3] = [
    (HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET, "true"),
    (RELAY_URL_SECRET, "https://relay.example.test"),
    (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, "made-up"),
];

type Asked = Arc<Mutex<Vec<HttpRequest>>>;

/// A relay that gives `replies` and after them that it holds nothing.
fn held(secrets: &[(&str, &str)], replies: &[(u16, Value)]) -> (HeldWebhooks, Asked) {
    let store = ServerSecretStore::in_memory();
    for (name, value) in secrets {
        store.set(name, value.as_bytes()).unwrap();
    }
    let asked = Asked::default();
    let requests = Arc::clone(&asked);
    let replies = Mutex::new(VecDeque::from(replies.to_vec()));
    let http: HttpClient = Arc::new(move |request| {
        requests.lock().unwrap().push(request);
        let reply = replies.lock().unwrap().pop_front();
        let (status, body) = reply.unwrap_or((200, json!({ "pending": false })));
        async move {
            Ok(HttpResponse {
                status,
                headers: HashMap::new(),
                body: stream::iter([Ok(body.to_string().into_bytes())]).boxed(),
            })
        }
        .boxed()
    });
    let held = HeldWebhooks {
        secrets: Arc::new(store),
        environment_id: "env/1".to_owned(),
        http,
    };
    (held, asked)
}

/// The tunnel connects this many seconds after the time before.
fn connections<const N: usize>(after: [u64; N]) -> BoxStream<'static, ()> {
    stream::iter(after)
        .then(|seconds| tokio::time::sleep(Duration::from_secs(seconds)))
        .boxed()
}

#[tokio::test(start_paused = true)]
async fn asks_once_each_time_the_tunnel_connects() {
    let (held, asked) = held(&LINKED, &[(200, json!({ "pending": true }))]);
    held.follow(connections([0, 1, 1, 10])).await;
    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 2);
    for request in asked.iter() {
        assert_eq!(request.method, Method::POST);
        assert_eq!(
            request.url,
            "https://relay.example.test/v1/environments/env%2F1/hooks/wake"
        );
        let bearer = ("authorization".to_owned(), "Bearer made-up".to_owned());
        assert_eq!(request.headers, [bearer]);
    }
}

#[tokio::test(start_paused = true)]
async fn asks_again_until_the_relay_answers() {
    let refused = (503, json!({}));
    let unread = (200, json!({ "pending": "yes" }));
    let pending = (200, json!({ "pending": true }));
    let (held, asked) = held(&LINKED, &[refused, unread, pending]);
    let started = Instant::now();
    assert_eq!(held.wake_with_retries().await, Ok(true));
    assert_eq!(asked.lock().unwrap().len(), 3);
    assert_eq!(started.elapsed().as_secs(), 6);
}

#[tokio::test(start_paused = true)]
async fn gives_up_until_the_tunnel_connects_again() {
    let refused = vec![(503, json!({})); 4];
    let (held, asked) = held(&LINKED, &refused);
    held.follow(connections([0, 60])).await;
    assert_eq!(asked.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn asks_nothing_without_a_link_that_holds_them() {
    let [holds, url, credential] = LINKED;
    let off = (HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET, "false");
    let empty = (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, "");
    for secrets in [
        vec![],
        vec![url, credential],
        vec![off, url, credential],
        vec![holds, url],
        vec![holds, url, empty],
    ] {
        let (held, asked) = held(&secrets, &[]);
        assert_eq!(held.wake().await, Ok(false), "{secrets:?}");
        assert!(asked.lock().unwrap().is_empty());
    }
}
