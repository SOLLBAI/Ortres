//! The app's own server, with this program in the place of ortresd and as the keeper. Everything
//! is in a temporary folder.
//!
//! It has no test harness: the servers get their arguments from the keeper, and a harness would
//! read them as its own.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ortres_app::app::local_server::{
    self, Exposure, Home, KEEP_ARGUMENT, LocalServer, Plan, Programs, Status,
};
use ortres_client::thread_commands::uuid_v4;
use ortres_shared::desktop_bootstrap_token::{
    current_desktop_bootstrap_token, desktop_readiness_proof,
};
use serde_json::{Value, json};

/// Longer than any single step here takes on a busy machine.
const PATIENCE: Duration = Duration::from_secs(60);

fn main() -> std::process::ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if matches!(&arguments[..], [only] if only == KEEP_ARGUMENT) {
        return local_server::keep();
    }
    run(arguments);
    std::process::ExitCode::SUCCESS
}

fn run(arguments: Vec<String>) {
    let has = |name: &str| arguments.iter().any(|argument| argument == name);
    if has("--bootstrap-fd") {
        return fake::server(&arguments);
    }
    if has("--own-a-server") {
        return own_a_server(&arguments);
    }
    if has("--list") {
        return;
    }
    let tests: [(&str, fn()); 11] = [
        (
            "starts_the_server_as_it_was_chosen",
            starts_the_server_as_it_was_chosen,
        ),
        (
            "goes_back_when_the_server_does_not_start",
            goes_back_when_the_server_does_not_start,
        ),
        (
            "goes_back_when_a_policy_refuses",
            goes_back_when_a_policy_refuses,
        ),
        ("starts_and_signs_in", starts_and_signs_in),
        ("waits_until_ortresd_signs_in", waits_until_ortresd_signs_in),
        (
            "says_that_ortresd_signs_nobody_in",
            says_that_ortresd_signs_nobody_in,
        ),
        ("keeps_secrets_to_itself", keeps_secrets_to_itself),
        ("comes_back_after_a_crash", comes_back_after_a_crash),
        ("says_why_it_does_not_start", says_why_it_does_not_start),
        (
            "leaves_the_folder_of_another_server",
            leaves_the_folder_of_another_server,
        ),
        (
            "leaves_nothing_after_a_crash_of_the_app",
            leaves_nothing_after_a_crash_of_the_app,
        ),
    ];
    let wanted: Vec<&String> = arguments
        .iter()
        .filter(|argument| !argument.starts_with('-'))
        .collect();
    for (name, test) in tests {
        if wanted.is_empty() || wanted.iter().any(|part| name.contains(part.as_str())) {
            println!("test {name}");
            test();
        }
    }
    println!("local server: ok");
}

/// A version's folder and a data folder, both removed at the end.
struct Setup {
    root: PathBuf,
    changes: Arc<AtomicUsize>,
}

impl Drop for Setup {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("{}", self.log());
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Setup {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("ortres native {}", uuid_v4().unwrap()));
        let setup = Self {
            root,
            changes: Arc::default(),
        };
        let suffix = std::env::consts::EXE_SUFFIX;
        let this = std::env::current_exe().unwrap();
        for to in [
            format!("ortres-app{suffix}"),
            format!("ortresd/ortresd{suffix}"),
        ] {
            let to = setup.programs().join(to);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(&this, to).unwrap();
        }
        std::fs::create_dir_all(setup.home()).unwrap();
        setup
    }

    fn programs(&self) -> PathBuf {
        self.root.join("app")
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn write(&self, path: &str, text: &str) {
        std::fs::write(self.root.join(path), text).unwrap();
    }

    /// Makes the fake servers of this data folder behave in a way of [`fake::wants`].
    fn want(&self, behaviour: &str) {
        self.write(&format!("home/want-{behaviour}"), "");
    }

    fn plan(&self) -> Plan {
        let suffix = std::env::consts::EXE_SUFFIX;
        let program = self.programs().join(format!("ortres-app{suffix}"));
        Plan {
            keeper: program.clone(),
            programs: Programs::beside(&program).expect("the programs"),
            home: Home::new(Some(&self.home()), &self.root.join("user")).unwrap(),
        }
    }

    fn start(&self) -> LocalServer {
        self.start_with(Exposure::default(), None)
    }

    fn start_with(&self, exposure: Exposure, fallback: Option<Exposure>) -> LocalServer {
        let changes = Arc::clone(&self.changes);
        LocalServer::start(&self.plan(), exposure, fallback, move || {
            changes.fetch_add(1, Ordering::Relaxed);
        })
        .unwrap()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.home().join("userdata/logs/native-server.log"))
            .unwrap_or_default()
    }

    /// Everything the fake programs wrote down about their starts.
    fn records(&self, name: &str) -> Vec<Value> {
        std::fs::read_to_string(self.home().join(format!("{name}.jsonl")))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn nothing_is_left(&self) {
        wait("the servers to end", || {
            self.records("server")
                .iter()
                .all(|record| !is_alive(record))
        });
    }
}

