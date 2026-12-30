//! The cases of apps/server/src/cli/up.test.ts and up.connect.test.ts, with a service that is made
//! up: nothing here asks this system for one.

use std::sync::Mutex;

use pretty_assertions::assert_eq;
use serde_json::json;

use super::super::connect::tests::{Tool, outside, unavailable};
use super::super::connect_sign_in::tests::{device_code, token};
use super::super::tests::{Machine as Place, invocation};
use super::*;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::cloud::config::CLOUD_LINK_REVOKED;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Install {
    Works,
    Refuses,
    PutsBack,
}

struct Made {
    status: Mutex<BootServiceStatus>,
    install: Install,
    restart_fails: bool,
    refusal: Option<&'static str>,
    events: Mutex<Vec<&'static str>>,
}

fn status() -> BootServiceStatus {
    BootServiceStatus {
        supported: true,
        installed: true,
        current: true,
        unit_path: "/unit".to_owned(),
        log_path: "/log".to_owned(),
        ..BootServiceStatus::default()
    }
}

fn missing() -> BootServiceStatus {
    BootServiceStatus {
        installed: false,
        current: false,
        ..status()
    }
}

fn outdated() -> BootServiceStatus {
    BootServiceStatus {
        current: false,
        ..status()
    }
}

impl Made {
    fn new(status: BootServiceStatus) -> Self {
        Self {
            status: Mutex::new(status),
            install: Install::Works,
            restart_fails: false,
            refusal: None,
            events: Mutex::default(),
        }
    }

    fn happens(&self, event: &'static str) {
        self.events.lock().unwrap().push(event);
    }
}

impl Service for Made {
    fn status(&self) -> LocalBoxFuture<'_, Result<BootServiceStatus, Failure>> {
        let status = self.status.lock().unwrap().clone();
        std::future::ready(Ok(status)).boxed_local()
    }

    fn is_current(&self, status: &BootServiceStatus) -> bool {
        status.current
    }

    fn refusal(&self) -> Option<&'static str> {
        self.refusal
    }

    fn install<'a>(
        &'a self,
        _: &'a Home,
    ) -> LocalBoxFuture<'a, Result<Option<TakenOver>, NotTaken>> {
        let mut status = self.status.lock().unwrap();
        let installed = match self.install {
            _ if status.current => Ok(None),
            Install::Works => {
                self.happens("install");
                let was_installed = status.installed;
                (status.installed, status.current) = (true, true);
                Ok(Some(TakenOver {
                    was_installed,
                    backup: None,
                    log_path: "/log".to_owned(),
                }))
            }
            Install::Refuses => Err("It is not ready.".to_owned().into()),
            Install::PutsBack => Err(NotTaken {
                reason: "It did not start.".to_owned(),
                was_stopped: true,
            }),
        };
        std::future::ready(installed).boxed_local()
    }

    fn restart(&self) -> LocalBoxFuture<'_, Result<BootServiceRestart, Failure>> {
        self.happens("restart");
        let restarted = if self.restart_fails {
            Err(Failure("It did not restart.".to_owned()))
        } else {
            Ok(BootServiceRestart::Restarted)
        };
        std::future::ready(restarted).boxed_local()
    }
}

struct Ran {
    result: Result<i32, Failure>,
    said: String,
    events: Vec<&'static str>,
    env: String,
}

/// `answers` as in a terminal, or without one.
async fn run(
    place: &Place,
    service: &Made,
    outside: &Outside,
    env: &str,
    args: &[&str],
    answers: Option<&[&str]>,
) -> Ran {
    let path = place.home.base_dir.join("service.env");
    std::fs::write(&path, env).unwrap();
    let invocation = invocation(args);
    let connect = Connect::open(&place.home, outside).unwrap();
    let up = Up {
        invocation: &invocation,
        host: &place.host,
        home: &place.home,
        service,
        connect: &connect,
        has_connect: outside.config.is_complete,
        check_policy: || std::future::ready(Ok(())).boxed_local(),
    };
    let mut terminal = Terminal::answering(answers);
    let result = up.run(Asked::of(&invocation), &mut terminal).await;
    Ran {
        result,
        said: terminal.said.unwrap_or_default().join("\n"),
        events: std::mem::take(&mut *service.events.lock().unwrap()),
        env: std::fs::read_to_string(&path).unwrap(),
    }
}

