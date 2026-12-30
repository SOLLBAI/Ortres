//! Against a made-up sign-in service. What it must be asked is in the tests of
//! apps/server/src/cloud/CliTokenManager.test.ts.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use futures::{FutureExt as _, StreamExt as _, stream};
use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::forge::source_control_github::server_git_hub_rest::HttpResponse;

pub const TOKEN_ENDPOINT: &str = "https://clerk.example.test/oauth/token";
pub const DEVICE_ENDPOINT: &str = "https://clerk.example.test/oauth/device_authorization";

/// The method, the URL, the authorization, and the body.
pub type Asked = Arc<Mutex<Vec<[String; 4]>>>;

/// Gives the answers one after the other. `None` stands for a server that never answers.
pub fn answering(answers: Vec<Option<(u16, Value)>>) -> (HttpClient, Asked) {
    let answers = Mutex::new(VecDeque::from(answers));
    let asked = Asked::default();
    let seen = Arc::clone(&asked);
    let http: HttpClient = Arc::new(move |request| {
        let mut headers = request.headers.iter();
        let bearer = headers.find(|(name, _)| name == "authorization");
        seen.lock().unwrap().push([
            request.method.to_string(),
            request.url,
            bearer.map_or_else(String::new, |(_, value)| value.clone()),
            String::from_utf8(request.body.unwrap_or_default()).unwrap(),
        ]);
        let answer = answers
            .lock()
            .unwrap()
            .pop_front()
            .expect("one more answer");
        async move {
            let Some((status, body)) = answer else {
                return std::future::pending().await;
            };
            let body = body.to_string().into_bytes();
            Ok(HttpResponse {
                status,
                headers: HashMap::new(),
                body: stream::iter([Ok(body)]).boxed(),
            })
        }
        .boxed()
    });
    (http, asked)
}

pub fn oauth() -> CliOAuth {
    CliOAuth {
        token_endpoint: TOKEN_ENDPOINT.to_owned(),
        client_id: "oauth_client_test".to_owned(),
    }
}

pub fn device_code() -> Value {
    json!({
        "device_code": "device-code-1",
        "user_code": "BCDF-GHJK",
        "verification_uri": "https://accounts.example.test/device",
        "verification_uri_complete": "https://accounts.example.test/device?user_code=BCDF-GHJK",
        "expires_in": 600,
        "interval": 5,
    })
}

