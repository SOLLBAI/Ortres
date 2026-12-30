#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Repeats what Node resolved from the same options (`fixtures/golden/server_options`).

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

const GOLDEN: &str = include_str!("../../../../fixtures/golden/server_options/node.json");

fn here() -> PathBuf {
    std::path::absolute("here").unwrap()
}

fn given(args: &[&str], environment: &[(&str, &str)]) -> anyhow::Result<Given> {
    let environment = environment
        .iter()
        .map(|(name, value)| ((*name).to_owned(), Some((*value).to_owned())))
        .collect();
    Given::parse(args.iter().map(ToString::to_string), environment)
}

fn resolve(
    args: &[&str],
    environment: &[(&str, &str)],
    envelope: Option<&str>,
) -> anyhow::Result<Options> {
    let home = here().join("user");
    given(args, environment)?.resolve(envelope, &here(), home.to_str().unwrap())
}

fn refusal(args: &[&str], environment: &[(&str, &str)]) -> String {
    resolve(args, environment, None).unwrap_err().to_string()
}

fn as_recorded(options: &Options) -> Value {
    let relative = |path: &Path| {
        let path = path.strip_prefix(here()).unwrap();
        path.to_str().unwrap().replace('\\', "/")
    };
    json!({
        "mode": options.mode.name(),
        "baseDir": relative(&options.base_dir),
        "stateDir": relative(&options.base_dir.join("userdata")),
        "cwd": relative(&options.cwd),
        "host": options.host,
        "privateNetworkOnly": options.private_network_only,
        "port": options.port,
        "mtls": options.mtls.as_ref().map(|files| {
            let file = |path: &Option<String>| path.as_deref().map(|path| relative(Path::new(path)));
            json!({
                "certPath": file(&files.cert_path),
                "keyPath": file(&files.key_path),
                "caPath": file(&files.ca_path),
            })
        }),
        "tailscaleServePort": options.tailscale_serve_port,
    })
}

#[test]
fn resolves_what_node_resolves() {
    let cases: Vec<Value> = serde_json::from_str(GOLDEN).unwrap();
    assert!(cases.len() > 180);
    for case in cases {
        let with_fd = |value: &Value| value.as_str().unwrap().replace("{fd}", "9");
        let args: Vec<String> = case["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(with_fd)
            .collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let environment: Vec<(String, String)> = case["env"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, value)| (name.clone(), with_fd(value)))
            .collect();
        let environment: Vec<(&str, &str)> = environment
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let line = case["envelope"].as_str().unwrap_or_default();
        let line = line.split_inclusive('\n').next();
        let ours = resolve(&args, &environment, line);
        let mut expected = case["resolved"].clone();
        let level = expected
            .as_object_mut()
            .and_then(|it| it.remove("logLevel"));
        let level_given = args.contains(&"--log-level")
            || environment
                .iter()
                .any(|(name, _)| *name == "ORTRES_LOG_LEVEL");
        // The usual home, which is never assumed here.
        if expected["baseDir"] == "user/.ortres" {
            expected = Value::Null;
        }
        if let Ok(options) = &ours
            && !expected.is_null()
        {
            let level = match level.as_ref().and_then(Value::as_str) {
                Some("All" | "Trace") => LevelFilter::TRACE,
                Some("Debug") => LevelFilter::DEBUG,
                Some("Info") if level_given => LevelFilter::INFO,
                // Without a level Node logs from Info.
                Some("Info" | "Warn") => LevelFilter::WARN,
                Some("Error") => LevelFilter::ERROR,
                Some("Fatal" | "None") => LevelFilter::OFF,
                other => panic!("{other:?} of {case}"),
            };
            assert_eq!(options.log_level, level, "{case}");
        }
        let ours = ours.map_or(Value::Null, |options| as_recorded(&options));
        assert_eq!(ours, expected, "{case}");
    }
}