/// Without Ortres Connect.
async fn up(service: &Made, env: &str, args: &[&str], answers: Option<&[&str]>) -> Ran {
    let place = Place::new().await;
    run(&place, service, &unavailable(), env, args, answers).await
}

#[test]
fn starts_from_what_is_there() {
    let asked = |connect, lan| Asked {
        connect,
        lan,
        ..Asked::default()
    };
    let routes = |connect, lan| Routes { connect, lan };
    let cases = [
        // A new machine starts from Ortres Connect and is asked.
        (
            false,
            Some(false),
            false,
            asked(None, None),
            (routes(true, false), true),
        ),
        // A build without it never offers it.
        (
            false,
            None,
            false,
            asked(None, None),
            (routes(false, false), true),
        ),
        (
            true,
            Some(false),
            true,
            asked(None, None),
            (routes(false, true), true),
        ),
        // A route that is named asks nothing, and the other one stays.
        (
            false,
            Some(false),
            false,
            asked(None, Some(true)),
            (routes(false, true), false),
        ),
        (
            true,
            Some(true),
            true,
            asked(None, Some(false)),
            (routes(true, false), false),
        ),
    ];
    for (is_installed, connect, lan, asked, expected) in cases {
        assert_eq!(plan(is_installed, connect, lan, asked), expected);
    }
}

/// Name, service, environment file, option, what is asked of the service, the file after, access.
type Case<'a> = (
    &'a str,
    BootServiceStatus,
    &'a str,
    &'a str,
    &'a [&'a str],
    &'a str,
    &'a str,
);

#[tokio::test]
async fn keeps_the_service_and_its_settings_together() {
    let newer = BootServiceStatus {
        installed_version: Some("999.0.0".to_owned()),
        problems: Some(vec![BootServiceProblem::ServiceStopped]),
        ..outdated()
    };
    let unsupported = BootServiceStatus {
        supported: false,
        ..missing()
    };
    let (closed, open) = ("ORTRES_LAN=false\n", "ORTRES_LAN=true\n");
    let cases: [Case; 8] = [
        (
            "nothing changed",
            status(),
            closed,
            "--no-lan",
            &[],
            closed,
            "off",
        ),
        (
            "the network opens",
            status(),
            closed,
            "--lan",
            &["restart"],
            open,
            "Use the code",
        ),
        (
            "a new service",
            missing(),
            "",
            "--lan",
            &["install"],
            open,
            "Service installed · t3@",
        ),
        (
            "off without a service",
            missing(),
            open,
            "--no-lan",
            &[],
            closed,
            "to use Ortres here.",
        ),
        (
            "a newer one that stopped",
            newer,
            closed,
            "--yes",
            &["restart"],
            closed,
            "Keeping installed service version t3@999.0.0.",
        ),
        (
            "no service manager",
            unsupported,
            "",
            "--lan",
            &[],
            open,
            "Background service unavailable. Keep this command running:",
        ),
        (
            "the old default",
            status(),
            "",
            "--yes",
            &[],
            open,
            "on · pairing code only",
        ),
        (
            "an old one",
            outdated(),
            open,
            "--yes",
            &["install"],
            open,
            "Updating Ortres. Running agent turns will stop.",
        ),
    ];
    for (what, status, env, flag, events, after, text) in cases {
        let ran = up(&Made::new(status), env, &["up", flag], None).await;
        assert_eq!(ran.result, Ok(0), "{what}");
        assert_eq!(ran.events, events, "{what}");
        assert_eq!(ran.env, after, "{what}");
        assert!(ran.said.contains(text), "{what}: {}", ran.said);
    }
}

