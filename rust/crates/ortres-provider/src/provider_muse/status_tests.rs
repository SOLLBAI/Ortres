#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Port of `status.test.ts`. The fake CLI is the answer of the command spawner.

use std::sync::atomic::Ordering;

use futures::FutureExt;
use pretty_assertions::assert_eq;

use super::super::host_test_support::recording_hosts;
use super::*;
use crate::server_status::{CommandResult, SpawnAndCollectFn};

const CHECKED_AT: &str = "2026-01-01T00:00:00.000Z";

fn meta_catalog() -> Value {
    json!({
        "providerId": "meta",
        "models": [
            {
                "modelId": "muse-wonder-1.0",
                "displayLabel": "muse-wonder-1.0",
                "providerId": "meta",
                "isDefault": true,
            },
            {
                "modelId": "foreign-model",
                "displayLabel": "Another provider",
                "providerId": "another",
                "isDefault": false,
            },
        ],
    })
}

fn cli(result: Result<CommandResult, String>) -> ProbeCommands {
    let spawn_and_collect: SpawnAndCollectFn = Arc::new(move |command, args, _, _| {
        assert_eq!(
            (command.as_str(), args),
            ("muse", vec!["--version".to_owned()])
        );
        Box::pin(std::future::ready(result.clone()))
    });
    ProbeCommands {
        spawn_and_collect,
        sleep: Arc::new(|_| std::future::pending().boxed()),
    }
}

fn output(stdout: &str, stderr: &str, code: i64) -> Result<CommandResult, String> {
    Ok(CommandResult {
        stdout: stdout.to_owned(),
        stderr: stderr.to_owned(),
        code,
    })
}

fn installed() -> ProbeCommands {
    cli(output("muse 1.0.3-R2198.1\n", "", 0))
}

fn settings() -> MuseSettings {
    MuseSettings {
        enabled: true,
        ..MuseSettings::default()
    }
}

async fn check(services: &MuseStatusServices, settings: &MuseSettings) -> Map<String, Value> {
    check_muse_provider_status(services, settings, &HashMap::new(), None, CHECKED_AT).await
}

// status.test.ts:63 "does not expose CLI stderr or start an SDK host after a failed version check"
#[tokio::test]
async fn does_not_expose_stderr_or_start_a_host_after_a_failed_version_check() {
    let (create_host, hosts) = recording_hosts(meta_catalog());
    let services = MuseStatusServices {
        commands: cli(output("", "secret-test-value", 2)),
        create_host,
    };
    let snapshot = check(&services, &settings()).await;
    assert_eq!(snapshot["installed"], true);
    assert_eq!(snapshot["status"], "error");
    assert_eq!(
        snapshot["message"],
        "Muse Code CLI is installed but failed to run."
    );
    assert!(hosts.lock().unwrap().is_empty());
}

// status.test.ts:82 "tells the user to finish setup when the launcher has not installed its
// runtime"
#[tokio::test]
async fn tells_the_user_to_finish_setup() {
    let stderr = "muse: installed binary is missing; rerun the installer\n";
    let services = MuseStatusServices {
        commands: cli(output("", stderr, 1)),
        create_host: recording_hosts(meta_catalog()).0,
    };
    let snapshot = check(&services, &settings()).await;
    assert_eq!(snapshot["status"], "error");
    assert!(
        snapshot["message"]
            .as_str()
            .unwrap()
            .contains("muse --version")
    );
}