#[test]
fn refuses_what_it_cannot_do() {
    let home = ["--base-dir", "home"];
    assert_eq!(refusal(&[], &[]), "--without-node needs --base-dir");
    assert_eq!(refusal(&["--base-dir"], &[]), "--base-dir needs a value");
    assert_eq!(
        refusal(&["--base-dir", "home", "--unknown"], &[]),
        "--without-node does not know --unknown"
    );
    assert_eq!(
        refusal(&["--base-dir", "home", "-v"], &[]),
        "--without-node does not know -v"
    );
    assert_eq!(
        refusal(&home, &[("VITE_DEV_SERVER_URL", "nowhere")]),
        "the value of VITE_DEV_SERVER_URL is not valid"
    );
}

const DEV_URL: (&str, &str) = ("VITE_DEV_SERVER_URL", "http://127.0.0.1:5173");
const DEV_TOKEN: &str = "reusable-dev-auth-token-that-is-long-enough";

#[test]
fn takes_the_reusable_token_of_a_web_development_server() {
    let padded = format!("  {DEV_TOKEN}  ");
    let environment = [
        DEV_URL,
        ("ORTRES_DEV_AUTH_TOKEN", padded.as_str()),
        (
            "ORTRES_DEV_ALLOWED_ORIGINS",
            " https://one.example, ,https://two.example,",
        ),
    ];
    let options = resolve(&["--base-dir", "home"], &environment, None).unwrap();
    assert!(!format!("{options:?}").contains(DEV_TOKEN));
    let dev = options.dev_server.unwrap();
    assert_eq!(dev.url, "http://127.0.0.1:5173/");
    assert_eq!(dev.auth_token.unwrap().value(), DEV_TOKEN);
    assert_eq!(
        dev.allowed_origins,
        ["https://one.example", "https://two.example"]
    );

    let flag = ["--base-dir", "home", "--dev-url", "http://localhost:5733"];
    let dev = resolve(&flag, &[DEV_URL], None).unwrap().dev_server;
    let dev = dev.unwrap();
    assert_eq!(dev.url, "http://localhost:5733/");
    assert_eq!((dev.auth_token, dev.allowed_origins), (None, Vec::new()));
}

#[test]
fn ignores_the_reusable_token_without_a_web_development_server() {
    let home = ["--base-dir", "home"];
    // One that is too short is not even an error there.
    for token in [DEV_TOKEN, "short-secret"] {
        let token = ("ORTRES_DEV_AUTH_TOKEN", token);
        let origins = ("ORTRES_DEV_ALLOWED_ORIGINS", "https://one.example");
        let plain = resolve(&home, &[token, origins], None).unwrap();
        assert_eq!(plain.dev_server, None);
        let desktop = ["--base-dir", "home", "--mode=desktop"];
        let desktop = resolve(&desktop, &[DEV_URL, token], None).unwrap();
        assert_eq!(desktop.dev_server.unwrap().auth_token, None);
    }
    let blank = resolve(&home, &[DEV_URL, ("ORTRES_DEV_AUTH_TOKEN", "   ")], None);
    assert_eq!(blank.unwrap().dev_server.unwrap().auth_token, None);
}

#[test]
fn refuses_a_short_reusable_token_and_never_repeats_it() {
    let too_short = &DEV_TOKEN[..31];
    for token in ["short-secret", too_short, &format!("{too_short}   ")] {
        let environment = [DEV_URL, ("ORTRES_DEV_AUTH_TOKEN", token)];
        let error = resolve(&["--base-dir", "home"], &environment, None).unwrap_err();
        assert_eq!(
            format!("{error:?}").lines().next(),
            Some("ORTRES_DEV_AUTH_TOKEN must contain at least 32 characters.")
        );
        assert!(!format!("{error:?}").contains(token.trim()));
    }
    let enough = &DEV_TOKEN[..32];
    let environment = [DEV_URL, ("ORTRES_DEV_AUTH_TOKEN", enough)];
    resolve(&["--base-dir", "home"], &environment, None).unwrap();
}

#[test]
fn names_an_https_address_with_mtls() {
    let home = ["--base-dir", "home"];
    let origin = |environment: &[(&str, &str)]| {
        let options = resolve(&home, environment, None).unwrap();
        options.local_origin(3773)
    };
    assert_eq!(origin(&[]), "http://127.0.0.1:3773");
    assert_eq!(origin(&[("ORTRES_MTLS", "true")]), "https://127.0.0.1:3773");
    assert_eq!(
        origin(&[("ORTRES_TLS_CERT", "cert.pem"), ("ORTRES_HOST", "::1")]),
        "https://[::1]:3773"
    );
}

