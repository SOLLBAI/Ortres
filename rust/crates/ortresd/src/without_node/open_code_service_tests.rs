use axum::http::{HeaderMap, Method, Uri};
use pretty_assertions::assert_eq;

use super::*;

const VERSION: &str = "2.2.5";

type Asked = Arc<Mutex<Vec<String>>>;

/// A service that says it runs as `pid`.
async fn service(pid: u32, status: u16) -> (String, Asked) {
    let asked = Asked::default();
    let log = Arc::clone(&asked);
    let app = axum::Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
        // opencode:secret
        let allowed = headers["authorization"] == "Basic b3BlbmNvZGU6c2VjcmV0";
        log.lock()
            .unwrap()
            .push(format!("{method} {} {allowed}", uri.path()));
        let body = if uri.path() == "/api/info" {
            json!({ "version": VERSION, "pid": pid })
        } else {
            json!({ "handoff": handoff() })
        };
        let status = StatusCode::from_u16(status).unwrap();
        async move { (status, body.to_string()) }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, asked)
}

fn handoff() -> Value {
    json!({
        "directory": "/run/pty", "instanceID": "i", "ticket": "t",
        "expiresAt": 9_000_000_000_000_i64,
    })
}

struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn file(&self) -> String {
        let file = self.0.path().join("service.json");
        file.to_str().unwrap().to_owned()
    }

    fn register(&self, url: &str, pid: u32) {
        let info = json!({ "id": "one", "url": url, "pid": pid, "password": "secret" });
        std::fs::write(self.file(), info.to_string()).unwrap();
    }
}

fn live() -> LiveOpenCodeService {
    LiveOpenCodeService {
        http: reqwest::Client::builder().no_proxy().build().unwrap(),
        launcher: Vec::new(),
    }
}

#[tokio::test]
async fn finds_a_ready_service_of_the_wanted_version() {
    let home = Home::new();
    let me = std::process::id();
    assert_eq!(live().discover(home.file(), None).await, None);

    let (url, asked) = service(me, 200).await;
    home.register(&url, me);
    let wanted = |version: &str| Some(version.to_owned());
    assert_eq!(live().discover(home.file(), None).await, Some(url.clone()));
    assert_eq!(
        live().discover(home.file(), wanted(VERSION)).await,
        Some(url.clone())
    );
    assert_eq!(live().discover(home.file(), wanted("2.2.6")).await, None);
    assert_eq!(asked.lock().unwrap()[0], "GET /api/info true");

    // Another process has the port now.
    home.register(&url, me + 1);
    assert_eq!(live().discover(home.file(), None).await, None);
    let (starting, _) = service(me, 503).await;
    home.register(&starting, me);
    assert_eq!(live().discover(home.file(), None).await, None);
}

#[tokio::test]
async fn hands_the_terminals_over_and_ends_the_registered_process() {
    let home = Home::new();
    let mut sleeper = if cfg!(windows) {
        let mut ping = std::process::Command::new("ping");
        ping.args(["-n", "60", "127.0.0.1"]);
        ping
    } else {
        let mut sleep = std::process::Command::new("sleep");
        sleep.arg("60");
        sleep
    };
    let mut sleeper = sleeper.stdout(Stdio::null()).spawn().unwrap();
    let (url, asked) = service(sleeper.id(), 200).await;
    home.register(&url, sleeper.id());

    live().stop(home.file()).await.unwrap();
    assert!(!sleeper.wait().unwrap().success());
    assert!(!Path::new(&home.file()).exists());
    assert_eq!(
        *asked.lock().unwrap(),
        ["POST /api/experimental/persistent-pty/handoff true"]
    );
    assert_eq!(handoff_for_next(&home.file()).await, Some(handoff()));

    // The next service has registered itself, so the terminals are its own.
    let me = std::process::id();
    let (url, _) = service(me, 200).await;
    home.register(&url, me);
    assert_eq!(handoff_for_next(&home.file()).await, None);
    let ready = live().ensure(home.file(), Vec::new(), HashMap::new());
    ready.await.unwrap();
    assert!(!Path::new(&handoff_file(&home.file())).exists());
}

#[tokio::test]
async fn never_ends_this_process() {
    let home = Home::new();
    let me = std::process::id();
    let (url, _) = service(me, 200).await;
    home.register(&url, me);
    let refused = live().stop(home.file()).await.unwrap_err();
    assert_eq!(refused, format!("Process {me} is no OpenCode service"));
}

#[tokio::test]
async fn says_why_a_service_did_not_start() {
    let home = Home::new();
    let command = if cfg!(windows) {
        ["cmd.exe", "/d", "/c", "echo no database>&2&exit 3"].map(str::to_owned)
    } else {
        ["/bin/sh", "-e", "-c", "echo no database >&2; exit 3"].map(str::to_owned)
    };
    let failed = live().ensure(home.file(), command.to_vec(), HashMap::new());
    assert_eq!(
        failed.await.unwrap_err(),
        "Server process exited with code 3\nno database"
    );
}