/// The fake programs listen on a port of their own for as long as they run. An id could be another
/// process by now.
fn is_alive(record: &Value) -> bool {
    let port = u16::try_from(record["alive"].as_u64().unwrap()).unwrap();
    TcpStream::connect(("127.0.0.1", port)).is_ok()
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn ready(server: &LocalServer) -> (String, String) {
    let mut found = None;
    wait("the server", || match server.status() {
        Status::Ready { address, token } => {
            found = Some((address, token));
            true
        }
        Status::Failed(reason) => panic!("it failed: {reason}"),
        Status::Starting | Status::Progress(_) => false,
    });
    found.unwrap()
}

fn failure(server: &LocalServer) -> String {
    let mut found = None;
    wait("a failure", || {
        if let Status::Failed(reason) = server.status() {
            found = Some(reason);
        }
        found.is_some()
    });
    found.unwrap()
}

fn get(address: &str, path: &str) -> String {
    let mut stream = TcpStream::connect(address.strip_prefix("http://").unwrap()).unwrap();
    write!(stream, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

fn starts_and_signs_in() {
    let setup = Setup::new();
    let server = setup.start();
    let (address, token) = ready(&server);
    assert_eq!(token, "session-1");
    assert!(setup.changes.load(Ordering::Relaxed) > 0);

    let record = &setup.records("server")[0];
    let home = setup.home();
    let arguments = record["arguments"].as_array().unwrap();
    let base = arguments
        .iter()
        .position(|argument| argument == "--base-dir")
        .unwrap();
    assert_eq!(arguments[base + 1], home.to_str().unwrap());
    let envelope = &record["envelope"];
    assert_eq!(envelope["mode"], "desktop");
    assert_eq!(envelope["host"], "127.0.0.1");
    assert_eq!(envelope["t3Home"], home.to_str().unwrap());
    assert!(address.ends_with(&format!(":{}", envelope["port"])));
    assert_eq!(record["arguments"][0], "--without-node");
    assert!(record["program"].as_str().unwrap().contains("ortresd"));
    assert_eq!(setup.records("server").len(), 1);

    drop(server);
    // Dropping it waits for the server.
    assert!(setup.records("server").iter().all(|it| !is_alive(it)));
}

fn waits_until_ortresd_signs_in() {
    let setup = Setup::new();
    setup.want("sign-in-later");
    let server = setup.start();
    wait("the server", || setup.log().contains("asked too early"));
    // It listens and proves itself, but its providers still start.
    assert!(matches!(server.status(), Status::Starting));
    std::fs::remove_file(setup.home().join("want-sign-in-later")).unwrap();
    assert_eq!(ready(&server).1, "session-1");
}

fn says_that_ortresd_signs_nobody_in() {
    let setup = Setup::new();
    setup.want("sign-in-later");
    setup.want("nobody-signs-in");
    let server = setup.start();
    let reason = failure(&server);
    assert!(reason.contains("without Node"), "{reason}");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(setup.records("server").len(), 1);
}

fn keeps_secrets_to_itself() {
    let setup = Setup::new();
    let server = setup.start();
    let (address, token) = ready(&server);
    get(&address, "/print-secrets");
    wait("the printed secrets", || setup.log().contains("printed"));
    let record = &setup.records("server")[0];
    let envelope = &record["envelope"];
    let log = setup.log();
    assert!(!log.contains(&token), "{log}");
    for name in [
        "desktopBootstrapToken",
        "desktopBootstrapSecret",
        "desktopReadinessSecret",
    ] {
        let secret = envelope[name].as_str().unwrap();
        assert!(secret.len() >= 32);
        assert!(!log.contains(secret), "{name} is in the log");
        assert!(!record["arguments"].to_string().contains(secret), "{name}");
        let environment = record["environment"].to_string();
        assert!(!environment.contains(secret), "{name} is a variable");
    }
}

fn comes_back_after_a_crash() {
    let setup = Setup::new();
    let server = setup.start();
    let (address, token) = ready(&server);
    get(&address, "/crash");
    wait("the second start", || setup.records("server").len() == 2);
    let port = |record: &Value| record["envelope"]["port"].clone();
    let records = setup.records("server");
    assert_eq!(port(&records[0]), port(&records[1]));
    wait("the second server", || {
        TcpStream::connect(address.strip_prefix("http://").unwrap()).is_ok()
    });
    // The session is still good, so nobody signs in again.
    assert_eq!(ready(&server), (address, token));
}

fn says_why_it_does_not_start() {
    let setup = Setup::new();
    setup.want("server-exit");
    let server = setup.start();
    let reason = failure(&server);
    assert!(reason.contains("code 3"), "{reason}");
    assert!(reason.contains("the disk is full"), "{reason}");
    // It goes on trying.
    std::fs::remove_file(setup.home().join("want-server-exit")).unwrap();
    wait("the server", || {
        matches!(server.status(), Status::Ready { .. })
    });
}

fn leaves_the_folder_of_another_server() {
    let setup = Setup::new();
    setup.want("server-taken");
    let server = setup.start();
    let reason = failure(&server);
    assert!(reason.contains("already uses"), "{reason}");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(setup.records("server").len(), 1);
}

fn starts_the_server_as_it_was_chosen() {
    for (network, serve, host) in [
        (false, false, "127.0.0.1"),
        (true, false, "0.0.0.0"),
        (false, true, "127.0.0.1"),
        (true, true, "0.0.0.0"),
    ] {
        let setup = Setup::new();
        let exposure = Exposure {
            network,
            serve,
            serve_port: 8443,
        };
        let server = setup.start_with(exposure, None);
        let (address, _) = ready(&server);
        let envelope = &setup.records("server")[0]["envelope"];
        assert_eq!(envelope["host"], host, "{exposure:?}");
        assert_eq!(envelope["tailscaleServeEnabled"], serve, "{exposure:?}");
        assert_eq!(envelope["tailscaleServePort"], 8443, "{exposure:?}");
        // The app itself stays on loopback.
        assert!(address.starts_with("http://127.0.0.1:"), "{address}");
        let port = envelope["port"].as_u64().unwrap();
        if network || serve {
            assert!(port >= 3773, "{port}");
        }
    }
}

fn goes_back(behaviour: &str, reason: &str) {
    let setup = Setup::new();
    setup.want(behaviour);
    let network = Exposure {
        network: true,
        ..Exposure::default()
    };
    let server = setup.start_with(network, Some(Exposure::default()));
    ready(&server);
    let said = server.take_fallback().expect("a reason");
    assert!(said.contains(reason), "{said}");
    assert_eq!(server.take_fallback(), None);
    let records = setup.records("server");
    assert_eq!(records[0]["envelope"]["host"], "0.0.0.0");
    assert_eq!(records.last().unwrap()["envelope"]["host"], "127.0.0.1");
}

fn goes_back_when_the_server_does_not_start() {
    goes_back("network-exit", "code 3");
}

fn goes_back_when_a_policy_refuses() {
    goes_back("network-refused", "policy");
}

/// The part of the app in the next test: it owns a server until it is killed.
fn own_a_server(arguments: &[String]) {
    let root = PathBuf::from(arguments.last().unwrap());
    let setup = std::mem::ManuallyDrop::new(Setup {
        root,
        changes: Arc::default(),
    });
    let server = setup.start();
    let (address, _) = ready(&server);
    println!("{address}");
    std::io::stdout().flush().unwrap();
    std::thread::sleep(PATIENCE * 10);
}

fn leaves_nothing_after_a_crash_of_the_app() {
    let setup = Setup::new();
    let mut app = Command::new(std::env::current_exe().unwrap())
        .arg("--own-a-server")
        .arg(&setup.root)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut address = String::new();
    BufReader::new(app.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    assert!(address.starts_with("http://"), "{address}");
    assert!(is_alive(&setup.records("server")[0]));
    app.kill().unwrap();
    app.wait().unwrap();
    setup.nothing_is_left();
    // The data folder is free again, for a start right after the crash too.
    ready(&setup.start());
}

/// The server, as far as the keeper sees it.
mod fake {
    use super::*;

    fn home_of(arguments: &[String]) -> PathBuf {
        let at = arguments.iter().position(|it| it == "--base-dir").unwrap();
        PathBuf::from(&arguments[at + 1])
    }

    fn wants(home: &Path, behaviour: &str) -> bool {
        home.join(format!("want-{behaviour}")).exists()
    }

    fn record(home: &Path, name: &str, mut what: Value) -> usize {
        let path = home.join(format!("{name}.jsonl"));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        what["alive"] = listener.local_addr().unwrap().port().into();
        std::thread::spawn(move || for _ in listener.incoming() {});
        let earlier = std::fs::read_to_string(&path).unwrap_or_default();
        let start = earlier.lines().count() + 1;
        what["start"] = start.into();
        std::fs::write(path, format!("{earlier}{what}\n")).unwrap();
        start
    }

    fn say(line: &str) {
        println!("{line}");
        std::io::stdout().flush().unwrap();
    }

    #[cfg(windows)]
    fn envelope() -> String {
        let pipe = ortres_winfd::take_inherited_pipe(3).unwrap();
        let mut line = String::new();
        BufReader::new(std::fs::File::from(pipe))
            .read_line(&mut line)
            .unwrap();
        line
    }

    #[cfg(not(windows))]
    fn envelope() -> String {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        line
    }

    pub fn server(arguments: &[String]) {
        let home = home_of(arguments);
        let line = envelope();
        let envelope: Value = serde_json::from_str(&line).unwrap();
        let text = |name: &str| envelope[name].as_str().unwrap().to_owned();
        let environment: Vec<String> = std::env::vars()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        record(
            &home,
            "server",
            json!({
                "program": std::env::current_exe().unwrap(),
                "arguments": arguments,
                "environment": environment,
                "envelope": envelope,
            }),
        );
        if wants(&home, "server-exit") {
            eprintln!("the disk is full");
            std::process::exit(3);
        }
        if envelope["host"] == "0.0.0.0" {
            if wants(&home, "network-exit") {
                std::process::exit(3);
            }
            if wants(&home, "network-refused") {
                std::process::exit(77);
            }
        }
        if wants(&home, "server-taken") {
            std::process::exit(78);
        }
        let port = u16::try_from(envelope["port"].as_u64().unwrap()).unwrap();
        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
        say(&format!(
            "Serving the web app at http://127.0.0.1:{port} without Node."
        ));
        if wants(&home, "nobody-signs-in") {
            say("Nobody can sign in here yet, so only the web page itself loads.");
        }
        let sessions = Mutex::new(0);
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let request = read_request(&mut stream);
            let path = request.split(' ').nth(1).unwrap_or_default();
            let (status, body) = if let Some(challenge) =
                path.strip_prefix("/.well-known/t3/desktop-readiness?challenge=")
            {
                let secret = text("desktopReadinessSecret");
                (200, desktop_readiness_proof(&secret, challenge))
            } else if wants(&home, "sign-in-later") {
                if path == "/api/auth/session" {
                    say("asked too early");
                }
                (503, String::new())
            } else if path == "/api/auth/session" {
                (200, json!({ "authenticated": false }).to_string())
            } else if path == "/.well-known/t3/environment" {
                (
                    200,
                    json!({ "environmentId": "local", "label": "Local" }).to_string(),
                )
            } else if path == "/oauth/token" {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis();
                let credential = current_desktop_bootstrap_token(
                    &text("desktopBootstrapSecret"),
                    i64::try_from(now).unwrap(),
                );
                if request.contains(&format!("subject_token={credential}&")) {
                    let mut sessions = sessions.lock().unwrap();
                    *sessions += 1;
                    let token = format!("session-{sessions}");
                    (
                        200,
                        json!({ "access_token": token, "expires_in": 60 }).to_string(),
                    )
                } else {
                    (401, String::new())
                }
            } else if path == "/print-secrets" {
                say(line.trim_end());
                eprintln!("{}", line.trim_end());
                say("printed");
                (200, String::new())
            } else {
                (404, String::new())
            };
            write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            if path == "/crash" {
                drop(stream);
                std::process::exit(9);
            }
        }
    }

    /// Up to the end of the body.
    fn read_request(stream: &mut TcpStream) -> String {
        let mut reader = BufReader::new(stream);
        let mut request = String::new();
        let mut length = 0;
        while reader.read_line(&mut request).unwrap_or(0) > 0 && !request.ends_with("\r\n\r\n") {
            let line = request.lines().last().unwrap_or_default().to_lowercase();
            if let Some(value) = line.strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        request.push_str(&String::from_utf8(body).unwrap());
        request
    }
}
