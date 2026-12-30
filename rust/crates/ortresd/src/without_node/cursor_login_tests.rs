#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use axum::Router;
use axum::http::{HeaderMap, Method, Uri};
use futures::future::BoxFuture;
use ortres_provider::provider_cursor::server_auth::{AbortSignal, SdkCredentialStore};
use pretty_assertions::assert_eq;

use super::*;

const NAME: &str = "Ortres - Cursor";

#[derive(Debug, Clone, PartialEq)]
struct Asked {
    path: String,
    query: String,
    token: String,
    body: Value,
}

/// A Cursor on this machine, which gives each path its answers in turn, and then the last again.
struct Api {
    origin: String,
    asked: Arc<Mutex<Vec<Asked>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Api {
    fn drop(&mut self) {
        self.server.abort();
    }
}

type Answers = Vec<(&'static str, Vec<(u16, Value)>)>;

impl Api {
    async fn start(answers: Answers) -> Self {
        let asked = Arc::new(Mutex::new(Vec::<Asked>::new()));
        let seen = Arc::clone(&asked);
        let answer = move |method: Method, uri: Uri, headers: HeaderMap, body: String| {
            let path = format!("{method} {}", uri.path());
            let mut seen = seen.lock().unwrap();
            let turn = seen.iter().filter(|asked| asked.path == path).count();
            let token = headers.get("authorization");
            seen.push(Asked {
                query: uri.query().unwrap_or_default().to_owned(),
                token: token.map_or("", |it| it.to_str().unwrap()).to_owned(),
                body: serde_json::from_str(&body).unwrap_or_default(),
                path: path.clone(),
            });
            let answers = answers.iter().find(|(asked, _)| *asked == path);
            let (_, answers) = answers.unwrap_or_else(|| panic!("nobody answers {path}"));
            let (status, answer) = &answers[turn.min(answers.len() - 1)];
            let answer = answer.as_str().map_or(answer.to_string(), str::to_owned);
            std::future::ready((StatusCode::from_u16(*status).unwrap(), answer))
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(answer);
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            origin,
            asked,
            server,
        }
    }

    fn asked(&self, path: &str) -> Vec<Asked> {
        let asked = self.asked.lock().unwrap();
        let of_path = asked.iter().filter(|asked| asked.path == path);
        of_path.cloned().collect()
    }
}

#[derive(Default)]
struct Store(Mutex<Option<StoredSdkCredentials>>);

impl SdkCredentialStore for Store {
    fn load(&self) -> BoxFuture<'_, Result<Option<StoredSdkCredentials>, String>> {
        std::future::ready(Ok(self.0.lock().unwrap().clone())).boxed()
    }

    fn save(&self, credentials: StoredSdkCredentials) -> BoxFuture<'_, Result<(), String>> {
        *self.0.lock().unwrap() = Some(credentials);
        std::future::ready(Ok(())).boxed()
    }

    fn clear(&self) -> BoxFuture<'_, Result<(), String>> {
        *self.0.lock().unwrap() = None;
        std::future::ready(Ok(())).boxed()
    }
}

#[derive(Default)]
struct SignIn {
    store: Arc<Store>,
    signal: AbortSignal,
    urls: Arc<Mutex<Vec<String>>>,
}

impl SignIn {
    async fn at(&self, api: &Api) -> Result<SdkLoginResult, String> {
        let urls = Arc::clone(&self.urls);
        let login = login_at(Cursor {
            api: api.origin.clone(),
            website: WEBSITE.to_owned(),
            client: || reqwest::Client::builder().no_proxy().build().unwrap(),
            base_delay: Duration::from_millis(1),
        });
        let signed_in = login(SdkLoginOptions {
            open_browser: false,
            store: Arc::clone(&self.store) as _,
            signal: self.signal.clone(),
            api_key_name: NAME.to_owned(),
            on_login_url: Arc::new(move |url| urls.lock().unwrap().push(url)),
        });
        let signed_in = tokio::time::timeout(Duration::from_secs(20), signed_in);
        signed_in.await.unwrap().map_err(|error| {
            assert_eq!(error.kind, Some(CursorSdkErrorKind::CursorSdkError));
            error.message
        })
    }
}

const POLL: &str = "POST /auth/poll";
const OLD_POLL: &str = "GET /auth/poll";
const CREATE: &str = "POST /aiserver.v1.DashboardService/CreateUserApiKey";
const ME: &str = "POST /aiserver.v1.DashboardService/GetMe";
const TIMED_OUT: &str = "Login failed or timed out. Please try again.";

fn tokens() -> (u16, Value) {
    let tokens = json!({ "accessToken": "access", "refreshToken": "refresh" });
    (200, tokens)
}