pub fn token() -> Value {
    json!({
        "access_token": "test-access-1",
        "refresh_token": "test-refresh-1",
        "id_token": format!("a.{}.b", base64_url_encode(r#"{"email":"me@example.test"}"#)),
        "expires_in": 3600,
        "token_type": "bearer",
    })
}

async fn by_code(
    answers: Vec<Option<(u16, Value)>>,
) -> (
    Result<Value, Failure>,
    Vec<[String; 4]>,
    Vec<String>,
    Duration,
) {
    let (http, asked) = answering(answers);
    let oauth = oauth();
    let service = SignInService {
        oauth: &oauth,
        http: &http,
    };
    let mut terminal = Terminal::answering(None);
    let started = tokio::time::Instant::now();
    let answer = service.by_code(&mut terminal).await;
    let asked = asked.lock().unwrap().clone();
    let said = terminal.said.unwrap_or_default();
    (answer, asked, said, started.elapsed())
}

fn refused(error: &str) -> Option<(u16, Value)> {
    Some((400, json!({ "error": error })))
}

#[tokio::test(start_paused = true)]
async fn shows_a_code_and_waits_for_the_approval() {
    let answers = vec![
        Some((200, device_code())),
        refused("authorization_pending"),
        refused("slow_down"),
        Some((200, token())),
    ];
    let (answer, asked, said, time) = by_code(answers).await;
    assert_eq!(answer, Ok(token()));
    assert_eq!(
        said,
        [
            "Sign in to Ortres Connect. Open on any device:\n  https://accounts.example.test/device?user_code=BCDF-GHJK\nCode: BCDF-GHJK\nWaiting for approval. Expires in 10 min. Ctrl+C cancels."
        ]
    );
    assert_eq!(time.as_secs(), 5 + 5 + 10);
    let [first, polls @ ..] = &asked[..] else {
        panic!("asked nothing");
    };
    assert_eq!(first[1], DEVICE_ENDPOINT);
    assert_eq!(
        first[3],
        "client_id=oauth_client_test&scope=openid+profile+email+offline_access"
    );
    assert_eq!(polls.len(), 3);
    for poll in polls {
        assert_eq!(poll[1], TOKEN_ENDPOINT);
        assert_eq!(
            poll[3],
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&device_code=device-code-1&client_id=oauth_client_test"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn asks_again_after_a_poll_without_an_answer() {
    let answers = vec![
        Some((200, device_code())),
        None,
        Some((503, json!({}))),
        Some((200, token())),
    ];
    let (answer, _, _, time) = by_code(answers).await;
    assert_eq!(answer, Ok(token()));
    // Each of the two adds five seconds to the interval, and the first ten of waiting.
    assert_eq!(time.as_secs(), 5 + 10 + 10 + 15);
}

#[tokio::test(start_paused = true)]
async fn says_why_nobody_was_signed_in() {
    let text = |answer: Result<Value, Failure>| match answer {
        Err(Failure(text)) => text,
        Ok(_) => panic!("it signed in"),
    };
    let after_the_code = async |answer| {
        let (answer, ..) = by_code(vec![Some((200, device_code())), answer]).await;
        text(answer)
    };
    assert_eq!(after_the_code(refused("access_denied")).await, DENIED);
    assert_eq!(after_the_code(refused("expired_token")).await, TIMED_OUT);
    let unknown = json!({ "error": "x", "error_description": "It is closed." });
    assert_eq!(
        after_the_code(Some((400, unknown))).await,
        "Could not authorize the Ortres Connect CLI. It is closed."
    );
    let (answer, ..) = by_code(vec![Some((403, json!({})))]).await;
    assert_eq!(
        text(answer),
        "Could not authorize the Ortres Connect CLI. The sign-in service answered with HTTP 403."
    );

    let mut short = device_code();
    short["expires_in"] = json!(12);
    let pending = || refused("authorization_pending");
    let answers = vec![Some((200, short)), pending(), pending(), pending()];
    let (answer, _, _, time) = by_code(answers).await;
    assert_eq!(text(answer), TIMED_OUT);
    assert_eq!(time.as_secs(), 12);
}

/// Goes back to the page as the browser would after the approval, with the given `state`.
fn browser(state: Option<&'static str>, seen: &Arc<Mutex<Vec<(u16, String)>>>) -> OpenBrowser {
    let seen = Arc::clone(seen);
    Arc::new(move |url| {
        let seen = Arc::clone(&seen);
        async move {
            let url = Url::parse(&url).unwrap();
            let fragment = Url::parse(&format!("x:?{}", url.fragment().unwrap())).unwrap();
            let asked: HashMap<_, _> = fragment.query_pairs().into_owned().collect();
            let state = state.unwrap_or(asked["state"].as_str());
            let back = format!(
                "http://127.0.0.1:{}/callback?state={state}&code=code-1",
                asked["port"]
            );
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let page = client.get(back).send().await.unwrap();
            let status = page.status().as_u16();
            let text = page.text().await.unwrap();
            seen.lock().unwrap().push((status, text));
            true
        }
        .boxed()
    })
}

async fn in_browser(
    open: OpenBrowser,
    answers: &[&str],
) -> (
    Result<Option<Value>, Failure>,
    Vec<[String; 4]>,
    Vec<String>,
    u16,
) {
    let (http, asked) = answering(vec![Some((200, token()))]);
    let oauth = oauth();
    let service = SignInService {
        oauth: &oauth,
        http: &http,
    };
    let mut terminal = Terminal::answering(Some(answers));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let answer = service
        .in_browser("https://app.example.test", listener, &open, &mut terminal)
        .await;
    let asked = asked.lock().unwrap().clone();
    (answer, asked, terminal.said.unwrap_or_default(), port)
}

#[tokio::test]
async fn signs_in_through_the_browser_of_this_machine() {
    let seen: Arc<Mutex<Vec<(u16, String)>>> = Arc::default();
    let (answer, asked, said, port) = in_browser(browser(None, &seen), &[""]).await;
    assert_eq!(answer, Ok(Some(token())));
    let pages = seen.lock().unwrap().clone();
    let [(200, page)] = &pages[..] else {
        panic!("the browser got no page");
    };
    assert!(page.contains("<h1>You're connected</h1>"));

    let [prompt] = &said[..] else {
        panic!("said {said:?}");
    };
    let url = prompt.lines().nth(1).unwrap().trim();
    assert!(
        url.starts_with("https://app.example.test/connect#state="),
        "{url}"
    );
    let challenge = url.split("challenge=").nth(1).unwrap();
    let challenge = challenge.split('&').next().unwrap();

    let [[method, endpoint, _, form]] = &asked[..] else {
        panic!("asked {} times", asked.len());
    };
    assert_eq!(
        (method.as_str(), endpoint.as_str()),
        ("POST", TOKEN_ENDPOINT)
    );
    let (start, verifier) = form.split_once("&code_verifier=").unwrap();
    assert_eq!(
        start,
        format!(
            "grant_type=authorization_code&code=code-1&redirect_uri=http%3A%2F%2F127.0.0.1%3A{port}%2Fcallback&client_id=oauth_client_test"
        )
    );
    assert_eq!(base64_url_encode(Sha256::digest(verifier)), challenge);
}

#[tokio::test]
async fn takes_no_code_from_a_page_that_knows_not_its_state() {
    let seen: Arc<Mutex<Vec<(u16, String)>>> = Arc::default();
    let (answer, asked, ..) = in_browser(browser(Some("other"), &seen), &["", "h"]).await;
    assert_eq!(answer, Ok(None));
    assert!(asked.is_empty());
    let expected = "Invalid Ortres Connect authorization callback.".to_owned();
    assert_eq!(*seen.lock().unwrap(), [(400, expected)]);
}

#[tokio::test]
async fn goes_on_with_a_code_where_no_browser_opens() {
    let nothing: OpenBrowser = Arc::new(|_| std::future::ready(false).boxed());
    let (answer, _, said, _) = in_browser(nothing, &["what?", "", " H "]).await;
    assert_eq!(answer, Ok(None));
    assert_eq!(said.len(), 2);
    assert!(said[1].starts_with("Could not open a browser on this device."));
}

#[test]
fn the_last_page_is_that_of_node() {
    const NODE: &str = include_str!("../../../../fixtures/golden/command_line/connect.json");
    let node: Value = serde_json::from_str(NODE).unwrap();
    for (version, stage) in [("1.2.3", "latest"), ("1.2.3-nightly.4", "nightly")] {
        assert_eq!(
            node["signedInPage"][stage],
            completion_page(version),
            "{stage}"
        );
    }
}