#[test]
fn reads_the_old_names_of_variables() {
    let old = [
        ("T3CODE_HOME", "old"),
        ("T3CODE_PORT", "4000"),
        ("T3CODE_MTLS", "true"),
    ];
    let options = resolve(&[], &old, None).unwrap();
    assert_eq!(options.base_dir, here().join("old"));
    assert_eq!(options.port, Some(4000));
    assert_eq!(options.mtls, Some(TlsFiles::default()));
}

#[test]
fn keeps_the_desktop_secrets_and_never_prints_them() {
    let args = ["--base-dir", "home"];
    assert_eq!(resolve(&args, &[], None).unwrap().desktop_bootstrap, None);
    let mut envelope = json!({
        "mode": "desktop",
        "noBrowser": true,
        "port": 3773,
        "host": "127.0.0.1",
        "desktopBootstrapToken": "sesame-token",
        "tailscaleServeEnabled": false,
        "tailscaleServePort": 443,
    });
    let without = resolve(&args, &[], Some(&envelope.to_string())).unwrap();
    let without = without.desktop_bootstrap.unwrap();
    assert_eq!(without.secret, None);
    assert_eq!((without.host_fd, without.host_control_fd), (None, None));
    envelope["desktopBootstrapSecret"] = json!("sesame-secret");
    envelope["desktopHostFd"] = json!(4);
    envelope["desktopHostControlFd"] = json!(5.0);
    let options = resolve(&args, &[], Some(&envelope.to_string())).unwrap();
    assert!(!format!("{options:?}").contains("sesame"));
    let kept = options.desktop_bootstrap.unwrap();
    assert_eq!(kept.token.value(), "sesame-token");
    assert_eq!(kept.secret.unwrap().value(), "sesame-secret");
    assert_eq!((kept.host_fd, kept.host_control_fd), (Some(4), Some(5)));
}

#[test]
fn knows_who_starts_it_again() {
    let starts_again = |args: &[&str], envelope: Option<&Value>| {
        let envelope = envelope.map(Value::to_string);
        let options = resolve(args, &[("ORTRES_HOME", "home")], envelope.as_deref());
        options.unwrap().starts_again()
    };
    assert!(!starts_again(&[], None));
    assert!(!starts_again(&["--mode=desktop"], None));
    assert!(!starts_again(&["--supervised=false"], None));
    assert!(starts_again(&["--supervised"], None));
    let envelope = json!({
        "mode": "desktop",
        "noBrowser": true,
        "port": 3773,
        "host": "127.0.0.1",
        "desktopBootstrapToken": "sesame-token",
        "tailscaleServeEnabled": false,
        "tailscaleServePort": 443,
    });
    assert!(starts_again(&[], Some(&envelope)));
}

#[test]
fn never_repeats_what_an_envelope_holds() {
    for envelope in [
        r#"{"mode":"desktop","noBrowser":true,"port":1,"host":"h","desktopBootstrapToken":["sesame"]}"#,
        "sesame",
        r#"["sesame"]"#,
    ] {
        let error = resolve(&["--base-dir", "home"], &[], Some(envelope)).unwrap_err();
        assert!(!format!("{error:?}").contains("sesame"));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn reads_the_envelope_from_its_descriptor() {
    use std::io::Write as _;
    use std::os::fd::AsRawFd as _;

    let (mut desktop, server) = std::os::unix::net::UnixStream::pair().unwrap();
    let fd = server.as_raw_fd().to_string();
    let args = ["--bootstrap-fd", fd.as_str()];
    let silent = given(&args, &[]).unwrap().read_envelope().await;
    assert_eq!(
        silent.unwrap_err().to_string(),
        "the bootstrap envelope did not arrive"
    );
    desktop.write_all(b"{}\nmore").unwrap();
    let read = given(&args, &[]).unwrap().read_envelope().await;
    assert_eq!(read.unwrap().as_deref(), Some("{}\n"));
}