#[tokio::test]
async fn makes_a_key_for_the_one_who_signs_in() {
    let api = Api::start(vec![
        (
            POLL,
            vec![(404, json!("Not found")), (500, json!("")), tokens()],
        ),
        (CREATE, vec![(200, json!({ "apiKey": "a-key" }))]),
        (ME, vec![(200, json!({ "email": "someone@example.com" }))]),
    ])
    .await;
    let sign_in = SignIn::default();
    let result = sign_in.at(&api).await.unwrap();
    assert_eq!(result.api_key, "a-key");
    assert_eq!(result.email.as_deref(), Some("someone@example.com"));
    let expires_at = result.api_key_expires_at_ms.unwrap();
    let left = expires_at - now_millis() as f64;
    assert!((0.0..=API_KEY_TTL_MS as f64).contains(&left), "{left}");

    let polls = api.asked(POLL);
    assert_eq!(polls.len(), 3);
    let text = |name: &str| polls[0].body[name].as_str().unwrap().to_owned();
    let challenge = base64_url_encode(Sha256::digest(text("verifier")));
    let url = format!(
        "https://cursor.com/loginDeepControl?challenge={challenge}&uuid={}&mode=login&redirectTarget=sdk",
        text("uuid")
    );
    assert_eq!(*sign_in.urls.lock().unwrap(), [url]);
    let created = &api.asked(CREATE)[0];
    assert_eq!(created.token, "Bearer access");
    let expiry = (expires_at as i64).to_string();
    assert_eq!(created.body, json!({ "name": NAME, "expiresAt": expiry }));

    let saved = sign_in.store.0.lock().unwrap().clone().unwrap();
    assert_eq!((saved.version, saved.backend_url), (1, api.origin.clone()));
    assert_eq!(saved.api_key, "a-key");
    assert_eq!(saved.api_key_expires_at_ms, Some(expires_at));
    assert_eq!(saved.email, result.email);
}

#[tokio::test]
async fn asks_an_older_cursor_in_its_own_way() {
    let unknown =
        |method: &str| json!({ "message": format!("Route {method}:/auth/poll not found") });
    let api = Api::start(vec![
        (POLL, vec![(404, unknown("POST"))]),
        (OLD_POLL, vec![(404, json!("")), tokens()]),
        (CREATE, vec![(200, json!({ "apiKey": "a-key" }))]),
        (ME, vec![(500, json!(""))]),
    ])
    .await;
    let result = SignIn::default().at(&api).await.unwrap();
    assert_eq!((result.api_key.as_str(), result.email), ("a-key", None));
    assert_eq!(api.asked(POLL).len(), 1);
    let sent = &api.asked(POLL)[0].body;
    let text = |name: &str| sent[name].as_str().unwrap();
    let query = format!("uuid={}&verifier={}", text("uuid"), text("verifier"));
    let polls = api.asked(OLD_POLL);
    assert_eq!((polls.len(), &polls[1].query), (2, &query));

    let api = Api::start(vec![
        (POLL, vec![(404, unknown("POST"))]),
        (OLD_POLL, vec![(404, unknown("GET"))]),
    ])
    .await;
    let refused = SignIn::default().at(&api).await;
    assert_eq!(refused.unwrap_err(), TIMED_OUT);
    assert_eq!(api.asked(OLD_POLL).len(), 1);
}

#[tokio::test]
async fn says_why_there_is_no_key() {
    let api = Api::start(vec![(POLL, vec![(500, json!(""))])]).await;
    let refused = SignIn::default().at(&api).await;
    assert_eq!(refused.unwrap_err(), TIMED_OUT);
    assert_eq!(api.asked(POLL).len(), 3);

    let api = Api::start(vec![(POLL, vec![(200, json!({ "accessToken": "a" }))])]).await;
    let refused = SignIn::default().at(&api).await;
    assert_eq!(refused.unwrap_err(), TIMED_OUT);

    let denied = json!({ "code": "permission_denied", "message": "Not for you" });
    let api = Api::start(vec![(POLL, vec![tokens()]), (CREATE, vec![(403, denied)])]).await;
    let sign_in = SignIn::default();
    let refused = sign_in.at(&api).await;
    assert_eq!(
        refused.unwrap_err(),
        "Login succeeded, but creating an SDK API key failed: Not for you (your team's settings may restrict user API keys — ask a team admin, or pass an existing API key directly)"
    );
    assert_eq!(*sign_in.store.0.lock().unwrap(), None);

    let api = Api::start(vec![
        (POLL, vec![tokens()]),
        (CREATE, vec![(200, json!({}))]),
    ])
    .await;
    let refused = SignIn::default().at(&api).await;
    assert_eq!(
        refused.unwrap_err(),
        "Login succeeded, but the server returned an empty API key."
    );
}

#[tokio::test]
async fn a_cancelled_sign_in_asks_no_more() {
    let api = Api::start(vec![(POLL, vec![tokens()])]).await;
    let sign_in = SignIn::default();
    sign_in.signal.abort();
    assert_eq!(sign_in.at(&api).await.unwrap_err(), "Login was cancelled.");
    assert!(api.asked(POLL).is_empty());
}

#[test]
fn knows_the_answer_for_a_path_that_is_not_there() {
    let route = |message: &str| is_unknown_route(&json!({ "message": message }).to_string());
    assert!(route("Route GET:/auth/poll not found"));
    assert!(!route("Route GET /auth/poll not found"));
    assert!(!route("not found"));
    assert!(!is_unknown_route("Not found"));
}