#[tokio::test]
async fn puts_the_settings_back_after_a_failure() {
    let closed = "ORTRES_LAN=false\n";
    let refuses = Made {
        install: Install::Refuses,
        ..Made::new(outdated())
    };
    let ran = up(&refuses, "", &["up", "--no-lan"], None).await;
    assert_eq!(ran.result, Ok(0));
    assert!(ran.events.is_empty());
    assert_eq!(ran.env, "");
    let expected = "Service setup failed: It is not ready. Fix that, then run `";
    assert!(ran.said.contains(expected), "{}", ran.said);

    let puts_back = Made {
        install: Install::PutsBack,
        ..Made::new(outdated())
    };
    let ran = up(&puts_back, "ORTRES_LAN=0\n", &["up", "--lan"], None).await;
    assert_eq!(ran.result, Err(Failure("It did not start.".to_owned())));
    // Once more, on the settings of before.
    assert_eq!(ran.events, ["restart"]);
    assert_eq!(ran.env, "ORTRES_LAN=0\n");

    let fails = Made {
        restart_fails: true,
        ..Made::new(status())
    };
    let ran = up(&fails, closed, &["up", "--lan"], None).await;
    assert_eq!(ran.result, Err(Failure("It did not restart.".to_owned())));
    assert_eq!(ran.events, ["restart", "restart"]);
    assert_eq!(ran.env, closed);

    let new = Made {
        install: Install::Refuses,
        ..Made::new(missing())
    };
    let ran = up(&new, "", &["up", "--lan"], None).await;
    assert_eq!(ran.result, Ok(0));
    let expected = "Service setup failed: It is not ready. Keep this command running:";
    assert!(ran.said.contains(expected), "{}", ran.said);
}

#[tokio::test]
async fn changes_nothing_after_a_no_or_a_refusal() {
    let closed = "ORTRES_LAN=false\n";
    let other = BootServiceStatus {
        other_base_dir: Some("/srv/t3 home".to_owned()),
        ..outdated()
    };
    let refused = Made {
        refusal: Some(SIGNS_NOBODY_IN),
        ..Made::new(outdated())
    };
    let cases = [
        (Made::new(outdated()), "--lan", &["n"], Ok(0)),
        (Made::new(status()), "--lan", &["n"], Ok(0)),
        (refused, "--lan", &["y"], Err(Some(SIGNS_NOBODY_IN))),
        (Made::new(other), "--lan", &["y"], Err(None)),
        (
            Made::new(status()),
            "--connect",
            &["y"],
            Err(Some("Ortres Connect is unavailable in this build.")),
        ),
    ];
    for (service, flag, answers, expected) in cases {
        let ran = up(&service, closed, &["up", flag], Some(answers)).await;
        match (ran.result, expected) {
            (Ok(code), Ok(expected)) => assert_eq!(code, expected),
            (Err(Failure(error)), Err(expected)) => {
                assert!(expected.is_none_or(|expected| error == expected), "{error}");
            }
            (result, _) => panic!("{result:?}"),
        }
        assert!(ran.events.is_empty());
        assert_eq!(ran.env, closed);
    }
}

#[tokio::test]
async fn asks_which_ways_to_open() {
    let ran = up(
        &Made::new(status()),
        "ORTRES_LAN=false\n",
        &["up"],
        Some(&["1", "", "y"]),
    )
    .await;
    assert_eq!(ran.result, Ok(0));
    assert!(
        ran.said
            .starts_with("Current setup\n  Service        installed · t3@")
    );
    assert_eq!(ran.events, ["restart"]);
    assert_eq!(ran.env, "ORTRES_LAN=true\n");

    let ran = up(&Made::new(missing()), "", &["up"], Some(&["q"])).await;
    assert_eq!((ran.result, ran.env.as_str()), (Ok(0), ""));
    assert!(ran.said.ends_with("Nothing changed."));

    let ran = up(&Made::new(missing()), "", &["up"], None).await;
    let expected =
        "No terminal. Choose access with --lan, or use --yes for the default. See `t3 up --help`.";
    assert_eq!(ran.result, Err(Failure(expected.to_owned())));
}