// status.test.ts:94 "discovers the Meta catalog without treating it as authentication proof"
#[tokio::test]
async fn discovers_the_meta_catalog_without_treating_it_as_authentication() {
    let (create_host, hosts) = recording_hosts(meta_catalog());
    let services = MuseStatusServices {
        commands: installed(),
        create_host,
    };
    let settings = MuseSettings {
        custom_models: vec![json!("muse-custom")],
        ..settings()
    };
    let snapshot = check(&services, &settings).await;
    assert_eq!(snapshot["status"], "ready");
    assert_eq!(snapshot.get("message"), None);
    assert_eq!(snapshot["slashCommands"], json!([compact_slash_command()]));
    assert_eq!(snapshot["auth"], json!({ "status": "unknown" }));
    assert_eq!(snapshot["version"], "1.0.3-R2198.1");
    let models = &snapshot["models"];
    assert_eq!(models.as_array().unwrap().len(), 2);
    assert_eq!(models[0]["slug"], "muse-wonder-1.0");
    assert_eq!(models[1]["slug"], "muse-custom");
    assert_eq!(models[0]["name"], "Muse Wonder 1.0");
    assert_eq!(models[1]["name"], "muse-custom");
    let descriptor = &models[0]["capabilities"]["optionDescriptors"][0];
    assert_eq!(descriptor["type"], "select");
    let efforts: Vec<&Value> = descriptor["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| &option["id"])
        .collect();
    assert_eq!(efforts, ["low", "medium", "high", "xhigh", "max"]);
    let hosts = hosts.lock().unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(
        *hosts[0].requests.lock().unwrap(),
        [("model/list".to_owned(), json!({}))]
    );
    assert_eq!(hosts[0].commands.load(Ordering::SeqCst), 0);
    assert_eq!(hosts[0].closes.load(Ordering::SeqCst), 1);
}

// status.test.ts:131 "keeps an empty discovered catalog empty instead of advertising a fallback
// model"
#[tokio::test]
async fn keeps_an_empty_catalog_empty() {
    let (create_host, hosts) = recording_hosts(json!({ "providerId": "meta", "models": [] }));
    let services = MuseStatusServices {
        commands: installed(),
        create_host,
    };
    let snapshot = check(&services, &settings()).await;
    assert_eq!(snapshot["status"], "warning");
    assert_eq!(snapshot["models"], json!([]));
    assert_eq!(hosts.lock().unwrap()[0].closes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn tells_a_missing_cli_from_one_that_cannot_run() {
    for (error, installed, message) in [
        (
            "spawn muse NotFound",
            false,
            "Muse Code CLI (`muse`) was not found. Install Muse Code and run `muse login` on this Ortres server host.",
        ),
        (
            "PermissionDenied",
            true,
            "Failed to execute Muse Code CLI. Check its binary path on this Ortres server host.",
        ),
    ] {
        let services = MuseStatusServices {
            commands: cli(Err(error.to_owned())),
            create_host: recording_hosts(meta_catalog()).0,
        };
        let snapshot = check(&services, &settings()).await;
        assert_eq!(snapshot["installed"], installed);
        assert_eq!(snapshot["message"], message);
    }
}

#[tokio::test]
async fn reports_a_version_check_that_times_out() {
    let services = MuseStatusServices {
        commands: ProbeCommands {
            spawn_and_collect: Arc::new(|_, _, _, _| Box::pin(std::future::pending())),
            sleep: Arc::new(|limit| {
                assert_eq!(limit.as_millis(), 4_000);
                std::future::ready(()).boxed()
            }),
        },
        create_host: recording_hosts(meta_catalog()).0,
    };
    let snapshot = check(&services, &settings()).await;
    assert_eq!(
        snapshot["message"],
        "Muse Code CLI version check timed out."
    );
}

#[tokio::test]
async fn closes_the_host_when_the_catalog_belongs_to_another_provider() {
    let (create_host, hosts) = recording_hosts(json!({ "providerId": "other", "models": [] }));
    let services = MuseStatusServices {
        commands: installed(),
        create_host,
    };
    let snapshot = check(&services, &settings()).await;
    assert_eq!(snapshot["status"], "error");
    assert_eq!(snapshot["version"], "1.0.3-R2198.1");
    assert_eq!(
        snapshot["message"],
        "Muse Code SDK could not read the model catalog. Check your Muse installation and run `muse login` on this Ortres server host."
    );
    assert_eq!(hosts.lock().unwrap()[0].closes.load(Ordering::SeqCst), 1);
}

#[test]
fn describes_a_pending_and_a_disabled_instance() {
    let pending = make_pending_muse_provider(&settings(), CHECKED_AT);
    assert_eq!(pending["message"], "Checking Muse Code CLI availability...");
    assert_eq!(pending["slashCommands"], json!([compact_slash_command()]));
    assert_eq!(pending["reportsContextWindow"], true);
    assert_eq!(
        pending["supportedRuntimeModes"],
        json!(["approval-required", "full-access"])
    );
    let disabled = make_pending_muse_provider(&MuseSettings::default(), CHECKED_AT);
    assert_eq!(disabled["status"], "disabled");
    assert_eq!(
        disabled["message"],
        "Muse Code is disabled in Ortres settings."
    );
    assert_eq!(disabled["slashCommands"], json!([]));
}