fn signs_in() -> Vec<Option<(u16, serde_json::Value)>> {
    vec![Some((200, device_code())), Some((200, token()))]
}

fn desired(place: &Place) -> Option<DesiredLink> {
    let secrets = ServerSecretStore::open(place.home.secrets_dir()).unwrap();
    crate::cloud::link_state::LinkState::new(std::sync::Arc::new(secrets))
        .desired()
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn links_before_the_service_starts_and_waits_until_others_reach_it() {
    let place = Place::new().await;
    let (outside, _) = outside(signs_in(), Tool::Installed);
    let service = Made::new(missing());
    let ran = run(&place, &service, &outside, "", &["connect"], None).await;
    // No server answered here.
    assert_eq!(ran.result, Ok(1));
    assert_eq!(ran.events, ["install"]);
    assert_eq!(ran.env, "ORTRES_LAN=false\n");
    assert_eq!(desired(&place), Some(DesiredLink::Managed));
    for text in [
        "✓ Signed in to Ortres Connect as me@example.test\n",
        "Checking Ortres Connect...\n",
        "│ ✕ Could not check Ortres Connect ",
        "On your other device, sign in to Ortres Connect with the same account.",
    ] {
        assert!(ran.said.contains(text), "{text}: {}", ran.said);
    }
}

#[tokio::test(start_paused = true)]
async fn a_failed_restart_undoes_a_new_link() {
    for prior in [None, Some(DesiredLink::PublishOnly)] {
        let place = Place::new().await;
        // Without a link before, the new one is taken back from the relay too.
        let mut answers = signs_in();
        if prior.is_none() {
            answers.push(Some((200, json!({ "ok": true }))));
        }
        let (outside, asked) = outside(answers, Tool::Installed);
        if let Some(prior) = prior {
            let connect = Connect::open(&place.home, &outside).unwrap();
            connect.link.set_desired(prior).unwrap();
        }
        let service = Made {
            restart_fails: true,
            ..Made::new(status())
        };
        let closed = "ORTRES_LAN=false\n";
        let ran = run(
            &place,
            &service,
            &outside,
            closed,
            &["up", "--connect"],
            None,
        )
        .await;
        assert_eq!(ran.result, Err(Failure("It did not restart.".to_owned())));
        assert_eq!(ran.events, ["restart", "restart"]);
        assert_eq!(ran.env, closed);
        assert_eq!(desired(&place), prior);
        let methods = asked.lock().unwrap().clone();
        let methods = methods.into_iter().map(|[method, ..]| method);
        let revoked = methods.filter(|method| method == "DELETE").count();
        assert_eq!(revoked, usize::from(prior.is_none()));
    }
}

#[tokio::test]
async fn signs_in_to_nothing_for_the_service_of_another_home() {
    let place = Place::new().await;
    let (outside, asked) = outside(Vec::new(), Tool::Installed);
    let service = Made::new(BootServiceStatus {
        other_base_dir: Some("/srv/t3".to_owned()),
        ..outdated()
    });
    let ran = run(&place, &service, &outside, "", &["up", "--connect"], None).await;
    assert!(ran.result.is_err());
    assert!(asked.lock().unwrap().is_empty());
    assert_eq!(desired(&place), None);
}

#[tokio::test]
async fn turns_a_revoked_link_off() {
    let place = Place::new().await;
    let (outside, _) = outside(Vec::new(), Tool::Installed);
    let connect = Connect::open(&place.home, &outside).unwrap();
    connect.link.set_desired(DesiredLink::Managed).unwrap();
    connect.link.set(CLOUD_LINK_REVOKED, "true").unwrap();
    let service = Made::new(status());
    let args = ["up", "--no-connect"];
    let ran = run(
        &place,
        &service,
        &outside,
        "ORTRES_LAN=false\n",
        &args,
        None,
    )
    .await;
    assert_eq!(ran.result, Ok(0));
    assert!(ran.said.starts_with("Ortres Connect is disabled locally."));
    assert_eq!(desired(&place), None);
    assert_eq!(connect.link.text(CLOUD_LINK_REVOKED).unwrap(), None);
}
